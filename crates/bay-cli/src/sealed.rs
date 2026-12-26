//! Host custody only: neither a workspace input binding nor a release path.
mod age;
mod audit;
pub(crate) mod automatic;
mod export;
pub(crate) mod keys;
pub(crate) mod kit;
mod schema;
pub(crate) mod session;
mod source;
mod verify;

use crate::{Error, Result, actions, config, store};
use clap::Parser;
use rustix::fs::{CWD, Mode, OFlags, RenameFlags, ResolveFlags, openat2, renameat_with};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, File, Permissions},
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::SystemTime,
};
use uuid::Uuid;

const LIMIT: u64 = 1 << 20;

pub(crate) fn export_parent(root: &Path, registry: &File, path: &Path) -> Result<File> {
    export::destination(root, registry, path)
}

/// Hold both locks until the host-only export has been published.
pub(crate) fn export_directory(
    root: &Path,
    registry: &File,
    path: &Path,
) -> Result<(Option<File>, File)> {
    let profiles = source::profiles(root, path)?;
    Ok((profiles, export::destination(root, registry, path)?))
}

#[derive(Parser)]
#[command(name = "bay sealed capture")]
struct Capture {
    slot: String,
    #[arg(long)]
    from: PathBuf,
    #[arg(long)]
    recipient: String,
    #[arg(long)]
    portable: bool,
    #[arg(long)]
    age: PathBuf,
    #[arg(long)]
    age_sha256: String,
    #[arg(
        short = 'n',
        long,
        required_unless_present = "confirm",
        conflicts_with = "confirm"
    )]
    dry_run: bool,
    #[arg(long)]
    confirm: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u8,
    workspace: Uuid,
    generation: u64,
    slot: String,
    revision: Uuid,
    captured_unix: u64,
    recipient_sha256: String,
    age_sha256: String,
    ciphertext_sha256: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    portable: bool,
}

#[derive(Serialize)]
struct Revision {
    #[serde(flatten)]
    receipt: Receipt,
    #[serde(skip_serializing_if = "Option::is_none")]
    export_withdrawn_unix: Option<u64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    withdrawal_pending: bool,
}

impl Revision {
    fn name(&self, owner: &str) -> Result<String> {
        match self.export_withdrawn_unix {
            None => config::digest(&(owner, &self.receipt)),
            Some(at) => Ok(format!(
                "withdrawn.{at}.{}",
                config::digest(&(owner, self))?
            )),
        }
    }
}

fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn inventory(root: &Path, id: Uuid) -> Result<Vec<String>> {
    let mut hashes: Vec<_> = receipts(root, id)?
        .into_iter()
        .map(|row| row.receipt.ciphertext_sha256)
        .collect();
    hashes.sort_unstable();
    Ok(hashes)
}

// Observe durable withdrawal intents as well as published directory names.
// Keep withdrawal itself independent of reading the audit for other actions.
fn policy_records(root: &Path, id: Uuid) -> Result<Vec<Revision>> {
    let mut rows = receipts(root, id)?;
    let mut active = rows
        .iter_mut()
        .filter(|row| row.receipt.portable && row.export_withdrawn_unix.is_none())
        .peekable();
    if active.peek().is_some() {
        let blocked = audit::withdrawals(root, id)?;
        for row in active {
            row.withdrawal_pending = blocked.contains(&row.receipt.revision);
        }
    }
    Ok(rows)
}

// The ciphertext stays byte-identical on withdrawal. Commit separately
// to the host's current export decisions without listing private slot names.
pub(crate) fn coverage(root: &Path, id: Uuid) -> Result<serde_json::Value> {
    let records = policy_records(root, id)?;
    let mut hashes = Vec::with_capacity(records.len());
    let mut pending = 0usize;
    let mut local_only = 0usize;
    let mut withdrawn = 0usize;
    for record in &records {
        hashes.push(&record.receipt.ciphertext_sha256);
        if !record.receipt.portable {
            local_only += 1;
        } else if record.export_withdrawn_unix.is_some() {
            withdrawn += 1;
        } else if record.withdrawal_pending {
            pending += 1;
        }
    }
    hashes.sort_unstable();
    Ok(json!({
        "local_revisions":records.len(), "inventory_sha256":config::digest(&hashes)?,
        "included_in_backup":false, "local_only":local_only, "withdrawn":withdrawn,
        "withdrawal_pending":pending,
        "eligible_for_separate_export":records.len()-local_only-withdrawn-pending,
        "policy_sha256":config::digest(&("sealed-coverage.v1",id,&records))?
    }))
}

