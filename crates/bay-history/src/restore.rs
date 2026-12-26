use crate::original;
use crate::store::{RestorePoint, Store, timestamp};
use crate::tree::{Identity, Tree};
use crate::{Error, Result, SessionCapture, check, disk, validate_retain};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use uuid::Uuid;

#[derive(Debug, Default, Serialize)]
pub struct Preview {
    pub history_id: String,
    pub before_sha256: String,
    pub after_sha256: String,
    pub manifest_sha256: String,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub modified: Vec<String>,
    pub logical_bytes: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub id: String,
    pub source: String,
    pub history_id: String,
    pub created_at: u64,
    pub before_sha256: String,
    pub after_sha256: String,
    pub(crate) undo: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pending {
    receipt: Receipt,
    before: Identity,
    after: Identity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint: Option<RestorePoint>,
}

#[derive(Clone, Copy)]
pub enum BeforeRestore<'a> {
    Skip,
    Save {
        retain: Option<usize>,
    },
    /// Stage the session with the preimage. Publish both only if the
    /// exchange is committed, including when reconciling after interruption.
    SaveWithSession {
        retain: Option<usize>,
        capture: SessionCapture<'a>,
    },
}

pub fn receipts(ws: &Path) -> Result<Vec<Receipt>> {
    let mut all = Store::read(ws)?.state.receipts;
    all.reverse();
    Ok(all)
}

/// Reconcile before admitting writers. Never restore a checkpoint implicitly:
/// the single exchange either happened or it did not. A third image blocks use.
pub fn reconcile(ws: &Path) -> Result<()> {
    Store::write(ws)?;
    Ok(())
}

pub fn preview(ws: &Path, id: &str) -> Result<Preview> {
    let store = Store::read(ws)?;
    let source = store.verified(id)?.into_workspace()?;
    let current = Tree::scan(&original::project(ws)?, None)?;
    let mut changes = current.changes(&source);
    changes.before_sha256 = current.digest()?;
    changes.after_sha256 = source.digest()?;
    changes.manifest_sha256 = store.manifest_digest(id)?.to_owned();
    changes.history_id = store.state.history_id;
    changes.logical_bytes = source.bytes()?;
    Ok(changes)
}

/// Compare saved trees only. None selects the host and Draft in one point.
pub fn saved_diff(ws: &Path, from: &str, to: Option<&str>, host: bool) -> Result<Preview> {
    let store = Store::read(ws)?;
    let left = store.verified(from)?;
    let right = to.map(|id| store.verified(id)).transpose()?;
    let missing = || Error::Invalid("checkpoint has no saved host component");
    let before = if host || to.is_none() {
        left.host.as_ref().ok_or_else(missing)?
    } else {
        left.workspace_tree()?
    };
    let after = match &right {
        Some(point) if host => point.host.as_ref().ok_or_else(missing)?,
        Some(point) => point.workspace_tree()?,
        None => left.workspace_tree()?,
    };
    saved_changes(store, to.unwrap_or(from), before, after)
}

#[derive(Serialize)]
pub struct ParentDiff {
    pub parent: String,
    pub checkpoint: String,
    #[serde(flatten)]
    pub changes: Preview,
}

/// Never substitute a nearby retained row for an expired or host-only parent.
pub fn parent_diff(ws: &Path, id: &str) -> Result<ParentDiff> {
    let store = Store::read(ws)?;
    let selected = store.verified(id)?;
    let after = selected.workspace_tree()?;
    let prior = selected
        .parent
        .as_deref()
        .ok_or(Error::Invalid("Beginning has no parent"))?;
    let parent = store.verified(prior)?;
    let before = parent
        .tree
        .as_ref()
        .ok_or(Error::Invalid("parent has no saved workspace"))?;
    let changes = saved_changes(store, id, before, after)?;
    Ok(ParentDiff {
        parent: parent.id,
        checkpoint: selected.id,
        changes,
    })
}

