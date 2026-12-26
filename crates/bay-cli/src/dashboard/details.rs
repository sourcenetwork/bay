pub(super) mod plain;

use super::{current, decision, preference_state, text};
use crate::{Result, runtime};
use crossterm::{
    cursor,
    event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind},
    execute,
    terminal::{self, Clear, ClearType},
};
use serde_json::Value;
use std::{
    io::{self, Write},
    path::Path,
};

const HELP: &str = "j/k or arrows   Select a workspace. Home/End jump to the first/last match.
:   Search actions. Move to read the effect; Enter chooses, Esc cancels.
H / F   Open or focus the registered pane. Choose one trusted target with --herdr-socket and --herdr-workspace, --tmux-socket and --tmux-session, or --zellij-socket. New views ask again before starting.
z   Show Resources. Space freezes only this view, not the workload.
/   Search names, IDs and entry types. Enter keeps the filter. Esc cancels editing.
f   Cycle running, detached, stopped, attention, retired and all.
m   Cycle Draft, Live and all. v cycles barriers. Filters combine with search.
Esc   Clear all accepted filters. R refreshes local observations without fetching.
n   Review a Draft or Live workspace from the current unbound folder.
E   Create an empty, unbound Draft. Neither action starts a workspace.
N   Rename the selected stopped workspace without changing its ID.
i   Compare approved settings and proposed sources. Does not adopt changes.
u   Review pending preferences while stopped. Full details in host terminal.
p   Inspect the next open. J checks a displayed OMP or Pi journal on demand.
r   Review model, Git and package routes, status and expiry. No changes.
A   Check broker audit space and unknown outcomes. No route names.
K   Check sealed inputs for missing captures. Counts only.
T   Inspect transition receipts on a stopped workspace. No private paths.
t   List retained Trials for this parent, including expired and promoted attempts.
o   Inspect peer channels and matching local limits without opening messages.
O   Review checking the peer queue. Can retire expired or revoked offers.
G   Show groups containing this UUID. Membership is not a verified backup.
Enter   Review opening or rejoining the selected workspace.
s   Start without entering. w requests an output-only view.
S   Review Stop. Durable files remain. Unsaved process memory is lost.
c   Review a workspace save. l names a save. C requests a checkpoint before Stop.
h   Browse history. In a fork, A lists inherited points; V verifies ancestry.
a   Review Apply from the private Draft to the host.
e   Inspect exchange receipts. Select one and press u to review Undo.
b   Review Absorb from the host into the private Draft.
Rust workspace history and transfer actions do not apply to legacy VMs.
q   Leave the library. Quitting does not stop a workspace.";

fn occupancy(ws: &Path, cfg: &crate::config::Config, phase: &str) -> String {
    use bay_execution::terminals::{Occupancy, Primary};
    if phase == "stopped" {
        return "Terminal: stopped".into();
    }
    let Occupancy::Observed {
        primary,
        viewers,
        shells,
        request_pending,
        needs_attention,
        ..
    } = runtime::terminals(ws, cfg).occupancy
    else {
        return "Terminal: unknown".into();
    };
    let primary = match primary {
        Primary::Controlled => "controlled",
        Primary::Detached => "detached",
        Primary::Absent => "no primary",
    };
    let mut summary = format!("Terminal: {primary} · Viewers: {viewers} · Extra shells: {shells}");
    if request_pending {
        summary.push_str(" · Control requested");
    }
    if needs_attention {
        summary.push_str("\nSupervisor needs attention · inspect bay terminals");
    }
    summary
}

fn history(ws: &Path) -> String {
    let Ok(index) = bay_history::index_summary(ws) else {
        return "History busy or unavailable · retry after the current operation".into();
    };
    let warning = if index.interrupted {
        "\nInterrupted capture or cleanup · check history before relying on it"
    } else {
        ""
    };
    let coverage = match index.latest_session {
        Some(true) => "encrypted conversation recorded",
        Some(false) => "no conversation recorded",
        None => "conversation coverage unknown",
    };
    format!(
        "Retained: {} · Index only, not verified\nLatest: {}\nProtected: {}{warning}\nSaved in latest: {coverage}",
        index.retained, index.latest, index.protected
    )
}

