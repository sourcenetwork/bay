use bay_history::SessionCapture::{Encrypted, Files, Incomplete};
use bay_history::{
    BeforeRestore, Error, Result, latest_session, list, review_session, save, save_session,
    save_with_session, session_bytes, usage, verify,
};
use std::fs::{self, Permissions};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use tempfile::TempDir;
use uuid::Uuid;

fn workspace() -> Result<(TempDir, PathBuf)> {
    let tmp = tempfile::tempdir()?;
    let ws = tmp.path().canonicalize()?.join(Uuid::new_v4().to_string());
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(ws.join("project"))?;
    save(&ws, "origin", None, None)?;
    Ok((tmp, ws))
}

#[test]
fn timer_compares_files_ciphertext_and_incomplete_coverage() -> Result<()> {
    let (_tmp, ws) = workspace()?;
    let timer = |capture| save_with_session(&ws, "timer", None, Some(2), None, capture);
    assert_eq!(timer(Files)?, "origin");
    let first = timer(Encrypted(b"one"))?;
    assert_eq!(timer(Encrypted(b"one"))?, first);
    let second = timer(Encrypted(b"two"))?;
    assert_ne!(first, second);
    let failed = timer(Incomplete("missing"))?;
    assert_ne!(failed, second);
    assert_eq!(timer(Incomplete("missing"))?, failed);
    let point = &list(&ws)?[0];
    assert_eq!(point.session_issue.as_deref(), Some("missing"));
    assert_eq!(serde_json::to_value(point)?["session_issue"], "missing");
    assert!(!point.session);
    assert_eq!(latest_session(&ws, |_| true)?.unwrap(), b"two");
    let changed = timer(Incomplete("key"))?;
    assert_ne!(changed, failed);
    assert!(latest_session(&ws, |_| true)?.is_none());
    let files = timer(Files)?;
    assert_ne!(files, changed);
    assert_eq!(timer(Files)?, files);
    for code in ["", "/private/path", "full error text", "key\n"] {
        assert!(timer(Incomplete(code)).is_err());
    }
    assert_eq!(list(&ws)?[0].id, files);
    Ok(())
}

#[test]
fn automatic_sessions_share_objects_and_preserve_stop_replay_and_expiry() -> Result<()> {
    let (_tmp, ws) = workspace()?;
    let session = Encrypted(b"sealed");
    let open = save_with_session(&ws, "on_open", None, Some(2), None, session)?;
    let stop = |capture| {
        save_with_session(
            &ws,
            "explicit_stop",
            None,
            Some(2),
            Some("vm-stop:one"),
            capture,
        )
    };
    let id = stop(session)?;
    assert_eq!(stop(session)?, id);
    assert!(stop(Files).is_err());
    assert!(stop(Incomplete("missing")).is_err());
    assert!(stop(Encrypted(b"other")).is_err());
    assert_eq!(fs::read_dir(ws.join("history/objects"))?.count(), 1);
    let points = list(&ws)?;
    assert_eq!(points[0].cause, "stop");
    assert!(points[0].explicit_stop);
    assert_eq!(points[0].reason.as_deref(), Some("operator"));
    assert_eq!(points[1].cause, "open");
    assert!(points[1].operation.is_none());
    let mut operations = Vec::new();
    let counts =
        bay_history::verify_sessions(&ws, None, &mut |point, _, op, bytes| -> Result<()> {
            operations.push((point.to_owned(), op.to_owned()));
            assert_eq!(bytes, b"sealed");
            Ok(())
        })?;
    assert_eq!(counts, (3, 2));
    assert_eq!(
        operations,
        [
            (open.clone(), String::new()),
            (id, "vm-stop:one".to_owned())
        ]
    );
    let plan = bay_history::next_save(&ws, Some(2))?;
    assert_eq!(plan.expiring_sessions.len(), 1);
    assert!(plan.expiring_sessions.contains(&open));
    save(&ws, "manual", None, Some(2))?;
    assert!(matches!(verify(&ws, &open), Err(Error::Expired(_))));
    assert_eq!(latest_session(&ws, |_| true)?.unwrap(), b"sealed");
    assert_eq!(usage(&ws)?.session_points, 1);
    Ok(())
}

