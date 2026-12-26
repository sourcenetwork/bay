use super::{conversation::confirm_pages, current, prompt};
use crate::{Result, actions, runtime};
use crossterm::terminal;
use serde_json::Value;
use std::path::Path;

fn limit(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "unlimited".into(), |n| format!("{n} bytes"))
}

pub(super) fn review(root: &Path, row: &Value, ws: &Path) -> Result<Option<String>> {
    if row["phase"] != "stopped" {
        return Ok(Some(" Stop first to change the checkpoint budget.".into()));
    }
    let Some(amount) = prompt(
        "Checkpoint budget",
        "Retention only. A smaller limit can expire saved work.",
        "Bytes, whole MiB/GiB/TiB or unlimited",
    )?
    else {
        return Ok(None);
    };
    let (plan, hash, id) = {
        let _guard = runtime::offline(ws)?;
        let cfg = current(root, row)?;
        if cfg.workspace.exchange {
            bay_reconcile::ensure_ready(ws)?;
        }
        let (plan, hash) = actions::budget_review(ws, &cfg, &amount)?;
        (plan, hash, cfg.id)
    };
    let usage = plan.usage();
    let size = terminal::size()?;
    require!(size.0 >= 60 && size.1 >= 12, "Enlarge terminal for review");
    let mut lines = vec![
        format!("Bay: {id}"),
        format!("Current: {}", limit(plan.previous_limit)),
        format!("New limit: {}", limit(usage.max_storage)),
        format!("Retained charge: {} bytes", usage.charged_bytes),
        format!("Points left with conversations: {}", usage.session_points),
        "Pins and protection stay. Disk space freed may differ.".into(),
        format!("Permanently expiring: {}", usage.expiring.len()),
    ];
    for id in &usage.expiring {
        let loss = &usage.expiring_details[id];
        lines.push(format!("Expire: {id}"));
        let session = if loss.session {
            " + encrypted session"
        } else {
            ""
        };
        lines.push(format!("{} / {}{session}", loss.cause, loss.coverage));
        if let Some(label) = &loss.label {
            let escaped = label.escape_default().to_string();
            let mut parts = Vec::new();
            super::super::details::wrap(&mut parts, &escaped, usize::from(size.0 - 9));
            for (index, part) in parts.into_iter().enumerate() {
                let prefix = if index == 0 { "Label: " } else { "| " };
                lines.push(format!("{prefix}{part}"));
            }
        }
    }
    lines.push(format!("Review: {hash}"));
    if !confirm_pages(
        size,
        "Budget",
        "Checkpoint history",
        "Only saved points. Project and Undo unchanged.",
        &lines,
    )? {
        return Ok(None);
    }
    let _guard = runtime::offline(ws)?;
    let cfg = current(root, row)?;
    if cfg.workspace.exchange {
        bay_reconcile::ensure_ready(ws)?;
    }
    require!(
        actions::review_id(&cfg, "budget", plan.approval())? == hash,
        "Budget review changed"
    );
    let status = match bay_history::set_budget(ws, &plan) {
        Ok(applied) => format!(" Budget saved. Expired: {}", applied.expiring.len()),
        Err(bay_history::Error::Cleanup(_)) => format!(
            " Budget saved. Expired: {}. Cleanup pending.",
            usage.expiring.len()
        ),
        Err(error) => return Err(error.into()),
    };
    Ok(Some(status))
}