fn conversation(
    ws: &Path,
    cfg: &crate::config::Config,
    phase: &str,
) -> Result<(String, Option<String>)> {
    use bay_entry::{Conversation, OneShot};
    if cfg.entry.kind == "exec" && !cfg.barrier.private_kernel() {
        let result = match bay_entry::one_shot(ws, &cfg.entry.argv, &cfg.entry.path()?) {
            Ok(OneShot::Unclaimed) => "Unclaimed - eligible on next entry launch".into(),
            Ok(OneShot::Claimed) => "Claimed - no exit observed; no automatic replay".into(),
            Ok(OneShot::Exited { code }) => format!("Exited {code} - no automatic replay"),
            Ok(OneShot::Signaled { signal }) => format!("Signal {signal} - no automatic replay"),
            Err(_) => "Cannot verify claim - inspect before opening".into(),
        };
        return Ok((format!("\nOne-shot: {result}"), None));
    }
    if !matches!(cfg.entry.kind.as_str(), "omp" | "pi") {
        return Ok((String::new(), None));
    }
    let mut journal = None;
    let summary = if cfg.barrier.private_kernel() {
        "Guest managed · not inspected".into()
    } else if phase != "stopped" {
        "Stop before checking cold history".into()
    } else {
        match bay_entry::preview(ws, &cfg.entry.kind, &cfg.entry.path()?) {
            Ok(Conversation::New) => {
                return Ok((
                    "\nConversation: New · no selection recorded. No saved turn yet.".into(),
                    None,
                ));
            }
            Ok(Conversation::AwaitingFirstTurn(id)) => {
                return Ok((
                    format!("\nConversation: Awaiting first turn · {id}\nNo saved turn yet."),
                    None,
                ));
            }
            Ok(Conversation::Resume(id)) => {
                let label = match bay_entry::selected(ws, &cfg.entry.kind)? {
                    Some(last) if last != id => format!(
                        "Last launched or selected · {last}\nWill resume · {id}\nNative switch found. Cold open commits it."
                    ),
                    _ => format!("Will resume · {id}"),
                };
                if cfg.checkpoints.include_session {
                    journal = Some(id);
                }
                label
            }
            Err(error) => crate::actions::conversation_issue(&cfg.entry.kind, &error)
                .1
                .into(),
        }
    };
    let inspect =
        if phase == "stopped" && !cfg.barrier.private_kernel() && cfg.checkpoints.include_session {
            format!("Inspect before retrying:\nbay entry verify --id {}", cfg.id)
        } else {
            "Check the journal before retrying.".to_owned()
        };
    Ok((
        format!(
            "\nConversation: {summary}\nLast turn: outcome unknown. {inspect}\nChanged files: not verified by a saved reply. Inspect the workspace."
        ),
        journal,
    ))
}

