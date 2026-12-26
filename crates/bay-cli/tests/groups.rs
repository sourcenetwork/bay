use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::{Command, Output},
};
use tempfile::TempDir;

struct Host {
    dir: TempDir,
    root: PathBuf,
}

impl Host {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = dir.path().join("state");
        let host = Self { dir, root };
        host.ok(&["init"]);
        host
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bay"))
            .env_clear()
            .env("BAY_HOME", &self.root)
            .current_dir(self.dir.path())
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn reject(&self, args: &[&str]) {
        let out = self.run(args);
        assert!(!out.status.success(), "unexpected success: {args:?}");
        assert!(out.stdout.is_empty(), "partial group response");
    }

    fn group(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(&[&["group"][..], args].concat())).unwrap()
    }

    fn enroll(&self, name: &str) -> String {
        self.ok(&["enroll", name, "--empty", "--yes"])
    }

    fn backup(&self, key: &str, archive: &str) {
        let key = self.dir.path().join(key);
        let archive = self.dir.path().join(archive);
        let args = [
            "backup",
            "space",
            "--key",
            key.to_str().unwrap(),
            "--out",
            archive.to_str().unwrap(),
        ];
        let review = self.group(&[&args[..], &["-n"]].concat());
        self.group(
            &[
                &args[..],
                &["--confirm", review["plan_id"].as_str().unwrap()],
            ]
            .concat(),
        );
    }

    fn create(&self, member: &str) -> Value {
        let plan = self.group(&["create", "space", member, "-n"]);
        self.group(&[
            "create",
            "space",
            member,
            "--confirm",
            plan["plan_id"].as_str().unwrap(),
        ])
    }
}

