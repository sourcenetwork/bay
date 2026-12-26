use crate::{
    Result, actions,
    config::{self, Config},
    runtime, store,
};
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind},
    execute, terminal,
};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal},
    path::Path,
    thread,
};

mod access;
pub(crate) use access::{process_agent, readiness};
mod confirmation;
pub(crate) mod desktop;
mod details;
pub(crate) use details::pager;
mod exchange;
mod history;
mod launch;
mod palette;
mod pending;
mod refresh;
mod view;
use refresh::{Inventory, Monitor};

fn local(ws: &Path, cfg: &Config, live: bool) -> Value {
    let phase = if live {
        runtime::state(ws)
    } else {
        "unknown".into()
    };
    json!({"version":2,"id":cfg.id,"name":cfg.name,"phase":phase,"phase_observed":live,"barrier":cfg.barrier.kind,"image":cfg.barrier.image,"mode":cfg.workspace.mode,"network":cfg.network.mode,"binding":cfg.workspace.binding,"entry_kind":cfg.entry.kind,"generation":cfg.generation})
}

pub(crate) fn indicator(
    root: &Path,
    ws: &Path,
    cfg: &Config,
    git: bool,
    structured: bool,
) -> Result<()> {
    if structured {
        return actions::output(&indicator_snapshot(root, ws, cfg, git)?);
    }
    let mut row = local(ws, cfg, true);
    row["owner"] = cfg.owner.as_str().into();
    let phase = text(&row, "phase");
    let observation = git.then(|| git_observation(root, &row));
    let attention = if phase == "unknown" || exchange_block(ws, cfg, phase).is_some() {
        " | check status"
    } else {
        ""
    };
    current(root, &row)?;
    use std::fmt::Write;
    let mut label = crate::clients::tab_label(cfg);
    write!(label, " | {} | {phase}{attention}", cfg.barrier.kind).unwrap();
    if let Some((git, _)) = observation {
        write!(label, " | Git: {git}").unwrap();
    }
    println!("{label}");
    Ok(())
}

pub(crate) fn indicator_snapshot(root: &Path, ws: &Path, cfg: &Config, git: bool) -> Result<Value> {
    let mut row = local(ws, cfg, true);
    row["owner"] = cfg.owner.as_str().into();
    let phase = text(&row, "phase");
    let blocked = exchange_block(ws, cfg, phase).is_some();
    let settings = preference_state(root, ws, cfg);
    let guest = phase == "VM custody";
    let (state, report) = if !git {
        ("not_requested", Value::Null)
    } else if guest {
        ("guest_custody", Value::Null)
    } else if phase == "unknown" {
        ("unavailable", Value::Null)
    } else {
        match git_report(root, &row) {
            Ok(Some(report)) => {
                // The shared probe parser defaults to guest provenance.
                // This adapter only observes the local tree in isolation.
                let mut report = serde_json::to_value(report)?;
                report["source"] = "local".into();
                ("observed", report)
            }
            Ok(None) | Err(_) => ("unavailable", Value::Null),
        }
    };
    current(root, &row)?;
    require!(
        ws.join("machine.json").try_exists()? == guest,
        "Guest custody changed; refresh status"
    );
    // Only explicitly public indicator fields. The dashboard row and
    // full status include host paths, launch arguments and owner data.
    Ok(json!({
        "schema":1, "workspace_id":cfg.id, "generation":cfg.generation,
        "name":cfg.name, "mode":cfg.workspace.mode, "barrier":cfg.barrier.kind,
        "phase":phase, "settings_review":settings,
        "attention":phase == "unknown" || blocked || settings != "current",
        "exchange_blocked":blocked,
        "git_state":state, "git":report,
    }))
}

// Inspect only on explicit request, never on the dashboard refresh loop.
// A current preference lock says nothing about the bytes in the private home.
enum Managed {
    Unchecked,
    Verified,
    Conflict(String),
    Unavailable,
}

impl Managed {
    fn inspect(root: &Path, ws: &Path, cfg: &Config, phase: &str) -> Self {
        if phase != "stopped" || cfg.barrier.private_kernel() {
            return Self::Unchecked;
        }
        let Ok(_guard) = store::lock(ws) else {
            return Self::Unavailable;
        };
        if !config::load(root, ws)
            .is_ok_and(|now| now.generation == cfg.generation && now.owner == cfg.owner)
            || ["machine.json", "scope", "updating", "migrating"]
                .iter()
                .any(|file| !matches!(ws.join(file).try_exists(), Ok(false)))
        {
            return Self::Unavailable;
        }
        match bay_profiles::verify_pins(ws, &cfg.pins) {
            Ok(()) => Self::Verified,
            Err(bay_profiles::Error::Conflict(path)) => Self::Conflict(path),
            Err(_) => Self::Unavailable,
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Unchecked => "not_checked",
            Self::Verified => "verified",
            Self::Conflict(_) => "conflict",
            Self::Unavailable => "unavailable",
        }
    }

    fn blocked(&self) -> bool {
        matches!(self, Self::Conflict(_) | Self::Unavailable)
    }
}

