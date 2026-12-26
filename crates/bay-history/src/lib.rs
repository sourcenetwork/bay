//! Linux cold checkpoints. Callers must fence all writers for the entire
//! operation, including both roots for a paired capture. The history lock only
//! serializes controllers; it does not freeze editors or running workloads.

mod budget;
mod disk;
mod object;
mod original;
mod provenance;
pub use provenance::Provenance;
#[cfg(test)]
mod publication;
pub use original::{bind_original, check_live_extraction, check_original, original_directory};
mod restore;
mod store;
mod tree;

pub use budget::{
    BudgetReview, Expiry, ResetImpact, Storage, Usage, reset_impact, review_budget, set_budget,
    try_usage, usage,
};
pub use disk::{Capacity, capacity};
pub use object::{Compression, Deduplication, FRAMED_SESSION, session_frames};
pub use restore::{
    Addition, BeforeRestore, ParentDiff, Preview, Receipt, add_file, import_file, parent_diff,
    preview, preview_undo, receipts, reconcile, restore, restore_reviewed, saved_diff,
    selected_restore, undo_restore,
};
pub use store::{Page, RecentEvent, page, recent_events, try_reconcile};
pub use store::{Point, SessionCapture, latest_session, session_bytes, verify_sessions};

use rustix::fs::{CWD, RenameFlags, renameat_with};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use store::{Capture, Store};
use tree::Tree;

pub type Result<T, E = Error> = std::result::Result<T, E>;

