use crate::{Result, list, materialize, save, save_once, verify};
use std::{env, fs, os::unix::process::ExitStatusExt, path::Path, process::Command};
use uuid::Uuid;

pub(super) fn interrupt(stage: &str) {
    if env::var("BAY_TEST_INDEX_STAGE").as_deref() == Ok(stage) {
        // No unwinding: leave locks, staging files and capture markers as on process loss.
        use rustix::process::{Signal, getpid, kill_process};
        kill_process(getpid(), Signal::KILL).unwrap();
    }
}

#[test]
fn interrupted_collection_without_capture_is_not_a_ready_timeline() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let ws = tmp.path().join(Uuid::new_v4().to_string());
    crate::disk::mkdir(&ws)?;
    crate::disk::mkdir(&ws.join("project"))?;
    save(&ws, "origin", None, None)?;
    let id = save(&ws, "manual", None, None)?;
    let origin = crate::list(&ws)?.pop().unwrap();
    let dir = ws.join("history");
    {
        // Reproduce a durable retention decision before its object sweep.
        let mut store = crate::Store::write(&ws)?;
        store.state.rolling.clear();
        store.state.collect = true;
        crate::disk::commit(&dir, &store.state)?;
    }
    let before = fs::read(dir.join("index"))?;
    assert!(!dir.join("capture").exists());
    assert!(crate::index_summary(&ws)?.interrupted);
    assert!(crate::usage(&ws)?.storage.unwrap().cleanup_pending);
    assert!(crate::recent_events(&ws).is_err());
    assert!(origin.verify_selected(&ws).is_err());
    assert_eq!(before, fs::read(dir.join("index"))?);
    crate::reconcile(&ws)?;
    assert!(!crate::index_summary(&ws)?.interrupted);
    assert_eq!(crate::recent_events(&ws)?.0, 1);
    origin.verify_selected(&ws)?;
    assert!(matches!(verify(&ws, &id), Err(crate::Error::Expired(_))));
    verify(&ws, "origin")
}

#[test]
fn interrupted_paired_reset_never_mixes_generations() -> Result<()> {
    if let Some(path) = env::var_os("BAY_TEST_RESET_WORKSPACE") {
        let ws = Path::new(&path);
        let host = ws.parent().unwrap().join("host");
        let review = crate::review_reset(ws, Some(&host))?;
        crate::reset_with_session(ws, Some(&host), &review, "reset-session", b"sealed")?;
        panic!("reset publication stage not reached");
    }
    for stage in [
        "marker",
        "manifest",
        "staged",
        "renamed",
        "published",
        "collected-manifests",
        "collected-objects",
    ] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let ws = root.join(Uuid::new_v4().to_string());
        let host = root.join("host");
        let project = ws.join("project");
        for path in [&ws, &host, &project] {
            crate::disk::mkdir(path)?;
        }
        fs::write(project.join("note"), "initial")?;
        save(&ws, "origin", None, Some(3))?;
        fs::write(project.join("note"), "undo only")?;
        crate::restore(&ws, "origin", false, Some(3))?;
        let receipt = crate::receipts(&ws)?.remove(0);
        let previous = save(&ws, "manual", None, Some(3))?;
        let original = list(&ws)?[0].history_id.clone();
        fs::write(project.join("note"), "private")?;
        fs::write(host.join("note"), "public")?;
        let status = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "publication::interrupted_paired_reset_never_mixes_generations",
            ])
            .env("BAY_TEST_INDEX_STAGE", stage)
            .env("BAY_TEST_RESET_WORKSPACE", &ws)
            .status()?;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        crate::reconcile(&ws)?;
        crate::reconcile(&ws)?;
        let points = list(&ws)?;
        let beginning = points.last().unwrap();
        assert!(beginning.protected);
        assert_eq!(beginning.id, "origin");
        verify(&ws, "origin")?;
        let extracted = root.join("before");
        crate::disk::mkdir(&extracted)?;
        crate::materialize_receipt(&ws, &receipt.id, &extracted)?;
        assert_eq!(fs::read(extracted.join("note"))?, b"undo only");
        if matches!(stage, "marker" | "manifest" | "staged") {
            assert_eq!(points.len(), 2);
            assert_eq!(beginning.history_id, original);
            verify(&ws, &previous)?;
            assert!(beginning.host_sha256.is_none());
            assert!(!beginning.session);
            assert!(crate::session_bytes(&ws, "origin").is_err());
        } else {
            assert_eq!(points.len(), 1);
            assert_ne!(beginning.history_id, original);
            assert_eq!(beginning.reason.as_deref(), Some("reset"));
            assert_eq!(crate::session_bytes(&ws, "origin")?, b"sealed");
            assert_eq!(beginning.host_sha256, Some(crate::fingerprint(&host)?));
            assert_eq!(beginning.tree_sha256, Some(crate::fingerprint(&project)?));
        }
        assert_eq!(fs::read(project.join("note"))?, b"private");
        assert_eq!(fs::read(host.join("note"))?, b"public");
        let saved = save(&ws, "manual", None, Some(3))?;
        verify(&ws, &saved)?;
        verify(&ws, "origin")?;
    }
    Ok(())
}