pub(crate) fn describe(root: &Path, ws: &Path, cfg: &Config, json: bool, git: bool) -> Result<()> {
    let mut value = local(ws, cfg, true);
    if git {
        let observation = git_observation(root, &value);
        annotate_git(&mut value, observation);
    }
    let review = preference_state(root, ws, cfg);
    let notices = bay_profiles::source_notices(root, &cfg.profiles);
    value["settings_pending"] = (review != "current").into();
    value["settings_review"] = review.into();
    value["checkpoints"] = cfg.checkpoints.effective();
    value["lifecycle"] = cfg.shutdown_summary();
    value["entry_argv"] = json!(cfg.entry.projected_command(&cfg.barrier)?);
    value["cwd"] = cfg.entry.path()?.into();
    let phase = text(&value, "phase");
    let block = exchange_block(ws, cfg, phase);
    let managed = Managed::inspect(root, ws, cfg, phase);
    let routes = config::RouteCheck::inspect(ws, cfg, phase);
    value["decision"] = decision(phase, block.is_some(), &managed, &routes).into();
    value["required_routes"] = json!(routes);
    value["managed_files"] = managed.label().into();
    if let Managed::Conflict(path) = &managed {
        value["managed_conflict"] = path.as_str().into();
    }
    if let Some(message) = &block {
        value["exchange_block"] = message.as_str().into();
    }
    if json {
        value["source_notices"] = notices.into();
        return actions::output(&value);
    }
    println!(
        "{} · {} · {}\n{} · {} · {}\nEntry: {} · Preferences: {}",
        cfg.name,
        cfg.id,
        text(&value, "phase"),
        cfg.barrier.kind,
        cfg.workspace.label(),
        cfg.network.mode,
        cfg.entry.kind,
        text(&value, "settings_review")
    );
    println!("{}", cfg.checkpoints);
    if let Some(message) = routes.message() {
        println!("{message}");
        if routes.blocked() {
            println!("Cold open blocked. Check bay policy list --id {}", cfg.id);
        }
    }
    match managed {
        Managed::Conflict(path) if block.is_none() => println!(
            "Managed file conflict. Keep stopped. Preview if safe:\nbay profile repair ./{path} --id {} -n",
            cfg.id
        ),
        Managed::Unavailable => println!(
            "Cannot verify approved home files. Keep stopped and check the profile lock and workspace state."
        ),
        _ => (),
    }
    if let Some(message) = block {
        println!("{message}");
    }
    for notice in notices {
        println!("{notice}");
    }
    if git {
        println!("Git: {}", text(&value, "git"));
        if let Some(at) = value["git_observed_at"].as_str() {
            println!("Git observed: {at} · local only");
        }
    }
    Ok(())
}

// Explicit inspections only. Do not decode every workspace's reconciliation
// base on each background library refresh.
fn exchange_block(ws: &Path, cfg: &Config, phase: &str) -> Option<String> {
    if !cfg.workspace.exchange || phase != "stopped" {
        return None;
    }
    match bay_reconcile::ensure_ready(ws) {
        Ok(()) => None,
        Err(bay_reconcile::Error::Pending(id)) => Some(format!(
            "Exchange interrupted. Open blocked. Review: bay undo {id} --id {} -n",
            cfg.id
        )),
        Err(_) => {
            Some("Exchange journal unavailable. Open blocked. Check bay exchange receipts.".into())
        }
    }
}

fn decision(
    phase: &str,
    exchange_blocked: bool,
    managed: &Managed,
    routes: &config::RouteCheck,
) -> &'static str {
    match phase {
        _ if exchange_blocked => "reconcile_before_open",
        _ if managed.blocked() => "inspect_profiles_before_open",
        _ if routes.blocked() => "inspect_routes_before_open",
        "running" | "detached" => "attach_or_start_entry",
        "VM custody" => "verify_guest_before_reentry",
        "stopped" => "verify_before_cold_open",
        _ => "reconcile_before_open",
    }
}

fn preference_state(root: &Path, ws: &Path, cfg: &Config) -> &'static str {
    if !matches!(ws.join("updating").try_exists(), Ok(false)) {
        return "interrupted";
    }
    match config::pending(root, ws, cfg) {
        Ok(false) => "current",
        Ok(true) => "pending",
        Err(_) => "unavailable",
    }
}

fn rows(root: &Path, live: bool, git: bool, interactive: bool) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    for record in bay_core::list(root)? {
        let mut value = serde_json::to_value(&record)?;
        if git || interactive {
            let observation = bay_core::git::last_report(root, &record)
                .map(bay_core::git::Report::into_observation)
                .unwrap_or_else(|_| ("Git status unknown".into(), None));
            annotate_git(&mut value, observation);
        }
        items.push(value);
    }
    for ws in store::workspaces(root)? {
        let cfg = match config::load(root, &ws) {
            Ok(cfg) => cfg,
            Err(_) if interactive => {
                // Only the validated directory UUID is available. Do not infer a
                // name, binding, owner, runtime or Git root from a broken lock.
                store::owner(root)?;
                items.push(
                    json!({"version":2,"id":ws.file_name().unwrap().to_str().unwrap(),
                    "unavailable":true,"phase":"unknown","settings_review":"unavailable",
                    "git":"not inspected"}),
                );
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut value = local(&ws, &cfg, live);
        if interactive {
            value["settings_review"] = preference_state(root, &ws, &cfg).into();
            value["exchange"] = cfg.workspace.exchange.into();
            value["owner"] = cfg.owner.into();
        }
        if git {
            let observation = git_observation(root, &value);
            annotate_git(&mut value, observation);
        }
        items.push(value);
    }
    Ok(items)
}
fn text<'row>(row: &'row Value, key: &str) -> &'row str {
    row[key].as_str().unwrap_or("—")
}
fn name(row: &Value) -> &str {
    row["name"].as_str().unwrap_or_else(|| text(row, "id"))
}
fn line(row: &Value) -> String {
    if row["unavailable"] == true {
        return format!("Unavailable · {} · check bay.lock", text(row, "id"));
    }
    let mode = if row["mode"] == "original" {
        "Process · Live"
    } else if row["barrier"] == "fullvm" {
        "Full VM · Draft"
    } else if row["barrier"] == "microvm" {
        "microVM · Draft"
    } else if row["barrier"] == "gvisor" {
        "gVisor · Draft"
    } else if row["barrier"] == "container" {
        "Container · Draft"
    } else if row["version"] == 2 {
        "Process · Draft"
    } else {
        "microVM"
    };
    format!(
        "{:<21} {:<17} {:<10} {:<10} {}",
        name(row),
        mode,
        text(row, "phase"),
        text(row, "network"),
        text(row, "git")
    )
}

