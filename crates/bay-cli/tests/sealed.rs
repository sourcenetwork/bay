use rustix::fs::inotify;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Permissions},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

const DATA: &[u8] = b"disposable-sealed-canary\x00\xff\n";
const NAME: &str = "private-filename-canary";
const PUBLIC: &str = "age1lvyvwawkr0mcnnnncaghunadrqkmuf9e6507x9y920xxpp866cnql7dp2z";

struct Lab {
    dir: TempDir,
    root: PathBuf,
    input: PathBuf,
    id: String,
    binary: PathBuf,
    digest: String,
    key: String,
    portable: bool,
}

fn write(path: &Path) {
    fs::write(path, DATA).unwrap();
    fs::set_permissions(path, Permissions::from_mode(0o600)).unwrap();
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

impl Lab {
    fn new(binary: PathBuf) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("registry");
        let input = dir.path().join(NAME);
        write(&input);
        let digest = format!("{:x}", Sha256::digest(fs::read(&binary).unwrap()));
        let mut host = Self {
            dir,
            root,
            input,
            id: String::new(),
            binary,
            digest,
            key: PUBLIC.into(),
            portable: false,
        };
        host.ok(&["init"]);
        host.id = host.ok(&["enroll", "sample", "--empty", "--yes"]);
        host
    }

    fn run(&self, args: &[&str]) -> Output {
        let out = Command::new(env!("CARGO_BIN_EXE_bay"))
            .env_clear()
            .env("BAY_HOME", &self.root)
            .current_dir(self.dir.path())
            .args(args)
            .output()
            .unwrap();
        for bytes in [&out.stdout, &out.stderr] {
            let s = String::from_utf8_lossy(bytes);
            assert!(!s.contains(NAME) && !s.contains("disposable-sealed-canary"));
            assert!(!s.contains(&self.key) && !s.contains(&format!("{:x}", Sha256::digest(DATA))));
        }
        out
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn audit(&self) -> Vec<Value> {
        let raw = self.ok(&["sealed", "audit", "--id", &self.id]);
        assert!(
            !raw.contains("schema")
                && !raw.contains("backup.age")
                && !raw.contains(text(self.dir.path()))
        );
        serde_json::from_str(&raw).unwrap()
    }

    fn inventory(&self) -> Value {
        let raw = self.ok(&["sealed", "audit", "--inventory", "--id", &self.id]);
        assert!(
            !raw.contains("schema")
                && !raw.contains("sha256")
                && !raw.contains(text(self.dir.path()))
        );
        serde_json::from_str(&raw).unwrap()
    }

    fn list(&self) -> Vec<Value> {
        serde_json::from_str(&self.ok(&["sealed", "list", "--id", &self.id])).unwrap()
    }

    fn capture(&self, path: &Path, plan: Option<&str>) -> Output {
        let mut args = vec![
            "sealed",
            "capture",
            "schema",
            "--from",
            text(path),
            "--age",
            text(&self.binary),
            "--age-sha256",
            &self.digest,
            "--recipient",
            &self.key,
            "--id",
            &self.id,
        ];
        if self.portable {
            args.push("--portable");
        }
        match plan {
            Some(id) => args.extend(["--confirm", id]),
            None => args.push("-n"),
        }
        self.run(&args)
    }

    fn plan(&self) -> String {
        let out = self.capture(&self.input, None);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        value["plan_id"].as_str().unwrap().into()
    }

    fn refuse(&self, path: &Path, plan: Option<&str>) {
        let out = self.capture(path, plan);
        assert!(!out.status.success() && out.stdout.is_empty());
    }
}

#[test]
fn previews_never_open_input_and_reject_changed_sources_before_reading() {
    let mut lab = Lab::new("/usr/bin/false".into());
    let watcher =
        inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC).unwrap();
    inotify::add_watch(&watcher, &lab.input, inotify::WatchFlags::ACCESS).unwrap();
    let plan = lab.plan();
    assert!(!lab.root.join("sealed").exists());
    fs::write(&lab.input, vec![b'x'; DATA.len()]).unwrap();
    lab.refuse(&lab.input, Some(&plan));
    lab.binary = lab.input.clone();
    lab.refuse(&lab.input, None);
    let mut buf = [0; 128];
    assert_eq!(
        rustix::io::read(&watcher, &mut buf[..]),
        Err(rustix::io::Errno::AGAIN)
    );
    fs::read(&lab.input).unwrap();
    assert!(rustix::io::read(&watcher, &mut buf[..]).is_ok());
    assert!(lab.list().is_empty());
}

#[test]
fn audit_intent_is_required_before_input_access_and_never_implies_success() {
    let lab = Lab::new("/usr/bin/false".into());
    let review = lab.plan();
    let audit = lab.root.join("sealed-audit");
    assert!(lab.audit().is_empty() && !audit.exists());
    let watcher =
        inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC).unwrap();
    inotify::add_watch(&watcher, &lab.input, inotify::WatchFlags::ACCESS).unwrap();
    symlink(lab.dir.path(), &audit).unwrap();
    lab.refuse(&lab.input, Some(&review));
    assert_eq!(
        rustix::io::read(&watcher, &mut [0; 128][..]),
        Err(rustix::io::Errno::AGAIN)
    );
    fs::remove_file(audit).unwrap();
    lab.refuse(&lab.input, Some(&review));
    let events = lab.audit();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["operation"], "capture");
    assert_eq!(events[0]["outcome"], "unknown");
    assert!(lab.list().is_empty());
    let report = lab.inventory();
    assert_eq!(report["unknown_absent"][0], events[0]["revision"]);
    assert_eq!(report["completed_missing"], serde_json::json!([]));
}

