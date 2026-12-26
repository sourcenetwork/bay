use crate::store::Store;
use crate::{Error, Result, check, disk};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[derive(Debug, Serialize)]
pub struct Usage {
    pub max_storage: Option<u64>,
    /// Retained manifests and unique encoded objects, not recovery receipts.
    pub charged_bytes: u64,
    pub logical_bytes: u64,
    pub available_bytes: u64,
    pub expiring: Vec<String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub expiring_details: std::collections::BTreeMap<String, Expiry>,
    /// Number of retained points with a conversation after projected expiry.
    pub session_points: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub expiring_sessions: Vec<String>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub storage: Option<Storage>,
}

#[derive(Debug, Serialize)]
pub struct Storage {
    /// st_blocks for the history root and its index, object and manifest stores.
    pub allocated_bytes: u64,
    pub undo_only_bytes: u64,
    /// Minimum retention charge with the current protected point and pins.
    pub protected_and_pinned_bytes: u64,
    /// Encoded bytes with no pins, protection or Undo references.
    pub rolling_only_bytes: u64,
    pub receipts: usize,
    pub cleanup_pending: bool,
    pub available_inodes: Option<u64>,
}

struct Object {
    bytes: u64,
    references: usize,
}

#[derive(Debug, Serialize)]
pub struct Expiry {
    pub cause: String,
    pub label: Option<String>,
    pub coverage: &'static str,
    pub session: bool,
}

struct Charge {
    bytes: u64,
    detail: Expiry,
    logical: u64,
    objects: HashSet<String>,
}

fn stored_bytes(dir: &Path, key: &str) -> Result<u64> {
    check(crate::object::valid_object(key), "invalid content address")?;
    let meta = dir.join(key).symlink_metadata()?;
    check(meta.is_file(), "missing or unsafe content file")?;
    Ok(meta.len())
}

fn plus(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b)
        .ok_or(Error::Invalid("storage charge overflow"))
}

/// Simulate expiry on a reference-counted inventory. Removing one copy never
/// reclaims a chunk that remains in another protected, paired or rolling point.
impl Store {
    pub fn budget(&self, newest: Option<&str>) -> Result<Usage> {
        self.measure(newest, false)
    }