#[test]
fn reviewed_paired_capture_promotion_and_reset_keep_their_coverage() -> Result<()> {
    let (tmp, ws) = workspace()?;
    let host = tmp.path().join("host");
    fs::create_dir(&host)?;
    let paired = |review: &bay_history::CaptureReview| {
        bay_history::save_host_with_session(
            &ws,
            &host,
            review,
            "pair",
            None,
            None,
            Incomplete("notes"),
        )
    };
    assert!(paired(&bay_history::review_host(&ws, &host, false)?).is_err());
    let stale = review_session(&ws, Some(&host))?;
    let budget = bay_history::review_budget(&ws, Some(1 << 20))?;
    bay_history::set_budget(&ws, &budget)?;
    assert!(paired(&stale).is_err());
    paired(&review_session(&ws, Some(&host))?)?;
    let promote =
        || bay_history::promote_matched_with_session(&ws, &host, "apply", None, Encrypted(b"pair"));
    let id = promote()?;
    assert_eq!(promote()?, id);
    let points = list(&ws)?;
    assert!(points[0].protected && points[0].session);
    assert_eq!(points[0].cause, "apply-matched");
    assert_eq!(points[1].coverage, "paired");
    assert_eq!(points[1].session_issue.as_deref(), Some("notes"));
    let review = bay_history::review_reset(&ws, Some(&host))?;
    bay_history::reset_with_capture(&ws, Some(&host), &review, Encrypted(b"pair"))?;
    assert_eq!(session_bytes(&ws, "origin")?, b"pair");
    let points = list(&ws)?;
    assert_eq!(points.len(), 1);
    assert!(points[0].protected && points[0].operation.is_none());
    assert_eq!(points[0].reason.as_deref(), Some("reset"));
    Ok(())
}

#[test]
fn oversized_preimage_session_does_not_exchange_or_expire_before_retry() -> Result<()> {
    let (_tmp, ws) = workspace()?;
    let old = save_with_session(&ws, "open", None, Some(1), None, Encrypted(b"old"))?;
    let limit = usage(&ws)?.charged_bytes + 4096;
    bay_history::set_budget(&ws, &bay_history::review_budget(&ws, Some(limit))?)?;
    fs::write(ws.join("project/item"), "changed")?;
    let preview = bay_history::preview(&ws, "origin")?;
    let restore = |capture| {
        bay_history::restore_reviewed(
            &ws,
            "origin",
            &preview,
            BeforeRestore::SaveWithSession {
                retain: Some(1),
                capture,
            },
        )
    };
    assert!(matches!(
        restore(Encrypted(&[0x55; 16384])),
        Err(Error::Budget { .. })
    ));
    assert_eq!(session_bytes(&ws, &old)?, b"old");
    assert_eq!(fs::read(ws.join("project/item"))?, b"changed");
    assert!(bay_history::receipts(&ws)?.is_empty());
    restore(Incomplete("budget"))?;
    let point = &list(&ws)?[0];
    assert_eq!(point.session_issue.as_deref(), Some("budget"));
    assert_eq!(
        bay_history::saved_file(&ws, &point.id, "item", 32)?,
        b"changed"
    );
    assert!(matches!(verify(&ws, &old), Err(Error::Expired(_))));
    assert!(!ws.join("project/item").exists());
    Ok(())
}

#[test]
fn save_review_identifies_only_rolling_conversations_lost_by_count() -> Result<()> {
    let (_tmp, ws) = workspace()?;
    let capture = |op| {
        save_session(
            &ws,
            None,
            &review_session(&ws, None)?,
            op,
            None,
            None,
            b"sealed",
        )
    };
    let first = capture("first")?;
    let pinned = capture("keep")?;
    bay_history::pin(&ws, &pinned, true, false, None)?;
    let ordinary = save(&ws, "manual", Some("before release"), None)?;
    let last = capture("last")?;
    let review = bay_history::next_save(&ws, Some(2))?;
    let (compact, details) = bay_history::next_save_review(&ws, Some(2))?;
    assert_eq!(
        serde_json::to_value(&review)?,
        serde_json::to_value(&compact)?
    );
    assert!(details[&first].session);
    assert_eq!(details[&ordinary].label.as_deref(), Some("before release"));
    assert!(!details[&ordinary].session);
    assert!(!details.contains_key(&pinned) && !details.contains_key(&last));
    assert_eq!(review.expiring, [first.as_str(), ordinary.as_str()]);
    assert_eq!(
        review.expiring_sessions.iter().collect::<Vec<_>>(),
        [&first]
    );
    assert!(
        bay_history::next_save(&ws, None)?
            .expiring_sessions
            .is_empty()
    );
    let all = bay_history::next_save(&ws, Some(1))?.expiring_sessions;
    assert!(all.len() == 2 && all.contains(&first) && all.contains(&last));
    save(&ws, "manual", None, Some(2))?;
    assert_eq!(session_bytes(&ws, &pinned)?, b"sealed");
    assert_eq!(session_bytes(&ws, &last)?, b"sealed");
    Ok(())
}