#[test]
fn tracked_directory_excludes_sealed_inputs_without_blocking_other_sources() {
    let lab = Lab::new("/usr/bin/false".into());
    let tree = lab.dir.path().join("curated");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("editor"), "set number").unwrap();
    let diff = lab.ok(&[
        "profile",
        "diff-tree",
        "--channel",
        "daily",
        "--mode",
        "managed",
        text(&tree),
    ]);
    lab.ok(&[
        "profile",
        "publish",
        "--channel",
        "daily",
        "--approve-scope",
        diff.split_whitespace().last().unwrap(),
    ]);
    let track = [
        "profile",
        "track-tree",
        "--channel",
        "daily",
        "--file",
        "editor",
        text(&tree),
    ];
    let preview = lab.ok(&[&track[..], &["-n"]].concat());
    lab.ok(&[
        &track[..],
        &["--confirm", preview.split_whitespace().last().unwrap()],
    ]
    .concat());
    let private = tree.join(NAME);
    write(&private);
    lab.refuse(&private, None);
    lab.plan();
}

#[test]
fn refuses_unsafe_inputs_and_sibling_exposure() {
    let mut lab = Lab::new("/usr/bin/false".into());
    let dir = lab.dir.path();
    let tree = dir.join("source");
    let binding = dir.join("shortcut");
    fs::create_dir(&tree).unwrap();
    fs::create_dir(&binding).unwrap();
    lab.ok(&[
        "enroll",
        "another",
        "--from",
        text(&tree),
        "--bind",
        text(&binding),
        "--quiesced",
        "--yes",
    ]);
    for base in [
        tree,
        binding,
        lab.root.clone(),
        lab.root.join("workspaces").join(&lab.id).join("home"),
    ] {
        let file = base.join(NAME);
        write(&file);
        lab.refuse(&file, None);
    }
    let link = dir.join("link");
    symlink(&lab.input, &link).unwrap();
    lab.refuse(&link, None);
    symlink(dir, dir.join("alias")).unwrap();
    lab.refuse(&dir.join("alias").join(NAME), None);
    let pipe = dir.join("pipe");
    rustix::fs::mkfifoat(rustix::fs::CWD, &pipe, rustix::fs::Mode::RWXU).unwrap();
    lab.refuse(&pipe, None);
    lab.refuse(dir, None);
    let hard = dir.join("hard");
    fs::hard_link(&lab.input, &hard).unwrap();
    lab.refuse(&lab.input, None);
    fs::remove_file(hard).unwrap();
    let file = File::options().write(true).open(&lab.input).unwrap();
    file.set_len((1 << 20) + 1).unwrap();
    lab.refuse(&lab.input, None);
    file.set_len(1).unwrap();
    let plan = lab.plan();
    lab.refuse(&lab.input, Some(&plan));
    drop(file);
    lab.refuse(&lab.input, Some(&plan));
    lab.digest = "a".repeat(64);
    lab.refuse(&lab.input, None);
    lab.key = "AGE-SECRET-KEY-1-SYNTHETIC".into();
    lab.refuse(&lab.input, None);
    assert!(lab.list().is_empty());
}

fn identity(keygen: &Path, dest: &Path) -> String {
    let make = Command::new(keygen)
        .env_clear()
        .arg("-o")
        .arg(dest)
        .output()
        .unwrap();
    assert!(make.status.success());
    let public = Command::new(keygen)
        .env_clear()
        .arg("-y")
        .arg(dest)
        .output()
        .unwrap();
    assert!(public.status.success());
    String::from_utf8(public.stdout).unwrap().trim().to_owned()
}

#[test]
#[ignore = "set BAY_TEST_AGE_DIR to a trusted directory containing age and age-keygen"]
fn native_age_inventory_detects_missing_publication_without_replaying_unknowns() {
    let tools = PathBuf::from(std::env::var_os("BAY_TEST_AGE_DIR").unwrap());
    let mut lab = Lab::new(tools.join("age"));
    lab.key = identity(&tools.join("age-keygen"), &lab.dir.path().join("identity"));
    assert!(lab.capture(&lab.input, Some(&lab.plan())).status.success());
    let revision = lab.list()[0]["revision"].clone();
    let original = lab.audit();
    let report = lab.inventory();
    assert_eq!(report["completed_retained"], 1);
    let dir = lab.root.join("sealed").join(&lab.id);
    let withheld = lab.dir.path().join("withheld");
    fs::rename(&dir, &withheld).unwrap();
    let missing = lab.inventory();
    assert_eq!(missing["completed_missing"], serde_json::json!([revision]));
    assert_eq!(missing["retained"], 0);
    for args in [
        vec!["manifest", "--id", &lab.id],
        vec!["sealed", "list", "--id", &lab.id],
    ] {
        let failed = lab.run(&args);
        assert!(!failed.status.success() && failed.stdout.is_empty());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("audit --inventory"));
    }
    assert_eq!(lab.audit(), original);
    fs::rename(withheld, &dir).unwrap();
    assert_eq!(lab.inventory(), report);
    let path = lab
        .root
        .join("sealed-audit")
        .join(&lab.id)
        .join(original[0]["correlation"].as_str().unwrap());
    let mut interrupted = original[0].clone();
    interrupted["outcome"] = "unknown".into();
    fs::write(&path, serde_json::to_vec(&interrupted).unwrap()).unwrap();
    assert_eq!(
        lab.inventory()["unknown_retained"],
        serde_json::json!([revision])
    );
    assert_eq!(lab.audit(), vec![interrupted]);
    fs::remove_file(path).unwrap();
    assert_eq!(
        lab.inventory()["unattributed"],
        serde_json::json!([revision])
    );
}