fn plan(root: &Path, row: &Value, route_help: &str) -> Result<(String, Option<String>)> {
    require!(
        row["version"] == 2,
        "For a legacy VM use bay plan with its ID"
    );
    let cfg = current(root, row)?;
    let ws = root.join("workspaces").join(text(row, "id"));
    let phase = runtime::state(&ws);
    require!(
        row["phase"] == phase,
        "Run changed; refresh before previewing"
    );
    let block = super::exchange_block(&ws, &cfg, &phase);
    let managed = super::Managed::inspect(root, &ws, &cfg, &phase);
    let guidance;
    let routes = crate::config::RouteCheck::inspect(&ws, &cfg, &phase);
    let next = match decision(&phase, block.is_some(), &managed, &routes) {
        _ if block.is_some() => "Inspect exchange receipts with bay exchange receipts --id ID.",
        "inspect_profiles_before_open" => {
            guidance = format!(
                "Managed files: {}. Keep stopped. Check privately:\nbay status --id {}",
                managed.label(),
                cfg.id
            );
            &guidance
        }
        "inspect_routes_before_open" => route_help,
        "verify_before_cold_open" => "Verify before a cold open.",
        "attach_or_start_entry" => {
            "Rejoin the terminal if present; otherwise use the configured entry."
        }
        "verify_guest_before_reentry" => "Verify guest custody before re-entry.",
        _ => "Reconcile runtime state before opening.",
    };
    let mut next = block.map_or_else(|| next.to_owned(), |reason| format!("{next}\n{reason}"));
    if let Some(message) = routes.message() {
        next.push('\n');
        next.push_str(message);
    }
    let review = preference_state(root, &ws, &cfg);
    let terminal = occupancy(&ws, &cfg, &phase);
    let history = history(&ws);
    let (conversation, journal) = conversation(&ws, &cfg, &phase)?;
    current(root, row)?;
    let policy = &cfg.lifecycle;
    let empty = if cfg.barrier.private_kernel() {
        "not monitored by host".into()
    } else if policy.on_empty == "stop" {
        format!("stop after {} s", policy.grace())
    } else {
        "empty rule disabled".into()
    };
    let idle = match policy.idle_shutdown_minutes {
        0 => "off".into(),
        n => format!("{n} min"),
    };
    let impact = if cfg.workspace.original().is_some() {
        "Edits immediately change the original folder."
    } else {
        "Edits stay in this copy until Apply."
    };
    Ok((
        format!(
            "{} / {}\nState: {phase} · {next}\n{terminal}\n{}\n{impact}\nBarrier: {} · Network: {}\nApproved generation: {} · Preferences: {review}\nEntry: {} · Arguments hidden{conversation}\n{history}\n{}\nDetach: {} · Empty: {empty} · Idle shutdown: {idle}\nSnapshot only. Open checks current state again.",
            cfg.name,
            cfg.id,
            cfg.workspace.label(),
            cfg.barrier.kind,
            cfg.network.mode,
            cfg.generation,
            cfg.entry.kind,
            cfg.checkpoints,
            policy.on_detach
        ),
        journal,
    ))
}

fn inspect_current(root: &Path, row: &Value, id: &str) -> Result<String> {
    let ws = root.join("workspaces").join(text(row, "id"));
    let _guard = runtime::inspect_stopped(&ws).map_err(|_| {
        crate::Error::Refused(
            "Journal unavailable. Check stopped state and pending recovery.".into(),
        )
    })?;
    let cfg = current(root, row)
        .map_err(|_| crate::Error::Refused("Workspace changed; refresh and reselect".into()))?;
    require!(
        !cfg.barrier.private_kernel(),
        "Guest conversation not available"
    );
    if cfg.workspace.exchange {
        bay_reconcile::ensure_ready(&ws).map_err(|_| {
            crate::Error::Refused("Check exchange receipts before inspecting the journal.".into())
        })?;
    }
    let report = crate::actions::verify_entry(&ws, &cfg, Some(id)).map_err(|_| {
        crate::Error::Refused(format!(
            "Conversation changed or unavailable. Reopen Next open or run bay entry verify --id {}",
            cfg.id
        ))
    })?;
    Ok(format!(
        "Will resume: {id}\nRecorded stop reason: {}\nLast turn: outcome unknown. No request was sent.\nChanged files: not checked.\nSaved: no checkpoint made. Selection unchanged.\n\nCurrent package sizes and versions:\n{}",
        report["recorded_stop_reason"].as_str().unwrap_or("unknown"),
        serde_json::to_string_pretty(&report["inventory"])?
    ))
}

fn empty_delay(policy: &Value, origins: &Value) -> String {
    let explicit = policy["requested_seconds"].as_u64();
    let preset = policy["preset"].as_str().unwrap();
    let (rule, key) = if let Some(seconds) = explicit {
        (
            format!("{seconds} s explicit"),
            "lifecycle.empty_grace_seconds",
        )
    } else {
        (format!("{preset} preset"), "lifecycle.empty_preset")
    };
    let source = origins[key].as_str().unwrap_or_else(|| {
        if explicit.is_none() && preset == "standalone" && origins.is_object() {
            "built-in"
        } else {
            "unknown"
        }
    });
    if policy["inactive_reason"] == "guest_managed" {
        return "not monitored by host".into();
    }
    let effect = match policy["effective_seconds"].as_u64() {
        Some(0) => "stop immediately".into(),
        Some(n) => format!("stop after {n} s"),
        None => match policy["idle_shutdown_minutes"].as_u64() {
            Some(n) if n > 0 => format!("empty rule disabled; idle Stop after {n} min"),
            _ => "empty rule disabled".into(),
        },
    };
    format!("{effect} ({rule} [{}])", source.escape_default())
}