fn saved_changes(store: Store, id: &str, before: &Tree, after: &Tree) -> Result<Preview> {
    let mut changes = before.changes(after);
    changes.before_sha256 = before.digest()?;
    changes.after_sha256 = after.digest()?;
    changes.manifest_sha256 = store.manifest_digest(id)?.to_owned();
    changes.history_id = store.state.history_id;
    changes.logical_bytes = after.bytes()?;
    Ok(changes)
}

/// Undo images are recovery records, not rolling saves. They never force out a
/// named checkpoint, regardless of the caller's configured rolling limit.
pub fn restore(ws: &Path, id: &str, dry_run: bool, retain: Option<usize>) -> Result<()> {
    validate_retain(retain)?;
    if dry_run {
        preview(ws, id)?;
        return Ok(());
    }
    let mut store = Store::write(ws)?;
    let source = store.verified(id)?.into_workspace()?;
    store.replace(id, &source, None, BeforeRestore::Skip)
}

/// The caller must also bind its approval to the reviewed checkpoint and
/// history ID. The live Draft is compared again while exclusively fenced.
pub fn restore_reviewed(
    ws: &Path,
    id: &str,
    plan: &Preview,
    policy: BeforeRestore<'_>,
) -> Result<()> {
    let mut store = Store::write(ws)?;
    let source = store.verified(id)?.into_workspace()?;
    check(
        store.manifest_digest(id)? == plan.manifest_sha256
            && store.state.history_id == plan.history_id
            && source.digest()? == plan.after_sha256,
        "restore source changed since review",
    )?;
    store.replace(id, &source, Some(&plan.before_sha256), policy)
}

/// A partial restore still stages an atomic whole-tree exchange. Bind both
/// complete digests so unrelated edits after preview also invalidate approval.
pub fn selected_restore(
    ws: &Path,
    id: &str,
    scope: &str,
    approved: Option<(&Preview, BeforeRestore<'_>)>,
) -> Result<Preview> {
    let mut store = if approved.is_some() {
        Store::write(ws)?
    } else {
        Store::read(ws)?
    };
    let saved = store.verified(id)?.into_workspace()?;
    let mut current = Tree::scan(&original::project(ws)?, None)?;
    if approved.is_some() {
        // Unselected entries come from the fresh Undo capture in prepare.
        current.deduplication = store.deployment()?.1.deduplication;
    }
    let before = current.digest()?;
    let mut plan = current.select(saved, scope)?;
    plan.before_sha256 = before;
    plan.after_sha256 = current.digest()?;
    plan.manifest_sha256 = store.manifest_digest(id)?.to_owned();
    plan.history_id = store.state.history_id.clone();
    plan.logical_bytes = current.bytes()?;
    if let Some((expected, policy)) = approved {
        check(
            plan.before_sha256 == expected.before_sha256
                && plan.after_sha256 == expected.after_sha256
                && plan.manifest_sha256 == expected.manifest_sha256
                && plan.history_id == expected.history_id,
            "selection changed since review",
        )?;
        store.replace(
            &format!("selected:{id}:{scope}"),
            &current,
            Some(&plan.before_sha256),
            policy,
        )?;
    }
    Ok(plan)
}

/// A single addition, not a replacement. The caller holds the original and
/// workspace locks and rechecks the grant after the expensive staging work.
pub struct Addition<'a> {
    pub path: &'a str,
    pub bytes: &'a [u8],
    pub before: &'a crate::SeedReview,
    pub source: &'a str,
}

pub trait Authorize<E>: FnOnce() -> Result<(), E> {}
impl<F, E> Authorize<E> for F where F: FnOnce() -> Result<(), E> {}

