use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Lab(tempfile::TempDir);

impl Lab {
    fn new() -> Self {
        let lab = Self(tempfile::tempdir().unwrap());
        lab.ok(&["init"]);
        lab
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bay"))
            .env_clear()
            .env("BAY_HOME", self.0.path().join("state"))
            .current_dir(self.0.path())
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

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }

    fn source(&self, name: &str) -> PathBuf {
        let dir = self.0.path().join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("note.txt"), b"base").unwrap();
        dir
    }

    fn workspace(&self, id: &str) -> PathBuf {
        self.0.path().join("state/workspaces").join(id)
    }

    fn draft(&self, name: &str, source: &Path) -> String {
        let id = self.ok(&[
            "enroll",
            name,
            "--from",
            source.to_str().unwrap(),
            "--allow-exchange",
            "--quiesced",
            "--yes",
        ]);
        fs::write(self.workspace(&id).join("project/note.txt"), name).unwrap();
        id
    }

    fn preview(&self, id: &str) -> Value {
        self.json(&["apply", "--id", id, "--path", "note.txt", "-n", "--json"])
    }

    fn receipts(&self, id: &str) -> Value {
        self.json(&["exchange", "receipts", "--id", id])
    }

    fn refused(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(!out.status.success(), "unexpected success: {args:?}");
        String::from_utf8(out.stderr).unwrap()
    }
}

fn check_guidance(message: &str, name: &str, id: &str, host: &Path) {
    for detail in [
        name,
        host.to_str().unwrap(),
        &format!("bay exchange receipts --id {id}"),
        &format!("bay apply --id {id} --path FILE -n"),
        "fresh preview",
    ] {
        assert!(message.contains(detail), "missing {detail}: {message}");
    }
    assert!(
        !message.contains("--confirm") && !message.contains("os error 11"),
        "{message}"
    );
}

#[test]
fn synchronized_confirms_have_one_shared_winner_and_an_independent_receipt() {
    let lab = Lab::new();
    let shared = lab.source("shared");
    let independent = lab.source("independent");
    let names = ["amber", "birch", "cobalt"];
    let ids = [
        lab.draft(names[0], &shared),
        lab.draft(names[1], &shared),
        lab.draft(names[2], &independent),
    ];
    let plans = ids
        .each_ref()
        .map(|id| lab.preview(id)["plan_id"].as_str().unwrap().to_owned());
    let gate = std::sync::Barrier::new(3);
    let outputs = std::thread::scope(|scope| {
        let apply = |i: usize| {
            gate.wait();
            lab.run(&["apply", "--id", &ids[i], "--confirm", &plans[i], "--json"])
        };
        [0, 1, 2]
            .map(|i| scope.spawn(move || apply(i)))
            .map(|job| job.join().unwrap())
    });
    let won = outputs.each_ref().map(|o| o.status.success());
    assert!(won[2] && won[0] != won[1], "{outputs:?}");
    for i in 0..3 {
        let id = &ids[i];
        let receipt = &plans[i];
        let host = if i == 2 { &independent } else { &shared };
        assert_eq!(
            fs::read_to_string(lab.workspace(id).join("project/note.txt")).unwrap(),
            names[i]
        );
        if won[i] {
            assert_eq!(lab.receipts(id)[0]["id"], *receipt);
            assert_eq!(fs::read_to_string(host.join("note.txt")).unwrap(), names[i]);
            let undo = lab.json(&["undo", receipt, "--id", id, "-n", "--json"]);
            lab.ok(&[
                "undo",
                "--id",
                id,
                "--confirm",
                undo["plan_id"].as_str().unwrap(),
            ]);
            assert_eq!(fs::read(host.join("note.txt")).unwrap(), b"base");
        } else {
            let reason = String::from_utf8_lossy(&outputs[i].stderr);
            assert!(
                reason.contains("busy") || reason.contains("stale"),
                "{reason}"
            );
            assert_eq!(lab.receipts(id), json!([]));
        }
    }
}