// A nested bind mount at the inventory path must not redirect publication
// into even an operator-owned workspace or export.
fn local_dir(root: &File, dir: &Path) -> Result<()> {
    openat2(
        root,
        dir.file_name().unwrap(),
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
    )?;
    store::private(dir)
}

fn receipts(root: &Path, id: Uuid) -> Result<Vec<Revision>> {
    let base = root.join("sealed");
    let mut rows = Vec::new();
    if !exists(&base)? {
        return Ok(rows);
    }
    local_dir(&File::open(root)?, &base)?;
    let dir = base.join(id.to_string());
    if !exists(&dir)? {
        return Ok(rows);
    }
    local_dir(&File::open(&base)?, &dir)?;
    let owner = store::owner(root)?;
    let parent = File::open(&dir)?;
    let mut seen = std::collections::HashSet::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        local_dir(&parent, &path)?;
        let raw = store::read(&path.join("receipt.json"))?;
        let row: Receipt = serde_json::from_str(&raw)
            .map_err(|_| Error::Refused("invalid sealed receipt".into()))?;
        require!(
            row.version == 1
                && row.workspace == id
                && bay_core::valid_id(&row.slot)
                && bay_core::valid_digest(&row.recipient_sha256)
                && bay_core::valid_digest(&row.age_sha256)
                && seen.insert(row.revision)
                && age::verify(&path.join("record.age"))? == row.ciphertext_sha256,
            "damaged or misplaced sealed revision"
        );
        let name = path.file_name().unwrap();
        let withdrawn = name
            .to_str()
            .and_then(|s| s.strip_prefix("withdrawn."))
            .and_then(|s| s.split_once('.'))
            .and_then(|(t, _)| t.parse().ok());
        let revision = Revision {
            receipt: row,
            export_withdrawn_unix: withdrawn,
            withdrawal_pending: false,
        };
        require!(
            name == revision.name(&owner)?.as_str()
                && (withdrawn.is_none() || revision.receipt.portable),
            "damaged or misplaced sealed revision"
        );
        rows.push(revision);
    }
    rows.sort_unstable_by_key(|r| (r.receipt.captured_unix, r.receipt.revision));
    Ok(rows)
}

// The directory name commits to both the receipt and the ciphertext digest.
// The private local store is trusted; these hashes are not a publisher signature.
fn publish(base: &Path, owner: &str, row: &Receipt, mut encrypted: File) -> Result<()> {
    store::dir(base)?;
    local_dir(&File::open(base.parent().unwrap())?, base)?;
    let dir = base.join(row.workspace.to_string());
    store::dir(&dir)?;
    local_dir(&File::open(base)?, &dir)?;
    let staged = tempfile::Builder::new()
        .prefix(".capture-")
        .tempdir_in(base)?;
    fs::set_permissions(staged.path(), Permissions::from_mode(0o700))?;
    let mut record = File::create_new(staged.path().join("record.age"))?;
    io::copy(&mut encrypted, &mut record)?;
    record.set_permissions(Permissions::from_mode(0o400))?;
    record.sync_all()?;
    let mut receipt = File::create_new(staged.path().join("receipt.json"))?;
    receipt.write_all(&serde_json::to_vec(row)?)?;
    receipt.set_permissions(Permissions::from_mode(0o400))?;
    receipt.sync_all()?;
    File::open(staged.path())?.sync_all()?;
    let dest = dir.join(config::digest(&(owner, row))?);
    renameat_with(CWD, staged.path(), CWD, dest, RenameFlags::NOREPLACE)?;
    File::open(dir)?.sync_all()?;
    File::open(base)?.sync_all()?;
    Ok(())
}