pub fn add_file<E>(ws: &Path, addition: Addition<'_>, authorize: impl Authorize<E>) -> Result<(), E>
where
    E: From<Error>,
{
    commit_file(ws, addition, None, authorize)
}

/// The parent is a stopped private Draft. Only a reviewed Trial result
/// may replace a shared input or preserve an executable bit.
pub fn import_file<E>(
    ws: &Path,
    addition: Addition<'_>,
    mode: u32,
    authorize: impl Authorize<E>,
) -> Result<(), E>
where
    E: From<Error>,
{
    check(
        original::project(ws)? == ws.join("project"),
        "Trial import requires a Draft",
    )?;
    commit_file(ws, addition, Some(mode), authorize)
}

fn commit_file<E>(
    ws: &Path,
    addition: Addition<'_>,
    trial_mode: Option<u32>,
    authorize: impl Authorize<E>,
) -> Result<(), E>
where
    E: From<Error>,
{
    let mut store = Store::write(ws)?;
    let deployment = store.deployment()?;
    store.begin_capture()?;
    let dest = store.destination(deployment.1);
    let mut tree = Tree::scan(&original::project(ws)?, Some(dest))?;
    check(
        tree.root == addition.before.root && tree.digest()? == addition.before.digest,
        "destination changed since review",
    )?;
    // Keep every on-disk copy under capture recovery, even if the operator
    // process is killed before the directory exchange.
    if let Some(mode) = trial_mode {
        tree.accept_file(dest, addition.path, addition.bytes, mode)?;
    } else {
        tree.add_private_file(dest, addition.path, addition.bytes)?;
    }
    check(
        store.prepare(
            deployment,
            addition.source,
            &tree,
            Some(&addition.before.digest),
            BeforeRestore::Skip,
        )?,
        "addition did not change the tree",
    )?;
    let staged = Tree::scan(&store.dir.join("restore-stage"), None)?;
    check(
        staged.digest()? == tree.digest()?,
        "staged tree changed before addition",
    )?;
    let (project, _replacement) = store.exchange_target(&tree)?;
    if let Err(err) = authorize() {
        store.recover_pending()?;
        store.collect()?;
        store.finish_capture()?;
        return Err(err);
    }
    store.publish_exchange(&project)?;
    Ok(())
}

fn undo_source<'a>(store: &'a Store, receipt: &str) -> Result<(&'a Receipt, Tree)> {
    let prior = store
        .state
        .receipts
        .iter()
        .find(|r| r.id == receipt)
        .ok_or(Error::Invalid("unknown restore receipt"))?;
    check(
        prior.history_id == store.state.history_id,
        "receipt belongs to a retired history",
    )?;
    let target = store.undo_tree(prior)?;
    target.verify(&store.objects)?;
    Ok((prior, target))
}

/// Show the complete reversal without publishing a new restore receipt.
pub fn preview_undo(ws: &Path, receipt: &str) -> Result<Preview> {
    let store = Store::read(ws)?;
    let (prior, target) = undo_source(&store, receipt)?;
    let current = Tree::scan(&original::project(ws)?, None)?;
    check(
        current.digest()? == prior.after_sha256,
        "workspace changed since restore; refusing undo",
    )?;
    let mut changes = current.changes(&target);
    changes.history_id = prior.history_id.clone();
    changes.before_sha256 = prior.after_sha256.clone();
    changes.after_sha256 = prior.before_sha256.clone();
    changes.manifest_sha256 = prior.undo.clone();
    changes.logical_bytes = target.bytes()?;
    Ok(changes)
}

pub fn undo_restore(ws: &Path, receipt: &str, policy: BeforeRestore<'_>) -> Result<()> {
    let mut store = Store::write(ws)?;
    let (prior, target) = undo_source(&store, receipt)?;
    let expected = prior.after_sha256.clone();
    store.replace(&format!("undo:{receipt}"), &target, Some(&expected), policy)
}

impl Store {
    // Receipts outlive rolling points and even a history reset. Check the
    // stored preimages without requiring that Undo is currently applicable.
    pub fn verify_receipts(&self) -> Result<()> {
        for receipt in &self.state.receipts {
            self.undo_tree(receipt)?.verify(&self.objects)?;
        }
        Ok(())
    }

    pub fn undo_tree(&self, receipt: &Receipt) -> Result<Tree> {
        let tree: Tree = disk::unseal(&self.manifests, &receipt.undo)?;
        check(
            self.supports_layout(&tree) && tree.digest()? == receipt.before_sha256,
            "restore preimage checksum mismatch",
        )?;
        Ok(tree)
    }

