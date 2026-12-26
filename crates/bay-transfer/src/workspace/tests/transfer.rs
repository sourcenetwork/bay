use std::fs::{self, File, Permissions};
use std::io::Write;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;

use clap::Parser;
use serde_json::Value;

use super::Builder;
use crate::{Args, Command, Error, Result, import, keygen, resume, storage, verify};

const MIB: usize = 1 << 20;

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
    key: PathBuf,
    source: PathBuf,
    out: PathBuf,
}

impl Fixture {
    fn new(size: usize) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let root = dir.path().join("absent-registry");
        let key = dir.path().join("key");
        let source = dir.path().join("private-source");
        let out = dir.path().join("private-destination");
        keygen(&root, &key)?;
        let mut builder = Builder::new()?;
        builder.record(b'F', b"private-note", &vec![0x5a; size]);
        fs::write(&source, builder.finish(&*storage::key(&key)?, false)?)?;
        Ok(Self {
            dir,
            root,
            key,
            source,
            out,
        })
    }

    // Parse a fresh command on every invocation. The only continuation token
    // is the ID reported to the operator; no descriptors survive this call.
    fn copy(&self, resume: Option<&str>, limit: &str) -> Result<Value> {
        match resume {
            Some(id) => self.options(&["--max-chunks", limit, "--resume", id]),
            None => self.options(&["--max-chunks", limit]),
        }
    }

    fn options(&self, extra: &[&str]) -> Result<Value> {
        let mut args = vec![
            "transfer",
            "--key",
            self.key.to_str().unwrap(),
            "--out",
            self.out.to_str().unwrap(),
            self.source.to_str().unwrap(),
        ];
        args.extend(extra);
        let Command::Transfer(args) = Args::try_parse_from(args)?.command else {
            unreachable!()
        };
        Ok(serde_json::to_value(resume::transfer(&self.root, &args)?)?)
    }

    fn inspect(&self, id: &str) -> Result<Value> {
        self.options(&["--resume", id, "--inspect"])
    }

    fn stage(&self, id: &str) -> PathBuf {
        self.dir.path().join(format!(".bay-transfer-{id}"))
    }
}

#[test]
fn pinned_transfer_rejects_changed_or_missing_receipt_and_preserves_publication() -> Result<()> {
    use sha2::{Digest, Sha256};
    let f = Fixture::new(MIB + 17)?;
    let bytes = fs::read(&f.source)?;
    let pin = format!("{:x}", Sha256::digest(&bytes));
    let wrong = "0".repeat(64);
    let id = uuid::Uuid::new_v4().to_string();
    for bad in [&wrong[..], "invalid"] {
        assert!(matches!(
            f.options(&["--begin", &id, "--sha256", bad]),
            Err(Error::WrongDigest)
        ));
        assert!(!f.stage(&id).exists());
    }
    f.options(&["--begin", &id, "--sha256", &pin, "--max-chunks", "1"])?;
    assert!(f.inspect(&id).is_err());
    assert!(
        f.options(&["--resume", &id, "--cancel", "--sha256", &wrong])
            .is_err()
    );
    assert!(!f.out.exists());
    let args = ["--resume", &id, "--sha256", &pin];
    let result = f.options(&args)?;
    assert_eq!(result["phase"], "complete");
    assert_eq!(result["reused_bytes"], MIB);
    assert_eq!(
        f.options(&[&args[..], &["--cancel"]].concat())?["phase"],
        "complete"
    );
    assert_eq!(fs::read(f.out)?, bytes);
    Ok(())
}

