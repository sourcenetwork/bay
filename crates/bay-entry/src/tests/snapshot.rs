use super::*;
use serde_json::{Value, json};
use std::os::unix::fs::MetadataExt;

const NEW: &str = "00000000-0000-4000-8000-000000000010";
const PI: &str = "home/.pi/agent/sessions";
const BLOBS: &str = "home/.omp/agent/blobs";
const STAMP: &str = "2026-12-16T00:06:52.683Z";
const NOTE: &str = "home/private-note";
const RECOVERED: &str = "home/.bay/recovered-notes";

fn message(content: Value) -> Value {
    json!({"type":"message", "id":"a", "parentId":null, "timestamp":STAMP,
        "message":{"role":"user", "content":content}})
}

fn journal(ws: &Path, dir: &str, row: Value) -> Result<PathBuf> {
    let dir = ws.join(dir);
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("source_{OTHER}.jsonl"));
    let h = json!({"type":"session", "version":3, "cwd":CWD, "id":OTHER, "timestamp":STAMP});
    fs::write(&path, format!("{h}\n{row}\n"))?;
    Ok(path)
}

#[test]
fn recorded_reason_follows_the_last_branch_without_echoing_untrusted_fields() -> Result<()> {
    for (kind, dir) in [("omp", BUCKET), ("pi", PI)] {
        let tmp = tempdir()?;
        let path = journal(tmp.path(), dir, message(json!("private")))?;
        let base = fs::read_to_string(&path)?;
        let reason = |rows: &[Value]| -> Result<Option<&'static str>> {
            let mut text = base.clone();
            for row in rows {
                text.push_str(&row.to_string());
                text.push('\n');
            }
            fs::write(&path, text)?;
            let data = snapshot(tmp.path(), kind, OTHER, CWD)?;
            let (summary, reason) = snapshot_inspection(&data, kind, CWD)?;
            assert!(snapshot_inspection(&data, kind, "/work/repo/other").is_err());
            assert_eq!(summary, snapshot_summary(&data)?);
            assert!(!summary.to_string().contains("private"));
            Ok(reason)
        };
        let reply = |id: &str, stop: &str| json!({"type":"message","id":id,"parentId":"a","message":{"role":"assistant","content":"private","stopReason":stop}});
        let failed = reply("b", "error");
        let stopped = reply("c", "stop");
        let usage = if kind == "omp" {
            "model_usage"
        } else {
            "usage"
        };
        let aux = json!({"type":usage,"id":"d","parentId":"b","purpose":"composer-prediction","stopReason":"stop"});
        assert_eq!(reason(&[failed.clone(), stopped, aux])?, Some("error"));
        let next = json!({"type":"message","id":"e","parentId":"b","message":{"role":"user","content":"private"}});
        assert_eq!(reason(&[failed, next])?, None);
        assert_eq!(reason(&[reply("x", "private\x1b")])?, None);
        for stop in ["stop", "error", "length", "aborted", "toolUse"] {
            assert_eq!(reason(&[reply("b", stop)])?, Some(stop));
        }
    }
    Ok(())
}

#[test]
fn guest_terminal_requires_safe_storage_even_without_a_record() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir()?;
    let ws = dir.path();
    let state = ws.join("home/.bay");
    let preview = || guest_resume_directory(ws, "none", CWD);
    fs::create_dir_all(&state)?;
    for mode in [0o775, 0o555] {
        fs::set_permissions(&state, fs::Permissions::from_mode(mode))?;
        assert!(matches!(preview(), Err(Error::UnsafeFile)));
        assert_eq!(fs::read_dir(&state)?.count(), 0);
    }
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700))?;
    let lock = state.join("lock");
    fs::write(&lock, "")?;
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o400))?;
    assert!(matches!(preview(), Err(Error::UnsafeFile)));
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600))?;
    assert_eq!(preview()?, None);
    let path = state.join("terminal.json");
    fs::write(&path, b"{}")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o660))?;
    assert!(matches!(preview(), Err(Error::UnsafeFile)));
    Ok(())
}

fn guest_record(ws: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let state = ws.join("home/.bay");
    fs::create_dir_all(&state)?;
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700))?;
    let path = state.join("terminal.json");
    fs::write(&path, "")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    Ok(path)
}

#[test]
fn changing_to_manual_observes_but_never_launches_retired_guest_journals() -> Result<()> {
    for (kind, sessions) in [("omp", BUCKET), ("pi", PI)] {
        let dir = tempdir()?;
        let ws = dir.path();
        let terminal = guest_record(ws)?;
        let record = json!({"Config":{"mode":kind,"cwd":CWD,"argv":[kind]},
            "LastCwd":CWD,"ID":OTHER,"Verified":true,"IdleStopped":false});
        fs::write(&terminal, record.to_string())?;
        let preview = || guest_resume_directory(ws, "none", "/work/repo");
        assert_eq!(preview()?, None);
        let path = journal(ws, sessions, message(json!("guest")))?;
        let copy = path.with_file_name(format!("duplicate_{OTHER}.jsonl"));
        fs::copy(&path, &copy)?;
        assert!(matches!(preview(), Err(Error::Ambiguous)));
        fs::remove_file(copy)?;
        fs::write(
            &path,
            format!(
                "{}\nuncommitted",
                json!({"type":"session","version":4,"id":OTHER,"cwd":CWD})
            ),
        )?;
        assert_eq!(preview()?, None);
        fs::write(path, "malformed\n")?;
        assert!(matches!(preview(), Err(Error::Header)));
    }
    Ok(())
}