    fn prepare(
        &mut self,
        (provenance, encoding): (Option<crate::Provenance>, crate::object::Encoding),
        source: &str,
        target: &Tree,
        expected: Option<&str>,
        policy: BeforeRestore<'_>,
    ) -> Result<bool> {
        let project = original::project(&self.ws)?;
        check(
            disk::mount(&project)? == disk::mount(&self.dir)?,
            "restore requires same-mount atomic exchange",
        )?;
        let current = Tree::scan(&project, Some(self.destination(encoding)))?;
        let before_sha256 = current.digest()?;
        check(
            expected.is_none_or(|digest| digest == before_sha256),
            "workspace changed since review or restore",
        )?;
        let after_sha256 = target.digest()?;
        check(
            project == self.ws.join("project") || target.root_mode() == 0o700,
            "Live restore requires a private root",
        )?;
        if before_sha256 == after_sha256 {
            // A partial selection can match logically while none of the
            // newly staged objects are referenced in the active layout.
            self.collect()?;
            self.finish_capture()?;
            return Ok(false);
        }
        // A receipt can be the first use of whole-file storage even if
        // BeforeRestore::Skip means no new checkpoint is published.
        self.fence_layout(&current);
        let receipt = Receipt {
            id: Uuid::new_v4().to_string(),
            source: source.to_owned(),
            history_id: self.state.history_id.clone(),
            created_at: timestamp()?,
            before_sha256,
            after_sha256,
            undo: disk::seal(&self.manifests, &current)?,
        };
        self.undo_tree(&receipt)?.verify(&self.objects)?;
        let stage = self.dir.join("restore-stage");
        disk::mkdir(&stage)?;
        let after = target.extract(&self.objects, &stage, false)?;
        let before = current.root;
        let checkpoint = match policy {
            BeforeRestore::Skip => None,
            BeforeRestore::Save { retain } => Some(self.stage_restore(
                provenance,
                current,
                &receipt.before_sha256,
                retain,
                SessionCapture::Files,
            )?),
            BeforeRestore::SaveWithSession { retain, capture } => Some(self.stage_restore(
                provenance,
                current,
                &receipt.before_sha256,
                retain,
                capture,
            )?),
        };
        self.state.pending = Some(Pending {
            receipt,
            before,
            after,
            checkpoint,
        });
        disk::commit(&self.dir, &self.state)?;
        Ok(true)
    }

    fn exchange_target(&self, target: &Tree) -> Result<(std::path::PathBuf, fs::File)> {
        use rustix::fs::{FlockOperation, flock};
        let pending = self
            .state
            .pending
            .as_ref()
            .ok_or(Error::Invalid("missing restore decision"))?;
        // The old directory lock follows its inode into restore-stage.
        // Hold its successor across the exchange and receipt publication.
        // A Draft's project can be 0755 inside its private workspace. Extraction
        // has already restored its mode. Live roots must remain private.
        let replacement =
            disk::directory_with_mode(&self.dir.join("restore-stage"), target.root_mode())?;
        flock(&replacement, FlockOperation::NonBlockingLockExclusive)?;
        check(
            Identity::of(&replacement.metadata()?) == pending.after,
            "replacement directory changed",
        )?;
        let project = original::project(&self.ws)?;
        if project != self.ws.join("project") {
            check(
                Tree::scan(&project, None)?.digest()? == pending.receipt.before_sha256,
                "original changed during restore",
            )?;
        }
        Ok((project, replacement))
    }

    fn swap(&self, project: &Path) -> Result<()> {
        renameat_with(
            CWD,
            project,
            CWD,
            self.dir.join("restore-stage"),
            RenameFlags::EXCHANGE,
        )?;
        Ok(())
    }

    fn publish_exchange(&mut self, project: &Path) -> Result<()> {
        self.swap(project)?;
        self.finish_exchange(project)
            .map_err(|err| Error::Exchanged(self.state.workspace.clone(), Box::new(err)))
    }