#[test]
fn shared_destination_excludes_other_drafts_but_not_independent_applies() {
    let lab = Lab::new();
    let shared = lab.source("shared");
    let separate = lab.source("separate");
    let amber = lab.draft("amber", &shared);
    let birch = lab.draft("birch", &shared);
    let cobalt = lab.draft("cobalt", &separate);
    let a = lab.preview(&amber);
    let b = lab.preview(&birch);
    let c = lab.preview(&cobalt);
    assert_eq!(
        a["selected_draft"],
        json!({"id":amber,"name":"amber","shared_source_with":["birch"]})
    );
    assert_eq!(b["selected_draft"]["shared_source_with"], json!(["amber"]));
    assert_eq!(c["selected_draft"]["shared_source_with"], json!([]));
    let plain = lab.ok(&["apply", "--id", "amber", "--path", "note.txt", "-n"]);
    assert!(plain.contains("1 write ·"), "{plain}");
    assert!(
        plain.contains("amber") && plain.contains("Shared source with birch"),
        "{plain}"
    );
    assert!(
        plain.contains(&format!("bay apply --id {amber} --confirm")) && !plain.contains("cobalt")
    );
    let a = a["plan_id"].as_str().unwrap();
    let b = b["plan_id"].as_str().unwrap();
    let c = c["plan_id"].as_str().unwrap();
    let refused = |id: &str, plan: &str| lab.refused(&["apply", "--id", id, "--confirm", plan]);
    // Hold Birch's real comparison lock so the outcome does not depend on
    // scheduling two short-lived confirmations in a particular order.
    let (guard, _, _) = bay_reconcile::comparison_base(&lab.workspace(&birch), &shared).unwrap();
    let wrong = refused(&birch, a);
    check_guidance(&wrong, "birch", &birch, &shared);
    assert!(
        wrong.contains("no saved plan")
            && wrong.contains("another Draft")
            && !wrong.contains("busy"),
        "{wrong}"
    );
    let busy = refused(&amber, a);
    check_guidance(&busy, "amber", &amber, &shared);
    assert!(
        busy.contains("Selected path (display only): \"note.txt\""),
        "{busy}"
    );
    assert!(!wrong.contains("Selected path"));
    for command in ["apply", "absorb"] {
        let hint = |path: &str| lab.refused(&[command, "--id", &amber, "--path", path, "-n"]);
        let name = "quoted \"name\" $file; café";
        let escaped = hint(name);
        assert!(
            escaped.contains(&format!(
                "Selected path (display only): \"{}\"",
                name.escape_default()
            )),
            "{escaped}"
        );
        assert!(!escaped.contains(name) && !escaped.contains("--confirm"));
        for invalid in [
            "../other",
            "bad\nname",
            ".git/config",
            "folder/",
            &"a".repeat(257),
        ] {
            let message = hint(invalid);
            assert!(
                message.contains("busy") && !message.contains("Selected path"),
                "{message}"
            );
        }
        let multi = lab.refused(&[
            command, "--id", &amber, "--path", "one", "--path", "two", "-n",
        ]);
        assert!(multi.contains("busy") && !multi.contains("Selected path"));
    }
    assert!(
        busy.contains("busy") && !busy.contains("no saved plan"),
        "{busy}"
    );
    assert_eq!(lab.receipts(&amber), json!([]));
    assert_eq!(lab.receipts(&birch), json!([]));
    assert_eq!(fs::read(shared.join("note.txt")).unwrap(), b"base");
    let committed = lab.json(&["apply", "--id", &cobalt, "--confirm", c, "--json"]);
    assert_eq!(committed["receipt"], c);
    assert_eq!(fs::read(separate.join("note.txt")).unwrap(), b"cobalt");
    drop(guard);

    for status in ["Committed.", "Already committed."] {
        let output = lab.ok(&["apply", "--id", &birch, "--confirm", b]);
        assert!(output.contains(status));
        let command = output.split_once("Review reversal: bay ").unwrap().1;
        assert_eq!(command, format!("undo {b} --id {birch} --dry-run"));
        let preview = lab.ok(&command.split_whitespace().collect::<Vec<_>>());
        assert!(preview.contains(&format!("bay undo --id {birch} --confirm")));
    }
    let stale = refused(&amber, a);
    check_guidance(&stale, "amber", &amber, &shared);
    assert!(
        stale.contains("stale") && !stale.contains("busy"),
        "{stale}"
    );
    let fresh = lab.preview(&amber);
    let conflict = lab.ok(&["apply", "--id", &amber, "--path", "note.txt", "-n"]);
    assert!(conflict.contains(&format!("bay resolve --id {amber} --direction apply")));
    assert_eq!(fresh["entries"][0]["action"], "conflict");
    assert_eq!(fresh["writes"], 0);
    assert!(fresh["plan_id"].is_null());
    assert_eq!(lab.receipts(&amber), json!([]));
    assert_eq!(lab.receipts(&birch)[0]["id"], b);
    assert_eq!(lab.receipts(&cobalt)[0]["id"], c);
    assert_eq!(fs::read(shared.join("note.txt")).unwrap(), b"birch");
    for (id, receipt, host) in [(&birch, b, &shared), (&cobalt, c, &separate)] {
        let undo = lab.json(&["undo", receipt, "--id", id, "-n", "--json"]);
        lab.ok(&[
            "undo",
            "--id",
            id,
            "--confirm",
            undo["plan_id"].as_str().unwrap(),
        ]);
        assert_eq!(fs::read(host.join("note.txt")).unwrap(), b"base");
    }
    for (id, name) in [(&amber, "amber"), (&birch, "birch"), (&cobalt, "cobalt")] {
        assert_eq!(
            fs::read_to_string(lab.workspace(id).join("project/note.txt")).unwrap(),
            name
        );
    }
}