#[test]
fn cancellation_is_terminal_even_across_a_cut_before_space_reclamation() -> Result<()> {
    for cut in [false, true] {
        let f = Fixture::new(MIB + 1)?;
        let started = f.copy(None, "1")?;
        let id = started["transfer_id"].as_str().unwrap();
        let stage = f.stage(id);
        let cancel = ["--resume", id, "--cancel"];
        let payload = stage.join("payload");
        let retired = stage.join("cancelled");
        let lock = File::open(&stage)?;
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)?;
        assert!(f.options(&cancel).is_err());
        drop(lock);
        for flag in [
            "--inspect",
            "--repair",
            "--max-chunks",
            "--bytes-per-second",
        ] {
            let mut args = cancel.to_vec();
            args.push(flag);
            if flag == "--max-chunks" || flag == "--bytes-per-second" {
                args.push("1");
            }
            assert!(f.options(&args).is_err());
        }
        assert_eq!(payload.metadata()?.len(), MIB as u64);
        if cut {
            fs::rename(&payload, &retired)?;
            assert_eq!(f.inspect(id)?["phase"], "cancelling");
            assert_eq!(f.copy(Some(id), "1")?["phase"], "cancelling");
            assert_eq!(retired.metadata()?.len(), MIB as u64);
        }
        let receipt = f.options(&cancel)?;
        assert_eq!(receipt["phase"], "cancelled");
        assert_eq!(receipt["missing_bytes"], started["total_bytes"]);
        assert_eq!(retired.metadata()?.len(), 0);
        assert_eq!(f.options(&cancel)?, receipt);
        assert_eq!(f.options(&["--begin", id])?, receipt);
        assert_eq!(f.copy(Some(id), "1")?, receipt);
        assert!(!f.out.exists());
        assert_eq!(f.copy(None, "4")?["phase"], "complete");
        assert_eq!(f.options(&cancel)?, receipt);
        assert_eq!(fs::read(&f.out)?, fs::read(&f.source)?);
    }
    Ok(())
}

#[test]
fn transfer_paces_new_bytes_and_refuses_zero_rate() -> Result<()> {
    let f = Fixture::new(128 << 10)?;
    let command = |rate| {
        Args::try_parse_from([
            "transfer",
            "--key",
            f.key.to_str().unwrap(),
            "--out",
            f.out.to_str().unwrap(),
            "--bytes-per-second",
            rate,
            f.source.to_str().unwrap(),
        ])
    };
    assert!(command("0").is_err());
    let Command::Transfer(args) = command("1048576")?.command else {
        unreachable!()
    };
    let began = std::time::Instant::now();
    resume::transfer(&f.root, &args)?;
    assert!(began.elapsed() >= std::time::Duration::from_millis(125));
    assert_eq!(fs::read(f.source)?, fs::read(f.out)?);
    Ok(())
}

#[test]
fn transfer_restarts_at_83_percent_and_recovers_without_source() -> Result<()> {
    let size = 6 * MIB - 4096;
    let f = Fixture::new(size)?;
    let total = f.source.metadata()?.len();
    let paused = f.copy(None, "5")?;
    let id = paused["transfer_id"].as_str().unwrap();
    let verified = paused["verified_bytes"].as_u64().unwrap();
    assert_eq!(paused["phase"], "paused");
    assert_eq!(paused["verified_chunks"], 5);
    assert_eq!(paused["missing_chunks"], 1);
    assert_eq!(verified * 100 / total, 83);
    assert!(!f.out.exists() && !f.root.exists());
    assert!(!paused.to_string().contains("private"));
    let payload = f.stage(id).join("payload");
    assert_eq!(payload.metadata()?.len(), verified);
    let inode = payload.metadata()?.ino();
    let done = f.copy(Some(id), "1")?;
    assert_eq!(done["transfer_id"], id);
    assert_eq!(done["phase"], "complete");
    assert_eq!(done["reused_bytes"], verified);
    assert_eq!(done["copied_bytes"], total - verified);
    assert_eq!(done["copied_chunks"], 1);
    assert_eq!(done["missing_bytes"], 0);
    assert_eq!(f.out.metadata()?.ino(), inode);
    assert_eq!(fs::read(&f.out)?, fs::read(&f.source)?);
    assert!(!payload.exists());
    let receipt = f.stage(id).join("manifest");
    assert_eq!(receipt.metadata()?.mode() & 0o777, 0o600);
    assert_eq!(f.stage(id).metadata()?.mode() & 0o777, 0o700);
    // The sender lost the final JSON. The same ID verifies the entire kit
    // even with a one-chunk limit, without copying or republishing anything.
    let replay = f.copy(Some(id), "1")?;
    assert_eq!(replay["transfer_id"], id);
    assert_eq!(replay["phase"], "complete");
    assert_eq!(replay["reused_bytes"], total);
    assert_eq!(replay["verified_bytes"], total);
    assert_eq!(replay["copied_bytes"], 0);
    assert_eq!(replay["missing_bytes"], 0);
    assert_eq!(replay["reused_chunks"], 6);
    assert_eq!(replay["verified_chunks"], 6);
    assert_eq!(replay["copied_chunks"], 0);
    assert_eq!(replay["missing_chunks"], 0);
    assert!(!replay.to_string().contains("private"));
    assert_eq!(f.copy(Some(id), "1")?, replay);
    assert_eq!(f.out.metadata()?.ino(), inode);
    fs::remove_file(&f.source)?;
    assert!(f.copy(Some(id), "1").is_err());
    let recovered = f.dir.path().join("recovered");
    import(&f.root, &f.key, &f.out, &recovered)?;
    assert_eq!(
        fs::read(recovered.join("project/private-note"))?,
        vec![0x5a; size]
    );
    assert!(!f.root.exists());
    Ok(())
}