fn profile_revisions(out: &mut String, label: &str, settings: &Value) {
    use std::fmt::Write;
    let Some(pins) = settings["pins"].as_array() else {
        return;
    };
    if settings["profiles"].as_array().map(Vec::len) != Some(pins.len()) {
        writeln!(out, "{label} profiles: Revision unavailable").unwrap();
        return;
    }
    writeln!(out, "{label} profiles (in order): {}", pins.len()).unwrap();
    for (index, pin) in pins.iter().enumerate() {
        let reference = settings["profiles"][index].as_str().unwrap_or_default();
        let Some((channel, digest, follows)) = pin
            .as_str()
            .and_then(|s| bay_profiles::revision(reference, s))
        else {
            out.push_str("  Revision unavailable\n");
            continue;
        };
        let behavior = if follows { "following" } else { "pinned" };
        writeln!(out, "  @{channel} · {behavior}\n    {digest}").unwrap();
    }
}

fn settings(root: &Path, row: &Value) -> Result<String> {
    use std::fmt::Write;
    let unavailable =
        |_| crate::Error::Refused("Cannot verify approved settings; refresh the selection".into());
    let cfg = current(root, row).map_err(unavailable)?;
    let ws = root.join("workspaces").join(text(row, "id"));
    let interrupted = ws.join("updating").try_exists()?;
    let report = if interrupted {
        crate::config::approved_settings(&cfg)
    } else {
        crate::config::explain_sources(root, &ws, &cfg, None)
            .unwrap_or_else(|_| crate::config::approved_settings(&cfg))
    };
    current(root, row).map_err(unavailable)?;
    let pending = report["pending"].as_bool();
    let mut out = format!(
        "{} / {}\nApproved generation {} · {}\n",
        cfg.name,
        cfg.id,
        cfg.generation,
        match pending {
            Some(true) => "Pending changes",
            Some(false) => "No pending changes",
            None if interrupted => "Interrupted settings update",
            None => "Proposed settings unavailable",
        }
    );
    if interrupted {
        writeln!(
            out,
            "Keep stopped. Review:\nbay config recover --id {} -n",
            cfg.id
        )
        .unwrap();
    } else if pending.is_some() {
        out.push_str("Approved -> proposed · source in brackets. No changes made.\n");
    } else {
        out.push_str("Approved only. Check host preferences and profiles. No changes made.\n");
    }
    if let Some(limit) = report["candidate"]["checkpoints"]["retain"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n < cfg.checkpoints.limit().unwrap_or(usize::MAX))
    {
        out.push_str("Lower rolling limit. Adoption deletes nothing.\n");
        match bay_history::try_next_save(&ws, Some(limit)) {
            Ok(impact) => {
                writeln!(
                    out,
                    "Next ordinary save. Expiring by count: {}. With encrypted sessions: {}.",
                    impact.expiring.len(),
                    impact.expiring_sessions.len()
                )
                .unwrap();
                if impact.byte_budget.is_some() {
                    out.push_str("The byte budget can expire more.\n");
                }
            }
            Err(_) => out.push_str("History busy or unavailable. Expiry not checked.\n"),
        }
        writeln!(
            out,
            "Check IDs while stopped: bay config explain checkpoints.retain --id {}",
            cfg.id
        )
        .unwrap();
        current(root, row).map_err(unavailable)?;
    }
    let approved = cfg.defaults_sha256.as_deref();
    let proposed = report["candidate"]["defaults_sha256"].as_str();
    if let Some(hash) = approved {
        writeln!(out, "Approved defaults.toml SHA-256:\n  {hash}").unwrap();
    }
    if pending.is_some() && proposed != approved {
        writeln!(
            out,
            "Proposed defaults.toml SHA-256:\n  {}",
            proposed.unwrap_or("No global file")
        )
        .unwrap();
    }
    let profiles_changed = pending.is_some()
        && (report["active"]["profiles"] != report["candidate"]["profiles"]
            || report["active"]["pins"] != report["candidate"]["pins"]);
    if profiles_changed || !cfg.pins.is_empty() || !cfg.profiles.is_empty() {
        profile_revisions(&mut out, "Approved", &report["active"]);
        if profiles_changed {
            profile_revisions(&mut out, "Proposed", &report["candidate"]);
        }
    }
    if !interrupted && !cfg.pins.is_empty() {
        for notice in bay_profiles::source_notices(root, &cfg.profiles) {
            writeln!(out, "Host check: {notice}").unwrap();
        }
        current(root, row).map_err(unavailable)?;
        let managed = super::Managed::inspect(root, &ws, &cfg, &crate::runtime::state(&ws));
        if managed.blocked() {
            writeln!(
                out,
                "Managed files: {}. Check in a private host shell:\nbay status --id {}",
                managed.label(),
                cfg.id
            )
            .unwrap();
        }
    }
    let active = empty_delay(&report["active_shutdown"], &report["active_sources"]);
    write!(out, "Verified empty: {active}").unwrap();
    if pending.is_some() {
        let next = empty_delay(&report["candidate_shutdown"], &report["candidate_sources"]);
        if active != next {
            write!(out, "\n  -> {next}").unwrap();
        }
    }
    out.push('\n');
    let keys = [
        "network.mode",
        "network.required",
        "entry.kind",
        "barrier.kind",
        "updates.approval",
        "lifecycle.on_detach",
        "lifecycle.on_empty",
        "lifecycle.idle_shutdown_minutes",
        "checkpoints.frequency",
        "checkpoints.retain",
        "checkpoints.interval_minutes",
        "checkpoints.include_session",
        "checkpoints.encrypt_session",
        "checkpoints.include_attachments",
        "checkpoints.include_private_notes",
        "checkpoints.allow_pinning",
        "checkpoints.compression",
        "checkpoints.deduplication",
        "checkpoints.on_stop",
        "checkpoints.on_open",
        "checkpoints.on_handoff",
        "checkpoints.before_write",
    ];
    for key in keys {
        let (section, field) = key.split_once('.').unwrap();
        if key == "network.required"
            && report["active"][section][field].is_null()
            && report["candidate"][section][field].is_null()
        {
            continue;
        }
        let describe = |state: &str, origins: &str| {
            let value = &report[state][section][field];
            let source = report[origins][key].as_str().unwrap_or("unknown");
            let label = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            format!("{} [{}]", label.escape_default(), source.escape_default())
        };
        let active = describe("active", "active_sources");
        write!(out, "{key}: {active}").unwrap();
        if pending.is_some() {
            let next = describe("candidate", "candidate_sources");
            if active != next {
                write!(out, " -> {next}").unwrap();
            }
        }
        out.push('\n');
    }
    if interrupted {
        return Ok(out);
    }
    if pending.is_none() {
        write!(
            out,
            "\nDiagnose in a private host shell:\nbay config explain --id {} --sources",
            cfg.id
        )
        .unwrap();
        return Ok(out);
    }
    // An explicit duration can mask a changed preset. Show that change
    // even if it won't take effect until the override is removed.
    if report["active_shutdown"]["preset"] != report["candidate_shutdown"]["preset"]
        && report["candidate_shutdown"]["source"] == "explicit"
    {
        writeln!(
            out,
            "Preset: {} -> {} (explicit seconds take priority)",
            report["active_shutdown"]["preset"], report["candidate_shutdown"]["preset"]
        )
        .unwrap();
    }
    for (section, field) in [("entry", "argv"), ("entry", "cwd"), ("barrier", "image")] {
        if report["active"][section][field] != report["candidate"][section][field] {
            writeln!(out, "{section}.{field}: changed (value hidden)").unwrap();
        }
    }
    out.push_str("\nSelected settings only. Preview the full change from the host shell:\n");
    write!(out, "bay config refresh --id {} -n", cfg.id).unwrap();
    Ok(out)
}

