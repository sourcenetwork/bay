//! Independent, on-demand observations. None authorizes reset or deletion.
use super::{Config, Path, Uuid, runtime};
use crate::{Error, Result, store};
use bay_execution::terminals::{Observation, Occupancy, Primary};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

const LAST: &str = "last-export.json";

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Receipt {
    schema: u8,
    workspace_id: Uuid,
    generation: u64,
    verified_unix_seconds: u64,
    backup_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    index_sha256: Option<String>,
}

pub(crate) fn record(ws: &Path, cfg: &Config, digest: String, index: String) -> Result<()> {
    let current = bay_history::index_summary(ws)?;
    require!(
        !current.interrupted && current.index_sha256 == index,
        "checkpoint index changed during export"
    );
    let receipt = Receipt {
        schema: 2,
        index_sha256: Some(index),
        workspace_id: cfg.id,
        generation: cfg.generation,
        verified_unix_seconds: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Refused("invalid host clock".into()))?
            .as_secs(),
        backup_sha256: digest,
    };
    store::put(&ws.join(LAST), &serde_json::to_vec(&receipt)?)?;
    crate::actions::output(&receipt)
}

#[derive(Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Export {
    NotRecorded,
    Unavailable,
    Recorded(Receipt),
}

impl Export {
    fn read(ws: &Path, cfg: &Config) -> Self {
        let text = match store::read(&ws.join(LAST)) {
            Ok(value) => value,
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                return Self::NotRecorded;
            }
            Err(_) => return Self::Unavailable,
        };
        match serde_json::from_str::<Receipt>(&text) {
            Ok(r)
                if r.workspace_id == cfg.id
                    && (1..=cfg.generation).contains(&r.generation)
                    && bay_core::valid_digest(&r.backup_sha256)
                    && match (r.schema, r.index_sha256.as_deref()) {
                        (1, None) => true,
                        (2, Some(digest)) => bay_core::valid_digest(digest),
                        _ => false,
                    } =>
            {
                Self::Recorded(r)
            }
            _ => Self::Unavailable,
        }
    }
}

#[derive(Serialize)]
struct Index {
    latest_retained: String,
    protected: String,
    retained: usize,
    interrupted: bool,
}

#[derive(Serialize)]
pub(super) struct Recovery {
    schema: u8,
    terminals: Observation,
    checkpoint_index: Option<Index>,
    last_verified_export: Export,
    index_matches_export: Option<bool>,
}

impl Recovery {
    pub(super) fn read(ws: &Path, cfg: &Config) -> Result<Self> {
        super::current(ws, cfg)?;
        // Exports and retention edits do not advance the config generation.
        // Never match an old receipt against an index observed after a new export.
        let before = Export::read(ws, cfg);
        let summary = bay_history::index_summary(ws).ok();
        let last_verified_export = Export::read(ws, cfg);
        let index_matches_export = match (&last_verified_export, &summary) {
            (Export::Recorded(receipt), Some(index))
                if !index.interrupted && before == last_verified_export =>
            {
                receipt
                    .index_sha256
                    .as_ref()
                    .map(|digest| digest == &index.index_sha256)
            }
            _ => None,
        };
        let checkpoint_index = summary.map(|s| Index {
            latest_retained: s.latest,
            protected: s.protected,
            retained: s.retained,
            interrupted: s.interrupted,
        });
        let reading = Self {
            schema: 1,
            terminals: runtime::terminals(ws, cfg),
            checkpoint_index,
            last_verified_export,
            index_matches_export,
        };
        super::current(ws, cfg)?;
        Ok(reading)
    }

    pub(super) fn lines(&self) -> Vec<String> {
        let mut rows = Vec::new();
        match self.terminals.occupancy {
            Occupancy::Stopped {} => rows.push("Terminals: stopped".into()),
            Occupancy::Unsupported {} => rows.push("Terminals: unsupported".into()),
            Occupancy::Unavailable {} => rows.push("Terminals: unknown".into()),
            Occupancy::Observed {
                primary,
                viewers,
                shells,
                attached,
                request_pending,
                needs_attention,
                ..
            } => {
                let label = match primary {
                    Primary::Controlled => "controlled",
                    Primary::Detached => "detached",
                    Primary::Absent => "absent",
                };
                rows.push(format!("Primary: {label} · Viewers: {viewers}"));
                rows.push(format!("Extra shells: {shells} · Attached: {attached}"));
                if request_pending {
                    rows.push("Control requested".into());
                }
                if needs_attention {
                    rows.push("Supervisor needs attention".into());
                }
            }
        }
        rows.push("Terminal counts do not establish idle work.".into());
        if let Some(index) = &self.checkpoint_index {
            rows.push(format!(
                "Retained: {} · Index only, not verified",
                index.retained
            ));
            rows.push(format!("Latest retained: {}", index.latest_retained));
            rows.push(format!("Protected: {}", index.protected));
            if index.interrupted {
                rows.push("Interrupted capture or cleanup; check history.".into());
            }
        } else {
            rows.push("Checkpoint index busy or unavailable".into());
        }
        match &self.last_verified_export {
            Export::NotRecorded => rows.push("No verified export recorded here.".into()),
            Export::Unavailable => rows.push("Export receipt unavailable.".into()),
            Export::Recorded(r) => {
                rows.push(format!(
                    "Verified at export: Unix {} · generation {}",
                    r.verified_unix_seconds, r.generation
                ));
                rows.push(
                    match self.index_matches_export {
                        Some(true) => {
                            "Checkpoint index matches export. Working files not compared."
                        }
                        Some(false) => "Checkpoint index changed since export.",
                        None => "Checkpoint index comparison unavailable.",
                    }
                    .into(),
                );
                rows.push(format!("SHA-256: {}", r.backup_sha256));
                rows.push("Historical only. Recheck the archive before recovery.".into());
            }
        }
        rows
    }
}
