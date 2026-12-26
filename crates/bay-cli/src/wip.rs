//! Separate Git recovery shelf. A verified local bundle is never a push.
mod publish;
mod recurring;
use crate::{
    Error, Result, actions,
    config::{self, Config},
    runtime, store, workspace,
};
use bay_execution::terminals::Occupancy;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Command, Stdio},
};
use uuid::Uuid;

const MAX: u64 = 512 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    latest: Save,
    checksum: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    version: u8,
    workspace: Uuid,
    owner: String,
    sequence: u64,
    parent: String,
    tree: String,
    git_commit: String,
    bundle_sha256: String,
    bytes: u64,
}

fn hex(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hash(file: &mut File) -> Result<String> {
    file.rewind()?;
    let mut sha = Sha256::new();
    let bytes = io::copy(&mut file.take(MAX + 1), &mut sha)?;
    require!(bytes > 0 && bytes <= MAX, "invalid Git bundle size");
    Ok(format!("{:x}", sha.finalize()))
}

impl Save {
    fn verify(&self, dir: &Path, cfg: &Config) -> Result<()> {
        require!(
            self.version == 1
                && self.workspace == cfg.id
                && self.owner == cfg.owner
                && self.sequence > 0
                && self.bundle_sha256.len() == 64
                && hex(&self.bundle_sha256)
                && [&self.parent, &self.tree, &self.git_commit]
                    .into_iter()
                    .all(|v| hex(v) && v.len() == self.parent.len()),
            "invalid Git recovery receipt"
        );
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join(format!("{}.bundle", self.bundle_sha256)))?;
        let m = file.metadata()?;
        require!(
            m.is_file()
                && m.uid() == rustix::process::getuid().as_raw()
                && m.mode() & 0o077 == 0
                && m.nlink() == 1
                && m.len() == self.bytes
                && hash(&mut file)? == self.bundle_sha256
                && head(&mut file)? == self.git_commit,
            "Git recovery bundle damaged or unavailable"
        );
        Ok(())
    }
}

fn observer(ws: &Path, cfg: &Config, operation: &[&str]) -> Result<Command> {
    let mut words = Vec::from(
        [
            "/usr/bin/timeout",
            "-k",
            "2",
            "90",
            "/bin/bash",
            "-c",
            include_str!("wip.sh"),
            "bay-wip",
        ]
        .map(str::to_owned),
    );
    words.extend(operation.iter().map(|s| s.to_string()));
    let mut cmd = match cfg.workspace.original() {
        Some(path) => {
            bay_sandbox::live_observe(ws, bay_history::original_directory(ws, path)?, &words)?
        }
        None => bay_sandbox::observe(ws, &words)?,
    };
    cmd.stdin(Stdio::null()).stderr(Stdio::null());
    Ok(cmd)
}

fn sample(ws: &Path, cfg: &Config) -> Result<(String, String)> {
    let output = observer(ws, cfg, &["state"])?.output()?;
    let text = std::str::from_utf8(&output.stdout).unwrap_or_default();
    let (parent, tree) = text.trim_end().split_once(' ').unwrap_or_default();
    require!(
        output.status.success() && hex(parent) && hex(tree) && parent.len() == tree.len(),
        "cannot sample this Git checkout; require a complete committed repository without filters, hidden entries or nested repositories"
    );
    Ok((parent.to_string(), tree.to_string()))
}

fn head(file: &mut File) -> Result<String> {
    file.rewind()?;
    let mut lines = BufReader::new(file.take(4096)).lines();
    let invalid = || Error::Refused("invalid standalone Git bundle".into());
    let version = lines.next().transpose()?.ok_or_else(invalid)?;
    require!(
        matches!(version.as_str(), "# v2 git bundle" | "# v3 git bundle"),
        "unsupported Git bundle"
    );
    for line in lines {
        let line = line?;
        if line.starts_with('@') {
            continue;
        }
        let oid = line
            .strip_suffix(" HEAD")
            .filter(|s| hex(s))
            .ok_or_else(invalid)?;
        return Ok(oid.to_string());
    }
    Err(invalid())
}

