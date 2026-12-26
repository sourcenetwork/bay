use super::{conversation::confirm_pages, current, recovery};
use crate::{Result, actions, runtime};
use crossterm::terminal;
use serde_json::Value;
use std::path::Path;

pub(super) enum Outcome {
    Replaced { allocation_change: Option<i128> },
    CleanupPending,
    Unchanged(&'static str),
}

pub(super) fn review(root: &Path, row: &Value, ws: &Path) -> Result<Outcome> {
    if row["phase"] != "stopped" {
        return Ok(Outcome::Unchanged(" Stop first to reset history."));
    }
    let size = terminal::size()?;
    let cfg = current(root, row)?;
    if let Some(host) = cfg.workspace.original().or(cfg.workspace.source.as_deref()) {
        if cfg.workspace.original().is_none() && !cfg.workspace.exchange {
            return Ok(Outcome::Unchanged(
                " Paired host capture not approved. Reset blocked.",
            ));
        }
        if !confirm_pages(
            size,
            "Writers stopped",
            "Reset",
            "Read original folder. No Apply or Absorb.",
            &[
                format!("Bay: {}", cfg.id),
                format!("Original: {}", host.display().to_string().escape_default()),
                "Stop all external writers before reviewing.".into(),
            ],
        )? {
            return Ok(Outcome::Unchanged(" Cancelled"));
        }
    }
    let locked = || {
        let guard = runtime::offline(ws)?;
        require!(current(root, row)? == cfg, "Settings changed; refresh");
        if cfg.workspace.exchange {
            bay_reconcile::ensure_ready(ws)?;
        }
        Ok::<_, crate::Error>(guard)
    };
    let (id, mut lines) = {
        let _guard = locked()?;
        actions::reset_preview(ws, &cfg)?
    };
    for line in &mut lines {
        if !line.is_ascii() {
            *line = line.escape_default().to_string();
        }
    }
    lines.push(format!("Review ID: {id}"));
    lines.push("Next: type reset to permanently replace history.".into());
    if !confirm_pages(
        size,
        "Reset review",
        "All points",
        "Includes protected history. Cannot be undone.",
        &lines,
    )? {
        return Ok(Outcome::Unchanged(" Cancelled"));
    }
    let reply = recovery::input(
        size,
        "BAY / Reset history\nDelete every checkpoint, including the protected one.\nKeep current files as the new Beginning.\nType reset and Enter to proceed. Esc cancels.",
    )?;
    if reply.as_deref() != Some("reset") {
        return Ok(Outcome::Unchanged(" Cancelled"));
    }
    let _guard = locked()?;
    match actions::reset_commit(ws, &cfg, &id) {
        Ok(result) => Ok(Outcome::Replaced {
            allocation_change: result.allocation_change(),
        }),
        Err(crate::Error::History(bay_history::Error::Cleanup(_))) => Ok(Outcome::CleanupPending),
        Err(error) => Err(error),
    }
}
