//! The accepted snapshots, seed ledger and durable write intent stay outside
//! the private home. A managed target is an ordinary 0400 copy, never a link
//! into the host catalog. Mode and bytes are checked at every cold verification.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::catalog::{Catalog, Snapshot, store_revision};
use crate::files::{self, Dir, split};
use crate::model::{
    BUNDLE, Bundle, Entry, Mode, TEXT, digest, is_name, safe_path, validate_targets,
};
use crate::{Error, Result, require};

const LOCK: &str = "profiles.lock";
const INTENT: &str = "profiles.pending";
const MAX_LOCK: usize = 2 * BUNDLE;
const INTERRUPTED: &str =
    "interrupted profile refresh; keep stopped and review bay config recover -n";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Applied {
    version: u8,
    profiles: Vec<Snapshot>,
    seeded: BTreeSet<String>,
}

impl Applied {
    fn load(ws: &Dir) -> Result<Self> {
        let Some(raw) = ws.read(LOCK, MAX_LOCK)? else {
            return Ok(Self {
                version: 1,
                profiles: Vec::new(),
                seeded: BTreeSet::new(),
            });
        };
        let state: Self = serde_json::from_slice(&raw)
            .map_err(|_| Error::Invalid("invalid accepted profile lock"))?;
        require(state.version == 1, "unsupported profile lock")?;
        for path in &state.seeded {
            safe_path(path)?;
        }
        validate_snapshots(&state.profiles)?;
        for snapshot in &state.profiles {
            for entry in &snapshot.bundle.files {
                require(
                    entry.mode == Mode::Managed || state.seeded.contains(&entry.to),
                    "missing seed history",
                )?;
            }
        }
        Ok(state)
    }

    fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.profiles.iter().flat_map(|p| &p.bundle.files)
    }

    fn managed(&self) -> BTreeMap<&str, &Entry> {
        self.entries()
            .filter(|e| e.mode == Mode::Managed)
            .map(|e| (e.to.as_str(), e))
            .collect()
    }

    fn verify(&self, home: &Dir) -> Result<()> {
        for entry in self.entries().filter(|e| e.mode == Mode::Managed) {
            if stamp(home, &entry.to)? != Some(Stamp::of(entry)) {
                return Err(Error::Conflict(entry.to.clone()));
            }
        }
        Ok(())
    }

    fn report(&self, out: &mut dyn Write, next: &[Snapshot]) -> Result<()> {
        for prior in &self.profiles {
            writeln!(out, "active {}", prior.reference())?;
            if !next.iter().any(|p| p.name == prior.name) {
                writeln!(out, "remove {}", prior.name)?;
                Bundle::empty().review(&prior.bundle, out)?;
            }
        }
        for new in next {
            let old = self.profiles.iter().find(|p| p.name == new.name);
            if old.is_some_and(|p| p.digest == new.digest) {
                continue;
            }
            writeln!(out, "available {}", new.reference())?;
            let empty = Bundle::empty();
            new.bundle.review(old.map_or(&empty, |p| &p.bundle), out)?;
        }
        Ok(())
    }
}

fn validate_snapshots(profiles: &[Snapshot]) -> Result<()> {
    require(profiles.len() <= 128, "oversized profile selection")?;
    for snapshot in profiles {
        require(
            snapshot.digest == snapshot.bundle.id()?,
            "accepted profile digest mismatch",
        )?;
    }
    validate_profiles(profiles)
}