#[test]
fn interrupted_promotion_keeps_exactly_one_verified_pair_on_retry() -> Result<()> {
    if let Some(path) = env::var_os("BAY_TEST_PROMOTION_WORKSPACE") {
        let ws = Path::new(&path);
        let host = ws.parent().unwrap().join("host");
        crate::promote_matched(ws, &host, "approved", Some(1))?;
        panic!("promotion publication stage not reached");
    }
    for stage in ["staged", "renamed", "published"] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let ws = root.join(Uuid::new_v4().to_string());
        let host = root.join("host");
        let project = ws.join("project");
        for path in [&ws, &host, &project] {
            crate::disk::mkdir(path)?;
        }
        fs::write(project.join("note"), "first")?;
        save(&ws, "origin", None, Some(1))?;
        for path in [&project, &host] {
            fs::write(path.join("note"), "agreed")?;
        }
        let status = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "publication::interrupted_promotion_keeps_exactly_one_verified_pair_on_retry",
            ])
            .env("BAY_TEST_INDEX_STAGE", stage)
            .env("BAY_TEST_PROMOTION_WORKSPACE", &ws)
            .status()?;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        crate::reconcile(&ws)?;
        let points = list(&ws)?;
        assert_eq!(points.len(), if stage == "staged" { 1 } else { 2 });
        assert!(points[0].protected);
        assert_eq!(points[0].id == "origin", stage == "staged");
        verify(&ws, &points[0].id)?;
        let id = crate::promote_matched(&ws, &host, "approved", Some(1))?;
        assert_eq!(id, crate::promote_matched(&ws, &host, "approved", Some(1))?);
        let points = list(&ws)?;
        assert_eq!(points.len(), 2);
        assert!(points[0].protected && !points[1].protected);
        assert_eq!(points[0].id, id);
        assert_eq!(points[0].operation.as_deref(), Some("approved"));
        assert_eq!(points[0].host_sha256, Some(crate::fingerprint(&host)?));
        assert_eq!(points[0].tree_sha256, Some(crate::fingerprint(&project)?));
        verify(&ws, "origin")?;
        verify(&ws, &id)?;
    }
    Ok(())
}

#[test]
fn interrupted_session_keeps_files_and_ciphertext_together() -> Result<()> {
    if let Some(path) = env::var_os("BAY_TEST_SESSION_WORKSPACE") {
        let ws = Path::new(&path);
        let review = crate::review_session(ws, None)?;
        crate::save_session(ws, None, &review, "new", None, Some(1), &[0xaa])?;
        panic!("session publication stage not reached");
    }
    for stage in ["staged", "renamed", "published"] {
        let tmp = tempfile::tempdir()?;
        let ws = tmp.path().join(Uuid::new_v4().to_string());
        crate::disk::mkdir(&ws)?;
        crate::disk::mkdir(&ws.join("project"))?;
        save(&ws, "origin", None, None)?;
        let file = ws.join("project/note");
        fs::write(&file, "previous")?;
        let review = crate::review_session(&ws, None)?;
        crate::save_session(&ws, None, &review, "old", None, Some(1), &[0xbb])?;
        fs::write(&file, "latest")?;
        let status = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "publication::interrupted_session_keeps_files_and_ciphertext_together",
            ])
            .env("BAY_TEST_INDEX_STAGE", stage)
            .env("BAY_TEST_SESSION_WORKSPACE", &ws)
            .status()?;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        crate::reconcile(&ws)?;
        let points = list(&ws)?;
        assert_eq!(points.len(), 2);
        let id = &points[0].id;
        let (expected, session) = if stage == "staged" {
            ("previous", 0xbb)
        } else {
            ("latest", 0xaa)
        };
        assert_eq!(crate::saved_file(&ws, id, "note", 8)?, expected.as_bytes());
        assert_eq!(crate::session_bytes(&ws, id)?, [session]);
        assert_eq!(fs::read_dir(ws.join("history/objects"))?.count(), 2);
        assert_eq!(fs::read(&file)?, b"latest");
    }
    Ok(())
}