#[test]
fn sibling_inventory_is_advisory_and_protection_failure_does_not_erase_commit() {
    let lab = Lab::new();
    let host = lab.source("shared");
    let amber = lab.draft("amber", &host);
    let birch = lab.draft("birch", &host);
    let project = lab.workspace(&amber).join("project");
    let reviewed = b"exact\0bytes\r\n";
    fs::write(project.join("note.txt"), reviewed).unwrap();
    // A second unselected edit prevents full-tree protection after Apply.
    fs::write(project.join("private"), b"private").unwrap();
    let plan = lab.preview(&amber);
    let receipt = plan["plan_id"].as_str().unwrap();
    fs::write(lab.workspace(&birch).join("bay.lock"), "unreadable").unwrap();
    assert_eq!(
        lab.preview(&amber)["selected_draft"]["shared_source_with"],
        Value::Null
    );
    let out = lab.run(&["apply", "--id", &amber, "--confirm", receipt, "--json"]);
    let warning = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "{warning}");
    assert!(
        warning.contains("committed")
            && warning.contains(receipt)
            && warning.contains("Protection unchanged"),
        "{warning}"
    );
    check_guidance(&warning, "amber", &amber, &host);
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["receipt"], receipt);
    assert_eq!(result["already_committed"], false);
    assert_eq!(lab.receipts(&amber)[0]["id"], receipt);
    assert_eq!(fs::read(host.join("note.txt")).unwrap(), reviewed);
    assert!(!host.join("private").exists());
}

#[test]
fn a_missing_committed_plan_is_damaged_evidence_not_a_foreign_review() {
    let lab = Lab::new();
    let host = lab.source("project");
    let id = lab.draft("amber", &host);
    let review = lab.preview(&id);
    let receipt = review["plan_id"].as_str().unwrap();
    let confirm = ["apply", "--id", &id, "--confirm", receipt];
    lab.ok(&confirm);
    assert_eq!(lab.receipts(&id)[0]["id"], receipt);
    fs::remove_file(
        lab.workspace(&id)
            .join(format!("reconcile/plan-{receipt}.json")),
    )
    .unwrap();
    fs::write(host.join("note.txt"), "later").unwrap();
    for message in [
        lab.refused(&["exchange", "receipts", "--id", &id]),
        lab.refused(&["exchange", "receipts", receipt, "--id", &id]),
        lab.refused(&confirm),
    ] {
        assert!(
            message.contains("damaged exchange journal")
                && message.contains("committed")
                && message.contains(receipt)
                && !message.contains("another Draft")
                && !message.contains("fresh preview"),
            "{message}"
        );
    }
    assert_eq!(fs::read(host.join("note.txt")).unwrap(), b"later");
}