const MAX_SESSION_BYTES: usize = 17 << 20;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("checkpoint I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("checkpoint filesystem: {0}")]
    Filesystem(#[from] rustix::io::Errno),
    #[error("checkpoint record: {0}")]
    Json(#[from] serde_json::Error),
    #[error("checkpoint chunking: {0}")]
    Chunk(#[from] fastcdc::v2020::Error),
    #[error("unsupported checkpoint entry {0:?}: {1}")]
    Unsupported(PathBuf, &'static str),
    #[error("checkpoint: {0}")]
    Invalid(&'static str),
    /// The candidate did not fit. No new checkpoint, expiry, reset or restore
    /// decision was published; the caller may retry with reduced coverage.
    #[error("checkpoint budget {limit} bytes insufficient; need at least {minimum} bytes")]
    Budget { limit: u64, minimum: u64 },
    #[error("history decision committed; cleanup pending: {0}")]
    Cleanup(#[source] Box<Error>),
    #[error(
        "workspace directory exchanged; keep both trees intact, finish recovery and inspect bay checkpoint receipts --id {0} before retrying: {1}"
    )]
    Exchanged(String, #[source] Box<Error>),
    #[error("checkpoint expired: {0:?}")]
    Expired(String),
    #[error("checkpoint not found: {0:?}")]
    Missing(String),
}

fn check(valid: bool, message: &'static str) -> Result<()> {
    if !valid {
        return Err(Error::Invalid(message));
    }
    Ok(())
}

fn validate_retain(retain: Option<usize>) -> Result<()> {
    check(retain != Some(0), "retention must be positive or unlimited")
}

fn beginning(
    ws: &Path,
    host: Option<&Path>,
    label: Option<&str>,
    retain: Option<usize>,
    capture: SessionCapture<'_>,
) -> Result<String> {
    validate_retain(retain)?;
    let root = disk::private_dir(ws)?;
    check(
        !ws.join("history").try_exists()?,
        "history already exists; never replace Beginning",
    )?;
    let temp = tempfile::Builder::new()
        .prefix(".seed-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(ws)?;
    let mut store = Store::create(ws, temp.path())?;
    let id = store.append(
        Capture {
            cause: "beginning",
            label,
            host,
            operation: None,
            session: capture,
        },
        retain,
    )?;
    renameat_with(
        CWD,
        temp.path(),
        CWD,
        ws.join("history"),
        RenameFlags::NOREPLACE,
    )?;
    root.sync_all()?;
    Ok(id)
}

/// Seal Beginning for a full copy and independently compare every path of the
/// approved host seed, including Git administration and modification times.
pub fn save_origin_copy(ws: &Path, host: &Path, retain: Option<usize>) -> Result<String> {
    save_origin_copy_with_session(ws, host, retain, SessionCapture::Files)
}

pub fn save_origin_copy_with_session(
    ws: &Path,
    host: &Path,
    retain: Option<usize>,
    capture: SessionCapture<'_>,
) -> Result<String> {
    beginning(ws, Some(host), None, retain, capture)
}

pub fn save(ws: &Path, cause: &str, label: Option<&str>, retain: Option<usize>) -> Result<String> {
    save_with_session(ws, cause, label, retain, None, SessionCapture::Files)
}

/// Reuse a committed event only for the same operation. After writers resume,
/// the next stop must have a fresh operation ID, even for identical bytes.
pub fn save_once(
    ws: &Path,
    cause: &str,
    label: Option<&str>,
    retain: Option<usize>,
    operation: &str,
) -> Result<String> {
    save_with_session(
        ws,
        cause,
        label,
        retain,
        Some(operation),
        SessionCapture::Files,
    )
}

/// Capture the workspace and the caller's session coverage in one decision.
/// Supply an operation only for a replayable event, never as a session ID.
pub fn save_with_session(
    ws: &Path,
    cause: &str,
    label: Option<&str>,
    retain: Option<usize>,
    operation: Option<&str>,
    capture: SessionCapture<'_>,
) -> Result<String> {
    if operation.is_none() && matches!(cause, "origin" | "beginning") {
        return beginning(ws, None, label, retain, capture);
    }
    validate_retain(retain)?;
    let cause = match cause {
        "on_stop" => "stop",
        "explicit_stop" => cause,
        "on_open" => "open",
        "on_handoff" => "handoff",
        "manual" | "stop" | "restore" | "absorb" | "peer-accept" | "apply" | "migrate" | "open"
        | "reattach" | "handoff" | "timer" => cause,
        _ => return Err(Error::Invalid("unknown or reserved checkpoint cause")),
    };
    Store::write(ws)?.append(
        Capture {
            cause,
            label,
            host: None,
            operation,
            session: capture,
        },
        retain,
    )
}

/// For use only after an authorized, nonempty, successful Apply. Requires
/// complete capture authority and writer exclusion on both roots.
pub fn promote_matched(
    ws: &Path,
    host: &Path,
    receipt: &str,
    retain: Option<usize>,
) -> Result<String> {
    promote_matched_with_session(ws, host, receipt, retain, SessionCapture::Files)
}

/// Same Apply authority and full-tree matching requirements as `promote_matched`.
pub fn promote_matched_with_session(
    ws: &Path,
    host: &Path,
    receipt: &str,
    retain: Option<usize>,
    capture: SessionCapture<'_>,
) -> Result<String> {
    validate_retain(retain)?;
    Store::write(ws)?.append(
        Capture {
            cause: "apply-matched",
            label: None,
            host: Some(host),
            operation: Some(receipt),
            session: capture,
        },
        retain,
    )
}

/// The displayed timeline is chronological. The actual eviction order also
/// depends on unpins and promotions, and can change without a new event.
#[derive(serde::Serialize)]
pub struct Retention {
    pub max_storage: Option<u64>,
    rolling_sha256: String,
}

pub fn retention(ws: &Path) -> Result<Retention> {
    let state = Store::read(ws)?.state;
    Ok(Retention {
        max_storage: state.max_storage,
        rolling_sha256: disk::digest(&state.rolling)?,
    })
}

/// Count-based impact of one ordinary save at the current index revision.
/// A byte budget can expire more points once the new objects are known.
#[derive(serde::Serialize)]
pub struct NextSave {
    pub expiring: Vec<String>,
    /// Subset of expiring checkpoint IDs, never native conversation IDs.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub expiring_sessions: BTreeSet<String>,
    pub byte_budget: Option<u64>,
    retention_sha256: String,
}

pub fn next_save(ws: &Path, retain: Option<usize>) -> Result<NextSave> {
    next_save_in(Store::read(ws)?, retain, None)
}

/// Only explicit host reviews request private labels. Keep the review digest
/// identical to the compact estimate used during adoption and recovery.
pub fn next_save_review(
    ws: &Path,
    retain: Option<usize>,
) -> Result<(NextSave, BTreeMap<String, Expiry>)> {
    validate_retain(retain)?;
    let mut details = BTreeMap::new();
    let impact = next_save_in(Store::read(ws)?, retain, Some(&mut details))?;
    Ok((impact, details))
}

/// Estimate count losses without waiting for publication or repairing history.
pub fn try_next_save(ws: &Path, retain: Option<usize>) -> Result<NextSave> {
    validate_retain(retain)?;
    next_save_in(Store::try_settled(ws)?, retain, None)
}

fn next_save_in(
    mut store: Store,
    retain: Option<usize>,
    details: Option<&mut BTreeMap<String, Expiry>>,
) -> Result<NextSave> {
    let state = &store.state;
    // A budget can reach beyond the oldest point. Bind the entire eligible
    // queue and its exemptions, not just the count-based expiry estimate.
    let retention_sha256 = disk::digest(&(&state.protected, &state.pins, &state.rolling))?;
    let keep = retain.unwrap_or(usize::MAX).saturating_sub(1);
    let count = state.rolling.len().saturating_sub(keep);
    let expiring_sessions = store.expiring_sessions(count, details)?;
    store.state.rolling.truncate(count);
    Ok(NextSave {
        expiring: store.state.rolling,
        expiring_sessions,
        byte_budget: store.state.max_storage,
        retention_sha256,
    })
}

/// Committed index only. Not evidence that the saved objects still verify.
pub struct IndexSummary {
    pub index_sha256: String,
    pub latest: String,
    /// Older events have no coverage bit. Never guess from an operation ID.
    pub latest_session: Option<bool>,
    pub protected: String,
    pub retained: usize,
    pub interrupted: bool,
}

/// Never wait for a running capture or perform recovery on behalf of a viewer.
pub fn index_summary(ws: &Path) -> Result<IndexSummary> {
    Store::summary(ws)
}

/// Newest first. Reads the committed index and sealed manifests, not file data.
pub fn list(ws: &Path) -> Result<Vec<Point>> {
    Store::read(ws)?.points(&mut |_, _| Ok(()))
}

/// Read just the newest retained manifest, not necessarily the protected one.
/// Never reconcile, sweep or fall back to an older row on error.
pub fn latest_point(ws: &Path) -> Result<Point> {
    Store::latest_point(ws)
}

/// Inspect a single locked history revision, including restore preimages.
pub fn verified_points(ws: &Path) -> Result<Vec<Point>> {
    let store = Store::read(ws)?;
    store.verify_receipts()?;
    store.verified_points()
}

/// Return the exact committed index digest under the same read lease as
/// file and receipt verification. Callers must still fence workspace writes.
pub fn verified_index(ws: &Path) -> Result<String> {
    Store::verified_index(ws)
}

/// Verify without materializing a second copy of the timeline for count-only callers.
pub fn verify_all(ws: &Path) -> Result<usize> {
    Store::read(ws)?.verify_retained()
}

pub fn verify(ws: &Path, id: &str) -> Result<()> {
    Store::read(ws)?.verified(id)?;
    Ok(())
}

/// Read a single independent file from the saved workspace, never from the
/// paired host component or a path resolved against the running checkout.
pub fn saved_file(ws: &Path, id: &str, path: &str, limit: usize) -> Result<Vec<u8>> {
    let store = Store::read(ws)?;
    let snapshot = store.checked_manifest(id)?;
    snapshot
        .workspace_tree()?
        .read_file(&store.objects, path, limit)
}

/// Inspect immutable checkpoint data without resolving any saved path on disk.
/// A prior selection binds even the reusable `origin` alias to its manifest.
pub struct SavedView {
    tree: Tree,
    objects: PathBuf,
}

pub fn browse(ws: &Path, id: &str, host: bool, expected: Option<&str>) -> Result<SavedView> {
    let store = Store::read(ws)?;
    let digest = store.manifest_digest(id)?;
    check(
        expected.is_none_or(|value| value == digest),
        "checkpoint changed; reload History",
    )?;
    let manifest = store.verified(id)?;
    let tree = if host {
        manifest
            .host
            .ok_or(Error::Invalid("checkpoint has no saved host component"))?
    } else {
        manifest.into_workspace()?
    };
    Ok(SavedView {
        tree,
        objects: store.objects,
    })
}

impl SavedView {
    /// Returns the number of omitted entries. No file contents or link targets.
    pub fn inventory(&self, out: &mut dyn std::io::Write, limit: usize) -> Result<usize> {
        self.tree.write_inventory(out, limit)
    }

    /// Read one bounded, independent text file. Reverify object bytes on read:
    /// the point may already have expired since inventory was inspected.
    pub fn text(&self, path: &str) -> Result<String> {
        let bytes = self.tree.read_file(&self.objects, path, 64 << 10)?;
        check(!bytes.contains(&0), "saved text contains NUL")?;
        String::from_utf8(bytes).map_err(|_| Error::Invalid("saved file is not UTF-8"))
    }
}

pub fn verify_protected(ws: &Path) -> Result<()> {
    let store = Store::read(ws)?;
    store.verified(&store.state.protected)?;
    Ok(())
}

/// The content digest deliberately excludes directory identity for portable
/// copies. Enrollment also needs the identity of the reviewed host root.
#[derive(serde::Serialize, PartialEq, Eq)]
pub struct SeedReview {
    root: tree::Identity,
    pub digest: String,
    pub files: usize,
    pub bytes: u64,
}

pub type SeedVisitor<'review> = dyn FnMut(&str) + 'review;

pub fn review_seed(
    path: &Path,
    inventory: Option<&mut dyn std::io::Write>,
    inspect: &mut SeedVisitor<'_>,
) -> Result<SeedReview> {
    let seed = Tree::scan(path, None)?;
    seed.paths().for_each(inspect);
    if let Some(out) = inventory {
        seed.write_inventory(out, usize::MAX)?;
    }
    Ok(SeedReview {
        root: seed.root,
        digest: seed.digest()?,
        files: seed.file_count(),
        bytes: seed.bytes()?,
    })
}

impl SeedReview {
    /// Check the sealed host component of a Draft, or the original in Live
    /// mode. Capture already requires both components of a copy to agree.
    pub fn verify_beginning(&self, ws: &Path) -> Result<()> {
        let store = Store::read(ws)?;
        let origin = store.verified("origin")?;
        let source = origin.host.as_ref().unwrap_or(origin.workspace_tree()?);
        check(
            store.state.protected == "origin"
                && self.root == source.root
                && self.digest == source.digest()?,
            "source changed during enrollment; review again",
        )
    }
}

/// Approval fingerprint of a quiescent tree, without saving any objects.
pub fn fingerprint(path: &Path) -> Result<String> {
    Tree::scan(path, None)?.digest()
}

/// Include Git administration, ignored files, links, directory modes and empty
/// directories. Times are reviewed individually but need not match after Apply.
pub fn matching_roots(draft: &Path, host: &Path) -> Result<(String, String)> {
    let copy = Tree::scan(draft, None)?;
    let original = Tree::scan(host, None)?;
    check(
        copy.same_files(&original),
        "Draft and original differ, including modes or Git metadata; reconcile before switching to Live",
    )?;
    Ok((copy.digest()?, original.digest()?))
}

pub fn verify_seed(ws: &Path, host: &Path) -> Result<()> {
    let store = Store::read(ws)?;
    store.check_host(host)?;
    let origin = store.verified("origin")?;
    check(
        Tree::scan(host, None)?.digest()? == origin.workspace_tree()?.digest()?,
        "copy differs from approved host seed",
    )
}

/// Extract the Draft component without touching the live project. The caller's
/// extraction directory stays private even if the project root was mode 0755.
/// Return the sealed manifest digest so callers can distinguish reused `origin` IDs.
pub fn materialize(ws: &Path, id: &str, dest: &Path) -> Result<String> {
    let store = extraction_store(ws, dest)?;
    store
        .verified(id)?
        .workspace_tree()?
        .extract(&store.objects, dest, true)?;
    Ok(store.manifest_digest(id)?.to_owned())
}

/// Verified selection, not a plaintext staging directory. Keep the workspace
/// stopped and locked through review or extraction.
pub struct TrialSelection<'a> {
    ws: &'a Path,
    objects: PathBuf,
    tree: Tree,
}

pub struct TrialEntry<'a> {
    pub path: &'a str,
    pub mode: u32,
    /// File length and SHA-256, or None for directories.
    pub file: Option<(u64, &'a str)>,
}

pub fn trial_selection<'a>(
    ws: &'a Path,
    id: &str,
    paths: &[String],
    limit: u64,
) -> Result<TrialSelection<'a>> {
    let store = Store::read(ws)?;
    let mut tree = store.verified(id)?.into_workspace()?;
    tree.trial_inputs(paths, limit)?;
    Ok(TrialSelection {
        ws,
        objects: store.objects,
        tree,
    })
}

impl TrialSelection<'_> {
    pub fn entries(&self) -> impl Iterator<Item = TrialEntry<'_>> {
        self.tree.trial_entries()
    }

    pub fn extract(self, dest: &Path) -> Result<()> {
        check_destination(self.ws, dest)?;
        self.tree.extract(&self.objects, dest, true)?;
        Ok(())
    }
}

pub fn materialize_host(ws: &Path, id: &str, dest: &Path) -> Result<()> {
    let store = extraction_store(ws, dest)?;
    store
        .verified(id)?
        .host
        .ok_or(Error::Invalid("checkpoint has no host component"))?
        .extract(&store.objects, dest, true)?;
    Ok(())
}

/// A retired receipt can supply files for review, never an in-place Undo.
pub fn materialize_receipt(ws: &Path, id: &str, dest: &Path) -> Result<()> {
    let store = extraction_store(ws, dest)?;
    let receipt = store
        .state
        .receipts
        .iter()
        .find(|r| r.id == id)
        .ok_or(Error::Invalid("unknown restore receipt"))?;
    let tree = store.undo_tree(receipt)?;
    tree.verify(&store.objects)?;
    tree.extract(&store.objects, dest, true)?;
    Ok(())
}

fn extraction_store(ws: &Path, dest: &Path) -> Result<Store> {
    let store = Store::read(ws)?;
    check_destination(ws, dest)?;
    Ok(store)
}

fn check_destination(ws: &Path, dest: &Path) -> Result<()> {
    disk::private_dir(dest)?;
    check(
        dest.canonicalize()? == dest,
        "review destination must be canonical",
    )?;
    check(
        !dest.starts_with(ws) && !ws.starts_with(dest),
        "review destination overlaps workspace",
    )
}

/// Returns the exact rolling IDs that will expire (or did expire).
pub fn pin(
    ws: &Path,
    id: &str,
    pinned: bool,
    dry_run: bool,
    retain: Option<usize>,
) -> Result<Vec<String>> {
    validate_retain(retain)?;
    let mut store = if dry_run {
        Store::read(ws)?
    } else {
        Store::write(ws)?
    };
    store.verified(id)?;
    if store.state.pins.contains(id) == pinned {
        return Ok(Vec::new());
    }
    if pinned {
        store.state.pins.insert(id.to_owned());
        store.state.rolling.retain(|other| other != id);
    } else {
        store.state.pins.remove(id);
        if store.state.protected != id {
            store.state.rolling.push(id.to_owned());
        }
    }
    let expired = store.expire(retain);
    if !dry_run {
        store.publish(!expired.is_empty())?;
    }
    Ok(expired)
}

#[derive(serde::Serialize)]
pub struct CaptureReview {
    history: String,
    project: Option<String>,
    host: Option<String>,
    project_root: Option<tree::Identity>,
    host_root: Option<tree::Identity>,
}

impl CaptureReview {
    // Portable tree hashes deliberately omit device and inode. A local
    // approval must also bind each selected directory, even for equal copies.
    fn new(store: &Store, project: Option<&Tree>, host: Option<&Tree>) -> Result<Self> {
        Ok(Self {
            history: disk::digest(&store.state)?,
            project: project.map(Tree::digest).transpose()?,
            host: host.map(Tree::digest).transpose()?,
            project_root: project.map(|t| t.root),
            host_root: host.map(|t| t.root),
        })
    }

    fn check_directories(&self, ws: &Path, host: Option<&Path>) -> Result<()> {
        let identity = |path: &Path| -> Result<tree::Identity> {
            let meta = path.symlink_metadata()?;
            check(meta.is_dir(), "checkpoint root is not a directory")?;
            Ok(tree::Identity::of(&meta))
        };
        if let Some(expected) = self.project_root {
            check(
                identity(&original::project(ws)?)? == expected,
                "workspace root changed since capture review",
            )?;
        }
        check(
            host.map(identity).transpose()? == self.host_root,
            "host root changed since capture review",
        )
    }

    fn matches_roots(&self, project: Option<&Tree>, host: Option<&Tree>) -> bool {
        self.project_root == project.map(|t| t.root) && self.host_root == host.map(|t| t.root)
    }
}

fn reset_allowed(store: &Store, host: Option<&Path>) -> Result<()> {
    check(
        store.state.pins.is_empty(),
        "unpin all pinned checkpoints before reset",
    )?;
    let protected = store.verified(&store.state.protected)?;
    check(
        protected.host.is_none() || host.is_some(),
        "reset requires paired host capture authority",
    )?;
    if let Some(host) = host {
        store.check_host(host)?;
    }
    Ok(())
}

/// Bind replacement of history to both current trees and the entire retention decision.
pub fn review_reset(ws: &Path, host: Option<&Path>) -> Result<CaptureReview> {
    let store = Store::read(ws)?;
    reset_allowed(&store, host)?;
    review_capture(ws, &store, host)
}

fn review_capture(ws: &Path, store: &Store, host: Option<&Path>) -> Result<CaptureReview> {
    let mut review = CaptureReview::new(
        store,
        Some(&Tree::scan(&original::project(ws)?, None)?),
        None,
    )?;
    if let Some(path) = host {
        let tree = Tree::scan(path, None)?;
        review.host = Some(tree.digest()?);
        review.host_root = Some(tree.root);
    }
    Ok(review)
}

/// Bind a manual workspace or paired save to the reviewed trees and history.
/// The caller separately reviews the selected application state.
pub fn review_session(ws: &Path, host: Option<&Path>) -> Result<CaptureReview> {
    let store = Store::read(ws)?;
    if let Some(host) = host {
        store.check_host(host)?;
    }
    review_capture(ws, &store, host)
}

pub fn review_host(ws: &Path, host: &Path, paired: bool) -> Result<CaptureReview> {
    let store = Store::read(ws)?;
    store.check_host(host)?;
    if paired {
        return review_capture(ws, &store, Some(host));
    }
    CaptureReview::new(&store, None, Some(&Tree::scan(host, None)?))
}

/// The caller holds both writer locks. Divergence is allowed; this never
/// promotes protection or modifies the exchange baseline.
pub fn save_host(
    ws: &Path,
    host: &Path,
    review: &CaptureReview,
    operation: &str,
    label: Option<&str>,
    retain: Option<usize>,
) -> Result<String> {
    save_host_with_session(
        ws,
        host,
        review,
        operation,
        label,
        retain,
        SessionCapture::Files,
    )
}

/// Host-only reviews cannot authorize any conversation coverage.
pub fn save_host_with_session(
    ws: &Path,
    host: &Path,
    review: &CaptureReview,
    operation: &str,
    label: Option<&str>,
    retain: Option<usize>,
    capture: SessionCapture<'_>,
) -> Result<String> {
    save_reviewed_with_session(ws, Some(host), review, operation, label, retain, capture)
}

/// The caller must stop all writers and supply an authenticated encrypted
/// envelope. No plaintext or keys are accepted as separate history metadata.
pub fn save_session(
    ws: &Path,
    host: Option<&Path>,
    review: &CaptureReview,
    operation: &str,
    label: Option<&str>,
    retain: Option<usize>,
    ciphertext: &[u8],
) -> Result<String> {
    save_reviewed_with_session(
        ws,
        host,
        review,
        operation,
        label,
        retain,
        SessionCapture::Encrypted(ciphertext),
    )
}

pub fn save_reviewed_with_session(
    ws: &Path,
    host: Option<&Path>,
    review: &CaptureReview,
    operation: &str,
    label: Option<&str>,
    retain: Option<usize>,
    capture: SessionCapture<'_>,
) -> Result<String> {
    check(
        host.is_some() == review.host.is_some()
            && (review.project.is_some() || matches!(capture, SessionCapture::Files)),
        "session requires a reviewed workspace or paired capture",
    )?;
    validate_retain(retain)?;
    let mut store = Store::write(ws)?;
    check(
        disk::digest(&store.state)? == review.history,
        "history changed since capture review",
    )?;
    store.append_checked(
        Capture {
            cause: "manual",
            label,
            host,
            operation: Some(operation),
            session: capture,
        },
        retain,
        Some(review),
    )
}

/// Allocation samples cover history only, not filesystem free space.
/// Missing measurements never turn a committed Reset into a retry.
#[derive(Debug)]
pub struct ResetResult {
    pub history_id: String,
    pub receipts: usize,
    pub allocated_before: Option<u64>,
    pub allocated_after: Option<u64>,
}

impl ResetResult {
    pub fn allocation_change(&self) -> Option<i128> {
        Some(i128::from(self.allocated_after?) - i128::from(self.allocated_before?))
    }
}

pub fn reset(ws: &Path, host: Option<&Path>, review: &CaptureReview) -> Result<ResetResult> {
    reset_with_capture(ws, host, review, SessionCapture::Files)
}

pub fn reset_with_capture(
    ws: &Path,
    host: Option<&Path>,
    review: &CaptureReview,
    capture: SessionCapture<'_>,
) -> Result<ResetResult> {
    replace_history(ws, host, review, None, capture)
}

pub fn reset_with_session(
    ws: &Path,
    host: Option<&Path>,
    review: &CaptureReview,
    operation: &str,
    ciphertext: &[u8],
) -> Result<ResetResult> {
    replace_history(
        ws,
        host,
        review,
        Some(operation),
        SessionCapture::Encrypted(ciphertext),
    )
}

fn replace_history(
    ws: &Path,
    host: Option<&Path>,
    review: &CaptureReview,
    operation: Option<&str>,
    capture: SessionCapture<'_>,
) -> Result<ResetResult> {
    let mut store = Store::write(ws)?;
    reset_allowed(&store, host)?;
    check(
        disk::digest(&store.state)? == review.history,
        "history changed since reset review",
    )?;
    let allocated_before = store.allocated_bytes().ok();
    store.new_history();
    store.append_checked(
        Capture {
            cause: "reset",
            label: None,
            host,
            operation,
            session: capture,
        },
        None,
        Some(review),
    )?;
    Ok(ResetResult {
        allocated_before,
        allocated_after: store.allocated_bytes().ok(),
        receipts: store.state.receipts.len(),
        history_id: store.state.history_id,
    })
}