#[test]
fn guest_directory_depends_on_the_exact_portable_entry() -> Result<()> {
    let dir = tempdir()?;
    let ws = dir.path();
    let resume = || guest_resume_directory(ws, "none", CWD);
    assert_eq!(resume()?, None);
    let path = guest_record(ws)?;
    let mut record = json!({"Config":{"mode":"none","cwd":CWD,"argv":null},
        "LastCwd":"/work/repo/other","ID":"","Verified":false,"IdleStopped":false});
    fs::write(&path, record.to_string())?;
    assert_eq!(resume()?.as_deref(), Some("/work/repo/other"));
    assert_eq!(guest_resume_directory(ws, "shell", CWD)?, None);
    assert_eq!(guest_resume_directory(ws, "none", "/work/repo")?, None);
    record["LastCwd"] = json!("/work/repo/../home");
    fs::write(&path, record.to_string())?;
    assert!(resume().is_err());
    record["Config"]["mode"] = json!("shell");
    record["Config"]["argv"] = json!(["custom"]);
    fs::write(&path, record.to_string())?;
    assert_eq!(guest_resume_directory(ws, "shell", CWD)?, None);
    fs::remove_file(&path)?;
    symlink("/dev/null", path)?;
    assert!(resume().is_err());
    Ok(())
}

#[test]
fn cold_guest_snapshot_requires_exact_verified_selection() -> Result<()> {
    for (kind, sessions) in [("omp", BUCKET), ("pi", PI)] {
        let dir = tempdir()?;
        let ws = dir.path();
        let selected = || guest_selected(ws, kind, CWD);
        assert!(selected()?.is_none());
        let terminal = guest_record(ws)?;
        let mut record = json!({"Config":{"mode":kind, "cwd":CWD, "argv":[kind]},
            "LastCwd":CWD, "ID":OTHER, "Verified":true, "IdleStopped":false});
        fs::write(&terminal, record.to_string())?;
        let id = selected()?.unwrap();
        assert_eq!(id, OTHER);
        assert!(snapshot(ws, kind, &id, CWD).is_err());
        let file = journal(ws, sessions, message(json!("guest")))?;
        let bytes = snapshot(ws, kind, &id, CWD)?;
        assert_eq!(inspect_snapshot(&bytes, kind, CWD)?, OTHER);
        assert!(guest_selected(ws, kind, "/work/repo").is_err());
        assert!(guest_selected(ws, if kind == "pi" { "omp" } else { "pi" }, CWD).is_err());
        record["Verified"] = json!(false);
        fs::write(&terminal, record.to_string())?;
        assert!(selected().is_err());
        record["IdleStopped"] = json!(true);
        fs::write(&terminal, record.to_string())?;
        assert!(selected()?.is_none());
        record["IdleStopped"] = json!(false);
        record["ID"] = json!("");
        fs::write(&terminal, record.to_string())?;
        assert!(selected()?.is_none());
        fs::write(&terminal, b"{")?;
        assert!(selected().is_err());
        fs::remove_file(&terminal)?;
        symlink(file, terminal)?;
        assert!(selected().is_err());
    }
    Ok(())
}

fn image(bytes: &[u8]) -> (String, Value) {
    let hash = format!("{:x}", Sha256::digest(bytes));
    let block =
        json!({"type":"image", "mimeType":"image/png", "data":format!("blob:sha256:{hash}")});
    (hash, block)
}

#[test]
fn omp_round_trip_preserves_slots_branches_and_only_verified_attachments() -> Result<()> {
    let from = tempdir()?;
    let ws = from.path();
    let bytes = b"\x89PNG\0\xff";
    let (hash, block) = image(bytes);
    let file = journal(ws, BUCKET, message(json!([block, block])))?;
    let mut slot = json!({"type":"title", "v":1, "title":OTHER, "updatedAt":STAMP, "pad":""});
    slot["pad"] = json!(" ".repeat(255 - slot.to_string().len()));
    let mut source = format!("{slot}\n{}", fs::read_to_string(&file)?);
    for id in ["first", "second"] {
        let mut sibling = message(json!(OTHER));
        sibling["id"] = json!(id);
        sibling["parentId"] = json!("a");
        source.push_str(&format!("{sibling}\n"));
    }
    fs::write(&file, &source)?;
    let blobs = ws.join(BLOBS);
    fs::create_dir_all(&blobs)?;
    fs::write(blobs.join(&hash), bytes)?;
    fs::hard_link(blobs.join(&hash), blobs.join(format!("{hash}.png")))?;
    let private = "unrelated-private-state";
    fs::write(blobs.join("unused"), private)?;
    fs::write(ws.join("home/.omp/agent/agent.db"), private)?;
    fs::write(ws.join(BUCKET).join(format!("other_{NEW}.jsonl")), private)?;
    let data = snapshot(ws, "omp", OTHER, CWD)?;
    assert_eq!(inspect_snapshot(&data, "omp", CWD)?, OTHER);
    assert_eq!(
        snapshot_summary(&data)?,
        json!({"adapter_version":1,"transcript_version":3,
        "transcript_bytes":source.len(), "attachment_count":1, "attachment_bytes":bytes.len()})
    );
    assert!(!data.windows(private.len()).any(|v| v == private.as_bytes()));
    let to = tempdir()?;
    let target = to.path();
    preview_import(target, &data, "omp", CWD, NEW)?;
    assert!(!target.join("home").exists());
    import_snapshot(target, &data, "omp", CWD, NEW)?;
    assert!(matches!(
        preview_import(target, &data, "omp", CWD, NEW),
        Err(Error::Collision)
    ));
    assert_eq!(selected(target, "omp")?, None);
    assert_eq!(fs::read(target.join(BLOBS).join(&hash))?, bytes);
    let file = target
        .join(BUCKET)
        .join(format!("2026-12-16T00-06-52-683Z_{NEW}.jsonl"));
    let expected = source.replacen(
        &format!("\"id\":\"{OTHER}\""),
        &format!("\"id\":\"{NEW}\""),
        1,
    );
    assert_eq!(fs::read_to_string(&file)?, expected);
    assert_eq!(fs::metadata(&file)?.mode() & 0o077, 0);
    select(target, "omp", NEW, CWD)?;
    assert_eq!(prepare(target, "omp", &[], CWD)?[2], guest(target, &file));
    let next = snapshot(target, "omp", NEW, CWD)?;
    assert_eq!(inspect_snapshot(&next, "omp", CWD)?, NEW);
    Ok(())
}