fn trials(root: &Path, row: &Value) -> Result<String> {
    let selected = || {
        current(root, row)
            .map_err(|_| crate::Error::Refused("Workspace changed; refresh and reselect".into()))
    };
    let cfg = selected()?;
    let report = crate::trial::overview(root, cfg.id).map_err(|_| {
        crate::Error::Refused("Cannot inspect Trials; check bay trial list privately".into())
    })?;
    selected()?;
    Ok(report)
}

fn transitions(root: &Path, row: &Value) -> Result<String> {
    let ws = root.join("workspaces").join(text(row, "id"));
    let _guard = runtime::inspect_stopped(&ws).map_err(|_| {
        crate::Error::Refused("Stop the workspace and finish pending recovery first".into())
    })?;
    let cfg = current(root, row)
        .map_err(|_| crate::Error::Refused("Workspace changed; refresh and reselect".into()))?;
    crate::migration::overview(&ws, &cfg).map_err(|_| {
        crate::Error::Refused(
            "Cannot inspect transitions. Check bay migrate receipts for this ID.".into(),
        )
    })
}

fn groups(root: &Path, row: &Value) -> Result<String> {
    use std::fmt::Write as _;
    let unavailable =
        |_| crate::Error::Refused("Cannot inspect groups. Refresh and reselect.".into());
    let _registry = crate::store::DirectoryLock::Shared
        .acquire(root)
        .map_err(unavailable)?;
    let cfg = current(root, row).map_err(unavailable)?;
    let memberships = crate::group::memberships(root, cfg.id).map_err(unavailable)?;
    let mut summary = format!(
        "Workspace: {}\nSelections only, not verified backups.",
        cfg.id
    );
    if memberships.is_empty() {
        summary.push_str("\nNo local group memberships.");
    }
    for group in memberships {
        write!(
            summary,
            "\n{} · revision {}\n{}",
            group.name, group.revision, group.id
        )
        .unwrap();
    }
    Ok(summary)
}

