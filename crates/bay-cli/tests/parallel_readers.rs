use rustix::fs::{FlockOperation, flock};
use serde_json::Value;
use std::{
    fs::{self, File, Permissions},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::Barrier,
    thread,
};

const VERIFY: &[&str] = &["checkpoint", "verify", "--all", "--include-session"];

struct Lab {
    dir: tempfile::TempDir,
    root: PathBuf,
    source: PathBuf,
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
        let source = dir.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("note"), "base").unwrap();
        fs::copy("/usr/bin/true", dir.path().join("program")).unwrap();
        let root = dir.path().join("state");
        let lab = Self { dir, root, source };
        lab.ok(&["init"]);
        lab
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bay"))
            .env_clear()
            .env("BAY_HOME", &self.root)
            .current_dir(&self.source)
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

    fn refused(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty());
        String::from_utf8(out.stderr).unwrap()
    }

    fn enroll(&self, name: &str) -> (String, String) {
        let source = if name == "cobalt" {
            let path = self.dir.path().join("unrelated");
            fs::create_dir(&path).unwrap();
            fs::write(path.join("note"), "other").unwrap();
            path
        } else {
            self.source.clone()
        };
        let id = self.ok(&[
            "enroll",
            name,
            "--from",
            source.to_str().unwrap(),
            "--quiesced",
            "--allow-exchange",
            "--entry",
            "pi",
            "--pi-binary",
            self.dir.path().join("program").to_str().unwrap(),
            "--yes",
        ]);
        let sessions = self
            .root
            .join("workspaces")
            .join(&id)
            .join("home/.pi/agent/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let header = serde_json::json!({"type":"session","id":id,"version":3,"cwd":"/work/repo","timestamp":"2026-01-01T00:00:00.000Z"});
        let message = serde_json::json!({"type":"message","id":"a","parentId":null,"message":{"role":"user","content":name}});
        fs::write(
            sessions.join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl")),
            format!("{header}\n{message}\n"),
        )
        .unwrap();
        self.ok(&["entry", "select", &id, "--id", name]);
        let point = self.ok(&["checkpoint", "--id", name]);
        (id, point)
    }
}

fn hold(path: &Path, mode: FlockOperation) -> File {
    let guard = File::open(path).unwrap();
    flock(&guard, mode).unwrap();
    guard
}