#[test]
fn paired_session_travels_with_history_but_not_extracted_trees() -> Result<()> {
    let (tmp, ws) = workspace()?;
    let host = ws.parent().unwrap().join("host");
    fs::create_dir(&host)?;
    fs::write(host.join("file"), "public")?;
    fs::write(ws.join("project/file"), "draft")?;
    let mut bytes = vec![0x95; 1 << 20];
    bytes.extend([0xf5, 0x17]);
    let review = review_session(&ws, Some(&host))?;
    let id = save_session(&ws, Some(&host), &review, "paired", None, None, &bytes)?;
    let points = list(&ws)?;
    assert_eq!(points[0].coverage, "paired");
    assert_eq!(points[0].logical_bytes, 11 + bytes.len() as u64);
    assert_eq!(
        points[0].tree_sha256,
        Some(bay_history::fingerprint(&ws.join("project"))?)
    );
    let timeline = serde_json::to_value(&points)?;
    assert_eq!(timeline[0]["session"], true);
    assert!(timeline[1].get("session").is_none());
    assert!(session_bytes(&ws, "origin").is_err());
    assert_eq!(bay_history::preview(&ws, &id)?.logical_bytes, 5);

    // A relocated history with the same workspace identity is self-contained.
    let relocated = tmp.path().join("archive").join(ws.file_name().unwrap());
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&relocated)?;
    fs::rename(ws.join("history"), relocated.join("history"))?;
    verify(&relocated, &id)?;
    assert_eq!(session_bytes(&relocated, &id)?, bytes);
    for (name, expected) in [("workspace", "draft"), ("original", "public")] {
        let dest = tmp.path().join(name);
        fs::DirBuilder::new().mode(0o700).create(&dest)?;
        if name == "workspace" {
            bay_history::materialize(&relocated, &id, &dest)?;
        } else {
            bay_history::materialize_host(&relocated, &id, &dest)?;
        }
        assert_eq!(fs::read_to_string(dest.join("file"))?, expected);
        assert_eq!(fs::read_dir(dest)?.count(), 1);
    }
    Ok(())
}

#[test]
fn stale_incomplete_or_conflicting_session_saves_cannot_publish() -> Result<()> {
    let (_tmp, ws) = workspace()?;
    let host = ws.parent().unwrap().join("host");
    fs::create_dir(&host)?;
    let host_only = bay_history::review_host(&ws, &host, false)?;
    let paired = review_session(&ws, Some(&host))?;
    let attempt = |review: &bay_history::CaptureReview| {
        save_session(&ws, Some(&host), review, "pair", None, None, &[0x97])
    };
    assert!(attempt(&host_only).is_err());
    fs::write(host.join("file"), "changed")?;
    assert!(attempt(&paired).is_err());
    let review = review_session(&ws, None)?;
    let save_bytes = |review: &bay_history::CaptureReview, bytes: &[u8]| {
        save_session(&ws, None, review, "one", None, None, bytes)
    };
    assert!(save_bytes(&review, &[]).is_err());
    assert!(save_bytes(&review, &vec![0; (17 << 20) + 1]).is_err());
    fs::write(ws.join("project/file"), "changed")?;
    assert!(save_bytes(&review, &[0x97]).is_err());
    assert_eq!(list(&ws)?.len(), 1);
    let review = review_session(&ws, None)?;
    save(&ws, "manual", None, None)?;
    assert!(save_bytes(&review, &[0x97]).is_err());
    let id = save_bytes(&review_session(&ws, None)?, &[0x97])?;
    let next = review_session(&ws, None)?;
    assert_eq!(save_bytes(&next, &[0x97])?, id);
    assert!(save_bytes(&next, &[0x98]).is_err());
    assert!(bay_history::save_once(&ws, "manual", None, None, "one").is_err());
    assert_eq!(session_bytes(&ws, &id)?, [0x97]);
    Ok(())
}