#[test]
#[ignore = "set BAY_TEST_AGE_DIR to a trusted directory containing age and age-keygen"]
fn native_age_proves_recovery_without_export_or_key_replay() {
    let tools = PathBuf::from(std::env::var_os("BAY_TEST_AGE_DIR").unwrap());
    let mut lab = Lab::new(tools.join("age"));
    let key = lab.dir.path().join("operator-identity");
    let wrong = lab.dir.path().join("another-identity");
    lab.key = identity(&tools.join("age-keygen"), &key);
    identity(&tools.join("age-keygen"), &wrong);
    let output = lab.capture(&lab.input, Some(&lab.plan()));
    assert!(output.status.success());
    let rows = lab.list();
    let revision = rows[0]["revision"].as_str().unwrap();
    let args = |file: &PathBuf, flags: &[&str]| {
        let mut args = vec![
            "sealed",
            "verify",
            revision,
            "--id",
            &lab.id,
            "--identity",
            text(file),
            "--age",
            text(&lab.binary),
            "--age-sha256",
            &lab.digest,
        ];
        args.extend_from_slice(flags);
        lab.run(&args)
    };
    let review = |file: &PathBuf| {
        let out = args(file, &["-n"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!String::from_utf8_lossy(&out.stdout).contains(text(file)));
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["plan_id"].as_str().unwrap().to_owned()
    };
    let before = lab.audit();
    let watcher =
        inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC).unwrap();
    inotify::add_watch(&watcher, &key, inotify::WatchFlags::ACCESS).unwrap();
    let plan = review(&key);
    for marker in [
        "scope",
        "machine.json",
        "migrating",
        "updating",
        "history/restore-stage",
    ] {
        let path = lab.root.join("workspaces").join(&lab.id).join(marker);
        fs::write(&path, b"pending").unwrap();
        assert!(!args(&key, &["-n"]).status.success());
        assert!(!args(&key, &["--confirm", &plan]).status.success());
        assert!(path.exists());
        fs::remove_file(&path).unwrap();
    }
    assert_eq!(before, lab.audit());
    assert!(!args(&key, &["--confirm", &review(&wrong)]).status.success());
    let mut buf = [0; 128];
    assert_eq!(
        rustix::io::read(&watcher, &mut buf[..]),
        Err(rustix::io::Errno::AGAIN)
    );
    let result = args(&key, &["--confirm", &plan]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        serde_json::json!({"revision":revision,"verified":true})
    );
    assert!(rustix::io::read(&watcher, &mut buf[..]).is_ok());
    assert!(!args(&key, &["--confirm", &plan]).status.success());
    assert_eq!(
        rustix::io::read(&watcher, &mut buf[..]),
        Err(rustix::io::Errno::AGAIN)
    );
    let expired = review(&key);
    let bad = review(&wrong);
    let denied = args(&wrong, &["--confirm", &bad]);
    assert!(!denied.status.success() && denied.stdout.is_empty());
    assert!(!args(&key, &["--confirm", &expired]).status.success());
    let unknown = lab
        .audit()
        .into_iter()
        .filter(|e| e["operation"] == "verify" && e["outcome"] == "unknown")
        .count();
    assert_eq!(unknown, 1);
    assert_eq!(rows, lab.list());
    let stale = review(&key);
    let secret = fs::read(&key).unwrap();
    fs::write(
        &key,
        [secret.as_slice(), b"\nAGE-PLUGIN-CANARY-1XXX\n"].concat(),
    )
    .unwrap();
    assert!(!args(&key, &["--confirm", &stale]).status.success());
    assert!(!args(&key, &["--confirm", &review(&key)]).status.success());
    fs::write(&key, &secret).unwrap();
    let writer = File::options().write(true).open(&key).unwrap();
    assert!(!args(&key, &["--confirm", &review(&key)]).status.success());
    drop(writer);
    assert!(args(&key, &["--confirm", &review(&key)]).status.success());
    assert!(
        !lab.run(&[
            "sealed",
            "export",
            revision,
            "--id",
            &lab.id,
            "--out",
            text(&lab.dir.path().join("secret.age")),
            "-n"
        ])
        .status
        .success()
    );
}