#[test]
fn private_imports_share_registry_but_exclude_competing_workspace_writers() {
    let lab = Lab::new();
    let (amber, point) = lab.enroll("amber");
    let (birch, second) = lab.enroll("birch");
    let (cobalt, third) = lab.enroll("cobalt");
    let cases = [
        ("amber", &amber, &point),
        ("birch", &birch, &second),
        ("cobalt", &cobalt, &third),
    ];
    let restore: &[&str] = &["restore", &point, "--session-only", "--id", "amber"];
    let preview: Value = serde_json::from_str(&lab.ok(&[restore, &["-n"]].concat())).unwrap();

    // Keep a reader present throughout, even if the scheduler runs the two
    // children serially. An exclusive verification would always fail here.
    let reader = hold(&lab.root, FlockOperation::NonBlockingLockShared);
    let start = Barrier::new(3);
    thread::scope(|scope| {
        for (name, expected, _) in cases {
            let (lab, start) = (&lab, &start);
            scope.spawn(move || {
                start.wait();
                let out = lab.ok(&[VERIFY, &["--id", name]].concat());
                let verified: Value = serde_json::from_str(&out).unwrap();
                assert_eq!(verified["workspace"], expected.as_str());
                assert_eq!(verified["verified_points"], 2);
                assert_eq!(verified["verified_sessions"], 1);
            });
        }
    });
    let approve = [
        restore,
        &["--confirm", preview["plan_id"].as_str().unwrap()],
    ]
    .concat();
    let ws = lab.root.join("workspaces").join(&amber);
    let busy = hold(&ws, FlockOperation::NonBlockingLockExclusive);
    let error = lab.refused(&approve);
    assert!(
        error.contains("[workspace_busy]") && error.contains("[retry=review]"),
        "{error}"
    );
    assert_eq!(
        fs::read_dir(ws.join("home/.pi/agent/sessions"))
            .unwrap()
            .count(),
        1
    );
    drop(busy);
    for flags in [
        &["--include-session"][..],
        &["--new-bay=copy"],
        &["--session-only", "--key=/not-opened"],
        &["--session-only", "--ancestry"],
    ] {
        let error = lab.refused(&[&["restore", &point, "--id", "amber"][..], flags].concat());
        assert!(
            error.contains("[registry_busy]") && error.contains("[retry=review]"),
            "{error}"
        );
    }
    let plans = cases.map(|(name, id, point)| {
        let args = ["restore", point.as_str(), "--session-only", "--id", name];
        let plan: Value = serde_json::from_str(&lab.ok(&[&args[..], &["-n"]].concat())).unwrap();
        let sessions = lab
            .root
            .join("workspaces")
            .join(id)
            .join("home/.pi/agent/sessions");
        let source = sessions.join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl"));
        let original = fs::read_to_string(&source).unwrap();
        (name, id, args, plan, sessions, source, original)
    });
    thread::scope(|scope| {
        for (name, id, args, plan, sessions, source, original) in plans {
            let (lab, start) = (&lab, &start);
            scope.spawn(move || {
                start.wait();
                let confirm =
                    [&args[..], &["--confirm", plan["plan_id"].as_str().unwrap()]].concat();
                let result: Value = serde_json::from_str(&lab.ok(&confirm)).unwrap();
                assert_eq!(result["imported"], plan["new_id"]);
                assert_eq!(result["selected"], id.as_str());
                let fresh = plan["new_id"].as_str().unwrap();
                assert_ne!(fresh, id);
                let files: Vec<_> = fs::read_dir(&sessions)
                    .unwrap()
                    .map(|f| f.unwrap().path())
                    .collect();
                assert_eq!(files.len(), 2);
                let copy = files.iter().find(|p| **p != source).unwrap();
                assert_eq!(
                    fs::read_to_string(copy).unwrap(),
                    original.replacen(id, fresh, 1)
                );
                assert_eq!(fs::read_to_string(source).unwrap(), original);
                let status: Value =
                    serde_json::from_str(&lab.ok(&["entry", "status", "--id", name])).unwrap();
                assert_eq!(status["conversation"]["will_resume"], id.as_str());
                for attempt in [&confirm[..], &[&args[..], &["-n"]].concat()] {
                    let error = lab.refused(attempt);
                    assert!(
                        error.contains("ID occupied")
                            && error.contains(fresh)
                            && error.contains(&format!("bay entry status --id {id}")),
                        "{error}"
                    );
                    assert!(!error.contains("_busy]") && !error.contains("plan_id"));
                }
                assert_eq!(fs::read_dir(sessions).unwrap().count(), 2);
            });
        }
    });
    drop(reader);
    assert_eq!(fs::read_to_string(lab.source.join("note")).unwrap(), "base");
    assert_eq!(
        fs::read_to_string(lab.dir.path().join("unrelated/note")).unwrap(),
        "other"
    );
}

#[test]
fn settled_checks_share_one_workspace_but_recovery_requires_exclusive_custody() {
    let lab = Lab::new();
    let (id, _) = lab.enroll("amber");
    let ws = lab.root.join("workspaces").join(id);
    let history = ws.join("history");
    let marker = history.join("capture");
    let reader = hold(&ws, FlockOperation::NonBlockingLockShared);
    let index = hold(&history, FlockOperation::NonBlockingLockShared);
    let files = &["checkpoint", "verify", "--all"][..];
    let start = Barrier::new(3);
    thread::scope(|scope| {
        for args in [files, VERIFY, VERIFY] {
            let (lab, start) = (&lab, &start);
            scope.spawn(move || {
                start.wait();
                let result: Value = serde_json::from_str(&lab.ok(args)).unwrap();
                assert_eq!(result["verified_points"], 2);
                assert_eq!(
                    result.get("verified_sessions").and_then(Value::as_u64),
                    (args == VERIFY).then_some(1)
                );
            });
        }
    });
    fs::write(&marker, b"").unwrap();
    assert!(lab.refused(VERIFY).contains("[workspace_busy]"));
    assert!(marker.exists());
    drop(reader);
    assert!(lab.refused(files).contains("[history_busy]"));
    assert!(
        lab.refused(&["checkpoint", "verify", "--all", "--key=/not-opened"])
            .contains("[history_busy]")
    );
    assert!(marker.exists());
    drop(index);
    let writer = hold(&history, FlockOperation::NonBlockingLockExclusive);
    for args in [files, VERIFY] {
        let error = lab.refused(args);
        assert!(
            error.contains("[history_busy]") && error.contains("[retry=read]"),
            "{error}"
        );
    }
    assert!(marker.exists());
    drop(writer);
    lab.ok(VERIFY);
    assert!(!marker.exists());
}

