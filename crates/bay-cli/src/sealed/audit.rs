//! The caller holds the registry lock. An intent is durable before reading a
//! protected input or publishing ciphertext. Missing completion means unknown.
use super::{exists, local_dir};
use crate::{
    Error, Result,
    config::{self, Config},
    store,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Operation {
    Capture,
    Export,
    Withdraw,
    Verify,
    Validate,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Unknown,
    Completed,
    Denied,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Decision {
    version: u8,
    time: u64,
    uid: u32,
    workspace: Uuid,
    generation: u64,
    policy: String,
    revision: Uuid,
    operation: Operation,
    correlation: Uuid,
    outcome: Outcome,
}

fn directory(root: &Path, id: Uuid, create: bool) -> Result<PathBuf> {
    let mut dir = root.to_owned();
    for child in ["sealed-audit", &id.to_string()] {
        let parent = File::open(&dir)?;
        dir.push(child);
        if create {
            store::dir(&dir)?;
        }
        if !exists(&dir)? {
            return Ok(dir);
        }
        local_dir(&parent, &dir)?;
    }
    Ok(dir)
}

pub(super) fn list(root: &Path, id: Uuid) -> Result<Vec<Decision>> {
    let dir = directory(root, id, false)?;
    let mut events = Vec::new();
    if !exists(&dir)? {
        return Ok(events);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        // Atomic replacement may leave an unpublished tempfile on power loss.
        if entry.file_name().as_encoded_bytes().starts_with(b".tmp") {
            continue;
        }
        let event: Decision = serde_json::from_str(&store::read(&entry.path())?)
            .map_err(|_| Error::Refused("invalid sealed audit event".into()))?;
        require!(
            event.version == 1
                && event.workspace == id
                && event.generation > 0
                && bay_core::valid_digest(&event.policy)
                && entry.file_name() == event.correlation.to_string().as_str(),
            "misplaced sealed audit event"
        );
        events.push(event);
    }
    events.sort_unstable_by_key(|e| (e.time, e.correlation));
    Ok(events)
}

// Bind approval to all prior attempts for this revision. Even removing the
// destination after a lost response cannot turn the old plan into a new grant.
pub(super) fn cursor(root: &Path, id: Uuid, revision: Uuid) -> Result<String> {
    Ok(operation_cursor(root, id, revision, Operation::Export)?.0)
}

const VALIDATION_LIMIT: usize = 8;

#[derive(Serialize)]
pub(super) struct Budget {
    revision: Uuid,
    limit: usize,
    completed: usize,
    unknown: usize,
    remaining: usize,
}

fn withdrawal(event: &Decision) -> bool {
    event.operation == Operation::Withdraw && event.outcome != Outcome::Denied
}

#[derive(Default, Serialize)]
pub(crate) struct Inventory {
    pub retained: usize,
    pub completed_retained: usize,
    pub completed_missing: Vec<Uuid>,
    pub unknown_retained: Vec<Uuid>,
    pub unknown_absent: Vec<Uuid>,
    pub unattributed: Vec<Uuid>,
    pub pending_withdrawals: Vec<Uuid>,
}

pub(crate) fn custody(root: &Path, id: Uuid) -> Result<Inventory> {
    reconcile(root, id, &mut super::receipts(root, id)?)
}

// Only a completed local capture promises that a revision was published.
// Kit verification refers to a different workspace's input. Unknown intents
// remain unknown even when an intact local ciphertext is found.
pub(super) fn reconcile(root: &Path, id: Uuid, rows: &mut [super::Revision]) -> Result<Inventory> {
    let mut report = Inventory {
        retained: rows.len(),
        ..Inventory::default()
    };
    let mut captures = std::collections::BTreeMap::new();
    let mut blocked = std::collections::HashSet::new();
    for event in list(root, id)? {
        if withdrawal(&event) {
            blocked.insert(event.revision);
        } else if event.operation == Operation::Capture && event.outcome != Outcome::Denied {
            require!(
                captures.insert(event.revision, event.outcome).is_none(),
                "duplicate sealed capture decision"
            );
        }
    }
    for row in rows {
        let revision = row.receipt.revision;
        match captures.remove(&revision) {
            Some(Outcome::Completed) => report.completed_retained += 1,
            Some(Outcome::Unknown) => report.unknown_retained.push(revision),
            _ => report.unattributed.push(revision),
        }
        if row.receipt.portable
            && row.export_withdrawn_unix.is_none()
            && blocked.contains(&revision)
        {
            row.withdrawal_pending = true;
            report.pending_withdrawals.push(revision);
        }
    }
    for (revision, outcome) in captures {
        if outcome == Outcome::Completed {
            report.completed_missing.push(revision);
        } else {
            report.unknown_absent.push(revision);
        }
    }
    Ok(report)
}

fn attempts(root: &Path, id: Uuid, revision: Uuid, op: Operation) -> Result<Vec<Decision>> {
    let mut events = list(root, id)?;
    // Both direct export and signed kit selection require this cursor.
    // A crash after the intent but before the directory rename must not
    // leave a previously reviewed export usable.
    if op == Operation::Export {
        require!(
            !events
                .iter()
                .any(|event| event.revision == revision && withdrawal(event)),
            "sealed withdrawal pending; finish with bay sealed withdraw. This revision cannot be exported."
        );
    }
    events.retain(|e| e.operation == op && e.revision == revision && e.outcome != Outcome::Denied);
    Ok(events)
}

fn validation_budget(revision: Uuid, events: &[Decision]) -> Budget {
    let unknown = events
        .iter()
        .filter(|e| e.outcome == Outcome::Unknown)
        .count();
    Budget {
        revision,
        limit: VALIDATION_LIMIT,
        completed: events.len() - unknown,
        unknown,
        remaining: VALIDATION_LIMIT.saturating_sub(events.len()),
    }
}

pub(super) fn inspect(root: &Path, id: Uuid, args: &[String]) -> Result<()> {
    use crate::actions::output;
    match args {
        [] => output(&list(root, id)?),
        [flag] if flag == "--inventory" => output(&custody(root, id)?),
        [flag] if flag == "--unknown" => {
            let mut events = list(root, id)?;
            events.retain(|event| event.outcome == Outcome::Unknown);
            output(&events)
        }
        [flag, value] if flag == "--budget" => {
            let revision = Uuid::try_parse(value)
                .map_err(|_| Error::Refused("expected sealed revision UUID".into()))?;
            require!(
                super::receipts(root, id)?
                    .iter()
                    .any(|row| row.receipt.revision == revision),
                "expected a retained local sealed revision"
            );
            let events = attempts(root, id, revision, Operation::Validate)?;
            output(&validation_budget(revision, &events))
        }
        _ => Err(Error::Refused(
            "sealed audit [--unknown | --inventory | --budget REVISION]".into(),
        )),
    }
}

pub(super) fn operation_cursor(
    root: &Path,
    id: Uuid,
    revision: Uuid,
    op: Operation,
) -> Result<(String, Option<Budget>)> {
    let events = attempts(root, id, revision, op)?;
    let budget = (op == Operation::Validate).then(|| validation_budget(revision, &events));
    require!(
        budget.as_ref().is_none_or(|b| b.remaining > 0),
        "validation budget exhausted for this sealed revision"
    );
    Ok((config::digest(&events)?, budget))
}

pub(super) struct Intent {
    path: PathBuf,
    event: Decision,
}

impl Intent {
    fn record(
        root: &Path,
        cfg: &Config,
        revision: Uuid,
        operation: Operation,
        outcome: Outcome,
    ) -> Result<Self> {
        let event = Decision {
            version: 1,
            time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| Error::Refused("invalid host clock".into()))?
                .as_secs(),
            uid: rustix::process::geteuid().as_raw(),
            workspace: cfg.id,
            generation: cfg.generation,
            policy: config::digest(cfg)?,
            revision,
            operation,
            correlation: Uuid::new_v4(),
            outcome,
        };
        let path = directory(root, cfg.id, true)?.join(event.correlation.to_string());
        require!(!exists(&path)?, "sealed audit collision");
        store::put(&path, &serde_json::to_vec(&event)?)?;
        Ok(Self { path, event })
    }

    pub(super) fn begin(root: &Path, cfg: &Config, revision: Uuid, op: Operation) -> Result<Self> {
        Self::record(root, cfg, revision, op, Outcome::Unknown)
    }

    pub(super) fn denied(root: &Path, cfg: &Config, revision: Uuid, op: Operation) -> Result<()> {
        Self::record(root, cfg, revision, op, Outcome::Denied).map(|_| ())
    }

    pub(super) fn complete(mut self) -> Result<()> {
        self.event.outcome = Outcome::Completed;
        store::put(&self.path, &serde_json::to_vec(&self.event)?).map_err(|_| {
            Error::Refused(
                "sealed action may have completed; inspect audit and destination before retrying"
                    .into(),
            )
        })
    }
}