#[test]
#[ignore = "set BAY_TEST_AGE_DIR to a trusted directory containing age and age-keygen"]
fn native_age_validation_returns_one_boolean_per_approved_record() {
    let tools = PathBuf::from(std::env::var_os("BAY_TEST_AGE_DIR").unwrap());
    let mut lab = Lab::new(tools.join("age"));
    let key = lab.dir.path().join("fixture-key");
    lab.key = identity(&tools.join("age-keygen"), &key);
    let schema = r#"{"type":"object","properties":{"secret-field":{"type":"string"},"ok":{"type":"boolean"},"n":{"type":"integer"}},"required":["secret-field"],"additionalProperties":false}"#;
    fs::write(&lab.input, schema).unwrap();
    let captured = lab.capture(&lab.input, Some(&lab.plan()));
    assert!(captured.status.success());
    let rows = lab.list();
    let revision = rows[0]["revision"].as_str().unwrap();
    let cmd = [
        "sealed",
        "validate",
        revision,
        "--id",
        &lab.id,
        "--identity",
        text(&key),
        "--age",
        text(&lab.binary),
        "--age-sha256",
        &lab.digest,
    ];
    let call = |record: &str, options: &[&str]| {
        use std::io::{Seek, Write};
        let mut input = tempfile::tempfile().unwrap();
        input.write_all(record.as_bytes()).unwrap();
        input.rewind().unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_bay"))
            .env_clear()
            .env("BAY_HOME", &lab.root)
            .current_dir(lab.dir.path())
            .args(cmd)
            .args(options)
            .stdin(input)
            .output()
            .unwrap();
        for data in [&out.stdout, &out.stderr] {
            let s = String::from_utf8_lossy(data);
            assert!(
                !s.contains("secret-field") && !s.contains("test-value") && !s.contains(text(&key))
            );
        }
        out
    };
    let budget = || -> Value {
        let raw = lab.ok(&["sealed", "audit", "--budget", revision, "--id", &lab.id]);
        assert!(!raw.contains("secret-field") && !raw.contains(text(&key)));
        serde_json::from_str(&raw).unwrap()
    };
    assert_eq!(budget()["remaining"], 8);
    assert!(
        !lab.run(&[
            "sealed",
            "audit",
            "--budget",
            "00000000-0000-4000-8000-000000000000",
            "--id",
            &lab.id
        ])
        .status
        .success()
    );
    let preview = |data: &str| -> String {
        let out = call(data, &["-n"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let plan: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(plan["review"]["validation_budget"], budget());
        plan["plan_id"].as_str().unwrap().to_owned()
    };
    let valid = r#"{"secret-field":"test-value","ok":true,"n":42}"#;
    let wrong = r#"{"secret-field":1}"#;
    for malformed in [r#"{"n":1,"n":2}"#, r#"{"a":[]}"#, &" ".repeat(65537)] {
        assert!(!call(malformed, &["-n"]).status.success());
    }
    let mut verify = cmd;
    verify[1] = "verify";
    let proof: Value = serde_json::from_str(&lab.ok(&[&verify[..], &["-n"]].concat())).unwrap();
    assert!(
        !call(valid, &["--confirm", proof["plan_id"].as_str().unwrap()])
            .status
            .success()
    );
    let plan = preview(valid);
    assert!(!call(wrong, &["--confirm", &plan]).status.success());
    assert_eq!(budget()["remaining"], 8);
    let writer = File::options().write(true).open(&key).unwrap();
    assert!(!call(valid, &["--confirm", &plan]).status.success());
    drop(writer);
    assert_eq!(
        lab.audit()
            .iter()
            .filter(|row| row["operation"] == "validate" && row["outcome"] == "unknown")
            .count(),
        1
    );
    for (data, answer) in [
        (valid, "true"),
        (wrong, "false"),
        ("{}", "false"),
        (r#"{"secret-field":"test-value","x":null}"#, "false"),
    ]
    .into_iter()
    .cycle()
    .take(7)
    {
        let approval = preview(data);
        let out = call(data, &["--confirm", &approval]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), answer);
        assert!(!call(data, &["--confirm", &approval]).status.success());
    }
    assert!(!call(valid, &["-n"]).status.success());
    assert_eq!(
        budget(),
        serde_json::json!({"revision":revision,"limit":8,"completed":7,"unknown":1,"remaining":0})
    );
    let unresolved: Vec<Value> =
        serde_json::from_str(&lab.ok(&["sealed", "audit", "--unknown", "--id", &lab.id])).unwrap();
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0]["outcome"], "unknown");
    assert_eq!(unresolved[0]["revision"], revision);
    assert_eq!(
        lab.audit()
            .iter()
            .filter(|row| row["operation"] == "validate" && row["outcome"] == "completed")
            .count(),
        7
    );
    let audit = lab.ok(&["sealed", "audit", "--id", &lab.id]);
    assert!(
        !audit.contains("secret-field") && !audit.contains("test-value") && !audit.contains(&plan)
    );
    lab.ok(&[
        &verify[..],
        &["--confirm", proof["plan_id"].as_str().unwrap()],
    ]
    .concat());
}

fn decrypt(binary: &Path, identity: &Path, record: &Path) -> Output {
    Command::new(binary)
        .env_clear()
        .args(["-d", "-i"])
        .arg(identity)
        .arg(record)
        .output()
        .unwrap()
}