#[test]
fn pi_import_preserves_selection_and_never_reuses_a_lazy_or_existing_id() -> Result<()> {
    let dir = tempdir()?;
    let ws = dir.path();
    let content = json!([{"type":"image", "mimeType":"image/png", "data":"aGk="}]);
    let file = journal(ws, PI, message(content))?;
    let original = fs::read(&file)?;
    let data = snapshot(ws, "pi", OTHER, CWD)?;
    let lazy = prepare(ws, "pi", &[], CWD)?[6].clone();
    for bad in [&lazy[..], OTHER, "../bad"] {
        assert!(preview_import(ws, &data, "pi", CWD, bad).is_err());
        assert!(import_snapshot(ws, &data, "pi", CWD, bad).is_err());
    }
    fs::write(ws.join("home/.bay/pi-active"), NEW)?;
    assert!(matches!(
        import_snapshot(ws, &data, "pi", CWD, NEW),
        Err(Error::Collision)
    ));
    assert_eq!(selected(ws, "pi")?, Some(lazy));
    select(ws, "pi", OTHER, CWD)?;
    import_snapshot(ws, &data, "pi", CWD, NEW)?;
    assert_eq!(selected(ws, "pi")?.as_deref(), Some(OTHER));
    assert_eq!(fs::read(&file)?, original);
    let next = snapshot(ws, "pi", NEW, CWD)?;
    assert_eq!(inspect_snapshot(&next, "pi", CWD)?, NEW);
    assert!(import_snapshot(ws, &data, "pi", CWD, NEW).is_err());
    assert_eq!(snapshot(ws, "pi", NEW, CWD)?, next);
    select(ws, "pi", NEW, CWD)?;
    assert!(prepare(ws, "pi", &[], CWD)?[6].ends_with(&format!("_{NEW}.jsonl")));
    Ok(())
}