fn validate_profiles(profiles: &[Snapshot]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for p in profiles {
        require(
            is_name(&p.name) && seen.insert(&p.name),
            "invalid or duplicate profile name",
        )?;
    }
    validate_targets(profiles.iter().flat_map(|p| &p.bundle.files))
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stamp {
    mode: u32,
    digest: String,
}

impl Stamp {
    fn of(entry: &Entry) -> Self {
        Self {
            mode: entry.mode.permissions(),
            digest: digest(entry.text.as_bytes()),
        }
    }
}

fn stamp(home: &Dir, path: &str) -> Result<Option<Stamp>> {
    let (parent, leaf) = split(path);
    let conflict = |_| Error::Conflict(path.to_owned());
    let Some(dir) = home.walk(parent, false).map_err(conflict)? else {
        return Ok(None);
    };
    let Some(fd) = dir.inspect(leaf).map_err(conflict)? else {
        return Ok(None);
    };
    let mode = fd.metadata()?.mode() & 0o7777;
    let bytes = files::read(&fd, TEXT).map_err(conflict)?;
    Ok(Some(Stamp {
        mode,
        digest: digest(&bytes),
    }))
}

// A seed is private even when it precedes enrollment. Check its type without
// opening its contents. Once seeded, neither removal nor rollback reseeds it.
fn occupied(home: &Dir, path: &str) -> Result<bool> {
    let (parent, leaf) = split(path);
    let conflict = |_| Error::Conflict(path.to_owned());
    let Some(dir) = home.walk(parent, false).map_err(conflict)? else {
        return Ok(false);
    };
    Ok(dir.inspect(leaf).map_err(conflict)?.is_some())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    prior: String,
    next: String,
    changes: BTreeMap<String, Option<Stamp>>,
}

// Only files that are either absent or managed before this transaction can
// appear in the intent. Rollback never needs to store a private home file.
fn recover(ws: &Dir, home: &Dir, active: &Applied) -> Result<()> {
    settlement(ws, home, active)?.commit(ws, home, active)
}

struct Settlement {
    intent: String,
    rollback: Vec<(String, Option<Stamp>)>,
}

impl Settlement {
    fn revision(&self) -> Result<String> {
        let paths: Vec<_> = self.rollback.iter().map(|(path, _)| path).collect();
        Ok(digest(&serde_json::to_vec(&(&self.intent, paths))?))
    }

    fn check(&self, ws: &Dir) -> Result<()> {
        require(
            digest(&ws.required(INTENT, 512 << 10)?) == self.intent,
            "profile recovery intent changed",
        )
    }

    fn commit(self, ws: &Dir, home: &Dir, active: &Applied) -> Result<()> {
        self.check(ws)?;
        // Only the exact set inspected for this revision can be rolled back.
        let managed = active.managed();
        for (path, after) in &self.rollback {
            if &stamp(home, path)? != after {
                return Err(Error::Conflict(path.clone()));
            }
            let (parent, leaf) = split(path);
            let dir = home.create(parent)?;
            match managed.get(path.as_str()) {
                Some(e) => dir.write(
                    leaf,
                    e.text.as_bytes(),
                    e.mode.permissions(),
                    after.is_some(),
                )?,
                None => dir.remove(leaf)?,
            }
        }
        active.verify(home)?;
        self.check(ws)?;
        ws.remove(INTENT)
    }
}

fn settlement(ws: &Dir, home: &Dir, active: &Applied) -> Result<Settlement> {
    let raw = ws.required(INTENT, 512 << 10)?;
    let intent: Intent = serde_json::from_slice(&raw).map_err(|_| Error::Invalid(INTERRUPTED))?;
    let id = digest(&serde_json::to_vec(active)?);
    let mut rollback = Vec::new();
    if id == intent.next {
        active.verify(home)?;
    } else {
        require(
            id == intent.prior,
            "profile transaction does not match accepted lock",
        )?;
        let managed = active.managed();
        for (path, entry) in &managed {
            if !intent.changes.contains_key(*path) && stamp(home, path)? != Some(Stamp::of(entry)) {
                return Err(Error::Conflict((*path).into()));
            }
        }
        for (path, after) in intent.changes {
            safe_path(&path)?;
            let prior = managed.get(path.as_str()).copied();
            let current = stamp(home, &path)?;
            if current == prior.map(Stamp::of) {
                continue;
            }
            if current != after {
                return Err(Error::Conflict(path));
            }
            rollback.push((path, after));
        }
    }
    Ok(Settlement {
        intent: digest(&raw),
        rollback,
    })
}

/// Inspect the durable home cutover without consulting a profile channel.
/// Under the exclusive offline workspace lock, pass the same inspected
/// revision back to settle only that transaction. Never install a new pin.
#[derive(Serialize, PartialEq)]
pub struct Recovery {
    pub pins: Vec<String>,
    pub ledger_present: bool,
    accepted: String,
    pending: Option<String>,
}

pub fn recover_home(ws: &Path, reviewed: Option<&Recovery>) -> Result<Recovery> {
    let dir = Dir::open(ws)?;
    let home = dir
        .walk("home", false)?
        .ok_or(Error::Invalid("missing private home"))?;
    let active = Applied::load(&dir)?;
    let pending = if dir.inspect(INTENT)?.is_some() {
        Some(settlement(&dir, &home, &active)?)
    } else {
        active.verify(&home)?;
        None
    };
    let state = Recovery {
        pins: active.profiles.iter().map(Snapshot::reference).collect(),
        ledger_present: dir.inspect(LOCK)?.is_some(),
        accepted: digest(&serde_json::to_vec(&active)?),
        pending: pending.as_ref().map(Settlement::revision).transpose()?,
    };
    if let Some(reviewed) = reviewed {
        require(&state == reviewed, "profile recovery review expired")?;
        if let Some(plan) = pending {
            plan.commit(&dir, &home, &active)?;
        }
    }
    Ok(state)
}

struct Change<'a> {
    path: &'a str,
    before: Option<&'a Entry>,
    after: Option<&'a Entry>,
}

