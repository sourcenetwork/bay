use serde_json::Value;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    src: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        Self::in_dir(tempfile::tempdir().unwrap())
    }

    fn in_dir(dir: TempDir) -> Self {
        let root = dir.path().join("state");
        let src = dir.path().join("source");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("hello"), "original").unwrap();
        let fixture = Self {
            _dir: dir,
            root,
            src,
        };
        fixture.ok(&["init"]);
        fixture
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bay"))
            .env_clear()
            .env("BAY_HOME", &self.root)
            .current_dir(&self.src)
            .args(args)
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> String {
        let result = self.run(args);
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    }
    fn bad(&self, args: &[&str]) {
        let result = self.run(args);
        assert!(!result.status.success(), "unexpected success: {args:?}");
    }
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }
    fn enroll(&self) -> PathBuf {
        let id = self.ok(&[
            "enroll",
            "demo",
            "--from",
            ".",
            "--quiesced",
            "--yes",
            "--allow-exchange",
        ]);
        self.root.join("workspaces").join(id)
    }
}

#[test]
fn compression_changes_only_new_approved_objects_and_keeps_mixed_history_readable() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let file = |byte| vec![byte; 65536];
    fs::write(f.src.join("hello"), file(1)).unwrap();
    let ws = f.enroll();
    let objects = ws.join("history/objects");
    let stored = |byte| {
        fs::metadata(objects.join(format!("{:x}", Sha256::digest(file(byte)))))
            .unwrap()
            .len()
    };
    let initial = stored(1);
    assert!(initial < 1024);
    let prefs = ws.join("bay.toml");
    let original = read(&prefs);
    let write = |mode: &str| {
        fs::write(
            &prefs,
            format!("{original}\n[checkpoints]\ncompression='{mode}'\n"),
        )
        .unwrap()
    };
    write("fast");
    f.bad(&["config", "refresh", "-n"]);
    write("off");
    let change = f.json(&["config", "explain", "checkpoints.compression"]);
    assert_eq!(change["active"], "auto");
    assert_eq!(change["candidate"], "off");
    assert_eq!(change["without_override"]["value"], "auto");
    let project = ws.join("project");
    fs::write(project.join("second"), file(2)).unwrap();
    f.ok(&["checkpoint"]);
    assert!(stored(2) < 1024);
    let adopt = || {
        let preview = f.ok(&["config", "refresh", "-n"]);
        let hash = preview
            .split_once("Review ID: ")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap();
        f.ok(&["config", "refresh", "--confirm", hash]);
    };
    adopt();
    fs::write(project.join("third"), file(3)).unwrap();
    f.ok(&["checkpoint"]);
    assert_eq!(stored(1), initial);
    assert!(stored(3) >= 65536);
    write("auto");
    adopt();
    fs::write(project.join("fourth"), file(4)).unwrap();
    f.ok(&["checkpoint"]);
    assert!(stored(4) < 1024 && stored(3) >= 65536);
    f.ok(&["checkpoint", "verify", "--all"]);
    let dest = f._dir.path().join("recovered");
    fs::set_permissions(f._dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let points = f.json(&["checkpoint", "list"]);
    f.ok(&[
        "checkpoint",
        "extract",
        points[0]["id"].as_str().unwrap(),
        "--out",
        dest.to_str().unwrap(),
    ]);
    assert_eq!(fs::read(dest.join("third")).unwrap(), file(3));
    assert_eq!(fs::read(dest.join("fourth")).unwrap(), file(4));
}

#[test]
fn file_deduplication_uses_only_approved_settings_and_restores_offline() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let parent = f._dir.path();
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    let data = vec![23; (1 << 20) + 19];
    fs::write(f.src.join("large"), &data).unwrap();
    let ws = f.enroll();
    let prefs = ws.join("bay.toml");
    let initial = read(&prefs);
    let write = |value: &str| {
        fs::write(
            &prefs,
            format!("{initial}\n[checkpoints]\ndeduplication='{value}'\n"),
        )
        .unwrap()
    };
    write("unknown");
    f.bad(&["config", "refresh", "-n"]);
    write("file");
    let change = f.json(&["config", "explain", "checkpoints.deduplication"]);
    assert_eq!(change["active"], "chunked");
    assert_eq!(change["candidate"], "file");
    assert_eq!(change["without_override"]["value"], "chunked");
    let packed = ws
        .join("history/objects")
        .join(format!("{:x}", Sha256::digest(&data)));
    f.ok(&["checkpoint"]);
    assert!(!packed.exists());
    let preview = f.ok(&["config", "refresh", "-n"]);
    let hash = preview
        .split_once("Review ID: ")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    f.ok(&["config", "refresh", "--confirm", hash]);
    f.ok(&["checkpoint"]);
    assert!(packed.metadata().unwrap().len() < data.len() as u64);
    f.ok(&["checkpoint", "verify", "--all"]);
    f.ok(&["keygen", "../key"]);
    f.ok(&["export", "--key", "../key", "--out", "../archive"]);
    fs::rename(&f.root, parent.join("source-registry")).unwrap();
    fs::rename(&f.src, parent.join("offline")).unwrap();
    fs::create_dir(&f.src).unwrap();
    f.ok(&["init"]);
    let args = ["fork", "cold", "--key", "../key", "../archive"];
    let review = f.json(&[&args[..], &["-n"]].concat());
    assert_eq!(review["fork"]["checkpoint_policy"]["deduplication"], "file");
    let id = f.ok(&[
        &args[..],
        &["--confirm", review["plan_id"].as_str().unwrap()],
    ]
    .concat());
    assert_eq!(
        f.json(&["plan", "cold"])["checkpoints"]["deduplication"],
        "file"
    );
    f.ok(&["checkpoint", "verify", "--all", "--id", "cold"]);
    assert_eq!(
        f.json(&["ancestry", "--verify", "--id", "cold"])["verified_points"],
        3
    );
    assert_eq!(
        fs::read(f.root.join("workspaces").join(id).join("project/large")).unwrap(),
        data
    );
}

#[test]
fn checkpoint_provenance_follows_approved_deployment_not_unreviewed_edits() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let ws = f.enroll();
    let expected = format!(
        "{:x}",
        Sha256::digest(fs::read(ws.join("bay.lock")).unwrap())
    );
    let points = || f.json(&["checkpoint", "list"]);
    let original = points()[0]["provenance"].clone();
    assert_eq!(original["generation"], 1);
    assert_eq!(original["mode"], "copy");
    assert_eq!(original["barrier"], "process");
    assert_eq!(original["lock_sha256"], expected);
    assert_eq!(
        original["profile_set_sha256"],
        f.json(&["manifest"])["profile_set"]
    );
    let prefs = ws.join("bay.toml");
    fs::write(&prefs, format!("{}\n# not yet approved\n", read(&prefs))).unwrap();
    f.ok(&["checkpoint"]);
    assert_eq!(points()[0]["provenance"], original);
    let preview = f.ok(&["config", "refresh", "-n"]);
    let hash = preview
        .split_once("Review ID: ")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap();
    f.ok(&["config", "refresh", "--confirm", hash]);
    f.ok(&["checkpoint"]);
    let current = points();
    assert_eq!(current[0]["provenance"]["generation"], 2);
    assert_ne!(current[0]["provenance"]["lock_sha256"], expected);
    assert_eq!(current[1]["provenance"], original);
    assert_eq!(current[2]["provenance"], original);
    f.ok(&["checkpoint", "verify", "--all"]);
}

#[test]
fn desktop_snapshot_never_exports_private_labels_paths_or_actions() {
    let f = Fixture::new();
    let args = ["desktop", "snapshot"];
    assert_eq!(f.json(&args)["rows"], serde_json::json!([]));
    let ws = f.enroll();
    fs::write(
        ws.join("project/private-code-canary"),
        "private-bytes-canary",
    )
    .unwrap();
    f.ok(&["checkpoint", "--label", "private-label-canary"]);
    let raw = f.ok(&args);
    for banned in [
        "private-",
        "binding",
        "owner",
        "control.sock",
        "argv",
        f.src.to_str().unwrap(),
        f.root.to_str().unwrap(),
    ] {
        assert!(!raw.contains(banned));
    }
    let snapshot: bay_inspector_model::Snapshot = serde_json::from_str(&raw).unwrap();
    snapshot.validate().unwrap();
    let row = &snapshot.rows[0];
    assert_eq!(row.id, ws.file_name().unwrap().to_str().unwrap());
    assert_eq!(row.git, "Not inspected");
    assert_eq!(row.mode, "Draft");
    assert!(row.recent[0].contains("Manual") && row.recent[1].contains("protected"));
    assert!(row.memory_percent.is_none());
    let pending = ws.join("history/capture");
    fs::write(&pending, "unfinished").unwrap();
    let blocked = f.json(&args);
    assert_eq!(blocked["rows"][0]["attention"], true);
    assert_eq!(blocked["rows"][0]["recent"], serde_json::json!([]));
    assert_eq!(fs::read_to_string(&pending).unwrap(), "unfinished");
    fs::remove_file(pending).unwrap();
    fs::write(ws.join("bay.lock"), "private-invalid").unwrap();
    let unavailable = f.json(&args);
    assert_eq!(unavailable["rows"][0]["id"], row.id);
    assert_eq!(unavailable["rows"][0]["phase"], "unknown");
    assert_eq!(unavailable["rows"][0]["attention"], true);
    assert!(!ws.join("control.sock").exists());
    f.bad(&["desktop", "snapshot", "--open"]);
}

#[test]
fn desktop_snapshot_quarantines_contradictory_custody_by_id() {
    let f = Fixture::new();
    let ws = f.enroll();
    let second = f.ok(&["enroll", "second", "--empty", "--yes"]);
    fs::write(ws.join("machine.json"), "private-custody").unwrap();
    let view = f.json(&["desktop", "snapshot"]);
    let rows = view["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], second);
    assert_eq!(rows[0]["phase"], "stopped");
    assert_eq!(rows[1]["id"], ws.file_name().unwrap().to_str().unwrap());
    assert_eq!(rows[1]["attention"], true);
    assert_eq!(rows[1]["mode"], "Unavailable");
    assert_eq!(
        fs::read_to_string(ws.join("machine.json")).unwrap(),
        "private-custody"
    );
}
#[test]
fn operator_guidance_before_and_after_binding() {
    let f = Fixture::new();
    let missing = f.root.with_file_name("not-mounted");
    for args in [&[][..], &["-i"], &["list"], &["status"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_bay"))
            .env_clear()
            .env("BAY_HOME", &missing)
            .current_dir(&f.src)
            .args(args)
            .output()
            .unwrap();
        let message = String::from_utf8(out.stderr).unwrap();
        assert!(
            !out.status.success()
                && message.contains("not-mounted")
                && message.contains("mount")
                && message.contains("bay init"),
            "{message}"
        );
    }
    assert!(!missing.exists());
    for bound in [false, true] {
        if bound {
            f.enroll();
        }
        for cmd in ["exec", "apply", "checkpoint", "enroll"] {
            let usage = f.ok(&[cmd, "--help"]);
            assert!(usage.contains(cmd), "{usage}");
            if cmd == "enroll" {
                assert!(usage.contains("other writers") && usage.contains("Apply and Absorb"));
            }
        }
        let typo = f.run(&["not-a-command"]);
        assert_eq!(typo.status.code(), Some(2));
        assert!(
            String::from_utf8(typo.stderr)
                .unwrap()
                .contains("not-a-command")
        );
    }
    let unprobed = f.json(&["list", "--json"]);
    assert_eq!(unprobed[0]["phase_observed"], false);
    let observed = f.json(&["list", "--json", "--runtime"]);
    assert_eq!(observed[0]["phase_observed"], true);
    assert_eq!(observed[0]["phase"], "stopped");
    assert!(observed[0].get("git").is_none());
    let stop = f.run(&["stop", "demo"]);
    assert!(!stop.status.success());
    assert!(
        String::from_utf8(stop.stderr)
            .unwrap()
            .contains("Already stopped")
    );
}

#[test]
fn operator_explicit_link_selection_is_not_a_cycle_diagnosis() {
    let f = Fixture::new();
    std::os::unix::fs::symlink("hello", f.src.join("link")).unwrap();
    let ws = f.enroll();
    for args in [
        &["trial", "create", "--path", "link", "-n"][..],
        &["apply", "--path", "link", "-n"],
    ] {
        let result = f.run(args);
        let reason = String::from_utf8(result.stderr).unwrap();
        assert!(
            !result.status.success() && reason.contains("regular file"),
            "{reason}"
        );
    }
    assert_eq!(fs::read(ws.join("project/link")).unwrap(), b"original");
}

#[test]
fn native_resume_failures_do_not_replace_or_disclose_the_selected_journal() {
    let f = Fixture::in_dir(tempfile::tempdir_in("/tmp").unwrap());
    let root = f._dir.path();
    let exe = root.join("program");
    fs::copy("/usr/bin/true", &exe).unwrap();
    let uuid = f.ok(&[
        "enroll",
        "demo",
        "--from",
        ".",
        "--quiesced",
        "--entry",
        "pi",
        "--pi-binary",
        exe.to_str().unwrap(),
        "--yes",
    ]);
    let history = f
        .root
        .join("workspaces")
        .join(uuid)
        .join("home/.pi/agent/sessions");
    fs::create_dir_all(&history).unwrap();
    let id = "00000000-0000-4000-8000-000000000001";
    let journal = history.join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl"));
    let mut header = serde_json::json!({"type":"session","id":id,"version":3,"cwd":"/work/repo"});
    let bytes = format!("{header}\nprivate transcript\n");
    fs::write(&journal, &bytes).unwrap();
    f.ok(&["entry", "select", id]);
    let status = || f.json(&["entry", "status"]);
    let withheld = root.join("withheld-journal");
    fs::rename(&journal, &withheld).unwrap();
    let missing = status();
    assert_eq!(missing["conversation"]["reason"], "missing");
    assert_eq!(missing["conversation"]["last_selection"], id);
    assert!(missing["conversation"]["will_resume"].is_null());
    assert!(!journal.exists());
    fs::rename(&withheld, &journal).unwrap();
    let copy = history.join(format!("copy_{id}.jsonl"));
    fs::copy(&journal, &copy).unwrap();
    assert_eq!(status()["conversation"]["reason"], "ambiguous");
    fs::remove_file(&copy).unwrap();
    header["version"] = 4.into();
    fs::write(&journal, format!("{header}\n")).unwrap();
    assert_eq!(status()["conversation"]["reason"], "header");
    fs::write(&journal, format!("{bytes}partial")).unwrap();
    let torn = status();
    assert_eq!(torn["conversation"]["reason"], "unfinished");
    assert_eq!(torn["conversation"]["state"], "unverified");
    assert!(!torn.to_string().contains("private transcript"));
    assert_eq!(read(&journal), format!("{bytes}partial"));
    fs::write(&journal, &bytes).unwrap();
    let resumed = status();
    assert_eq!(resumed["conversation"]["will_resume"], id);
    assert!(resumed["conversation"].get("reason").is_none());
}

fn managed_pi(f: &Fixture) -> (String, &'static str, std::path::PathBuf, String) {
    pi_workspace(f, "--allow-exchange")
}

fn pi_workspace(f: &Fixture, access: &str) -> (String, &'static str, std::path::PathBuf, String) {
    let root = f._dir.path();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    let exe = root.join("program");
    fs::copy("/usr/bin/true", &exe).unwrap();
    let uuid = f.ok(&[
        "enroll",
        "demo",
        "--from",
        ".",
        "--quiesced",
        access,
        "--entry",
        "pi",
        "--pi-binary",
        exe.to_str().unwrap(),
        "--yes",
    ]);
    let ws = f.root.join("workspaces").join(&uuid);
    let history = ws.join("home/.pi/agent/sessions");
    fs::create_dir_all(&history).unwrap();
    let id = "00000000-0000-4000-8000-000000000001";
    let journal = history.join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl"));
    let header = serde_json::json!({"type":"session","id":id,"version":3,"cwd":"/work/repo","timestamp":"2026-01-01T00:00:00.000Z"});
    let msg = serde_json::json!({"type":"message","id":"a","parentId":null,"message":{"role":"user","content":"private transcript"}});
    let bytes = format!("{header}\n{msg}\n");
    fs::write(&journal, &bytes).unwrap();
    let note = ws.join("home/private-note");
    fs::write(&note, "private note").unwrap();
    fs::write(ws.join("home/excluded"), "not selected").unwrap();
    f.ok(&["entry", "select", id]);
    (uuid, id, journal, bytes)
}

#[test]
fn managed_verification_after_live_loss_authenticates_only_saved_bytes() {
    let mut f = Fixture::in_dir(tempfile::tempdir_in("/tmp").unwrap());
    fs::set_permissions(&f.src, fs::Permissions::from_mode(0o700)).unwrap();
    let (uuid, _, journal, _) = pi_workspace(&f, "--live");
    let point = f.ok(&["checkpoint"]);
    let key = f.root.join("session-keys").join(&uuid).join("key");
    let backup = f._dir.path().join("backup");
    fs::copy(&key, &backup).unwrap();
    let external = [
        "checkpoint",
        "verify",
        &point,
        "--key",
        backup.to_str().unwrap(),
        "--id",
        &uuid,
    ];
    f.ok(&external);
    let lock = fs::File::open(&f.src).unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    let refused = f.run(&external);
    assert!(
        !refused.status.success()
            && String::from_utf8_lossy(&refused.stderr).contains("[source_busy]")
    );
    f.ok(&[
        "checkpoint",
        "verify",
        &point,
        "--include-session",
        "--id",
        &uuid,
    ]);
    drop(lock);
    fs::remove_file(&journal).unwrap();
    let moved = f._dir.path().join("away");
    fs::rename(&f.src, &moved).unwrap();
    f.src = moved;
    let check = |id: &str| {
        f.json(&[
            "checkpoint",
            "verify",
            id,
            "--include-session",
            "--id",
            &uuid,
        ])
    };
    assert_eq!(check(&point)["verified_sessions"], 1);
    assert_eq!(check("--all")["verified_points"], 2);
    let browse = [
        "checkpoint",
        "browse",
        &point,
        "--conversation",
        "--id",
        &uuid,
    ];
    let saved = f.json(&browse);
    assert_eq!(saved["checkpoint"], point);
    assert_eq!(saved["inventory"]["private_note_bytes"], 12);
    assert!(saved["recorded_stop_reason"].is_null());
    assert!(!saved.to_string().contains("private transcript"));
    f.bad(&[&browse[..], &["--host"]].concat());
    f.bad(&[&browse[..], &["--text", "hello"]].concat());
    f.bad(&external);
    f.bad(&["restore", &point, "--session-only", "-n", "--id", &uuid]);
    assert!(!journal.exists());
    fs::remove_file(&key).unwrap();
    fs::write(&key, [0; 32]).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o400)).unwrap();
    f.bad(&browse);
    f.bad(&[
        "checkpoint",
        "verify",
        &point,
        "--include-session",
        "--id",
        &uuid,
    ]);
}

#[test]
fn entry_verification_reads_the_private_journal_without_touching_project_or_history() {
    use std::os::unix::fs::symlink;
    let f = Fixture::in_dir(tempfile::tempdir_in("/tmp").unwrap());
    let (uuid, id, journal, bytes) = managed_pi(&f);
    let ws = f.root.join("workspaces").join(&uuid);
    let before = f.json(&["checkpoint", "list"]);
    let status = f.json(&["entry", "status"]);
    let verify = ["entry", "verify"];
    symlink("/outside", ws.join("project/private")).unwrap();
    let summary = f.json(&verify);
    assert_eq!(summary["id"], id);
    assert_eq!(summary["workspace"], uuid);
    assert_eq!(summary["saved"], false);
    assert_eq!(summary["inventory"]["private_note_bytes"], 12);
    assert_eq!(summary["inventory"]["transcript_bytes"], bytes.len());
    assert!(!summary.to_string().contains("private transcript"));
    assert!(!summary.to_string().contains("private note"));
    for (broken, expected) in [
        (
            format!("{bytes}private transcript\n"),
            "Unsupported or incomplete",
        ),
        (format!("{bytes}{{"), "Unfinished journal"),
        (
            bytes.replace("\"parentId\":null", "\"parentId\":\"absent\""),
            "Unsupported or incomplete",
        ),
    ] {
        fs::write(&journal, &broken).unwrap();
        let error = f.run(&verify);
        assert!(!error.status.success());
        let message = String::from_utf8(error.stderr).unwrap();
        assert!(message.contains(expected), "{message}");
        assert!(!message.contains("private transcript"));
        assert!(error.stdout.is_empty());
        assert_eq!(read(&journal), broken);
    }
    fs::write(&journal, &bytes).unwrap();
    assert_eq!(status, f.json(&["entry", "status"]));
    assert_eq!(before, f.json(&["checkpoint", "list"]));
    f.bad(&["entry", "verify", id]);
    let invalid = f.run(&["entry", "inspect", "../other"]);
    assert!(!invalid.status.success() && invalid.stdout.is_empty());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("lowercase conversation UUID"));
    f.bad(&["entry", "inspect", "00000000-0000-4000-8000-000000000098"]);
    let note = ws.join("home/private-note");
    fs::File::create(&note)
        .unwrap()
        .set_len(16 * 1024 * 1024)
        .unwrap();
    let result = f.run(&verify);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("16 MiB"));
    let named = f.json(&["entry", "inspect", id]);
    assert_eq!(named["private_notes"], false);
    assert!(named["inventory"].get("private_note_bytes").is_none());
    assert_eq!(named["inventory"]["transcript_bytes"], bytes.len());
    assert_eq!(status, f.json(&["entry", "status"]));
    f.ok(&["entry", "reset"]);
    f.bad(&verify);
}