fn channels(root: &Path, row: &Value) -> Result<String> {
    let cfg = current(root, row)
        .map_err(|_| crate::Error::Refused("Workspace changed; refresh and reselect".into()))?;
    let report = cfg
        .peers
        .channels(root, cfg.id, cfg.generation, &cfg.owner)
        .map_err(|_| {
            crate::Error::Refused("Check stopped state and approved peer settings".into())
        })?;
    Ok(report.to_string())
}

pub(super) fn show(root: &Path, selected: Option<&Value>, action: &str) -> Result<()> {
    let summary;
    let (title, content) = match (action, selected) {
        ("help", _) => ("Keys", HELP),
        ("resources", Some(row)) => {
            let cfg = current(root, row)?;
            let ws = root.join("workspaces").join(cfg.id.to_string());
            return crate::resource_view::show(&ws, &cfg);
        }
        ("plan", Some(row)) => loop {
            let (body, journal) = plan(
                root,
                row,
                "Cold open blocked. Esc, then r to review service routes.",
            )?;
            let Some(id) = journal else {
                return pager("Next open", &body);
            };
            if !read_page("Next open", &body, true)? {
                return Ok(());
            }
            let report = inspect_current(root, row, &id)?;
            pager("Next open / Current journal", &report)?;
        },
        ("settings", Some(row)) => {
            summary = settings(root, row)?;
            ("Settings", summary.as_str())
        }
        ("groups", Some(row)) => {
            summary = groups(root, row)?;
            ("Group memberships", summary.as_str())
        }
        ("channels", Some(row)) => {
            summary = channels(root, row)?;
            ("Peer channels", summary.as_str())
        }
        ("trials", Some(row)) => {
            summary = trials(root, row)?;
            ("Trials", summary.as_str())
        }
        ("transitions", Some(row)) => {
            summary = transitions(root, row)?;
            ("Transitions", summary.as_str())
        }
        ("sealed", Some(row)) => {
            summary = super::access::sealed(root, row)?;
            ("Sealed inputs", summary.as_str())
        }
        ("audit", Some(row)) => {
            summary = super::access::audit(root, row)?;
            ("Broker audit", summary.as_str())
        }
        ("routes", Some(row)) => {
            summary = super::access::review(root, row)?;
            ("Service routes", summary.as_str())
        }
        _ => return Ok(()),
    };
    pager(title, content)
}