fn plan<'a>(home: &Dir, old: &'a Applied, next: &'a Applied) -> Result<Vec<Change<'a>>> {
    old.verify(home)?;
    let mut managed = old.managed();
    let mut changes = Vec::new();
    for entry in next.entries() {
        let path = entry.to.as_str();
        if entry.mode == Mode::Seed && old.seeded.contains(path) {
            // A formerly seeded path might now be managed: retire the managed
            // copy below without recreating a previously deleted private seed.
            continue;
        }
        let before = managed.remove(path);
        if let Some(prior) = before {
            if prior.mode == entry.mode && prior.text == entry.text {
                continue;
            }
        } else if occupied(home, path)? {
            if entry.mode == Mode::Seed {
                continue;
            }
            return Err(Error::Conflict(path.into()));
        }
        changes.push(Change {
            path,
            before,
            after: Some(entry),
        });
    }
    for (path, entry) in managed {
        changes.push(Change {
            path,
            before: Some(entry),
            after: None,
        });
    }
    Ok(changes)
}

fn activate(
    ws: &Dir,
    home: &Dir,
    old: &Applied,
    next: &Applied,
    changes: &[Change<'_>],
) -> Result<()> {
    let raw = serde_json::to_vec(next)?;
    require(raw.len() <= MAX_LOCK, "accepted profile lock too large")?;
    let lock = ws.stage(&raw, 0o600)?;
    let mut intent = Intent {
        prior: digest(&serde_json::to_vec(old)?),
        next: digest(&raw),
        changes: BTreeMap::new(),
    };
    let mut staged: Vec<Option<NamedTempFile>> = Vec::with_capacity(changes.len());
    for change in changes {
        let temp = change
            .after
            .map(|entry| ws.stage(entry.text.as_bytes(), entry.mode.permissions()))
            .transpose()?;
        staged.push(temp);
        intent
            .changes
            .insert(change.path.to_string(), change.after.map(Stamp::of));
    }
    ws.write(INTENT, &serde_json::to_vec(&intent)?, 0o600, false)?;
    for (change, temp) in changes.iter().zip(staged) {
        if stamp(home, change.path)? != change.before.map(Stamp::of) {
            return Err(Error::Conflict(change.path.into()));
        }
        let (parent, leaf) = split(change.path);
        let dir = home.create(parent)?;
        match temp {
            Some(file) => dir.commit(file, leaf, change.before.is_some())?,
            None => dir.remove(leaf)?,
        }
    }
    ws.commit(lock, LOCK, true)?;
    ws.remove(INTENT)
}

fn verify_home(ws: &Path, pins: Option<&[String]>) -> Result<()> {
    let dir = Dir::open(ws)?;
    require(dir.inspect(INTENT)?.is_none(), INTERRUPTED)?;
    let state = Applied::load(&dir)?;
    if let Some(pins) = pins {
        check_pins(&state.profiles, pins)?;
    }
    state.verify(
        &dir.walk("home", false)?
            .ok_or(Error::Invalid("missing private home"))?,
    )
}

/// Cold-start preflight uses only accepted local snapshots, not mutable heads.
pub fn verify(ws: &Path) -> Result<()> {
    verify_home(ws, None)
}

/// Also detect an interrupted configuration commit or missing profile lock.
pub fn verify_pins(ws: &Path, pins: &[String]) -> Result<()> {
    verify_home(ws, Some(pins))
}

/// Only the accepted revisions. Deserialization does not establish approval;
/// validate against the independently reviewed ordered pins before use.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileKit {
    profiles: Vec<Snapshot>,
}