#[test]
fn removal_and_quarantine_are_reviewed_against_the_exact_selection() {
    let h = Host::new();
    let left = h.enroll("left");
    let right = h.enroll("right");
    let trash = |action: &str| -> Value {
        serde_json::from_str(&h.ok(&["trash", action, &left, "-n"])).unwrap()
    };
    let stale = trash("put");
    let group = h.create(&left);
    h.reject(&[
        "trash",
        "put",
        &left,
        "--confirm",
        stale["plan_id"].as_str().unwrap(),
    ]);
    h.reject(&["group", "remove", "space"]);
    let first = h.group(&["remove", "space", "-n"]);
    assert_eq!(first["previous"]["id"], group["id"]);
    let update = h.group(&["update", "space", &left, &right, "-n"]);
    h.group(&[
        "update",
        "space",
        &left,
        &right,
        "--confirm",
        update["plan_id"].as_str().unwrap(),
    ]);
    h.reject(&[
        "group",
        "remove",
        "space",
        "--confirm",
        first["plan_id"].as_str().unwrap(),
    ]);
    let put = trash("put");
    assert_eq!(put["review"]["groups"][0]["revision"], 2);
    h.reject(&["group", "memberships", "left"]);
    h.reject(&[
        "group",
        "memberships",
        "00000000-0000-0000-0000-000000000000",
    ]);
    assert_eq!(h.group(&["memberships", &left]), put["review"]["groups"]);
    h.ok(&[
        "trash",
        "put",
        &left,
        "--confirm",
        put["plan_id"].as_str().unwrap(),
    ]);
    let purge = trash("purge");
    assert_eq!(purge["review"]["groups"][0]["id"], group["id"]);
    assert_eq!(h.group(&["memberships", &left]), purge["review"]["groups"]);
    let plan = h.group(&["remove", group["id"].as_str().unwrap(), "-n"]);
    let token = plan["plan_id"].as_str().unwrap();
    assert_eq!(
        h.group(&["remove", "space", "--confirm", token])["removed"],
        group["id"]
    );
    h.reject(&[
        "trash",
        "purge",
        &left,
        "--confirm",
        purge["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(h.group(&["list"]), serde_json::json!([]));
    let new = h.create(&right);
    assert_ne!(new["id"], group["id"]);
    assert_eq!(h.group(&["memberships", &left]), serde_json::json!([]));
    assert_eq!(h.group(&["memberships", &right])[0]["id"], new["id"]);
    h.reject(&["group", "remove", "space", "--confirm", token]);
    let restore = trash("restore");
    h.ok(&[
        "trash",
        "restore",
        &left,
        "--confirm",
        restore["plan_id"].as_str().unwrap(),
    ]);
    for id in [&left, &right] {
        h.ok(&["checkpoint", "verify", "--all", "--id", id]);
    }
}

#[test]
fn cold_group_kit_recovers_every_member_or_publishes_nothing() {
    let host = Host::new();
    let base = host.dir.path();
    let left = host.enroll("source");
    let right = host.enroll("plain");
    let a = host.root.join("workspaces").join(&left);
    let b = host.root.join("workspaces").join(&right);
    let project = a.join("project");
    for args in [&["init", "-q"][..], &["read-tree", "--empty"]] {
        assert!(
            Command::new("/usr/bin/git")
                .env_clear()
                .env("HOME", base)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .current_dir(&project)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    fs::write(project.join(".gitignore"), "ignored\n").unwrap();
    fs::write(project.join("ignored"), "untracked cache").unwrap();
    assert!(
        Command::new("/usr/bin/git")
            .env_clear()
            .env("HOME", base)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&project)
            .args(["check-ignore", "-q", "ignored"])
            .status()
            .unwrap()
            .success()
    );
    fs::write(project.join("notes"), "pre-save").unwrap();
    fs::write(b.join("project/empty"), "").unwrap();
    fs::write(b.join("home/notes"), "private notes").unwrap();
    fs::create_dir(b.join("home/.ssh")).unwrap();
    fs::write(b.join("home/.ssh/fake"), "omitted").unwrap();
    host.ok(&["checkpoint", "--id", &left]);
    let history = host.ok(&["checkpoint", "list", "--id", &left]);
    let index = fs::read(project.join(".git/index")).unwrap();
    let group_plan = host.group(&["create", "team", &left, &right, "-n"]);
    let group = host.group(&[
        "create",
        "team",
        &left,
        &right,
        "--confirm",
        group_plan["plan_id"].as_str().unwrap(),
    ]);
    let archive = base.join("kit");
    let file = archive.to_str().unwrap();
    let key = base.join("key");
    let secret = key.to_str().unwrap();
    host.ok(&["keygen", secret]);
    let review = || {
        host.group(&["backup", "team", "--out", file, "--key", secret, "-n"])["plan_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let stale = review();
    fs::write(project.join("notes"), "dirty now").unwrap();
    host.reject(&[
        "group",
        "backup",
        "team",
        "--out",
        file,
        "--key",
        secret,
        "--confirm",
        &stale,
    ]);
    assert!(!archive.exists());
    let plan = review();
    let guard = fs::File::open(&b).unwrap();
    rustix::fs::flock(&guard, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    host.reject(&[
        "group",
        "backup",
        "team",
        "--out",
        file,
        "--key",
        secret,
        "--confirm",
        &plan,
    ]);
    drop(guard);
    assert!(!archive.exists());
    let result = host.group(&[
        "backup",
        "team",
        "--out",
        file,
        "--key",
        secret,
        "--confirm",
        &plan,
    ]);
    assert_eq!(result["verified"]["group"]["id"], group["id"]);
    assert_eq!(result["verified"]["projects"].as_array().unwrap().len(), 2);
    use sha2::{Digest, Sha256};
    let pin = result["backup_sha256"].as_str().unwrap();
    assert_eq!(
        pin,
        format!("{:x}", Sha256::digest(fs::read(&archive).unwrap()))
    );
    assert_eq!(host.ok(&["checkpoint", "list", "--id", &left]), history);
    fs::rename(&host.root, base.join("unavailable")).unwrap();
    let recovered = base.join("recovery");
    let dest = recovered.to_str().unwrap();
    let damaged = base.join("truncated");
    fs::copy(&archive, &damaged).unwrap();
    fs::File::options()
        .write(true)
        .open(&damaged)
        .unwrap()
        .set_len(archive.metadata().unwrap().len() - 1)
        .unwrap();
    host.reject(&[
        "import",
        "--key",
        secret,
        "--out",
        dest,
        damaged.to_str().unwrap(),
    ]);
    assert!(!recovered.exists());
    let verified: Value =
        serde_json::from_str(&host.ok(&["verify", "--key", secret, file])).unwrap();
    assert_eq!(verified, result["verified"]);
    host.reject(&[
        "import",
        "--key",
        secret,
        "--sha256",
        &"0".repeat(64),
        "--out",
        dest,
        file,
    ]);
    assert!(!recovered.exists());
    host.ok(&[
        "import", "--key", secret, "--sha256", pin, "--out", dest, file,
    ]);
    host.reject(&["import", "--key", secret, "--out", dest, file]);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(recovered.join("group.json")).unwrap()).unwrap(),
        verified["group"]
    );
    let first = recovered.join(&left);
    let second = recovered.join(&right);
    assert_eq!(fs::read(first.join("project/.git/index")).unwrap(), index);
    assert_eq!(
        fs::read_to_string(first.join("project/notes")).unwrap(),
        "dirty now"
    );
    assert_eq!(
        fs::read_to_string(first.join("project/ignored")).unwrap(),
        "untracked cache"
    );
    assert_eq!(
        fs::read_to_string(second.join("home/notes")).unwrap(),
        "private notes"
    );
    assert!(!second.join("home/.ssh").exists());
    assert_eq!(fs::metadata(second.join("project/empty")).unwrap().len(), 0);
    assert_eq!(bay_history::list(&first).unwrap().len(), 2);
    for p in bay_history::list(&first).unwrap() {
        bay_history::verify(&first, &p.id).unwrap();
    }
    assert!(!host.root.exists());
}

#[test]
fn cold_check_does_not_follow_replaced_working_directory() {
    let h = Host::new();
    let id = h.enroll("shell");
    let ws = h.root.join("workspaces").join(&id);
    let cwd = ws.join("project/private-cwd");
    fs::create_dir(&cwd).unwrap();
    let prefs = ws.join("bay.toml");
    let mut source = fs::read_to_string(&prefs).unwrap();
    source.push_str("\n[entry]\nkind='shell'\ncwd='project:/private-cwd'\n");
    fs::write(prefs, source).unwrap();
    let review = h.ok(&["config", "refresh", "--id", &id, "-n"]);
    let plan = review
        .split_once("Review ID: ")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap();
    h.ok(&["config", "refresh", "--id", &id, "--confirm", plan]);
    h.create(&id);
    let check = || h.group(&["check", "space"]);
    assert_eq!(check()["ok"], true);
    fs::rename(&cwd, ws.join("project/moved")).unwrap();
    assert_eq!(check()["members"][0]["blocked"], "cwd_unavailable");
    std::os::unix::fs::symlink("moved", &cwd).unwrap();
    let report = check();
    assert_eq!(report["members"][0]["blocked"], "cwd_unavailable");
    assert!(!report.to_string().contains("private-cwd"));
    assert!(cwd.is_symlink());
}

#[test]
fn group_check_requires_writable_omp_state_before_the_first_turn() {
    let h = Host::new();
    let id = h.ok(&[
        "enroll",
        "agent",
        "--empty",
        "--entry",
        "omp",
        "--omp-binary",
        "/usr/bin/true",
        "--yes",
    ]);
    h.create(&id);
    let ws = h.root.join("workspaces").join(id);
    let agent = ws.join("home/.omp/agent");
    let sessions = agent.join("sessions");
    let markers = agent.join("terminal-sessions");
    let check = || h.group(&["check", "space"]);
    let blocked = || {
        let report = check();
        assert_eq!(report["ok"], false);
        assert_eq!(report["members"][0]["blocked"], "conversation_unavailable");
        assert!(!report.to_string().contains(".omp"));
        assert!(!ws.join("entry-omp.json").exists() && !ws.join("control.sock").exists());
    };
    assert_eq!(check()["ok"], true);
    fs::create_dir_all(&agent).unwrap();
    fs::write(&sessions, "not a directory").unwrap();
    blocked();
    assert_eq!(fs::read_to_string(&sessions).unwrap(), "not a directory");
    fs::remove_file(&sessions).unwrap();
    if !rustix::process::geteuid().is_root() {
        for path in [&agent, &markers, &sessions] {
            fs::create_dir_all(path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o500)).unwrap();
            blocked();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(check()["ok"], true);
            assert_eq!(fs::read_dir(path).unwrap().count(), 0);
        }
        let bucket = sessions.join("--work-repo--");
        fs::write(&bucket, "not a directory").unwrap();
        blocked();
        fs::remove_file(&bucket).unwrap();
        fs::create_dir(&bucket).unwrap();
        fs::set_permissions(&bucket, fs::Permissions::from_mode(0o500)).unwrap();
        blocked();
        fs::set_permissions(&bucket, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&sessions, fs::Permissions::from_mode(0o500)).unwrap();
        assert_eq!(check()["ok"], true);
        fs::set_permissions(&sessions, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(fs::read_dir(bucket).unwrap().count(), 0);
    }
}

#[test]
fn group_check_requires_resolvable_tools_without_starting_or_repairing_them() {
    let h = Host::new();
    let id = h.ok(&[
        "enroll",
        "agent",
        "--empty",
        "--entry",
        "pi",
        "--pi-binary",
        "/usr/bin/true",
        "--yes",
    ]);
    h.create(&id);
    let check = || h.group(&["check", "space"]);
    let initial = check();
    assert_eq!(initial["ok"], true);
    let ws = h.root.join("workspaces").join(id);
    let descriptor = ws.join("tools/pi");
    let pin: Value = serde_json::from_slice(&fs::read(&descriptor).unwrap()).unwrap();
    let object = h
        .root
        .join("tool-store")
        .join(pin["sha256"].as_str().unwrap());
    let hidden = h.dir.path().join("withheld");
    for file in [&object, &descriptor] {
        fs::rename(file, &hidden).unwrap();
        let failed = check();
        assert_eq!(failed["ok"], false);
        assert_eq!(failed["members"][0]["blocked"], "tool_unavailable");
        assert!(!failed.to_string().contains(pin["sha256"].as_str().unwrap()));
        assert!(!file.exists() && !ws.join("scope").exists());
        fs::rename(&hidden, file).unwrap();
        assert_eq!(check(), initial);
    }
    fs::rename(&object, &hidden).unwrap();
    fs::copy("/usr/bin/false", &object).unwrap();
    fs::set_permissions(&object, fs::Permissions::from_mode(0o500)).unwrap();
    assert_eq!(check()["members"][0]["blocked"], "tool_unavailable");
}

#[test]
fn group_check_reports_every_member_and_never_repairs_bad_history() {
    let host = Host::new();
    let a = host.enroll("alpha");
    let b = host.enroll("beta");
    let ws = host.root.join("workspaces").join(&a);
    fs::write(ws.join("project/private-note"), "not in reports").unwrap();
    host.ok(&["checkpoint", "--id", &a]);
    let preview = host.group(&["create", "team", &a, &b, "-n"]);
    host.group(&[
        "create",
        "team",
        &a,
        &b,
        "--confirm",
        preview["plan_id"].as_str().unwrap(),
    ]);
    let check = || host.group(&["check", "team"]);
    let initial = check();
    assert_eq!(initial["ok"], true);
    let first = usize::from(a > b);
    assert_eq!(initial["members"][first]["verified_points"], 2);
    let held = fs::File::open(&ws).unwrap();
    rustix::fs::flock(&held, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    assert_eq!(check()["members"][first]["blocked"], "busy_or_unavailable");
    drop(held);
    let object = fs::read_dir(ws.join("history/objects"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let hidden = host.dir.path().join("saved");
    fs::rename(&object, &hidden).unwrap();
    let damaged = check();
    assert_eq!(damaged["ok"], false);
    assert!(damaged["members"][first]["verified_points"].is_null());
    assert_eq!(damaged["members"][1 - first]["ok"], true);
    assert!(!damaged.to_string().contains("private-note"));
    assert!(!object.exists());
    fs::rename(hidden, object).unwrap();
    assert_eq!(check(), initial);
    let settings = ws.join("bay.toml");
    let text = fs::read_to_string(&settings).unwrap();
    fs::write(&settings, format!("{text}\n# unapproved revision\n")).unwrap();
    assert_eq!(check()["members"][first]["settings_current"], false);
    fs::write(&settings, text).unwrap();
    fs::rename(&ws, host.dir.path().join("absent")).unwrap();
    let missing = check();
    assert_eq!(missing["members"][first]["blocked"], "unavailable");
    assert_eq!(missing["members"][1 - first]["ok"], true);
}

#[test]
fn inherited_drift_invalidates_the_entire_group_backup_without_installing_changes() {
    let host = Host::new();
    let base = host.dir.path();
    let vim = base.join("vimrc");
    let publish = |text: &str| {
        fs::write(&vim, text).unwrap();
        let diff = host.ok(&[
            "profile",
            "diff-file",
            "--channel",
            "editor",
            "--mode",
            "managed",
            "--to",
            ".vimrc",
            vim.to_str().unwrap(),
        ]);
        host.ok(&[
            "profile",
            "publish",
            "--channel",
            "editor",
            "--approve-scope",
            diff.split_whitespace().last().unwrap(),
        ]);
    };
    publish("set number\n");
    let a = host.enroll("plain");
    let b = host.ok(&[
        "enroll",
        "follow",
        "--empty",
        "--profile",
        "editor",
        "--yes",
    ]);
    let member = host.root.join("workspaces").join(&b);
    let locked = fs::read(member.join("bay.lock")).unwrap();
    let create = host.group(&["create", "space", &a, &b, "-n"]);
    host.group(&[
        "create",
        "space",
        &a,
        &b,
        "--confirm",
        create["plan_id"].as_str().unwrap(),
    ]);
    host.ok(&["keygen", "key"]);
    let key = base.join("key");
    let kit = base.join("kit");
    let args = [
        "group",
        "backup",
        "space",
        "--key",
        key.to_str().unwrap(),
        "--out",
        kit.to_str().unwrap(),
    ];
    let preview = [&args[..], &["-n"]].concat();
    let plan: Value = serde_json::from_str(&host.ok(&preview)).unwrap();
    let confirm = [&args[..], &["--confirm", plan["plan_id"].as_str().unwrap()]].concat();
    let refused = || {
        assert_eq!(host.group(&["check", "space"])["ok"], false);
        host.reject(&preview);
        host.reject(&confirm);
        assert!(!kit.exists());
        assert_eq!(fs::read(member.join("bay.lock")).unwrap(), locked);
        assert_eq!(
            fs::read_to_string(member.join("home/.vimrc")).unwrap(),
            "set number\n"
        );
    };
    let defaults = host.root.join("defaults.toml");
    fs::write(&defaults, "[checkpoints]\non_open=true\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    refused();
    fs::write(&defaults, "not valid toml").unwrap();
    refused();
    fs::remove_file(defaults).unwrap();
    assert_eq!(host.group(&["check", "space"])["ok"], true);
    publish("set nonumber\n");
    refused();
}

#[test]
fn group_backup_refuses_bound_shortcuts_and_changed_key_revision() {
    let host = Host::new();
    let id = host.enroll("one");
    host.create(&id);
    let base = host.dir.path();
    let shortcut = base.join("shortcut");
    fs::create_dir(&shortcut).unwrap();
    fs::set_permissions(&shortcut, fs::Permissions::from_mode(0o700)).unwrap();
    let remap = ["remap", "--id", &id, shortcut.to_str().unwrap()];
    let preview: Value = serde_json::from_str(&host.ok(&[&remap[..], &["-n"]].concat())).unwrap();
    host.ok(&[
        &remap[..],
        &["--confirm", preview["plan_id"].as_str().unwrap()],
    ]
    .concat());
    host.ok(&["keygen", "key"]);
    host.ok(&["keygen", "shortcut/key"]);
    let key = base.join("key");
    let archive = base.join("kit");
    for (secret, path) in [
        (shortcut.join("key"), archive.clone()),
        (key.clone(), shortcut.join("kit")),
    ] {
        host.reject(&[
            "group",
            "backup",
            "space",
            "--key",
            secret.to_str().unwrap(),
            "--out",
            path.to_str().unwrap(),
            "-n",
        ]);
        assert!(!path.exists());
    }
    let args = [
        "backup",
        "space",
        "--key",
        key.to_str().unwrap(),
        "--out",
        archive.to_str().unwrap(),
    ];
    let plan = host.group(&[&args[..], &["-n"]].concat());
    fs::rename(shortcut.join("key"), &key).unwrap();
    host.reject(
        &[
            &["group"][..],
            &args,
            &["--confirm", plan["plan_id"].as_str().unwrap()],
        ]
        .concat(),
    );
    assert!(!archive.exists());
}

#[test]
fn whole_group_fork_publishes_one_independent_offline_registry() {
    use sha2::{Digest, Sha256};
    let host = Host::new();
    let left = host.enroll("left");
    let right = host.enroll("right");
    host.create(&left);
    let change = host.group(&["update", "space", &left, &right, "-n"]);
    let group = host.group(&[
        "update",
        "space",
        &left,
        &right,
        "--confirm",
        change["plan_id"].as_str().unwrap(),
    ]);
    for id in [&left, &right] {
        let ws = host.root.join("workspaces").join(id);
        fs::write(ws.join("home/note"), id).unwrap();
        host.ok(&["checkpoint", "--id", id]);
        fs::write(ws.join("project/work"), id).unwrap();
    }
    let base = host.dir.path();
    host.ok(&["keygen", "key"]);
    host.backup("key", "kit");
    let digest = format!("{:x}", Sha256::digest(fs::read(base.join("kit")).unwrap()));
    let old_owner = fs::read(host.root.join("owner")).unwrap();
    fs::rename(&host.root, base.join("lost")).unwrap();
    let key = base.join("key");
    let output = base.join("fresh");
    let args = [
        "group",
        "fork",
        "--key",
        key.to_str().unwrap(),
        "--out",
        output.to_str().unwrap(),
        "kit",
        "--sha256",
        &digest,
    ];
    let preview =
        || serde_json::from_str::<Value>(&host.ok(&[&args[..], &["-n"]].concat())).unwrap();
    for name in [
        "locked.bay-vault",
        "locked.bay-vault.cipher",
        "locked.bay-vault/nested",
        "locked.bay-vault.cipher/nested",
    ] {
        let dest = base.join(name);
        if dest.parent() != Some(base) {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(dest.parent().unwrap())
                .unwrap();
        }
        let mut invalid = args;
        invalid[5] = dest.to_str().unwrap();
        host.reject(&[&invalid[..], &["-n"]].concat());
        assert!(!dest.exists());
    }
    let plan = preview();
    assert_eq!(plan["review"]["source_group"], group["id"]);
    assert_eq!(plan["review"]["members"].as_array().unwrap().len(), 2);
    assert!(!output.exists() && !host.root.exists());
    host.reject(
        &[
            &args[..],
            &[
                "--defer-images",
                "--confirm",
                plan["plan_id"].as_str().unwrap(),
            ],
        ]
        .concat(),
    );
    assert!(!output.exists());
    let confirm = |review: &Value| {
        host.run(
            &[
                &args[..],
                &["--confirm", review["plan_id"].as_str().unwrap()],
            ]
            .concat(),
        )
    };
    fs::rename(&key, base.join("original")).unwrap();
    fs::copy(base.join("original"), &key).unwrap();
    assert!(!confirm(&plan).status.success());
    host.reject(&[&args[..8], &[&"0".repeat(64), "-n"]].concat());
    assert!(!output.exists());
    let review = preview();
    let result = confirm(&review);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let receipt: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(receipt["writer_transfer"], false);
    assert_ne!(receipt["group"], group["id"]);
    assert_ne!(fs::read(output.join("owner")).unwrap(), old_owner);
    assert!(!confirm(&review).status.success());
    assert!(!host.root.exists());
    let restored = Host {
        root: output,
        dir: host.dir,
    };
    let proof = [
        "receipt",
        "--plan-id",
        review["plan_id"].as_str().unwrap(),
        "--sha256",
        &digest,
    ];
    assert_eq!(restored.group(&proof), receipt);
    restored.reject(&[
        "group",
        "receipt",
        "--plan-id",
        proof[2],
        "--sha256",
        &"0".repeat(64),
    ]);
    restored.reject(&[
        "group",
        "receipt",
        "--plan-id",
        plan["plan_id"].as_str().unwrap(),
        "--sha256",
        &digest,
    ]);
    let inventory = restored.group(&["show", "space"]);
    assert_eq!(inventory["id"], receipt["group"]);
    assert_eq!(inventory["members"].as_array().unwrap().len(), 2);
    for item in receipt["members"].as_array().unwrap() {
        let id = item["id"].as_str().unwrap();
        let old = item["source"].as_str().unwrap();
        assert_ne!(id, old);
        let ws = restored.root.join("workspaces").join(id);
        let plan: Value = serde_json::from_str(&restored.ok(&["plan", "--id", id])).unwrap();
        assert_eq!(plan["network"], "off");
        assert_eq!(plan["entry_kind"], "shell");
        assert_eq!(fs::read_to_string(ws.join("home/note")).unwrap(), old);
        assert_eq!(fs::read_to_string(ws.join("project/work")).unwrap(), old);
        let ancestry: Value =
            serde_json::from_str(&restored.ok(&["ancestry", "--id", id])).unwrap();
        assert_eq!(ancestry["points"].as_array().unwrap().len(), 2);
        restored.ok(&["checkpoint", "verify", "origin", "--id", id]);
    }
    let first = receipt["members"][0]["id"].as_str().unwrap();
    let second = receipt["members"][1]["id"].as_str().unwrap();
    let member_file = |id: &str| restored.root.join("workspaces").join(id).join("fork.json");
    let original = fs::read(member_file(first)).unwrap();
    fs::copy(member_file(second), member_file(first)).unwrap();
    let reject = || restored.reject(&[&["group"][..], &proof].concat());
    reject();
    fs::write(member_file(first), original).unwrap();
    assert_eq!(restored.group(&proof), receipt);
    let update = restored.group(&["update", "space", first, "-n"]);
    restored.group(&[
        "update",
        "space",
        first,
        "--confirm",
        update["plan_id"].as_str().unwrap(),
    ]);
    reject();
}

#[test]
fn group_rekey_retains_membership_and_private_state() {
    let h = Host::new();
    let base = h.dir.path();
    let id = h.enroll("one");
    let group = h.create(&id);
    fs::write(
        h.root.join("workspaces").join(&id).join("home/note"),
        "remember",
    )
    .unwrap();
    for name in ["old", "new"] {
        h.ok(&["keygen", base.join(name).to_str().unwrap()]);
    }
    h.backup("old", "kit");
    h.backup("old", "other");
    let receipt = |key: &str, name: &str| {
        serde_json::from_str::<Value>(&h.ok(&["verify", "--key", key, "--receipt", name])).unwrap()
    };
    let initial = receipt("old", "kit");
    let pin = initial["backup_sha256"].as_str().unwrap();
    assert_eq!(initial["verified"], receipt("old", "other")["verified"]);
    h.reject(&[
        "verify",
        "--key",
        "old",
        "--receipt",
        "--sha256",
        pin,
        "other",
    ]);
    h.reject(&[
        "rekey",
        "--key",
        "old",
        "--new-key",
        "new",
        "--out",
        "rotated",
        "--sha256",
        pin,
        "other",
    ]);
    assert!(!base.join("rotated").exists());
    let result: Value = serde_json::from_str(&h.ok(&[
        "rekey",
        "--key",
        "old",
        "--new-key",
        "new",
        "--out",
        "rotated",
        "--sha256",
        pin,
        "kit",
    ]))
    .unwrap();
    assert_eq!(result["group"]["id"], group["id"]);
    assert_eq!(result["group"]["members"][0], id);
    h.reject(&["verify", "--key", "old", "rotated"]);
    let rotated = receipt("new", "rotated");
    assert_eq!(rotated["verified"], initial["verified"]);
    assert_ne!(rotated["backup_sha256"], pin);
    h.ok(&[
        "import",
        "--key",
        "new",
        "--out",
        "recovered",
        "--sha256",
        rotated["backup_sha256"].as_str().unwrap(),
        "rotated",
    ]);
    assert_eq!(
        fs::read_to_string(base.join("recovered").join(id).join("home/note")).unwrap(),
        "remember"
    );
}

#[test]
fn single_member_kit_still_requires_selection_and_is_not_a_single_backup() {
    let host = Host::new();
    let id = host.enroll("alone");
    host.create(&id);
    host.ok(&["keygen", "key"]);
    host.backup("key", "kit");
    host.ok(&["export", "--id", &id, "--key", "key", "--out", "single"]);
    let fork = ["fork", "copy", "--key", "key"];
    host.reject(&[&fork[..], &["kit", "-n"]].concat());
    host.reject(&[&fork[..], &["--member", "alone", "kit", "-n"]].concat());
    host.reject(&[&fork[..], &["--member", &id, "single", "-n"]].concat());
    let member = [&fork[..], &["--member", &id, "kit"]].concat();
    let review: Value = serde_json::from_str(&host.ok(&[&member[..], &["-n"]].concat())).unwrap();
    let plan = review["plan_id"].as_str().unwrap();
    host.reject(&[&fork[..], &["single", "--confirm", plan]].concat());
    let single: Value =
        serde_json::from_str(&host.ok(&[&fork[..], &["single", "-n"]].concat())).unwrap();
    let copy = host.ok(&[
        &fork[..],
        &["single", "--confirm", single["plan_id"].as_str().unwrap()],
    ]
    .concat());
    assert_ne!(copy, id);
    assert_eq!(host.group(&["show", "space"])["members"][0]["id"], id);
}

#[test]
fn group_fork_binds_the_whole_kit_but_restores_only_the_selected_draft() {
    let host = Host::new();
    let base = host.dir.path();
    let mut ids = [host.enroll("one"), host.enroll("two")];
    ids.sort();
    let [selected, peer] = &ids;
    let ws = host.root.join("workspaces").join(selected);
    let other = host.root.join("workspaces").join(peer);
    fs::write(ws.join("project/note"), "saved").unwrap();
    host.ok(&["checkpoint", "--id", selected]);
    fs::write(ws.join("project/note"), "current").unwrap();
    fs::write(ws.join("home/note"), "private").unwrap();
    // Force a later frame containing only unselected data.
    fs::write(other.join("project/peer-only"), vec![7; 600_000]).unwrap();
    host.ok(&["keygen", "key"]);
    host.ok(&["keygen", "other-key"]);
    host.create(selected);
    host.backup("key", "older");
    let change = host.group(&["update", "space", selected, peer, "-n"]);
    let group = host.group(&[
        "update",
        "space",
        selected,
        peer,
        "--confirm",
        change["plan_id"].as_str().unwrap(),
    ]);
    host.backup("key", "kit");
    host.backup("other-key", "rekeyed");
    fs::write(other.join("home/changed"), "unselected edit").unwrap();
    host.backup("key", "edited");
    let missing = uuid::Uuid::nil().to_string();
    fs::rename(&host.root, base.join("source")).unwrap();
    host.ok(&["init"]);

    let key = base.join("key");
    let kit = base.join("kit");
    let member = Some(uuid::Uuid::parse_str(selected).unwrap());
    let (scratch, _, _) = bay_transfer::import_fork(&host.root, &key, &kit, member).unwrap();
    let staged = scratch.path().to_owned();
    assert_eq!(staged.parent(), Some(host.root.as_path()));
    assert!(staged.join(selected).is_dir());
    assert!(!staged.join(peer).exists());
    assert!(!staged.join("group.json").exists());
    drop(scratch);
    assert!(!staged.exists());
    let mut damaged = fs::read(&kit).unwrap();
    let tail = damaged.len() - 100;
    damaged[tail] ^= 1;
    fs::write(base.join("damaged"), damaged).unwrap();

    let args = [
        "fork",
        "recovered",
        "--key",
        "key",
        "--member",
        selected,
        "kit",
    ];
    let review: Value = serde_json::from_str(&host.ok(&[&args[..], &["-n"]].concat())).unwrap();
    let receipt = &review["fork"];
    assert_eq!(receipt["source"], *selected);
    assert_eq!(receipt["group"]["id"], group["id"]);
    assert_eq!(receipt["group"]["revision"], group["revision"]);
    assert_eq!(receipt["writer_transfer"], false);
    assert!(!review.to_string().contains(peer));
    let plan = review["plan_id"].as_str().unwrap();
    host.reject(&["fork", "recovered", "--key", "key", "kit", "-n"]);
    host.reject(&[&args[..5], &[&missing, "kit", "-n"]].concat());
    host.reject(&[&args[..6], &["damaged", "-n"]].concat());
    for (secret, id, file) in [
        ("key", &missing, "kit"),
        ("key", peer, "kit"),
        ("key", selected, "older"),
        ("key", selected, "edited"),
        ("other-key", selected, "kit"),
        ("other-key", selected, "rekeyed"),
        ("key", selected, "damaged"),
    ] {
        host.reject(&[
            "fork",
            "recovered",
            "--key",
            secret,
            "--member",
            id,
            file,
            "--confirm",
            plan,
        ]);
    }
    assert_eq!(host.ok(&["list", "--json"]), "[]");
    let new = host.ok(&[&args[..], &["--confirm", plan]].concat());
    assert_ne!(&new, selected);
    assert_ne!(&new, peer);
    assert_eq!(host.group(&["list"]), serde_json::json!([]));
    let restored = host.root.join("workspaces").join(&new);
    let cfg: Value = serde_json::from_str(&host.ok(&["plan", &new])).unwrap();
    assert_eq!(cfg["mode"], "copy");
    assert_eq!(cfg["barrier"], "process");
    assert_eq!(cfg["network"], "off");
    assert_eq!(cfg["entry_kind"], "shell");
    assert!(cfg["binding"].is_null());
    assert_eq!(fs::read(restored.join("project/note")).unwrap(), b"current");
    assert_eq!(fs::read(restored.join("home/note")).unwrap(), b"private");
    assert!(!restored.join("project/peer-only").exists());
    assert!(!restored.join("ancestry").join(peer).exists());
    assert_eq!(bay_history::list(&restored).unwrap().len(), 1);
    let ancestry: Value = serde_json::from_str(&host.ok(&["ancestry", "--id", &new])).unwrap();
    assert_eq!(ancestry["source"], *selected);
    let point = ancestry["points"][0]["id"].as_str().unwrap();
    let out = base.join("point");
    fs::create_dir(&out).unwrap();
    fs::set_permissions(&out, fs::Permissions::from_mode(0o700)).unwrap();
    host.ok(&[
        "ancestry",
        "--id",
        &new,
        point,
        "--out",
        out.to_str().unwrap(),
    ]);
    assert_eq!(fs::read(out.join("note")).unwrap(), b"saved");
    fs::write(restored.join("project/note"), "fork edit").unwrap();
    let original = base.join("source/workspaces").join(selected);
    assert_eq!(fs::read(original.join("project/note")).unwrap(), b"current");
}

#[test]
fn rename_preserves_membership_but_invalidates_review() {
    let host = Host::new();
    let id = host.enroll("atlas");
    let plan = host.group(&["create", "space", "atlas", &id, "--dry-run"]);
    assert_eq!(host.group(&["list"]), serde_json::json!([]));
    host.ok(&["rename", "renamed", "--id", &id]);
    host.reject(&[
        "group",
        "create",
        "space",
        &id,
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    let reviewed = host.group(&["create", "space", &id, "renamed", "-n"]);
    let group = host.group(&[
        "create",
        "space",
        &id,
        "--confirm",
        reviewed["plan_id"].as_str().unwrap(),
    ]);
    let group_id = group["id"].as_str().unwrap();
    assert_eq!(group["members"].as_array().unwrap().len(), 1);
    host.ok(&["rename", "final", "--id", &id]);
    host.enroll("renamed");
    let shown = host.group(&["show", group_id]);
    assert_eq!(shown["members"][0]["id"], id);
    assert_eq!(shown["members"][0]["name"], "final");
    assert_eq!(shown["revision"], 1);
    assert_eq!(
        shown["members"][0]["dependencies"],
        group["members"][0]["dependencies"]
    );
    assert_eq!(host.group(&["list"])[0], shown);
}

#[test]
fn replacement_binds_exact_set_and_prior_revision() {
    let host = Host::new();
    let left = host.enroll("left");
    let right = host.enroll("right");
    let group = host.create("left");
    let gid = group["id"].as_str().unwrap();
    let plan = host.group(&["update", gid, "left", "right", "-n"]);
    let approval = plan["plan_id"].as_str().unwrap();
    host.reject(&["group", "update", gid, "right", "--confirm", approval]);
    let updated = host.group(&["update", "space", &right, &left, "--confirm", approval]);
    assert_eq!(updated["id"], gid);
    assert_eq!(updated["revision"], 2);
    assert_eq!(updated["members"].as_array().unwrap().len(), 2);
    let remove = host.group(&["update", gid, &left, "-n"]);
    let back = host.group(&[
        "update",
        gid,
        &left,
        "--confirm",
        remove["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(back["revision"], 3);
    host.reject(&["group", "update", gid, &left, &right, "--confirm", approval]);
    assert_eq!(host.group(&["show", gid]), back);
}

#[test]
fn a_missing_member_blocks_confirmation_until_explicitly_removed() {
    let host = Host::new();
    let id = host.enroll("old");
    let other = host.enroll("other");
    host.create("old");
    let plan = host.group(&["update", "space", &id, &other, "-n"]);
    fs::rename(
        host.root.join("workspaces").join(&id),
        host.dir.path().join("removed"),
    )
    .unwrap();
    host.reject(&[
        "group",
        "update",
        "space",
        &id,
        &other,
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    let broken = host.group(&["show", "space"]);
    assert_eq!(broken["members"][0]["status"], "unavailable");
    assert_eq!(broken["members"][0]["id"], id);
    let change = host.group(&["update", "space", &other, "-n"]);
    assert_eq!(change["previous"]["members"][0], id);
    let repaired = host.group(&[
        "update",
        "space",
        &other,
        "--confirm",
        change["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(repaired["members"][0]["id"], other);
}

#[test]
fn shared_exchange_references_are_redacted_and_not_a_writer_census() {
    let host = Host::new();
    let source = host.dir.path().join("private-original");
    fs::create_dir(&source).unwrap();
    for name in ["alpha", "beta"] {
        host.ok(&[
            "enroll",
            name,
            "--from",
            source.to_str().unwrap(),
            "--allow-exchange",
            "--quiesced",
            "--yes",
        ]);
    }
    let review = host.group(&["create", "both", "alpha", "beta", "-n"]);
    let proposed = &review["proposed"];
    assert!(!review.to_string().contains("private-original"));
    assert_eq!(proposed["writer_closure"], "unknown");
    assert_eq!(proposed["move_supported"], false);
    let original = |i: usize| {
        let deps = proposed["members"][i]["dependencies"].as_array().unwrap();
        let edge = deps.iter().find(|d| d["kind"] == "original").unwrap();
        assert_eq!(edge["access"], "reviewed_exchange");
        edge["resource_id"].as_str().unwrap()
    };
    assert_eq!(original(0), original(1));
}

#[test]
fn writer_review_distinguishes_nested_targets_from_private_copies() {
    let h = Host::new();
    let parent = h.dir.path().join("private-root");
    let sub = parent.join("nested");
    let sibling = h.dir.path().join("private-root-2");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir(&sibling).unwrap();
    let enroll = |name, path: &std::path::Path| {
        h.ok(&[
            "enroll",
            name,
            "--from",
            path.to_str().unwrap(),
            "--quiesced",
            "--allow-exchange",
            "--yes",
        ])
    };
    let first = enroll("one", &parent);
    let second = enroll("external-writer", &sub);
    enroll("unrelated", &sibling);
    h.ok(&[
        "enroll",
        "private",
        "--from",
        parent.to_str().unwrap(),
        "--quiesced",
        "--yes",
    ]);
    h.create(&first);
    let single = h.group(&["writers", "space"]);
    assert_eq!(single["writers"][0]["outside_selection"], 1);
    assert_eq!(single["writer_closure"], "outside_selection");
    assert_eq!(single["writers"][0]["root_observed"], true);
    let raw = single.to_string();
    for forbidden in [&second[..], "external-writer", "private-root", "unrelated"] {
        assert!(!raw.contains(forbidden));
    }
    let review = h.group(&["update", "space", &first, &second, "-n"]);
    h.group(&[
        "update",
        "space",
        &first,
        &second,
        "--confirm",
        review["plan_id"].as_str().unwrap(),
    ]);
    let both = h.group(&["writers", "space"]);
    assert_eq!(both["revision"], 2);
    assert_eq!(both["writer_closure"], "unknown");
    assert_eq!(both["move_supported"], false);
    for i in 0..2 {
        assert_eq!(
            both["writers"][i]["shared_with"][0],
            both["writers"][1 - i]["member"]
        );
        assert_eq!(both["writers"][i]["outside_selection"], 0);
    }
    fs::rename(&sub, parent.join("missing")).unwrap();
    assert_eq!(h.group(&["writers", "space"])["roots_complete"], false);
    fs::write(
        h.root.join("workspaces").join(&second).join("bay.lock"),
        "not a lock",
    )
    .unwrap();
    h.reject(&["group", "writers", "space"]);
}

#[test]
fn foreign_members_and_missing_private_roots_block_publication() {
    let host = Host::new();
    let id = host.enroll("one");
    let ws = host.root.join("workspaces").join(&id);
    let plan = host.group(&["create", "space", &id, "-n"]);
    let approve = [
        "group",
        "create",
        "space",
        &id,
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ];
    fs::rename(ws.join("home"), ws.join("lost")).unwrap();
    host.reject(&approve);
    fs::rename(ws.join("lost"), ws.join("home")).unwrap();
    let lock = ws.join("bay.lock");
    let mut cfg: toml::Table = toml::from_str(&fs::read_to_string(&lock).unwrap()).unwrap();
    cfg.insert("owner".into(), "other".into());
    fs::write(lock, toml::to_string(&cfg).unwrap()).unwrap();
    host.reject(&approve);
    assert_eq!(host.group(&["list"]), serde_json::json!([]));
}