pub(super) fn wrap<'text>(lines: &mut Vec<&'text str>, text: &'text str, width: usize) {
    for mut line in text.lines() {
        while let Some((end, _)) = line.char_indices().nth(width) {
            // Preserve whitespace in paths and labels. A single overwide ID
            // still has to split, but prose should break between words.
            let at = line[..end]
                .rfind(' ')
                .filter(|&n| n > 0)
                .map_or(end, |n| n + 1);
            lines.push(&line[..at]);
            line = &line[at..];
        }
        lines.push(line);
    }
}

pub(crate) fn pager(title: &str, content: &str) -> Result<()> {
    read_page(title, content, false).map(drop)
}

pub(super) fn read_page(title: &str, content: &str, journal: bool) -> Result<bool> {
    let mut offset = 0usize;
    let mut lines = Vec::new();
    let mut wrapped_at = 0;
    let mut pointer = None;
    loop {
        let (cols, rows) = terminal::size()?;
        let visible = cols >= 40 && rows >= 7;
        let width = usize::from(cols.saturating_sub(3)).max(1);
        let page = usize::from(rows.saturating_sub(4)).max(1);
        if visible && width != wrapped_at {
            lines.clear();
            wrap(&mut lines, content, width);
            wrapped_at = width;
        }
        let end = lines.len().saturating_sub(page);
        if visible {
            offset = offset.min(end);
        }
        if !visible || end == 0 {
            pointer = None;
        } else if pointer.is_none() {
            pointer = Some(super::Pointer::capture()?);
        }
        let mut out = io::stdout().lock();
        execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
        if !visible {
            write!(
                out,
                "{:.limit$}",
                "Resize · Esc back",
                limit = usize::from(cols.saturating_sub(1))
            )?;
        } else {
            writeln!(out, " BAY / {title}\r\n\r")?;
            for line in lines.iter().skip(offset).take(page) {
                writeln!(out, " {line}\r")?;
            }
            let hint = if journal { "J journal" } else { "j/k scroll" };
            write!(out, " {hint} · Esc back · {}/{}", offset + 1, end + 1)?;
        }
        out.flush()?;
        drop(out);
        let key = loop {
            let input = super::modal_event()?;
            match input {
                Event::Key(k) if k.kind == KeyEventKind::Press => break Some(k),
                Event::Resize(..) | Event::FocusLost => break None,
                Event::Mouse(m)
                    if pointer.is_some()
                        && m.modifiers.is_empty()
                        && (2..rows - 2).contains(&m.row)
                        && m.column < cols - 1 =>
                {
                    let next = match m.kind {
                        MouseEventKind::ScrollUp => offset.saturating_sub(1),
                        MouseEventKind::ScrollDown => (offset + 1).min(end),
                        _ => continue,
                    };
                    if next != offset {
                        if terminal::size()? == (cols, rows) {
                            offset = next;
                        }
                        break None;
                    }
                }
                _ => (),
            }
        };
        let Some(key) = key else { continue };
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(false),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Ok(false);
            }
            _ if !visible => continue,
            KeyCode::Char('J') if journal && (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                let (width, height) = terminal::size()?;
                if width >= 40 && height >= 7 {
                    return Ok(true);
                }
            }
            _ if terminal::size()? != (cols, rows) => continue,
            KeyCode::Up | KeyCode::Char('k') => offset = offset.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => offset += 1,
            KeyCode::PageUp => offset = offset.saturating_sub(page),
            KeyCode::PageDown => offset += page,
            KeyCode::Home => offset = 0,
            KeyCode::End => offset = end,
            _ => (),
        }
    }
}