#[test]
fn inspection_does_not_charge_or_repair_an_unverified_tail() -> Result<()> {
    let f = Fixture::new(2 * MIB)?;
    let paused = f.copy(None, "1")?;
    let id = paused["transfer_id"].as_str().unwrap();
    let payload = f.stage(id).join("payload");
    let file = File::options().write(true).open(&payload)?;
    file.write_all_at(b"torn", MIB as u64)?;
    let before = file.metadata()?;
    let status = f.inspect(id)?;
    assert_eq!(status["phase"], "paused");
    assert_eq!(status["verified_bytes"], MIB);
    assert_eq!(status["copied_bytes"], 0);
    assert_eq!(
        status["missing_bytes"],
        f.source.metadata()?.len() - MIB as u64
    );
    assert_eq!(file.metadata()?.modified()?, before.modified()?);
    assert_eq!(file.metadata()?.len(), before.len());
    file.write_all_at(b"tamper", 0)?;
    assert!(matches!(f.inspect(id), Err(Error::Chunk)));
    assert!(!f.out.exists());
    Ok(())
}

#[test]
fn transfer_restart_on_either_side_of_the_publish_rename() -> Result<()> {
    for published in [false, true] {
        let f = Fixture::new(MIB)?;
        let paused = f.copy(None, "1")?;
        let id = paused["transfer_id"].as_str().unwrap();
        let payload = f.stage(id).join("payload");
        let wire = fs::read(&f.source)?;
        let file = File::options().append(true).open(&payload)?;
        let inode = file.metadata()?.ino();
        (&file).write_all(&wire[MIB..])?;
        file.sync_all()?;
        drop(file);
        if published {
            fs::rename(&payload, &f.out)?;
        }
        let snapshot = f.inspect(id)?;
        assert_eq!(
            snapshot["phase"],
            if published { "complete" } else { "staged" }
        );
        assert_eq!(snapshot["missing_bytes"], 0);
        assert_eq!(snapshot["copied_bytes"], 0);
        assert_eq!(f.out.exists(), published);
        let done = f.copy(Some(id), "1")?;
        assert_eq!(done["phase"], "complete");
        assert_eq!(done["reused_bytes"], wire.len());
        assert_eq!(done["copied_bytes"], 0);
        assert_eq!(f.out.metadata()?.ino(), inode);
        assert_eq!(fs::read(&f.out)?, wire);
        assert!(!payload.exists());
        assert_eq!(f.copy(Some(id), "1")?, done);
    }
    Ok(())
}