    fn replace(
        &mut self,
        source: &str,
        target: &Tree,
        expected: Option<&str>,
        policy: BeforeRestore<'_>,
    ) -> Result<()> {
        let deployment = self.deployment()?;
        // A reviewed no-op (including a partial selection) needs no Undo.
        // Legacy unreviewed callers may also be crossing layouts. Compare
        // before even reserving a capture marker in those cases.
        let needs_comparison = match expected {
            Some(before) => before == target.digest()?,
            None => target.deduplication != deployment.1.deduplication,
        };
        if needs_comparison {
            let project = original::project(&self.ws)?;
            let digest = Tree::scan(&project, None)?.digest()?;
            check(
                expected.is_none_or(|before| before == digest),
                "workspace changed since review or restore",
            )?;
            if digest == target.digest()? {
                return Ok(());
            }
        }
        self.begin_capture()?;
        if self.prepare(deployment, source, target, expected, policy)? {
            let (project, _replacement) = self.exchange_target(target)?;
            self.publish_exchange(&project)?;
        }
        Ok(())
    }

    fn finish_exchange(&mut self, project: &Path) -> Result<()> {
        original::sync_parent(project)?;
        disk::private_dir(&self.dir)?.sync_all()?;
        self.recover_pending()?;
        if self.state.collect {
            self.collect().map_err(|e| Error::Cleanup(Box::new(e)))?;
        }
        self.finish_capture()
    }

    pub fn recover_pending(&mut self) -> Result<()> {
        let stage = self.dir.join("restore-stage");
        if let Some(pending) = self.state.pending.take() {
            self.undo_tree(&pending.receipt)?.verify(&self.objects)?;
            let project = original::recovering(&self.ws, pending.before, pending.after)?;
            let live = Tree::scan(&project, None)?;
            let other = Tree::scan(&stage, None)?;
            let before = &pending.receipt.before_sha256;
            let after = &pending.receipt.after_sha256;
            let applied = live.root == pending.after
                && other.root == pending.before
                && live.digest()? == *after
                && other.digest()? == *before;
            let untouched = live.root == pending.before
                && other.root == pending.after
                && live.digest()? == *before
                && other.digest()? == *after;
            check(
                applied || untouched,
                "restore conflict: neither exact preimage nor postimage; preserve both roots",
            )?;
            // A previous controller may have lost power before either fsync.
            original::sync_parent(&project)?;
            disk::private_dir(&self.dir)?.sync_all()?;
            if applied {
                if let Some(point) = pending.checkpoint {
                    self.commit_restore(point, before)?;
                }
                original::commit(&self.ws, &project, live.root)?;
                self.state.receipts.push(pending.receipt);
            }
            disk::commit(&self.dir, &self.state)?;
        }
        // Only a privately staged copy or a durably receipted preimage remains.
        if stage.try_exists()? {
            let mount = disk::mount(&self.dir)?;
            let mut dirs = vec![stage.clone()];
            while let Some(path) = dirs.pop() {
                check(
                    path.symlink_metadata()?.is_dir() && disk::mount(&path)? == mount,
                    "unsafe restore stage directory",
                )?;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
                for entry in fs::read_dir(path)? {
                    let entry = entry?;
                    if entry.file_type()?.is_dir() {
                        dirs.push(entry.path());
                    }
                }
            }
            fs::remove_dir_all(&stage)?;
            disk::private_dir(&self.dir)?.sync_all()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn interrupted(exchange: bool) -> Result<(tempfile::TempDir, PathBuf)> {
        let tmp = tempfile::tempdir()?;
        let ws = tmp.path().join(Uuid::new_v4().to_string());
        disk::mkdir(&ws)?;
        disk::mkdir(&ws.join("project"))?;
        let path = ws.join("project/item");
        fs::write(&path, "beginning")?;
        crate::save(&ws, "origin", None, None)?;
        let selected = crate::save(&ws, "manual", Some("selected"), Some(1))?;
        fs::write(&path, "later")?;
        let mut store = Store::write(&ws)?;
        let source = store.verified(&selected)?;
        store.begin_capture()?;
        assert!(store.prepare(
            store.deployment()?,
            &selected,
            source.workspace_tree()?,
            None,
            BeforeRestore::SaveWithSession {
                retain: Some(1),
                capture: SessionCapture::Encrypted(b"preimage"),
            }
        )?);
        if exchange {
            let (path, _lock) = store.exchange_target(source.workspace_tree()?)?;
            store.swap(&path)?;
        }
        Ok((tmp, ws))
    }

    #[test]
    fn interrupted_before_exchange_does_not_overwrite_newer_work() -> Result<()> {
        let (_tmp, ws) = interrupted(false)?;
        assert!(crate::verify_protected(&ws).is_err());
        reconcile(&ws)?;
        assert_eq!(fs::read(ws.join("project/item"))?, b"later");
        assert!(receipts(&ws)?.is_empty());
        let points = crate::list(&ws)?;
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].label.as_deref(), Some("selected"));
        assert!(crate::latest_session(&ws, |_| true)?.is_none());
        assert!(!points[0].pinned);
        crate::verify(&ws, &points[0].id)?;
        Ok(())
    }