#[test]
fn pi_private_note_is_explicit_bounded_and_never_overwrites_current_state() -> Result<()> {
    let from = tempdir()?;
    let ws = from.path();
    journal(ws, PI, message(json!("example")))?;
    let capture = || snapshot_with_options(ws, "pi", OTHER, CWD, true, true);
    let plain = snapshot(ws, "pi", OTHER, CWD)?;
    let secret = "unrelated-guest-configuration";
    for name in ["auth.json", "settings.json"] {
        fs::write(ws.join("home/.pi/agent").join(name), secret)?;
    }
    assert_eq!(capture()?, plain);
    let path = ws.join(NOTE);
    let note = b"synthetic\x00note\xff";
    fs::write(&path, note)?;
    assert_eq!(
        snapshot_with_options(ws, "pi", OTHER, CWD, true, false)?,
        plain
    );
    let data = capture()?;
    assert!(!data.windows(secret.len()).any(|s| s == secret.as_bytes()));
    assert_eq!(inspect_snapshot(&data, "pi", CWD)?, OTHER);
    assert!(inspect_snapshot(&data, "omp", CWD).is_err());
    let summary = snapshot_summary(&data)?;
    assert_eq!(summary["adapter_version"], 5);
    assert_eq!(summary["private_note_bytes"], note.len());
    assert!(!summary.to_string().contains("synthetic"));
    assert_eq!(snapshot_records(&data)?.collect::<Vec<_>>().concat(), data);
    let to = tempdir()?;
    let target = to.path();
    let mut broken = data[..data.len() - 32].to_vec();
    let start = b"bay-entry\0\x05".len();
    broken[start..start + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    broken.extend_from_slice(&Sha256::digest(&broken));
    assert!(import_snapshot(target, &broken, "pi", CWD, NEW).is_err());
    assert!(snapshot_records(&broken).is_err());
    assert!(!target.join("home").exists());

    let recovered = target.join(RECOVERED).join(NEW);
    fs::create_dir_all(recovered.parent().unwrap())?;
    fs::write(target.join(NOTE), "current")?;
    fs::write(&recovered, "another recovery")?;
    assert!(matches!(
        preview_import(target, &data, "pi", CWD, NEW),
        Err(Error::Collision)
    ));
    assert!(matches!(
        import_snapshot(target, &data, "pi", CWD, NEW),
        Err(Error::Collision)
    ));
    assert_eq!(fs::read(&recovered)?, b"another recovery");
    fs::remove_file(&recovered)?;
    fs::remove_dir(target.join(RECOVERED))?;
    symlink(ws, target.join(RECOVERED))?;
    assert!(import_snapshot(target, &data, "pi", CWD, NEW).is_err());
    assert!(!ws.join(NEW).exists());
    fs::remove_file(target.join(RECOVERED))?;
    import_snapshot(target, &data, "pi", CWD, NEW)?;
    assert_eq!(fs::read(&recovered)?, note);
    assert_eq!(fs::metadata(&recovered)?.mode() & 0o077, 0);
    assert_eq!(fs::read(target.join(NOTE))?, b"current");
    assert_eq!(selected(target, "pi")?, None);
    fs::write(&path, [])?;
    assert_eq!(snapshot_summary(&capture()?)?["private_note_bytes"], 0);
    fs::File::create(path)?.set_len(16 * 1024 * 1024)?;
    assert!(matches!(capture(), Err(Error::SnapshotLimit)));
    Ok(())
}

#[test]
fn unsafe_note_cannot_authorize_reading_configuration() -> Result<()> {
    let from = tempdir()?;
    let ws = from.path();
    journal(ws, BUCKET, message(json!("conversation")))?;
    let source = ws.join("home/.omp/agent/auth.json");
    fs::write(&source, b"not a note")?;
    let path = ws.join(NOTE);
    let capture = || snapshot_with_options(ws, "omp", OTHER, CWD, true, true);
    let plain = snapshot(ws, "omp", OTHER, CWD)?;
    symlink(&source, &path)?;
    assert!(capture().is_err());
    assert_eq!(
        snapshot_with_options(ws, "omp", OTHER, CWD, true, false)?,
        plain
    );
    fs::remove_file(&path)?;
    fs::hard_link(&source, &path)?;
    assert!(matches!(capture(), Err(Error::UnsafeFile)));
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    assert!(matches!(capture(), Err(Error::UnsafeFile)));
    Ok(())
}

#[test]
fn text_only_omp_keeps_branches_changes_and_note_without_media_or_references() -> Result<()> {
    let from = tempdir()?;
    let ws = from.path();
    let external = b"native-blob-payload";
    let (hash, image) = image(external);
    let audio = "cHJpdmF0ZQ==";
    let content = json!([{"type":"text","text":"keep this"}, image,
        {"type":"audio","mimeType":"audio/wav","data":audio}]);
    let file = journal(ws, BUCKET, message(content))?;
    let side = file.with_extension("");
    fs::create_dir_all(side.join("blobs"))?;
    fs::create_dir_all(side.join("local"))?;
    fs::write(side.join("local/image-1.png"), external)?;
    fs::create_dir_all(ws.join(BLOBS))?;
    fs::write(ws.join(BLOBS).join(&hash), external)?;
    let change = json!({"type":"change","at":1,"tool":"write","agent":"Main",
        "path":"/work/repo/a","base":null,"edit":[[0,0,["start"]]],"sum":"12ab"});
    let log = format!("{change}\n");
    fs::write(side.join("changes.jsonl"), &log)?;
    fs::write(ws.join(NOTE), "old note")?;
    let full = || snapshot_with_options(ws, "omp", OTHER, CWD, true, true);
    let initial = full()?;
    let mut original = fs::read_to_string(&file)?;
    for id in ["left", "right"] {
        let mut branch = message(json!(id));
        branch["id"] = json!(id);
        branch["parentId"] = json!("a");
        original.push_str(&format!("{branch}\n"));
    }
    fs::write(&file, &original)?;
    let grown = full()?;
    let records: Vec<_> = snapshot_records(&grown)?.collect();
    assert_eq!(records.concat(), grown);
    let previous: Vec<_> = snapshot_records(&initial)?.collect();
    for record in &previous[2..previous.len() - 1] {
        assert!(records.contains(record));
    }
    fs::remove_dir_all(ws.join(BLOBS))?;
    let data = snapshot_with_options(ws, "omp", OTHER, CWD, false, true)?;
    for omitted in [external.as_slice(), hash.as_bytes(), audio.as_bytes()] {
        assert!(!data.windows(omitted.len()).any(|s| s == omitted));
    }
    let summary = snapshot_summary(&data)?;
    assert_eq!(summary["private_note_bytes"], 8);
    assert_eq!(summary["change_journal_bytes"], log.len());
    assert_eq!(summary["attachment_count"], 0);
    let to = tempdir()?;
    let target = to.path();
    import_snapshot(target, &data, "omp", CWD, NEW)?;
    assert_eq!(fs::read(target.join(RECOVERED).join(NEW))?, b"old note");
    assert!(!target.join(BLOBS).exists());
    let recovered = target
        .join(BUCKET)
        .join(format!("2026-12-16T00-06-52-683Z_{NEW}.jsonl"));
    let journal = fs::read_to_string(&recovered)?;
    for text in [
        "keep this",
        "Image omitted",
        "Audio omitted",
        "left",
        "right",
    ] {
        assert!(journal.contains(text));
    }
    let changes = recovered.with_extension("").join("changes.jsonl");
    assert_eq!(fs::read_to_string(changes)?, log);
    assert_eq!(fs::read_to_string(file)?, original);
    assert_eq!(
        inspect_snapshot(&snapshot(target, "omp", NEW, CWD)?, "omp", CWD)?,
        NEW
    );
    Ok(())
}

#[test]
fn pi_inline_media_and_opaque_nested_payloads_cannot_escape_opt_out() -> Result<()> {
    let from = tempdir()?;
    let ws = from.path();
    let image = json!({"type":"image","mimeType":"image/png","data":"dGVzdA=="});
    let file = journal(ws, PI, message(json!([image])))?;
    let edit = json!({"type":"context_edit","id":"b","parentId":"a","targetId":"a",
        "replacement":[image]});
    fs::write(&file, format!("{}{edit}\n", fs::read_to_string(&file)?))?;
    let data = snapshot_with_options(ws, "pi", OTHER, CWD, false, false)?;
    assert!(!data.windows(8).any(|s| s == b"dGVzdA=="));
    let to = tempdir()?;
    import_snapshot(to.path(), &data, "pi", CWD, NEW)?;
    let path = to
        .path()
        .join(PI)
        .join(format!("2026-12-16T00-06-52-683Z_{NEW}.jsonl"));
    assert_eq!(
        fs::read_to_string(path)?.matches("Image omitted").count(),
        2
    );

    for extra in [
        json!({"preview":image}),
        json!({"frames":[{"data":"dGVzdA=="}]}),
        json!({"image_url":"data:image/png;base64,dGVzdA=="}),
        json!({"preview":{"mimeType":"image/png","data":"dGVzdA=="}}),
        json!({"description":"image: DATA:Image/png;base64,dGVzdA=="}),
    ] {
        let mut row = message(json!("body"));
        row["message"]["details"] = extra;
        journal(ws, PI, row)?;
        assert!(matches!(
            snapshot_with_options(ws, "pi", OTHER, CWD, false, false),
            Err(Error::Attachment)
        ));
    }
    let cache = json!({"type":"custom","customType":"committed-head","id":"a","parentId":null,
        "data":{"systemPrompt":["local:// examples"],"modelKey":"model","wire":{"preview":image}}});
    journal(ws, BUCKET, cache)?;
    assert!(matches!(
        snapshot_with_options(ws, "omp", OTHER, CWD, false, false),
        Err(Error::Attachment)
    ));
    Ok(())
}

#[test]
fn rejects_bad_envelopes_and_unreferenced_bytes_before_touching_home() -> Result<()> {
    let dir = tempdir()?;
    journal(dir.path(), PI, message(json!("example")))?;
    let good = snapshot(dir.path(), "pi", OTHER, CWD)?;
    assert!(inspect_snapshot(&good, "omp", CWD).is_err());
    assert!(inspect_snapshot(&good, "pi", "/work/repo").is_err());
    assert!(inspect_snapshot(&good, "pi", "/other").is_err());
    let to = tempdir()?;
    let mut changed = good.clone();
    changed[9] ^= 1;
    let mut extra = good[..good.len() - 32].to_vec();
    extra.extend_from_slice(b"\0\0\0\x03abc");
    extra.extend_from_slice(&Sha256::digest(&extra));
    for bad in [&good[..10], &good[..good.len() - 1], &changed, &extra] {
        assert!(inspect_snapshot(bad, "pi", CWD).is_err());
        assert!(snapshot_summary(bad).is_err());
        assert!(import_snapshot(to.path(), bad, "pi", CWD, NEW).is_err());
    }
    assert!(!to.path().join("home").exists());
    Ok(())
}

#[test]
fn rejects_unsupported_controls_broken_trees_and_external_references() -> Result<()> {
    let dir = tempdir()?;
    let ws = dir.path();
    assert!(matches!(
        snapshot(ws, "omp", OTHER, CWD),
        Err(Error::Missing)
    ));
    for row in [
        json!({"type":"credential_pin", "id":"a", "parentId":null}),
        json!({"type":"custom", "id":"a", "parentId":null, "customType":"scheduled_prompts"}),
        json!({"type":"label", "id":"a", "parentId":"a", "targetId":"a"}),
        message(json!([{"type":"image", "data":"blob:sha256:../x"}])),
        message(json!([{"type":"image", "path":"/home/dev/image"}])),
        message(json!("local://1.log")),
    ] {
        journal(ws, BUCKET, row)?;
        assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    }
    let file = journal(ws, BUCKET, message(json!("body")))?;
    let source = fs::read_to_string(&file)?;
    for bad in [
        source.trim_end().to_owned(),
        format!("{source}not-json\n"),
        format!("{source}{source}"),
        source.replace("\"version\":3", "\"version\":4"),
    ] {
        fs::write(&file, bad)?;
        assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    }
    fs::write(&file, source)?;
    fs::create_dir(file.with_extension(""))?;
    assert!(matches!(
        snapshot(ws, "omp", OTHER, CWD),
        Err(Error::Attachment)
    ));
    fs::remove_dir(file.with_extension(""))?;
    use std::os::unix::fs::FileExt;
    fs::OpenOptions::new()
        .write(true)
        .open(&file)?
        .write_all_at(b"\n", 16 * 1024 * 1024 - 1)?;
    assert!(matches!(
        snapshot(ws, "omp", OTHER, CWD),
        Err(Error::SnapshotLimit)
    ));
    Ok(())
}

#[test]
fn write_history_is_preserved_without_applying_edits_or_adopting_orphans() -> Result<()> {
    let from = tempdir()?;
    let ws = from.path();
    let (hash, block) = image(b"attachment");
    let file = journal(ws, BUCKET, message(json!([block])))?;
    fs::create_dir_all(ws.join(BLOBS))?;
    fs::write(ws.join(BLOBS).join(&hash), b"attachment")?;
    let side = file.with_extension("");
    fs::create_dir_all(side.join("blobs"))?;
    let log = side.join("changes.jsonl");
    let row = json!({"type":"change","agent":"Main","at":1234,"path":"/work/repo/src/file",
        "tool":"write","base":null,"edit":[[0,0,["private content"]]],"sum":"yq5z2tv6c2zi"});
    let bytes = format!("{row}\n");
    fs::write(&log, &bytes)?;
    let data = snapshot(ws, "omp", OTHER, CWD)?;
    let summary = snapshot_summary(&data)?;
    assert_eq!(summary["adapter_version"], 2);
    assert_eq!(summary["change_journal_bytes"], bytes.len());
    assert_eq!(summary["attachment_count"], 1);
    assert!(!summary.to_string().contains("private"));
    let to = tempdir()?;
    let target = to.path();
    let output = target
        .join(BUCKET)
        .join(format!("2026-12-16T00-06-52-683Z_{NEW}"));
    fs::create_dir_all(&output)?;
    fs::write(output.join("changes.jsonl"), "unrelated")?;
    assert!(matches!(
        preview_import(target, &data, "omp", CWD, NEW),
        Err(Error::Collision)
    ));
    assert!(matches!(
        import_snapshot(target, &data, "omp", CWD, NEW),
        Err(Error::Collision)
    ));
    assert_eq!(fs::read(output.join("changes.jsonl"))?, b"unrelated");
    assert!(!target.join(BLOBS).exists());
    fs::remove_dir_all(&output)?;
    import_snapshot(target, &data, "omp", CWD, NEW)?;
    assert_eq!(fs::read_to_string(output.join("changes.jsonl"))?, bytes);
    assert!(output.join("blobs").is_dir());
    assert_eq!(fs::read(target.join(BLOBS).join(hash))?, b"attachment");
    assert!(!target.join("project").exists());
    let next = snapshot(target, "omp", NEW, CWD)?;
    assert_eq!(inspect_snapshot(&next, "omp", CWD)?, NEW);

    for (field, bad) in [
        ("path", json!("/work/repo/../outside")),
        ("path", json!("/home/dev/file")),
        ("tool", json!("other")),
        ("base", json!("external")),
        ("extra", json!(true)),
        ("edit", json!([])),
    ] {
        let mut invalid = row.clone();
        invalid[field] = bad;
        fs::write(&log, format!("{invalid}\n"))?;
        assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    }
    fs::write(&log, bytes.trim_end())?;
    assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    fs::write(&log, bytes)?;
    fs::write(side.join("blobs/other"), "unknown state")?;
    assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    fs::remove_file(side.join("blobs/other"))?;
    fs::rename(&log, ws.join("external"))?;
    symlink(ws.join("external"), &log)?;
    assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    Ok(())
}

#[test]
fn omp_inline_changes_follow_each_file_across_gaps_deletion_and_restart() -> Result<()> {
    let dir = tempdir()?;
    let ws = dir.path();
    let file = journal(ws, BUCKET, message(json!("edit")))?;
    let side = file.with_extension("");
    fs::create_dir_all(side.join("blobs"))?;
    let log = side.join("changes.jsonl");
    let first = json!({"type":"change","at":1,"tool":"write","agent":"Main",
        "path":"/work/repo/a","base":null,"edit":[[0,0,["one","two"]]],"sum":"12ab"});
    let mut other = first.clone();
    other["path"] = json!("/work/repo/b");
    other["edit"] = json!([[0, 0, ["one"]]]);
    let edit = json!({"type":"change","at":2,"tool":"edit","agent":"Main",
        "path":"/work/repo/a","gap":[[2,0,["three"]]],
        "edit":[[0,1,["new","line"]],[2,1,[]]],"sum":"42"});
    let delete = json!({"type":"change","at":3,"tool":"ast_edit","agent":"Main",
        "path":"/work/repo/a","edit":[[0,3,[]]],"sum":"-"});
    let source = format!("{first}\n{other}\n{edit}\n{delete}\n{first}\n");
    fs::write(&log, &source)?;
    let data = snapshot(ws, "omp", OTHER, CWD)?;
    let dest = tempdir()?;
    import_snapshot(dest.path(), &data, "omp", CWD, NEW)?;
    let restored = dest
        .path()
        .join(BUCKET)
        .join(format!("2026-12-16T00-06-52-683Z_{NEW}/changes.jsonl"));
    assert_eq!(fs::read_to_string(restored)?, source);

    for bad in [
        format!("{edit}\n"),
        format!("{other}\n{edit}\n"),
        format!("{first}\n{delete}\n"),
    ] {
        fs::write(&log, bad)?;
        assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    }
    for (field, value) in [
        ("gap", json!([[3, 0, ["beyond end"]]])),
        ("base", Value::Null),
        ("gap", json!("external")),
        ("edit", json!([[0, 2, []], [1, 1, []]])),
        ("edit", json!([[1, 4294967295_u32, []]])),
        ("edit", json!([[0, 0, ["embedded\nnewline"]]])),
        ("edit", json!([[0, 0, []]])),
        ("edit", json!([[0, 3, []]])),
        ("sum", json!("-")),
    ] {
        let mut invalid = edit.clone();
        invalid[field] = value;
        fs::write(&log, format!("{first}\n{invalid}\n"))?;
        assert!(snapshot(ws, "omp", OTHER, CWD).is_err(), "{field}");
    }
    Ok(())
}

#[test]
fn omp_existing_files_preserve_only_complete_verified_native_bases() -> Result<()> {
    use flate2::{Compression, read::GzEncoder};
    use std::io::Read;
    fn gzip(text: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        GzEncoder::new(text, Compression::fast())
            .read_to_end(&mut out)
            .unwrap();
        out
    }
    // Native OMP checksum and length in radix 36, independently recorded.
    let text =
        b"def triple(n):\n    return 3 * n\n\nif __name__ == '__main__':\n    print(triple(5))";
    let key = "28-yq5z2tv6c2zi";
    let ws = tempdir()?;
    let file = journal(ws.path(), BUCKET, message(json!("overwrite")))?;
    let side = file.with_extension("");
    let store = side.join("blobs");
    fs::create_dir_all(&store)?;
    let log = side.join("changes.jsonl");
    let row = json!({"type":"change","at":1,"agent":"Main","tool":"write",
        "base":key,"path":"/work/repo/file","edit":[[0,5,["new"]]],"sum":"123"});
    let mut other = row.clone();
    other["path"] = json!("/work/repo/other");
    fs::write(&log, format!("{row}\n{other}\n"))?;
    let save = || snapshot(ws.path(), "omp", OTHER, CWD);
    assert!(save().is_err());
    let blob = store.join(key);
    let raw = gzip(text);
    for bad in [
        gzip(&[b'a'; 80]),
        gzip(&[b'a'; 81]),
        raw[..raw.len() - 1].to_vec(),
        [raw.clone(), gzip(b"")].concat(),
        [raw.clone(), vec![0]].concat(),
    ] {
        fs::write(&blob, bad)?;
        assert!(save().is_err());
    }
    fs::write(&blob, &raw)?;
    fs::write(store.join("extra"), "unrelated")?;
    assert!(save().is_err());
    fs::remove_file(store.join("extra"))?;
    let data = save()?;
    let summary = snapshot_summary(&data)?;
    assert_eq!(summary["adapter_version"], 3);
    assert_eq!(summary["change_base_count"], 1);
    assert_eq!(summary["change_base_bytes"], 80);
    let dest = tempdir()?;
    let mut damaged = data[..data.len() - 32].to_vec();
    *damaged.last_mut().unwrap() ^= 1;
    damaged.extend_from_slice(&Sha256::digest(&damaged));
    assert!(import_snapshot(dest.path(), &damaged, "omp", CWD, NEW).is_err());
    import_snapshot(dest.path(), &data, "omp", CWD, NEW)?;
    let root = dest
        .path()
        .join(BUCKET)
        .join(format!("2026-12-16T00-06-52-683Z_{NEW}"));
    let restored = root.join("blobs").join(key);
    assert_eq!(fs::read(&restored)?, raw);
    assert_eq!(fs::metadata(restored)?.mode() & 0o077, 0);
    assert_eq!(
        snapshot_summary(&snapshot(dest.path(), "omp", NEW, CWD)?)?,
        summary
    );
    fs::rename(&blob, ws.path().join(key))?;
    symlink(ws.path().join(key), &blob)?;
    assert!(save().is_err());
    fs::remove_file(&blob)?;
    fs::hard_link(ws.path().join(key), &blob)?;
    assert!(save().is_err());
    for bad in [
        "../outside",
        "0A-1",
        "028-yq5z2tv6c2zi",
        "2-../x",
        "zzzzzzzzzz-1",
    ] {
        other["base"] = json!(bad);
        fs::write(&log, format!("{other}\n"))?;
        assert!(save().is_err());
    }
    Ok(())
}

#[test]
fn omp_external_changes_verify_each_reference_and_preserve_gaps() -> Result<()> {
    use flate2::{Compression, read::GzEncoder};
    use std::io::Read;
    use wyhash_final4::{generics::WyHashVariant, wyhash64::WyHash64};
    fn radix(mut n: u64) -> String {
        let mut s = String::new();
        loop {
            s.insert(0, char::from_digit((n % 36) as u32, 36).unwrap());
            n /= 36;
            if n == 0 {
                return s;
            }
        }
    }
    let ws = tempdir()?;
    let file = journal(ws.path(), BUCKET, message(json!("large write")))?;
    let side = file.with_extension("");
    let store = side.join("blobs");
    fs::create_dir_all(&store)?;
    let put = |content: Value| {
        let bytes = content.to_string();
        let hash = WyHash64::hash_with_seed(bytes.as_bytes(), 0);
        let key = format!("{}-{}", radix(bytes.len() as u64), radix(hash));
        let mut out = Vec::new();
        GzEncoder::new(bytes.as_bytes(), Compression::fast())
            .read_to_end(&mut out)
            .unwrap();
        fs::write(store.join(&key), out).unwrap();
        key
    };
    let gap = put(json!([[1, 0, ["x".repeat(5000)]]]));
    let edit = put(json!([[0, 2, ["y".repeat(5000)]]]));
    let first = json!({"type":"change","at":1,"tool":"write","agent":"Main",
        "path":"/work/repo/a","base":null,"edit":[[0,0,["start"]]],"sum":"12ab"});
    let next = json!({"type":"change","at":2,"tool":"edit","agent":"Main",
        "path":"/work/repo/a","gap":gap,"edit":edit,"sum":"42"});
    let log = side.join("changes.jsonl");
    let write = |row: &Value| fs::write(&log, format!("{first}\n{next}\n{row}\n"));
    let save = || snapshot(ws.path(), "omp", OTHER, CWD);
    write(&next)?;
    let data = save()?;
    let summary = snapshot_summary(&data)?;
    assert_eq!(summary["adapter_version"], 4);
    assert_eq!(summary["change_delta_count"], 2);
    assert_eq!(summary["change_base_count"], 0);
    assert_eq!(snapshot_records(&data)?.collect::<Vec<_>>().concat(), data);
    let dest = tempdir()?;
    import_snapshot(dest.path(), &data, "omp", CWD, NEW)?;
    let restored = dest
        .path()
        .join(BUCKET)
        .join(format!("2026-12-16T00-06-52-683Z_{NEW}/blobs"));
    for key in [&edit, &gap] {
        assert_eq!(fs::read(restored.join(key))?, fs::read(store.join(key))?);
    }
    let mut older = data[..data.len() - 32].to_vec();
    older[b"bay-entry\0".len()] = 3;
    older.extend_from_slice(&Sha256::digest(&older));
    assert!(inspect_snapshot(&older, "omp", CWD).is_err());
    let mut bad = next.clone();
    bad.as_object_mut().unwrap().remove("gap");
    write(&bad)?;
    assert!(save().is_err()); // cached edit needs two lines, not one
    bad["base"] = json!(edit);
    write(&bad)?;
    assert!(save().is_err());
    for value in [
        json!(edit),
        json!([]),
        json!([[0, 0, [null]]]),
        json!([[0, 1, ["a\nb"]]]),
        json!([[0, 1, []], [0, 1, []]]),
        json!([[4294967295_u32, 1, []]]),
    ] {
        let key = put(value);
        let mut bad = next.clone();
        bad["edit"] = json!(key);
        write(&bad)?;
        assert!(save().is_err());
        fs::remove_file(store.join(key))?;
    }
    write(&next)?;
    fs::remove_file(store.join(gap))?;
    assert!(save().is_err());
    Ok(())
}

#[test]
fn omp_only_omits_verified_media_mirrors() -> Result<()> {
    let dir = tempdir()?;
    let ws = dir.path();
    let (hash, block) = image(b"picture");
    let file = journal(ws, BUCKET, message(json!([block])))?;
    let store = ws.join(BLOBS);
    fs::create_dir_all(&store)?;
    fs::write(store.join(hash), b"picture")?;
    let baseline = snapshot(ws, "omp", OTHER, CWD)?;
    let local = file.with_extension("").join("local");
    fs::create_dir_all(&local)?;
    for name in [
        "image-0123456789abcdef.webp",
        "image-abc.jpg",
        "image-1.gif",
        "image-141782ff79f7da4b.png",
    ] {
        fs::write(local.join(name), b"picture")?;
    }
    assert_eq!(snapshot(ws, "omp", OTHER, CWD)?, baseline);
    for bad in [
        "image-.png",
        "image-xyz.png",
        "image-123456789abcdef01.png",
        "image-123.png.jsonl",
        "image-123.zip",
    ] {
        fs::write(local.join(bad), b"picture")?;
        assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
        fs::remove_file(local.join(bad))?;
    }
    let mirror = local.join("image-141782ff79f7da4b.png");
    fs::write(&mirror, b"unreferenced")?;
    assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    fs::write(&mirror, b"picture")?;
    fs::write(local.join("extra"), b"picture")?;
    assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    Ok(())
}

#[test]
fn rejects_missing_corrupt_or_linked_blobs_and_rolls_back_partial_installs() -> Result<()> {
    let dir = tempdir()?;
    let ws = dir.path();
    let (a, block_a) = image(b"one");
    let (b, block_b) = image(b"two");
    journal(ws, BUCKET, message(json!([block_a, block_b])))?;
    let store = ws.join(BLOBS);
    fs::create_dir_all(&store)?;
    fs::write(store.join(&a), b"one")?;
    let path = store.join(&b);
    assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    fs::write(&path, b"bad")?;
    assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    fs::remove_file(&path)?;
    let other = ws.join("not-an-attachment");
    fs::write(&other, b"two")?;
    symlink(&other, &path)?;
    assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    fs::remove_file(&path)?;
    fs::hard_link(&other, &path)?;
    assert!(snapshot(ws, "omp", OTHER, CWD).is_err());
    fs::remove_file(&other)?;
    fs::write(ws.join(NOTE), "note to roll back")?;
    let data = snapshot_with_options(ws, "omp", OTHER, CWD, true, true)?;
    let to = tempdir()?;
    let target = to.path();
    let dest = target.join(BLOBS);
    fs::create_dir_all(&dest)?;
    let mut hashes = [a, b];
    hashes.sort();
    let conflict = dest.join(&hashes[1]);
    fs::write(&conflict, b"bad")?;
    assert!(import_snapshot(target, &data, "omp", CWD, NEW).is_err());
    assert!(!dest.join(&hashes[0]).exists());
    assert!(!target.join(RECOVERED).join(NEW).exists());
    assert_eq!(fs::read(&conflict)?, b"bad");
    assert!(matches!(
        select(target, "omp", NEW, CWD),
        Err(Error::Missing)
    ));
    fs::remove_file(&conflict)?;
    fs::remove_dir(&dest)?;
    symlink(&store, &dest)?;
    assert!(import_snapshot(target, &data, "omp", CWD, NEW).is_err());
    assert!(!target.join(RECOVERED).join(NEW).exists());
    assert!(matches!(
        select(target, "omp", NEW, CWD),
        Err(Error::Missing)
    ));
    Ok(())
}