pub(crate) fn list(root: &Path, args: &[String]) -> Result<()> {
    require!(
        args.iter()
            .all(|v| matches!(v.as_str(), "--json" | "--git" | "--runtime")),
        "list [--json] [--runtime] [--git]"
    );
    let json = args.iter().any(|s| s == "--json");
    let git = args.iter().any(|s| s == "--git");
    if json && !git && store::workspaces(root)?.is_empty() {
        println!("{}", serde_json::to_string(&bay_core::list(root)?)?);
        return Ok(());
    }
    let live = !json || git || args.iter().any(|s| s == "--runtime");
    let items = rows(root, live, git, false)?;
    if json {
        println!("{}", serde_json::to_string(&items)?);
    } else {
        for row in &items {
            println!("{}", line(row))
        }
    }
    Ok(())
}

// Modal views read directly, outside Monitor. Do not pass background input
// back to the next screen or let a review survive losing focus.
fn modal_event() -> Result<Event> {
    let event = event::read()?;
    if event == Event::FocusLost {
        while event::read()? != Event::FocusGained {}
    }
    Ok(event)
}

struct Pointer;

impl Pointer {
    fn capture() -> Result<Self> {
        let guard = Self;
        execute!(io::stdout(), event::EnableMouseCapture)?;
        Ok(guard)
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), event::DisableMouseCapture);
    }
}

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            event::DisableFocusChange,
            event::DisableBracketedPaste,
            cursor::Show,
            terminal::LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

fn current(root: &Path, row: &Value) -> Result<Config> {
    let base = root.join("workspaces");
    store::private(&base)?;
    let ws = base.join(text(row, "id"));
    store::private(&ws)?;
    let cfg = config::load(root, &ws)?;
    require!(
        row["generation"] == cfg.generation
            && row["name"] == cfg.name
            && row.get("owner").is_none_or(|owner| owner == &cfg.owner),
        "Workspace changed; review the refreshed row"
    );
    Ok(cfg)
}

type Observation = (String, Option<String>);

fn annotate_git(row: &mut Value, (label, at): Observation) {
    row["git"] = label.into();
    row["git_observed_at"] = at.into();
}

fn git_observation(root: &Path, row: &Value) -> Observation {
    observe(root, row).unwrap_or_else(|_| ("unknown".into(), None))
}

fn observe(root: &Path, row: &Value) -> Result<Observation> {
    Ok(match git_report(root, row)? {
        Some(report) => report.into_observation(),
        None => ("guest holds latest files · stop to inspect".into(), None),
    })
}

fn git_report(root: &Path, row: &Value) -> Result<Option<bay_core::git::Report>> {
    let cfg = current(root, row)?;
    let ws = root.join("workspaces").join(text(row, "id"));
    if ws.join("machine.json").try_exists()? {
        return Ok(None);
    }
    let report = crate::git::observe(&ws, cfg.workspace.original())?;
    current(root, row)?;
    require!(!ws.join("machine.json").try_exists()?, "guest started");
    Ok(Some(report))
}

struct PriorSearch {
    query: String,
    identity: Option<(Value, Value)>,
}

#[derive(Default)]
struct Filters {
    phase: usize,
    mode: usize,
    barrier: usize,
}

impl Filters {
    const PHASES: [&str; 6] = [
        "all",
        "running",
        "detached",
        "stopped",
        "attention",
        "retired",
    ];
    const MODES: [&str; 3] = ["all", "copy", "original"];
    const BARRIERS: [&str; 6] = ["all", "process", "container", "gvisor", "microvm", "fullvm"];

    fn attention(row: &Value) -> bool {
        matches!(text(row, "phase"), "unknown" | "failed" | "maintenance")
            || matches!(
                text(row, "settings_review"),
                "pending" | "unavailable" | "interrupted"
            )
    }

    fn matches(&self, row: &Value) -> bool {
        let phase = match Self::PHASES[self.phase] {
            "all" => true,
            "attention" => Self::attention(row),
            status => row["phase"] == status,
        };
        let barrier = if row["version"] == 2 {
            text(row, "barrier")
        } else {
            "microvm"
        };
        phase
            && (self.mode == 0 || row["mode"] == Self::MODES[self.mode])
            && (self.barrier == 0 || barrier == Self::BARRIERS[self.barrier])
    }