fn stage(dir: &Path, stream: impl Read, file: &mut File) -> Result<u64> {
    let mut reader = BufReader::new(stream);
    let mut size = String::new();
    (&mut reader).take(16).read_line(&mut size)?;
    let bytes = size
        .strip_suffix('\n')
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| (1..=MAX).contains(n))
        .ok_or_else(|| {
            Error::Refused("Git bundle capture or verification failed; limit 512 MiB".into())
        })?;
    bay_history::capacity(dir)?.check_write(bytes)?;
    require!(
        io::copy(&mut reader.take(bytes + 1), file)? == bytes,
        "incomplete Git recovery stream"
    );
    Ok(bytes)
}

fn capture(
    ws: &Path,
    cfg: &Config,
    dir: &Path,
    sequence: u64,
    state: (String, String),
) -> Result<(Save, tempfile::NamedTempFile)> {
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    let mut child = observer(ws, cfg, &["capture", &state.0, &state.1])?
        .stdout(Stdio::piped())
        .spawn()?;
    let copied = stage(dir, child.stdout.take().unwrap(), staged.as_file_mut());
    let status = child.wait()?;
    let bytes = copied?;
    require!(
        status.success(),
        "Git bundle capture or verification failed; limit 512 MiB"
    );
    let git_commit = head(staged.as_file_mut())?;
    let bundle_sha256 = hash(staged.as_file_mut())?;
    require!(
        sample(ws, cfg)? == state,
        "Git project changed during capture; pause writers and retry"
    );
    let save = Save {
        version: 1,
        workspace: cfg.id,
        owner: cfg.owner.clone(),
        sequence,
        parent: state.0,
        tree: state.1,
        git_commit,
        bundle_sha256,
        bytes,
    };
    staged.as_file().sync_all()?;
    Ok((save, staged))
}