fn capture(root: &Path, registry: &File, cfg: &config::Config, opts: Capture) -> Result<()> {
    require!(bay_core::valid_id(&opts.slot), "invalid sealed slot name");
    age::recipient(&opts.recipient)?;
    let input = source::Input::inspect(root, registry, &opts.from)?;
    let helper = age::helper(&opts.age, &opts.age_sha256, &input)?;
    let base = root.join("sealed");
    let previous = inventory(root, cfg.id)?;
    let recipient = config::digest_source(&opts.recipient);
    let review = json!({
        "action":"sealed_capture", "workspace":cfg.id, "generation":cfg.generation,
        "slot":opts.slot, "recipient_sha256":recipient, "age_sha256":opts.age_sha256,
        "portable":opts.portable,
        "effect":if opts.portable {
            "Permit a separate reviewed ciphertext export. No automatic backup, reader or guest access."
        } else {
            "One local age revision. No reader, guest access or export."
        }
    });
    let plan = config::digest(&(
        "sealed-capture-v1",
        cfg,
        &review,
        &opts.from,
        &input.stamp,
        &opts.age,
        &previous,
    ))?;
    let Some(approval) = &opts.confirm else {
        return actions::output(&json!({"plan_id":plan,"review":review}));
    };
    let revision = Uuid::new_v4();
    if approval != &plan {
        audit::Intent::denied(root, cfg, revision, audit::Operation::Capture)?;
        return Err(Error::Refused(
            "sealed review changed; preview again".into(),
        ));
    }
    let intent = audit::Intent::begin(root, cfg, revision, audit::Operation::Capture)?;
    let header = json!({"version":1,"workspace":cfg.id,"slot":opts.slot,
        "revision":revision,"length":input.stamp.len,"portable":opts.portable});
    let (encrypted, ciphertext_sha256) = age::encrypt(helper, &opts.recipient, &input, &header)?;
    input.check(&opts.from)?;
    let row = Receipt {
        version: 1,
        workspace: cfg.id,
        generation: cfg.generation,
        slot: opts.slot,
        revision,
        captured_unix: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| Error::Refused("invalid host clock".into()))?
            .as_secs(),
        recipient_sha256: recipient,
        age_sha256: opts.age_sha256,
        ciphertext_sha256,
        portable: opts.portable,
    };
    publish(&base, &cfg.owner, &row, encrypted)?;
    intent.complete()?;
    actions::output(&row)
}

pub(crate) fn run(root: &Path, ws: &Path, args: &[String]) -> Result<()> {
    if matches!(args.get(1).map(String::as_str), Some("verify" | "validate")) {
        return verify::run(root, ws, &args[1..]);
    }
    let registry = store::lock(root)?;
    let _workspace = store::lock(ws)?;
    let cfg = config::load(root, ws)?;
    match args.get(1).map(String::as_str) {
        Some("list") if args.len() == 2 => actions::output(&policy_records(root, cfg.id)?),
        Some("audit") => audit::inspect(root, cfg.id, &args[2..]),
        Some("export") => export::run(root, &registry, &cfg, &args[1..]),
        Some("withdraw") => export::withdraw(root, &cfg, &args[1..]),
        Some("capture") => {
            // Never reflect unrecognized arguments, private paths or key material.
            let opts = Capture::try_parse_from(&args[1..]).map_err(|_| {
                Error::Refused("sealed capture SLOT --from ABS --recipient AGE_PUBLIC_RECIPIENT --age ABS --age-sha256 HEX [--portable] {-n | --confirm PLAN}".into())
            })?;
            capture(root, &registry, &cfg, opts)
        }
        _ => Err(Error::Refused(
            "expected sealed capture, list, audit, verify, validate, export or withdraw".into(),
        )),
    }
}