#[test]
fn transfer_receipt_rejects_wrong_identity_key_and_tampering() -> Result<()> {
    let mut f = Fixture::new(0)?;
    let done = f.copy(None, "1")?;
    let id = done["transfer_id"].as_str().unwrap();
    let wire = fs::read(&f.out)?;
    let wrong_id = uuid::Uuid::new_v4().to_string();
    fs::rename(f.stage(id), f.stage(&wrong_id))?;
    assert!(matches!(f.copy(Some(&wrong_id), "1"), Err(Error::Transfer)));
    fs::rename(f.stage(&wrong_id), f.stage(id))?;

    let key = f.key.clone();
    f.key = f.dir.path().join("wrong-key");
    keygen(&f.root, &f.key)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Authentication)));
    f.key = key;
    let out = f.out.clone();
    f.out = f.dir.path().join("other-output");
    fs::rename(&out, &f.out)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Transfer)));
    fs::rename(&f.out, &out)?;
    f.out = out;

    let source = f.dir.path().join("original");
    fs::rename(&f.source, &source)?;
    fs::copy(&source, &f.source)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Transfer)));
    assert_eq!(fs::read(&f.out)?, wire);
    Ok(())
}

#[test]
fn transfer_receipt_requires_original_private_output_and_manifest() -> Result<()> {
    let f = Fixture::new(0)?;
    let done = f.copy(None, "1")?;
    let id = done["transfer_id"].as_str().unwrap();
    let saved = f.dir.path().join("saved");
    fs::rename(&f.out, &saved)?;
    assert!(f.copy(Some(id), "1").is_err());
    assert!(!f.out.exists());
    fs::copy(&saved, &f.out)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Transfer)));
    fs::remove_file(&f.out)?;
    symlink(&saved, &f.out)?;
    assert!(f.copy(Some(id), "1").is_err());
    fs::remove_file(&f.out)?;
    fs::hard_link(&saved, &f.out)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Transfer)));
    fs::remove_file(&f.out)?;
    fs::rename(&saved, &f.out)?;
    assert_eq!(f.copy(Some(id), "1")?["phase"], "complete");

    let manifest = f.stage(id).join("manifest");
    let mut sealed = fs::read(&manifest)?;
    *sealed.last_mut().unwrap() ^= 1;
    fs::write(&manifest, sealed)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Authentication)));
    fs::remove_file(manifest)?;
    fs::remove_dir(f.stage(id))?;
    assert!(f.copy(Some(id), "1").is_err());
    assert!(matches!(f.copy(None, "1"), Err(Error::Output)));
    assert_eq!(fs::read(&f.out)?, fs::read(&f.source)?);
    Ok(())
}

#[test]
fn transfer_receipt_rechecks_ciphertext_even_for_another_valid_kit() -> Result<()> {
    let f = Fixture::new(0)?;
    let done = f.copy(None, "1")?;
    let id = done["transfer_id"].as_str().unwrap();
    let mut wire = fs::read(&f.out)?;
    *wire.last_mut().unwrap() ^= 1;
    fs::write(&f.out, &wire)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Authentication)));
    let mut builder = Builder::new()?;
    builder.record(b'F', b"private-note", &[]);
    let other = builder.finish(&*storage::key(&f.key)?, false)?;
    assert_eq!(other.len(), wire.len());
    fs::write(&f.out, &other)?;
    assert_eq!(verify(&f.key, &f.out)?.kind, "backup");
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Transfer)));
    assert_eq!(fs::read(&f.out)?, other);
    Ok(())
}

#[test]
fn transfer_refuses_wrong_generation_target_key_and_collisions() -> Result<()> {
    let mut f = Fixture::new(MIB)?;
    let paused = f.copy(None, "1")?;
    let id = paused["transfer_id"].as_str().unwrap();
    let payload = f.stage(id).join("payload");
    let original = f.source.clone();
    f.source = f.dir.path().join("replacement");
    fs::copy(&original, &f.source)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Transfer)));
    f.source = original;
    let out = f.out.clone();
    f.out = f.dir.path().join("different");
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Transfer)));
    assert!(!f.out.exists());
    f.out = out;
    let key = f.key.clone();
    f.key = f.dir.path().join("wrong-key");
    keygen(&f.root, &f.key)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Authentication)));
    f.key = key;
    fs::write(&f.out, b"do not replace")?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Output)));
    assert_eq!(fs::read(&f.out)?, b"do not replace");
    fs::remove_file(&f.out)?;
    symlink("missing", &f.out)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Output)));
    fs::remove_file(&f.out)?;
    let changed = Builder::new()?.finish(&*storage::key(&f.key)?, false)?;
    fs::write(&f.source, changed)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Transfer)));
    assert_eq!(payload.metadata()?.len(), MIB as u64);
    assert!(!f.out.exists());
    Ok(())
}