    fn cycle(&mut self, key: char) {
        match key {
            'f' => self.phase = (self.phase + 1) % Self::PHASES.len(),
            'm' => self.mode = (self.mode + 1) % Self::MODES.len(),
            'v' => self.barrier = (self.barrier + 1) % Self::BARRIERS.len(),
            _ => unreachable!(),
        }
    }
}

impl std::fmt::Display for Filters {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.phase == 0 && self.mode == 0 && self.barrier == 0 {
            return Ok(());
        }
        write!(
            f,
            "  f:{} m:{} v:{}",
            Self::PHASES[self.phase],
            ["all", "Draft", "Live"][self.mode],
            Self::BARRIERS[self.barrier]
        )
    }
}

#[derive(Default)]
struct Selection {
    index: Option<usize>,
    filters: Filters,
    query: String,
    save_review: Option<String>,
    label: Option<String>,
}

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
enum Field {
    Name,
    Id,
    Entry,
}

impl Field {
    fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Id => "ID",
            Self::Entry => "Entry",
        }
    }

    fn value(self, row: &Value) -> Option<&str> {
        row[match self {
            Self::Name => "name",
            Self::Id => "id",
            Self::Entry => "entry_kind",
        }]
        .as_str()
    }
}

struct Hit {
    field: Field,
    index: usize,
    start: usize,
}

impl Hit {
    fn matched<'rows>(&self, items: &'rows [Value], len: usize) -> &'rows str {
        if len == 0 {
            return "";
        }
        let field = self.field.value(&items[self.index]).unwrap();
        &field[self.start..self.start + len]
    }
}

impl Selection {
    fn find(&self, row: &Value, exact_id: bool) -> Option<(Field, usize)> {
        if !self.filters.matches(row) {
            return None;
        }
        if self.query.is_empty() {
            return Some((Field::Name, 0));
        }
        // Never select a name containing the requested UUID, even if missing.
        if exact_id {
            return (text(row, "id") == self.query).then_some((Field::Id, 0));
        }
        [Field::Name, Field::Id, Field::Entry]
            .into_iter()
            .find_map(|field| {
                let start = field
                    .value(row)?
                    .as_bytes()
                    .windows(self.query.len())
                    .position(|part| part.eq_ignore_ascii_case(self.query.as_bytes()))?;
                Some((field, start))
            })
    }

    fn matches(&self, row: &Value) -> bool {
        self.find(row, uuid::Uuid::try_parse(&self.query).is_ok())
            .is_some()
    }

    fn hits<'rows>(&'rows self, items: &'rows [Value]) -> impl Iterator<Item = Hit> + 'rows {
        let exact_id = uuid::Uuid::try_parse(&self.query).is_ok();
        items.iter().enumerate().filter_map(move |(index, row)| {
            let (field, start) = self.find(row, exact_id)?;
            Some(Hit {
                field,
                index,
                start,
            })
        })
    }

    fn results(&self, items: &[Value], out: &mut Vec<Hit>) {
        out.clear();
        out.extend(self.hits(items));
        if !self.query.is_empty() {
            out.sort_unstable_by_key(|hit| (hit.field, hit.index));
        }
    }

    // Only an operator edit (not a reload) may move to the first search result.
    fn filter(&mut self, items: &[Value]) {
        if self.index.is_none_or(|i| !self.matches(&items[i])) {
            self.index = self
                .hits(items)
                .min_by_key(|hit| hit.field)
                .map(|hit| hit.index);
        }
    }
}

fn snapshot(
    root: &Path,
    destination: &launch::Destination,
    inventory: &mut Inventory,
    selection: &mut Selection,
    notice: &mut String,
) -> Result<&'static str> {
    terminal::enable_raw_mode()?;
    let _screen = Screen;
    execute!(
        io::stdout(),
        terminal::EnterAlternateScreen,
        cursor::Hide,
        event::EnableBracketedPaste,
        event::EnableFocusChange
    )?;
    let action = thread::scope(|scope| {
        let mut monitor = Monitor::new(scope, root);
        choose(
            root,
            destination,
            inventory,
            selection,
            notice,
            &mut monitor,
        )
    })?;
    // Join the Git observer before opening any writer lock. A concurrently
    // spawned helper can inherit a flock until exec, even with CLOEXEC.
    if action == "peer-pending" {
        *notice = pending::review(root, &inventory.items[selection.index.unwrap()])
            .unwrap_or_else(|e| format!("Peer queue: {}", e.to_string().escape_debug()));
    }
    if action == "receipts" {
        *notice =
            exchange::show(root, &inventory.items[selection.index.unwrap()]).unwrap_or_else(|e| {
                format!("Exchange review failed: {}", e.to_string().escape_debug())
            });
    }
    if matches!(
        action,
        "plan"
            | "help"
            | "routes"
            | "audit"
            | "sealed"
            | "channels"
            | "groups"
            | "transitions"
            | "trials"
            | "settings"
            | "resources"
    ) {
        let selected = selection.index.map(|index| &inventory.items[index]);
        *notice = match details::show(root, selected, action) {
            Ok(()) => String::new(),
            Err(e) => format!("Preview unavailable: {}", e.to_string().escape_debug()),
        };
    }
    if matches!(action, "apply" | "absorb") {
        let row = &inventory.items[selection.index.unwrap()];
        let ws = root.join("workspaces").join(text(row, "id"));
        let source = if action == "apply" {
            bay_reconcile::Source::Draft
        } else {
            bay_reconcile::Source::Host
        };
        *notice = history::apply::review(root, row, &ws, source, None)
            .unwrap_or_else(|e| format!("{action} failed: {}", e.to_string().escape_debug()));
    }
    if action == "history" {
        *notice = match history::show(root, &inventory.items[selection.index.unwrap()]) {
            Ok(()) => String::new(),
            Err(e) => format!("History unavailable: {}", e.to_string().escape_debug()),
        };
    }
    Ok(action)
}