/// Capture from the committed lock, never from private files or channel heads.
pub fn profile_kit(ws: &Path, pins: &[String]) -> Result<ProfileKit> {
    approved(&Dir::open(ws)?, pins)
}

fn approved(dir: &Dir, pins: &[String]) -> Result<ProfileKit> {
    require(
        dir.inspect(INTENT)?.is_none() && dir.inspect("updating")?.is_none(),
        INTERRUPTED,
    )?;
    let state = Applied::load(dir)?;
    check_pins(&state.profiles, pins)?;
    Ok(ProfileKit {
        profiles: state.profiles,
    })
}

impl ProfileKit {
    pub fn validate(&self, pins: &[String]) -> Result<()> {
        check_pins(&self.profiles, pins)?;
        validate_snapshots(&self.profiles)
    }

    /// Only for an independently approved kit and a fresh unpublished workspace.
    /// Immutable pins may remain in the registry if staging subsequently fails.
    pub fn install(&self, root: &Path, ws: &Path, pins: &[String]) -> Result<()> {
        self.validate(pins)?;
        let dir = Dir::open(ws)?;
        let home = dir
            .walk("home", false)?
            .ok_or(Error::Invalid("missing private home"))?;
        require(
            dir.inspect(LOCK)?.is_none()
                && dir.inspect(INTENT)?.is_none()
                && home.entries()?.next().is_none(),
            "profile restore requires a fresh workspace",
        )?;
        if pins.is_empty() {
            return Ok(());
        }
        {
            let catalog = Catalog::open(root, true)?;
            for snapshot in &self.profiles {
                let channel = catalog.directory(&snapshot.name, true)?;
                store_revision(&channel, &snapshot.digest, &snapshot.bundle)?;
            }
        }
        // Resolve through the same pinned reader used by later local reviews.
        install(root, ws, pins, false)
    }
}

fn check_pins(profiles: &[Snapshot], pins: &[String]) -> Result<()> {
    let matches = profiles.len() == pins.len()
        && profiles
            .iter()
            .zip(pins)
            .all(|(p, pin)| pin.split_once('@') == Some((p.name.as_str(), p.digest.as_str())));
    require(
        matches,
        "accepted profiles do not match the workspace lock; review and refresh",
    )
}

// Outside all exported roots: a private edit may contain login data even
// when the approved snapshot did not. Never publish it in the agent home.
const RECOVERY: &str = "profile-recovery";
const REPAIR_REVISION: &str = "profiles.repair";