    fn measure(&self, newest: Option<&str>, inventory: bool) -> Result<Usage> {
        let space = disk::capacity(&self.dir)?;
        let mut usage = Usage {
            max_storage: self.state.max_storage,
            charged_bytes: 0,
            logical_bytes: 0,
            available_bytes: space.available_bytes,
            expiring: Vec::new(),
            expiring_details: Default::default(),
            session_points: 0,
            expiring_sessions: Vec::new(),
            storage: None,
        };
        let mut charges = HashMap::new();
        let mut refs = HashMap::new();
        for (index, digest) in self.retained() {
            let manifest = self.load(index)?;
            let bytes = stored_bytes(&self.manifests, digest)?;
            let logical = manifest.logical_bytes()?;
            let objects: HashSet<_> = manifest
                .objects()
                .map(std::borrow::Cow::into_owned)
                .collect();
            usage.charged_bytes = plus(usage.charged_bytes, bytes)?;
            usage.logical_bytes = plus(usage.logical_bytes, logical)?;
            for key in &objects {
                let object = match refs.entry(key.clone()) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let bytes = stored_bytes(&self.objects, key)?;
                        usage.charged_bytes = plus(usage.charged_bytes, bytes)?;
                        entry.insert(Object {
                            bytes,
                            references: 0,
                        })
                    }
                };
                object.references += 1;
            }
            let (id, detail) = manifest.into_charge_identity();
            usage.session_points += usize::from(detail.session);
            charges.insert(
                id,
                Charge {
                    bytes,
                    detail,
                    logical,
                    objects,
                },
            );
        }
        if let Some(limit) = usage.max_storage {
            for id in &self.state.rolling {
                if usage.charged_bytes <= limit || Some(id.as_str()) == newest {
                    break;
                }
                let (expired, charge) = charges
                    .remove_entry(id)
                    .ok_or(Error::Invalid("invalid rolling storage reference"))?;
                usage.charged_bytes -= charge.bytes;
                usage.logical_bytes -= charge.logical;
                for key in charge.objects {
                    let object = refs
                        .get_mut(&key)
                        .ok_or(Error::Invalid("invalid object storage reference"))?;
                    object.references -= 1;
                    if object.references == 0 {
                        usage.charged_bytes -= object.bytes;
                    }
                }
                if charge.detail.session {
                    usage.session_points -= 1;
                    usage.expiring_sessions.push(id.clone());
                }
                if newest.is_none() {
                    usage.expiring_details.insert(expired, charge.detail);
                }
                usage.expiring.push(id.clone());
            }
            if usage.charged_bytes > limit {
                return Err(Error::Budget {
                    limit,
                    minimum: usage.charged_bytes,
                });
            }
        }
        if inventory {
            usage.storage = Some(self.storage(refs, charges, space.available_inodes)?);
        }
        Ok(usage)
    }

    fn storage(
        &self,
        mut retained: HashMap<String, Object>,
        charges: HashMap<String, Charge>,
        available_inodes: Option<u64>,
    ) -> Result<Storage> {
        // Simulate retiring all remaining rolling points together. A chunk
        // shared between them is counted once, unless Undo also needs it.
        let mut rolling_only_bytes = 0;
        let mut protected_and_pinned_bytes = 0;
        for (id, charge) in charges {
            if id == self.state.protected || self.state.pins.contains(&id) {
                protected_and_pinned_bytes = plus(protected_and_pinned_bytes, charge.bytes)?;
                continue;
            }
            rolling_only_bytes = plus(rolling_only_bytes, charge.bytes)?;
            for key in charge.objects {
                let object = retained
                    .get_mut(&key)
                    .ok_or(Error::Invalid("invalid rolling object reference"))?;
                object.references -= 1;
            }
        }
        // Undo does not count toward the retention budget. Account for it
        // only after computing the floor, even when it shares rolling data.
        for object in retained.values() {
            if object.references == 0 {
                rolling_only_bytes = plus(rolling_only_bytes, object.bytes)?;
            } else {
                protected_and_pinned_bytes = plus(protected_and_pinned_bytes, object.bytes)?;
            }
        }
        let mut seen = HashSet::new();
        let mut manifests = HashSet::new();
        let mut undo_only_bytes = 0;
        for receipt in &self.state.receipts {
            if manifests.insert(&receipt.undo) {
                undo_only_bytes = plus(
                    undo_only_bytes,
                    stored_bytes(&self.manifests, &receipt.undo)?,
                )?;
                for key in self.undo_tree(receipt)?.objects() {
                    if let Some(object) = retained.get_mut(key) {
                        if object.references == 0 {
                            rolling_only_bytes -= object.bytes;
                            object.references = 1;
                        }
                    } else if !seen.contains(key) {
                        seen.insert(key.to_owned());
                        undo_only_bytes = plus(undo_only_bytes, stored_bytes(&self.objects, key)?)?;
                    }
                }
            }
        }
        Ok(Storage {
            allocated_bytes: self.allocated_bytes()?,
            undo_only_bytes,
            protected_and_pinned_bytes,
            rolling_only_bytes,
            receipts: self.state.receipts.len(),
            cleanup_pending: self.cleanup_pending()?,
            available_inodes,
        })
    }

    pub(crate) fn allocated_bytes(&self) -> Result<u64> {
        let mut blocks = self.dir.symlink_metadata()?.blocks();
        for dir in [&self.dir, &self.objects, &self.manifests] {
            for entry in std::fs::read_dir(dir)? {
                let meta = entry?.path().symlink_metadata()?;
                if meta.is_file() || meta.is_dir() {
                    blocks = plus(blocks, meta.blocks())?;
                }
            }
        }
        blocks
            .checked_mul(512)
            .ok_or(Error::Invalid("allocated size overflow"))
    }
}

/// Only encoded records with no remaining reference. New data and filesystem
/// block sharing are unknown before publication, so this is not a free-space delta.
pub struct ResetImpact {
    pub review: crate::CaptureReview,
    pub points: Vec<crate::Point>,
    pub changes: crate::Preview,
    pub host_matches: Option<bool>,
    pub retiring_bytes: u64,
    pub receipts: usize,
}