#[test]
fn writer_contention_is_not_a_verification_result() {
    let lab = Lab::new();
    let (id, _) = lab.enroll("amber");
    let writer = hold(&lab.root, FlockOperation::NonBlockingLockExclusive);
    for args in [
        VERIFY,
        &["checkpoint", "verify", "--all"],
        &["checkpoint", "verify", "origin", "--id", "amber"],
        &[
            "checkpoint",
            "verify",
            "--all",
            "--include-session",
            "--id",
            "amber",
        ],
    ] {
        let error = lab.refused(args);
        assert!(
            error.contains("[registry_busy]")
                && error.contains("checkpoint verify did not run")
                && error.contains("[retry=read]"),
            "{error}"
        );
        assert!(!error.contains(lab.root.to_str().unwrap()));
    }
    drop(writer);
    let ws = lab.root.join("workspaces").join(&id);
    let workspace = hold(&ws, FlockOperation::NonBlockingLockExclusive);
    for args in [
        VERIFY,
        &["checkpoint", "verify", "origin"],
        &["checkpoint", "verify", "--all", "--id", "amber"],
    ] {
        let error = lab.refused(args);
        assert!(
            error.contains("[workspace_busy]") && error.contains("[retry=read]"),
            "{error}"
        );
        assert!(!error.contains(lab.root.to_str().unwrap()));
    }
    drop(workspace);
    let reader = hold(&lab.root, FlockOperation::NonBlockingLockShared);
    assert_eq!(
        lab.ok(&["checkpoint", "verify", "origin"]),
        "verified origin"
    );
    let verified: Value =
        serde_json::from_str(&lab.ok(&["checkpoint", "verify", "--all", "--id", "amber"])).unwrap();
    assert_eq!(
        verified,
        serde_json::json!({"workspace":id,"verified_points":2})
    );
    for flags in [
        &["--ancestry"][..],
        &["--adapter", "pi", "--cwd", "project:/"],
        &["--point-key", "origin=/missing"],
        &["--managed-key", "/missing"],
    ] {
        let out = lab.run(&[&["checkpoint", "verify", "--all"][..], flags].concat());
        assert!(!out.status.success() && out.stdout.is_empty());
    }
    drop(reader);
    let error = lab.refused(&["checkpoint", "verify", "origin", "--include-session"]);
    assert!(
        error.contains("no encrypted conversation") && !error.contains("_busy]"),
        "{error}"
    );

    let key = lab.dir.path().join("recovery");
    fs::copy(lab.root.join("session-keys").join(&id).join("key"), &key).unwrap();
    fs::set_permissions(&key, Permissions::from_mode(0o600)).unwrap();
    let external = [
        "checkpoint",
        "verify",
        "--all",
        "--key",
        key.to_str().unwrap(),
    ];
    let profiles = lab.root.join("profiles");
    fs::create_dir_all(&profiles).unwrap();
    fs::set_permissions(&profiles, Permissions::from_mode(0o700)).unwrap();
    let _reader = hold(&lab.root, FlockOperation::NonBlockingLockShared);
    let catalog = hold(&profiles, FlockOperation::NonBlockingLockExclusive);
    assert!(lab.refused(&external).contains("[profiles_busy]"));
    drop(catalog);
    let _catalog = hold(&profiles, FlockOperation::NonBlockingLockShared);
    assert_eq!(lab.ok(&external), lab.ok(VERIFY));
    let writer = File::options().write(true).open(&key).unwrap();
    assert!(lab.refused(&external).contains("cannot exclude writers"));
    drop(writer);
    fs::write(&key, [0; 32]).unwrap();
    let error = lab.refused(&external);
    assert!(
        error.contains("authentication failed") && !error.contains("_busy]"),
        "{error}"
    );
}