    #[test]
    fn interrupted_after_exchange_finishes_once_and_preserves_undo() -> Result<()> {
        let (_tmp, ws) = interrupted(true)?;
        reconcile(&ws)?;
        reconcile(&ws)?;
        assert_eq!(fs::read(ws.join("project/item"))?, b"beginning");
        let receipts = receipts(&ws)?;
        assert_eq!(receipts.len(), 1);
        let points = crate::list(&ws)?;
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].cause, "restore");
        assert_eq!(crate::session_bytes(&ws, &points[0].id)?, b"preimage");
        assert_eq!(
            points[0].tree_sha256.as_ref(),
            Some(&receipts[0].before_sha256)
        );
        assert!(!points[0].pinned);
        crate::verify(&ws, &points[0].id)?;
        undo_restore(&ws, &receipts[0].id, BeforeRestore::Skip)?;
        assert_eq!(fs::read(ws.join("project/item"))?, b"later");
        Ok(())
    }

    #[test]
    fn live_restore_recovers_both_sides_of_cutover() -> Result<()> {
        for exchanged in [false, true] {
            let tmp = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()?;
            let base = tmp.path().join("state/workspaces");
            fs::create_dir_all(&base)?;
            let ws = base.join(Uuid::new_v4().to_string());
            let host = tmp.path().join("original");
            disk::mkdir(&ws)?;
            disk::mkdir(&host)?;
            let path = host.join("file");
            fs::write(&path, "first")?;
            crate::bind_original(&ws, &host)?;
            crate::save(&ws, "origin", None, None)?;
            fs::write(&path, "second")?;
            {
                let mut store = Store::write(&ws)?;
                let source = store.verified("origin")?;
                assert!(store.prepare(
                    store.deployment()?,
                    "origin",
                    source.workspace_tree()?,
                    None,
                    BeforeRestore::Save { retain: Some(1) }
                )?);
                if exchanged {
                    let (project, _lock) = store.exchange_target(source.workspace_tree()?)?;
                    store.swap(&project)?;
                    let competitor = fs::File::open(&host)?;
                    assert_eq!(
                        rustix::fs::flock(
                            &competitor,
                            rustix::fs::FlockOperation::NonBlockingLockExclusive
                        ),
                        Err(rustix::io::Errno::AGAIN)
                    );
                }
            }
            reconcile(&ws)?;
            reconcile(&ws)?;
            crate::original_directory(&ws, &host)?;
            let history = receipts(&ws)?;
            if exchanged {
                assert_eq!(fs::read(&path)?, b"first");
                assert_eq!(history.len(), 1);
                undo_restore(&ws, &history[0].id, BeforeRestore::Skip)?;
            } else {
                assert!(history.is_empty());
            }
            assert_eq!(fs::read(&path)?, b"second");
            crate::original_directory(&ws, &host)?;
            assert!(!ws.join("project").exists());
        }
        Ok(())
    }

    #[test]
    fn recovery_refuses_to_overwrite_a_third_value() -> Result<()> {
        let (_tmp, ws) = interrupted(true)?;
        fs::write(ws.join("project/item"), "unexpected")?;
        assert!(reconcile(&ws).is_err());
        assert!(crate::save(&ws, "manual", None, None).is_err());
        assert_eq!(fs::read(ws.join("project/item"))?, b"unexpected");
        assert_eq!(fs::read(ws.join("history/restore-stage/item"))?, b"later");
        Ok(())
    }
}