pub fn reset_impact(ws: &Path, host: Option<&Path>) -> Result<ResetImpact> {
    use crate::tree::Tree;
    let store = Store::read(ws)?;
    crate::reset_allowed(&store, host)?;
    let layout = store.deployment()?.1.deduplication;
    let mut project = Tree::scan(&crate::original::project(ws)?, None)?;
    project.deduplication = layout;
    let mut original = host.map(|root| Tree::scan(root, None)).transpose()?;
    if let Some(tree) = &mut original {
        tree.deduplication = layout;
    }
    let review = crate::CaptureReview::new(&store, Some(&project), original.as_ref())?;
    let mut keep = HashSet::new();
    for tree in std::iter::once(&project).chain(original.iter()) {
        keep.extend(tree.objects().map(str::to_owned));
    }
    for receipt in &store.state.receipts {
        let tree = store.undo_tree(receipt)?;
        tree.verify(&store.objects)?;
        keep.extend(tree.objects().map(str::to_owned));
    }
    let mut retiring_bytes = 0;
    let mut changes = None;
    let points = store.points(&mut |manifest, digest| {
        if let Some(tree) = &manifest.tree {
            changes.get_or_insert_with(|| tree.changes(&project));
        }
        retiring_bytes = plus(retiring_bytes, stored_bytes(&store.manifests, digest)?)?;
        for key in manifest.objects() {
            if !keep.contains(key.as_ref()) {
                retiring_bytes = plus(retiring_bytes, stored_bytes(&store.objects, &key)?)?;
                keep.insert(key.into_owned());
            }
        }
        Ok(())
    })?;
    Ok(ResetImpact {
        review,
        points,
        changes: changes.ok_or(Error::Invalid("no retained checkpoints"))?,
        host_matches: original.as_ref().map(|tree| tree.matches_project(&project)),
        retiring_bytes,
        receipts: store.state.receipts.len(),
    })
}

pub fn usage(ws: &Path) -> Result<Usage> {
    Store::read(ws)?.measure(None, true)
}

/// Inspect allocation and cleanup status without waiting for a writer.
pub fn try_usage(ws: &Path) -> Result<Usage> {
    Store::try_read(ws)?.measure(None, true)
}

pub struct BudgetReview {
    revision: String,
    pub previous_limit: Option<u64>,
    usage: Usage,
}

impl BudgetReview {
    pub fn usage(&self) -> &Usage {
        &self.usage
    }

    pub fn approval(&self) -> impl Serialize + '_ {
        (
            &self.revision,
            self.usage.max_storage,
            self.usage.charged_bytes,
            &self.usage.expiring,
            &self.usage.expiring_sessions,
        )
    }
}

/// Free space is observational, not part of the approval. Bind the previous
/// policy and exact rolling order even when no points would expire.
pub fn review_budget(ws: &Path, max_storage: Option<u64>) -> Result<BudgetReview> {
    check(
        max_storage != Some(0),
        "checkpoint budget must be positive or unlimited",
    )?;
    let mut store = Store::read(ws)?;
    let revision = disk::digest(&store.state)?;
    let previous_limit = store.state.max_storage;
    store.state.max_storage = max_storage;
    Ok(BudgetReview {
        revision,
        previous_limit,
        usage: store.budget(None)?,
    })
}

pub fn set_budget(ws: &Path, review: &BudgetReview) -> Result<Usage> {
    let mut store = Store::write(ws)?;
    check(
        disk::digest(&store.state)? == review.revision,
        "history changed since budget review",
    )?;
    store.state.max_storage = review.usage.max_storage;
    let usage = store.budget(None)?;
    check(
        usage.expiring == review.usage.expiring
            && usage.expiring_sessions == review.usage.expiring_sessions
            && usage.charged_bytes == review.usage.charged_bytes,
        "checkpoint charges changed since budget review",
    )?;
    store.state.rolling.drain(..usage.expiring.len());
    store.publish(!usage.expiring.is_empty())?;
    Ok(usage)
}