#[test]
#[ignore = "set BAY_TEST_AGE_DIR to a trusted directory containing age and age-keygen"]
fn native_age_withdrawal_intent_blocks_stale_exports_before_publication() {
    let tools = PathBuf::from(std::env::var_os("BAY_TEST_AGE_DIR").unwrap());
    let mut lab = Lab::new(tools.join("age"));
    let base = lab.dir.path();
    fs::set_permissions(base, Permissions::from_mode(0o700)).unwrap();
    lab.key = identity(&tools.join("age-keygen"), &base.join("identity"));
    lab.portable = true;
    assert!(lab.capture(&lab.input, Some(&lab.plan())).status.success());
    let rows = lab.list();
    let revision = rows[0]["revision"].as_str().unwrap();
    let dir = lab.root.join("sealed").join(&lab.id);
    let only = || fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    let active = only();
    let key = base.join("key");
    lab.ok(&["keygen", text(&key)]);
    let signing = base.join("signer");
    lab.ok(&["profile", "keygen", "--out", text(&signing)]);
    let kit = base.join("kit");
    let out = base.join("record.age");
    let direct = [
        "sealed",
        "export",
        revision,
        "--id",
        &lab.id,
        "--out",
        text(&out),
    ];
    let bundle = [
        "kit",
        "export",
        "--id",
        &lab.id,
        "--key",
        text(&key),
        "--sign-key",
        text(&signing),
        "--out",
        text(&kit),
        "--sealed",
        revision,
    ];
    let withdraw = ["sealed", "withdraw", revision, "--id", &lab.id];
    let preview = |args: &[&str]| -> String {
        let plan: Value = serde_json::from_str(&lab.ok(&[args, &["-n"]].concat())).unwrap();
        plan["plan_id"].as_str().unwrap().to_owned()
    };
    let first = preview(&direct);
    let second = preview(&bundle);
    let approval = preview(&withdraw);
    let confirm = [&withdraw[..], &["--confirm", &approval]].concat();
    lab.ok(&confirm);
    // Keep the durable audit but restore just the old inventory directory.
    fs::rename(only(), &active).unwrap();
    let mut event = lab
        .audit()
        .into_iter()
        .find(|e| e["operation"] == "withdraw")
        .unwrap();
    let path = lab
        .root
        .join("sealed-audit")
        .join(&lab.id)
        .join(event["correlation"].as_str().unwrap());
    for outcome in ["completed", "unknown"] {
        if outcome == "unknown" {
            // Crash between the intent and publishing the withdrawal.
            event["outcome"] = "unknown".into();
            fs::write(&path, serde_json::to_vec(&event).unwrap()).unwrap();
        }
        assert_eq!(lab.list()[0]["withdrawal_pending"], true);
        assert_eq!(
            lab.inventory()["pending_withdrawals"],
            serde_json::json!([revision])
        );
        let manifest: Value =
            serde_json::from_str(&lab.ok(&["manifest", "--id", &lab.id])).unwrap();
        assert_eq!(manifest["sealed"]["withdrawal_pending"], 1);
        assert_eq!(manifest["sealed"]["eligible_for_separate_export"], 0);
        for (args, plan) in [(&direct[..], &first), (&bundle[..], &second)] {
            for flags in [vec!["-n"], vec!["--confirm", plan.as_str()]] {
                let result = lab.run(&[args, &flags].concat());
                assert!(!result.status.success() && result.stdout.is_empty());
                assert!(String::from_utf8_lossy(&result.stderr).contains("withdrawal pending"));
            }
        }
        assert!(!kit.exists() && !out.exists());
        assert!(!lab.audit().iter().any(|e| e["operation"] == "export"));
    }
    lab.ok(&confirm);
    let retired = lab.list();
    assert!(retired[0]["export_withdrawn_unix"].is_u64());
    assert!(retired[0].get("withdrawal_pending").is_none());
    assert_eq!(
        retired[0]["ciphertext_sha256"],
        rows[0]["ciphertext_sha256"]
    );
    assert!(
        lab.audit()
            .iter()
            .any(|event| event["outcome"] == "unknown")
    );
}