#[test]
fn transfer_rechecks_chunks_and_resumes_a_torn_append() -> Result<()> {
    let f = Fixture::new(MIB)?;
    let paused = f.copy(None, "1")?;
    let id = paused["transfer_id"].as_str().unwrap();
    let payload = f.stage(id).join("payload");
    let wire = fs::read(&f.source)?;
    let file = File::options().write(true).open(&payload)?;
    file.write_all_at(&[wire[0] ^ 1], 0)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Chunk)));
    assert!(!f.out.exists());
    file.write_all_at(&wire[..1], 0)?;
    file.write_all_at(&[wire[MIB] ^ 1], MIB as u64)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Chunk)));
    assert!(!f.out.exists());
    file.write_all_at(&wire[MIB..MIB + 17], MIB as u64)?;
    drop(file);
    let done = f.copy(Some(id), "1")?;
    assert_eq!(done["reused_tail_bytes"], 17);
    assert_eq!(done["copied_bytes"], wire.len() - MIB - 17);
    assert_eq!(done["reused_bytes"], MIB + 17);
    assert_eq!(done["reused_chunks"], 1);
    assert_eq!(done["copied_chunks"], 1);
    assert_eq!(fs::read(&f.out)?, wire);
    Ok(())
}

#[test]
fn absolute_ceiling_survives_retry_torn_suffix_and_lost_publication_reply() -> Result<()> {
    let f = Fixture::new(3 * MIB)?;
    let begin = f.options(&["--through-chunk", "1"])?;
    assert_eq!(begin["verified_chunks"], 1);
    let id = begin["transfer_id"].as_str().unwrap();
    let resume = |n: &str| f.options(&["--resume", id, "--through-chunk", n]);
    assert_eq!(resume("1")?, f.inspect(id)?);
    let wire = fs::read(&f.source)?;
    let payload = f.stage(id).join("payload");
    let file = File::options().write(true).open(&payload)?;
    file.write_all_at(&wire[MIB..MIB + 13], MIB as u64)?;
    assert_eq!(resume("1")?["verified_bytes"], MIB);
    assert_eq!(file.metadata()?.len(), MIB as u64 + 13);
    let step = resume("2")?;
    assert_eq!(step["reused_tail_bytes"], 13);
    assert_eq!(step["copied_bytes"], MIB - 13);
    assert_eq!(resume("2")?, f.inspect(id)?);
    assert_eq!(resume("1")?["verified_chunks"], 2);
    file.write_all_at(&wire[2 * MIB..], (2 * MIB) as u64)?;
    file.sync_all()?;
    assert_eq!(resume("3")?["phase"], "staged");
    assert!(!f.out.exists());
    assert_eq!(resume("4")?["phase"], "complete");
    assert_eq!(resume("1")?, f.inspect(id)?);
    assert_eq!(fs::read(&f.out)?, wire);
    Ok(())
}

#[test]
fn absolute_ceiling_rechecks_prefix_and_rejects_incompatible_options() -> Result<()> {
    let f = Fixture::new(MIB)?;
    assert!(f.options(&["--through-chunk", "0"]).is_err());
    let pause = f.copy(None, "1")?;
    let id = pause["transfer_id"].as_str().unwrap();
    for extra in [
        &["--inspect"][..],
        &["--repair"],
        &["--cancel"],
        &["--max-chunks", "1"],
    ] {
        assert!(
            f.options(&[&["--resume", id, "--through-chunk", "1"][..], extra].concat())
                .is_err()
        );
    }
    let file = File::options()
        .write(true)
        .open(f.stage(id).join("payload"))?;
    let byte = fs::read(&f.source)?[0] ^ 1;
    file.write_all_at(&[byte], 0)?;
    assert!(matches!(
        f.options(&["--resume", id, "--through-chunk", "1"]),
        Err(Error::Chunk)
    ));
    assert!(!f.out.exists());
    Ok(())
}

