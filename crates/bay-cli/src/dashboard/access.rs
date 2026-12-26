use super::{current, text};
use crate::{Error, Result};
use serde_json::Value;
use std::{
    fmt::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) fn process_agent(cfg: &crate::config::Config) -> Option<&'static str> {
    match (cfg.barrier.kind.as_str(), cfg.entry.kind.as_str()) {
        ("process", "omp") => Some("OMP"),
        ("process", "pi") => Some("Pi"),
        _ => None,
    }
}

pub(crate) fn readiness(
    ws: &Path,
    kind: &str,
    routes: Option<&[bay_broker::RouteSummary]>,
) -> &'static str {
    if bay_sandbox::tools::installed_file(ws, kind).is_err() {
        return "staging unverified; check the installed tool.";
    }
    let Some(routes) = routes else {
        return "staged · model routes unverified. Inspect policy on the host.";
    };
    let mut models = routes
        .iter()
        .filter(|r| r.operation == "model.chat")
        .peekable();
    if models.peek().is_none() {
        "staged · no model route. Provider not verified."
    } else if models.any(|r| r.status == "eligible") {
        "staged · model route eligible on next run. Provider not verified."
    } else {
        "staged · no eligible model route. Provider not verified."
    }
}

pub(super) fn sealed(root: &Path, row: &Value) -> Result<String> {
    let _registry = crate::store::DirectoryLock::Shared
        .acquire(root)
        .map_err(|_| Error::Refused("Registry busy or unavailable. Retry sealed review.".into()))?;
    let selected = || {
        current(root, row)
            .map_err(|_| Error::Refused("Workspace changed. Refresh and reselect.".into()))
    };
    let id = selected()?.id;
    let report = crate::sealed::custody(root, id).map_err(|_| {
        Error::Refused(format!(
            "Cannot verify sealed inputs. Privately inspect: bay sealed audit --inventory --id {id}"
        ))
    })?;
    selected()?;
    let mut out = format!(
        "{id}\nLocal revisions: {} · Completed here: {}\nMissing completed: {} · Pending withdrawals: {}\nUnknown captures: {} present, {} absent\nNo matching capture: {}\n",
        report.retained,
        report.completed_retained,
        report.completed_missing.len(),
        report.pending_withdrawals.len(),
        report.unknown_retained.len(),
        report.unknown_absent.len(),
        report.unattributed.len()
    );
    if !report.completed_missing.is_empty() {
        out.push_str(
            "Missing ciphertext blocks coverage review. Recover the original host records.\n",
        );
    }
    if !report.pending_withdrawals.is_empty() {
        out.push_str("Export blocked for pending revisions. Finish withdrawal privately.\n");
    }
    out.push_str("Local inventory only. No decryption or backup check.\n");
    write!(
        out,
        "Private review: bay sealed audit --inventory --id {id}"
    )
    .unwrap();
    Ok(out)
}

pub(super) fn audit(root: &Path, row: &Value) -> Result<String> {
    let selected = || {
        current(root, row)
            .map_err(|_| Error::Refused("Workspace changed; refresh and reselect".into()))
    };
    let cfg = selected()?;
    let id = cfg.id;
    let ws = root.join("workspaces").join(id.to_string());
    let snapshot = bay_broker::audit_capacity(&ws, id).map_err(|_| {
        Error::Refused(format!(
            "Cannot verify broker audit. Check bay policy audit --capacity --id {id}"
        ))
    })?;
    selected()?;
    let mut out = format!(
        "{id}\nJournal: {} · {} bytes remaining\nUsed: {} of {} bytes (journal limit, not disk space)\nDecisions: {} · Unknown outcomes: {}\n",
        snapshot.state,
        snapshot.remaining_bytes,
        snapshot.used_bytes,
        snapshot.limit_bytes,
        snapshot.decisions,
        snapshot.unknown
    );
    match snapshot.state {
        "absent" => out.push_str("No local journal. This does not prove no prior use.\n"),
        "low" | "exhausted" => out.push_str("A request can require multiple entries. Without space to record intent the broker refuses it.\n"),
        _ => (),
    }
    if snapshot.unknown != 0 {
        write!(out,"Check before retrying. For an interrupted approval inspect current grants. For a request in flight check the provider.\nPrivate host review: bay policy audit --unknown --id {id}").unwrap();
    }
    Ok(out)
}

pub(super) fn review(root: &Path, row: &Value) -> Result<String> {
    require!(row["version"] == 2, "No route review for legacy VMs");
    // A concurrent lock edit can produce a parse error containing private inputs.
    let selected = || {
        current(root, row).map_err(|_| {
            Error::Refused("Workspace changed or unavailable; refresh and reselect".into())
        })
    };
    let cfg = selected()?;
    let id = text(row, "id");
    let ws = root.join("workspaces").join(id);
    let routes = bay_broker::routes(&ws).map_err(|_| {
        Error::Refused(format!(
            "Cannot verify saved routes; check bay policy list --id {id}"
        ))
    })?;
    selected()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Refused("Invalid system clock".into()))?
        .as_secs();
    let mut out = format!(
        "{} / {id}\nApproved network: {} · Barrier: {} · Generation: {}\nRead-only snapshot at {now} (Unix seconds), not live access.\n",
        cfg.name, cfg.network.mode, cfg.barrier.kind, cfg.generation
    );
    if cfg.network.mode == "off" {
        out.push_str("Network off: no broker on the next start.\n");
    } else if cfg.network.mode == "restricted" {
        out.push_str(
            "Restricted: reviewed credential-free endpoints only. Prompts can disclose code.\n",
        );
    } else {
        out.push_str("Balanced allows brokered routes, not open Internet.\n");
    }
    for spec in cfg.network.required.iter().flatten() {
        let eligible = crate::config::eligible(&routes, spec);
        writeln!(
            out,
            "Required {spec}: {}",
            if eligible {
                "eligible for launch check"
            } else {
                "unavailable; blocks launch"
            }
        )
        .unwrap();
    }
    if let Some(agent) = process_agent(&cfg) {
        writeln!(
            out,
            "{agent} {}\nPrivate provider setup: docs/reference/rust.md\nWhen stopped: bay shell --id {id} skips {agent}. Same network policy.",
            readiness(&ws, &cfg.entry.kind, Some(&routes))
        )
        .unwrap();
    }
    if routes.is_empty() {
        out.push_str("\nNo saved service routes.");
        return Ok(out);
    }
    out.push_str(
        "Eligible means a new run may admit the route. New grants need a new run.\n\
         Withheld and expired routes are unavailable.\n\
         Every process in a run can use its admitted routes.\n",
    );
    for route in routes {
        write!(
            out,
            "\n{} · {} · {} · expiry {}",
            route.name, route.operation, route.status, route.expires
        )
        .unwrap();
        if route.expires > now {
            let left = route.expires - now;
            write!(
                out,
                " ({}h {:02}m {:02}s left)",
                left / 3600,
                left / 60 % 60,
                left % 60
            )
            .unwrap();
        }
    }
    out.push_str(
        "\n\nModels can receive project data. Git fetch does not allow push.\n\
         Git push can change any ref the repository accepts.\n\
         Package pins verify bytes, not publisher identity or safety.\n\
         Policy changes interrupt routes but cannot undo requests already sent.\n\
         Targets hidden. For details use bay policy list --id ",
    );
    out.push_str(id);
    Ok(out)
}

#[cfg(test)]
mod tests;