#[test]
#[ignore = "set BAY_TEST_AGE_DIR to a trusted directory containing age and age-keygen"]
fn native_age_configuration_kit_has_only_reviewed_portable_ciphertext() {
    let tools = PathBuf::from(std::env::var_os("BAY_TEST_AGE_DIR").unwrap());
    let mut lab = Lab::new(tools.join("age"));
    let base = lab.dir.path();
    fs::set_permissions(base, Permissions::from_mode(0o700)).unwrap();
    let identity_path = base.join("identity");
    lab.key = identity(&tools.join("age-keygen"), &identity_path);
    let key = base.join("key");
    lab.ok(&["keygen", text(&key)]);
    let signing = base.join("signing");
    let signer = lab.ok(&["profile", "keygen", "--out", text(&signing)]);
    let kit = base.join("kit");
    for portable in [false, true] {
        lab.portable = portable;
        assert!(lab.capture(&lab.input, Some(&lab.plan())).status.success());
        let rows = lab.list();
        let row = rows
            .iter()
            .find(|r| r["portable"].as_bool().unwrap_or(false) == portable)
            .unwrap();
        let revision = row["revision"].as_str().unwrap();
        let args = [
            "kit",
            "export",
            "--id",
            &lab.id,
            "--key",
            text(&key),
            "--sign-key",
            text(&signing),
            "--out",
            text(&kit),
            "--sealed",
            revision,
        ];
        if !portable {
            assert!(!lab.run(&args).status.success());
            continue;
        }
        let preview: Value = serde_json::from_str(&lab.ok(&args)).unwrap();
        assert!(!kit.exists());
        let confirm = [
            &args[..],
            &["--confirm", preview["plan_id"].as_str().unwrap()],
        ]
        .concat();
        lab.ok(&confirm);
        assert!(lab.audit().iter().any(|e| e["operation"] == "export"
            && e["revision"] == revision
            && e["outcome"] == "completed"));
        // An older signer can explicitly repeat accepted triggers. The original
        // signed review is retained, even though restore normalizes the list.
        let raw = bay_transfer::open_settings(&lab.root, &key, &signer, &kit).unwrap();
        let split = raw.iter().position(|b| *b == b'\n').unwrap();
        let mut header: Value = serde_json::from_slice(&raw[..split]).unwrap();
        header["inventory"]["checkpoints"]["before_write"] =
            serde_json::json!(vec!["peer-accept"; 76000]);
        let mut payload = serde_json::to_vec(&header).unwrap();
        payload.extend_from_slice(&raw[split..]);
        let large = base.join("large.kit");
        bay_transfer::seal_settings(
            &lab.root,
            &key,
            &bay_transfer::settings_key_id(&lab.root, &key).unwrap(),
            &signing,
            &signer,
            &payload,
            (&File::open(base).unwrap(), &large),
        )
        .unwrap();
        let restore = [
            "kit",
            "restore",
            "recovered",
            text(&large),
            "--key",
            text(&key),
            "--signer",
            &signer,
        ];
        let destination = Lab::new(tools.join("age"));
        let mut original = restore;
        original[2] = "ordinary";
        original[3] = text(&kit);
        let first: Value = serde_json::from_str(&destination.ok(&original)).unwrap();
        let ordinary = destination.ok(&[
            &original[..],
            &["--confirm", first["plan_id"].as_str().unwrap()],
        ]
        .concat());
        assert_eq!(destination.ok(&["sealed", "list", "--id", &ordinary]), "[]");
        let plan: Value = serde_json::from_str(&destination.ok(&restore)).unwrap();
        let new = destination.ok(&[
            &restore[..],
            &["--confirm", plan["plan_id"].as_str().unwrap()],
        ]
        .concat());
        let records = destination
            .root
            .join("workspaces")
            .join(&new)
            .join("kit-records");
        assert!(records.join("inventory.json").metadata().unwrap().len() > 1 << 20);
        let body = records.join(format!("{revision}.age"));
        let opened = decrypt(&lab.binary, &identity_path, &body);
        assert!(opened.status.success());
        let mut parts = opened.stdout.splitn(2, |b| *b == b'\n');
        let header: Value = serde_json::from_slice(parts.next().unwrap()).unwrap();
        assert_eq!(header["revision"], revision);
        assert_eq!(header["workspace"], lab.id);
        assert_eq!(header["length"], DATA.len());
        assert_eq!(&parts.next().unwrap()[..DATA.len()], DATA);
        assert_eq!(fs::read_dir(records).unwrap().count(), 3);
        assert_eq!(destination.ok(&["sealed", "list", "--id", &new]), "[]");
        let signed: Value = serde_json::from_str(&destination.ok(&[
            "kit",
            "verify",
            text(&large),
            "--key",
            text(&key),
            "--signer",
            &signer,
        ]))
        .unwrap();
        let source = signed["inventory"]["source"].as_str().unwrap();
        let digest = signed["inventory"]["sealed"][0]["ciphertext_sha256"]
            .as_str()
            .unwrap();
        let verify = [
            "sealed",
            "verify",
            revision,
            "--id",
            &new,
            "--identity",
            text(&identity_path),
            "--age",
            text(&lab.binary),
            "--age-sha256",
            &lab.digest,
        ];
        let extra = [
            "--kit-source",
            source,
            "--slot",
            "schema",
            "--ciphertext-sha256",
            digest,
        ];
        let mut normal = verify;
        normal[4] = &ordinary;
        let reviewed: Value =
            serde_json::from_str(&destination.ok(&[&normal[..], &extra, &["-n"]].concat()))
                .unwrap();
        let flags = ["--confirm", reviewed["plan_id"].as_str().unwrap()];
        assert!(
            !destination
                .run(&[&verify[..], &extra, &flags].concat())
                .status
                .success()
        );
        destination.ok(&[&normal[..], &extra, &flags].concat());
        let proof =
            |pins: &[&str], flags: &[&str]| destination.run(&[&verify[..], pins, flags].concat());
        assert!(!proof(&[], &["-n"]).status.success());
        for missing in [0, 2, 4] {
            let mut partial = extra.to_vec();
            partial.drain(missing..missing + 2);
            assert!(!proof(&partial, &["-n"]).status.success());
        }
        for (at, bad) in [
            (1, new.as_str()),
            (
                5,
                "0000000000000000000000000000000000000000000000000000000000000000",
            ),
        ] {
            let mut wrong = extra;
            wrong[at] = bad;
            assert!(!proof(&wrong, &["-n"]).status.success());
        }
        let mut wrong = extra;
        wrong[3] = "other";
        let preview = |pins: &[&str]| -> Value {
            let out = proof(pins, &["-n"]);
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            serde_json::from_slice(&out.stdout).unwrap()
        };
        let old = preview(&wrong);
        assert!(
            !proof(&wrong, &["--confirm", old["plan_id"].as_str().unwrap()])
                .status
                .success()
        );
        let reviewed = preview(&extra);
        assert_eq!(reviewed["review"]["source"], lab.id);
        assert_eq!(reviewed["review"]["workspace"], new);
        let flags = ["--confirm", reviewed["plan_id"].as_str().unwrap()];
        let saved = fs::read(&body).unwrap();
        fs::write(&body, b"truncated").unwrap();
        assert!(!proof(&extra, &flags).status.success());
        fs::write(&body, saved).unwrap();
        let result = proof(&extra, &flags);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(!proof(&extra, &flags).status.success());
        assert_eq!(destination.ok(&["sealed", "list", "--id", &new]), "[]");
        let local: Value = serde_json::from_str(&destination.ok(&[
            "sealed",
            "audit",
            "--inventory",
            "--id",
            &new,
        ]))
        .unwrap();
        assert_eq!(local["completed_missing"], serde_json::json!([]));
        assert_eq!(local["completed_retained"], 0);
        let audit = destination.ok(&["sealed", "audit", "--id", &new]);
        assert!(
            audit.contains("completed") && !audit.contains("schema") && !audit.contains(digest)
        );
        fs::remove_file(&kit).unwrap();
        assert!(!lab.run(&confirm).status.success());
        let withdraw = ["sealed", "withdraw", revision, "--id", &lab.id];
        let plan: Value =
            serde_json::from_str(&lab.ok(&[&withdraw[..], &["-n"]].concat())).unwrap();
        lab.ok(&[
            &withdraw[..],
            &["--confirm", plan["plan_id"].as_str().unwrap()],
        ]
        .concat());
        assert!(!lab.run(&args).status.success());
    }
}