fn invoke(root: &Path, row: &Value, action: &str, selection: &Selection) -> Result<()> {
    require!(row["unavailable"] != true, "Workspace settings unavailable");
    let mut args = if action == "checkpoint-stop" {
        vec!["stop".into(), "--checkpoint".into()]
    } else {
        vec![action.into()]
    };
    if row["version"] == 2 {
        let cfg = current(root, row)?;
        let ws = root.join("workspaces").join(text(row, "id"));
        require!(
            row["phase"] != "unknown" && row["phase"] == runtime::state(&ws),
            "Workspace state changed or unknown; review the refreshed row"
        );
        if action == "rename" {
            let label = selection
                .label
                .as_ref()
                .ok_or_else(|| crate::Error::Refused("Missing reviewed name".into()))?;
            args.push(label.clone());
            return actions::stopped_at(root, &ws, &args, Some(cfg.generation), None);
        }
        if matches!(action, "checkpoint" | "stop" | "checkpoint-stop") {
            let hash = selection.save_review.as_deref().ok_or_else(|| {
                crate::Error::Refused("Checkpoint impact unknown; inspect History first".into())
            })?;
            if action == "checkpoint" {
                if let Some(label) = &selection.label {
                    args.extend(["--label".into(), label.clone()]);
                }
                return actions::manual_save(root, &ws, &cfg, &args, false, Some(hash));
            }
            if cfg.barrier.private_kernel() || ws.join("machine.json").try_exists()? {
                return crate::machine::handle(root, &ws, &cfg, &args, Some(hash));
            }
            return runtime::client(&ws, &cfg, &format!("reviewed {hash} {action}"));
        }
        require!(
            matches!(action, "open" | "start" | "watch"),
            "Unknown terminal action"
        );
        if cfg.barrier.private_kernel() {
            require!(action != "watch", "VM Draft does not support Watch");
            return crate::machine::handle(root, &ws, &cfg, &args, None);
        }
        crate::terminal_action(root, &ws, &cfg, action)
    } else {
        let project = bay_core::resolve(root, Some(text(row, "id")))?;
        require!(
            row["owner"] == project.owner
                && row["generation"] == project.generation
                && row["vm"] == project.vm
                && row["phase"] == project.phase,
            "Workspace changed; review the refreshed row"
        );
        crate::vm(root, args, &project.id)
    }
}