#[test]
fn entry_verification_respects_disabled_capture_and_unsupported_entries() {
    let f = Fixture::in_dir(tempfile::tempdir_in("/tmp").unwrap());
    let defaults = f.root.join("defaults.toml");
    fs::write(&defaults, "[checkpoints]\ninclude_session=false\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let (_, _, journal, _) = managed_pi(&f);
    fs::remove_file(journal).unwrap();
    let result = f.run(&["entry", "verify"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("capture disabled"));
    let denied = f.run(&["entry", "inspect", "00000000-0000-4000-8000-000000000098"]);
    assert!(
        !denied.status.success()
            && String::from_utf8_lossy(&denied.stderr).contains("capture disabled")
    );
    f.ok(&["enroll", "plain", "--empty", "--yes"]);
    f.bad(&["entry", "verify", "--id", "plain"]);
}

fn approve_key(f: &Fixture, command: &[&str]) -> Value {
    let plan = f.json(&[command, &["-n"]].concat());
    let args = [command, &["--confirm", plan["plan_id"].as_str().unwrap()]].concat();
    let result = f.json(&args);
    assert_eq!(result, plan["review"]);
    f.bad(&args);
    result
}

#[test]
fn managed_key_rotation_preserves_old_points_and_requires_each_generation() {
    for framed in [false, true] {
        let f = Fixture::in_dir(tempfile::tempdir_in("/tmp").unwrap());
        let (id, _, journal, bytes) = managed_pi(&f);
        if framed {
            fs::write(
                journal,
                bytes.replace("private transcript", &"x".repeat(192 << 10)),
            )
            .unwrap();
        }
        let first = f.ok(&["checkpoint"]);
        let ws = f.root.join("workspaces").join(&id);
        let ciphertext = bay_history::session_bytes(&ws, &first).unwrap();
        assert_eq!(ciphertext.starts_with(bay_history::FRAMED_SESSION), framed);
        let backup = f._dir.path().join("old");
        let next = f._dir.path().join("next");
        let old = backup.to_str().unwrap();
        let new = next.to_str().unwrap();
        approve_key(&f, &["checkpoint", "key", "--out", old]);
        f.ok(&["keygen", new]);
        let rotate = [
            "checkpoint",
            "key",
            "rotate",
            "--previous",
            old,
            "--next",
            new,
        ];
        let local = f.root.join("session-keys").join(&id).join("key");
        let preview = f.json(&[&rotate[..], &["-n"]].concat());
        assert_eq!(fs::read(&local).unwrap(), fs::read(&backup).unwrap());
        fs::remove_file(&next).unwrap();
        f.ok(&["keygen", new]);
        f.bad(
            &[
                &rotate[..],
                &["--confirm", preview["plan_id"].as_str().unwrap()],
            ]
            .concat(),
        );
        f.bad(&[&rotate[..6], &[old, "-n"]].concat());
        f.bad(&[
            "checkpoint",
            "key",
            "rotate",
            "--previous",
            new,
            "--next",
            old,
            "-n",
        ]);
        let directory = f.root.join("profiles");
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let result = approve_key(&f, &rotate);
        assert_eq!(result["resume"], false);
        assert_eq!(fs::read(&local).unwrap(), fs::read(&next).unwrap());
        assert_eq!(
            local.metadata().unwrap().permissions().mode() & 0o777,
            0o400
        );
        assert_eq!(bay_history::session_bytes(&ws, &first).unwrap(), ciphertext);
        fs::remove_file(&local).unwrap();
        f.bad(&["checkpoint", "key", "recover", "--from", old, "-n"]);
        let recovery = approve_key(&f, &["checkpoint", "key", "recover", "--from", new]);
        assert_eq!(recovery["proof"], "committed-rotation");
        let second = f.ok(&["checkpoint"]);
        f.ok(&["checkpoint", "verify", &first, "--key", old]);
        f.bad(&["checkpoint", "verify", &first, "--include-session"]);
        f.bad(&["checkpoint", "verify", &second, "--key", old]);
        f.ok(&["checkpoint", "verify", &second, "--include-session"]);
        let third = f.ok(&["checkpoint"]);
        let verify = ["checkpoint", "verify", "--all", "--key", old];
        let two = format!("{second}={new}");
        let three = format!("{third}={new}");
        let keys = ["--point-key", &two, "--point-key", &three];
        let all = [&verify[..], &keys].concat();
        assert_eq!(f.json(&all)["verified_sessions"], 3);
        let late = f.run(&[&verify[..], &keys[..2]].concat());
        assert_eq!(late.status.code(), Some(1));
        assert!(late.stdout.is_empty());
        for invalid in [format!("{two}/"), format!("{three}/")] {
            let other = if invalid.starts_with(&two) {
                &three
            } else {
                &two
            };
            for (a, b) in [(&invalid, other), (other, &invalid)] {
                f.bad(&[&verify[..], &["--point-key", a, "--point-key", b]].concat());
            }
        }
        let missing = f.run(&["checkpoint", "verify", &format!("--point-key={two}")]);
        assert!(!missing.status.success() && missing.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&missing.stderr).contains(new));
        f.bad(&[&all[..], &["--managed-key", new]].concat());
        for extra in [
            &two,
            &format!("origin={new}"),
            &format!("missing={new}"),
            &format!("{first}={old}"),
            &format!("{first}={new}"),
            "invalid",
        ] {
            let failed = f.run(&[&all[..], &["--point-key", extra]].concat());
            assert!(!failed.status.success() && failed.stdout.is_empty());
        }
        f.bad(&[&all[..], &["--include-session"]].concat());
        f.ok(&["checkpoint", "verify", &second, "--key", new]);
        let all = f.run(&["checkpoint", "verify", "--all", "--include-session"]);
        assert!(!all.status.success() && all.stdout.is_empty());
        f.ok(&["checkpoint"]);
        f.bad(&[
            "checkpoint",
            "verify",
            "--all",
            "--key",
            new,
            "--point-key",
            &format!("{first}={old}"),
        ]);
        let reset = [
            "checkpoint",
            "reset",
            "--include-session",
            "--quiesced",
            "--key",
            old,
        ];
        let review = f.json(&reset);
        let mut command = Command::new(env!("CARGO_BIN_EXE_bay"));
        command
            .env_clear()
            .env("BAY_HOME", &f.root)
            .current_dir(&f.src)
            .args(reset)
            .args(["--confirm", review["plan_id"].as_str().unwrap()]);
        if framed {
            command.stderr(fs::File::options().write(true).open("/dev/full").unwrap());
        }
        let receipt = command.output().unwrap();
        assert!(receipt.status.success());
        assert_eq!(receipt.stdout, b"origin\n");
        let saved = f.json(&["checkpoint", "list"]);
        assert_eq!(saved.as_array().unwrap().len(), 1);
        assert_eq!(saved[0]["protected"], true);
        if !framed {
            let diagnostic = String::from_utf8(receipt.stderr).unwrap();
            assert!(diagnostic.contains(saved[0]["history_id"].as_str().unwrap()));
            assert!(diagnostic.contains("History allocation:"));
        }
        f.ok(&["checkpoint"]);
        assert_eq!(
            f.json(&[
                "checkpoint",
                "verify",
                "--all",
                "--key",
                new,
                "--point-key",
                &format!("origin={old}")
            ])["verified_sessions"],
            2
        );
    }
}

#[test]
fn managed_key_rotation_resumes_only_the_reviewed_pair_on_either_side_of_rename() {
    let f = Fixture::in_dir(tempfile::tempdir_in("/tmp").unwrap());
    let (id, _, _, _) = managed_pi(&f);
    let first = f.ok(&["checkpoint"]);
    let root = f._dir.path();
    let backup = root.join("previous");
    let old = backup.to_str().unwrap();
    let replacement = root.join("next");
    let new = replacement.to_str().unwrap();
    approve_key(&f, &["checkpoint", "key", "--out", old]);
    f.ok(&["keygen", new]);
    f.ok(&["keygen", "../archive-key"]);
    f.ok(&["export", "--key", "../archive-key", "--out", "../test.bay"]);
    let fork = ["fork", "child", "--key", "../archive-key", "../test.bay"];
    let plan = f.json(&fork);
    let child = f.ok(&[&fork[..], &["--confirm", plan["plan_id"].as_str().unwrap()]].concat());
    let out = root.join("ancestor");
    let ancestor = [
        "checkpoint",
        "key",
        "--ancestry",
        "--id",
        &child,
        "--out",
        out.to_str().unwrap(),
        "-n",
    ];
    f.ok(&ancestor);
    let marker = f.root.join("key-identities").join(&id);
    let directory = f.root.join("session-keys").join(&id);
    let local = directory.join("key");
    let prior = read(&marker);
    let rotate = [
        "checkpoint",
        "key",
        "rotate",
        "--previous",
        old,
        "--next",
        new,
    ];
    fs::write(directory.join("birth"), &prior).unwrap();
    f.bad(&[&rotate[..], &["-n"]].concat());
    fs::remove_file(directory.join("birth")).unwrap();
    approve_key(&f, &rotate);
    f.bad(&ancestor);
    f.ok(&[
        "checkpoint",
        "verify",
        &first,
        "--ancestry",
        "--id",
        &child,
        "--key",
        old,
    ]);
    let committed = read(&marker);
    let digest = committed.rsplit(':').next().unwrap();
    let stage = directory.join("key.next");
    for (installed, loss, staged) in [
        (true, 0, None),
        (false, 0, Some(0)),
        (false, 0, Some(17)),
        (false, 0, Some(32)),
        (true, 1, None),
        (false, 1, Some(11)),
        (true, 2, None),
        (false, 2, None),
    ] {
        if !installed {
            fs::remove_file(&local).unwrap();
            fs::copy(&backup, &local).unwrap();
            f.bad(&["checkpoint", "verify", &first, "--include-session"]);
            f.ok(&["checkpoint", "verify", &first, "--key", old]);
        }
        fs::write(&marker, format!("rotating-v1:{id}:{prior}:{digest}")).unwrap();
        if loss != 0 {
            fs::remove_file(&local).unwrap();
            if loss == 2 {
                fs::remove_dir(&directory).unwrap();
            }
        }
        f.bad(&["checkpoint", "verify", &first, "--include-session"]);
        f.ok(&["checkpoint", "verify", &first, "--key", old]);
        f.bad(&[
            "checkpoint",
            "key",
            "rotate",
            "--previous",
            new,
            "--next",
            old,
            "-n",
        ]);
        if let Some(n) = staged {
            fs::write(&stage, b"unrelated").unwrap();
            fs::set_permissions(&stage, fs::Permissions::from_mode(0o400)).unwrap();
            f.bad(&[&rotate[..], &["-n"]].concat());
            assert_eq!(fs::read(&stage).unwrap(), b"unrelated");
            fs::remove_file(&stage).unwrap();
            fs::write(&stage, &fs::read(&replacement).unwrap()[..n]).unwrap();
            fs::set_permissions(&stage, fs::Permissions::from_mode(0o400)).unwrap();
        }
        let result = approve_key(&f, &rotate);
        assert!(!stage.exists());
        assert_eq!(result["resume"], true);
        assert_eq!(result["already_installed"], installed && loss == 0);
        assert_eq!(result["recover_missing"], loss != 0);
        assert_eq!(read(&marker), committed);
        assert_eq!(fs::read(&local).unwrap(), fs::read(&replacement).unwrap());
    }
}

#[test]
fn managed_key_continuity_outlives_last_rolling_conversation() {
    for torn in [false, true] {
        rolling_key_loss(torn);
    }
}

fn rolling_key_loss(torn: bool) {
    let f = Fixture::in_dir(tempfile::tempdir_in("/tmp").unwrap());
    let defaults = f.root.join("defaults.toml");
    fs::write(&defaults, "[checkpoints]\nretain=1\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let (id, _, journal, bytes) = managed_pi(&f);
    let root = f._dir.path();
    f.ok(&["checkpoint"]);
    let backup = root.join("backup");
    let key = backup.to_str().unwrap();
    let export = ["checkpoint", "key", "--out", key];
    let review = f.json(&[&export[..], &["-n"]].concat());
    f.ok(&[
        &export[..],
        &["--confirm", review["plan_id"].as_str().unwrap()],
    ]
    .concat());
    let dir = f.root.join("session-keys").join(&id);
    fs::rename(&dir, root.join("lost")).unwrap();
    f.ok(&["checkpoint"]);
    assert_eq!(
        f.json(&["checkpoint", "list", "--sessions"]),
        serde_json::json!([])
    );
    f.ok(&["checkpoint"]);
    assert!(!dir.exists());
    let wrong = root.join("other");
    let other = wrong.to_str().unwrap();
    f.ok(&["keygen", other]);
    f.bad(&["checkpoint", "key", "recover", "--from", other, "-n"]);
    let recover = ["checkpoint", "key", "recover", "--from", key];
    f.bad(
        &[
            &recover[..],
            &["--adapter", "pi", "--cwd", "project:/", "-n"],
        ]
        .concat(),
    );
    let review = f.json(&[&recover[..], &["-n"]].concat());
    assert_eq!(review["review"]["proof"], "local-key-identity");
    f.ok(&[
        &recover[..],
        &["--confirm", review["plan_id"].as_str().unwrap()],
    ]
    .concat());
    let fresh = f.ok(&["checkpoint"]);
    f.ok(&["checkpoint", "verify", &fresh, "--key", key]);
    fs::remove_file(f.root.join("key-identities").join(&id)).unwrap();
    fs::rename(wrong, dir.join("key")).unwrap();
    if torn {
        fs::write(&journal, format!("{bytes}{{")).unwrap();
        f.ok(&["checkpoint"]);
        assert_eq!(
            f.json(&["checkpoint", "list"])[0]["session_issue"],
            "unavailable"
        );
        fs::write(&journal, bytes).unwrap();
    }
    for _ in 0..2 {
        f.ok(&["checkpoint"]);
        assert_eq!(f.json(&["checkpoint", "list"])[0]["session_issue"], "key");
        assert_eq!(
            f.json(&["checkpoint", "list", "--sessions"]),
            serde_json::json!([])
        );
    }
    fs::remove_file(dir.join("key")).unwrap();
    f.bad(&[&recover[..], &["-n"]].concat());
}

#[test]
fn managed_session_round_trip_keeps_files_selection_and_key_custody_separate() {
    let f = Fixture::in_dir(tempfile::tempdir_in("/tmp").unwrap());
    let root = f._dir.path();
    let (uuid, id, journal, bytes) = managed_pi(&f);
    let ws = f.root.join("workspaces").join(&uuid);
    let note = ws.join("home/private-note");
    let scoped = ["checkpoint", "create", "--scope", "paired", "--quiesced"];
    let scoped_plan = f.json(&scoped);
    assert_eq!(scoped_plan["selected"]["id"], id);
    assert_eq!(
        scoped_plan["selected"]["inventory"]["private_note_bytes"],
        12
    );
    assert!(!scoped_plan.to_string().contains("private transcript"));
    let approve = [
        &scoped[..],
        &["--confirm", scoped_plan["plan_id"].as_str().unwrap()],
    ]
    .concat();
    fs::write(
        &journal,
        bytes.replace("private transcript", "changed transcript"),
    )
    .unwrap();
    f.bad(&approve);
    fs::write(&journal, &bytes).unwrap();
    fs::write(&note, "changed note").unwrap();
    f.bad(&approve);
    fs::write(&note, "private note").unwrap();
    f.bad(&[&approve[..], &["--files-only"]].concat());
    let first = f.ok(&["checkpoint"]);
    let second = f.ok(&["checkpoint", "--label", "second"]);
    let prefs = ws.join("bay.toml");
    let saved = read(&prefs);
    fs::write(&prefs, format!("{saved}\n[checkpoints]\nretain=2\n")).unwrap();
    let report = f.json(&["config", "explain", "checkpoints.retain"]);
    assert_eq!(
        report["lower_retention_next_save"]["candidate"]["expiring_sessions"],
        serde_json::json!([first])
    );
    fs::write(prefs, saved).unwrap();
    let ciphertext = bay_history::session_bytes(&ws, &first).unwrap();
    assert_eq!(
        ciphertext,
        bay_history::session_bytes(&ws, &second).unwrap()
    );
    assert!(!String::from_utf8_lossy(&ciphertext).contains("private"));
    let verify = ["checkpoint", "verify", "--all", "--include-session"];
    assert_eq!(f.json(&verify)["verified_sessions"], 2);
    let key_file = root.join("session.recovery");
    let key = key_file.to_str().unwrap();
    let export = ["checkpoint", "key", "--out", key];
    let review = f.json(&[&export[..], &["-n"]].concat());
    assert!(!key_file.exists());
    let approved = [
        &export[..],
        &["--confirm", review["plan_id"].as_str().unwrap()],
    ]
    .concat();
    f.ok(&approved);
    f.bad(&approved);
    let vaulted = root.join("vaulted");
    fs::rename(&key_file, &vaulted).unwrap();
    f.bad(&approved);
    assert!(!key_file.exists());
    fs::rename(vaulted, &key_file).unwrap();
    assert_eq!(
        key_file.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    f.bad(&[
        "checkpoint",
        "key",
        "--out",
        ws.join("project/bad").to_str().unwrap(),
        "-n",
    ]);
    let project = ws.join("project/hello");
    fs::write(&project, "later").unwrap();
    fs::write(&note, "newer note").unwrap();
    let branch = ["restore", &second, "--new-bay", "separate"];
    let review = f.json(&branch);
    let confirm = [
        &branch[..],
        &["--confirm", review["plan_id"].as_str().unwrap()],
    ]
    .concat();
    let result = f.json(&confirm);
    f.bad(&confirm);
    let fork_id = result["fork"].as_str().unwrap();
    let fork = f.root.join("workspaces").join(fork_id);
    assert_eq!(read(&fork.join("project/hello")), "original");
    let browse = [
        "checkpoint",
        "browse",
        "origin",
        "--conversation",
        "--id",
        fork_id,
    ];
    let missing = f.run(&browse);
    assert!(
        !missing.status.success() && String::from_utf8_lossy(&missing.stderr).contains("--adapter")
    );
    for args in [
        &["--adapter", "pi"][..],
        &["--cwd", "project:/"],
        &["--adapter", "omp", "--cwd", "project:/"],
        &["--adapter", "pi", "--cwd", "project:/other"],
    ] {
        f.bad(&[&browse[..], args].concat());
    }
    let saved = f.json(&[&browse[..], &["--adapter", "pi", "--cwd", "project:/"]].concat());
    assert_eq!(saved["adapter"], "pi");
    assert_eq!(saved["inventory"]["private_note_bytes"], 12);
    let witness = f.root.join("key-identities").join(fork_id);
    fs::remove_file(&witness).unwrap();
    assert_eq!(read(&project), "later");
    assert!(!fork.join("home/excluded").exists());
    assert_eq!(
        f.json(&["entry", "status", "--id", fork_id])["pi"],
        result["imported"]
    );
    assert_eq!(
        f.json(&[
            "checkpoint",
            "verify",
            "origin",
            "--include-session",
            "--id",
            fork_id,
            "--adapter",
            "pi",
            "--cwd",
            "project:/"
        ])["verified_sessions"],
        1
    );
    // A recovered branch starts in a shell. Its origin retains the old adapter,
    // but it must authenticate with the branch's own key, never its parent's.
    let copy = root.join("fork.recovery");
    let out = copy.to_str().unwrap();
    let export_fork = ["checkpoint", "key", "--out", out, "--id", fork_id];
    f.bad(&[&export_fork[..], &["-n"]].concat());
    f.bad(
        &[
            &export_fork[..],
            &["--adapter", "omp", "--cwd", "project:/", "-n"],
        ]
        .concat(),
    );
    let context = ["--adapter", "pi", "--cwd", "project:/"];
    let export_fork = [&export_fork[..], &context].concat();
    let review = f.json(&[&export_fork[..], &["-n"]].concat());
    assert!(!witness.exists());
    assert_eq!(review["review"]["authenticated_session"]["adapter"], "pi");
    f.ok(&[
        &export_fork[..],
        &["--confirm", review["plan_id"].as_str().unwrap()],
    ]
    .concat());
    assert!(witness.exists());
    let directory = f.root.join("session-keys").join(fork_id);
    fs::rename(&directory, root.join("lost-fork-key")).unwrap();
    let recover_fork = [
        "checkpoint",
        "key",
        "recover",
        "--id",
        fork_id,
        "--from",
        out,
    ];
    for hints in [
        &[][..],
        &["--adapter", "pi"],
        &["--cwd", "project:/"],
        &["--adapter", "omp", "--cwd", "project:/"],
        &["--adapter", "pi", "--cwd", "project:/other"],
    ] {
        f.bad(&[&recover_fork[..], hints, &["-n"]].concat());
    }
    f.bad(&[&recover_fork[..6], &[key], &context, &["-n"]].concat());
    let request = [&recover_fork[..], &context].concat();
    let preview = f.json(&[&request[..], &["-n"]].concat());
    assert_eq!(preview["review"]["adapter"], "pi");
    assert_eq!(preview["review"]["cwd"], "/work/repo");
    assert!(!directory.exists());
    f.ok(&[
        &request[..],
        &["--confirm", preview["plan_id"].as_str().unwrap()],
    ]
    .concat());
    f.ok(&[
        &[
            "checkpoint",
            "verify",
            "origin",
            "--include-session",
            "--id",
            fork_id,
        ][..],
        &context,
    ]
    .concat());
    assert_eq!(
        f.json(&["entry", "status", "--id", fork_id])["pi"],
        result["imported"]
    );
    let restore = ["restore", &second, "--session-only"];
    let review = f.json(&restore);
    assert!(!review.to_string().contains("private transcript"));
    assert_eq!(review["inventory"]["private_note_bytes"], 12);
    let fresh = f.json(
        &[
            &restore[..],
            &["--confirm", review["plan_id"].as_str().unwrap()],
        ]
        .concat(),
    );
    let imported = fresh["imported"].as_str().unwrap();
    assert_ne!(imported, id);
    assert_eq!(
        read(&ws.join("home/.bay/recovered-notes").join(imported)),
        "private note"
    );
    assert_eq!(read(&note), "newer note");
    assert_eq!(f.json(&["entry", "status"])["pi"], id);
    assert_eq!(read(&project), "later");
    let managed = f.root.join("session-keys").join(&uuid);
    let recover = ["checkpoint", "key", "recover", "--from", key];
    f.bad(&[&recover[..], &["-n"]].concat());
    // A newer externally keyed point must not hide earlier managed custody.
    let other_key = root.join("external");
    let other_key = other_key.to_str().unwrap();
    f.ok(&["keygen", other_key]);
    let explicit = [
        "checkpoint",
        "create",
        "--include-session",
        "--key",
        other_key,
    ];
    let plan = f.json(&explicit);
    let external_point = f.ok(&[
        &explicit[..],
        &["--confirm", plan["plan_id"].as_str().unwrap()],
    ]
    .concat());
    let mixed = [&verify[..], &["--key", other_key]].concat();
    let assigned = f.json(&[
        "checkpoint",
        "verify",
        "--all",
        "--key",
        key,
        "--point-key",
        &format!("{external_point}={other_key}"),
    ]);
    assert_eq!(assigned["verified_sessions"], 3);
    let offline = [&mixed[..], &["--managed-key", key]].concat();
    let report = f.json(&mixed);
    assert_eq!(report["verified_sessions"], 3);
    f.bad(&[&mixed[..], &["--managed-key", other_key]].concat());
    f.bad(&[
        "checkpoint",
        "verify",
        "--all",
        "--key",
        other_key,
        "--managed-key",
        key,
    ]);
    f.bad(&[
        "checkpoint",
        "verify",
        &first,
        "--include-session",
        "--key",
        other_key,
        "--managed-key",
        key,
    ]);
    fs::rename(&managed, root.join("withheld")).unwrap();
    f.bad(&verify);
    f.bad(&mixed);
    assert_eq!(f.json(&offline), report);
    assert!(!managed.exists());
    let swapped = f.run(&[&verify[..], &["--key", key, "--managed-key", other_key]].concat());
    assert!(!swapped.status.success() && swapped.stdout.is_empty());
    f.bad(&restore);
    assert_eq!(
        f.json(&[&restore[..], &["--key", key]].concat())["conversation"],
        id
    );
    f.ok(&["checkpoint"]);
    let rows = f.json(&["checkpoint", "list"]);
    assert_eq!(rows[0]["session_issue"], "key");
    let problems = f.json(&["checkpoint", "list", "--session-issues"]);
    assert_eq!(problems, serde_json::json!([rows[0]]));
    let saved = f.json(&["checkpoint", "list", "--sessions"]);
    // The files-only save occupied the third rolling slot, expiring first.
    assert_eq!(saved, serde_json::json!([rows[1], rows[2]]));
    assert_eq!(saved[1]["id"], second);
    f.bad(&["checkpoint", "list", "--sessions", "--session-issues"]);
    assert!(!managed.exists());
    f.bad(&["checkpoint", "key", "recover", "--from", other_key, "-n"]);
    let preview = || f.json(&[&recover[..], &["-n"]].concat());
    let approval = |plan: &Value| {
        f.run(
            &[
                &recover[..],
                &["--confirm", plan["plan_id"].as_str().unwrap()],
            ]
            .concat(),
        )
    };
    let stale = preview();
    assert!(!stale.to_string().contains("private transcript"));
    assert!(!managed.exists());
    fs::rename(&key_file, root.join("old-key")).unwrap();
    fs::copy(root.join("old-key"), &key_file).unwrap();
    assert!(!approval(&stale).status.success());
    assert!(!managed.exists());
    let plan = preview();
    let accepted = approval(&plan);
    assert!(
        accepted.status.success(),
        "{}",
        String::from_utf8_lossy(&accepted.stderr)
    );
    assert!(!approval(&plan).status.success());
    assert_eq!(f.json(&["checkpoint", "list"]), rows);
    assert_eq!(f.json(&restore)["conversation"], id);
    assert_eq!(
        managed.join("key").metadata().unwrap().permissions().mode() & 0o777,
        0o400
    );
    fs::remove_file(managed.join("key")).unwrap();
    fs::remove_dir(&managed).unwrap();
    assert!(!approval(&plan).status.success());
    assert!(!managed.exists());
    let new_plan = preview();
    assert!(approval(&new_plan).status.success());
    fs::remove_file(managed.join("key")).unwrap();
    let file_only = preview();
    assert!(approval(&file_only).status.success());
    fs::remove_file(managed.join("key")).unwrap();
    assert!(!approval(&file_only).status.success());
    assert!(!managed.join("key").exists());
    assert!(approval(&preview()).status.success());
    let recovered = f.ok(&["checkpoint"]);
    f.ok(&["checkpoint", "verify", &recovered, "--key", key]);
    let local = managed.join("key");
    let held = root.join("original-managed");
    fs::rename(&local, &held).unwrap();
    fs::copy(other_key, &local).unwrap();
    fs::set_permissions(&local, fs::Permissions::from_mode(0o400)).unwrap();
    let wrong_export = root.join("wrong-export");
    f.bad(&[
        "checkpoint",
        "key",
        "--out",
        wrong_export.to_str().unwrap(),
        "-n",
    ]);
    assert!(!wrong_export.exists());
    f.ok(&["checkpoint"]);
    assert_eq!(f.json(&["checkpoint", "list"])[0]["session_issue"], "key");
    fs::rename(held, local).unwrap();
    f.ok(&["checkpoint", "verify", &recovered, "--include-session"]);
    fs::write(&journal, format!("{bytes}{{\"torn\"")).unwrap();
    f.ok(&["checkpoint"]);
    let rows = f.json(&["checkpoint", "list"]);
    assert_eq!(rows[0]["session_issue"], "unavailable");
    f.bad(&["checkpoint", "reset", "-n"]);
    assert_eq!(f.json(&["checkpoint", "list"]), rows);
    fs::write(&journal, bytes).unwrap();
    let reset = f.ok(&["checkpoint", "reset", "-n"]);
    let plan = reset
        .lines()
        .find_map(|line| line.strip_prefix("Review ID: "))
        .unwrap();
    fs::write(&note, "changed after review").unwrap();
    f.bad(&["checkpoint", "reset", "--confirm", plan]);
    fs::write(&note, "newer note").unwrap();
    f.ok(&["checkpoint", "reset", "--confirm", plan]);
    assert_eq!(f.json(&verify)["verified_sessions"], 1);
    f.bad(&offline);
    assert_eq!(
        f.json(&["restore", "origin", "--session-only"])["conversation"],
        id
    );
}

#[test]
fn peer_file_uses_a_saved_selection_and_reversible_private_acceptance() {
    exercise_peer_file(false);
}

#[test]
fn peer_file_live_requires_a_reviewed_host_write_and_reversible_acceptance() {
    exercise_peer_file(true);
}

fn exercise_peer_file(live: bool) {
    let f = Fixture::new();
    fs::create_dir(f.src.join("share")).unwrap();
    let original = f.src.join("share/report");
    fs::write(&original, b"saved\0bytes").unwrap();
    let sender = f.enroll();
    let a = sender.file_name().unwrap().to_str().unwrap();
    let host = f.src.with_file_name("host");
    let b = if live {
        fs::create_dir(&host).unwrap();
        for dir in [f._dir.path(), &host] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        f.ok(&[
            "enroll",
            "reviewer",
            "--from",
            host.to_str().unwrap(),
            "--live",
            "--quiesced",
            "--yes",
        ])
    } else {
        f.ok(&["enroll", "reviewer", "--empty", "--yes"])
    };
    let receiver = f.root.join("workspaces").join(&b);
    let project = if live { host } else { receiver.join("project") };
    let incoming = project.join("share/report");
    let channels = ["peer", "--id", &b, "channels"];
    assert_eq!(f.json(&channels)["channels"], serde_json::json!([]));
    for (id, peer, direction) in [(a, b.as_str(), "out"), (b.as_str(), a, "in")] {
        let file = f.root.join("workspaces").join(id).join("bay.toml");
        let mut text = fs::read_to_string(&file).unwrap();
        text.push_str(&format!(
            r#"
[peers]
direction = "{direction}"
[[peers.channels]]
peer = "{peer}"
channel = "review"
direction = "{direction}"
type = "files.v1"
path = "share/report"
review = "each"
max_bytes = 1024
ttl_seconds = 300
"#
        ));
        fs::write(&file, text).unwrap();
        let review = f.ok(&["config", "refresh", "--id", id, "-n"]);
        let plan = review
            .split_once("Review ID: ")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap();
        f.ok(&["config", "refresh", "--id", id, "--confirm", plan]);
    }
    if live {
        f.bad(&["peer", "--id", &b, "identity"]);
        f.bad(&["peer", "--id", &b, "file", a, "review", "origin"]);
        f.bad(&["peer", "--id", &b, "request", a, "review"]);
        f.bad(&["peer", "--id", &b, "transform", a, "review", "missing"]);
    }
    let report = f.json(&channels);
    assert_eq!(report["channels"][0]["direction"], "in");
    assert_eq!(report["channels"][0]["type"], "files.v1");
    assert!(!report.to_string().contains("share/report"));
    assert!(!f.root.join("peers").exists());
    let pending =
        |actor: &str, peer: &str| f.json(&["peer", "--id", actor, "list", peer, "--pending"]);
    let queue = |actor: &str| f.json(&["peer", "--id", actor, "pending"]);
    assert_eq!(pending(&b, a), serde_json::json!([]));
    assert_eq!(queue(&b)["pending"], serde_json::json!([]));
    assert!(!f.root.join("peers").exists());
    fs::write(sender.join("project/share/report"), "later").unwrap();
    let offered = f.json(&["peer", "--id", a, "file", &b, "review", "origin"]);
    assert_eq!(offered["hex"], "7361766564006279746573");
    assert_eq!(offered["path"], "share/report");
    let exchange = offered["exchange_id"].as_str().unwrap();
    let release = offered["plan_id"].as_str().unwrap();
    let accept = ["peer", "--id", &b, "accept-file", a, exchange];
    assert_eq!(pending(a, &b)[0]["exchange_id"], exchange);
    assert_eq!(queue(a)["pending"], pending(a, &b));
    assert_eq!(queue(&b)["pending"], serde_json::json!([]));
    let unrelated = f.ok(&["enroll", "other", "--empty", "--yes"]);
    assert_eq!(pending(a, &unrelated), serde_json::json!([]));
    assert_eq!(pending(&b, a), serde_json::json!([]));
    f.bad(&accept);
    f.ok(&[
        "peer",
        "--id",
        a,
        "release",
        &b,
        exchange,
        "--confirm",
        release,
    ]);
    assert_eq!(pending(a, &b), serde_json::json!([]));
    let inbox = pending(&b, a);
    assert_eq!(inbox[0]["exchange_id"], exchange);
    assert_eq!(pending(&b, &unrelated), serde_json::json!([]));
    assert_eq!(queue(&b)["pending"], inbox);
    assert_eq!(queue(a)["pending"], serde_json::json!([]));
    assert!(inbox[0].get("hex").is_none() && inbox[0].get("path").is_none());
    f.bad(&["peer", "--id", &b, "receive", a, exchange, "-n"]);
    f.bad(&accept);
    std::os::unix::fs::symlink(f.src.join("share"), project.join("share")).unwrap();
    f.bad(&accept);
    fs::remove_file(project.join("share")).unwrap();
    fs::create_dir(project.join("share")).unwrap();
    let confirm = |plan: &str| f.run(&[&accept[..], &["--confirm", plan]].concat());
    let review = f.json(&accept);
    assert_eq!(review["hex"], offered["hex"]);
    assert!(!incoming.exists());
    if live {
        let changes = &review["review"];
        assert!(
            changes["effect"]
                .as_str()
                .unwrap()
                .contains("replace the host directory")
        );
        assert_eq!(changes["host"]["destination"], incoming.to_str().unwrap());
        assert_eq!(changes["host"]["removed"], serde_json::json!([]));
        let lock = fs::File::open(&project).unwrap();
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
        assert!(
            !confirm(review["plan_id"].as_str().unwrap())
                .status
                .success()
        );
        drop(lock);
        let moved = project.with_file_name("moved");
        fs::rename(&project, &moved).unwrap();
        fs::create_dir(&project).unwrap();
        fs::set_permissions(&project, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(project.join("share")).unwrap();
        f.bad(&accept);
        assert!(!incoming.exists());
        fs::remove_dir(project.join("share")).unwrap();
        fs::remove_dir(&project).unwrap();
        fs::rename(moved, &project).unwrap();
        fs::write(project.join("share/Report"), "mine").unwrap();
        f.bad(&accept);
        fs::remove_file(project.join("share/Report")).unwrap();
    } else {
        assert!(review["review"]["host"].is_null());
    }
    fs::write(project.join("other"), "unrelated").unwrap();
    assert!(
        !confirm(review["plan_id"].as_str().unwrap())
            .status
            .success()
    );
    fs::write(&incoming, "existing").unwrap();
    f.bad(&accept);
    assert_eq!(fs::read(&incoming).unwrap(), b"existing");
    fs::remove_file(&incoming).unwrap();
    let review = f.json(&accept);
    let token = review["plan_id"].as_str().unwrap();
    let result = confirm(token);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let received: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(fs::read(&incoming).unwrap(), b"saved\0bytes");
    assert_eq!(pending(&b, a), serde_json::json!([]));
    assert_eq!(pending(a, &b), serde_json::json!([]));
    assert_eq!(
        incoming.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    let receipt = received["undo_receipt"].as_str().unwrap();
    let points = f.json(&["checkpoint", "list", "--id", &b]);
    assert!(
        points
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "origin" && p["protected"] == true)
    );
    let undo = f.json(&["restore", "--id", &b, "--undo", receipt, "-n"]);
    if live {
        assert!(!receiver.join("project").exists());
        assert!(undo["target"].as_str().unwrap().contains("Live Mode"));
    }
    f.ok(&[
        "restore",
        "--id",
        &b,
        "--undo",
        receipt,
        "--confirm",
        undo["plan_id"].as_str().unwrap(),
    ]);
    assert!(!confirm(token).status.success());
    assert!(!incoming.exists());
    assert_eq!(fs::read(project.join("other")).unwrap(), b"unrelated");
    assert_eq!(fs::read(original).unwrap(), b"saved\0bytes");
    if live {
        let second = f.json(&["peer", "--id", a, "file", &b, "review", "origin"]);
        let id = second["exchange_id"].as_str().unwrap();
        f.ok(&[
            "peer",
            "--id",
            a,
            "release",
            &b,
            id,
            "--confirm",
            second["plan_id"].as_str().unwrap(),
        ]);
        let preview = f.json(&["peer", "--id", &b, "accept-file", a, id, "-n"]);
        f.ok(&["peer", "--id", &b, "reject", a, id]);
        f.bad(&[
            "peer",
            "--id",
            &b,
            "accept-file",
            a,
            id,
            "--confirm",
            preview["plan_id"].as_str().unwrap(),
        ]);
        assert!(!incoming.exists());
        let redo = f.json(&["checkpoint", "receipts", "--id", &b]);
        let undo_id = redo[0]["id"].as_str().unwrap();
        let plan = f.json(&["restore", "--id", &b, "--undo", undo_id, "-n"]);
        fs::write(project.join("other"), "later").unwrap();
        f.bad(&[
            "restore",
            "--id",
            &b,
            "--undo",
            undo_id,
            "--confirm",
            plan["plan_id"].as_str().unwrap(),
        ]);
        assert_eq!(fs::read(project.join("other")).unwrap(), b"later");
        assert!(!incoming.exists());
    }
}

#[test]
fn trash_keeps_private_history_and_never_changes_the_host() {
    let f = Fixture::new();
    let ws = f.enroll();
    let id = ws.file_name().unwrap().to_str().unwrap();
    let review = |action: &str| {
        f.json(&["trash", action, id, "-n"])["plan_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let commit = |action: &str, hash: &str| f.ok(&["trash", action, id, "--confirm", hash]);
    let stale = review("put");
    fs::write(ws.join("project/hello"), "private").unwrap();
    f.bad(&["trash", "put", id, "--confirm", &stale]);
    f.ok(&["checkpoint", "--id", id]);
    let before = f.json(&["checkpoint", "list", "--id", id]);
    let put = review("put");
    commit("put", &put);
    let archived = f.root.join("trash").join(id);
    assert!(!ws.exists());
    f.bad(&["plan", id]);
    let items = f.json(&["trash", "list"]);
    assert_eq!(items[0]["checkpoints"], 2);
    assert!(items[0]["logical_bytes"].as_u64().unwrap() > 0);
    f.bad(&["trash", "purge", id, "--confirm", &put]);
    let other = f.ok(&["enroll", "demo", "--empty", "--yes"]);
    f.bad(&["trash", "restore", id, "-n"]);
    f.ok(&["rename", "sibling", "--id", &other]);
    commit("restore", &review("restore"));
    assert_eq!(f.json(&["checkpoint", "list", "--id", id]), before);
    assert_eq!(
        fs::read_to_string(ws.join("project/hello")).unwrap(),
        "private"
    );
    f.bad(&["trash", "put", id, "--confirm", &put]);
    commit("put", &review("put"));
    let stale = review("purge");
    std::os::unix::fs::symlink(&f.src, archived.join("project/host")).unwrap();
    let cache = archived.join("project/cache");
    fs::create_dir(&cache).unwrap();
    let canary = f.src.join("hello");
    fs::set_permissions(&canary, fs::Permissions::from_mode(0o400)).unwrap();
    fs::hard_link(&canary, cache.join("alias")).unwrap();
    std::os::unix::fs::symlink(&f.src, cache.join("outside")).unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o500)).unwrap();
    f.bad(&["trash", "purge", id, "--confirm", &stale]);
    let purge = review("purge");
    commit("purge", &purge);
    commit("purge", &purge);
    f.bad(&["trash", "restore", id, "-n"]);
    assert_eq!(f.json(&["trash", "list"]), serde_json::json!([]));
    let replacement = f.root.join("purging").join(id);
    fs::create_dir(&replacement).unwrap();
    fs::set_permissions(&replacement, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(replacement.join("untouched"), "independent").unwrap();
    f.bad(&["trash", "purge", id, "--confirm", &purge]);
    assert!(replacement.join("untouched").exists());
    assert_eq!(
        canary.metadata().unwrap().permissions().mode() & 0o777,
        0o400
    );
    assert_eq!(fs::read_to_string(f.src.join("hello")).unwrap(), "original");
    f.ok(&["plan", &other]);
    f.ok(&["list"]);
}

#[test]
fn policy_audit_capacity_measures_the_validated_snapshot_only() {
    let f = Fixture::new();
    let ws = f.enroll();
    let id = ws.file_name().unwrap().to_str().unwrap();
    let path = ws.join("broker-audit.jsonl");
    let args = ["policy", "audit", "--capacity"];
    let limit = 16 << 20;
    assert_eq!(f.json(&args)["state"], "absent");
    assert!(!path.exists());
    f.bad(&["policy", "audit", "--unknown", "--capacity"]);
    let lock = ws.join("bay.lock");
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o400)).unwrap();
    f.bad(&args);
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
    f.ok(&[
        "policy",
        "grant-model",
        "private-route",
        "--url",
        "https://example.org/v1/chat/completions",
        "--model",
        "test",
        "--ttl",
        "5m",
    ]);
    let original = read(&path);
    let capacity = f.json(&args);
    assert_eq!(
        capacity,
        serde_json::json!({
            "schema":1, "workspace_id":id, "state":"normal", "used_bytes":original.len(),
            "limit_bytes":limit, "remaining_bytes":limit-original.len(), "decisions":1, "unknown":0
        })
    );
    assert_eq!(read(&path), original);
    let mut intent = original.lines().next().unwrap().as_bytes().to_vec();
    for (remaining, state) in [
        (limit / 8 + 1, "normal"),
        (limit / 8, "low"),
        (1024, "low"),
        (1023, "exhausted"),
        (1, "exhausted"),
        (0, "exhausted"),
    ] {
        intent.resize(limit - remaining - 1, b' ');
        intent.push(b'\n');
        fs::write(&path, &intent).unwrap();
        let capacity = f.json(&args);
        assert_eq!(capacity["state"], state);
        assert_eq!(capacity["unknown"], 1);
        assert_eq!(capacity["remaining_bytes"], remaining);
        intent.pop();
    }
    intent.extend_from_slice(b" \n");
    fs::write(&path, intent).unwrap();
    f.bad(&args);
    fs::write(&path, b"malformed\n").unwrap();
    let failure = f.run(&args);
    assert!(!failure.status.success() && failure.stdout.is_empty());
}

#[test]
fn policy_audit_distinguishes_interrupted_intents_and_rejects_untrusted_rows() {
    let f = Fixture::new();
    let ws = f.enroll();
    let path = ws.join("broker-audit.jsonl");
    let audit = ["policy", "audit"];
    let unknown = ["policy", "audit", "--unknown"];
    assert_eq!(f.json(&audit), serde_json::json!([]));
    assert!(!path.exists());
    f.ok(&[
        "policy",
        "grant-model",
        "chat",
        "--url",
        "https://example.org/v1/chat/completions",
        "--model",
        "test",
        "--ttl",
        "5m",
    ]);
    f.ok(&["policy", "revoke", "chat"]);
    let report = f.json(&audit);
    assert_eq!(report[0]["outcome"], "approved");
    assert_eq!(report[1]["outcome"], "revoked");
    assert_eq!(f.json(&unknown), serde_json::json!([]));
    assert!(!report.to_string().contains("example.org"));
    let text = read(&path);
    let mut lines = text.lines();
    let intent = lines.next().unwrap();
    let completion = lines.next().unwrap();
    let revoked = lines.next().unwrap();
    fs::write(&path, format!("{intent}\n{revoked}\n")).unwrap();
    let unresolved = f.json(&unknown);
    assert_eq!(unresolved[0]["outcome"], "unknown");
    assert_eq!(unresolved[0]["correlation"], report[0]["correlation"]);
    assert!(unresolved[0]["completed_at"].is_null());
    assert_eq!(unresolved.as_array().unwrap().len(), 1);
    fs::write(&path, format!("{intent}\n{revoked}\n{completion}\n")).unwrap();
    assert_eq!(f.json(&audit), report);
    let id = ws.file_name().unwrap().to_str().unwrap();
    for invalid in [
        format!("{intent}\n{completion}"),
        format!("{completion}\n"),
        format!("{intent}\n{completion}\n{completion}\n"),
        format!("{intent}\n{}\n", completion.replace("chat\"", "other\"")),
        format!("{intent}\n{{\"secret\":\"do-not-print\"}}\n"),
        format!(
            "{}\n",
            intent.replace(id, "00000000-0000-4000-8000-000000000001")
        ),
    ] {
        fs::write(&path, invalid).unwrap();
        let out = f.run(&unknown);
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("do-not-print"));
    }
    let mut all = serde_json::from_str::<Value>(revoked).unwrap();
    for field in ["slot", "operation", "expires"] {
        all[field] = Value::Null;
    }
    fs::write(&path, format!("{all}\n")).unwrap();
    assert_eq!(f.json(&audit)[0]["outcome"], "revoked");
    for field in ["epoch", "slot", "operation", "expires"] {
        let mut damaged = all.clone();
        damaged.as_object_mut().unwrap().remove(field);
        fs::write(&path, format!("{damaged}\n")).unwrap();
        f.bad(&audit);
    }
    fs::write(&path, text).unwrap();
    let lock = ws.join("bay.lock");
    let original = read(&lock);
    for kind in ["microvm", "fullvm"] {
        let mut cfg: toml::Table = toml::from_str(&original).unwrap();
        cfg["barrier"]["kind"] = kind.into();
        cfg["barrier"]
            .as_table_mut()
            .unwrap()
            .insert("image".into(), "a".repeat(64).into());
        cfg["network"]["mode"] = "off".into();
        cfg["workspace"]["exchange"] = false.into();
        fs::write(&lock, toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(f.json(&audit), report);
        assert_eq!(f.json(&unknown), serde_json::json!([]));
        let rejected = f.run(&[
            "export",
            "--key",
            "../key",
            "--out",
            "../vm.bay",
            "--verify",
        ]);
        assert!(
            !rejected.status.success()
                && String::from_utf8_lossy(&rejected.stderr).contains("full Process export")
        );
        assert!(!f._dir.path().join("vm.bay").exists() && !ws.join("last-export.json").exists());
        f.bad(&["policy", "revoke", "--all"]);
        f.bad(&[
            "policy",
            "grant-model",
            "chat",
            "--url",
            "https://example.org/v1/chat/completions",
            "--model",
            "demo",
            "--ttl",
            "1m",
        ]);
    }
    fs::write(lock, original).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    f.bad(&audit);
    let held = ws.join("held");
    fs::rename(&path, &held).unwrap();
    fs::set_permissions(&held, fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(held, path).unwrap();
    f.bad(&audit);
}

#[test]
fn route_review_binds_session_scope_and_survives_no_intervening_policy_change() {
    let f = Fixture::new();
    let ws = f.enroll();
    let grant = [
        "policy",
        "grant-model",
        "local",
        "--url",
        "http://127.0.0.1:9090/v1/chat/completions",
        "--model",
        "demo",
        "--ttl",
        "5m",
    ];
    let plan = f.json(&[&grant[..], &["-n"]].concat());
    assert_eq!(
        plan["review"]["workspace"],
        ws.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(plan["review"]["ttl_seconds"], 300);
    assert!(
        plan["review"]["scope"]
            .as_str()
            .unwrap()
            .contains("Every process")
    );
    assert!(!ws.join("broker.lock").exists() && !ws.join("broker.json").exists());
    let token = plan["plan_id"].as_str().unwrap();
    let confirm = ["--confirm", token];
    f.bad(&[&grant[..], &["-n"], &confirm].concat());
    for (position, value) in [
        (2, "other"),
        (4, "http://127.0.0.1:9091/v1/chat/completions"),
        (6, "other"),
        (8, "6m"),
    ] {
        let mut changed = grant;
        changed[position] = value;
        f.bad(&[&changed[..], &confirm].concat());
    }
    let other = f.ok(&["enroll", "second", "--empty", "--yes"]);
    f.bad(&[&grant[..], &["--id", &other], &confirm].concat());
    assert_eq!(f.json(&["policy", "list"]), serde_json::json!([]));
    f.ok(&[&grant[..], &confirm].concat());
    let git = [
        "policy",
        "grant-git",
        "repo",
        "--url",
        "https://example.org/test.git",
        "--ttl",
        "1h",
        "--operation",
        "fetch",
    ];
    let fetch = f.json(&[&git[..], &["--dry-run"]].concat());
    assert_eq!(fetch["review"]["existing_routes"], 1);
    let mut push = git;
    push[8] = "push";
    let publish = f.json(&[&push[..], &["-n"]].concat());
    assert!(
        publish["review"]["scope"]
            .as_str()
            .unwrap()
            .contains("any ref")
    );
    let approve = ["--confirm", fetch["plan_id"].as_str().unwrap()];
    f.bad(&[&push[..], &approve].concat());
    f.ok(&[&git[..], &approve].concat());
    f.ok(&["policy", "revoke", "--all"]);
    f.bad(&[&grant[..], &confirm].concat());
    f.bad(&[&git[..], &approve].concat());
    assert_eq!(f.json(&["policy", "list"]), serde_json::json!([]));
}

#[test]
fn account_grants_bind_each_workspace_to_one_private_operation_and_revision() {
    let f = Fixture::new();
    let ws = f.enroll();
    let other = f.ok(&[
        "enroll",
        "second",
        "--empty",
        "--network",
        "balanced",
        "--yes",
    ]);
    let dir = tempfile::tempdir_in("/dev/shm").unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let secret = dir.path().join("host-only");
    fs::write(&secret, "Bearer fixture-secret").unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
    let accounts = f.root.join("accounts");
    fs::create_dir(&accounts).unwrap();
    fs::set_permissions(&accounts, fs::Permissions::from_mode(0o700)).unwrap();
    let slot = accounts.join("work.toml");
    let publish = |scope: &str| {
        let tmp = accounts.join("staging");
        fs::write(&tmp, format!("version=1\nheader='Authorization'\ncredential_ref='{}'\nmax_ttl_seconds=300\n{scope}", secret.display())).unwrap();
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(tmp, &slot).unwrap();
    };
    let grant = [
        "policy",
        "grant-model",
        "chat",
        "--model",
        "demo",
        "--ttl",
        "5m",
        "--account",
        "work",
    ];
    let preview = [&grant[..], &["-n"]].concat();
    f.bad(&preview);
    let model =
        "operation='model.chat'\nmodel='demo'\nurl='https://api.example.org/v1/chat/completions'";
    publish(model);
    f.bad(&grant);
    f.bad(
        &[
            &preview[..],
            &["--url", "https://other.example.org/v1/chat/completions"],
        ]
        .concat(),
    );
    f.bad(
        &[
            &preview[..],
            &[
                "--credential-ref",
                secret.to_str().unwrap(),
                "--header",
                "Authorization",
            ],
        ]
        .concat(),
    );
    for (index, value) in [(4, "other"), (6, "301s"), (8, "../work")] {
        let mut bad = preview.clone();
        bad[index] = value;
        f.bad(&bad);
    }
    let review = f.json(&preview);
    assert_eq!(review["review"]["route"]["account"], "work");
    assert!(!review.to_string().contains("host-only"));
    let confirm = [
        &grant[..],
        &["--confirm", review["plan_id"].as_str().unwrap()],
    ]
    .concat();
    f.bad(&[&confirm[..], &["--id", &other]].concat());
    publish(model);
    f.bad(&confirm);
    assert!(!ws.join("broker.json").exists());
    for id in ["demo", other.as_str()] {
        let plan = f.json(&[&preview[..], &["--id", id]].concat());
        f.ok(&[
            &grant[..],
            &["--id", id, "--confirm", plan["plan_id"].as_str().unwrap()],
        ]
        .concat());
        let routes = f.json(&["policy", "list", "--id", id]);
        assert_eq!(routes[0]["status"], "eligible");
        assert_eq!(routes[0]["account"], "work");
    }
    assert!(
        !fs::read_to_string(ws.join("broker.json"))
            .unwrap()
            .contains("fixture-secret")
    );
    let mut alternate = grant;
    alternate[2] = "alternate";
    let second = f.json(&[&alternate[..], &["-n"]].concat());
    f.ok(&[
        &alternate[..],
        &["--confirm", second["plan_id"].as_str().unwrap()],
    ]
    .concat());
    f.ok(&[
        "policy",
        "grant-model",
        "work",
        "--model",
        "demo",
        "--ttl",
        "5m",
        "--url",
        "https://api.example.org/v1/chat/completions",
    ]);
    publish("operation='git.fetch'\nurl='https://example.org/team/project.git'");
    for id in ["demo", other.as_str()] {
        assert_eq!(
            f.json(&["policy", "list", "--id", id])[0]["status"],
            "withheld"
        );
    }
    fs::remove_file(&slot).unwrap();
    let inventory = ["policy", "inventory", "--account", "work"];
    let saved = f.json(&inventory);
    assert_eq!(saved["examined"], 2);
    let ids = saved["matches"].as_array().unwrap();
    assert_eq!(ids.len(), 2);
    for row in ids {
        let count = if row["id"] == other { 1 } else { 2 };
        let grants = row["saved"].as_array().unwrap();
        assert_eq!(grants.len(), count);
        for grant in grants {
            assert_eq!(grant["operation"], "model.chat");
            assert!(grant["expires"].is_u64());
            assert_eq!(grant.as_object().unwrap().len(), 2);
        }
    }
    for sensitive in [
        "host-only",
        "fixture-secret",
        "alternate",
        "example.org",
        "Authorization",
    ] {
        assert!(!saved.to_string().contains(sensitive));
    }
    f.bad(&["policy", "inventory", "--account", "../work"]);
    f.bad(&["policy", "inventory", "--account", "work", "--id", &other]);
    assert_eq!(
        f.json(&["policy", "inventory", "--account", "Work"])["matches"],
        serde_json::json!([])
    );
    let other_policy = f.root.join("workspaces").join(&other).join("broker.json");
    let copy = fs::read(&other_policy).unwrap();
    fs::write(&other_policy, b"unreadable-private-data").unwrap();
    let broken = f.run(&inventory);
    assert!(!broken.status.success());
    let partial: Value = serde_json::from_slice(&broken.stdout).unwrap();
    assert_eq!(partial["unavailable"], serde_json::json!([other]));
    assert_eq!(partial["matches"].as_array().unwrap().len(), 1);
    assert!(!String::from_utf8_lossy(&broken.stderr).contains("unreadable-private-data"));
    let held = other_policy.with_extension("held");
    fs::rename(&other_policy, &held).unwrap();
    let missing = f.run(&inventory);
    assert!(!missing.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&missing.stdout).unwrap(),
        partial
    );
    fs::rename(&held, &other_policy).unwrap();
    fs::write(&other_policy, copy).unwrap();
    let revoke = ["policy", "revoke", "--account", "work"];
    let before = f.json(&["policy", "list"]);
    f.bad(&["policy", "revoke", "--account", "unknown"]);
    f.bad(&[&revoke[..], &["--all"]].concat());
    f.bad(&[&revoke[..], &["chat"]].concat());
    assert_eq!(f.json(&["policy", "list"]), before);
    f.ok(&revoke);
    f.bad(&revoke);
    let saved = f.json(&inventory);
    assert_eq!(saved["matches"].as_array().unwrap().len(), 1);
    assert_eq!(saved["matches"][0]["id"], other);
    let remaining = f.json(&["policy", "list"]);
    assert_eq!(remaining, serde_json::json!([before[2]]));
    assert_eq!(remaining[0]["name"], "work");
    assert_eq!(remaining[0]["status"], "eligible");
    assert_eq!(
        f.json(&["policy", "list", "--id", &other])[0]["account"],
        "work"
    );
    let audit = read(&ws.join("broker-audit.jsonl"));
    let withdrawn: Vec<_> = audit
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["decision"] == "revoked")
        .map(|row| row["slot"].clone())
        .collect();
    assert_eq!(withdrawn, vec!["chat", "alternate"]);
    assert!(!audit.contains("fixture-secret") && !audit.contains("host-only"));
    publish("operation='git.fetch'\nurl='https://example.org/team/project.git'");
    f.bad(&preview);
    let mut fetch = [
        "policy",
        "grant-git",
        "read",
        "--operation",
        "fetch",
        "--account",
        "work",
        "--ttl",
        "5m",
        "-n",
    ];
    assert_eq!(f.json(&fetch)["review"]["route"]["operation"], "fetch");
    fetch[4] = "push";
    f.bad(&fetch);
    fetch[4] = "fetch";
    fs::set_permissions(&slot, fs::Permissions::from_mode(0o644)).unwrap();
    f.bad(&fetch);
    fs::remove_file(&slot).unwrap();
    std::os::unix::fs::symlink(&secret, &slot).unwrap();
    f.bad(&fetch);
}

#[test]
fn credential_review_hides_values_and_rejects_a_replaced_reference() {
    let f = Fixture::new();
    let ws = f.enroll();
    let dir = tempfile::tempdir_in("/dev/shm").unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let secret = dir.path().join("synthetic-header");
    let replace = |text: &str| {
        let tmp = dir.path().join("new");
        fs::write(&tmp, text).unwrap();
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(tmp, &secret).unwrap();
    };
    replace("Bearer unique-fixture");
    let grant = [
        "policy",
        "grant-model",
        "local",
        "--url",
        "http://127.0.0.1:9090/v1/chat/completions",
        "--model",
        "demo",
        "--ttl",
        "5m",
        "--header",
        "Authorization",
        "--credential-ref",
        secret.to_str().unwrap(),
    ];
    let preview = || {
        let out = f.ok(&[&grant[..], &["-n"]].concat());
        assert!(
            !out.contains("synthetic-header")
                && !out.contains("unique-fixture")
                && !out.contains("fingerprint")
        );
        let plan: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(plan["review"]["route"]["header"], "Authorization");
        plan["plan_id"].as_str().unwrap().to_owned()
    };
    // Invalid header syntax is knowable only by reading the value. Neither
    // the preview nor a stale approval may consult it or publish a route.
    replace("two\nlines");
    let malformed = preview();
    assert!(!ws.join("broker.lock").exists());
    let stale = f.run(&[&grant[..], &["--confirm", "wrong"]].concat());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("grant changed"));
    f.bad(&[&grant[..], &["--confirm", &malformed]].concat());
    assert!(!ws.join("broker.json").exists());
    replace("Bearer unique-fixture");
    let old = preview();
    assert_eq!(preview(), old);
    replace("Bearer unique-fixture");
    f.bad(&[&grant[..], &["--confirm", &old]].concat());
    assert!(!ws.join("broker.json").exists());
    f.ok(&[&grant[..], &["--confirm", &preview()]].concat());
    assert_eq!(f.json(&["policy", "list"])[0]["status"], "eligible");
    f.ok(&["policy", "revoke", "local"]);
}

#[test]
fn trash_requires_explicit_withdrawal_and_keeps_removed_group_members_visible() {
    let f = Fixture::new();
    let ws = f.enroll();
    let id = ws.file_name().unwrap().to_str().unwrap();
    let plan = f.json(&["group", "create", "work", id, "-n"]);
    f.ok(&[
        "group",
        "create",
        "work",
        id,
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    f.ok(&[
        "policy",
        "grant-model",
        "local",
        "--url",
        "http://127.0.0.1:9000/v1/chat/completions",
        "--model",
        "demo",
        "--ttl",
        "5m",
        "--id",
        id,
    ]);
    f.bad(&["trash", "put", id, "-n"]);
    f.ok(&["policy", "revoke", "--all", "--id", id]);
    let plan = f.json(&["trash", "put", id, "-n"]);
    f.ok(&[
        "trash",
        "put",
        id,
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    let group = f.ok(&["group", "show", "work"]);
    assert!(group.contains(id));
    f.bad(&["group", "update", "work", id, "-n"]);
}

#[test]
fn trash_refuses_running_or_unresolved_state() {
    let f = Fixture::new();
    let ws = f.enroll();
    for marker in [
        "scope",
        "control.sock",
        "migrating",
        "updating",
        "transfer.hold",
        "machine.json",
    ] {
        fs::write(ws.join(marker), "held").unwrap();
        f.bad(&["trash", "put", "demo", "-n"]);
        fs::remove_file(ws.join(marker)).unwrap();
    }
    let locked = fs::File::open(&ws).unwrap();
    rustix::fs::flock(
        &locked,
        rustix::fs::FlockOperation::NonBlockingLockExclusive,
    )
    .unwrap();
    f.bad(&["trash", "put", "demo", "-n"]);
    drop(locked);
    f.ok(&["trash", "put", "demo", "-n"]);
}

#[test]
fn malformed_configuration_does_not_echo_private_lines_or_rejected_values() {
    let f = Fixture::new();
    let ws = f.enroll();
    let id = ws.file_name().unwrap().to_str().unwrap();
    let lock = ws.join("bay.lock");
    let original = fs::read(&lock).unwrap();
    let refused = |args: &[&str]| {
        let out = f.run(args);
        let diagnostic = String::from_utf8(out.stderr).unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(diagnostic.contains("invalid TOML") && !diagnostic.contains("private-sentinel"));
        diagnostic
    };
    let global = f.root.join("defaults.toml");
    fs::write(&global, "[entry]\nargv = ['private-sentinel'\n").unwrap();
    fs::set_permissions(&global, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(refused(&["config", "refresh", "--id", id, "-n"]).contains("byte offset"));
    fs::remove_file(global).unwrap();
    let prefs = ws.join("bay.toml");
    let text = fs::read_to_string(&prefs).unwrap();
    fs::write(&prefs, format!("{text}\nprivate-sentinel = 1\n")).unwrap();
    refused(&["config", "refresh", "--id", id, "-n"]);
    assert_eq!(fs::read(&lock).unwrap(), original);
    fs::write(lock, "name = 'private-sentinel\n").unwrap();
    refused(&["status", "--id", id]);
    refused(&["start", id]);
    assert!(!ws.join("control.sock").exists());
}

#[test]
fn explain_attributes_current_inputs_without_rewriting_the_approved_lock() {
    let f = Fixture::new();
    let defaults = f.root.join("defaults.toml");
    fs::write(&defaults, "[entry]\nkind='exec'\nargv=['old']\n[checkpoints]\nretain=8\n[lifecycle]\non_empty='keep'\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let path = f._dir.path().join("daily.toml");
    fs::write(&path, "schema=1\n[settings.entry]\nkind='shell'\n[settings.checkpoints]\nfrequency='frequent'\nretain=6\n").unwrap();
    let diff = f.ok(&[
        "profile",
        "diff",
        "--channel",
        "daily",
        path.to_str().unwrap(),
    ]);
    let pin = diff.split_whitespace().last().unwrap();
    f.ok(&[
        "profile",
        "publish",
        "--channel",
        "daily",
        "--approve-scope",
        pin,
    ]);
    let id = f.ok(&[
        "enroll",
        "explain",
        "--from",
        ".",
        "--quiesced",
        "--profile",
        "daily",
        "--yes",
    ]);
    let ws = f.root.join("workspaces").join(id);
    let lock = read(&ws.join("bay.lock"));
    let explain = ["config", "explain", "--sources"];
    let before = f.json(&explain);
    assert_eq!(before["pending"], false);
    assert_eq!(
        before["candidate_sources"]["entry.kind"],
        before["candidate"]["pins"][0]
    );
    assert_eq!(before["candidate_sources"]["entry.argv"], "built-in");
    assert_eq!(before["candidate"]["entry"]["argv"], serde_json::json!([]));
    assert_eq!(
        before["candidate_sources"]["lifecycle.on_empty"],
        "defaults.toml"
    );
    assert_eq!(
        before["candidate_sources"]["checkpoints.on_open"],
        "checkpoints.frequency"
    );
    assert_eq!(before["active"]["checkpoints"]["on_open"], true);
    let local = ws.join("bay.toml");
    let approval = ["config", "explain", "updates.approval"];
    let individual = f.json(&approval);
    assert_eq!(individual["active"], "individual");
    assert_eq!(individual["source"], "built-in");
    assert_eq!(before["active_sources"]["updates.approval"], "built-in");
    let original = read(&local);
    fs::write(
        &local,
        format!("{original}\n[updates]\napproval='followers'\n"),
    )
    .unwrap();
    let opt_in = f.json(&approval);
    assert_eq!(opt_in["active"], "individual");
    assert_eq!(opt_in["candidate"], "followers");
    assert_eq!(opt_in["pending"], true);
    assert_eq!(
        opt_in["without_override"],
        serde_json::json!({"source":"built-in","value":"individual"})
    );
    fs::write(&local, original).unwrap();
    fs::write(
        &local,
        format!("{}\n[checkpoints]\nretain=2\non_open=false\n", read(&local)),
    )
    .unwrap();
    fs::write(f.src.join("bay.toml"), "[network]\nmode='off'\n").unwrap();
    let after = f.json(&explain);
    assert_eq!(after["pending"], true);
    assert_eq!(after["active"], before["active"]);
    assert_eq!(after["candidate"]["checkpoints"]["retain"], 2);
    assert_eq!(after["active"]["checkpoints"]["retain"], 6);
    assert_eq!(
        after["candidate_sources"]["checkpoints.on_open"],
        "bay.toml"
    );
    assert_eq!(after["candidate_sources"]["network.mode"], "built-in");
    assert_eq!(
        before["active_sources"]["lifecycle.on_empty"],
        "defaults.toml"
    );
    assert_eq!(
        before["active_sources"]["checkpoints.on_open"],
        "checkpoints.frequency"
    );
    let retention = f.json(&["config", "explain", "checkpoints.retain"]);
    assert_eq!(retention["active"], 6);
    assert_eq!(retention["active_source"], before["candidate"]["pins"][0]);
    assert_eq!(after["active_sources"], before["candidate_sources"]);
    assert_eq!(retention["candidate"], 2);
    assert_eq!(
        retention["layers"],
        serde_json::json!([
            {"source":"built-in","value":3},
            {"source":"defaults.toml","value":8},
            {"source":before["candidate"]["pins"][0],"value":6},
            {"source":"bay.toml","value":2}
        ])
    );
    assert_eq!(retention["without_override"], retention["layers"][2]);
    let open = f.json(&["config", "explain", "checkpoints.on_open"]);
    assert_eq!(open["candidate"], false);
    assert_eq!(
        open["without_override"],
        serde_json::json!({"source":"checkpoints.frequency","value":true})
    );
    let entry = ["config", "explain", "entry"];
    let current = f.json(&entry);
    assert!(current["without_override"].is_null());
    assert_eq!(
        current["active"]["command"],
        serde_json::json!(["/bin/bash", "-i"])
    );
    let pending = read(&local);
    fs::write(
        &local,
        format!("{pending}\n[entry]\nkind='exec'\nargv=['echo','hello']\ncwd='project:/src'\n"),
    )
    .unwrap();
    let section = f.json(&entry);
    assert_eq!(section["candidate"]["directory"], "/work/repo/src");
    assert_eq!(
        section["candidate"]["command"],
        serde_json::json!(["echo", "hello"])
    );
    assert_eq!(section["candidate_sources"]["kind"], "bay.toml");
    assert_eq!(section["without_override"]["value"], current["active"]);
    assert_eq!(
        section["without_override"]["sources"]["kind"],
        before["candidate"]["pins"][0]
    );
    assert_eq!(section["without_override"]["sources"]["argv"], "built-in");
    fs::write(&local, pending).unwrap();
    let command = f.json(&["config", "explain", "entry.argv"]);
    assert_eq!(command["layers"], serde_json::json!([]));
    assert_eq!(command["candidate"], serde_json::json!([]));
    f.bad(&["config", "explain", "checkpoints.missing"]);
    f.bad(&["config", "explain", "owner"]);
    fs::write(local, "invalid = [").unwrap();
    f.bad(&explain);
    assert_eq!(f.ok(&["config", "explain"]), lock.trim());
    assert_eq!(read(&ws.join("bay.lock")), lock);
}

#[test]
fn broken_defaults_never_authorize_a_proposal_without_the_global_layer() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let defaults = f.root.join("defaults.toml");
    fs::write(&defaults, "[network]\nmode='off'\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let ws = f.enroll();
    let approved = f.ok(&["config", "explain"]);
    let previous = f.root.join("retired.toml");
    fs::rename(&defaults, &previous).unwrap();
    let hash = f
        .ok(&["config", "refresh", "-n"])
        .split_once("Review ID: ")
        .unwrap()
        .1
        .to_owned();
    for target in [f.root.join("absent"), previous.clone()] {
        symlink(&target, &defaults).unwrap();
        assert_eq!(f.json(&["plan"])["settings_review"], "unavailable");
        f.bad(&["config", "refresh", "-n"]);
        f.bad(&["config", "refresh", "--confirm", &hash]);
        f.bad(&["enroll", "unapproved", "--empty", "--yes"]);
        assert_eq!(f.ok(&["config", "explain"]), approved);
        assert_eq!(read(&ws.join("bay.lock")).trim(), approved);
        fs::remove_file(&defaults).unwrap();
    }
    fs::rename(previous, defaults).unwrap();
    assert_eq!(f.json(&["plan"])["settings_review"], "current");
}

#[test]
fn defaults_revision_is_reviewed_even_when_the_effective_value_is_unchanged() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let path = f.root.join("defaults.toml");
    let first = "[checkpoints]\nretain=4\n";
    fs::write(&path, first).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let ws = f.enroll();
    let lock = ws.join("bay.lock");
    let before = read(&lock);
    let digest = |text: &str| format!("{:x}", Sha256::digest(text));
    let report = || f.json(&["config", "explain", "--sources"]);
    assert_eq!(report()["active"]["defaults_sha256"], digest(first));
    let second = format!("{first}# private comment\n");
    fs::write(&path, &second).unwrap();
    let changed = report();
    assert_eq!(
        changed["active"]["checkpoints"],
        changed["candidate"]["checkpoints"]
    );
    assert_eq!(changed["candidate"]["defaults_sha256"], digest(&second));
    assert_eq!(changed["pending"], true);
    let review = || {
        f.ok(&["config", "refresh", "-n"])
            .split_once("Review ID: ")
            .unwrap()
            .1
            .to_owned()
    };
    let stale = review();
    fs::write(&path, first).unwrap();
    f.bad(&["config", "refresh", "--confirm", &stale]);
    assert_eq!(read(&lock), before);
    fs::write(&path, &second).unwrap();
    f.ok(&["config", "refresh", "--confirm", &review()]);
    assert!(!read(&lock).contains("private comment"));
    assert_eq!(report()["active"]["defaults_sha256"], digest(&second));
    fs::remove_file(&path).unwrap();
    assert!(report()["candidate"]["defaults_sha256"].is_null());
    let prefs = ws.join("bay.toml");
    fs::write(
        &prefs,
        format!("defaults_sha256='{}'\n{}", digest(first), read(&prefs)),
    )
    .unwrap();
    f.bad(&["config", "refresh", "-n"]);
}

#[test]
fn historical_sources_change_only_after_review_and_legacy_locks_stay_unknown() {
    let f = Fixture::new();
    let ws = f.enroll();
    let path = ws.join("bay.lock");
    let defaults = f.root.join("defaults.toml");
    let explain = ["config", "explain", "checkpoints.retain"];
    fs::write(&defaults, "[checkpoints]\nretain=3\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let drift = f.json(&explain);
    assert_eq!(drift["active"], drift["candidate"]);
    assert_eq!(drift["active_source"], "built-in");
    assert_eq!(drift["source"], "defaults.toml");
    assert_eq!(drift["pending"], true);
    let preview = || {
        f.ok(&["config", "refresh", "-n"])
            .split_once("Review ID: ")
            .unwrap()
            .1
            .to_owned()
    };
    let plan = preview();
    fs::remove_file(&defaults).unwrap();
    f.bad(&["config", "refresh", "--confirm", &plan]);
    assert_eq!(f.json(&explain)["pending"], false);
    let mut old: toml::Table = toml::from_str(&read(&path)).unwrap();
    old.remove("origins").unwrap();
    let legacy = toml::to_string(&old).unwrap();
    fs::write(&path, &legacy).unwrap();
    assert_eq!(f.json(&["plan"])["settings_review"], "current");
    assert!(f.json(&explain)["active_source"].is_null());
    assert_eq!(read(&path), legacy);
    f.ok(&["config", "refresh", "--confirm", &preview()]);
    assert_eq!(f.json(&explain)["active_source"], "built-in");
    let local = ws.join("bay.toml");
    fs::write(
        &local,
        format!("{}\n[origins]\n'entry.kind'='fake'\n", read(&local)),
    )
    .unwrap();
    f.bad(&["config", "refresh", "-n"]);
    assert!(!f.ok(&["config", "explain"]).contains("fake"));
}

#[test]
fn group_review_covers_only_the_exact_approved_data_revision_and_recipients() {
    let f = Fixture::new();
    let data = f._dir.path().join("notes");
    let publish = |text: &str, target: &str| {
        fs::write(&data, text).unwrap();
        let diff = f.ok(&[
            "profile",
            "diff-file",
            "--channel",
            "team",
            "--mode",
            "managed",
            "--to",
            target,
            data.to_str().unwrap(),
        ]);
        let digest = diff.split_whitespace().last().unwrap();
        f.ok(&[
            "profile",
            "publish",
            "--channel",
            "team",
            "--approve-scope",
            digest,
        ]);
        digest.to_owned()
    };
    let pin = publish("old", "notes.txt");
    let enroll = |name: &str, profile: &str| {
        let id = f.ok(&["enroll", name, "--empty", "--yes", "--profile", profile]);
        f.root.join("workspaces").join(id)
    };
    let left = enroll("left", "team");
    let right = enroll("right", "@team");
    let individual = enroll("local", "team");
    let pinned = enroll("pinned", &pin);
    let late = enroll("late", "team");
    let opt_in = |ws: &Path| {
        let path = ws.join("bay.toml");
        fs::write(
            &path,
            format!("{}\n[updates]\napproval='followers'\n", read(&path)),
        )
        .unwrap();
        let id = ws.file_name().unwrap().to_str().unwrap();
        let plan = f.ok(&["config", "refresh", "--id", id, "-n"]);
        let hash = plan
            .split_once("Review ID: ")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap();
        f.ok(&["config", "refresh", "--id", id, "--confirm", hash]);
    };
    for ws in [&left, &right, &pinned] {
        opt_in(ws);
    }
    let preview = || f.ok(&["profile", "refresh", "--followers", "team", "-n"]);
    let review = || preview().split_once("Review ID: ").unwrap().1.to_owned();
    publish("new", "notes.txt");
    let stale = review();
    assert!(preview().contains("2 eligible"));
    assert_eq!(read(&left.join("home/notes.txt")), "old");
    publish("newer", "notes.txt");
    f.bad(&[
        "profile",
        "refresh",
        "--followers",
        "team",
        "--confirm",
        &stale,
    ]);
    let stale = review();
    opt_in(&late);
    publish("latest", "notes.txt");
    f.bad(&[
        "profile",
        "refresh",
        "--followers",
        "team",
        "--confirm",
        &stale,
    ]);
    let stale = review();
    let changed = right.join("home/notes.txt");
    fs::set_permissions(&changed, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&changed, "diverged").unwrap();
    f.bad(&[
        "profile",
        "refresh",
        "--followers",
        "team",
        "--confirm",
        &stale,
    ]);
    assert_eq!(read(&left.join("home/notes.txt")), "old");
    let approved = review();
    f.ok(&[
        "profile",
        "refresh",
        "--followers",
        "team",
        "--confirm",
        &approved,
    ]);
    f.bad(&[
        "profile",
        "refresh",
        "--followers",
        "team",
        "--confirm",
        &approved,
    ]);
    for ws in [left, late] {
        assert_eq!(read(&ws.join("home/notes.txt")), "latest");
    }
    for ws in [individual, pinned] {
        assert_eq!(read(&ws.join("home/notes.txt")), "old");
    }
    assert_eq!(read(&changed), "diverged");
    publish("set number", ".vimrc");
    assert!(preview().contains("0 eligible"));
}

fn review_words(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn enrollment_discloses_inherited_and_default_conversation_policy_once() {
    let f = Fixture::new();
    let defaults = f.root.join("defaults.toml");
    fs::write(&defaults, "[checkpoints]\ninclude_private_notes=false\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o644)).unwrap();
    f.bad(&["enroll", "review", "--empty", "-n"]);
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let preview = f.run(&["enroll", "review", "--empty", "-n"]);
    let report = String::from_utf8(preview.stderr).unwrap();
    assert!(preview.status.success(), "{report}");
    let summary = review_words(&report);
    for (field, label, effective, source) in [
        ("include_session", "OMP Pi conversations", "on", "built-in"),
        ("include_attachments", "Attachments", "on", "built-in"),
        (
            "include_private_notes",
            "Private notes",
            "off",
            "defaults.toml",
        ),
        ("encrypt_session", "Encryption", "on", "built-in"),
    ] {
        assert_eq!(summary.matches(label).count(), 1, "{report}");
        let value = summary
            .split_once(label)
            .unwrap()
            .1
            .split_whitespace()
            .next();
        assert_eq!(value, Some(effective), "{report}");
        let key = format!("checkpoints.{field}");
        let mut values = report.lines().filter_map(|line| {
            let (name, origin) = line.split_once(':')?;
            (name.trim() == key).then(|| origin.trim())
        });
        assert_eq!(values.next(), Some(source), "{report}");
        assert_eq!(values.next(), None);
    }
}

#[test]
fn profile_head_changes_require_review_for_each_follower() {
    let f = Fixture::new();
    let vim = f._dir.path().join("vimrc");
    let publish = |text: &str| {
        fs::write(&vim, text).unwrap();
        let review = f.ok(&[
            "profile",
            "diff-file",
            "--channel",
            "daily",
            "--mode",
            "managed",
            "--to",
            ".vimrc",
            vim.to_str().unwrap(),
        ]);
        let digest = review.split_whitespace().last().unwrap();
        f.ok(&[
            "profile",
            "publish",
            "--channel",
            "daily",
            "--approve-scope",
            digest,
        ]);
    };
    publish("set number\n");
    let preview = f.run(&["enroll", "review", "--empty", "--profile", "daily", "-n"]);
    let report = String::from_utf8(preview.stderr).unwrap();
    assert!(preview.status.success(), "{report}");
    assert!(report.contains("empty private project; host exchange disabled"));
    assert!(report.contains("daily: managed /home/dev/.vimrc (11 bytes)"));
    assert!(!report.contains("set number") && !report.contains(vim.to_str().unwrap()));
    assert!(preview.stdout.is_empty());
    let enroll = |name: &str| {
        let id = f.ok(&["enroll", name, "--empty", "--profile", "daily", "--yes"]);
        f.root.join("workspaces").join(id).join("home/.vimrc")
    };
    let left = enroll("left");
    let right = enroll("right");
    publish("set nonumber\n");
    for name in ["left", "right"] {
        assert_eq!(f.json(&["plan", name])["settings_review"], "pending");
    }
    assert_eq!(read(&left), "set number\n");
    let review = f.ok(&["config", "refresh", "--id", "left", "-n"]);
    let id = review
        .split_once("Review ID: ")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap();
    f.bad(&["config", "refresh", "--id", "right", "--confirm", id]);
    let ws = left.parent().unwrap().parent().unwrap();
    let lock = read(&ws.join("bay.lock"));
    fs::set_permissions(&left, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&left, "private edit").unwrap();
    f.bad(&["config", "refresh", "--id", "left", "--confirm", id]);
    let conflict = f.run(&["config", "refresh", "--id", "left", "-n"]);
    assert!(!conflict.status.success());
    assert!(!String::from_utf8_lossy(&conflict.stdout).contains("Review ID:"));
    assert_eq!(read(&left), "private edit");
    assert_eq!(read(&ws.join("bay.lock")), lock);
    assert!(!ws.join("updating").exists());
    assert!(!ws.join("profiles.pending").exists());
    let repair = ["profile", "repair", ".vimrc", "--id", "left"];
    let preview = || f.json(&[&repair[..], &["-n"]].concat());
    let newer = enroll("newer");
    let ledger = ws.join("profiles.lock");
    let installed = fs::read(&ledger).unwrap();
    let other = newer
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("profiles.lock");
    fs::set_permissions(&ledger, fs::Permissions::from_mode(0o600)).unwrap();
    fs::copy(other, &ledger).unwrap();
    let mismatch = f.json(&["plan", "left"]);
    assert_eq!(mismatch["managed_files"], "unavailable");
    assert!(mismatch.get("managed_conflict").is_none());
    assert!(!f.ok(&["status", "left"]).contains("profile repair"));
    fs::set_permissions(&ledger, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&ledger, installed).unwrap();
    let blocked = f.json(&["plan", "left"]);
    assert_eq!(blocked["settings_review"], "pending");
    assert_eq!(blocked["managed_files"], "conflict");
    assert_eq!(blocked["decision"], "inspect_profiles_before_open");
    assert_eq!(blocked["managed_conflict"], ".vimrc");
    assert!(!blocked.to_string().contains("private edit"));
    assert!(
        f.ok(&["status", "left"])
            .contains("bay profile repair ./.vimrc --id")
    );
    let stale = preview();
    assert!(!stale.to_string().contains("private edit"));
    assert!(!stale.to_string().contains("set number"));
    assert!(!ws.join("profile-recovery").exists());
    assert!(!ws.join("profiles.repair").exists());
    fs::write(&left, "later edit").unwrap();
    f.bad(
        &[
            &repair[..],
            &["--confirm", stale["plan_id"].as_str().unwrap()],
        ]
        .concat(),
    );
    assert_eq!(read(&left), "later edit");
    let plan = preview();
    let confirm = [
        &repair[..],
        &["--confirm", plan["plan_id"].as_str().unwrap()],
    ]
    .concat();
    let saved = ws.join(plan["preserved"].as_str().unwrap());
    assert_eq!(f.json(&confirm)["repaired"], true);
    assert_eq!(read(&saved), "later edit");
    assert_eq!(read(&left), "set number\n");
    assert_eq!(read(&ws.join("bay.lock")), lock);
    let pending = f.json(&["plan", "left"]);
    assert_eq!(pending["settings_review"], "pending");
    assert_eq!(pending["managed_files"], "verified");
    assert!(pending.get("managed_conflict").is_none());
    f.bad(&confirm);
    fs::set_permissions(&left, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&left, "later edit").unwrap();
    f.bad(&confirm);
    assert_eq!(read(&left), "later edit");
    let repeated = preview();
    assert_ne!(repeated["preserved"], plan["preserved"]);
    f.ok(&[
        &repair[..],
        &["--confirm", repeated["plan_id"].as_str().unwrap()],
    ]
    .concat());
    fs::remove_file(&left).unwrap();
    let missing = preview();
    assert!(missing["preserved"].is_null());
    let replace = [
        &repair[..],
        &["--confirm", missing["plan_id"].as_str().unwrap()],
    ]
    .concat();
    f.ok(&replace);
    fs::remove_file(&left).unwrap();
    f.bad(&replace);
    assert!(!left.exists());
    f.ok(&[
        &repair[..],
        &["--confirm", preview()["plan_id"].as_str().unwrap()],
    ]
    .concat());
    f.ok(&["config", "refresh", "--id", "left", "--confirm", id]);
    assert_eq!(read(&saved), "later edit");
    assert_eq!(read(&left), "set nonumber\n");
    assert_eq!(read(&right), "set number\n");
    assert_eq!(f.json(&["plan", "left"])["settings_review"], "current");
    assert_eq!(f.json(&["plan", "right"])["settings_review"], "pending");
}

#[test]
fn managed_file_status_distinguishes_every_conflict_without_private_bytes() {
    let f = Fixture::new();
    let dir = f._dir.path().join("curated");
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    for name in [
        "clean", "content", "edited", "link", "missing", "mode", "seed",
    ] {
        fs::write(dir.join(name), "approved-canary").unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o600)).unwrap();
    }
    let publish = || {
        let diff = f.ok(&[
            "profile",
            "diff-tree",
            "--channel",
            "daily",
            "--mode",
            "managed",
            "--seed",
            "seed",
            dir.to_str().unwrap(),
        ]);
        f.ok(&[
            "profile",
            "publish",
            "--channel",
            "daily",
            "--approve-scope",
            diff.split_whitespace().last().unwrap(),
        ]);
    };
    publish();
    let id = f.ok(&[
        "enroll",
        "sample",
        "--empty",
        "--profile",
        "@daily",
        "--yes",
    ]);
    let ws = f.root.join("workspaces").join(&id);
    let home = ws.join("home");
    let cmd = ["profile", "status", "--files", "--id", &id];
    fs::write(dir.join("clean"), "newer-canary").unwrap();
    publish();
    assert_eq!(f.json(&["plan", &id])["settings_review"], "pending");
    fs::rename(&dir, f._dir.path().join("away")).unwrap();
    for name in ["content", "edited", "mode"] {
        fs::set_permissions(home.join(name), fs::Permissions::from_mode(0o600)).unwrap();
    }
    for name in ["content", "edited"] {
        fs::write(home.join(name), "private-canary").unwrap();
    }
    fs::set_permissions(home.join("content"), fs::Permissions::from_mode(0o400)).unwrap();
    for name in ["missing", "link", "seed"] {
        fs::remove_file(home.join(name)).unwrap();
    }
    for name in ["link", "seed"] {
        std::os::unix::fs::symlink(home.join("edited"), home.join(name)).unwrap();
    }
    let report = f.json(&cmd);
    assert_eq!(report["workspace"], id);
    assert!(!report.to_string().contains("canary"));
    assert_eq!(
        report["managed"],
        serde_json::json!([
            {"target":"clean","state":"verified"},{"target":"content","state":"content"},
            {"target":"edited","state":"content_and_permissions"},{"target":"link","state":"unavailable"},
            {"target":"missing","state":"missing"},{"target":"mode","state":"permissions"}
        ])
    );
    assert_eq!(read(&home.join("edited")), "private-canary");
    assert!(!ws.join("profile-recovery").exists());
    fs::write(ws.join("profiles.pending"), "pending").unwrap();
    f.bad(&cmd);
    assert_eq!(read(&ws.join("profiles.pending")), "pending");
    fs::remove_file(ws.join("profiles.pending")).unwrap();
    fs::remove_file(ws.join("profiles.lock")).unwrap();
    f.bad(&cmd);
}

#[test]
fn profile_repair_does_not_export_excluded_private_edits() {
    let f = Fixture::new();
    let base = f._dir.path();
    fs::set_permissions(base, fs::Permissions::from_mode(0o700)).unwrap();
    let source = base.join("settings");
    fs::write(&source, "example.invalid: {}\n").unwrap();
    let path = ".config/gh/hosts.yml";
    let review = f.ok(&[
        "profile",
        "diff-file",
        "--channel",
        "editor",
        "--mode",
        "managed",
        "--to",
        path,
        source.to_str().unwrap(),
    ]);
    f.ok(&[
        "profile",
        "publish",
        "--channel",
        "editor",
        "--approve-scope",
        review.split_whitespace().last().unwrap(),
    ]);
    let id = f.ok(&["enroll", "work", "--empty", "--profile", "editor", "--yes"]);
    let ws = f.root.join("workspaces").join(&id);
    let target = ws.join("home").join(path);
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&target, "private-canary").unwrap();
    let repair = ["profile", "repair", path, "--id", &id];
    let preview = f.json(&[&repair[..], &["-n"]].concat());
    f.ok(&[
        &repair[..],
        &["--confirm", preview["plan_id"].as_str().unwrap()],
    ]
    .concat());
    let relative = preview["preserved"].as_str().unwrap();
    assert_eq!(read(&ws.join(relative)), "private-canary");
    assert!(!ws.join("home").join(relative).exists());
    f.ok(&["keygen", "../key"]);
    f.ok(&[
        "export",
        "--id",
        &id,
        "--key",
        "../key",
        "--out",
        "../archive",
    ]);
    f.ok(&[
        "import",
        "--key",
        "../key",
        "--out",
        "../unpacked",
        "../archive",
    ]);
    let unpacked = base.join("unpacked");
    assert!(unpacked.join("bay.lock").is_file());
    assert!(!unpacked.join(relative).exists());
    assert!(!unpacked.join("home").join(path).exists());
    assert!(!unpacked.join("home").join(relative).exists());
    assert_eq!(read(&ws.join(relative)), "private-canary");
}

#[test]
fn config_recovery_binds_the_private_marker_and_never_adopts_newer_preferences() {
    use std::os::unix::fs::OpenOptionsExt;
    let f = Fixture::new();
    let ws = f.enroll();
    let old = read(&ws.join("bay.lock"));
    let prefs = ws.join("bay.toml");
    fs::write(&prefs, format!("{}\n[network]\nmode='off'\n", read(&prefs))).unwrap();
    let review = f.ok(&["config", "refresh", "-n"]);
    let id = review
        .split_once("Review ID: ")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap();
    let marker = ws.join("updating");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&marker)
        .unwrap();
    fs::write(&marker, id).unwrap();
    let preview = ["config", "recover", "-n"];
    let first = f.json(&preview);
    assert!(marker.exists());
    assert_eq!(
        f.json(&["status", "--json"])["settings_review"],
        "interrupted"
    );
    f.bad(&["config", "refresh", "--confirm", id]);
    fs::write(&marker, "invalid").unwrap();
    f.bad(&preview);
    fs::write(&marker, "f".repeat(64)).unwrap();
    f.bad(&[
        "config",
        "recover",
        "--confirm",
        first["plan_id"].as_str().unwrap(),
    ]);
    assert!(marker.exists());
    let plan = f.json(&["config", "recover", "--dry-run"]);
    let approve = [
        "config",
        "recover",
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ];
    f.ok(&approve);
    assert!(!marker.exists());
    assert_eq!(read(&ws.join("bay.lock")), old);
    assert_eq!(f.json(&["plan"])["network"], "balanced");
    assert_eq!(f.json(&["plan"])["settings_review"], "pending");
    f.bad(&approve);
    f.bad(&preview);
}

#[test]
fn tracked_tree_observes_exact_managed_files_and_publishes_them_together() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let dir = f._dir.path().join("curated");
    fs::create_dir_all(dir.join("editor/vim")).unwrap();
    let a = dir.join("editor/vim/init");
    let b = dir.join("instructions");
    let seed = dir.join("theme");
    fs::write(&a, "a1").unwrap();
    fs::write(&b, "b1").unwrap();
    fs::write(&seed, "dark").unwrap();
    let src = dir.to_str().unwrap();
    let diff = f.ok(&[
        "profile",
        "diff-tree",
        "--channel",
        "daily",
        "--mode",
        "managed",
        "--seed",
        "theme",
        "--to",
        "config",
        src,
    ]);
    let pin = diff.split_whitespace().last().unwrap();
    f.ok(&[
        "profile",
        "publish",
        "--channel",
        "daily",
        "--approve-scope",
        pin,
    ]);
    let id = f.ok(&[
        "enroll",
        "sample",
        "--empty",
        "--profile",
        "@daily",
        "--yes",
    ]);
    let home = f.root.join("workspaces").join(&id).join("home/config");
    let track = [
        "profile",
        "track-tree",
        "--channel",
        "daily",
        "--to",
        "config",
        "--file",
        "editor/vim/init",
        "--file",
        "instructions",
        src,
    ];
    let review = |cmd: &[&str]| {
        f.ok(&[cmd, &["-n"]].concat())
            .split_once("Review ID: ")
            .unwrap()
            .1
            .to_owned()
    };
    let approve = |cmd: &[&str]| f.ok(&[cmd, &["--confirm", &review(cmd)]].concat());
    for bad in ["theme", "../editor", "editor/vim/init", "missing"] {
        let mut args = track;
        args[9] = bad;
        f.bad(&[&args[..], &["-n"]].concat());
    }
    let initial = review(&track);
    f.bad(&[&track[..8], &[src, "--confirm", &initial]].concat());
    approve(&track);
    fs::write(&seed, "light").unwrap();
    symlink(&a, dir.join("new")).unwrap();
    assert_eq!(
        f.json(&["plan", &id])["source_notices"],
        serde_json::json!([])
    );
    let update = ["profile", "update", "--channel", "daily"];
    let private_edit = "private-editor-revision-canary";
    fs::write(&a, private_edit).unwrap();
    let files = [
        "profile",
        "watch",
        "--channel",
        "daily",
        "--once",
        "--files",
    ];
    let one = f.ok(&files);
    assert!(one.contains("config/editor/vim/init · 2 -> "));
    assert!(
        !one.contains("instructions")
            && !one.contains("theme")
            && !one.contains(src)
            && !one.contains(private_edit)
    );
    let stale = review(&update);
    fs::write(&b, "b2").unwrap();
    f.bad(&[&update[..], &["--confirm", &stale]].concat());
    let two = f.ok(&files);
    assert!(two.contains("config/instructions · 2 -> 2 bytes"));
    assert!(two.contains("config/editor/vim/init") && !two.contains(private_edit));
    assert_ne!(one.lines().nth(2), two.lines().nth(2));
    let notice = f.ok(&["plan", &id]);
    assert!(
        notice.contains("source changed")
            && !notice.contains(src)
            && !notice.contains(private_edit)
    );
    fs::rename(dir.join("editor"), dir.join("away")).unwrap();
    symlink("away", dir.join("editor")).unwrap();
    f.bad(&[&update[..], &["-n"]].concat());
    let failed = f.run(&files);
    assert!(!failed.status.success());
    assert_eq!(
        String::from_utf8_lossy(&failed.stdout),
        "@daily unavailable · keeping approved files\n"
    );
    assert!(f.ok(&["plan", &id]).contains("unavailable"));
    assert_eq!(f.ok(&["profile", "resolve", "@daily"]), pin);
    fs::remove_file(dir.join("editor")).unwrap();
    fs::rename(dir.join("away"), dir.join("editor")).unwrap();
    approve(&update);
    assert_eq!(f.ok(&files), "@daily current");
    assert_eq!(read(&home.join("editor/vim/init")), "a1");
    assert_eq!(read(&home.join("instructions")), "b1");
    approve(&["config", "refresh", "--id", &id]);
    assert_eq!(read(&home.join("editor/vim/init")), private_edit);
    assert_eq!(read(&home.join("instructions")), "b2");
    assert_eq!(read(&home.join("theme")), "dark");
    assert!(!home.join("new").exists());
    let current = f.ok(&["profile", "resolve", "@daily"]);
    let demote = f.ok(&[
        "profile",
        "diff-file",
        "--channel",
        "daily",
        "--mode",
        "seed",
        "--to",
        "config/instructions",
        b.to_str().unwrap(),
    ]);
    f.ok(&[
        "profile",
        "publish",
        "--channel",
        "daily",
        "--approve-scope",
        demote.split_whitespace().last().unwrap(),
    ]);
    fs::write(&b, "unapproved change").unwrap();
    assert!(f.ok(&["plan", &id]).contains("unavailable"));
    f.bad(&[&update[..], &["-n"]].concat());
    f.ok(&["profile", "diff", "--channel", "daily", &current]);
    f.ok(&[
        "profile",
        "publish",
        "--channel",
        "daily",
        "--approve-scope",
        &current,
    ]);
    assert!(f.ok(&["plan", &id]).contains("source changed"));
    fs::remove_file(b).unwrap();
    assert!(f.ok(&["plan", &id]).contains("unavailable"));
    approve(&["profile", "untrack", "--channel", "daily"]);
    assert_eq!(read(&home.join("instructions")), "b2");
}

#[test]
fn tracked_file_is_host_only_reviewed_and_never_follows_replacements() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let path = f._dir.path().join("editor");
    fs::write(&path, "old").unwrap();
    let file = path.to_str().unwrap();
    let diff = f.ok(&[
        "profile",
        "diff-file",
        "--channel",
        "daily",
        "--mode",
        "managed",
        "--to",
        ".vimrc",
        file,
    ]);
    let pin = diff.split_whitespace().last().unwrap();
    f.ok(&[
        "profile",
        "publish",
        "--channel",
        "daily",
        "--approve-scope",
        pin,
    ]);
    let id = f.ok(&[
        "enroll",
        "active",
        "--empty",
        "--yes",
        "--profile",
        "@daily",
    ]);
    f.ok(&["enroll", "fixed", "--empty", "--yes", "--profile", pin]);
    let target = f.root.join("workspaces").join(id).join("home/.vimrc");
    let track = [
        "profile",
        "track",
        "--channel",
        "daily",
        "--to",
        ".vimrc",
        file,
    ];
    let update = ["profile", "update", "--channel", "daily"];
    let untrack = ["profile", "untrack", "--channel", "daily"];
    let watch = ["profile", "watch", "--channel", "daily", "--once"];
    f.bad(&[&watch[..], &["--desktop"]].concat());
    f.bad(&[&watch[..], &["--channel", "daily"]].concat());
    assert_eq!(f.ok(&watch), "@daily not tracked");
    let review = |args: &[&str]| {
        f.ok(&[args, &["-n"]].concat())
            .split_once("Review ID: ")
            .unwrap()
            .1
            .to_owned()
    };
    let approve = |args: &[&str], hash: &str| f.ok(&[args, &["--confirm", hash]].concat());
    let alternate = f.ok(&[
        "profile",
        "diff-file",
        "--channel",
        "alternate",
        "--mode",
        "managed",
        "--to",
        ".vimrc",
        file,
    ]);
    f.ok(&[
        "profile",
        "publish",
        "--channel",
        "alternate",
        "--approve-scope",
        alternate.split_whitespace().last().unwrap(),
    ]);
    let both = [&watch[..], &["--channel", "alternate"]].concat();
    f.bad(&["profile", "watch", "--channel", "daily", "--files"]);
    f.bad(&[
        "profile",
        "watch",
        "--channel",
        "daily",
        "--desktop",
        "--files",
    ]);
    let before = review(&track);
    fs::write(&path, "changed").unwrap();
    f.bad(&[&track[..], &["--confirm", &before]].concat());
    f.bad(&[&update[..], &["-n"]].concat());
    fs::write(&path, "old").unwrap();
    approve(&track, &review(&track));
    f.bad(&[&track[..], &["-n"]].concat());
    assert_eq!(f.ok(&both), "@daily current\n@alternate not tracked");
    fs::write(&path, "new").unwrap();
    let report = f.ok(&[&both[..], &["--files"]].concat());
    assert!(report.contains(".vimrc · 3 -> 3 bytes\n@alternate not tracked"));
    assert!(!report.contains(file) && !report.contains("new"));
    assert_eq!(f.ok(&["profile", "resolve", "@daily"]), pin);
    fs::write(&path, "first revision").unwrap();
    assert_eq!(
        f.ok(&both),
        "@daily source changed · review required\n@alternate not tracked"
    );
    let stale = review(&update);
    fs::write(&path, "second revision").unwrap();
    f.bad(&[&update[..], &["--confirm", &stale]].concat());
    assert_eq!(f.ok(&["profile", "resolve", "@daily"]), pin);
    let notice = f.ok(&["plan", "active"]);
    assert!(notice.contains("source changed"));
    assert!(!notice.contains(file) && !notice.contains("second revision"));
    assert_eq!(
        f.json(&["plan", "fixed"])["source_notices"],
        serde_json::json!([])
    );
    approve(&update, &review(&update));
    assert_eq!(read(&target), "old");
    let adopt = ["config", "refresh", "--id", "active"];
    approve(&adopt, &review(&adopt));
    assert_eq!(read(&target), "second revision");
    fs::remove_file(&path).unwrap();
    let outside = f._dir.path().join("unapproved");
    fs::write(&outside, "not for publication").unwrap();
    symlink(&outside, &path).unwrap();
    f.bad(&[&update[..], &["-n"]].concat());
    let report = f.run(&both);
    assert!(!report.status.success());
    assert_eq!(
        String::from_utf8_lossy(&report.stdout),
        "@daily unavailable · keeping approved files\n@alternate not tracked\n"
    );
    for stream in [&report.stdout, &report.stderr] {
        let text = String::from_utf8_lossy(stream);
        assert!(!text.contains(file) && !text.contains("not for publication"));
    }
    assert!(f.ok(&["plan", "active"]).contains("unavailable"));
    fs::remove_file(&path).unwrap();
    fs::hard_link(&outside, &path).unwrap();
    f.bad(&[&update[..], &["-n"]].concat());
    fs::remove_file(&path).unwrap();
    assert!(f.ok(&["plan", "active"]).contains("unavailable"));
    approve(&untrack, &review(&untrack));
    assert_eq!(read(&target), "second revision");
    assert_eq!(
        f.json(&["plan", "active"])["source_notices"],
        serde_json::json!([])
    );
}

#[test]
fn pin_policy_preserves_existing_pins_and_allows_release() {
    let f = Fixture::new();
    let ws = f.enroll();
    let lock: toml::Table = toml::from_str(&read(&ws.join("bay.lock"))).unwrap();
    assert!(lock["checkpoints"].get("allow_pinning").is_none());
    let pin = |verb: &str, point: &str| {
        let review = f.json(&["checkpoint", verb, point, "-n"]);
        f.ok(&[
            "checkpoint",
            verb,
            point,
            "--confirm",
            review["plan_id"].as_str().unwrap(),
        ]);
    };
    let first = f.ok(&["checkpoint"]);
    pin("pin", &first);
    let old = f.json(&["checkpoint", "pin", "origin", "-n"]);
    let defaults = f.root.join("defaults.toml");
    fs::write(&defaults, "[checkpoints]\nallow_pinning=false\nretain=1\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let adopt = || {
        let review = f.ok(&["config", "refresh", "-n"]);
        f.ok(&[
            "config",
            "refresh",
            "--confirm",
            review.split_once("Review ID: ").unwrap().1,
        ]);
    };
    assert_eq!(f.json(&["plan"])["checkpoints"]["allow_pinning"], true);
    adopt();
    f.bad(&[
        "checkpoint",
        "pin",
        "origin",
        "--confirm",
        old["plan_id"].as_str().unwrap(),
    ]);
    f.bad(&["checkpoint", "pin", "origin", "-n"]);
    f.ok(&["checkpoint"]);
    f.ok(&["checkpoint"]);
    f.ok(&["checkpoint", "verify", &first]);
    pin("unpin", &first);
    f.ok(&["checkpoint"]);
    f.bad(&["checkpoint", "verify", &first]);
    let file = ws.join("bay.toml");
    fs::write(
        &file,
        format!("{}\n[checkpoints]\nallow_pinning=true\n", read(&file)),
    )
    .unwrap();
    adopt();
    pin("pin", "origin");
}

#[test]
fn explain_removing_retention_override_warns_before_editing_preferences() {
    let f = Fixture::new();
    let ws = f.enroll();
    let prefs = ws.join("bay.toml");
    let local = format!("{}\n[checkpoints]\nretain='all'\n", read(&prefs));
    fs::write(&prefs, &local).unwrap();
    let review = f.ok(&["config", "refresh", "-n"]);
    f.ok(&[
        "config",
        "refresh",
        "--confirm",
        review.split_once("Review ID: ").unwrap().1,
    ]);
    let first = f.ok(&["checkpoint"]);
    let second = f.ok(&["checkpoint"]);
    let defaults = f.root.join("defaults.toml");
    let explain = || f.json(&["config", "explain", "checkpoints.retain"]);
    fs::write(&defaults, "[checkpoints]\nretain=1\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let report = explain();
    assert_eq!(report["without_override"]["source"], "defaults.toml");
    assert!(report["lower_retention_next_save"]["candidate"].is_null());
    assert_eq!(
        report["lower_retention_next_save"]["without_override"]["expiring"],
        serde_json::json!([first, second])
    );
    let pin = f.json(&["checkpoint", "pin", &first, "-n"]);
    f.ok(&[
        "checkpoint",
        "pin",
        &first,
        "--confirm",
        pin["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(
        explain()["lower_retention_next_save"]["without_override"]["expiring"],
        serde_json::json!([second])
    );
    for value in ["0", "-1", "nan", "inf", "-inf", "1.5", "'unlimited'"] {
        fs::write(&defaults, format!("[checkpoints]\nretain={value}\n")).unwrap();
        assert!(explain()["lower_retention_next_save"]["without_override"]["error"].is_string());
    }
    fs::write(&defaults, "[checkpoints]\nretain='all'\n").unwrap();
    assert!(explain()["lower_retention_next_save"]["without_override"].is_null());
    assert_eq!(read(&prefs), local);
    f.ok(&["checkpoint", "verify", &second]);
}

#[test]
fn reducing_retention_requires_review_of_the_actual_rolling_order() {
    let f = Fixture::new();
    let ws = f.enroll();
    let first = f.ok(&["checkpoint", "--label", "Review ID: misleading\u{202e}"]);
    let second = f.ok(&["checkpoint", "--label", "keep me private"]);
    let third = f.ok(&["checkpoint"]);
    let file = ws.join("bay.toml");
    fs::write(&file, format!("{}\n[checkpoints]\nretain=1\n", read(&file))).unwrap();
    let preview = || f.ok(&["config", "refresh", "-n"]);
    let stale = preview();
    let report = f.json(&["config", "explain", "checkpoints.retain"]);
    assert_eq!(stale.matches("Review ID: ").count(), 1);
    assert!(stale.contains("manual / workspace"));
    assert!(stale.contains(r"Label: Review ID\x3a misleading\u{202e}"));
    assert!(stale.contains("Label: keep me private"));
    assert!(!report.to_string().contains("keep me private"));
    assert_eq!(
        report["lower_retention_next_save"]["candidate"]["expiring"],
        serde_json::json!([first, second, third])
    );
    assert!(report["lower_retention_next_save"]["without_override"].is_null());
    for point in [&first, &second, &third] {
        assert!(stale.contains(point));
    }
    let pin = f.json(&["checkpoint", "pin", &second, "-n"]);
    f.ok(&[
        "checkpoint",
        "pin",
        &second,
        "--confirm",
        pin["plan_id"].as_str().unwrap(),
    ]);
    f.bad(&[
        "config",
        "refresh",
        "--confirm",
        stale.split_once("Review ID: ").unwrap().1,
    ]);
    assert_eq!(f.json(&["plan"])["checkpoints"]["retain"], 3);
    let fresh = preview();
    assert!(fresh.contains(&first) && fresh.contains(&third) && !fresh.contains(&second));
    assert!(!fresh.contains("keep me private"));
    let before = f.json(&["checkpoint", "list"]);
    f.ok(&[
        "config",
        "refresh",
        "--confirm",
        fresh.split_once("Review ID: ").unwrap().1,
    ]);
    assert_eq!(before, f.json(&["checkpoint", "list"]));
    let newest = f.ok(&["checkpoint"]);
    for id in [&first, &third] {
        f.bad(&["checkpoint", "verify", id]);
    }
    for id in [&second, &newest, "origin"] {
        f.ok(&["checkpoint", "verify", id]);
    }
}

#[test]
fn changing_a_budget_invalidates_approval_even_without_expiry() {
    let f = Fixture::new();
    f.enroll();
    let preview = |n: &str| f.json(&["checkpoint", "budget", n, "-n"]);
    for invalid in ["0", "0GiB", "1GB", "-1", "+2MiB", "3.5GiB", "16777216TiB"] {
        f.bad(&["checkpoint", "budget", invalid, "-n"]);
    }
    for (amount, bytes) in [("1MiB", 1u64 << 20), ("2GiB", 2 << 30), ("3TiB", 3 << 40)] {
        let plan = preview(amount);
        assert_eq!(plan["usage"]["max_storage"], bytes);
        assert_eq!(plan["plan_id"], preview(&bytes.to_string())["plan_id"]);
    }
    let pending = preview("1MiB");
    assert!(pending["previous_limit"].is_null());
    let other = preview("2GiB");
    f.ok(&[
        "checkpoint",
        "budget",
        "2GiB",
        "--confirm",
        other["plan_id"].as_str().unwrap(),
    ]);
    f.bad(&[
        "checkpoint",
        "budget",
        "1MiB",
        "--confirm",
        pending["plan_id"].as_str().unwrap(),
    ]);
    let fresh = preview("1MiB");
    assert_eq!(fresh["previous_limit"], 2u64 << 30);
    f.ok(&[
        "checkpoint",
        "budget",
        "1MiB",
        "--confirm",
        fresh["plan_id"].as_str().unwrap(),
    ]);
    let remove = preview("unlimited");
    assert_eq!(remove["previous_limit"], 1u64 << 20);
    f.ok(&[
        "checkpoint",
        "budget",
        "unlimited",
        "--confirm",
        remove["plan_id"].as_str().unwrap(),
    ]);
    assert!(f.json(&["checkpoint", "usage"])["max_storage"].is_null());
}

#[test]
fn checkpoint_review_resolves_presets_and_replaces_write_triggers() {
    let f = Fixture::new();
    let ws = f.enroll();
    let candidate = ws.join("bay.toml");
    let base = fs::read_to_string(&candidate).unwrap();
    for preset in ["manual", "minimal", "balanced", "frequent"] {
        for retain in ["3", "\"all\""] {
            let settings =
                format!("{base}\n[checkpoints]\nfrequency='{preset}'\nretain={retain}\n");
            fs::write(&candidate, settings).unwrap();
            let preview = f.ok(&["config", "refresh", "-n"]);
            let hash = preview.split_once("Review ID: ").unwrap().1;
            f.ok(&["config", "refresh", "--confirm", hash]);
            let plan = f.json(&["plan"]);
            let effective = &plan["checkpoints"];
            assert_eq!(effective["on_stop"], preset != "manual");
            assert_eq!(effective["on_open"], preset == "frequent");
            assert_eq!(effective["on_handoff"], preset == "frequent");
            assert_eq!(
                effective["retain"],
                serde_json::from_str::<Value>(retain).unwrap()
            );
            let writes = matches!(preset, "balanced" | "frequent");
            assert_eq!(
                effective["before_write"]
                    .as_array()
                    .unwrap()
                    .contains(&"restore".into()),
                writes
            );
        }
    }
    fs::write(&candidate, format!("{base}\n[checkpoints]\nfrequency='frequent'\non_stop=false\non_open=false\nbefore_write=['restore']\ninterval_minutes=2\n")).unwrap();
    let preview = f.ok(&["config", "refresh", "-n"]);
    let check_summary = |text: &str| {
        let words = review_words(text);
        for expected in [
            "Checkpoints frequent",
            "Save on Stop off",
            "Open or reattach off",
            "Handoff on",
            "Before writes restore every 2 min",
        ] {
            assert!(words.contains(expected), "Missing {expected}: {text}");
        }
    };
    let (active, proposed) = preview.split_once("Proposed").unwrap();
    assert!(review_words(active).contains("Save on Stop on"));
    check_summary(proposed);
    assert_eq!(f.json(&["plan"])["checkpoints"]["on_stop"], true);
    f.ok(&[
        "config",
        "refresh",
        "--confirm",
        preview.split_once("Review ID: ").unwrap().1,
    ]);
    let status = f.json(&["status", "--json"]);
    assert_eq!(
        status["checkpoints"]["before_write"],
        serde_json::json!(["restore"])
    );
    assert_eq!(status["checkpoints"]["on_stop"], false);
    assert_eq!(status["checkpoints"]["frequency"], "frequent");
    assert_eq!(status["checkpoints"]["on_open"], false);
    assert_eq!(status["checkpoints"]["on_handoff"], true);
    assert_eq!(status["checkpoints"]["interval_minutes"], 2);
    check_summary(&f.ok(&["status"]));
}

#[test]
fn inherited_changes_are_visible_but_never_self_approve() {
    let f = Fixture::new();
    let ws = f.enroll();
    let defaults = f.root.join("defaults.toml");
    let lock = ws.join("bay.lock");
    let active = fs::read(&lock).unwrap();
    assert_eq!(f.json(&["plan"])["settings_review"], "current");
    fs::write(&defaults, "[network]\nmode='off'\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let status = f.json(&["status", "--json"]);
    assert_eq!(status["settings_pending"], true);
    assert_eq!(status["network"], "balanced");
    let review = f.ok(&["config", "refresh", "-n"]);
    let id = review
        .split_once("Review ID: ")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap();
    fs::write(&defaults, "[network]\nmode='invalid'\n").unwrap();
    assert_eq!(f.json(&["plan"])["settings_review"], "unavailable");
    f.bad(&["config", "refresh", "--confirm", id]);
    assert_eq!(fs::read(&lock).unwrap(), active);
    fs::write(&defaults, "[network]\nmode='off'\n").unwrap();
    f.ok(&["config", "refresh", "--confirm", id]);
    let plan = f.json(&["plan"]);
    assert_eq!(plan["network"], "off");
    assert_eq!(plan["settings_pending"], false);
}

#[test]
fn a_released_conversation_needs_new_import_and_fork_approval() {
    let f = Fixture::in_dir(tempfile::tempdir_in("/tmp").unwrap());
    let (uuid, _, journal, _) = managed_pi(&f);
    let ws = f.root.join("workspaces").join(&uuid);
    let apply = |value| {
        fs::write(ws.join("project/hello"), value).unwrap();
        let plan = f.json(&["apply", "--path", "hello", "-n", "--json"]);
        f.ok(&["apply", "--confirm", plan["plan_id"].as_str().unwrap()]);
    };
    apply("first");
    let protected = f.json(&["checkpoint", "list", "--protected"]);
    let id = protected[0]["id"].as_str().unwrap();
    let session = ["restore", id, "--session-only"];
    let fork = ["restore", id, "--new-bay", "copy"];
    let import = f.json(&session);
    let branch = f.json(&fork);
    apply("next");
    assert_ne!(f.json(&["checkpoint", "list", "--protected"])[0]["id"], id);
    for (args, preview) in [(&session[..], import), (&fork[..], branch)] {
        f.bad(&[args, &["--confirm", preview["plan_id"].as_str().unwrap()]].concat());
        assert_ne!(f.json(args)["plan_id"], preview["plan_id"]);
    }
    assert_eq!(fs::read_dir(journal.parent().unwrap()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(f.root.join("workspaces")).unwrap().count(), 1);
}

#[test]
fn protection_moves_without_relabeling_beginning_or_reusing_restore_consent() {
    let f = Fixture::new();
    let ws = f.enroll();
    let selected = |flag| f.json(&["checkpoint", "list", flag]);
    assert_eq!(selected("--protected")[0]["id"], "origin");
    assert_eq!(selected("--automatic"), serde_json::json!([]));
    assert_eq!(selected("--pinned"), serde_json::json!([]));
    let manual = f.ok(&["checkpoint", "--label", "stop"]);
    let pin = f.json(&["checkpoint", "pin", &manual, "-n"]);
    f.ok(&[
        "checkpoint",
        "pin",
        &manual,
        "--confirm",
        pin["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(selected("--pinned")[0]["cause"], "manual");
    fs::write(ws.join("project/hello"), "private").unwrap();
    let restore = f.json(&["restore", "origin", "-n"]);
    let apply = f.json(&["apply", "--path", "hello", "-n", "--json"]);
    f.ok(&["apply", "--confirm", apply["plan_id"].as_str().unwrap()]);
    let protected = selected("--protected");
    assert_eq!(protected[0]["cause"], "apply-matched");
    assert_eq!(selected("--automatic"), protected);
    let origin = f.json(&["checkpoint", "list", "--cause", "beginning"]);
    assert_eq!(origin[0]["id"], "origin");
    assert_eq!(origin[0]["protected"], false);
    f.bad(&[
        "restore",
        "origin",
        "--confirm",
        restore["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&ws.join("project/hello")), "private");
    f.bad(&["checkpoint", "list", "--automatic", "--pinned"]);
    for _ in 0..3 {
        f.ok(&["checkpoint"]);
    }
    assert_eq!(
        f.json(&["checkpoint", "list", "--cause", "beginning"]),
        serde_json::json!([])
    );
    assert_eq!(selected("--protected"), protected);
    assert_eq!(selected("--pinned")[0]["id"], manual);
}

#[test]
fn resetting_paired_history_requires_the_reviewed_host_and_draft() {
    let f = Fixture::new();
    let ws = f.enroll();
    f.ok(&["checkpoint"]);
    let history = f.ok(&["checkpoint", "list"]);
    let preview = || {
        let plan = f.ok(&["checkpoint", "reset", "-n"]);
        assert!(plan.contains("separate host capture"));
        assert!(plan.contains("origin beginning paired protected"));
        assert!(plan.contains("Independent backup not verified"));
        assert!(plan.contains("Keeping 0 restore receipts"));
        plan.split_once("Review ID: ").unwrap().1.to_owned()
    };
    let hash = preview();
    fs::write(f.src.join("hello"), "host changed").unwrap();
    f.bad(&["checkpoint", "reset", "--confirm", &hash]);
    let hash = preview();
    fs::write(ws.join("project/hello"), "private change").unwrap();
    f.bad(&["checkpoint", "reset", "--confirm", &hash]);
    let report = f.ok(&["checkpoint", "reset"]);
    assert!(report.contains("Project files differ"));
    assert!(report.contains("change \"hello\""));
    assert_eq!(f.ok(&["checkpoint", "list"]), history);
    let hash = preview();
    let allocated = || {
        f.json(&["checkpoint", "usage"])["allocated_bytes"]
            .as_u64()
            .unwrap()
    };
    let before = allocated();
    let receipt = f.ok(&["checkpoint", "reset", "--confirm", &hash]);
    let after = allocated();
    let change = i128::from(after) - i128::from(before);
    assert!(receipt.contains(&format!("{before} -> {after} bytes ({change:+} bytes)")));
    f.bad(&["checkpoint", "reset", "--confirm", &hash]);
    let saved = f.json(&["checkpoint", "list"]);
    assert!(receipt.contains(saved[0]["history_id"].as_str().unwrap()));
    assert_eq!(saved.as_array().unwrap().len(), 1);
    assert_eq!(saved[0]["coverage"], "paired");
    assert_eq!(read(&f.src.join("hello")), "host changed");
    assert_eq!(read(&ws.join("project/hello")), "private change");
}

#[test]
fn remapping_a_draft_never_redirects_exchange_or_replays_a_review() {
    let f = Fixture::new();
    f.enroll();
    let target = f.src.join("shortcut");
    fs::create_dir(&target).unwrap();
    let before = f.json(&["manifest"]);
    let plan = f.json(&["remap", "shortcut", "-n"]);
    let approve = [
        "remap",
        "shortcut",
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ];
    fs::rename(&target, f.src.join("old")).unwrap();
    fs::create_dir(&target).unwrap();
    f.bad(&approve);
    let plan = f.json(&["remap", "shortcut", "-n"]);
    let changed = f.json(&[
        "remap",
        "shortcut",
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(changed["source"], f.src.to_str().unwrap());
    assert_eq!(changed["binding"], target.to_str().unwrap());
    assert_eq!(changed["destination"]["bindings"][0]["id"], before["id"]);
    assert_eq!(changed["opening"]["bindings"], serde_json::json!([]));
    f.bad(&["manifest"]);
    let after = f.json(&["manifest", "--id", "demo"]);
    assert_eq!(before["roots"], after["roots"]);
    assert_eq!(before["history"], after["history"]);
    assert_eq!(before["id"], after["id"]);
    assert_eq!(after["generation"], 2);
    let list = f.json(&["migrate", "receipts", "--id", "demo"]);
    assert_eq!(list[0]["operation"], "remap");
    assert!(list[0]["backup"].is_null());
    assert_eq!(
        f.json(&["migrate", "receipts", "2", "--id", "demo"]),
        changed
    );
}

#[test]
fn clearing_a_shortcut_preserves_the_draft_and_reviews_remaining_bindings() {
    let f = Fixture::new();
    let ws = f.enroll();
    fs::write(ws.join("project/hello"), "still private").unwrap();
    let before = f.json(&["manifest"]);
    let id = before["id"].as_str().unwrap();
    let preview = ["remap", "--clear", "--id", id, "-n"];
    let stale = f.json(&preview);
    let other = f.ok(&["enroll", "second", "--from", ".", "--quiesced", "--yes"]);
    let approve = |plan: &Value| {
        f.run(&[
            "remap",
            "--clear",
            "--id",
            id,
            "--confirm",
            plan["plan_id"].as_str().unwrap(),
        ])
    };
    assert!(!approve(&stale).status.success());
    f.bad(&["remap", "--clear", "-n"]);
    let plan = f.json(&preview);
    assert_eq!(plan["transition"]["opening"]["bindings"][0]["id"], other);
    let choice = f.json(&["default", "--id", id, "-n"]);
    f.ok(&[
        "default",
        "--id",
        id,
        "--confirm",
        choice["plan_id"].as_str().unwrap(),
    ]);
    assert!(!approve(&plan).status.success());
    let fresh = f.json(&preview);
    assert_eq!(
        fresh["transition"]["opening"]["previous_folder_default"]["id"],
        id
    );
    let response = approve(&fresh);
    assert!(response.status.success(), "{response:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&response.stdout).unwrap(),
        fresh["transition"]
    );
    assert!(!approve(&fresh).status.success());
    f.bad(&preview);
    assert_eq!(f.json(&["status", "--json"])["id"], other);
    let after = f.json(&["manifest", "--id", id]);
    assert_eq!(after["roots"], before["roots"]);
    assert_eq!(after["history"], before["history"]);
    assert_eq!(read(&f.src.join("hello")), "original");
    let receipt = f.json(&["migrate", "receipts", "2", "--id", id]);
    assert_eq!(receipt["source"], f.src.to_str().unwrap());
    assert_eq!(receipt["exchange"], true);
    assert!(receipt["binding"].is_null());
    assert_eq!(
        f.json(&["migrate", "receipts", "--id", id])[0]["operation"],
        "remap"
    );
    let stale_default = f.run(&["open"]);
    assert!(String::from_utf8_lossy(&stale_default.stderr).contains("no longer bound"));
    let clear = f.json(&["remap", "--id", &other, "--clear", "-n"]);
    f.ok(&[
        "remap",
        "--id",
        &other,
        "--clear",
        "--confirm",
        clear["plan_id"].as_str().unwrap(),
    ]);
    let refused = f.run(&["remap", "--id", id, ".", "-n"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("default --clear"));
    let reset = f.json(&["default", "--clear", "-n"]);
    f.ok(&[
        "default",
        "--clear",
        "--confirm",
        reset["plan_id"].as_str().unwrap(),
    ]);
    let restore = f.json(&["remap", "--id", id, ".", "-n"]);
    assert!(restore["transition"]["opening"].is_null());
    f.ok(&[
        "remap",
        "--id",
        id,
        ".",
        "--confirm",
        restore["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(f.json(&["status", "--json"])["id"], id);
}

#[test]
fn remapping_detects_a_replaced_parent_without_needing_the_old_folder() {
    let f = Fixture::new();
    f.enroll();
    let choice = f.json(&["default", "--id", "demo", "-n"]);
    f.ok(&[
        "default",
        "--id",
        "demo",
        "--confirm",
        choice["plan_id"].as_str().unwrap(),
    ]);
    fs::create_dir(f.src.join("nested")).unwrap();
    let inner = f.ok(&["enroll", "inner", "--from", "nested", "--quiesced", "--yes"]);
    fs::create_dir(f.src.join("../destination")).unwrap();
    let preview = || f.json(&["remap", "../destination", "--id", &inner, "-n"]);
    let before = preview();
    let original = f.src.with_file_name("original");
    fs::rename(&f.src, &original).unwrap();
    fs::create_dir(&f.src).unwrap();
    fs::rename(original.join("nested"), f.src.join("nested")).unwrap();
    let after = preview();
    let old = &before["transition"]["opening"];
    let new = &after["transition"]["opening"];
    assert_eq!(old["fallback_default"], new["fallback_default"]);
    assert_eq!(old["fallback_default_valid"], true);
    assert_eq!(new["fallback_default_valid"], false);
    f.bad(&[
        "remap",
        "../destination",
        "--id",
        &inner,
        "--confirm",
        before["plan_id"].as_str().unwrap(),
    ]);
    fs::remove_dir(f.src.join("nested")).unwrap();
    let clear = f.json(&["remap", "--clear", "--id", &inner, "-n"]);
    f.ok(&[
        "remap",
        "--clear",
        "--id",
        &inner,
        "--confirm",
        clear["plan_id"].as_str().unwrap(),
    ]);
}

#[test]
fn clearing_nested_shortcut_binds_parent_default_and_non_retired_guests() {
    use std::os::unix::fs::OpenOptionsExt;
    let f = Fixture::new();
    f.enroll();
    f.ok(&["enroll", "second", "--from", ".", "--quiesced", "--yes"]);
    fs::create_dir(f.src.join("nested")).unwrap();
    let inner = f.ok(&["enroll", "inner", "--from", "nested", "--quiesced", "--yes"]);
    let choose = |name: &str| {
        let plan = f.json(&["default", "--id", name, "-n"]);
        f.ok(&[
            "default",
            "--id",
            name,
            "--confirm",
            plan["plan_id"].as_str().unwrap(),
        ]);
    };
    let preview = || f.json(&["remap", "--clear", "--id", &inner, "-n"]);
    let reject = |prior: &Value| {
        f.bad(&[
            "remap",
            "--clear",
            "--id",
            &inner,
            "--confirm",
            prior["plan_id"].as_str().unwrap(),
        ])
    };
    fs::create_dir(f.src.join("destination")).unwrap();
    let moving = || f.json(&["remap", "destination", "--id", &inner, "-n"]);
    choose("demo");
    let first = preview();
    let prior_move = moving();
    choose("second");
    f.bad(&[
        "remap",
        "destination",
        "--id",
        &inner,
        "--confirm",
        prior_move["plan_id"].as_str().unwrap(),
    ]);
    let moved = moving();
    for side in ["opening", "destination"] {
        assert_ne!(
            prior_move["transition"][side]["fallback_default"]["id"],
            moved["transition"][side]["fallback_default"]["id"]
        );
    }
    reject(&first);
    let second = preview();
    assert_ne!(
        first["transition"]["opening"]["fallback_default"]["id"],
        second["transition"]["opening"]["fallback_default"]["id"]
    );
    let mut guest: Value =
        serde_json::from_str(include_str!("../../bay-core/tests/fixtures/beta.json")).unwrap();
    guest["owner"] = read(&f.root.join("owner")).trim().into();
    guest["binding"] = serde_json::json!(f.src);
    let file = f.root.join("projects/beta.json");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)
        .unwrap();
    fs::write(&file, guest.to_string()).unwrap();
    let active = preview();
    f.bad(&["remap", "destination", "--id", &inner, "-n"]);
    assert_eq!(
        active["transition"]["opening"]["legacy_bindings"][0][1],
        "beta"
    );
    guest["phase"] = "retired".into();
    fs::write(&file, guest.to_string()).unwrap();
    reject(&active);
    assert_eq!(second, preview());
    assert_eq!(moved, moving());
    fs::create_dir_all(f.src.join("parent/child")).unwrap();
    let nested = f.ok(&[
        "enroll",
        "nested",
        "--from",
        "parent/child",
        "--quiesced",
        "--yes",
    ]);
    let plan = f.json(&["remap", "parent", "--id", &nested, "-n"]);
    let nearest = plan["transition"]["opening"]["bindings"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(nearest["id"], nested);
    assert_eq!(nearest["generation"], 2);
    assert!(plan["transition"]["opening"]["fallback_default"].is_null());
}

#[test]
fn a_live_original_must_keep_its_shortcut() {
    let f = Fixture::new();
    f.ok(&[
        "enroll",
        "direct",
        "--from",
        ".",
        "--live",
        "--quiesced",
        "--yes",
    ]);
    f.bad(&["remap", "--clear", "-n"]);
    assert_eq!(f.json(&["status", "--json"])["mode"], "original");
}

#[test]
fn transition_receipts_refuse_substitution_and_ambiguous_generations() {
    let f = Fixture::new();
    let ws = f.enroll();
    let log = ws.join("migrations");
    let list = ["migrate", "receipts"];
    assert_eq!(f.json(&list), serde_json::json!([]));
    assert!(!log.exists());
    f.bad(&["migrate", "receipts", "2"]);
    let plan = f.json(&["exchange", "disable", "-n"]);
    let receipt = f.json(&[
        "exchange",
        "disable",
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    let summary = f.json(&list);
    assert_eq!(summary[0]["operation"], "exchange");
    let file = log.join(summary[0]["lock_sha256"].as_str().unwrap());
    let duplicate = log.join("0".repeat(64));
    fs::copy(&file, &duplicate).unwrap();
    f.bad(&list);
    fs::remove_file(&duplicate).unwrap();
    std::os::unix::fs::symlink(&file, &duplicate).unwrap();
    f.bad(&list);
    fs::remove_file(&duplicate).unwrap();
    for (field, invalid) in [
        ("workspace", serde_json::json!(uuid::Uuid::nil())),
        ("generation", serde_json::json!(42)),
        ("backup_sha256", serde_json::json!("bad")),
    ] {
        let mut edited = receipt.clone();
        edited[field] = invalid;
        fs::write(&file, edited.to_string()).unwrap();
        f.bad(&list);
    }
}

#[test]
fn combined_draft_recovers_deletions_and_new_private_files() {
    let f = Fixture::new();
    fs::set_permissions(f._dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let ws = f.enroll();
    f.ok(&["keygen", "../key"]);
    f.ok(&["export", "--key", "../key", "--out", "../base"]);
    fs::remove_file(ws.join("project/hello")).unwrap();
    fs::write(ws.join("home/work"), "retained").unwrap();
    f.ok(&[
        "export", "--key", "../key", "--base", "../base", "--out", "../delta",
    ]);
    f.ok(&[
        "combine",
        "--key",
        "../key",
        "--base",
        "../base",
        "--delta",
        "../delta",
        "--out",
        "../combined",
    ]);
    f.ok(&[
        "import",
        "--key",
        "../key",
        "--out",
        "../recovered",
        "../combined",
    ]);
    let result = f._dir.path().join("recovered");
    assert!(!result.join("project/hello").exists());
    assert_eq!(
        fs::read_to_string(result.join("home/work")).unwrap(),
        "retained"
    );
}

#[test]
fn configuration_kit_rebuilds_only_approved_settings_on_a_clean_host() {
    let f = Fixture::new();
    let disk = tempfile::tempdir_in("/tmp").unwrap();
    let base = disk.path();
    fs::set_permissions(base, fs::Permissions::from_mode(0o700)).unwrap();
    let key = base.join("key");
    let signing = base.join("signing");
    let archive = base.join("settings.bay");
    let tools = base.join("tools");
    let key = key.to_str().unwrap();
    let signing = signing.to_str().unwrap();
    let file = archive.to_str().unwrap();
    let tools = tools.to_str().unwrap();
    f.ok(&["keygen", key]);
    let signer = f.ok(&["profile", "keygen", "--out", signing]);
    let editor = f._dir.path().join("editor");
    fs::write(&editor, "approved-vimrc").unwrap();
    let rev = f.ok(&[
        "profile",
        "diff-file",
        "--channel",
        "daily",
        "--mode",
        "managed",
        "--to",
        ".vimrc",
        editor.to_str().unwrap(),
    ]);
    f.ok(&[
        "profile",
        "publish",
        "--channel",
        "daily",
        "--approve-scope",
        rev.split_whitespace().last().unwrap(),
    ]);
    let id = f.ok(&[
        "enroll",
        "demo",
        "--from",
        ".",
        "--quiesced",
        "--profile",
        "daily",
        "--pi-binary",
        "/usr/bin/true",
        "--yes",
    ]);
    let ws = f.root.join("workspaces").join(&id);
    let rc = ws.join("home/.vimrc");
    fs::set_permissions(&rc, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(rc, "private-vimrc").unwrap();
    fs::write(ws.join("home/login"), "login-canary").unwrap();
    let recipe = f.ok(&["recipe"]);
    let bundle = f.json(&["recipe", "--bundle", tools, "-n"]);
    f.ok(&[
        "recipe",
        "--bundle",
        tools,
        "--confirm",
        bundle["plan_id"].as_str().unwrap(),
    ]);
    let export = [
        "kit",
        "export",
        "--key",
        key,
        "--sign-key",
        signing,
        "--out",
        file,
    ];
    let preview = || f.json(&[&export[..], &["-n"]].concat());
    let stale = preview();
    assert!(!archive.exists());
    f.ok(&[
        "policy",
        "grant-model",
        "chat",
        "--url",
        "https://example.org/v1/chat/completions",
        "--model",
        "test",
        "--ttl",
        "5m",
    ]);
    f.bad(
        &[
            &export[..],
            &["--confirm", stale["plan_id"].as_str().unwrap()],
        ]
        .concat(),
    );
    let plan = preview();
    assert_eq!(plan["review"]["signer"], signer);
    assert!(!plan.to_string().contains("approved-vimrc"));
    let confirm = [
        &export[..],
        &["--confirm", plan["plan_id"].as_str().unwrap()],
    ]
    .concat();
    f.ok(&confirm);
    f.bad(&confirm);
    let encrypted = fs::read(file).unwrap();
    assert!(!String::from_utf8_lossy(&encrypted).contains("approved-vimrc"));
    fs::rename(file, base.join("saved")).unwrap();
    f.bad(&confirm);
    fs::rename(base.join("saved"), file).unwrap();
    // A trusted signer can still have a newer or ill-formed policy. Never
    // normalize an unknown trigger away or defer validation until launch.
    let raw = bay_transfer::open_settings(&f.root, Path::new(key), &signer, &archive).unwrap();
    let split = raw.iter().position(|b| *b == b'\n').unwrap();
    let key_id = bay_transfer::settings_key_id(&f.root, Path::new(key)).unwrap();
    let mut guest: Value = serde_json::from_slice(&raw[..split]).unwrap();
    guest["inventory"]["recipe"]["barrier"] =
        serde_json::json!({"kind":"fullvm","image":"a".repeat(64)});
    guest["inventory"]["recipe"]["tools"] = serde_json::json!({});
    guest["inventory"]["network"] = "off".into();
    guest["inventory"]["checkpoints"]["on_handoff"] = false.into();
    guest["inventory"]["entry_kind"] = "exec".into();
    let history = std::str::from_utf8(&raw[split + 1..]).unwrap();
    let invalid_history = [
        "{".to_owned(),
        history.replace("\"version\":1", "\"version\":2"),
        history.replace("\"version\":1", "\"version\":1,\"unexpected\":true"),
        history.replace(&id, &uuid::Uuid::new_v4().to_string()),
        history.replace("\"outcome\":\"approved\"", "\"outcome\":\"unknown\""),
    ];
    let invalid_settings = [
        ("/inventory", guest["inventory"].take()),
        ("/inventory/max_storage", serde_json::json!(0)),
        (
            "/inventory/recipe/barrier/kind",
            serde_json::json!("unknown"),
        ),
        (
            "/inventory/checkpoints/before_write",
            serde_json::json!(["unknown"]),
        ),
        (
            "/inventory/lifecycle/on_empty",
            serde_json::json!("unknown"),
        ),
    ];
    let header = || serde_json::from_slice::<Value>(&raw[..split]).unwrap();
    let policies = invalid_history.iter().map(|changed| {
        use sha2::{Digest, Sha256};
        assert_ne!(changed, history);
        let mut invalid = header();
        invalid["inventory"]["policy_sha256"] = format!("{:x}", Sha256::digest(changed)).into();
        invalid["inventory"]["policy_bytes"] = changed.len().into();
        (invalid, changed.as_str())
    });
    let settings = invalid_settings.into_iter().map(|(field, value)| {
        let mut invalid = header();
        *invalid.pointer_mut(field).unwrap() = value;
        (invalid, history)
    });
    for (invalid, policy) in settings.chain(policies) {
        let mut data = serde_json::to_vec(&invalid).unwrap();
        data.push(b'\n');
        data.extend_from_slice(policy.as_bytes());
        let out = base.join("invalid");
        bay_transfer::seal_settings(
            &f.root,
            Path::new(key),
            &key_id,
            Path::new(signing),
            &signer,
            &data,
            (&fs::File::open(base).unwrap(), &out),
        )
        .unwrap();
        f.bad(&[
            "kit",
            "verify",
            out.to_str().unwrap(),
            "--key",
            key,
            "--signer",
            &signer,
        ]);
        fs::remove_file(out).unwrap();
    }
    drop(f);
    fs::remove_file(signing).unwrap();
    let fresh = Fixture::new();
    let defaults = fresh.root.join("defaults.toml");
    fs::write(&defaults,"[entry]\nkind='exec'\nargv=['false']\n[checkpoints]\nretain=1\non_open=true\n[lifecycle]\nempty_preset='gentrix'\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let verify = ["kit", "verify", file, "--key", key, "--signer", &signer];
    let inventory = fresh.json(&verify);
    assert_eq!(inventory["inventory"]["source"], id);
    assert!(!inventory.to_string().contains("approved-vimrc"));
    let details = fresh.ok(&[&verify[..], &["--show-profiles"]].concat());
    assert!(details.contains("approved-vimrc"));
    for secret in ["private-vimrc", "login-canary", "example.org"] {
        assert!(!details.contains(secret));
    }
    fresh.bad(&["verify", "--key", key, file]);
    let restore = [
        "kit",
        "restore",
        "recreated",
        file,
        "--key",
        key,
        "--signer",
        &signer,
    ];
    fresh.bad(&[&restore[..], &["-n"]].concat());
    let restore = [&restore[..], &["--artifacts", tools]].concat();
    let plan = fresh.json(&[&restore[..], &["-n"]].concat());
    assert!(!fresh.root.join("profiles").exists());
    assert!(!fresh.root.join("tool-store").exists());
    assert_eq!(
        fs::read_dir(fresh.root.join("workspaces")).unwrap().count(),
        0
    );
    let confirm = [
        &restore[..],
        &["--confirm", plan["plan_id"].as_str().unwrap()],
    ]
    .concat();
    let mut damaged = encrypted.clone();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(file, damaged).unwrap();
    fresh.bad(&confirm);
    fs::write(file, encrypted).unwrap();
    let new_id = fresh.ok(&confirm);
    assert_ne!(new_id, id);
    assert_eq!(plan["review"]["new_id"], new_id);
    let recovered = fresh.root.join("workspaces").join(&new_id);
    let status = fresh.json(&["plan", &new_id]);
    assert_eq!(status["network"], "off");
    assert_eq!(status["settings_review"], "current");
    assert_eq!(status["entry_kind"], "shell");
    assert_eq!(status["checkpoints"]["on_open"], false);
    assert_eq!(status["checkpoints"]["retain"], 3);
    assert_eq!(status["binding"], Value::Null);
    assert_eq!(status["phase"], "stopped");
    assert_eq!(read(&recovered.join("home/.vimrc")), "approved-vimrc");
    assert_eq!(fresh.ok(&["recipe", "--id", &new_id]), recipe);
    assert!(!recovered.join("home/login").exists());
    assert_eq!(fs::read_dir(recovered.join("project")).unwrap().count(), 0);
    assert!(!recovered.join("broker.json").exists());
    let audit = read(&recovered.join("kit-records/policy.json"));
    assert!(audit.contains("approved") && !audit.contains("example.org"));
    fresh.ok(&["checkpoint", "verify", "origin", "--id", &new_id]);
    fresh.ok(&["rename", "different", "--id", &new_id]);
    fresh.bad(&confirm);
    assert_eq!(
        fs::read_dir(fresh.root.join("workspaces")).unwrap().count(),
        1
    );
}

#[test]
fn recipe_bundle_rebuilds_without_original_store_and_checks_approval_and_destination() {
    let f = Fixture::in_dir(tempfile::tempdir_in("/tmp").unwrap());
    let root = f._dir.path();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    f.ok(&[
        "enroll",
        "source",
        "--from",
        ".",
        "--quiesced",
        "--omp-binary",
        "/usr/bin/true",
        "--pi-binary",
        "/usr/bin/true",
        "--yes",
    ]);
    let original = f.ok(&["recipe"]);
    let out = root.join("bundle");
    let path = out.to_str().unwrap();
    f.bad(&["recipe", "--bundle", path]);
    f.bad(&["recipe", "--bundle", "relative", "-n"]);
    f.bad(&[
        "recipe",
        "--bundle",
        f.src.join("leak").to_str().unwrap(),
        "-n",
    ]);
    f.bad(&[
        "recipe",
        "--bundle",
        f.root.join("leak").to_str().unwrap(),
        "-n",
    ]);
    let preview = f.json(&["recipe", "--bundle", path, "-n"]);
    assert!(!out.exists());
    let plan = preview["plan_id"].as_str().unwrap();
    let other = root.join("other");
    f.bad(&[
        "recipe",
        "--bundle",
        other.to_str().unwrap(),
        "--confirm",
        plan,
    ]);
    assert!(!other.exists());
    let run = ["recipe", "--bundle", path, "--confirm", plan];
    f.ok(&run);
    f.bad(&run);
    let pin = preview["review"]["recipe"]["tools"]["omp"]
        .as_str()
        .unwrap();
    let bytes = fs::read("/usr/bin/true").unwrap();
    assert_eq!(preview["review"]["artifact_bytes"], bytes.len());
    assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
    assert_eq!(fs::read(out.join(pin)).unwrap(), bytes);
    assert_eq!(
        fs::metadata(&out).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let other = Fixture::new();
    other.enroll();
    let manifest = out.join("tools.toml");
    let mut install = vec![
        "recipe",
        "--install",
        manifest.to_str().unwrap(),
        "--artifacts",
        path,
    ];
    let install_plan = other.json(&install);
    install.extend(["--confirm", install_plan["plan_id"].as_str().unwrap()]);
    other.ok(&install);
    assert_eq!(other.ok(&["recipe"]), original);
    assert_eq!(
        fs::read(other.root.join("tool-store").join(pin)).unwrap(),
        bytes
    );
}

#[test]
fn tool_rebuild_refuses_changed_artifacts_without_replacing_installed_tools() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let ws = f.enroll();
    let bytes = fs::read("/usr/bin/true").unwrap();
    let pin = format!("{:x}", Sha256::digest(&bytes));
    let path = f._dir.path().join(&pin);
    fs::set_permissions(f._dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&path, &bytes).unwrap();
    let recipe = f._dir.path().join("tools.toml");
    let mut spec: toml::Table = toml::from_str(&f.ok(&["recipe"])).unwrap();
    spec["tools"]
        .as_table_mut()
        .unwrap()
        .insert("pi".into(), pin.clone().into());
    fs::write(&recipe, toml::to_string(&spec).unwrap()).unwrap();
    fs::set_permissions(&recipe, fs::Permissions::from_mode(0o600)).unwrap();
    let mut args = vec![
        "recipe",
        "--install",
        "../tools.toml",
        "--artifacts",
        f._dir.path().to_str().unwrap(),
        "-n",
    ];
    let plan = f.json(&args);
    args.pop();
    args.extend(["--confirm", plan["plan_id"].as_str().unwrap()]);
    fs::write(&path, "wrong").unwrap();
    f.bad(&args);
    assert!(!ws.join("tools/pi").exists());
    fs::write(&path, &bytes).unwrap();
    f.ok(&args);
    assert_eq!(
        fs::read(f.root.join("tool-store").join(&pin)).unwrap(),
        bytes
    );
    assert_eq!(
        toml::from_str::<toml::Table>(&f.ok(&["recipe"])).unwrap(),
        spec
    );
    f.bad(&args);
}

#[test]
fn reviewed_removal_preserves_shared_pins_and_rollback_requires_fresh_consent() {
    let f = Fixture::new();
    for name in ["one", "two"] {
        f.ok(&[
            "enroll",
            name,
            "--empty",
            "--omp-binary",
            "/usr/bin/true",
            "--yes",
        ]);
    }
    let old = f.ok(&["recipe", "--id", "one"]);
    let mut spec: toml::Table = toml::from_str(&old).unwrap();
    spec["tools"].as_table_mut().unwrap().remove("omp");
    let file = f._dir.path().join("tools.toml");
    fs::write(&file, toml::to_string(&spec).unwrap()).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let store = f.root.join("tool-store");
    let install = [
        "recipe",
        "--id",
        "one",
        "--install",
        file.to_str().unwrap(),
        "--artifacts",
        store.to_str().unwrap(),
    ];
    f.bad(&install);
    let mut remove = install.to_vec();
    remove.extend(["--remove", "pi"]);
    f.bad(&remove);
    remove.pop();
    remove.push("omp");
    let plan = f.json(&remove);
    assert_eq!(plan["remove"], "omp");
    remove.extend(["--confirm", plan["plan_id"].as_str().unwrap()]);
    f.ok(&remove);
    assert_eq!(
        toml::from_str::<toml::Table>(&f.ok(&["recipe", "--id", "one"])).unwrap(),
        spec
    );
    assert_eq!(f.ok(&["recipe", "--id", "two"]), old);
    fs::write(&file, &old).unwrap();
    let rollback = f.json(&install);
    let mut approve = install.to_vec();
    approve.extend(["--confirm", rollback["plan_id"].as_str().unwrap()]);
    f.ok(&approve);
    assert_eq!(f.ok(&["recipe", "--id", "one"]), old);
    fs::write(&file, toml::to_string(&spec).unwrap()).unwrap();
    f.bad(&remove);
    assert_eq!(f.ok(&["recipe", "--id", "one"]), old);
}

#[test]
fn mode_switch_preserves_identity_without_applying_divergent_work() {
    let f = Fixture::new();
    let base = f._dir.path();
    for dir in [base, &f.src] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let key = base.join("key");
    let key = key.to_str().unwrap();
    f.ok(&["keygen", key]);
    let ws = f.enroll();
    let id = ws.file_name().unwrap().to_str().unwrap();
    fs::write(ws.join("home/private"), "notes").unwrap();
    f.ok(&["checkpoint", "--id", id]);
    let history = f.json(&["checkpoint", "list", "--id", id]);
    let destination = base.join("backups");
    fs::create_dir(&destination).unwrap();
    let backup = destination.join("draft.bay");
    let live = [
        "mode",
        "live",
        "--id",
        id,
        "--quiesced",
        "--key",
        key,
        "--out",
        backup.to_str().unwrap(),
    ];
    let start = f.json(&live);
    assert_eq!(start["transition"]["workspace"], id);
    let approve = |review: &Value| {
        let mut args = live.to_vec();
        args.extend([
            "--confirm",
            review["plan_id"].as_str().unwrap(),
            "--approve-live",
            review["transition"]["approve_live"].as_str().unwrap(),
        ]);
        f.run(&args)
    };
    let mut no_auth = live.to_vec();
    no_auth.extend(["--confirm", start["plan_id"].as_str().unwrap()]);
    f.bad(&no_auth);
    fs::rename(&destination, base.join("renamed")).unwrap();
    fs::create_dir(&destination).unwrap();
    assert!(!approve(&start).status.success());
    assert!(!backup.exists());
    let key_review = f.json(&live);
    fs::write(key, [83; 32]).unwrap();
    assert!(!approve(&key_review).status.success());
    assert!(!backup.exists());
    let start = f.json(&live);
    fs::write(ws.join("project/hello"), "private").unwrap();
    f.bad(&live);
    assert!(!approve(&start).status.success());
    assert!(!backup.exists());
    fs::write(ws.join("project/hello"), "original").unwrap();
    fs::create_dir(ws.join("project/.git")).unwrap();
    f.bad(&live);
    fs::remove_dir(ws.join("project/.git")).unwrap();
    assert!(!approve(&start).status.success());
    let confirmed = approve(&f.json(&live));
    assert!(
        confirmed.status.success(),
        "{}",
        String::from_utf8_lossy(&confirmed.stderr)
    );
    use sha2::{Digest, Sha256};
    let receipt: Value = serde_json::from_slice(&confirmed.stdout).unwrap();
    assert_eq!(
        receipt["backup_sha256"],
        format!("{:x}", Sha256::digest(fs::read(&backup).unwrap()))
    );
    assert!(!ws.join("project").exists() && ws.join("original.json").is_file());
    let network = f.json(&["config", "explain", "network.mode", "--id", id]);
    assert_eq!(network["active_source"], "bay.toml");
    assert_eq!(network["pending"], false);
    assert_eq!(f.json(&["checkpoint", "list", "--id", id]), history);
    assert_eq!(fs::read_to_string(f.src.join("hello")).unwrap(), "original");
    assert_eq!(
        f.json(&["verify", "--key", key, backup.to_str().unwrap()])["projects"][0],
        id
    );
    fs::write(f.src.join("hello"), "live edit").unwrap();
    let out = base.join("live.bay");
    let draft = [
        "mode",
        "draft",
        "--id",
        id,
        "--quiesced",
        "--allow-exchange",
        "--key",
        key,
        "--out",
        out.to_str().unwrap(),
    ];
    let review = f.json(&draft);
    let mut args = draft.to_vec();
    args.extend(["--confirm", review["plan_id"].as_str().unwrap()]);
    let receipt = f.json(&args);
    assert_eq!(
        receipt["backup_sha256"],
        format!("{:x}", Sha256::digest(fs::read(&out).unwrap()))
    );
    assert_eq!(
        fs::read_to_string(ws.join("project/hello")).unwrap(),
        "live edit"
    );
    assert_eq!(
        fs::read_to_string(ws.join("home/private")).unwrap(),
        "notes"
    );
    assert!(!ws.join("original.json").exists());
    assert_eq!(f.json(&["checkpoint", "list", "--id", id]), history);
    fs::remove_file(&backup).unwrap();
    fs::remove_file(&out).unwrap();
    fs::remove_file(key).unwrap();
    let transitions = f.json(&["migrate", "receipts", "--id", id]);
    assert_eq!(transitions.as_array().unwrap().len(), 2);
    assert_eq!(transitions[0]["operation"], "mode");
    assert_eq!(transitions[0]["backup_sha256"], receipt["backup_sha256"]);
    let number = receipt["generation"].to_string();
    assert_eq!(
        f.json(&["migrate", "receipts", &number, "--id", id]),
        receipt
    );
    fs::write(ws.join("project/hello"), "next draft").unwrap();
    assert_eq!(
        fs::read_to_string(f.src.join("hello")).unwrap(),
        "live edit"
    );
    f.ok(&["apply", "--id", id, "-n"]);
    f.ok(&["checkpoint", "verify", "origin", "--id", id]);
}

#[test]
fn quarantined_live_restore_rechecks_exclusive_host_ownership() {
    let f = Fixture::new();
    fs::set_permissions(&f.src, fs::Permissions::from_mode(0o700)).unwrap();
    let enroll = |name| {
        f.ok(&[
            "enroll",
            name,
            "--from",
            ".",
            "--live",
            "--quiesced",
            "--network",
            "off",
            "--yes",
        ])
    };
    let id = enroll("original");
    let hash = f.json(&["trash", "put", &id, "-n"]);
    f.ok(&[
        "trash",
        "put",
        &id,
        "--confirm",
        hash["plan_id"].as_str().unwrap(),
    ]);
    f.ok(&["trash", "restore", &id, "-n"]);
    let other = enroll("another");
    f.bad(&["trash", "restore", &id, "-n"]);
    f.ok(&["plan", &other]);
    assert_eq!(fs::read_to_string(f.src.join("hello")).unwrap(), "original");
}

#[test]
fn quarantined_tool_pins_hold_until_explicit_purge() {
    let f = Fixture::new();
    let exe = f._dir.path().join("executable");
    fs::copy("/usr/bin/true", &exe).unwrap();
    let id = f.ok(&[
        "enroll",
        "pinned",
        "--empty",
        "--network",
        "off",
        "--omp-binary",
        exe.to_str().unwrap(),
        "--yes",
    ]);
    let change = |action| {
        let hash = f.json(&["trash", action, &id, "-n"]);
        f.ok(&[
            "trash",
            action,
            &id,
            "--confirm",
            hash["plan_id"].as_str().unwrap(),
        ])
    };
    change("put");
    let tools = f.json(&["tool", "list"]);
    let (pin, info) = tools.as_object().unwrap().iter().next().unwrap();
    assert_eq!(info["pins"][0], format!("trash/{id}/omp"));
    f.bad(&["tool", "prune", pin, "-n"]);
    let all = ["tool", "verify", "--all"];
    assert_eq!(f.json(&all)[pin]["pins"], info["pins"]);
    change("purge");
    f.ok(&["tool", "prune", pin, "-n"]);
    assert_eq!(f.json(&["tool", "verify"]), serde_json::json!({}));
    assert_eq!(
        f.json(&all)[pin],
        serde_json::json!({"pins":[], "state":"verified"})
    );
    let store = f.root.join("tool-store");
    let unexpected = store.join("private-unfinished-name");
    fs::write(&unexpected, "incomplete").unwrap();
    let result = f.run(&all);
    assert!(!result.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap()[pin]["state"],
        "verified"
    );
    assert!(!String::from_utf8_lossy(&result.stderr).contains("private-unfinished-name"));
    fs::remove_file(unexpected).unwrap();
    let object = store.join(pin);
    fs::remove_file(&object).unwrap();
    std::os::unix::fs::symlink(&exe, &object).unwrap();
    let result = f.run(&all);
    assert!(!result.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap()[pin]["state"],
        "unverified"
    );
    assert!(object.is_symlink());
    fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
    f.bad(&all);
}

#[test]
fn tool_verify_reports_all_missing_and_changed_objects_even_with_multiple_consumers() {
    let f = Fixture::new();
    assert_eq!(f.json(&["tool", "verify"]), serde_json::json!({}));
    for name in ["east", "west"] {
        f.ok(&[
            "enroll",
            name,
            "--empty",
            "--omp-binary",
            "/usr/bin/true",
            "--pi-binary",
            "/usr/bin/false",
            "--gents-binary",
            "/usr/bin/printf",
            "--yes",
        ]);
    }
    let recipe: toml::Table = toml::from_str(&f.ok(&["recipe", "--id", "east"])).unwrap();
    let digest = |name: &str| recipe["tools"][name].as_str().unwrap();
    let store = f.root.join("tool-store");
    let verify = ["tool", "verify"];
    let clean = f.json(&verify);
    for name in ["omp", "pi", "gents"] {
        assert_eq!(clean[digest(name)]["state"], "verified");
        assert_eq!(clean[digest(name)]["pins"].as_array().unwrap().len(), 2);
    }
    fs::remove_file(store.join(digest("omp"))).unwrap();
    fs::set_permissions(store.join(digest("pi")), fs::Permissions::from_mode(0o700)).unwrap();
    let result = f.run(&verify);
    assert!(!result.status.success());
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report[digest("omp")]["state"], "missing");
    assert_eq!(report[digest("pi")]["state"], "unverified");
    assert_eq!(report[digest("gents")]["state"], "verified");
    assert!(!store.join(digest("omp")).exists());
    fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
    let result = f.run(&verify);
    assert!(!result.status.success());
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    for name in ["omp", "pi", "gents"] {
        assert_eq!(report[digest(name)]["state"], "unverified");
    }
}

#[test]
fn offline_tool_restore_requires_exact_bytes_and_the_reviewed_pin_set() {
    let f = Fixture::new();
    let source = "/usr/bin/true";
    let enroll = |name: &str| f.ok(&["enroll", name, "--empty", "--omp-binary", source, "--yes"]);
    let first = enroll("first");
    let second = enroll("second");
    let recipe = f.ok(&["recipe", "--id", &first]);
    let table = toml::from_str::<toml::Table>(&recipe).unwrap();
    let pin = table["tools"]["omp"].as_str().unwrap();
    let store = f.root.join("tool-store");
    let object = store.join(pin);
    let preview = ["tool", "restore", pin, "--from", source, "-n"];
    f.bad(&preview);
    fs::remove_file(&object).unwrap();
    fs::remove_dir(&store).unwrap();
    f.bad(&["tool", "list"]);
    f.bad(&["tool", "restore", pin, "--from", "/usr/bin/false", "-n"]);
    let plan = f.json(&preview);
    assert!(!store.exists());
    assert_eq!(plan["restore"]["pins"].as_array().unwrap().len(), 2);
    let stale = [
        "tool",
        "restore",
        pin,
        "--from",
        source,
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ];
    let second_dir = f.root.join("workspaces").join(&second);
    let saved = second_dir.join("tools/omp");
    let held = second_dir.join("held");
    fs::rename(&saved, &held).unwrap();
    f.bad(&stale);
    assert!(!store.exists());
    fs::rename(held, saved).unwrap();
    f.ok(&stale);
    assert_eq!(f.ok(&["recipe", "--id", &first]), recipe);
    fs::remove_file(&object).unwrap();
    fs::remove_dir(&store).unwrap();
    f.bad(&stale);
    assert!(!store.exists());
    fs::DirBuilder::new().create(&store).unwrap();
    fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink("absent", &object).unwrap();
    f.bad(&preview);
    assert!(object.is_symlink());
    fs::remove_file(&object).unwrap();
    let review = f.json(&preview);
    let command = [
        "tool",
        "restore",
        pin,
        "--from",
        source,
        "--confirm",
        review["plan_id"].as_str().unwrap(),
    ];
    for name in ["machine.json", "scope", "control.sock"] {
        let marker = second_dir.join(name);
        fs::write(&marker, "unresolved").unwrap();
        f.bad(&command);
        assert!(!object.exists());
        fs::remove_file(marker).unwrap();
    }
    let lock = fs::File::open(&second_dir).unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    f.bad(&command);
    drop(lock);
    f.ok(&command);
    f.bad(&command);
    assert_eq!(fs::read(&object).unwrap(), fs::read(source).unwrap());
    assert_eq!(
        object.metadata().unwrap().permissions().mode() & 0o777,
        0o500
    );
    for id in [&first, &second] {
        assert_eq!(f.ok(&["recipe", "--id", id]), recipe);
    }
}

#[test]
fn shared_tools_are_private_and_replacement_invalidates_every_reference() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let source = f._dir.path().join("executable");
    fs::copy("/usr/bin/true", &source).unwrap();
    let name = source.to_str().unwrap();
    for project in ["first", "second"] {
        f.ok(&[
            "enroll",
            project,
            "--empty",
            "--network",
            "off",
            "--omp-binary",
            name,
            "--yes",
        ]);
    }
    let pin = format!("{:x}", Sha256::digest(fs::read(&source).unwrap()));
    let dir = f.root.join("tool-store");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    let object = dir.join(&pin);
    assert_eq!(
        object.metadata().unwrap().permissions().mode() & 0o777,
        0o500
    );
    fs::remove_file(&source).unwrap();
    for project in ["first", "second"] {
        let recipe: toml::Table = toml::from_str(&f.ok(&["recipe", "--id", project])).unwrap();
        assert_eq!(recipe["tools"]["omp"].as_str(), Some(pin.as_str()));
    }
    let mut altered = fs::read(&object).unwrap();
    *altered.last_mut().unwrap() ^= 1;
    fs::write(&source, altered).unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o500)).unwrap();
    fs::rename(&source, object).unwrap();
    let result = f.run(&["tool", "verify"]);
    assert!(!result.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).unwrap()[&pin]["state"],
        "unverified"
    );
    for project in ["first", "second"] {
        f.bad(&["recipe", "--id", project]);
        f.bad(&["manifest", "--id", project]);
    }
}

#[test]
fn live_and_draft_cannot_claim_overlapping_host_sources() {
    for first_live in [true, false] {
        let f = Fixture::new();
        fs::set_permissions(&f.src, fs::Permissions::from_mode(0o700)).unwrap();
        let nested = f.src.join("child");
        fs::create_dir(&nested).unwrap();
        fs::set_permissions(&nested, fs::Permissions::from_mode(0o700)).unwrap();
        let enroll = |name, mode, final_arg| {
            f.run(&[
                "enroll",
                name,
                "--from",
                if mode { "." } else { "child" },
                "--quiesced",
                if mode { "--live" } else { "--allow-exchange" },
                final_arg,
            ])
        };
        assert!(enroll("first", first_live, "--yes").status.success());
        for option in ["-n", "--yes"] {
            let denied = enroll("second", !first_live, option);
            assert!(!denied.status.success());
            assert!(String::from_utf8_lossy(&denied.stderr).contains("overlaps a Live workspace"));
        }
    }
}

#[test]
fn live_restore_requires_the_approved_original_and_current_contents() {
    let f = Fixture::new();
    fs::set_permissions(f._dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&f.src, fs::Permissions::from_mode(0o700)).unwrap();
    let args = [
        "enroll",
        "live",
        "--from",
        ".",
        "--quiesced",
        "--live",
        "--yes",
    ];
    let id = f.ok(&args);
    let ws = f.root.join("workspaces").join(id);
    assert!(!ws.join("project").exists());
    assert_eq!(f.json(&["plan"])["mode"], "original");
    f.bad(&["apply", "-n"]);
    f.bad(&[
        "enroll",
        "other",
        "--from",
        ".",
        "--quiesced",
        "--live",
        "--yes",
    ]);
    let file = f.src.join("hello");
    fs::write(&file, "change").unwrap();
    let plan = f.json(&["restore", "origin", "-n"]);
    assert!(
        plan["target"]
            .as_str()
            .unwrap()
            .contains(f.src.to_str().unwrap())
    );
    fs::write(&file, "another edit").unwrap();
    f.bad(&[
        "restore",
        "origin",
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&file), "another edit");
    let plan = f.json(&["restore", "origin", "-n"]);
    f.ok(&[
        "restore",
        "origin",
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&file), "original");
    let receipts = f.json(&["checkpoint", "receipts"]);
    let receipt = receipts[0]["id"].as_str().unwrap();
    let undo = f.json(&["restore", "--undo", receipt, "-n"]);
    f.ok(&[
        "restore",
        "--undo",
        receipt,
        "--confirm",
        undo["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&file), "another edit");
    fs::rename(&f.src, f._dir.path().join("moved")).unwrap();
    fs::create_dir(&f.src).unwrap();
    fs::set_permissions(&f.src, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&file, "unrelated").unwrap();
    f.bad(&["checkpoint"]);
    f.bad(&["restore", "origin", "-n"]);
    assert_eq!(read(&file), "unrelated");
}

#[test]
fn full_checks_cover_data_reachable_only_from_restore_receipts() {
    let f = Fixture::new();
    let base = f._dir.path();
    fs::set_permissions(base, fs::Permissions::from_mode(0o700)).unwrap();
    let defaults = f.root.join("defaults.toml");
    fs::write(&defaults, "[checkpoints]\nfrequency='manual'\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let ws = f.enroll();
    let id = ws.file_name().unwrap().to_str().unwrap();
    let group = f.json(&["group", "create", "team", id, "-n"]);
    f.ok(&[
        "group",
        "create",
        "team",
        id,
        "--confirm",
        group["plan_id"].as_str().unwrap(),
    ]);
    let current = ws.join("project/hello");
    let objects = || {
        fs::read_dir(ws.join("history/objects"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let initial = objects();
    fs::write(&current, "private undo content").unwrap();
    let plan = f.json(&["restore", "origin", "-n"]);
    f.ok(&[
        "restore",
        "origin",
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    let receipts = f.json(&["checkpoint", "receipts"]);
    let receipt = receipts[0]["id"].as_str().unwrap();
    let undo = ["restore", "--undo", receipt, "-n"];
    let verify = ["checkpoint", "verify", "--all"];
    let check = ["group", "check", "team"];
    assert_eq!(f.json(&verify)["verified_points"], 1);
    assert_eq!(f.json(&check)["ok"], true);
    f.ok(&["keygen", "../key"]);
    let export = ["export", "--key", "../key", "--out", "../good.bay"];
    let refuse = || {
        f.ok(&["checkpoint", "verify", "origin"]);
        f.bad(&verify);
        f.bad(&undo);
        f.bad(&export);
        assert_eq!(f.json(&check)["ok"], false);
        assert!(!base.join("good.bay").exists());
        assert_eq!(read(&current), "original");
        assert_eq!(f.json(&["checkpoint", "receipts"]), receipts);
    };
    let new = objects();
    let mut added = new.difference(&initial);
    let object = added.next().unwrap();
    assert!(added.next().is_none());
    let safe = base.join("saved-object");
    fs::rename(object, &safe).unwrap();
    refuse();
    let mut damaged = fs::read(&safe).unwrap();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(object, damaged).unwrap();
    fs::set_permissions(object, fs::Permissions::from_mode(0o400)).unwrap();
    refuse();
    fs::rename(&safe, object).unwrap();
    assert_eq!(f.json(&verify)["verified_points"], 1);
    assert_eq!(f.json(&check)["ok"], true);
    f.ok(&export);
    let approval = f.json(&undo);
    f.ok(&[
        "restore",
        "--undo",
        receipt,
        "--confirm",
        approval["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&current), "private undo content");
    assert_eq!(read(&f.src.join("hello")), "original");
}

#[test]
fn verified_export_records_history_not_a_promise_of_availability() {
    let f = Fixture::new();
    let base = f._dir.path();
    fs::set_permissions(base, fs::Permissions::from_mode(0o700)).unwrap();
    let ws = f.enroll();
    let recovery = || f.json(&["resources", "--recovery", "--json"]);
    assert_eq!(recovery()["last_verified_export"]["state"], "not_recorded");
    assert!(recovery()["index_matches_export"].is_null());
    f.ok(&["keygen", "../key"]);
    let args = [
        "export",
        "--key",
        "../key",
        "--out",
        "../first.bay",
        "--verify",
    ];
    let receipt = f.json(&args);
    let verified = f.json(&["verify", "--receipt", "--key", "../key", "../first.bay"]);
    assert_eq!(receipt["backup_sha256"], verified["backup_sha256"]);
    let status = recovery();
    assert_eq!(status["terminals"]["occupancy"]["state"], "stopped");
    assert_eq!(status["last_verified_export"]["state"], "recorded");
    assert_eq!(status["index_matches_export"], true);
    assert_eq!(
        status["last_verified_export"]["workspace_id"],
        status["terminals"]["workspace_id"]
    );
    assert_eq!(
        status["last_verified_export"]["backup_sha256"],
        verified["backup_sha256"]
    );
    assert!(!status.to_string().contains("first.bay"));
    f.bad(&args);
    f.bad(&[
        "export",
        "--key",
        "../key",
        "--out",
        "../delta",
        "--base",
        "../first.bay",
        "--verify",
    ]);
    assert!(!base.join("delta").exists());
    fs::remove_file(base.join("first.bay")).unwrap();
    fs::write(ws.join("project/hello"), "new work").unwrap();
    assert_eq!(recovery()["index_matches_export"], true);
    assert!(
        f.ok(&["resources", "--recovery"])
            .contains("Working files not compared")
    );
    let saved = f.ok(&["checkpoint"]);
    let later = recovery();
    assert_eq!(later["checkpoint_index"]["latest_retained"], saved);
    assert_eq!(later["index_matches_export"], false);
    assert_eq!(
        later["last_verified_export"],
        status["last_verified_export"]
    );
    let marker = ws.join("last-export.json");
    let mut legacy = receipt.clone();
    legacy.as_object_mut().unwrap().remove("index_sha256");
    fs::write(&marker, legacy.to_string()).unwrap();
    assert_eq!(recovery()["last_verified_export"]["state"], "unavailable");
    legacy["schema"] = 1.into();
    fs::write(&marker, legacy.to_string()).unwrap();
    let old = recovery();
    assert_eq!(old["last_verified_export"]["state"], "recorded");
    assert!(old["index_matches_export"].is_null());
    let mut bad = receipt;
    bad["workspace_id"] = serde_json::json!("00000000-0000-4000-8000-000000000001");
    fs::write(&marker, bad.to_string()).unwrap();
    assert_eq!(recovery()["last_verified_export"]["state"], "unavailable");
    fs::remove_file(&marker).unwrap();
    fs::create_dir(&marker).unwrap();
    let failed = f.run(&args);
    assert!(
        !failed.status.success()
            && String::from_utf8_lossy(&failed.stderr).contains("published and verified")
    );
    f.ok(&["verify", "--key", "../key", "../first.bay"]);
}

#[test]
fn a_damaged_rolling_point_blocks_backup_without_rewinding_the_draft() {
    let f = Fixture::new();
    let base = f._dir.path();
    fs::set_permissions(base, fs::Permissions::from_mode(0o700)).unwrap();
    let ws = f.enroll();
    let current = ws.join("project/hello");
    let objects = || {
        fs::read_dir(ws.join("history/objects"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let initial = objects();
    fs::write(&current, "rolling content").unwrap();
    let saved = f.ok(&["checkpoint"]);
    let unique: Vec<_> = objects().difference(&initial).cloned().collect();
    let [object] = unique.as_slice() else {
        panic!("expected one new history object")
    };
    let untouched = fs::read(object).unwrap();
    fs::write(&current, "newer durable edit").unwrap();
    f.ok(&["keygen", "../key"]);
    let full = ["export", "--key", "../key", "--out", "../before.bay"];
    f.ok(&full);
    let later = ["export", "--key", "../key", "--out", "../after.bay"];
    let incremental = [&later[..], &["--base", "../before.bay"]].concat();
    let verify = ["checkpoint", "verify", "--all"];
    let list = f.json(&["checkpoint", "list"]);
    let check_failure = || {
        f.ok(&["checkpoint", "verify", "origin"]);
        f.bad(&["checkpoint", "verify", &saved]);
        f.bad(&verify);
        f.bad(&later);
        f.bad(&incremental);
        assert!(!base.join("after.bay").exists());
        assert_eq!(read(&current), "newer durable edit");
        assert_eq!(read(&f.src.join("hello")), "original");
        assert_eq!(f.json(&["checkpoint", "list"]), list);
    };
    let safe = base.join("saved-object");
    fs::rename(object, &safe).unwrap();
    check_failure();
    let mut damaged = untouched;
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(object, damaged).unwrap();
    fs::set_permissions(object, fs::Permissions::from_mode(0o400)).unwrap();
    check_failure();
    fs::rename(&safe, object).unwrap();
    let report = f.json(&verify);
    assert_eq!(
        report["workspace"],
        ws.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(report["verified_points"], 2);
    f.ok(&incremental);
    assert!(base.join("after.bay").is_file());
    assert_eq!(read(&current), "newer durable edit");
}

#[test]
fn fork_recovers_both_paired_components_without_a_host_binding() {
    let f = Fixture::new();
    let base = f._dir.path();
    fs::set_permissions(base, fs::Permissions::from_mode(0o700)).unwrap();
    let defaults = f.root.join("defaults.toml");
    fs::write(&defaults, "[checkpoints]\nallow_pinning=false\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let ws = f.enroll();
    fs::write(f.src.join("hello"), "old host").unwrap();
    fs::write(ws.join("project/hello"), "old draft").unwrap();
    let original = ["checkpoint", "create", "--scope", "host", "--quiesced"];
    let review = f.json(&original);
    let host_id = f.ok(&[
        &original[..],
        &["--confirm", review["plan_id"].as_str().unwrap()],
    ]
    .concat());
    let pair = ["checkpoint", "create", "--scope", "paired", "--quiesced"];
    let plan = f.json(&pair);
    let id = f.ok(&[&pair[..], &["--confirm", plan["plan_id"].as_str().unwrap()]].concat());
    fs::write(ws.join("project/hello"), "current").unwrap();
    f.ok(&["keygen", "../key"]);
    f.ok(&["export", "--key", "../key", "--out", "../copy.bay"]);
    // Replace both original paths with an empty registry and unbound directory.
    fs::rename(&f.root, base.join("unavailable")).unwrap();
    fs::rename(&f.src, base.join("offline")).unwrap();
    fs::create_dir(&f.src).unwrap();
    f.ok(&["init"]);
    use sha2::{Digest, Sha256};
    let digest = format!(
        "{:x}",
        Sha256::digest(fs::read(base.join("copy.bay")).unwrap())
    );
    let fork = ["fork", "recovered", "--key", "../key", "../copy.bay"];
    f.bad(&[&fork[..], &["--sha256", &"0".repeat(64), "-n"]].concat());
    let fork = [&fork[..], &["--sha256", &digest]].concat();
    let plan = f.json(&[&fork[..], &["-n"]].concat());
    let new_id = f.ok(&[&fork[..], &["--confirm", plan["plan_id"].as_str().unwrap()]].concat());
    let current = f.root.join("workspaces").join(new_id);
    assert_eq!(
        f.json(&["plan", "recovered"])["checkpoints"]["allow_pinning"],
        false
    );
    f.bad(&["checkpoint", "pin", "origin", "--id", "recovered", "-n"]);
    assert_eq!(
        f.json(&["ancestry", "--id", "recovered"])["points"][0]["id"],
        id
    );
    let source = ws.file_name().unwrap().to_str().unwrap();
    let verify = ["ancestry", "--id", "recovered", "--verify"];
    let expected = serde_json::json!({"source":source,"verified_points":3});
    assert_eq!(f.json(&verify), expected);
    f.bad(&["ancestry", "--id", "recovered", "--verify", "--receipts"]);
    // The host half is not present in the new Draft or its Beginning.
    let host_object = current
        .join("ancestry")
        .join(source)
        .join("history/objects")
        .join(format!("{:x}", Sha256::digest(b"old host")));
    let intact = base.join("intact");
    fs::rename(&host_object, &intact).unwrap();
    let refuse = || {
        let result = f.run(&verify);
        assert!(!result.status.success() && result.stdout.is_empty());
        let local = f.json(&["checkpoint", "verify", "--all", "--id", "recovered"]);
        assert_eq!(local["verified_points"], 1);
        assert_eq!(
            f.json(&["ancestry", "--id", "recovered"])["points"][0]["id"],
            id
        );
        assert_eq!(read(&current.join("project/hello")), "current");
    };
    refuse();
    let mut data = fs::read(&intact).unwrap();
    *data.last_mut().unwrap() ^= 1;
    fs::write(&host_object, data).unwrap();
    fs::set_permissions(&host_object, fs::Permissions::from_mode(0o400)).unwrap();
    refuse();
    fs::rename(intact, host_object).unwrap();
    assert_eq!(f.json(&verify), expected);
    let recovered_host = base.join("host-only");
    fs::create_dir(&recovered_host).unwrap();
    fs::set_permissions(&recovered_host, fs::Permissions::from_mode(0o700)).unwrap();
    f.ok(&[
        "ancestry",
        "--id",
        "recovered",
        &host_id,
        "--out",
        recovered_host.to_str().unwrap(),
        "--host",
    ]);
    assert_eq!(read(&recovered_host.join("hello")), "old host");
    for (name, expected) in [("original", "old host"), ("private", "old draft")] {
        let destination = base.join(name);
        fs::create_dir(&destination).unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o700)).unwrap();
        let mut extract = vec![
            "ancestry",
            "--id",
            "recovered",
            &id,
            "--out",
            destination.to_str().unwrap(),
        ];
        if name == "original" {
            extract.push("--host");
        }
        f.ok(&extract);
        f.bad(&extract);
        assert_eq!(read(&destination.join("hello")), expected);
    }
    assert_eq!(read(&current.join("project/hello")), "current");
    assert!(!f.src.join("hello").exists());
    f.bad(&["apply", "--id", "recovered", "-n"]);
}

#[test]
fn explicit_process_and_recovery_do_not_borrow_a_default_image() {
    let f = Fixture::new();
    fs::set_permissions(f._dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    f.enroll();
    f.ok(&["keygen", "../key"]);
    f.ok(&["export", "--key", "../key", "--out", "../backup"]);
    let defaults = f.root.join("defaults.toml");
    let image = format!("sha256:{}", "f".repeat(64));
    fs::write(
        &defaults,
        format!("[barrier]\nkind='container'\nimage='{image}'\n[network]\nmode='off'\n"),
    )
    .unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    f.bad(&["enroll", "missing", "--empty", "--yes"]);
    for kind in ["container", "gvisor"] {
        f.bad(&["enroll", "missing", "--empty", "--barrier", kind, "--yes"]);
    }
    f.bad(&[
        "enroll",
        "missing",
        "--empty",
        "--barrier",
        "process",
        "--oci",
        &image,
        "--yes",
    ]);
    f.ok(&[
        "enroll",
        "explicit",
        "--empty",
        "--barrier",
        "process",
        "--yes",
    ]);
    let fork = ["fork", "recovered", "--key", "../key", "../backup"];
    let preview = f.json(&[&fork[..], &["-n"]].concat());
    f.ok(&[
        &fork[..],
        &["--confirm", preview["plan_id"].as_str().unwrap()],
    ]
    .concat());
    for name in ["explicit", "recovered"] {
        let plan = f.json(&["plan", name]);
        assert_eq!(plan["barrier"], "process");
        assert_eq!(plan["network"], "off");
        assert_eq!(plan["settings_pending"], false);
    }
}

#[test]
fn fork_approval_includes_destination_defaults_even_with_deferred_images() {
    let f = Fixture::new();
    fs::set_permissions(f._dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    f.enroll();
    f.ok(&["keygen", "../key"]);
    f.ok(&["export", "--key", "../key", "--out", "../archive"]);
    let defaults = f.root.join("defaults.toml");
    for (name, extra) in [("ready", &[][..]), ("deferred", &["--defer-images"][..])] {
        let args = [&["fork", name, "--key", "../key", "../archive"][..], extra].concat();
        fs::write(&defaults, "# original\n").unwrap();
        fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
        let preview = || f.json(&[&args[..], &["-n"]].concat());
        let old = preview();
        fs::write(&defaults, "# changed\n").unwrap();
        f.bad(&[&args[..], &["--confirm", old["plan_id"].as_str().unwrap()]].concat());
        let fresh = preview();
        let id = f.ok(&[
            &args[..],
            &["--confirm", fresh["plan_id"].as_str().unwrap()],
        ]
        .concat());
        let report = f.json(&["config", "explain", "--sources", "--id", &id]);
        assert_ne!(
            old["fork"]["defaults_sha256"],
            fresh["fork"]["defaults_sha256"]
        );
        assert_eq!(
            report["active"]["defaults_sha256"],
            fresh["fork"]["defaults_sha256"]
        );
    }
}

#[test]
fn checkpoint_pages_skip_expired_points_and_refuse_changed_history() {
    let f = Fixture::new();
    f.enroll();
    let page = |args: &[&str]| f.json(&[&["checkpoint", "list", "--limit"][..], args].concat());
    assert!(page(&["1"])["next"].is_null());
    for i in 0..5 {
        f.ok(&["checkpoint", "--label", &format!("row {i}")]);
    }
    let all = f.json(&["checkpoint", "list"]);
    let first = page(&["2"]);
    assert_eq!(first["retained"], 4);
    let token = first["next"].as_str().unwrap();
    let second = page(&["1", "--cursor", token]);
    let last = page(&["100", "--cursor", second["next"].as_str().unwrap()]);
    assert!(last["next"].is_null());
    assert_eq!(last["points"][0]["id"], "origin");
    let combined: Vec<_> = [&first, &second, &last]
        .into_iter()
        .flat_map(|v| v["points"].as_array().unwrap())
        .collect();
    assert_eq!(serde_json::to_value(combined).unwrap(), all);
    assert!(page(&["2", "--cursor", token])["next"].is_null());
    for n in ["0", "101", "-1", "18446744073709551616"] {
        f.bad(&["checkpoint", "list", "--limit", n]);
    }
    let refuse = |s: &str| {
        f.bad(&["checkpoint", "list", "--limit", "2", "--cursor", s]);
    };
    for invalid in ["", ":", "0:bad", "invalid", &format!("0{token}")] {
        refuse(invalid);
    }
    let id = all[1]["id"].as_str().unwrap();
    let pin = f.json(&["checkpoint", "pin", id, "-n"]);
    f.ok(&[
        "checkpoint",
        "pin",
        id,
        "--confirm",
        pin["plan_id"].as_str().unwrap(),
    ]);
    refuse(token);
    let pinned = page(&["2"]);
    assert_eq!(pinned["points"][1]["pinned"], true);
    f.ok(&["checkpoint"]);
    refuse(pinned["next"].as_str().unwrap());
}

#[test]
fn latest_summary_reads_only_the_newest_retained_manifest_and_never_substitutes() {
    let f = Fixture::new();
    let ws = f.enroll();
    let latest = ["checkpoint", "list", "--latest"];
    assert_eq!(f.json(&latest)[0]["id"], "origin");
    let id = f.ok(&["checkpoint", "--label", "newest"]);
    let all = f.json(&["checkpoint", "list"]);
    let manifest = |index: usize| {
        ws.join("history/manifests")
            .join(all[index]["manifest_sha256"].as_str().unwrap())
    };
    let missing = f._dir.path().join("missing");
    fs::rename(manifest(1), &missing).unwrap();
    f.bad(&["checkpoint", "list"]);
    let one = f.json(&latest);
    let page = ["checkpoint", "list", "--limit", "1"];
    let first = f.json(&page);
    assert_eq!(first["points"], one);
    f.bad(&[&page[..], &["--cursor", first["next"].as_str().unwrap()]].concat());
    assert_eq!(one[0]["id"], id);
    assert_eq!(one, serde_json::json!([all[0]]));
    fs::rename(&missing, manifest(1)).unwrap();
    fs::rename(manifest(0), &missing).unwrap();
    f.bad(&latest);
    fs::rename(&missing, manifest(0)).unwrap();
    let marker = ws.join("history/capture");
    fs::write(&marker, "pending").unwrap();
    f.bad(&latest);
    f.bad(&page);
    assert_eq!(read(&marker), "pending");
}

#[test]
fn browse_checkpoint_without_a_conversation_does_not_suggest_an_adapter() {
    let f = Fixture::new();
    f.enroll();
    let absent = f.run(&["checkpoint", "browse", "origin", "--conversation"]);
    assert!(
        !absent.status.success()
            && String::from_utf8_lossy(&absent.stderr).contains("no session component")
    );
}

#[test]
fn fork_approval_cannot_publish_again_after_rename() {
    let f = Fixture::new();
    fs::set_permissions(f._dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    f.enroll();
    f.ok(&["keygen", "../key"]);
    f.ok(&["export", "--key", "../key", "--out", "../archive"]);
    let fork = ["fork", "copy", "--key", "../key", "../archive"];
    let preview = || f.json(&[&fork[..], &["-n"]].concat());
    let initial = preview();
    let other = f.json(&["fork", "other", "--key", "../key", "../archive", "-n"]);
    let confirm = [
        &fork[..],
        &["--confirm", initial["plan_id"].as_str().unwrap()],
    ]
    .concat();
    let first = f.ok(&confirm);
    f.ok(&["rename", "kept", "--id", &first]);
    let workspaces = f.root.join("workspaces");
    let receipt = workspaces.join(&first).join("fork.json");
    let prior = fs::read(&receipt).unwrap();
    let stale = f.run(&confirm);
    assert_eq!(stale.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&stale.stderr).contains("fork review expired"));
    assert!(stale.stdout.is_empty());
    assert_eq!(f.json(&["plan", "kept"])["id"], first);
    assert_eq!(fs::read(&receipt).unwrap(), prior);
    assert_eq!(fs::read_dir(&workspaces).unwrap().count(), 2);
    assert_eq!(
        fs::read_dir(f.root.join("registrations")).unwrap().count(),
        2
    );
    let fresh = preview();
    assert_ne!(fresh["plan_id"], initial["plan_id"]);
    let second = f.ok(&[
        &fork[..],
        &["--confirm", fresh["plan_id"].as_str().unwrap()],
    ]
    .concat());
    assert_ne!(second, first);
    f.ok(&[
        "fork",
        "other",
        "--key",
        "../key",
        "../archive",
        "--confirm",
        other["plan_id"].as_str().unwrap(),
    ]);
}

#[test]
fn fork_retains_preset_triggers_and_binds_budget_and_storage_to_approval() {
    let f = Fixture::new();
    let parent = f._dir.path();
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    f.enroll();
    let settings = f.json(&["plan"])["checkpoints"].clone();
    let budget = f.json(&["checkpoint", "budget", "1MiB", "-n"]);
    f.ok(&[
        "checkpoint",
        "budget",
        "1MiB",
        "--confirm",
        budget["plan_id"].as_str().unwrap(),
    ]);
    f.ok(&["keygen", "../key"]);
    f.ok(&["export", "--key", "../key", "--out", "../archive"]);
    fs::rename(&f.root, parent.join("original")).unwrap();
    f.ok(&["init"]);
    let defaults = f.root.join("defaults.toml");
    fs::write(&defaults, "[checkpoints]\non_stop=false\non_open=true\non_handoff=true\nallow_pinning=false\nbefore_write=['restore']\ninterval_minutes=5\n[lifecycle]\non_detach='stop'\nidle_shutdown_minutes=5\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let fork = ["fork", "copy", "--key", "../key", "../archive"];
    let preview = || f.json(&[&fork[..], &["-n"]].concat());
    let initial = preview();
    assert_eq!(initial["fork"]["checkpoint_policy"], settings);
    assert_eq!(initial["fork"]["max_storage"], 1 << 20);
    assert_eq!(initial["fork"]["lifecycle"]["on_detach"], "keep");
    let first = initial["plan_id"].as_str().unwrap();
    f.bad(&[&fork[..], &["--budget", "unlimited", "--confirm", first]].concat());
    f.bad(&[&fork[..], &["--budget", "0", "-n"]].concat());
    let base = f.root.join("workspaces");
    fs::rename(&base, parent.join("held")).unwrap();
    f.bad(&[&fork[..], &["-n"]].concat());
    fs::create_dir(&base).unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
    f.bad(&[&fork[..], &["--confirm", first]].concat());
    let small = f.json(&[&fork[..], &["--budget", "1", "-n"]].concat());
    let failed = f.run(
        &[
            &fork[..],
            &[
                "--budget",
                "1",
                "--confirm",
                small["plan_id"].as_str().unwrap(),
            ],
        ]
        .concat(),
    );
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("insufficient"));
    assert_eq!(f.ok(&["list", "--json"]), "[]");
    assert!(!f.root.join("registrations").exists());
    let fresh = preview();
    f.ok(&[
        &fork[..],
        &["--confirm", fresh["plan_id"].as_str().unwrap()],
    ]
    .concat());
    let restored = f.json(&["plan", "copy"]);
    assert_eq!(restored["checkpoints"], settings);
    let recovered = f.json(&["config", "explain", "--sources", "--id", "copy"]);
    assert_eq!(recovered["active_sources"], recovered["candidate_sources"]);
    assert_eq!(recovered["active_sources"]["network.mode"], "bay.toml");
    assert_eq!(
        recovered["active_sources"]["checkpoints.on_stop"],
        "bay.toml"
    );
    assert_eq!(restored["settings_pending"], false);
    assert_eq!(
        f.json(&["checkpoint", "usage", "--id", "copy"])["max_storage"],
        1 << 20
    );
    let override_args = [
        "fork",
        "other",
        "--key",
        "../key",
        "../archive",
        "--budget",
        "unlimited",
    ];
    let other = f.json(&[&override_args[..], &["-n"]].concat());
    assert_eq!(other["fork"]["source_max_storage"], 1 << 20);
    assert!(other["fork"]["max_storage"].is_null());
    f.ok(&[
        &override_args[..],
        &["--confirm", other["plan_id"].as_str().unwrap()],
    ]
    .concat());
    assert!(f.json(&["checkpoint", "usage", "--id", "other"])["max_storage"].is_null());
}

#[test]
fn live_backup_forks_privately_with_independent_history() {
    let f = Fixture::new();
    let base = f._dir.path();
    for path in [base, &f.src] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let source = f.ok(&[
        "enroll",
        "live",
        "--from",
        ".",
        "--quiesced",
        "--live",
        "--yes",
    ]);
    let key = base.join("key");
    let archive = base.join("live.bay");
    let key = key.to_str().unwrap();
    let archive = archive.to_str().unwrap();
    f.ok(&["keygen", key]);
    fs::write(f.src.join("hello"), "after beginning").unwrap();
    f.bad(&["export", "--key", key, "--out", "unsafe.bay"]);
    let receipt = f.json(&["export", "--key", key, "--out", archive, "--verify"]);
    assert_eq!(receipt["workspace_id"], source);
    let preview = f.json(&["fork", "trial", "--key", key, archive, "-n"]);
    assert_eq!(f.json(&["list", "--json"]).as_array().unwrap().len(), 1);
    let fork = f.ok(&[
        "fork",
        "trial",
        "--key",
        key,
        archive,
        "--confirm",
        preview["plan_id"].as_str().unwrap(),
    ]);
    assert_ne!(fork, source);
    assert_eq!(
        f.json(&["resources", "trial", "--recovery", "--json"])["last_verified_export"]["state"],
        "not_recorded"
    );
    let cfg = f.json(&["plan", "trial"]);
    assert_eq!(cfg["mode"], "copy");
    assert_eq!(cfg["network"], "off");
    assert!(cfg["binding"].is_null());
    let project = f.root.join("workspaces").join(&fork).join("project/hello");
    assert_eq!(read(&project), "after beginning");
    fs::write(&project, "fork edit").unwrap();
    assert_eq!(read(&f.src.join("hello")), "after beginning");
    let ancestry = f.json(&["ancestry", "--id", "trial"]);
    assert_eq!(ancestry["source"], source);
    let recovery = base.join("review");
    fs::create_dir(&recovery).unwrap();
    fs::set_permissions(&recovery, fs::Permissions::from_mode(0o700)).unwrap();
    f.ok(&[
        "ancestry",
        "--id",
        "trial",
        "origin",
        "--out",
        recovery.to_str().unwrap(),
    ]);
    assert_eq!(read(&recovery.join("hello")), "original");
    assert_eq!(read(&project), "fork edit");
}

#[test]
fn changing_policy_invalidates_an_earlier_review() {
    let f = Fixture::new();
    let ws = f.enroll();
    let config = ws.join("bay.toml");
    let original = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        format!("{original}\n[lifecycle]\non_detach=\"stop\"\n"),
    )
    .unwrap();
    let preview = f.ok(&["config", "refresh", "-n"]);
    let review = preview
        .split_once("Review ID: ")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap();
    fs::write(
        &config,
        format!("{original}\n[lifecycle]\non_empty=\"stop\"\n"),
    )
    .unwrap();
    let before = fs::read(ws.join("bay.lock")).unwrap();
    f.bad(&["config", "refresh", "--confirm", review]);
    assert_eq!(fs::read(ws.join("bay.lock")).unwrap(), before);
}

#[test]
fn selective_restore_is_exact_inside_scope_and_keeps_unrelated_work() {
    let f = Fixture::new();
    fs::create_dir(f.src.join("src")).unwrap();
    fs::write(f.src.join("src/file"), "original").unwrap();
    let p = f.enroll().join("project");
    fs::create_dir(p.join(".git")).unwrap();
    fs::write(p.join(".git/index"), "private index").unwrap();
    fs::write(p.join("src/file"), "changed").unwrap();
    fs::write(p.join("src/new"), "later").unwrap();
    fs::write(p.join("src-sibling"), "untouched").unwrap();
    let review = |scope| f.json(&["restore", "origin", "--path", scope, "-n"]);
    let confirm = |scope, plan: &Value| {
        f.run(&[
            "restore",
            "origin",
            "--path",
            scope,
            "--confirm",
            plan["plan_id"].as_str().unwrap(),
        ])
    };
    for path in ["", ".", "../src", "/src", ".git", ".git/index", "absent"] {
        f.bad(&["restore", "origin", "--path", path, "-n"]);
    }
    let file = review("src/file");
    assert_eq!(file["changes"]["modified"], serde_json::json!(["src/file"]));
    assert!(!confirm("src", &file).status.success());
    fs::write(p.join("hello"), "new outside edit").unwrap();
    assert!(!confirm("src/file", &file).status.success());
    assert!(confirm("src/file", &review("src/file")).status.success());
    assert_eq!(read(&p.join("src/file")), "original");
    assert_eq!(read(&p.join("src/new")), "later");
    let dir = review("src");
    assert_eq!(dir["changes"]["removed"], serde_json::json!(["src/new"]));
    assert!(confirm("src", &dir).status.success());
    assert!(!p.join("src/new").exists());
    assert_eq!(read(&p.join("hello")), "new outside edit");
    assert_eq!(read(&p.join("src-sibling")), "untouched");
    assert_eq!(read(&p.join(".git/index")), "private index");
    let receipts = f.json(&["checkpoint", "receipts"]);
    let receipt = receipts[0]["id"].as_str().unwrap();
    let undo = f.json(&["restore", "--undo", receipt, "-n"]);
    assert_eq!(undo["source"], "selected:origin:src");
    assert_eq!(undo["changes"]["added"], serde_json::json!(["src/new"]));
    assert_eq!(
        undo["changes"]["before_sha256"],
        receipts[0]["after_sha256"]
    );
    assert_eq!(
        undo["changes"]["after_sha256"],
        receipts[0]["before_sha256"]
    );
    assert!(!p.join("src/new").exists());
    f.ok(&[
        "restore",
        "--undo",
        receipt,
        "--confirm",
        undo["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&p.join("src/new")), "later");
    fs::hard_link(p.join("src/file"), p.join("alias")).unwrap();
    f.bad(&["restore", "origin", "--path", "src", "-n"]);
}

#[test]
fn restore_reviews_follow_rolling_history_and_storage_policy() {
    let f = Fixture::new();
    let defaults = f.root.join("defaults.toml");
    fs::write(
        &defaults,
        "[checkpoints]\nretain=2\nbefore_write=['restore']\n",
    )
    .unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let ws = f.enroll();
    let first = f.ok(&["checkpoint"]);
    assert!(f.json(&["restore", &first, "-n"])["before_save"].is_null());
    let file = ws.join("project/hello");
    fs::write(&file, "keep this").unwrap();
    let restore = || f.json(&["restore", "origin", "-n"]);
    let stale = restore();
    assert_eq!(stale["before_save"]["expiring"], serde_json::json!([]));
    let second = f.ok(&["checkpoint"]);
    f.bad(&[
        "restore",
        "origin",
        "--confirm",
        stale["plan_id"].as_str().unwrap(),
    ]);
    let path = f.json(&["restore", "origin", "--path", "hello", "-n"]);
    assert_eq!(path["before_save"]["expiring"][0], first);
    let budget = f.json(&["checkpoint", "budget", "1MiB", "-n"]);
    f.ok(&[
        "checkpoint",
        "budget",
        "1MiB",
        "--confirm",
        budget["plan_id"].as_str().unwrap(),
    ]);
    f.bad(&[
        "restore",
        "origin",
        "--path",
        "hello",
        "--confirm",
        path["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&file), "keep this");
    let plan = restore();
    assert_eq!(plan["before_save"]["byte_budget"], 1048576);
    f.ok(&[
        "restore",
        "origin",
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    let receipts = f.json(&["checkpoint", "receipts"]);
    let receipt = receipts[0]["id"].as_str().unwrap();
    let undo = || f.json(&["restore", "--undo", receipt, "-n"]);
    let old = undo();
    assert_eq!(old["before_save"]["expiring"][0], second);
    let pin = f.json(&["checkpoint", "pin", &second, "-n"]);
    f.ok(&[
        "checkpoint",
        "pin",
        &second,
        "--confirm",
        pin["plan_id"].as_str().unwrap(),
    ]);
    f.bad(&[
        "restore",
        "--undo",
        receipt,
        "--confirm",
        old["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&file), "original");
    let fresh = undo();
    assert_eq!(fresh["before_save"]["expiring"], serde_json::json!([]));
    f.ok(&[
        "restore",
        "--undo",
        receipt,
        "--confirm",
        fresh["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&file), "keep this");
    f.ok(&["checkpoint", "verify", &second]);
}

#[test]
fn single_slot_restore_keeps_the_preimage_without_pinning_the_source() {
    for partial in [false, true] {
        let f = Fixture::new();
        let defaults = f.root.join("defaults.toml");
        fs::write(
            &defaults,
            "[checkpoints]\nallow_pinning=false\nretain=1\nbefore_write=['restore']\n",
        )
        .unwrap();
        fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
        let ws = f.enroll();
        let file = ws.join("project/hello");
        fs::write(&file, "selected").unwrap();
        let selected = f.ok(&["checkpoint"]);
        fs::write(&file, "newest").unwrap();
        fs::write(ws.join("project/sibling"), "later").unwrap();
        let mut restore = vec!["restore", &selected];
        if partial {
            restore.extend(["--path", "hello"]);
        }
        let plan = f.json(&[&restore[..], &["-n"]].concat());
        f.ok(&[
            &restore[..],
            &["--confirm", plan["plan_id"].as_str().unwrap()],
        ]
        .concat());
        assert_eq!(read(&file), "selected");
        assert_eq!(ws.join("project/sibling").exists(), partial);
        let history = f.json(&["checkpoint", "list"]);
        assert_eq!(history.as_array().unwrap().len(), 2);
        assert_eq!(history[0]["cause"], "restore");
        assert_eq!(history[0]["tree_sha256"], plan["changes"]["before_sha256"]);
        assert_eq!(history[0]["pinned"], false);
        f.bad(&["checkpoint", "verify", &selected]);
        let receipts = f.json(&["checkpoint", "receipts"]);
        let id = receipts[0]["id"].as_str().unwrap();
        let undo = f.json(&["restore", "--undo", id, "-n"]);
        f.ok(&[
            "restore",
            "--undo",
            id,
            "--confirm",
            undo["plan_id"].as_str().unwrap(),
        ]);
        assert_eq!(read(&file), "newest");
        assert_eq!(read(&ws.join("project/sibling")), "later");
        assert_eq!(
            f.json(&["checkpoint", "list"])[0]["tree_sha256"],
            plan["changes"]["after_sha256"]
        );
    }
}

#[test]
fn manual_restore_binds_approval_to_reviewed_tree() {
    let f = Fixture::new();
    let ws = f.enroll();
    let file = ws.join("project/hello");
    let points = f.json(&["checkpoint", "list"]);
    let first = points[0]["id"].as_str().unwrap();
    assert_eq!(points[0]["protected"], true);
    fs::write(&file, "first change").unwrap();
    f.ok(&["checkpoint", "--label", "first change"]);
    let plan = f.json(&["restore", first, "-n"]);
    assert_eq!(read(&file), "first change");
    fs::write(&file, "second change").unwrap();
    f.bad(&[
        "restore",
        first,
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&file), "second change");
    let plan = f.json(&["restore", first, "-n"]);
    f.ok(&[
        "restore",
        first,
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&file), "original");
    assert_eq!(read(&f.src.join("hello")), "original");
    let receipts = f.json(&["checkpoint", "receipts"]);
    let receipt = receipts[0]["id"].as_str().unwrap();
    let plan = f.json(&["restore", "--undo", receipt, "-n"]);
    f.ok(&[
        "restore",
        "--undo",
        receipt,
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&file), "second change");
    assert_eq!(read(&f.src.join("hello")), "original");
}
#[test]
fn lost_apply_receipt_never_replays_or_promotes_unreviewed_edits() {
    for changed in [false, true] {
        lost_receipt(changed);
    }
}

fn lost_receipt(changed: bool) {
    let f = Fixture::new();
    let ws = f.enroll();
    let host = f.src.join("hello");
    let draft = ws.join("project/hello");
    fs::write(&draft, "approved").unwrap();
    let history = f.json(&["checkpoint", "list"]);
    let plan = f.json(&["apply", "--path", "hello", "-n", "--json"]);
    let id = plan["plan_id"].as_str().unwrap();
    let apply = ["apply", "--confirm", id, "--json"];
    let receipts = ["exchange", "receipts"];
    let inspect = ["exchange", "receipts", id];
    assert_eq!(f.json(&receipts), serde_json::json!([]));
    f.bad(&inspect);
    assert_eq!(read(&host), "original");
    // Fail delivery of the receipt after the transfer has durably committed.
    let failed = Command::new(env!("CARGO_BIN_EXE_bay"))
        .env_clear()
        .env("BAY_HOME", &f.root)
        .current_dir(&f.src)
        .args(apply)
        .stdout(fs::File::options().write(true).open("/dev/full").unwrap())
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert_eq!(read(&host), "approved");
    assert_eq!(f.json(&["checkpoint", "list"]), history);
    // Both sides now agree, but on bytes the original plan never reviewed.
    if changed {
        for path in [&host, &draft] {
            fs::write(path, "newer").unwrap();
        }
    }
    let record = f.json(&inspect);
    assert_eq!(record["id"], id);
    assert_eq!(record["pending"], false);
    assert_eq!(record["direction"], "apply");
    assert_eq!(record["writes"], 1);
    assert!(!record.to_string().contains("hello"));
    assert_eq!(f.json(&receipts)[0], record);
    assert_eq!(f.json(&["checkpoint", "list"]), history);
    let replay = f.json(&apply);
    assert_eq!(replay["receipt"], id);
    assert_eq!(replay["already_committed"], true);
    assert_eq!(f.json(&["checkpoint", "list"]), history);
    if changed {
        assert_eq!(read(&host), "newer");
        f.bad(&["undo", id, "-n"]);
        return;
    }
    let undo = f.json(&["undo", id, "-n", "--json"]);
    f.ok(&["undo", "--confirm", undo["plan_id"].as_str().unwrap()]);
    assert_eq!(read(&host), "original");
    assert_eq!(read(&draft), "approved");
    let records = f.json(&receipts);
    assert_eq!(records[0]["undo_of"], id);
    assert_eq!(records[1]["reversed_by"], records[0]["id"]);
    f.bad(&["exchange", "receipts", "--confirm", id]);
    let disable = f.json(&["exchange", "disable", "-n"]);
    f.ok(&[
        "exchange",
        "disable",
        "--confirm",
        disable["plan_id"].as_str().unwrap(),
    ]);
    fs::remove_file(&host).unwrap();
    assert_eq!(f.json(&receipts), records);
    f.bad(&["apply", "-n"]);
    assert!(!host.exists());
    let file = ws.join(format!("reconcile/plan-{id}.json"));
    fs::write(file, "{}").unwrap();
    f.bad(&inspect);
    f.bad(&receipts);
    f.ok(&["checkpoint", "verify", "origin"]);
}

#[test]
fn saved_apply_stages_before_rotation_and_never_rewinds_the_draft() {
    let f = Fixture::new();
    let ws = f.enroll();
    let settings = ws.join("bay.toml");
    let mut text = read(&settings);
    text.push_str("\n[checkpoints]\nretain=1\nbefore_write=['apply']\n");
    fs::write(settings, text).unwrap();
    let review = f.ok(&["config", "refresh", "-n"]);
    f.ok(&[
        "config",
        "refresh",
        "--confirm",
        review.split_once("Review ID: ").unwrap().1,
    ]);
    let file = ws.join("project/hello");
    let host = f.src.join("hello");
    fs::write(&file, "saved").unwrap();
    let id = f.ok(&["checkpoint"]);
    fs::write(&file, "newer").unwrap();
    let plan = f.json(&["apply", "--from", &id, "--path", "hello", "-n", "--json"]);
    assert_eq!(plan["request"]["from"], id);
    assert_eq!(
        plan["checkpoint_sha256"],
        f.json(&["checkpoint", "list"])[0]["manifest_sha256"]
    );
    assert_eq!(read(&host), "original");
    let receipt = plan["plan_id"].as_str().unwrap();
    let apply = ["apply", "--confirm", receipt, "--json"];
    assert_eq!(f.json(&apply)["already_committed"], false);
    assert_eq!(read(&host), "saved");
    assert_eq!(read(&file), "newer");
    let history = f.json(&["checkpoint", "list"]);
    assert_eq!(history[0]["cause"], "apply");
    assert_eq!(history[1]["id"], "origin");
    assert_eq!(history[1]["protected"], true);
    let current = history[0]["id"].as_str().unwrap();
    assert_eq!(
        f.json(&["checkpoint", "diff", current])["modified"],
        serde_json::json!([])
    );
    f.bad(&["checkpoint", "verify", &id]);
    assert_eq!(f.json(&apply)["already_committed"], true);
    let undo = f.json(&["undo", receipt, "-n", "--json"]);
    f.ok(&["undo", "--confirm", undo["plan_id"].as_str().unwrap()]);
    assert_eq!(read(&host), "original");
    assert_eq!(read(&file), "newer");
}

#[test]
fn saved_resolve_binds_host_and_history_even_for_reused_origin() {
    let f = Fixture::new();
    let ws = f.enroll();
    let file = ws.join("project/hello");
    let host = f.src.join("hello");
    fs::write(&host, "host only").unwrap();
    let resolve = [
        "resolve",
        "--direction",
        "apply",
        "--from",
        "origin",
        "--path",
        "hello",
        "--choice",
        "source",
        "-n",
        "--json",
    ];
    let plan = f.json(&resolve);
    let confirm = ["apply", "--confirm", plan["plan_id"].as_str().unwrap()];
    let reset = f.ok(&["checkpoint", "reset", "-n"]);
    f.ok(&[
        "checkpoint",
        "reset",
        "--confirm",
        reset.split_once("Review ID: ").unwrap().1,
    ]);
    f.bad(&confirm);
    assert_eq!(read(&host), "host only");
    let fresh = f.json(&resolve);
    fs::write(&host, "changed during review").unwrap();
    f.bad(&["apply", "--confirm", fresh["plan_id"].as_str().unwrap()]);
    fs::write(&file, "private").unwrap();
    let approved = f.json(&resolve);
    f.ok(&["apply", "--confirm", approved["plan_id"].as_str().unwrap()]);
    assert_eq!(read(&host), "original");
    assert_eq!(read(&file), "private");
    f.bad(&["absorb", "--from", "origin", "-n"]);
    f.bad(&["resolve", "--direction", "absorb", "--from", "origin", "-n"]);
    f.bad(&["apply", "--from", "missing", "-n"]);
    f.bad(&["apply", "--from", "origin", "--path", ".git/config", "-n"]);
}

#[test]
fn apply_releases_host_lock_for_full_comparison() {
    let f = Fixture::new();
    let ws = f.enroll();
    fs::write(ws.join("project/hello"), "draft").unwrap();
    let plan = f.json(&["apply", "--path", "hello", "--dry-run", "--json"]);
    assert_eq!(read(&f.src.join("hello")), "original");
    f.ok(&["apply", "--confirm", plan["plan_id"].as_str().unwrap()]);
    assert_eq!(read(&f.src.join("hello")), "draft");
}
fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn encrypted_conversation_is_separate_from_files_and_never_replaces_the_selection() {
    // Key custody rejects aliased filesystems, including some home-backed TMPDIRs.
    let f = Fixture::in_dir(tempfile::tempdir_in("/tmp").unwrap());
    let root = f._dir.path();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    let exe = root.join("program");
    fs::copy("/usr/bin/true", &exe).unwrap();
    let uuid = f.ok(&[
        "enroll",
        "demo",
        "--from",
        ".",
        "--quiesced",
        "--allow-exchange",
        "--entry",
        "pi",
        "--pi-binary",
        exe.to_str().unwrap(),
        "--yes",
    ]);
    let ws = f.root.join("workspaces").join(uuid);
    let history = ws.join("home/.pi/agent/sessions");
    fs::create_dir_all(&history).unwrap();
    let selected = "00000000-0000-4000-8000-000000000001";
    let other = "00000000-0000-4000-8000-000000000002";
    let transcript = |id: &str, text: &str| {
        let path = history.join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl"));
        let header = serde_json::json!({"type":"session","id":id,"version":3,"cwd":"/work/repo","timestamp":"2026-01-01T00:00:00.000Z"});
        let msg = serde_json::json!({"type":"message","id":"a","parentId":null,"message":{"role":"user","content":text}});
        fs::write(&path, format!("{header}\n{msg}\n")).unwrap();
        path
    };
    let first = transcript(selected, "private-text-canary");
    transcript(other, "other-text-canary");
    let key = root.join("key");
    let wrong = root.join("wrong");
    let key = key.to_str().unwrap();
    let wrong = wrong.to_str().unwrap();
    f.ok(&["keygen", key]);
    f.ok(&["keygen", wrong]);
    let save = ["checkpoint", "create", "--include-session", "--key", key];
    f.bad(&save);
    let all = ["checkpoint", "verify", "--all", "--key", key];
    f.bad(&all);
    f.ok(&["entry", "select", selected]);
    f.bad(&[&save[..], &["--scope", "host", "--quiesced"]].concat());
    f.bad(&[&save[..], &["--scope", "paired"]].concat());
    let preview = f.json(&save);
    assert_eq!(preview["session"]["id"], selected);
    assert!(!preview.to_string().contains("canary"));
    let confirm = [
        &save[..],
        &["--confirm", preview["plan_id"].as_str().unwrap()],
    ]
    .concat();
    transcript(selected, "private-updated");
    f.bad(&confirm);
    assert_eq!(f.json(&["checkpoint", "list"]).as_array().unwrap().len(), 1);
    let pair = [&save[..], &["--scope", "paired", "--quiesced"]].concat();
    let plan = f.json(&pair);
    let point = f.ok(&[&pair[..], &["--confirm", plan["plan_id"].as_str().unwrap()]].concat());
    let list = f.json(&["checkpoint", "list"]);
    assert_eq!(list[0]["session"], true);
    assert_eq!(list[0]["coverage"], "paired");
    assert!(!list.to_string().contains(selected));
    let data = bay_history::session_bytes(&ws, &point).unwrap();
    assert!(!String::from_utf8_lossy(&data).contains("private-updated"));
    let verify = ["checkpoint", "verify", &point, "--key", key];
    let report = f.json(&all);
    assert_eq!(
        report,
        serde_json::json!({
            "workspace":list[0]["workspace"], "source":list[0]["workspace"],
            "verified_points":2, "verified_sessions":1
        })
    );
    assert_eq!(f.json(&verify)["verified_points"], 1);
    for invalid in [
        [&all[..], &["--include-session", "--managed-key", wrong]].concat(),
        vec!["checkpoint", "verify", "origin", "--key", key],
        vec!["checkpoint", "verify", "--key", key],
        vec!["checkpoint", "verify", "--all", "--key", wrong],
        [&verify[..], &["--all"]].concat(),
        [&verify[..], &["--ancestry"]].concat(),
        [&verify[..], &["--adapter", "omp", "--cwd", "project:/"]].concat(),
        [&verify[..], &["--adapter", "pi", "--cwd", "project:/other"]].concat(),
    ] {
        let result = f.run(&invalid);
        assert!(!result.status.success() && result.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&result.stderr).contains("private-updated"));
    }
    assert_eq!(fs::read_dir(&history).unwrap().count(), 2);
    assert_eq!(f.json(&["checkpoint", "list"]), list);
    assert_eq!(f.json(&["entry", "status"])["pi"], selected);
    let hello = ws.join("project/hello");
    fs::write(&hello, "newer draft").unwrap();
    transcript(selected, "newer conversation");
    let restore = ["restore", &point, "--session-only", "--key", key];
    f.bad(&["restore", &point, "--session-only", "--key", wrong]);
    f.bad(&["restore", "origin", "--session-only", "--key", key]);
    let plan = f.json(&restore);
    let args = [
        &restore[..],
        &["--confirm", plan["plan_id"].as_str().unwrap()],
    ]
    .concat();
    let imported = f.json(&args);
    assert_eq!(imported["selected"], selected);
    assert_eq!(imported["imported"], plan["new_id"]);
    f.bad(&args);
    assert_eq!(read(&hello), "newer draft");
    assert!(read(&first).contains("newer conversation"));
    let recovered = imported["imported"].as_str().unwrap();
    let duplicate = f.run(&[&restore[..], &["-n"]].concat());
    assert!(!duplicate.status.success() && duplicate.stdout.is_empty());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains(recovered));
    let advice = String::from_utf8(duplicate.stderr).unwrap();
    let inspect = advice
        .lines()
        .find_map(|line| line.strip_prefix("Inspect: bay "))
        .unwrap();
    let report = f.json(&inspect.split_whitespace().collect::<Vec<_>>());
    assert_eq!(report["id"], recovered);
    assert_eq!(report["saved"], false);
    assert!(!report.to_string().contains("private-updated"));
    assert_eq!(f.json(&["entry", "status"])["pi"], selected);
    let raw = read(
        &fs::read_dir(&history)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.to_string_lossy().contains(recovered))
            .unwrap(),
    );
    assert!(raw.contains("private-updated") && !raw.contains("other-text-canary"));
    f.ok(&["entry", "select", recovered]);
    let both = ["restore", &point, "--include-session", "--key", key];
    let plan = f.json(&both);
    fs::write(&hello, "changed again").unwrap();
    f.bad(&[&both[..], &["--confirm", plan["plan_id"].as_str().unwrap()]].concat());
    assert_eq!(fs::read_dir(&history).unwrap().count(), 3);
    let plan = f.json(&both);
    let restored = f.json(&[&both[..], &["--confirm", plan["plan_id"].as_str().unwrap()]].concat());
    assert_eq!(restored["files_restored"], true);
    assert_eq!(read(&hello), "original");
    assert_eq!(f.json(&["entry", "status"])["pi"], recovered);
    assert_eq!(fs::read_dir(&history).unwrap().count(), 4);
    let receipts = f.json(&["checkpoint", "receipts"]);
    let plan = f.json(&both);
    let same = f.json(&[&both[..], &["--confirm", plan["plan_id"].as_str().unwrap()]].concat());
    assert_eq!(same["files_restored"], false);
    assert_eq!(same["selected"], recovered);
    assert_eq!(same["imported"], plan["new_id"]);
    assert_eq!(fs::read_dir(&history).unwrap().count(), 5);
    assert_eq!(f.json(&["checkpoint", "receipts"]), receipts);
    let receipt = receipts[0]["id"].as_str().unwrap().to_owned();
    let undo = ["restore", "--undo", &receipt];
    let plan = f.json(&undo);
    f.ok(&[&undo[..], &["--confirm", plan["plan_id"].as_str().unwrap()]].concat());
    assert_eq!(read(&hello), "changed again");
    f.ok(&["export", "--key", wrong, "--out", "../archive"]);
    let fork = ["fork", "offline", "--key", wrong, "../archive"];
    let approval = f.json(&fork);
    let new_ws = f.ok(&[
        &fork[..],
        &["--confirm", approval["plan_id"].as_str().unwrap()],
    ]
    .concat());
    let ancestor = [&restore[..], &["--ancestry", "--id", &new_ws]].concat();
    let inherited = f.json(&[&all[..], &["--ancestry", "--id", &new_ws]].concat());
    assert_eq!(inherited["workspace"], new_ws);
    assert_eq!(inherited["source"], list[0]["workspace"]);
    assert_eq!(inherited["verified_sessions"], 1);
    f.bad(&[&all[..], &["--id", &new_ws]].concat());
    let prior = f.json(&ancestor);
    assert_eq!(prior["source"], list[0]["workspace"]);
    assert_eq!(prior["workspace"], new_ws);
    f.bad(&[&both[..], &["--ancestry", "--id", &new_ws]].concat());
    let done = f.json(
        &[
            &ancestor[..],
            &["--confirm", prior["plan_id"].as_str().unwrap()],
        ]
        .concat(),
    );
    assert_eq!(done["imported"], prior["new_id"]);
    let fork_status = f.json(&["entry", "status", "--id", &new_ws]);
    assert_eq!(fork_status["entry"]["kind"], "shell");
    assert!(fork_status["pi"].is_null());
    let next = f.json(&save);
    fs::copy(wrong, key).unwrap();
    f.bad(&[&save[..], &["--confirm", next["plan_id"].as_str().unwrap()]].concat());
    f.bad(&restore);
    let plain = f.json(&["restore", &point, "-n"]);
    f.ok(&[
        "restore",
        &point,
        "--confirm",
        plain["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&hello), "original");
    assert_eq!(fs::read_dir(&history).unwrap().count(), 5);

    let reset = [
        "checkpoint",
        "reset",
        "--include-session",
        "--key",
        key,
        "--quiesced",
    ];
    f.bad(&reset[..5]);
    let before = f.json(&reset);
    assert_eq!(before["scope"], "paired");
    assert!(!before["reset"]["points"].as_array().unwrap().is_empty());
    f.bad(
        &[
            &pair[..],
            &["--confirm", before["plan_id"].as_str().unwrap()],
        ]
        .concat(),
    );
    fs::write(&hello, "new beginning").unwrap();
    f.bad(
        &[
            &reset[..],
            &["--confirm", before["plan_id"].as_str().unwrap()],
        ]
        .concat(),
    );
    let latest = f.json(&reset);
    let approve = [
        &reset[..],
        &["--confirm", latest["plan_id"].as_str().unwrap()],
    ]
    .concat();
    assert_eq!(f.ok(&approve), "origin");
    f.bad(&approve);
    let points = f.json(&["checkpoint", "list"]);
    assert_eq!(points.as_array().unwrap().len(), 1);
    assert_eq!(points[0]["protected"], true);
    assert_eq!(points[0]["session"], true);
    assert_eq!(read(&hello), "new beginning");
    let recover = ["restore", "origin", "--session-only", "--key", key];
    let review = f.json(&recover);
    f.ok(&[
        &recover[..],
        &["--confirm", review["plan_id"].as_str().unwrap()],
    ]
    .concat());
    assert_eq!(fs::read_dir(&history).unwrap().count(), 6);
    assert_eq!(f.json(&["entry", "status"])["pi"], recovered);

    let another_key = root.join("next-key");
    let another_key = another_key.to_str().unwrap();
    f.ok(&["keygen", another_key]);
    let additional = [
        "checkpoint",
        "create",
        "--include-session",
        "--key",
        another_key,
    ];
    let approval = f.json(&additional);
    let second = f.ok(&[
        &additional[..],
        &["--confirm", approval["plan_id"].as_str().unwrap()],
    ]
    .concat());
    let mixed = f.run(&all);
    assert!(!mixed.status.success() && mixed.stdout.is_empty());
    f.ok(&["checkpoint", "verify", "origin", "--key", key]);
    f.ok(&["checkpoint", "verify", &second, "--key", another_key]);
    f.ok(&["checkpoint", "verify", "--all"]);

    // Save a new archive after retiring the Pi entry. Neither the source
    // nor the fork can infer the old adapter from their current lock.
    let settings = ws.join("bay.toml");
    let mut prefs = read(&settings).parse::<toml::Table>().unwrap();
    prefs.insert(
        "entry".into(),
        toml::Value::Table("kind='shell'".parse().unwrap()),
    );
    fs::write(settings, toml::to_string(&prefs).unwrap()).unwrap();
    let refresh = f.ok(&["config", "refresh", "-n"]);
    let approval = refresh
        .split_once("Review ID: ")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    f.ok(&["config", "refresh", "--confirm", approval]);
    f.bad(&recover);
    for hints in [
        &["--adapter", "pi"][..],
        &["--cwd", "project:/"],
        &["--adapter", "omp", "--cwd", "project:/"],
        &["--adapter", "pi", "--cwd", "project:/other"],
        &["--adapter", "pi", "--cwd", "project:/../other"],
    ] {
        f.bad(&[&recover[..], hints].concat());
    }
    let old_point = ["checkpoint", "verify", "origin", "--key", key];
    f.bad(&old_point);
    let hints = ["--adapter", "pi", "--cwd", "project:/"];
    f.ok(&[&old_point[..], &hints].concat());
    let explicit = [&recover[..], &["--adapter", "pi", "--cwd", "project:/"]].concat();
    let review = f.json(&explicit);
    assert_eq!(review["adapter"], "pi");
    assert_eq!(review["cwd"], "/work/repo");
    assert_eq!(fs::read_dir(&history).unwrap().count(), 6);
    f.ok(&["export", "--key", wrong, "--out", "../retired.bay"]);
    let fork = ["fork", "retired", "--key", wrong, "../retired.bay"];
    let approval = f.json(&fork);
    let new_id = f.ok(&[
        &fork[..],
        &["--confirm", approval["plan_id"].as_str().unwrap()],
    ]
    .concat());
    let ancestry = ["--ancestry", "--id", &new_id];
    f.bad(&[&recover[..], &ancestry].concat());
    let args = [&explicit[..], &ancestry].concat();
    f.ok(&[&old_point[..], &hints, &ancestry].concat());
    let review = f.json(&args);
    let imported = f.json(
        &[
            &args[..],
            &["--confirm", review["plan_id"].as_str().unwrap()],
        ]
        .concat(),
    );
    assert_eq!(imported["imported"], review["new_id"]);
    let status = f.json(&["entry", "status", "--id", &new_id]);
    assert_eq!(status["entry"]["kind"], "shell");
    assert!(status["pi"].is_null());
}

#[test]
fn browse_checkpoint_is_escaped_bounded_and_never_reads_the_current_project() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let ws = f.enroll();
    let dir = ws.join("project");
    fs::create_dir(dir.join(".git")).unwrap();
    for (file, bytes) in [
        ("name\nsplit", &b"private\x1b[2J\n"[..]),
        (".git/config", b"git"),
        ("binary", b"a\0b"),
        ("invalid", b"\xff"),
        ("linked", b"old"),
    ] {
        fs::write(dir.join(file), bytes).unwrap();
    }
    fs::write(dir.join("limit"), vec![b'x'; 65536]).unwrap();
    fs::write(dir.join("oversize"), vec![b'x'; 65537]).unwrap();
    fs::hard_link(dir.join("linked"), dir.join("alias")).unwrap();
    symlink("hello", dir.join("link")).unwrap();
    let id = f.ok(&["checkpoint"]);
    fs::write(dir.join("name\nsplit"), "newer").unwrap();
    let args = ["checkpoint", "browse", &id];
    let inventory = f.ok(&args);
    assert!(
        inventory.contains(r"name\nsplit")
            && inventory.contains(".git/config")
            && !inventory.contains("private")
    );
    assert_eq!(
        f.ok(&["checkpoint", "browse", &id, "--text", "name\nsplit"]),
        r"private\u{1b}[2J\n"
    );
    assert_eq!(
        f.ok(&["checkpoint", "browse", &id, "--text", "limit"])
            .len(),
        65536
    );
    for name in [
        "binary",
        "invalid",
        "alias",
        "linked",
        "link",
        "oversize",
        ".git/config",
        "../hello",
        "missing",
        "/hello",
    ] {
        let failure = f.run(&["checkpoint", "browse", &id, "--text", name]);
        assert!(!failure.status.success() && failure.stdout.is_empty());
    }
    f.bad(&["checkpoint", "browse", &id, "--host"]);
    let marker = ws.join("history/capture");
    fs::write(&marker, "pending").unwrap();
    f.bad(&args);
    assert_eq!(read(&marker), "pending");
    assert_eq!(read(&dir.join("name\nsplit")), "newer");
}

#[test]
fn live_history_can_be_extracted_elsewhere_after_directory_loss() {
    let f = Fixture::new();
    let base = f._dir.path();
    for path in [base, &f.src] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let id = f.ok(&[
        "enroll",
        "live",
        "--from",
        ".",
        "--quiesced",
        "--live",
        "--yes",
    ]);
    fs::write(f.src.join("hello"), "last save").unwrap();
    let point = f.ok(&["checkpoint"]);
    let moved = base.join("moved");
    fs::rename(&f.src, &moved).unwrap();
    fs::create_dir(&f.src).unwrap();
    fs::set_permissions(&f.src, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(f.src.join("hello"), "unrelated").unwrap();
    let extract = |out: &Path| {
        f.run(&[
            "checkpoint",
            "extract",
            &point,
            "--out",
            out.to_str().unwrap(),
            "--id",
            &id,
        ])
    };
    let nested = moved.join("sub");
    fs::create_dir(&nested).unwrap();
    fs::set_permissions(&nested, fs::Permissions::from_mode(0o700)).unwrap();
    for parent in [&moved, &nested, &f.src, &f.root] {
        let out = parent.join("forbidden");
        assert!(!extract(&out).status.success());
        assert!(!out.exists());
    }
    f.bad(&["checkpoint", "--id", &id]);
    f.bad(&["restore", "origin", "--id", &id, "-n"]);
    assert_eq!(read(&f.src.join("hello")), "unrelated");
    assert_eq!(read(&moved.join("hello")), "last save");
    let review = base.join("review");
    fs::remove_dir_all(&moved).unwrap();
    assert_eq!(f.json(&["checkpoint", "list", "--id", &id])[0]["id"], point);
    assert_eq!(
        f.json(&["checkpoint", "verify", "--all", "--id", &id])["verified_points"],
        2
    );
    assert!(extract(&review).status.success());
    assert!(!extract(&review).status.success());
    assert_eq!(read(&review.join("hello")), "last save");
    assert_eq!(read(&f.src.join("hello")), "unrelated");
}

#[test]
fn saved_changes_do_not_need_the_live_original_or_run_cleanup() {
    let mut f = Fixture::new();
    for path in [f._dir.path(), &f.src] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let id = f.ok(&[
        "enroll",
        "live",
        "--from",
        ".",
        "--quiesced",
        "--live",
        "--yes",
    ]);
    fs::write(f.src.join("hello"), "more work").unwrap();
    let point = f.ok(&["checkpoint"]);
    let away = f._dir.path().join("away");
    fs::rename(&f.src, &away).unwrap();
    f.src = away;
    let delta = ["checkpoint", "diff", &point, "--parent", "--id", &id];
    let pair = ["checkpoint", "diff", "origin", &point, "--id", &id];
    assert_eq!(f.json(&delta)["modified"], serde_json::json!(["hello"]));
    assert_eq!(f.json(&pair)["modified"], serde_json::json!(["hello"]));
    let marker = f.root.join("workspaces").join(&id).join("history/capture");
    fs::write(&marker, "pending").unwrap();
    for args in [delta, pair] {
        f.bad(&args);
        assert_eq!(read(&marker), "pending");
    }
}

#[test]
fn saved_changes_never_skip_a_host_only_or_expired_parent() {
    let f = Fixture::new();
    let ws = f.enroll();
    let host = ["checkpoint", "create", "--scope", "host", "--quiesced"];
    let review = f.json(&[&host[..], &["-n"]].concat());
    let only = f.ok(&[
        &host[..],
        &["--confirm", review["plan_id"].as_str().unwrap()],
    ]
    .concat());
    let save = || f.ok(&["checkpoint"]);
    let child = save();
    for id in [&only, &child] {
        f.bad(&["checkpoint", "diff", id, "--parent"]);
    }
    let next = save();
    assert_eq!(
        f.json(&["checkpoint", "diff", &next, "--parent"])["parent"],
        child
    );
    save();
    save();
    let inventory = f.json(&["checkpoint", "list"]);
    assert!(
        inventory
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == next)
    );
    let result = f.run(&["checkpoint", "diff", &next, "--parent"]);
    assert!(
        !result.status.success() && String::from_utf8_lossy(&result.stderr).contains("expired")
    );
    assert!(ws.join("project/hello").is_file());
}

#[test]
fn paired_capture_keeps_divergent_trees_without_moving_protection() {
    let f = Fixture::new();
    let ws = f.enroll();
    let host = f.src.join("hello");
    let draft = ws.join("project/hello");
    let args = [
        "checkpoint",
        "create",
        "--scope",
        "paired",
        "--quiesced",
        "--name",
        "before review",
    ];
    f.bad(&args[..4]);
    let preview = || f.json(&[&args[..], &["-n"]].concat());
    let confirm =
        |p: &Value| f.run(&[&args[..], &["--confirm", p["plan_id"].as_str().unwrap()]].concat());
    let first = preview();
    fs::write(&host, "host only").unwrap();
    assert!(!confirm(&first).status.success());
    let second = preview();
    fs::write(&draft, "draft only").unwrap();
    assert!(!confirm(&second).status.success());
    let third = preview();
    let keep = f.ok(&["checkpoint", "--label", "keep"]);
    assert!(!confirm(&third).status.success());
    let pin = f.json(&["checkpoint", "pin", &keep, "-n"]);
    f.ok(&[
        "checkpoint",
        "pin",
        &keep,
        "--confirm",
        pin["plan_id"].as_str().unwrap(),
    ]);
    fs::write(f.src.join("host-only"), "host").unwrap();
    fs::write(ws.join("project/draft-only"), "draft").unwrap();
    let final_review = preview();
    let result = confirm(&final_review);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!confirm(&final_review).status.success());
    let saved = String::from_utf8(result.stdout).unwrap();
    let id = saved.trim();
    let points = f.json(&["checkpoint", "list"]);
    assert_eq!(points[0]["id"], id);
    assert_eq!(points[0]["coverage"], "paired");
    assert_eq!(points[0]["label"], "before review");
    assert_eq!(points[0]["protected"], false);
    assert_eq!(points[1]["pinned"], true);
    assert_eq!(points[2]["protected"], true);
    assert_eq!(points[2]["id"], "origin");
    assert_eq!(read(&host), "host only");
    assert_eq!(read(&draft), "draft only");
    let pair = f.json(&["checkpoint", "diff", id, "--paired"]);
    assert_eq!(pair["before_sha256"], points[0]["host_sha256"]);
    assert_eq!(pair["after_sha256"], points[0]["tree_sha256"]);
    assert_eq!(pair["added"], serde_json::json!(["draft-only"]));
    assert_eq!(pair["removed"], serde_json::json!(["host-only"]));
    fs::write(&draft, "not saved").unwrap();
    fs::write(&host, "also newer").unwrap();
    assert_eq!(f.json(&["checkpoint", "diff", id, "--paired"]), pair);
    assert_eq!(
        f.ok(&["checkpoint", "browse", id, "--text", "hello"]),
        "draft only"
    );
    assert_eq!(
        f.ok(&["checkpoint", "browse", id, "--host", "--text", "hello"]),
        "host only"
    );
    assert!(
        !f.ok(&["checkpoint", "browse", id, "--host"])
            .contains("draft-only")
    );
    let host_diff = f.json(&["checkpoint", "diff", "origin", id, "--host"]);
    assert_eq!(host_diff["added"], serde_json::json!(["host-only"]));
    let draft_diff = f.json(&["checkpoint", "diff", id, &keep]);
    assert_eq!(draft_diff["removed"], serde_json::json!(["draft-only"]));
    let delta = f.json(&["checkpoint", "diff", id, "--parent"]);
    assert_eq!(delta["parent"], keep);
    assert_eq!(delta["checkpoint"], id);
    assert_eq!(delta["added"], draft_diff["removed"]);
    assert_eq!(delta["before_sha256"], points[1]["tree_sha256"]);
    assert_eq!(delta["after_sha256"], points[0]["tree_sha256"]);
    assert_eq!(delta["manifest_sha256"], points[0]["manifest_sha256"]);
    f.bad(&["checkpoint", "diff", "origin", "--parent"]);
    f.bad(&["checkpoint", "diff", id, "--parent", "--host"]);
    f.bad(&["checkpoint", "diff", &keep, "--paired"]);
    f.bad(&["checkpoint", "diff", id, &keep, "--host"]);
    let review_dir = f._dir.path().join("review");
    fs::create_dir(&review_dir).unwrap();
    fs::set_permissions(&review_dir, fs::Permissions::from_mode(0o700)).unwrap();
    for (name, expected) in [("host", "host only"), ("draft", "draft only")] {
        let dest = review_dir.join(name);
        let mut cmd = vec!["checkpoint", "extract", id, "--out", dest.to_str().unwrap()];
        if name == "host" {
            cmd.push("--host");
        }
        f.ok(&cmd);
        assert_eq!(read(&dest.join("hello")), expected);
    }
}

#[test]
fn host_capture_never_substitutes_the_host_for_a_missing_draft() {
    let f = Fixture::new();
    let ws = f.enroll();
    let args = ["checkpoint", "create", "--scope", "host", "--quiesced"];
    let preview = || f.json(&[&args[..], &["-n"]].concat());
    let stale = preview();
    assert!(stale["capture"]["project"].is_null());
    fs::write(f.src.join("hello"), "host snapshot").unwrap();
    f.bad(
        &[
            &args[..],
            &["--confirm", stale["plan_id"].as_str().unwrap()],
        ]
        .concat(),
    );
    let plan = preview();
    let draft = ws.join("project");
    fs::write(draft.join("hello"), "private later").unwrap();
    // A FIFO makes a scan of this Draft fail without depending on socket path limits.
    let pipe = draft.join("private-pipe");
    rustix::fs::mkfifoat(rustix::fs::CWD, &pipe, rustix::fs::Mode::RUSR).unwrap();
    f.bad(&[
        "checkpoint",
        "create",
        "--scope",
        "paired",
        "--quiesced",
        "-n",
    ]);
    let id = f.ok(&[&args[..], &["--confirm", plan["plan_id"].as_str().unwrap()]].concat());
    fs::remove_file(pipe).unwrap();
    let points = f.json(&["checkpoint", "list"]);
    assert_eq!(points[0]["coverage"], "host");
    assert!(points[0]["tree_sha256"].is_null());
    assert_eq!(points[0]["host_sha256"], plan["capture"]["host"]);
    assert_eq!(points[1]["protected"], true);
    f.ok(&["checkpoint", "verify", &id]);
    f.ok(&["checkpoint", "usage"]);
    f.ok(&["checkpoint", "reset", "-n"]);
    f.ok(&["checkpoint", "diff", "origin", &id, "--host"]);
    f.bad(&["checkpoint", "diff", &id, "--paired"]);
    f.bad(&["checkpoint", "diff", &id]);
    f.bad(&["restore", &id, "-n"]);
    f.bad(&["restore", &id, "--path", "hello", "-n"]);
    f.bad(&["apply", "--from", &id, "--path", "hello", "-n"]);
    assert!(bay_history::saved_file(&ws, &id, "hello", 128).is_err());
    let out = f._dir.path().join("extracted");
    fs::set_permissions(f._dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let extract = ["checkpoint", "extract", &id, "--out", out.to_str().unwrap()];
    f.bad(&extract);
    assert!(!out.exists());
    fs::write(f.src.join("hello"), "host later").unwrap();
    f.ok(&[&extract[..], &["--host"]].concat());
    assert_eq!(read(&out.join("hello")), "host snapshot");
    assert_eq!(read(&draft.join("hello")), "private later");
    assert_eq!(read(&f.src.join("hello")), "host later");
    let last = f.ok(&["checkpoint"]);
    let later = preview();
    f.ok(&[
        &args[..],
        &["--confirm", later["plan_id"].as_str().unwrap()],
    ]
    .concat());
    assert_eq!(
        bay_history::save(&ws, "timer", None, Some(3)).unwrap(),
        last
    );
    for _ in 0..3 {
        f.ok(&["checkpoint"]);
    }
    f.bad(&["checkpoint", "verify", &id]);
    f.ok(&["checkpoint", "verify", "origin"]);
}

#[test]
fn paired_capture_requires_an_approved_host_pair() {
    let f = Fixture::new();
    f.ok(&["enroll", "private", "--from", ".", "--quiesced", "--yes"]);
    f.bad(&[
        "checkpoint",
        "create",
        "--scope",
        "host",
        "--quiesced",
        "-n",
    ]);
    f.bad(&[
        "checkpoint",
        "create",
        "--scope",
        "paired",
        "--quiesced",
        "-n",
    ]);
    assert_eq!(f.json(&["checkpoint", "list"]).as_array().unwrap().len(), 1);
}

#[test]
fn extraction_publishes_only_new_review_trees_outside_the_source() {
    let f = Fixture::new();
    let ws = f.enroll();
    fs::write(ws.join("project/hello"), "private").unwrap();
    let saved = f.ok(&["checkpoint", "--label", "work"]);
    let review = f._dir.path().join("review");
    fs::create_dir(&review).unwrap();
    fs::set_permissions(&review, fs::Permissions::from_mode(0o700)).unwrap();
    let out = review.join("files");
    let target = out.to_str().unwrap();
    f.bad(&["checkpoint", "extract", &saved, "--out", target, "--host"]);
    assert!(!out.exists());
    f.ok(&["checkpoint", "extract", &saved, "--out", target]);
    f.bad(&["checkpoint", "extract", "origin", "--out", target]);
    assert_eq!(read(&out.join("hello")), "private");
    let original = review.join("original");
    f.ok(&[
        "checkpoint",
        "extract",
        "origin",
        "--out",
        original.to_str().unwrap(),
        "--host",
    ]);
    assert_eq!(read(&original.join("hello")), "original");
    for dir in [&f.src, &f.root] {
        let dest = dir.join("unsafe");
        f.bad(&[
            "checkpoint",
            "extract",
            "origin",
            "--out",
            dest.to_str().unwrap(),
        ]);
        assert!(!dest.exists());
    }
    assert_eq!(read(&ws.join("project/hello")), "private");
    assert_eq!(read(&f.src.join("hello")), "original");
}

#[test]
fn retained_points_extract_independently_after_restore_and_undo() {
    let f = Fixture::new();
    let ws = f.enroll();
    let file = ws.join("project/hello");
    let mut saved = vec![("origin".to_owned(), "original".to_owned())];
    for version in 1..=6 {
        let text = format!("version {version}");
        fs::write(&file, &text).unwrap();
        let id = f.ok(&["checkpoint"]);
        if version == 1 {
            let review = f.json(&["checkpoint", "pin", &id, "-n"]);
            f.ok(&[
                "checkpoint",
                "pin",
                &id,
                "--confirm",
                review["plan_id"].as_str().unwrap(),
            ]);
        }
        saved.push((id, text));
    }
    let latest = f.json(&["checkpoint", "list"]);
    assert_eq!(latest.as_array().unwrap().len(), 5);
    assert_eq!(latest[3]["id"], saved[1].0);
    assert_eq!(latest[4]["id"], "origin");
    let restore = f.json(&["restore", &saved[1].0, "-n"]);
    f.ok(&[
        "restore",
        &saved[1].0,
        "--confirm",
        restore["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&file), "version 1");
    let receipts = f.json(&["checkpoint", "receipts"]);
    let receipt = receipts[0]["id"].as_str().unwrap();
    let undo = f.json(&["restore", "--undo", receipt, "-n"]);
    f.ok(&[
        "restore",
        "--undo",
        receipt,
        "--confirm",
        undo["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(read(&file), "version 6");
    let review = f._dir.path().join("review");
    fs::create_dir(&review).unwrap();
    fs::set_permissions(&review, fs::Permissions::from_mode(0o700)).unwrap();
    for index in [0, 1, 4, 5, 6] {
        let (id, expected) = &saved[index];
        let dest = review.join(id);
        f.ok(&["checkpoint", "extract", id, "--out", dest.to_str().unwrap()]);
        assert_eq!(read(&dest.join("hello")), *expected);
    }
    assert_eq!(read(&f.src.join("hello")), "original");
}

#[test]
fn malformed_registration_is_not_an_older_registry() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let ws = f.enroll();
    let records = f.root.join("registrations");
    let marker = records.join(ws.file_name().unwrap());
    fs::remove_dir(&marker).unwrap();
    symlink(&ws, &marker).unwrap();
    f.bad(&["list", "--json"]);
    f.bad(&["registry", "backfill", "-n"]);
    fs::remove_file(&marker).unwrap();
    fs::remove_dir(&records).unwrap();
    let absent = f.root.join("unmounted");
    symlink(&absent, &records).unwrap();
    f.bad(&["plan"]);
    f.bad(&["registry", "backfill", "-n"]);
    assert!(!absent.exists());
}

#[test]
fn older_workspace_markers_need_explicit_inventory_bound_approval() {
    let f = Fixture::new();
    let ws = f.enroll();
    let records = f.root.join("registrations");
    let marker = records.join(ws.file_name().unwrap());
    fs::remove_dir(&marker).unwrap();
    fs::remove_dir(&records).unwrap();
    f.ok(&["list", "--json"]);
    f.ok(&["plan"]);
    let preview = || f.json(&["registry", "backfill", "-n"]);
    let plan = preview();
    assert_eq!(plan["missing"][0][1], "demo");
    assert!(!records.exists());
    f.ok(&["rename", "changed"]);
    f.bad(&[
        "registry",
        "backfill",
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]);
    assert!(!records.exists());
    let plan = preview();
    let confirm = [
        "registry",
        "backfill",
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ];
    f.ok(&confirm);
    assert!(marker.is_dir());
    f.bad(&confirm);
    fs::rename(ws, f.root.join("held")).unwrap();
    f.bad(&["plan"]);
    f.bad(&["registry", "backfill", "-n"]);
}

fn enrollment_review(f: &Fixture, args: &[&str]) -> (String, String) {
    let preview = f.run(&[args, &["-n"]].concat());
    let report = String::from_utf8(preview.stderr).unwrap();
    assert!(preview.status.success(), "{report}");
    let token = report
        .lines()
        .find_map(|line| line.strip_prefix("Enrollment review: "))
        .unwrap();
    (token.to_owned(), String::from_utf8(preview.stdout).unwrap())
}

#[test]
fn inventory_includes_ignored_files_without_disclosing_contents_or_control_sequences() {
    let f = Fixture::new();
    fs::create_dir(f.src.join(".git")).unwrap();
    fs::write(f.src.join(".git/config"), "private-value").unwrap();
    fs::write(f.src.join(".gitignore"), ".env").unwrap();
    fs::write(f.src.join(".env"), "hidden-value").unwrap();
    fs::create_dir(f.src.join("empty")).unwrap();
    fs::hard_link(f.src.join("hello"), f.src.join("second")).unwrap();
    std::os::unix::fs::symlink("hello", f.src.join("link")).unwrap();
    fs::write(f.src.join("unsafe\n\x1b[2J"), "not shown").unwrap();
    let args = ["enroll", "demo", "--from", ".", "--quiesced"];
    let exchange = f.run(&[&args[..], &["--allow-exchange", "-n"]].concat());
    assert!(exchange.status.success());
    assert!(
        String::from_utf8(exchange.stderr)
            .unwrap()
            .contains("private copy; Apply requires separate host approval")
    );
    let (token, output) = enrollment_review(&f, &[&args[..], &["--inventory"]].concat());
    for (kind, path) in [
        ("file", ".env"),
        ("file", ".git/config"),
        ("directory", "empty"),
        ("symlink", "link"),
        ("hardlink", "second"),
        ("file", r"unsafe\n\u{1b}[2J"),
    ] {
        assert!(
            output
                .lines()
                .any(|line| line.starts_with(kind) && line.ends_with(&format!("\t{path}"))),
            "{output}"
        );
    }
    assert!(
        !output.contains("private-value")
            && !output.contains("hidden-value")
            && !output.contains('\x1b')
    );
    assert_eq!(f.json(&["list", "--json"]), serde_json::json!([]));
    f.bad(&[&args[..], &["--inventory", "--yes"]].concat());
    f.bad(&[&args[..], &["--inventory", "--confirm", &token]].concat());
    f.bad(&["enroll", "demo", "--empty", "--inventory", "-n"]);
    f.bad(&[&args[..], &["--inventory"]].concat());
    fs::write(f.src.join(".env"), "new content").unwrap();
    f.bad(&[&args[..], &["--confirm", &token]].concat());
    assert_eq!(f.json(&["list", "--json"]), serde_json::json!([]));
}

#[test]
fn enrollment_bounds_nested_private_input_warnings_and_escapes_names() {
    let f = Fixture::new();
    let dir = f.src.join("nested\nfolder");
    fs::create_dir(&dir).unwrap();
    for name in [
        ".env",
        ".env.local",
        ".netrc",
        ".npmrc",
        "auth.json",
        "credentials.json",
        "id_ed25519",
        "private.key",
        "test.pem",
        ".git-credentials",
    ] {
        fs::write(dir.join(name), "synthetic-private-value").unwrap();
    }
    let result = f.run(&["enroll", "demo", "--from", ".", "--quiesced", "-n"]);
    assert!(result.status.success());
    let report = String::from_utf8(result.stderr).unwrap();
    assert!(report.contains(r"Check possible private input: nested\nfolder/.env.local"));
    assert!(report.contains("2 more possible private inputs"));
    assert_eq!(report.matches("Check possible private input:").count(), 8);
    assert!(!report.contains("synthetic-private-value"));
    assert!(f.json(&["list", "--json"]).as_array().unwrap().is_empty());
}

#[test]
fn enrollment_confirmation_fences_configuration_storage_tools_and_retired_ids() {
    let f = Fixture::new();
    let args = ["enroll", "demo", "--from", ".", "--quiesced"];
    let (token, stdout) = enrollment_review(&f, &args);
    assert!(stdout.is_empty());
    let confirm = [&args[..], &["--confirm", &token]].concat();
    f.bad(&[&confirm[..], &["--live"]].concat());
    f.bad(&[&confirm[..], &["--yes"]].concat());
    f.bad(&[&confirm[..], &["-n"]].concat());
    // Moving the same effective value to another authority requires review.
    fs::write(f.root.join("defaults.toml"), "[network]\nmode='balanced'\n").unwrap();
    f.bad(&confirm);
    assert!(f.json(&["list", "--json"]).as_array().unwrap().is_empty());
    fs::write(f.root.join("defaults.toml"), "[network]\nmode='off'\n").unwrap();
    f.bad(&confirm);
    fs::remove_file(f.root.join("defaults.toml")).unwrap();
    let storage = f.root.join("workspaces");
    fs::rename(&storage, f.root.join("old-storage")).unwrap();
    fs::create_dir(&storage).unwrap();
    fs::set_permissions(&storage, fs::Permissions::from_mode(0o700)).unwrap();
    f.bad(&confirm);
    let tool = f._dir.path().join("tool");
    fs::copy("/usr/bin/true", &tool).unwrap();
    let tool_args = [&args[..], &["--omp-binary", tool.to_str().unwrap()]].concat();
    let (review, _) = enrollment_review(&f, &tool_args);
    fs::copy("/usr/bin/false", &tool).unwrap();
    f.bad(&[&tool_args[..], &["--confirm", &review]].concat());
    assert_eq!(f.json(&["list", "--json"]), serde_json::json!([]));
    let (latest, _) = enrollment_review(&f, &args);
    let create = [&args[..], &["--confirm", &latest]].concat();
    let id = f.ok(&create);
    assert_eq!(latest.split_once(':').unwrap().0, id);
    f.ok(&["checkpoint", "verify", "origin"]);
    f.bad(&create);
    for op in ["put", "purge"] {
        let review = f.json(&["trash", op, &id, "-n"]);
        f.ok(&[
            "trash",
            op,
            &id,
            "--confirm",
            review["plan_id"].as_str().unwrap(),
        ]);
        f.bad(&create);
    }
}

#[test]
fn enrollment_confirmation_rejects_a_replaced_seed_even_with_matching_bytes() {
    let f = Fixture::new();
    let args = ["enroll", "direct", "--from", ".", "--quiesced", "--live"];
    let (token, _) = enrollment_review(&f, &args);
    let prior = f._dir.path().join("old");
    fs::rename(&f.src, &prior).unwrap();
    assert!(
        Command::new("/usr/bin/cp")
            .arg("-a")
            .arg(prior)
            .arg(&f.src)
            .status()
            .unwrap()
            .success()
    );
    f.bad(&[&args[..], &["--confirm", &token]].concat());
    let (review, _) = enrollment_review(&f, &args);
    f.ok(&[&args[..], &["--confirm", &review]].concat());
    assert_eq!(f.json(&["plan"])["mode"], "original");
}

#[test]
fn nested_startup_warnings_preserve_root_hints_and_escape_untrusted_paths() {
    let f = Fixture::new();
    let nested = f.src.join("child\nfolder");
    fs::create_dir_all(nested.join(".cargo")).unwrap();
    fs::write(nested.join(".cargo/config.toml"), "not-a-command").unwrap();
    fs::write(nested.join("notpackage.json"), "").unwrap();
    for i in 0..9 {
        let child = nested.join(i.to_string());
        fs::create_dir(&child).unwrap();
        fs::write(child.join(".mcp.json"), "not-a-command").unwrap();
    }
    fs::write(f.src.join("package.json"), "{}").unwrap();
    let result = f.run(&["enroll", "demo", "--from", ".", "--quiesced", "-n"]);
    assert!(result.status.success());
    let report = String::from_utf8(result.stderr).unwrap();
    assert!(report.contains(r"Inspect project input: child\nfolder/.cargo/config.toml"));
    assert!(report.contains("Inspect project input: package.json"));
    assert!(report.contains("2 more nested project inputs"));
    assert_eq!(report.matches("Inspect project input:").count(), 9);
    assert!(!report.contains("not-a-command"));
    assert!(!report.contains("notpackage.json"));
}

#[test]
fn project_preferences_and_hooks_are_data_not_host_authority() {
    let f = Fixture::new();
    let trap = f._dir.path().join("must-not-run");
    let startup = format!("touch {}", trap.display());
    fs::write(
        f.src.join("bay.toml"),
        format!("[network]\nmode='off'\n[entry]\nkind='exec'\nargv=['sh','-c','{startup}']\n"),
    )
    .unwrap();
    fs::write(f.src.join(".mcp.json"), "{}").unwrap();
    fs::write(f.src.join(".envrc"), &startup).unwrap();
    let hooks = f.src.join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    fs::write(&hook, format!("#!/bin/sh\n{startup}\n")).unwrap();
    fs::set_permissions(hook, fs::Permissions::from_mode(0o700)).unwrap();
    let review = f.run(&["enroll", "demo", "--from", ".", "--quiesced", "-n"]);
    assert!(review.status.success());
    for name in ["bay.toml", ".envrc", ".git/hooks", ".mcp.json"] {
        assert!(
            String::from_utf8_lossy(&review.stderr)
                .contains(&format!("Inspect project input: {name}"))
        );
    }
    let ws = f.enroll();
    let plan = f.json(&["plan"]);
    assert_eq!(plan["entry_kind"], "shell");
    assert_eq!(plan["network"], "balanced");
    assert_eq!(plan["settings_review"], "current");
    assert_eq!(
        read(&ws.join("project/bay.toml")),
        read(&f.src.join("bay.toml"))
    );
    f.ok(&["list", "--git"]);
    assert!(!trap.exists());
}

#[test]
fn emergency_withdrawal_is_explicit_scoped_and_independent_of_shutdown() {
    let f = Fixture::new();
    let ws = f.enroll();
    let a = ws.file_name().unwrap().to_str().unwrap();
    let b = f.ok(&["enroll", "second", "--empty", "--yes"]);
    let grant = |id| {
        f.ok(&[
            "policy",
            "grant-model",
            "local",
            "--url",
            "http://127.0.0.1:9090/v1/chat/completions",
            "--model",
            "demo",
            "--ttl",
            "5m",
            "--id",
            id,
        ]);
    };
    let routes = |id| {
        f.json(&["policy", "list", "--id", id])
            .as_array()
            .unwrap()
            .len()
    };
    let before = f.json(&["checkpoint", "list", "--id", a]);
    grant(a);
    grant(&b);
    f.bad(&["emergency-stop", "--all", "--revoke", "--id", a]);
    f.ok(&["start", a]);
    f.ok(&["emergency-stop", a]);
    assert_eq!((routes(a), routes(&b)), (1, 1));
    f.ok(&["start", a]);
    f.ok(&["emergency-stop", a, "--revoke"]);
    assert!(!ws.join("scope").exists());
    assert_eq!((routes(a), routes(&b)), (0, 1));
    f.ok(&["emergency-stop", "--revoke", "--id", a]);
    grant(a);
    let scope = ws.join("scope");
    fs::write(&scope, "invalid scope").unwrap();
    f.bad(&["emergency-stop", "--all", "--revoke"]);
    assert_eq!((routes(a), routes(&b)), (0, 0));
    assert_eq!(read(&scope), "invalid scope");
    fs::remove_file(scope).unwrap();
    grant(a);
    grant(&b);
    let lock = ws.join("bay.lock");
    let prior = fs::read(&lock).unwrap();
    fs::write(&lock, "unverified").unwrap();
    f.bad(&["emergency-stop", "--revoke", "--all"]);
    fs::write(lock, prior).unwrap();
    assert_eq!((routes(a), routes(&b)), (1, 0));
    f.ok(&["emergency-stop", "--all", "--revoke"]);
    assert_eq!(routes(a), 0);
    assert_eq!(f.json(&["checkpoint", "list", "--id", a]), before);
}

#[test]
fn emergency_retires_only_verified_abandoned_scope_records() {
    let f = Fixture::new();
    let ws = f.enroll();
    let record = ws.join("scope");
    let name = format!("bay-{}", uuid::Uuid::new_v4());
    let before = f.json(&["checkpoint", "list"]);
    std::os::unix::fs::symlink(ws.join("missing"), &record).unwrap();
    f.bad(&["emergency-stop", "--all"]);
    assert!(record.is_symlink());
    fs::remove_file(&record).unwrap();
    for bad in [
        format!("/sys/fs/cgroup/../{name}"),
        "/sys/fs/cgroup/bay-invalid".into(),
        format!("/tmp/{name}"),
    ] {
        fs::write(&record, &bad).unwrap();
        fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).unwrap();
        f.bad(&["emergency-stop", "--all"]);
        assert_eq!(read(&record), bad);
    }
    fs::write(&record, format!("/sys/fs/cgroup/{name}")).unwrap();
    assert!(f.ok(&["emergency-stop", "--all"]).contains("inactive"));
    assert!(!record.exists());
    assert_eq!(f.json(&["checkpoint", "list"]), before);
}

#[test]
fn explicit_uuid_can_stop_and_recover_an_intact_sibling() {
    let f = Fixture::new();
    let ws = f.enroll();
    let id = ws.file_name().unwrap().to_str().unwrap();
    let other = f.ok(&["enroll", "other", "--empty", "--yes"]);
    let sibling = f.root.join("workspaces").join(&other);
    let before = f.json(&["checkpoint", "list", "--id", id]);
    f.ok(&["start", id]);
    let lock = sibling.join("bay.lock");
    let original = fs::read(&lock).unwrap();
    fs::write(&lock, "damaged").unwrap();
    let stop = f.run(&["emergency-stop", "--id", id]);
    fs::write(&lock, &original).unwrap();
    if !stop.status.success() {
        f.ok(&["emergency-stop", "--all"]);
        panic!("{}", String::from_utf8_lossy(&stop.stderr));
    }
    assert!(!ws.join("scope").exists());
    fs::write(&lock, "damaged").unwrap();
    f.bad(&["plan"]);
    f.bad(&["plan", "demo"]);
    f.bad(&["plan", &other]);
    assert_eq!(f.json(&["checkpoint", "list", "--id", id]), before);
    assert_eq!(f.json(&["plan", id])["name"], "demo");
    assert_eq!(fs::read(&lock).unwrap(), b"damaged");
    fs::write(lock, original).unwrap();
    assert_eq!(f.json(&["plan"])["id"], id);
}

#[test]
fn initialization_does_not_recreate_registered_storage() {
    let f = Fixture::new();
    let ws = f.enroll();
    let id = ws.file_name().unwrap().to_str().unwrap();
    let base = f.root.join("workspaces");
    let held = f.root.join("held");
    fs::rename(&base, &held).unwrap();
    f.bad(&["init"]);
    let result = f.run(&["plan", "--id", id]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("registered workspace unavailable"));
    assert!(!base.exists());
    fs::rename(held, base).unwrap();
    f.ok(&["init"]);
    assert_eq!(f.json(&["plan", id])["name"], "demo");
}

#[test]
fn missing_nested_workspace_never_selects_an_ancestor() {
    let f = Fixture::new();
    let parent = f.ok(&["enroll", "parent", "--empty", "--bind", ".", "--yes"]);
    fs::create_dir(f.src.join("nested")).unwrap();
    let mut f = f;
    f.src.push("nested");
    let inner = f.enroll();
    let held = f.root.join("held");
    fs::rename(&inner, &held).unwrap();
    let result = f.run(&["plan"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("registered workspace unavailable"));
    f.bad(&["list", "--json"]);
    assert_eq!(f.json(&["plan", "--id", &parent])["name"], "parent");
    assert!(!inner.exists());
    fs::rename(&held, &inner).unwrap();
    assert_eq!(f.json(&["plan"])["name"], "demo");
}

#[test]
fn name_change_does_not_move_history_or_grant_access() {
    let f = Fixture::new();
    let ws = f.enroll();
    let history = f.json(&["checkpoint", "list"]);
    f.ok(&["rename", "new-name"]);
    assert_eq!(f.json(&["checkpoint", "list", "--id", "new-name"]), history);
    assert!(ws.join("bay.lock").is_file());
    assert_eq!(f.json(&["plan"])["name"], "new-name");
    let receipt = f.json(&["migrate", "receipts", "2"]);
    assert_eq!(receipt["previous_name"], "demo");
    assert_eq!(receipt["name"], "new-name");
    assert_eq!(f.json(&["migrate", "receipts"])[0]["operation"], "rename");
    f.ok(&["rename", "new-name"]);
    assert_eq!(f.json(&["plan"])["generation"], 2);
    fs::write(ws.join("updating"), "interrupted").unwrap();
    f.bad(&["rename", "unreviewed"]);
    fs::remove_file(ws.join("updating")).unwrap();
    assert_eq!(f.json(&["plan"])["name"], "new-name");
    f.ok(&["enroll", "another", "--empty", "--bind", ".", "--yes"]);
    f.bad(&["plan"]);
    f.bad(&["apply", "--id", "another", "-n"]);
    f.bad(&["rename", "another", "--id", "new-name"]);
}

#[test]
fn detection_is_not_consent_and_unsafe_overrides_do_not_activate() {
    let f = Fixture::new();
    let ws = f.enroll();
    let file = ws.join("bay.toml");
    let initial = read(&file);
    fs::write(&file, format!("{initial}\n[network]\nmode='off'\n")).unwrap();
    assert_eq!(f.json(&["plan"])["network"], "balanced");
    let plan = f.ok(&["config", "refresh", "-n"]);
    let hash = plan
        .split("Review ID: ")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap();
    f.ok(&["config", "refresh", "--confirm", hash]);
    assert_eq!(f.json(&["plan"])["network"], "off");
    f.bad(&["config", "refresh", "--confirm", hash]);
    fs::write(file, format!("{initial}\n[barrier]\nkind='unrestricted'\n")).unwrap();
    f.bad(&["config", "refresh", "-n"]);
    assert_eq!(f.json(&["plan"])["network"], "off");
}

#[test]
fn enrollment_does_not_provision_missing_storage_or_approve_an_invalid_tool() {
    let f = Fixture::new();
    let base = f.root.join("workspaces");
    fs::rename(&base, f.root.join("offline")).unwrap();
    f.bad(&["enroll", "empty", "--empty", "--yes"]);
    f.bad(&["enroll", "draft", "--from", ".", "--quiesced", "--yes"]);
    assert!(!base.exists());
    fs::rename(f.root.join("offline"), &base).unwrap();
    f.bad(&["enroll", "test", "--empty", "--omp-binary", "hello", "-n"]);
    assert_eq!(f.ok(&["list", "--json"]), "[]");
    assert!(!f.root.join("tool-store").exists());
    f.enroll();
}

#[test]
fn refuses_unmarked_or_unsafe_registry_and_unapproved_source() {
    let f = Fixture::new();
    f.bad(&["enroll", "test", "--from", ".", "--yes"]);
    f.bad(&["enroll", "test", "--from", "..", "--quiesced", "--yes"]);
    f.ok(&["enroll", "test", "--empty", "-n"]);
    assert_eq!(f.ok(&["list", "--json"]), "[]");
    fs::set_permissions(&f.root, fs::Permissions::from_mode(0o755)).unwrap();
    f.bad(&["init"]);
    f.bad(&["list"]);
    fs::set_permissions(&f.root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(f.root.join("owner")).unwrap();
    f.bad(&["init"]);
}