fn install(dir: &Path, cfg: &Config, save: &Save, staged: tempfile::NamedTempFile) -> Result<()> {
    let path = dir.join(format!("{}.bundle", save.bundle_sha256));
    if let Err(e) = staged.persist_noclobber(&path) {
        if e.error.kind() != io::ErrorKind::AlreadyExists {
            return Err(e.error.into());
        }
        save.verify(dir, cfg)?;
    }
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn report(dir: &Path, save: Option<&Save>, outcome: &str) -> Result<()> {
    let path = save.map(|s| dir.join(format!("{}.bundle", s.bundle_sha256)));
    let mut report = publish::status(dir, save).unwrap_or_else(|_|json!({
        "publication":"unavailable",
        "warning":"Local save verified. Inspect publication records and remote refs before further uploads."
    }));
    report["outcome"] = json!(outcome);
    report["schedule"] = recurring::status(dir);
    if save.is_none() && !report["schedule"].is_null() {
        report["outcome"] = json!("missing-baseline");
        report["publication"] = json!("unavailable");
    }
    report["latest"] = json!(save);
    report["bundle"] = json!(path);
    actions::output(&report)
}

fn epoch(ws: &Path, cfg: &Config) -> Result<Option<Uuid>> {
    match runtime::terminals(ws, cfg).occupancy {
        Occupancy::Stopped {} => Ok(None),
        Occupancy::Observed { run_epoch, .. } => Ok(Some(run_epoch)),
        _ => Err(Error::Refused(
            "unknown Git project custody; finish Stop or recovery first".into(),
        )),
    }
}

fn previous(dir: &Path, cfg: &Config) -> Result<Option<Save>> {
    let last = dir.join("latest.json");
    if !workspace::present(&last)? {
        return Ok(None);
    }
    let receipt: Receipt = serde_json::from_str(&store::read(&last)?)?;
    require!(
        config::digest(&receipt.latest)? == receipt.checksum,
        "Git recovery receipt damaged"
    );
    receipt.latest.verify(dir, cfg)?;
    Ok(Some(receipt.latest))
}

pub(crate) fn run(root: &Path, ws: &Path, cfg: &Config, args: &[String]) -> Result<()> {
    let (status, changed) = match args {
        [s, ..] if matches!(s.as_str(), "publish" | "schedule") => (true, false),
        [s] if s == "unschedule" => (true, false),
        [s, f, _] if s == "tick" && f == "--policy" => (false, true),
        [s] if s == "status" => (true, false),
        [s] if s == "save" => (false, false),
        [s, f] if s == "save" && f == "--if-changed" => (false, true),
        _ => {
            return Err(Error::Refused(
                "use bay wip status, save, publish, schedule, tick or unschedule".into(),
            ));
        }
    };
    let _registry = store::DirectoryLock::Shared.acquire(root)?;
    require!(
        config::load(root, ws)? == *cfg,
        "workspace changed during selection"
    );
    let shelf = root.join("wip");
    let dir = shelf.join(cfg.id.to_string());
    for path in [&shelf, &dir] {
        if status {
            if !workspace::present(path)? {
                require!(args[0] == "status", "save a Git bundle before publication");
                return report(&dir, None, "empty");
            }
            store::private(path)?;
        } else {
            store::dir(path)?;
        }
    }
    let _lock = store::lock(&dir)?;
    if args[0] == "unschedule" {
        return recurring::disable(&dir, cfg);
    }
    let prior = previous(&dir, cfg)?;
    if prior.is_none() && args[0] != "status" {
        require!(
            !workspace::present(&dir.join("schedule.json"))?,
            "missing WIP baseline; restore the verified local shelf first"
        );
    }
    if args[0] == "tick" {
        recurring::check(&dir, cfg, &args[2])?;
    }
    if matches!(args[0].as_str(), "publish" | "schedule") {
        let save = prior
            .as_ref()
            .ok_or_else(|| Error::Refused("save a Git bundle before publication".into()))?;
        if args[0] == "schedule" {
            return recurring::schedule(ws, &dir, cfg, save, args);
        }
        return publish::run(ws, &dir, cfg, save, args);
    }
    if status {
        return report(
            &dir,
            prior.as_ref(),
            if prior.is_some() { "verified" } else { "empty" },
        );
    }
    require!(
        cfg.barrier.kind == "process",
        "Git recovery currently requires a Process workspace"
    );
    let run = epoch(ws, cfg)?;
    let active = run.is_some();
    let revalidate = || -> Result<()> {
        require!(
            config::load(root, ws)? == *cfg && (!active || epoch(ws, cfg)? == run),
            "workspace changed during Git recovery"
        );
        Ok(())
    };
    let _offline = if active {
        None
    } else {
        Some(runtime::inspect_stopped(ws)?)
    };
    let _host = if active {
        None
    } else {
        cfg.workspace
            .original()
            .map(store::lock_directory)
            .transpose()?
    };
    if cfg.workspace.exchange {
        bay_reconcile::ensure_ready(ws)?;
    }
    let state = sample(ws, cfg)?;
    if changed
        && prior
            .as_ref()
            .is_some_and(|s| s.parent == state.0 && s.tree == state.1)
    {
        revalidate()?;
        return report(&dir, prior.as_ref(), "unchanged");
    }
    let sequence = prior
        .map_or(0, |s| s.sequence)
        .checked_add(1)
        .ok_or_else(|| Error::Refused("Git recovery sequence exhausted".into()))?;
    bay_history::capacity(&dir)?.check_write(1)?;
    let (save, staged) = capture(ws, cfg, &dir, sequence, state)?;
    let receipt = Receipt {
        checksum: config::digest(&save)?,
        latest: save,
    };
    let bytes = serde_json::to_vec(&receipt)?;
    bay_history::capacity(&dir)?.check_write(bytes.len() as u64)?;
    revalidate()?;
    install(&dir, cfg, &receipt.latest, staged)?;
    store::put(&dir.join("latest.json"), &bytes)?;
    if args[0] == "tick" {
        drop((_offline, _host));
        return recurring::tick(ws, &dir, cfg, &receipt.latest, &args[2]);
    }
    report(&dir, Some(&receipt.latest), "saved")
}