fn initial(items: &[Value], explicit: Option<&str>) -> Result<Option<usize>> {
    // An unreadable registration could own a closer binding or the same name.
    // Only a deliberate UUID or row choice is unambiguous.
    if items.iter().any(|row| row["unavailable"] == true) {
        let Some(id) = explicit else { return Ok(None) };
        require!(
            items.iter().any(|row| row["id"] == id),
            "Incomplete inventory; use a full workspace UUID"
        );
    }
    if let Some(id) = explicit {
        let mut matches = items
            .iter()
            .enumerate()
            .filter(|(_, row)| row["id"] == id || name(row) == id);
        let first = matches
            .next()
            .ok_or_else(|| crate::Error::Refused("No such workspace".into()))?;
        require!(
            matches.next().is_none(),
            "Ambiguous selection; specify a unique ID"
        );
        return Ok(Some(first.0));
    }
    let cwd = std::env::current_dir()?.canonicalize()?;
    let mut closest = None;
    let mut depth = 0;
    for (i, row) in items.iter().enumerate() {
        let Some(binding) = row["binding"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if row["phase"] == "retired" || !cwd.starts_with(binding) {
            continue;
        }
        let count = Path::new(binding).components().count();
        match count.cmp(&depth) {
            std::cmp::Ordering::Greater => {
                closest = Some(i);
                depth = count;
            }
            std::cmp::Ordering::Equal => closest = None,
            std::cmp::Ordering::Less => (),
        }
    }
    Ok(if depth == 0 {
        (!items.is_empty()).then_some(0)
    } else {
        closest
    })
}

fn create_from_folder(root: &Path) -> Result<Option<uuid::Uuid>> {
    require!(
        crate::workspace::select(root, None, false)?.is_none(),
        "This folder already has a binding. Use bay enroll for a separate workspace."
    );
    match bay_core::resolve(root, None) {
        Err(bay_core::Error::Unbound) => crate::workspace::guided_folder(root, true),
        Ok(_) => Err(crate::Error::Refused(
            "This folder already has a VM binding".into(),
        )),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn browse(root: &Path, args: &[String]) -> Result<()> {
    let options = launch::Options::parse(args)?;
    require!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "bay -i needs a terminal; use bay list"
    );
    let mut inventory = Inventory::read(root)?;
    let mut selection = Selection {
        index: initial(&inventory.items, options.id.as_deref())?,
        ..Selection::default()
    };
    if options.plain || std::env::var_os("TERM").is_some_and(|term| term == "dumb") {
        return details::plain::browse(root, inventory, selection);
    }
    let destination = options.destination();
    let mut notice = String::new();
    loop {
        let action = snapshot(
            root,
            &destination,
            &mut inventory,
            &mut selection,
            &mut notice,
        )?;
        if action == "quit" {
            return Ok(());
        }
        if action == "updates" {
            let row = &inventory.items[selection.index.unwrap()];
            notice = match review_updates(root, row) {
                Ok(true) => "Preferences adopted · still stopped · review service grants".into(),
                Ok(false) => "No preferences adopted".into(),
                Err(err) => format!("Review failed: {}", err.to_string().escape_debug()),
            };
            inventory.replace(Inventory::read(root), &mut selection, true);
            continue;
        }
        if matches!(action, "new" | "empty") {
            let created = if action == "empty" {
                crate::workspace::guided_empty(root)
            } else {
                create_from_folder(root)
            };
            inventory.replace(Inventory::read(root), &mut selection, true);
            notice = match created {
                Ok(Some(id)) => {
                    let id = id.to_string();
                    selection = Selection {
                        index: inventory.items.iter().position(|row| row["id"] == id),
                        ..Selection::default()
                    };
                    format!("Created {id} · not started")
                }
                Ok(None) => "Creation cancelled".into(),
                Err(e) => format!("Cannot create: {}", e.to_string().escape_debug()),
            };
            continue;
        }
        if !matches!(
            action,
            "plan"
                | "help"
                | "routes"
                | "audit"
                | "sealed"
                | "transitions"
                | "trials"
                | "groups"
                | "channels"
                | "peer-pending"
                | "settings"
                | "history"
                | "apply"
                | "absorb"
                | "receipts"
                | "resources"
        ) {
            notice.clear();
            let row = &inventory.items[selection.index.unwrap()];
            if let Err(e) = invoke(root, row, action, &selection) {
                let reason = e.to_string();
                let summary = match action {
                    "stop" | "checkpoint-stop"
                        if matches!(
                            e,
                            crate::Error::StopUnconfirmed | crate::Error::StopSuperseded { .. }
                        ) =>
                    {
                        "Check History"
                    }
                    "stop" | "checkpoint-stop" => "Stop failed · check status before retrying",
                    "checkpoint" => "Save failed · check history before retrying",
                    _ => "Action failed",
                };
                notice = format!("{summary}: {}", reason.escape_debug());
            } else if action == "rename" {
                selection.query.clear();
                notice = format!("Renamed · ID unchanged: {}", text(row, "id"));
            }
        }
        inventory.replace(Inventory::read(root), &mut selection, true);
    }
}

fn review_updates(root: &Path, row: &Value) -> Result<bool> {
    let cfg = current(root, row)?;
    let ws = root.join("workspaces").join(cfg.id.to_string());
    require!(
        row["phase"] == "stopped" && runtime::state(&ws) == "stopped",
        "Stop the workspace before adopting preferences"
    );
    require!(
        io::stderr().is_terminal(),
        "Interactive review needs a terminal"
    );
    eprintln!(
        "Bay {} / {} · Full review shows arguments and paths in terminal scrollback.",
        cfg.name, cfg.id
    );
    Ok(crate::workspace::offer(root, &ws, &cfg)?.is_some())
}

fn rename_prompt(root: &Path, row: &Value) -> Result<Option<String>> {
    require!(
        row["phase"] == "stopped",
        "Stop the workspace before renaming"
    );
    let mut cfg = current(root, row)?;
    let Some(next) = history::prompt(
        "Rename workspace",
        &format!("Keep ID {} and all history.", cfg.id),
        "New name",
    )?
    else {
        return Ok(None);
    };
    require!(next != cfg.name, "Choose a different name");
    cfg.name = next;
    cfg.validate()?;
    crate::workspace::unique(root, &cfg.name, Some(cfg.id))?;
    Ok(Some(cfg.name))
}

fn save_effect(
    root: &Path,
    row: &Value,
    op: &str,
    label: Option<&str>,
) -> Result<(String, String, bool)> {
    let cfg = current(root, row)?;
    let ws = root.join("workspaces").join(text(row, "id"));
    let named = label.map(|label| format!("checkpoint {label}"));
    let (mut hash, next) = actions::save_review(&ws, &cfg, named.as_deref().unwrap_or(op))?;
    let mut occupancy = String::new();
    let mut clients = false;
    if op != "checkpoint"
        && !cfg.barrier.private_kernel()
        && matches!(row["phase"].as_str(), Some("running" | "detached"))
    {
        let reply = runtime::request(&mut runtime::connect(&ws)?, "stop-census")?;
        let census: runtime::StopCensus = serde_json::from_str(&reply)?;
        hash.push(':');
        hash.push_str(&census.revision);
        occupancy = format!("\n{census}");
        clients = census.other_clients();
    }
    let Some(next) = next else {
        return Ok((
            hash,
            format!("No Stop checkpoint. Current durable files remain.{occupancy}"),
            clients,
        ));
    };
    let actions::SaveImpact { next, space } = next;
    let mut summary = match next.expiring.as_slice() {
        [] => "No expiry by count".into(),
        [id] => format!("Would expire by count: {id}"),
        ids => format!("Would expire {} by count, oldest: {}", ids.len(), ids[0]),
    };
    if let Some(bytes) = next.byte_budget {
        summary.push_str(&format!("; {bytes}-byte budget may expire more"));
    }
    let cause = if op == "checkpoint" {
        "Manual save"
    } else {
        "One Stop checkpoint"
    };
    let mut effect = format!("{cause} · {summary} (estimate){occupancy}");
    if cfg.checkpoints.include_session && matches!(cfg.entry.kind.as_str(), "omp" | "pi") {
        effect.push_str(&format!(
            "\nEncrypted conversation if available. Attachments: {}. Private notes: {}.",
            cfg.checkpoints.include_attachments, cfg.checkpoints.include_private_notes
        ));
    }
    if !next.expiring_sessions.is_empty() {
        effect.push_str(&format!(
            "\r\n Encrypted sessions expiring by count: {}. Cancel to review in History.",
            next.expiring_sessions.len()
        ));
    }
    if space.low() {
        let inodes = space
            .available_inodes
            .map_or_else(|| "unknown".into(), |n| n.to_string());
        effect.push_str(&format!(
            "\r\n Low checkpoint space: {} bytes, {inodes} inodes available. Confirm to save anyway.",
            space.available_bytes
        ));
    }
    Ok((hash, effect, clients))
}

fn choose(
    root: &Path,
    destination: &launch::Destination,
    inventory: &mut Inventory,
    selection: &mut Selection,
    notice: &mut String,
    monitor: &mut Monitor<'_, '_>,
) -> Result<&'static str> {
    let mut view = view::View::new();
    let mut filtered = Vec::new();
    let mut pending: Option<&'static str> = None;
    let mut effect = String::new();
    let mut clients = false;
    let mut prior_search: Option<PriorSearch> = None;
    loop {
        if pending.is_none() {
            monitor.advance(inventory, selection)?;
        }
        let items = &inventory.items;
        view.size = terminal::size()?;
        let compact = view.compact();
        if compact {
            pending = None;
            selection.save_review = None;
        }
        selection.results(items, &mut filtered);
        let pos = filtered
            .iter()
            .position(|hit| Some(hit.index) == selection.index);
        let selected = pos.map(|p| &items[filtered[p].index]);
        if let Some(op) = pending.take() {
            let row = selected.unwrap();
            if confirmation::review(
                row,
                op,
                selection.label.as_deref(),
                &effect,
                clients,
                inventory,
                monitor,
            )? {
                return Ok(op);
            }
            selection.save_review = None;
            selection.label = None;
            continue;
        }
        if monitor.visible() {
            view.draw(
                inventory,
                selection,
                &filtered,
                pos,
                notice,
                prior_search.is_some(),
            )?;
        }
        let event = monitor.read(inventory, false)?;
        if event.is_some() || !monitor.visible() {
            view.invalidate();
        }
        let Some(Event::Key(key)) = event else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        if key.modifiers.contains(event::KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok("quit");
        }
        if !monitor.visible() {
            if prior_search.is_none() && key.code == KeyCode::Char('q') {
                return Ok("quit");
            }
            continue;
        }
        let key = if prior_search.is_none()
            && key.code == KeyCode::Char(':')
            && (key.modifiers - event::KeyModifiers::SHIFT).is_empty()
        {
            let target = launch::Hint::new(destination, root, selected);
            let Some(key) = palette::show(inventory, selected, notice, monitor, target)? else {
                continue;
            };
            key
        } else {
            key
        };
        if prior_search.is_none()
            && matches!(
                key.code,
                KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::Esc
                    | KeyCode::Char('/' | 'j' | 'k' | 'f' | 'm' | 'v')
            )
        {
            notice.clear();
        }
        if prior_search.is_some() {
            match key.code {
                KeyCode::Esc => {
                    let prior = prior_search.take().unwrap();
                    selection.query = prior.query;
                    selection.index = prior.identity.and_then(|(id, owner)| {
                        items.iter().position(|row| {
                            row["id"] == id && row["owner"] == owner && selection.matches(row)
                        })
                    });
                    continue;
                }
                KeyCode::Enter => {
                    prior_search = None;
                    continue;
                }
                KeyCode::Backspace => {
                    selection.query.pop();
                }
                KeyCode::Char(c) if !c.is_control() => selection.query.push(c.to_ascii_lowercase()),
                _ => continue,
            }
            selection.filter(items);
            continue;
        }
        let rust = selected.is_some_and(|row| row["version"] == 2);
        selection.label = None;
        match key.code {
            KeyCode::Char('q') => return Ok("quit"),
            KeyCode::Char('R') => {
                notice.clear();
                monitor.reload(inventory, selection)?;
                continue;
            }
            KeyCode::Char('?') => return Ok("help"),
            KeyCode::Char('!') if inventory.warning().is_some() || !notice.is_empty() => {
                let text = inventory
                    .warning()
                    .unwrap_or(notice)
                    .escape_debug()
                    .to_string();
                details::pager("Last notice", &text)?;
                continue;
            }
            KeyCode::Char('/') => {
                let identity = selected.map(|row| (row["id"].clone(), row["owner"].clone()));
                prior_search = Some(PriorSearch {
                    query: std::mem::take(&mut selection.query),
                    identity,
                });
            }
            KeyCode::Esc => {
                selection.query.clear();
                selection.filters = Filters::default();
            }
            KeyCode::Char(c @ ('f' | 'm' | 'v')) if key.modifiers.is_empty() => {
                selection.filters.cycle(c);
                selection.filter(items);
            }
            KeyCode::Char('E')
                if !compact
                    && (key.modifiers - event::KeyModifiers::SHIFT).is_empty()
                    && inventory.warning().is_none() =>
            {
                return Ok("empty");
            }
            KeyCode::Char('n')
                if !compact && key.modifiers.is_empty() && inventory.warning().is_none() =>
            {
                return Ok("new");
            }
            _ if filtered.is_empty() => (),
            KeyCode::Home => selection.index = Some(filtered[0].index),
            KeyCode::End => selection.index = filtered.last().map(|hit| hit.index),
            KeyCode::Up | KeyCode::Char('k') => {
                let index = pos.map_or(filtered.len() - 1, |p| p.saturating_sub(1));
                selection.index = Some(filtered[index].index);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let index = pos.map_or(0, |p| (p + 1).min(filtered.len() - 1));
                selection.index = Some(filtered[index].index);
            }
            _ if inventory.warning().is_some() || pos.is_none() => (),
            _ if selected.is_some_and(|row| row["unavailable"] == true) => (),
            KeyCode::Char('p') => return Ok("plan"),
            KeyCode::Char('z') if rust && key.modifiers.is_empty() => return Ok("resources"),
            KeyCode::Char('r') if key.modifiers.is_empty() => return Ok("routes"),
            KeyCode::Char('A')
                if rust && (key.modifiers - event::KeyModifiers::SHIFT).is_empty() =>
            {
                return Ok("audit");
            }
            KeyCode::Char('K')
                if rust && (key.modifiers - event::KeyModifiers::SHIFT).is_empty() =>
            {
                return Ok("sealed");
            }
            KeyCode::Char('T')
                if rust && (key.modifiers - event::KeyModifiers::SHIFT).is_empty() =>
            {
                return Ok("transitions");
            }
            KeyCode::Char('G')
                if rust && (key.modifiers - event::KeyModifiers::SHIFT).is_empty() =>
            {
                return Ok("groups");
            }
            KeyCode::Char('t') if rust && key.modifiers.is_empty() => return Ok("trials"),
            KeyCode::Char('o') if rust && key.modifiers.is_empty() => return Ok("channels"),
            KeyCode::Char('O')
                if rust && !compact && (key.modifiers - event::KeyModifiers::SHIFT).is_empty() =>
            {
                return Ok("peer-pending");
            }
            KeyCode::Char('i') if rust && key.modifiers.is_empty() => return Ok("settings"),
            KeyCode::Char('e') if rust && key.modifiers.is_empty() => return Ok("receipts"),
            _ if compact => (),
            KeyCode::Enter => pending = Some("open"),
            KeyCode::Char('u') if rust && key.modifiers.is_empty() => return Ok("updates"),
            KeyCode::Char(c @ ('H' | 'F'))
                if rust && (key.modifiers - event::KeyModifiers::SHIFT).is_empty() =>
            {
                *notice =
                    launch::review(destination, root, selected.unwrap(), c, inventory, monitor)?;
                // Keep the same visibility state if review lost terminal focus.
                view.invalidate();
                continue;
            }
            KeyCode::Char('N') if rust => match rename_prompt(root, selected.unwrap()) {
                Ok(Some(name)) => {
                    selection.label = Some(name);
                    pending = Some("rename");
                }
                Ok(None) => *notice = "Rename cancelled".into(),
                Err(e) => *notice = format!("Cannot rename: {}", e.to_string().escape_debug()),
            },
            KeyCode::Char('s') => pending = Some("start"),
            KeyCode::Char('S') => pending = Some("stop"),
            KeyCode::Char('c') => pending = Some("checkpoint"),
            KeyCode::Char('l') if rust && key.modifiers.is_empty() => match history::label() {
                Ok(Some(label)) if label.len() <= 512 => {
                    selection.label = Some(label);
                    pending = Some("checkpoint");
                }
                Ok(Some(_)) => {
                    *notice = "Label too long for review; shorten it or use the CLI".into()
                }
                Ok(None) => *notice = "Cancelled".into(),
                Err(e) => *notice = e.to_string().escape_debug().to_string(),
            },
            KeyCode::Char('C') if rust => pending = Some("checkpoint-stop"),
            KeyCode::Char('w') => pending = Some("watch"),
            KeyCode::Char('h') if rust => return Ok("history"),
            KeyCode::Char('a') if rust => return Ok("apply"),
            KeyCode::Char('b') if rust => return Ok("absorb"),
            _ => (),
        }
        effect.clear();
        clients = false;
        selection.save_review = None;
        if let Some(op @ ("stop" | "checkpoint-stop" | "checkpoint")) = pending {
            let row = selected.unwrap();
            if row["version"] == 2 {
                match save_effect(root, row, op, selection.label.as_deref()) {
                    Ok((hash, summary, affected)) => {
                        clients = affected;
                        selection.save_review = Some(hash);
                        effect = summary;
                    }
                    Err(error) => {
                        pending = None;
                        *notice =
                            format!("Review unavailable: {}", error.to_string().escape_debug());
                    }
                }
            }
        }
    }
}