#[test]
fn nested_writers_exclude_each_other_but_sibling_roots_can_apply() {
    let lab = Lab::new();
    let tree = lab.source("tree");
    let sub = lab.source("tree/sub");
    let other = lab.source("tree/sub-2");
    let parent = lab.draft("parent", &tree);
    let child = lab.draft("child", &sub);
    let sibling = lab.draft("sibling", &other);
    lab.ok(&[
        "enroll",
        "private",
        "--from",
        sub.to_str().unwrap(),
        "--quiesced",
        "--yes",
    ]);
    fs::write(
        lab.workspace(&parent).join("project/sub/note.txt"),
        "parent",
    )
    .unwrap();
    let parent_review = lab.json(&[
        "apply",
        "--id",
        &parent,
        "--path",
        "sub/note.txt",
        "-n",
        "--json",
    ]);
    let child_review = lab.preview(&child);
    let sibling_review = lab.preview(&sibling);
    assert_eq!(
        parent_review["selected_draft"]["shared_source_with"],
        json!(["child", "sibling"])
    );
    for review in [&child_review, &sibling_review] {
        assert_eq!(
            review["selected_draft"]["shared_source_with"],
            json!(["parent"])
        );
    }
    let apply_parent = [
        "apply",
        "--id",
        &parent,
        "--confirm",
        parent_review["plan_id"].as_str().unwrap(),
    ];
    let apply_child = [
        "apply",
        "--id",
        &child,
        "--confirm",
        child_review["plan_id"].as_str().unwrap(),
    ];
    let (guard, _, _) = bay_reconcile::comparison_base(&lab.workspace(&parent), &tree).unwrap();
    let busy = lab.refused(&apply_child);
    check_guidance(&busy, "child", &child, &sub);
    assert!(busy.contains("busy"), "{busy}");
    drop(guard);

    let (guard, _, _) = bay_reconcile::comparison_base(&lab.workspace(&child), &sub).unwrap();
    let busy = lab.refused(&apply_parent);
    check_guidance(&busy, "parent", &parent, &tree);
    assert!(
        busy.contains("Selected path (display only): \"sub/note.txt\""),
        "{busy}"
    );
    assert!(busy.contains("busy"), "{busy}");
    lab.ok(&[
        "apply",
        "--id",
        &sibling,
        "--confirm",
        sibling_review["plan_id"].as_str().unwrap(),
    ]);
    assert_eq!(fs::read(other.join("note.txt")).unwrap(), b"sibling");
    assert_eq!(fs::read(sub.join("note.txt")).unwrap(), b"base");
    drop(guard);

    lab.ok(&apply_child);
    let stale = lab.refused(&apply_parent);
    assert!(stale.contains("stale"), "{stale}");
    assert_eq!(lab.receipts(&parent), json!([]));
    assert_eq!(fs::read(sub.join("note.txt")).unwrap(), b"child");
}

#[test]
fn matched_apply_reports_a_committed_protection_decision_when_collection_fails() {
    use std::os::unix::fs::PermissionsExt;
    let lab = Lab::new();
    let defaults = lab.0.path().join("state/defaults.toml");
    fs::write(&defaults, "[checkpoints]\nretain=2\nbefore_write=[]\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let host = lab.source("project");
    let id = lab.draft("amber", &host);
    lab.ok(&["checkpoint", "--id", &id]);
    lab.ok(&["checkpoint", "--id", &id]);
    let history = ["checkpoint", "list", "--id", &id];
    let points = lab.json(&history);
    let plan = lab.preview(&id);
    let receipt = plan["plan_id"].as_str().unwrap();
    // Releasing Beginning will expire the oldest rolling point. Collection
    // needs the newer manual manifest only after the new index is durable.
    let manifest = lab
        .workspace(&id)
        .join("history/manifests")
        .join(points[0]["manifest_sha256"].as_str().unwrap());
    let held = lab.0.path().join("held");
    fs::rename(&manifest, &held).unwrap();
    let out = lab.run(&["apply", "--id", &id, "--confirm", receipt, "--json"]);
    fs::rename(held, manifest).unwrap();
    let warning = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "{warning}");
    assert!(
        warning.contains("protection committed")
            && warning.contains("Cleanup pending")
            && warning.contains(receipt)
            && !warning.contains("Protection unchanged"),
        "{warning}"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["receipt"],
        receipt
    );
    let after = lab.json(&history);
    assert_eq!(after[0]["protected"], true);
    assert_eq!(after[0]["operation"], receipt);
    assert_eq!(fs::read(host.join("note.txt")).unwrap(), b"amber");
}