fn next_repair(ws: &Dir) -> Result<u64> {
    let Some(raw) = ws.read(REPAIR_REVISION, 20)? else {
        return Ok(1);
    };
    serde_json::from_slice::<u64>(&raw)
        .ok()
        .and_then(|n| n.checked_add(1))
        .ok_or(Error::Invalid("invalid profile repair revision"))
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum FileState {
    Verified,
    Missing,
    Permissions,
    Content,
    ContentAndPermissions,
    Unavailable,
}

#[derive(Serialize)]
pub struct ManagedFile {
    target: String,
    state: FileState,
}

/// Report only approved destinations under the caller's stopped workspace lock.
/// Never read seeded files or forward private file details from failed checks.
pub fn managed_files(ws: &Path, pins: &[String]) -> Result<Vec<ManagedFile>> {
    let dir = Dir::open(ws)?;
    let kit = approved(&dir, pins)?;
    let home = dir
        .walk("home", false)?
        .ok_or(Error::Invalid("missing private home"))?;
    let mut files = Vec::new();
    for profile in kit.profiles {
        for entry in profile
            .bundle
            .files
            .into_iter()
            .filter(|e| e.mode == Mode::Managed)
        {
            let state = match stamp(&home, &entry.to) {
                Err(_) => FileState::Unavailable,
                Ok(None) => FileState::Missing,
                Ok(Some(current)) => {
                    let expected = Stamp::of(&entry);
                    match (
                        current.digest == expected.digest,
                        current.mode == expected.mode,
                    ) {
                        (true, true) => FileState::Verified,
                        (true, false) => FileState::Permissions,
                        (false, true) => FileState::Content,
                        (false, false) => FileState::ContentAndPermissions,
                    }
                }
            };
            files.push(ManagedFile {
                target: entry.to,
                state,
            });
        }
    }
    Ok(files)
}

/// One stopped-home repair. Never serialize approved or private file contents.
#[derive(Serialize)]
pub struct Repair {
    target: String,
    profile: String,
    preserved: Option<String>,
    revision: u64,
    #[serde(skip)]
    ws: Dir,
    before: Option<Stamp>,
    approved: Stamp,
    #[serde(skip)]
    home: Dir,
    #[serde(skip)]
    text: String,
}

impl Repair {
    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn preserved(&self) -> Option<&str> {
        self.preserved.as_deref()
    }

    /// Resolve only the installed snapshot, never a channel head or host source.
    /// The caller holds the stopped workspace lock through review and commit.
    pub fn review(ws: &Path, pins: &[String], target: &str) -> Result<Self> {
        safe_path(target)?;
        let dir = Dir::open(ws)?;
        let (profile, entry) = approved(&dir, pins)?
            .profiles
            .into_iter()
            .find_map(|snapshot| {
                let pin = snapshot.reference();
                snapshot
                    .bundle
                    .files
                    .into_iter()
                    .find(|entry| entry.to == target && entry.mode == Mode::Managed)
                    .map(|entry| (pin, entry))
            })
            .ok_or(Error::Invalid("not an approved managed file"))?;
        let home = dir
            .walk("home", false)?
            .ok_or(Error::Invalid("missing private home"))?;
        let before = stamp(&home, target)?;
        let approved = Stamp::of(&entry);
        require(
            before.as_ref() != Some(&approved),
            "managed file already matches the approved copy",
        )?;
        let revision = next_repair(&dir)?;
        let preserved = before.as_ref().map(|_| format!("{RECOVERY}/{revision}"));
        if preserved.is_some() {
            if let Some(backup) = dir.walk(RECOVERY, false)? {
                backup.private()?;
                require(
                    backup.inspect(&revision.to_string())?.is_none(),
                    "repair destination occupied",
                )?;
            }
        }
        Ok(Self {
            revision,
            target: target.into(),
            profile,
            preserved,
            before,
            approved,
            ws: dir,
            home,
            text: entry.text,
        })
    }

    /// Retire the review before writing. Even after a crash, a new attempt
    /// always writes and syncs its own copy before replacing the target.
    pub fn commit(&self) -> Result<()> {
        let (parent, leaf) = split(&self.target);
        require(
            next_repair(&self.ws)? == self.revision,
            "profile repair expired",
        )?;
        require(
            stamp(&self.home, &self.target)? == self.before,
            "private file changed; review again",
        )?;
        let file = self.ws.stage(self.text.as_bytes(), self.approved.mode)?;
        let revision = self.revision.to_string();
        self.ws
            .write(REPAIR_REVISION, revision.as_bytes(), 0o600, true)?;
        if let Some(before) = &self.before {
            let private = self.home.required(&self.target, TEXT)?;
            require(
                digest(&private) == before.digest,
                "private file changed; review again",
            )?;
            let dir = self.ws.create(RECOVERY)?;
            dir.private()?;
            dir.write(&revision, &private, 0o600, false)?;
        }
        let dir = self.home.create(parent)?;
        require(
            stamp(&self.home, &self.target)? == self.before,
            "private file changed; review again",
        )?;
        dir.commit(file, leaf, self.before.is_some())
    }
}

/// Preview, or explicitly adopt, the supplied profiles under the caller's
/// exclusive stopped-workspace lock. Pass reviewed pins for race-free consent.
/// A preview never creates directories, updates the lock, or recovers intent.
pub fn install(root: &Path, ws: &Path, names: &[String], dry_run: bool) -> Result<()> {
    apply(root, ws, names, dry_run, || Ok(()))
}

pub trait BeginAdoption: FnOnce() -> io::Result<()> {}
impl<F> BeginAdoption for F where F: FnOnce() -> io::Result<()> {}

/// Under the workspace writer lock, record the enclosing configuration
/// transaction only after the complete file plan passed conflict checks.
/// The caller must also commit its lock when no home files need changing.
pub fn adopt(root: &Path, ws: &Path, names: &[String], begin: impl BeginAdoption) -> Result<()> {
    apply(root, ws, names, false, begin)
}

fn selection(root: &Path, names: &[String]) -> Result<Vec<Snapshot>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    require(names.len() <= 128, "oversized profile selection")?;
    let catalog = Catalog::open(root, false)?;
    let mut profiles = Vec::with_capacity(names.len());
    let mut size = 0;
    for name in names {
        let snapshot = catalog.snapshot(name)?;
        for entry in &snapshot.bundle.files {
            size += entry.text.len();
        }
        require(size <= crate::model::TOTAL, "oversized profile selection")?;
        profiles.push(snapshot);
    }
    validate_profiles(&profiles)?;
    Ok(profiles)
}