#[test]
fn repeated_loss_during_history_recovery_preserves_durable_edits() -> Result<()> {
    if let Some(path) = env::var_os("BAY_TEST_RECONCILE_WORKSPACE") {
        let ws = Path::new(&path);
        if env::var_os("BAY_TEST_RECOVER_ONLY").is_some() {
            crate::reconcile(ws)?;
        } else {
            stop(ws)?;
        }
        panic!("interruption stage not reached");
    }
    for stage in ["marker", "manifest", "staged", "published"] {
        let tmp = tempfile::tempdir()?;
        let ws = tmp.path().join(Uuid::new_v4().to_string());
        let project = ws.join("project");
        let history = ws.join("history");
        crate::disk::mkdir(&ws)?;
        crate::disk::mkdir(&project)?;
        let note = project.join("note");
        fs::write(&note, "first")?;
        save(&ws, "origin", None, Some(1))?;
        fs::write(&note, "pinned")?;
        let pinned = save(&ws, "manual", None, Some(1))?;
        crate::pin(&ws, &pinned, true, false, Some(1))?;
        fs::write(&note, "previous")?;
        let previous = save(&ws, "manual", None, Some(1))?;
        fs::write(&note, "latest")?;
        let interrupt = |cut: &str, recovering: bool| -> Result<()> {
            let mut command = Command::new(env::current_exe()?);
            command
                .args([
                    "--exact",
                    "publication::repeated_loss_during_history_recovery_preserves_durable_edits",
                ])
                .env("BAY_TEST_INDEX_STAGE", cut)
                .env("BAY_TEST_RECONCILE_WORKSPACE", &ws);
            if recovering {
                command.env("BAY_TEST_RECOVER_ONLY", "1");
            }
            assert_eq!(command.status()?.signal(), Some(libc::SIGKILL), "{cut}");
            Ok(())
        };
        interrupt(stage, false)?;
        fs::write(&note, "newer than any save")?;
        fs::File::open(&note)?.sync_all()?;
        fs::File::open(&project)?.sync_all()?;
        for cut in ["collected-manifests", "collected-objects", "renamed"] {
            interrupt(cut, true)?;
            // Synchronize with release of the killed writer's lock via a
            // shared read. The dashboard summary deliberately never waits.
            assert_eq!(crate::verify_all(&ws)?, 3);
            assert!(crate::index_summary(&ws)?.interrupted);
        }
        crate::reconcile(&ws)?;
        crate::reconcile(&ws)?;
        let points = list(&ws)?;
        assert!(!crate::index_summary(&ws)?.interrupted);
        assert_eq!(points.len(), 3);
        assert!(points[2].protected && points[1].pinned);
        assert_eq!(points[1].id, pinned);
        assert_eq!(points[0].id == previous, stage != "published");
        let last = if stage == "published" {
            "latest"
        } else {
            "previous"
        };
        for (point, expected) in points.iter().zip([last, "pinned", "first"]) {
            let out = tmp.path().join(&point.id);
            crate::disk::mkdir(&out)?;
            materialize(&ws, &point.id, &out)?;
            assert_eq!(fs::read_to_string(out.join("note"))?, expected);
        }
        assert_eq!(fs::read_to_string(note)?, "newer than any save");
        for dir in ["objects", "manifests"] {
            assert_eq!(fs::read_dir(history.join(dir))?.count(), 3);
        }
        for entry in fs::read_dir(history)? {
            assert!(!entry?.file_name().as_encoded_bytes().starts_with(b"."));
        }
    }
    Ok(())
}

fn stop(ws: &Path) -> Result<String> {
    save_once(ws, "on_stop", None, Some(1), "stop-2")
}

#[test]
fn interrupted_stop_publishes_one_complete_generation() -> Result<()> {
    if let Some(path) = env::var_os("BAY_TEST_INDEX_WORKSPACE") {
        stop(Path::new(&path))?;
        panic!("publication stage not reached");
    }
    for stage in ["staged", "renamed", "published"] {
        let tmp = tempfile::tempdir()?;
        let ws = tmp.path().join(Uuid::new_v4().to_string());
        crate::disk::mkdir(&ws)?;
        crate::disk::mkdir(&ws.join("project"))?;
        let file = ws.join("project/note");
        fs::write(&file, "beginning")?;
        save(&ws, "origin", None, Some(1))?;
        fs::write(&file, "previous")?;
        let previous = save(&ws, "manual", None, Some(1))?;
        fs::write(&file, "latest")?;
        let status = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "publication::interrupted_stop_publishes_one_complete_generation",
            ])
            .env("BAY_TEST_INDEX_STAGE", stage)
            .env("BAY_TEST_INDEX_WORKSPACE", &ws)
            .status()?;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        let points = list(&ws)?;
        assert_eq!(points.len(), 2);
        assert_eq!(points[1].id, "origin");
        assert_eq!(points[0].id == previous, stage == "staged");
        let recovery = tmp.path().join("recovery");
        crate::disk::mkdir(&recovery)?;
        materialize(&ws, &points[0].id, &recovery)?;
        let expected = if stage == "staged" {
            "previous"
        } else {
            "latest"
        };
        assert_eq!(fs::read_to_string(recovery.join("note"))?, expected);
        let id = stop(&ws)?;
        assert_eq!(stop(&ws)?, id);
        assert_eq!(list(&ws)?[0].sequence, 3);
        verify(&ws, &id)?;
        verify(&ws, "origin")?;
        assert_eq!(fs::read_to_string(file)?, "latest");
        for entry in fs::read_dir(ws.join("history"))? {
            let name = entry?.file_name();
            assert!(name != "capture" && !name.as_encoded_bytes().starts_with(b".index-"));
        }
    }
    Ok(())
}