#[test]
fn budget_and_reset_track_shared_ciphertext_until_last_reference() -> Result<()> {
    let (_tmp, ws) = workspace()?;
    let bytes = [0x97; 4096];
    let capture = |op| {
        save_session(
            &ws,
            None,
            &review_session(&ws, None)?,
            op,
            None,
            None,
            &bytes,
        )
    };
    let first = capture("first")?;
    let used = usage(&ws)?;
    assert_eq!(used.logical_bytes, bytes.len() as u64);
    let second = capture("second")?;
    let manifest = ws
        .join("history/manifests")
        .join(&list(&ws)?[0].manifest_sha256);
    let both = usage(&ws)?;
    assert_eq!(
        both.charged_bytes - used.charged_bytes,
        manifest.metadata()?.len()
    );
    let plan = bay_history::review_budget(&ws, Some(both.charged_bytes - 1))?;
    assert_eq!(both.session_points, 2);
    assert_eq!(plan.usage().expiring, [first.as_str()]);
    assert_eq!(plan.usage().expiring_sessions, [first.as_str()]);
    let detail = &plan.usage().expiring_details[&first];
    assert!(detail.session);
    assert_eq!(detail.coverage, "workspace");
    assert!(!plan.usage().expiring_details.contains_key(&second));
    assert_eq!(plan.usage().session_points, 1);
    assert_eq!(usage(&ws)?.session_points, 2);
    let committed = bay_history::set_budget(&ws, &plan)?;
    assert_eq!(committed.expiring_sessions, plan.usage().expiring_sessions);
    assert_eq!(usage(&ws)?.session_points, 1);
    assert!(matches!(session_bytes(&ws, &first), Err(Error::Expired(_))));
    assert_eq!(session_bytes(&ws, &second)?, bytes);
    let review = review_session(&ws, None)?;
    assert!(matches!(
        save_session(&ws, None, &review, "large", None, Some(1), &[0x55; 16384]),
        Err(Error::Budget { .. })
    ));
    bay_history::reconcile(&ws)?;
    assert_eq!(session_bytes(&ws, &second)?, bytes);
    let impact = bay_history::reset_impact(&ws, None)?;
    assert_eq!(impact.retiring_bytes, usage(&ws)?.charged_bytes);
    bay_history::reset(&ws, None, &impact.review)?;
    assert!(matches!(
        session_bytes(&ws, &second),
        Err(Error::Missing(_))
    ));
    assert!(fs::read_dir(ws.join("history/objects"))?.next().is_none());
    assert!(!list(&ws)?[0].session);
    assert_eq!(usage(&ws)?.session_points, 0);
    Ok(())
}

#[test]
fn matching_project_bytes_cannot_substitute_for_an_encrypted_component() -> Result<()> {
    let (_tmp, ws) = workspace()?;
    let bytes = b"identical bytes in two protection domains";
    fs::write(ws.join("project/note"), bytes)?;
    let point = save_session(
        &ws,
        None,
        &review_session(&ws, None)?,
        "one",
        None,
        Some(1),
        bytes,
    )?;
    let dir = ws.join("history/objects");
    let protected = fs::read_dir(&dir)?
        .filter_map(|entry| entry.ok())
        .find(|entry| {
            entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(b"session-")
        })
        .unwrap()
        .path();
    let charge = usage(&ws)?.charged_bytes;
    let saved = ws.join("held");
    fs::rename(&protected, &saved)?;
    assert!(session_bytes(&ws, &point).is_err());
    assert!(verify(&ws, &point).is_err());
    assert!(usage(&ws).is_err());
    fs::rename(&saved, &protected)?;
    assert_eq!(session_bytes(&ws, &point)?, bytes);
    let next = save(&ws, "manual", None, Some(1))?;
    assert!(!protected.exists());
    assert!(usage(&ws)?.charged_bytes < charge);
    assert_eq!(bay_history::saved_file(&ws, &next, "note", 128)?, bytes);
    Ok(())
}

#[test]
fn damaged_ciphertext_fails_verification_and_cannot_be_reused() -> Result<()> {
    let (_tmp, ws) = workspace()?;
    let review = review_session(&ws, None)?;
    let id = save_session(&ws, None, &review, "one", None, None, &[0xfc])?;
    let object = fs::read_dir(ws.join("history/objects"))?
        .next()
        .unwrap()?
        .path();
    let mut damaged = fs::read(&object)?;
    *damaged.last_mut().unwrap() ^= 1;
    fs::set_permissions(&object, Permissions::from_mode(0o600))?;
    fs::write(object, damaged)?;
    assert!(verify(&ws, &id).is_err());
    assert!(session_bytes(&ws, &id).is_err());
    assert!(latest_session(&ws, |_| true).is_err());
    let review = review_session(&ws, None)?;
    assert!(save_session(&ws, None, &review, "two", None, Some(1), &[0xfc]).is_err());
    assert_eq!(list(&ws)?[0].id, id);
    verify(&ws, "origin")?;
    Ok(())
}