/// Validate the complete initial selection before showing any destinations.
/// Neither the original host paths nor the supplied file contents are printed.
pub fn review_home(root: &Path, pins: &[String], out: &mut dyn Write) -> Result<()> {
    for profile in selection(root, pins)? {
        for entry in profile.bundle.files {
            writeln!(
                out,
                "  {}: {} /home/dev/{} ({} bytes)",
                profile.name,
                entry.mode.label(),
                entry.to,
                entry.text.len()
            )?;
        }
    }
    Ok(())
}

fn apply(
    root: &Path,
    ws: &Path,
    names: &[String],
    dry_run: bool,
    begin: impl BeginAdoption,
) -> Result<()> {
    let dir = Dir::open(ws)?;
    let home = dir
        .walk("home", false)?
        .ok_or(Error::Invalid("missing private home"))?;
    let old = Applied::load(&dir)?;
    if dir.inspect(INTENT)?.is_some() {
        require(!dry_run, INTERRUPTED)?;
        recover(&dir, &home, &old)?;
    }
    if names.is_empty() && old.profiles.is_empty() {
        if !dry_run {
            begin()?;
        }
        return Ok(());
    }
    let profiles = selection(root, names)?;
    if dry_run {
        old.report(&mut io::stdout().lock(), &profiles)?;
    }
    let mut seeded = old.seeded.clone();
    for entry in profiles.iter().flat_map(|p| &p.bundle.files) {
        if entry.mode == Mode::Seed {
            seeded.insert(entry.to.clone());
        }
    }
    let next = Applied {
        version: 1,
        profiles,
        seeded,
    };
    let changes = plan(&home, &old, &next)?;
    if dry_run {
        let mut out = io::stdout().lock();
        for change in changes {
            let action = change.after.map_or("remove", |e| e.mode.label());
            writeln!(out, "{action} {}", change.path)?;
        }
        return Ok(());
    }
    begin()?;
    if changes.is_empty()
        && old
            .profiles
            .iter()
            .map(|s| (&s.name, &s.digest))
            .eq(next.profiles.iter().map(|s| (&s.name, &s.digest)))
    {
        return Ok(());
    }
    if let Err(cause) = activate(&dir, &home, &old, &next, &changes) {
        if dir.inspect(INTENT)?.is_some() {
            let rollback = Applied::load(&dir).and_then(|state| recover(&dir, &home, &state));
            if let Err(recovery) = rollback {
                return Err(Error::Recovery {
                    cause: Box::new(cause),
                    recovery: Box::new(recovery),
                });
            }
        }
        return Err(cause);
    }
    Ok(())
}