#[test]
#[ignore = "set BAY_TEST_AGE_DIR to a trusted directory containing age and age-keygen"]
fn native_age_verifies_binary_binding_history_and_tamper_refusal() {
    let tools = PathBuf::from(std::env::var_os("BAY_TEST_AGE_DIR").unwrap());
    let mut lab = Lab::new(tools.join("age"));
    let key = lab.dir.path().join("identity");
    let wrong = lab.dir.path().join("wrong");
    let keygen = tools.join("age-keygen");
    let wrong_recipient = identity(&keygen, &wrong);
    lab.key = identity(&keygen, &key);
    let review = lab.plan();
    let first = lab.key.clone();
    lab.key = wrong_recipient;
    lab.refuse(&lab.input, Some(&review));
    lab.key = first;
    let writer = File::options().write(true).open(&lab.input).unwrap();
    lab.refuse(&lab.input, Some(&review));
    drop(writer);
    for portable in [false, true] {
        let stale = lab.plan();
        lab.portable = portable;
        if portable {
            lab.refuse(&lab.input, Some(&stale));
        }
        let plan = lab.plan();
        let out = lab.capture(&lab.input, Some(&plan));
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        lab.refuse(&lab.input, Some(&plan));
    }
    let rows = lab.list();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0]["revision"], rows[1]["revision"]);
    assert_ne!(rows[0]["ciphertext_sha256"], rows[1]["ciphertext_sha256"]);
    lab.ok(&["rename", "renamed", "--id", &lab.id]);
    assert_eq!(lab.list(), rows);
    let manifest: Value = serde_json::from_str(&lab.ok(&["manifest", "--id", &lab.id])).unwrap();
    assert_eq!(manifest["sealed"]["local_revisions"], 2);
    assert_eq!(manifest["sealed"]["included_in_backup"], false);
    let group = ["group", "create", "selection", &lab.id];
    let plan: Value = serde_json::from_str(&lab.ok(&[&group[..], &["-n"]].concat())).unwrap();
    lab.ok(&[
        &group[..],
        &["--confirm", plan["plan_id"].as_str().unwrap()],
    ]
    .concat());
    let graph = lab.ok(&["group", "show", "selection"]);
    assert_eq!(graph.matches("\"sealed_input\"").count(), 2);
    assert!(!graph.contains(rows[0]["ciphertext_sha256"].as_str().unwrap()));
    let private = lab.dir.path().join("recovery");
    fs::create_dir(&private).unwrap();
    fs::set_permissions(&private, Permissions::from_mode(0o700)).unwrap();
    let output = private.join("backup.age");
    for row in &rows {
        let revision = row["revision"].as_str().unwrap();
        let export = [
            "sealed",
            "export",
            revision,
            "--id",
            &lab.id,
            "--out",
            text(&output),
        ];
        let withdraw = ["sealed", "withdraw", revision, "--id", &lab.id];
        if row["portable"] != true {
            assert!(!lab.run(&[&withdraw[..], &["-n"]].concat()).status.success());
            assert!(!lab.run(&[&export[..], &["-n"]].concat()).status.success());
            continue;
        }
        let review: Value =
            serde_json::from_str(&lab.ok(&[&export[..], &["-n"]].concat())).unwrap();
        assert!(!output.exists());
        let confirm = [
            &export[..],
            &["--confirm", review["plan_id"].as_str().unwrap()],
        ]
        .concat();
        let mut redirected = confirm.clone();
        let alternate = private.join("other.age");
        redirected[6] = text(&alternate);
        assert!(!lab.run(&redirected).status.success() && !alternate.exists());
        lab.ok(&confirm);
        assert!(!lab.run(&confirm).status.success());
        fs::rename(&output, &alternate).unwrap();
        assert!(!lab.run(&confirm).status.success());
        assert!(!output.exists());
        fs::rename(&alternate, &output).unwrap();
        let events = lab.audit();
        assert_eq!(
            events
                .iter()
                .filter(|e| e["operation"] == "export"
                    && e["outcome"] == "completed"
                    && e["revision"] == revision)
                .count(),
            1
        );
        assert!(
            events
                .iter()
                .any(|e| e["operation"] == "export" && e["outcome"] == "denied")
        );
        assert_eq!(
            format!("{:x}", Sha256::digest(fs::read(&output).unwrap())),
            row["ciphertext_sha256"]
        );
        assert!(decrypt(&lab.binary, &key, &output).status.success());
        let preview = || -> Value {
            serde_json::from_str(&lab.ok(&[&withdraw[..], &["-n"]].concat())).unwrap()
        };
        let approval = preview();
        assert_eq!(lab.list(), rows);
        lab.ok(&["rename", "new-name", "--id", &lab.id]);
        assert!(
            !lab.run(
                &[
                    &withdraw[..],
                    &["--confirm", approval["plan_id"].as_str().unwrap()]
                ]
                .concat()
            )
            .status
            .success()
        );
        let fresh = preview();
        let old_export: Value =
            serde_json::from_str(&lab.ok(&[&redirected[..7], &["-n"]].concat())).unwrap();
        let revoke = [
            &withdraw[..],
            &["--confirm", fresh["plan_id"].as_str().unwrap()],
        ]
        .concat();
        let verify = [
            "sealed",
            "verify",
            revision,
            "--id",
            &lab.id,
            "--identity",
            text(&key),
            "--age",
            text(&lab.binary),
            "--age-sha256",
            &lab.digest,
        ];
        let prepare = || -> Value {
            serde_json::from_str(&lab.ok(&[&verify[..], &["-n"]].concat())).unwrap()
        };
        let check_before = prepare();
        let archive = private.join("group.bay");
        let archive_key = private.join("group.key");
        lab.ok(&["keygen", text(&archive_key)]);
        let backup = [
            "group",
            "backup",
            "selection",
            "--key",
            text(&archive_key),
            "--out",
            text(&archive),
        ];
        let preview_backup = || -> Value {
            let raw = lab.ok(&[&backup[..], &["-n"]].concat());
            for field in ["slot", "recipient_sha256", "ciphertext_sha256", "revision"] {
                assert!(!raw.contains(row[field].as_str().unwrap()));
            }
            serde_json::from_str(&raw).unwrap()
        };
        let initial = preview_backup();
        let local = lab.root.join("sealed").join(&lab.id);
        let withheld = lab.dir.path().join("withheld-revisions");
        fs::rename(&local, &withheld).unwrap();
        assert_eq!(
            lab.inventory()["completed_missing"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let stale = lab.run(
            &[
                &backup[..],
                &["--confirm", initial["plan_id"].as_str().unwrap()],
            ]
            .concat(),
        );
        assert!(!stale.status.success() && stale.stdout.is_empty() && !archive.exists());
        assert!(!lab.run(&[&backup[..], &["-n"]].concat()).status.success());
        fs::rename(withheld, local).unwrap();
        assert_eq!(preview_backup()["plan_id"], initial["plan_id"]);
        let result = lab.ok(&revoke);
        let revised = preview_backup();
        let before = &manifest["sealed"];
        let after = &revised["review"]["members"][0]["sealed"];
        assert_eq!(before["local_only"], 1);
        assert_eq!(before["eligible_for_separate_export"], 1);
        assert_eq!(after["local_only"], 1);
        assert_eq!(after["withdrawn"], 1);
        assert_eq!(after["eligible_for_separate_export"], 0);
        assert_eq!(after["inventory_sha256"], before["inventory_sha256"]);
        assert_ne!(after["policy_sha256"], before["policy_sha256"]);
        assert_ne!(revised["plan_id"], initial["plan_id"]);
        assert!(
            !lab.run(
                &[
                    &backup[..],
                    &["--confirm", initial["plan_id"].as_str().unwrap()]
                ]
                .concat()
            )
            .status
            .success()
        );
        assert!(!archive.exists());
        assert_eq!(lab.ok(&revoke), result);
        assert_eq!(
            lab.audit()
                .iter()
                .filter(|e| e["operation"] == "withdraw"
                    && e["outcome"] == "completed"
                    && e["revision"] == revision)
                .count(),
            1
        );
        let retired: Value = serde_json::from_str(&result).unwrap();
        assert!(retired["export_withdrawn_unix"].is_u64());
        assert_eq!(retired["ciphertext_sha256"], row["ciphertext_sha256"]);
        assert!(lab.list().contains(&retired));
        assert!(
            !lab.run(
                &[
                    &verify[..],
                    &["--confirm", check_before["plan_id"].as_str().unwrap()]
                ]
                .concat()
            )
            .status
            .success()
        );
        let current = prepare();
        lab.ok(&[
            &verify[..],
            &["--confirm", current["plan_id"].as_str().unwrap()],
        ]
        .concat());
        let fresh_export = [&redirected[..7], &["-n"]].concat();
        assert!(!lab.run(&fresh_export).status.success());
        assert!(
            !lab.run(
                &[
                    &redirected[..7],
                    &["--confirm", old_export["plan_id"].as_str().unwrap()]
                ]
                .concat()
            )
            .status
            .success()
        );
        assert!(!alternate.exists());
        assert!(decrypt(&lab.binary, &key, &output).status.success());
    }
    assert!(output.exists());
    let store = lab.root.join("sealed").join(&lab.id);
    let mut records = Vec::new();
    for entry in fs::read_dir(store).unwrap() {
        let dir = entry.unwrap().path();
        let record = dir.join("record.age");
        let bytes = fs::read(&record).unwrap();
        assert!(!bytes.windows(DATA.len()).any(|w| w == DATA));
        let hash = format!("{:x}", Sha256::digest(&bytes));
        let row = rows
            .iter()
            .find(|r| r["ciphertext_sha256"] == hash)
            .unwrap();
        let raw = fs::read_to_string(dir.join("receipt.json")).unwrap();
        assert!(!raw.contains(NAME) && !raw.contains(&lab.key) && !raw.contains("length"));
        assert!(!raw.contains(&format!("{:x}", Sha256::digest(DATA))));
        assert!(!decrypt(&lab.binary, &wrong, &record).status.success());
        let opened = decrypt(&lab.binary, &key, &record);
        assert!(opened.status.success());
        let mut parts = opened.stdout.splitn(2, |b| *b == b'\n');
        let header: Value = serde_json::from_slice(parts.next().unwrap()).unwrap();
        assert_eq!(header["version"], 1);
        assert_eq!(header["workspace"], lab.id);
        assert_eq!(header["slot"], "schema");
        assert_eq!(header["revision"], row["revision"]);
        assert_eq!(header["length"], DATA.len());
        let payload = parts.next().unwrap();
        assert_eq!(&payload[..DATA.len()], DATA);
        assert!(payload[DATA.len()..].iter().all(|b| *b == 0));
        records.push(record);
    }
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        &records[0],
        rustix::fs::CWD,
        &records[1],
        rustix::fs::RenameFlags::EXCHANGE,
    )
    .unwrap();
    let failed = lab.run(&["sealed", "list", "--id", &lab.id]);
    assert!(!failed.status.success() && failed.stdout.is_empty());
}