#[test]
fn repeated_begin_observes_without_progress_and_refuses_another_target() -> Result<()> {
    let mut f = Fixture::new(MIB)?;
    let id = uuid::Uuid::new_v4().to_string();
    let begin = ["--begin", &id, "--max-chunks", "1"];
    assert_eq!(f.options(&begin)?["transfer_id"], id);
    let retried = f.options(&begin)?;
    assert_eq!(retried["phase"], "paused");
    assert_eq!(retried["copied_bytes"], 0);
    assert!(!f.out.exists());
    let original = f.out.clone();
    f.out = f.dir.path().join("other");
    assert!(matches!(f.options(&begin), Err(Error::Transfer)));
    assert!(!f.out.exists());
    f.out = original;
    f.copy(Some(&id), "1")?;
    assert_eq!(f.options(&begin)?["phase"], "complete");
    assert_eq!(f.options(&begin)?["copied_bytes"], 0);
    Ok(())
}

#[test]
fn explicit_repair_refetches_bad_staging_ranges_but_not_published_bytes() -> Result<()> {
    let f = Fixture::new(3 * MIB)?;
    let paused = f.copy(None, "2")?;
    let id = paused["transfer_id"].as_str().unwrap();
    let payload = f.stage(id).join("payload");
    let wire = fs::read(&f.source)?;
    let file = File::options().write(true).open(&payload)?;
    file.write_all_at(&[wire[0] ^ 1], 0)?;
    file.write_all_at(&[wire[2 * MIB] ^ 1], (2 * MIB) as u64)?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Chunk)));
    let repair = ["--resume", id, "--repair"];
    assert!(
        f.options(&["--resume", id, "--repair", "--inspect"])
            .is_err()
    );
    assert!(
        f.options(&["--resume", id, "--repair", "--max-chunks", "1"])
            .is_err()
    );
    let done = f.options(&repair)?;
    assert_eq!(done["repaired_bytes"], MIB + 1);
    assert_eq!(done["reused_bytes"], MIB);
    assert_eq!(done["copied_bytes"], wire.len() - MIB);
    assert_eq!(fs::read(&f.out)?, wire);
    file.write_all_at(&[wire[0] ^ 1], 0)?;
    assert!(f.options(&repair).is_err());
    assert_eq!(fs::read(&f.out)?[0], wire[0] ^ 1);
    Ok(())
}

#[test]
fn transfer_rejects_modified_journal_and_invalid_kits() -> Result<()> {
    let f = Fixture::new(MIB)?;
    let paused = f.copy(None, "1")?;
    let id = paused["transfer_id"].as_str().unwrap();
    let manifest = f.stage(id).join("manifest");
    File::options()
        .append(true)
        .open(manifest)?
        .write_all(b"junk")?;
    assert!(matches!(f.copy(Some(id), "1"), Err(Error::Trailing)));
    let malformed = Builder::new()?.finish(&*storage::key(&f.key)?, true)?;
    fs::write(&f.source, malformed)?;
    assert!(f.copy(None, "1").is_err());
    assert!(!f.out.exists());
    Ok(())
}

#[test]
fn transfer_one_chunk_empty_file_and_no_duplicate_publication() -> Result<()> {
    let f = Fixture::new(0)?;
    assert!(matches!(f.copy(None, "0"), Err(Error::Usage(_))));
    let done = f.copy(None, "1")?;
    assert_eq!(done["phase"], "complete");
    assert_eq!(done["verified_chunks"], 1);
    assert!(matches!(f.copy(None, "1"), Err(Error::Output)));
    assert_eq!(verify(&f.key, &f.out)?.kind, "backup");
    Ok(())
}
