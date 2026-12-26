use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Parser, ValueEnum};
use serde::Serialize;

use crate::diff::Diffs;
use crate::review::{Action, Choice, Direction, Plan, Request};
use crate::store::Store;
use crate::tree::Image;
use crate::{Error, Pair, Result, transaction};

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Command {
    Apply,
    Absorb,
    Resolve,
    Undo,
}

#[derive(Parser)]
#[command(name = "bay", no_binary_name = true)]
struct Args {
    command: Command,
    receipt: Option<String>,
    #[arg(short = 'n', long, conflicts_with = "confirm")]
    dry_run: bool,
    /// Show local file contents as a bounded, escaped text diff.
    #[arg(long, requires = "dry_run", conflicts_with = "confirm")]
    diff: bool,
    #[arg(long)]
    json: bool,
    #[arg(long, conflicts_with_all = ["path", "from", "undo", "receipt", "choice", "direction", "save_as"])]
    confirm: Option<String>,
    #[arg(long)]
    path: Vec<String>,
    #[arg(long)]
    from: Option<String>,
    #[arg(long, conflicts_with_all = ["path", "from", "receipt"])]
    undo: Option<String>,
    #[arg(long)]
    direction: Option<Direction>,
    #[arg(long)]
    choice: Option<Choice>,
    #[arg(long)]
    save_as: Option<String>,
    #[arg(long, conflicts_with = "confirm")]
    merge_dir: Option<std::path::PathBuf>,
}

impl Args {
    fn request(mut self, store: &Store) -> Result<Request> {
        if self.merge_dir.is_some() != (self.choice == Some(Choice::Merge)) {
            return Err(Error::Unsafe(
                "only --choice merge requires --merge-dir DIR",
            ));
        }
        if self.command != Command::Resolve
            && (self.direction.is_some() || self.choice.is_some() || self.save_as.is_some())
            || self.command != Command::Undo && self.receipt.is_some()
            || self.from.is_some()
                && self.command != Command::Apply
                && !(self.command == Command::Resolve && self.direction == Some(Direction::Apply))
        {
            return Err(Error::Unsafe("option not valid for this transfer command"));
        }
        let direction = match self.command {
            Command::Apply => Direction::Apply,
            Command::Absorb => Direction::Absorb,
            Command::Undo => {
                if !self.path.is_empty() || self.undo.is_some() {
                    return Err(Error::Unsafe("use undo RECEIPT"));
                }
                let receipt = self
                    .receipt
                    .ok_or(Error::Unsafe("undo requires a receipt ID"))?;
                let direction = store.plan(&receipt)?.request.direction;
                self.undo = Some(receipt);
                direction
            }
            Command::Resolve => {
                if self.undo.is_some()
                    || self.choice.is_some()
                        && (self.path.len() != 1 || self.path[0].ends_with('/'))
                    || self.save_as.is_some() != (self.choice == Some(Choice::Both))
                {
                    return Err(Error::Unsafe(
                        "resolve requires one exact --path per choice; only --choice both requires --save-as",
                    ));
                }
                self.direction.ok_or(Error::Unsafe(
                    "choose --direction apply (Draft to host) or absorb (host to Draft)",
                ))?
            }
        };
        Ok(Request {
            direction,
            from: self.from.filter(|id| id != "current"),
            paths: self.path,
            choice: self.choice,
            save_as: self.save_as,
            merge_dir: self.merge_dir,
            undo: self.undo,
        })
    }
}

const CONSENT: &str = "Confirm only after stopping host writers and watchers. Confirmation approves every listed write, including deletions, automation and local-only files. Changes may be visible individually.";
const TTL: u64 = 900;

#[derive(Serialize)]
struct Preview<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    selected_draft: Option<crate::SelectedDraft<'a>>,
    plan_id: Option<&'a str>,
    confirm_with: &'a str,
    writes: usize,
    undo_bytes: u64,
    stage_bytes: u64,
    warning: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    diff: Option<Diffs<'a>>,
    #[serde(flatten)]
    plan: &'a Plan,
}

pub(crate) fn now() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Unsafe("invalid operator clock"))?
        .as_secs())
}

pub(crate) fn describe(file: Option<&Image>) -> String {
    match file {
        Some(file) => format!(
            "{} bytes {:04o} sha256:{}",
            file.bytes, file.mode, file.sha256
        ),
        None => "absent".into(),
    }
}

impl Preview<'_> {
    fn print(&self, json: bool) -> Result<()> {
        let mut out = io::stdout().lock();
        if json {
            serde_json::to_writer(&mut out, self)?;
            writeln!(out)?;
            return Ok(());
        }
        if let Some(draft) = &self.selected_draft {
            writeln!(out, "Selected Draft: {} ({})", draft.name, draft.id)?;
            if let Some(warning) = draft.shared_source_warning() {
                writeln!(out, "{warning}")?;
            }
        }
        let plan = self.plan;
        let direction = plan.request.direction;
        let destination = match direction {
            Direction::Apply => &plan.host,
            Direction::Absorb => &plan.draft,
        };
        if let Some(id) = &plan.request.undo {
            writeln!(out, "Undo {} {id} → {destination:?}", direction.command())?;
        } else {
            match direction {
                Direction::Apply => {
                    if let Some(id) = &plan.request.from {
                        writeln!(
                            out,
                            "Apply · checkpoint {id:?} → Host {:?} · current Draft unchanged",
                            plan.host
                        )?;
                    } else {
                        writeln!(out, "Apply · Draft {:?} → Host {:?}", plan.draft, plan.host)?;
                    }
                }
                Direction::Absorb => writeln!(
                    out,
                    "Absorb · Host {:?} → Draft {:?}",
                    plan.host, plan.draft
                )?,
            }
        }
        if !plan.entries.is_empty() {
            if self.diff.is_some() {
                writeln!(out, "Local text diff (escaped): - destination / + incoming")?;
            } else {
                writeln!(
                    out,
                    "Contents hidden. Use --dry-run --diff to show local text changes."
                )?;
            }
        }
        for (index, row) in plan.entries.iter().enumerate() {
            let warning = if row.automation_or_executable {
                " [automation/executable]"
            } else {
                ""
            };
            writeln!(out, "  {:?} {:?}{warning}", row.action, row.path)?;
            if let Some(incoming) = &plan.incoming {
                writeln!(
                    out,
                    "    original source: {}; incoming is staged result in {:?}",
                    describe(Some(incoming)),
                    plan.request.merge_dir.as_ref().unwrap()
                )?;
            }
            writeln!(
                out,
                "    base: {}; destination: {}; incoming: {}",
                describe(row.base.as_ref()),
                describe(row.before.as_ref()),
                describe(row.source.as_ref())
            )?;
            if let Some(file) = self.diff.as_ref().and_then(|diff| diff.files.get(index)) {
                for line in file.text.lines() {
                    writeln!(out, "    | {line}")?;
                }
            }
        }
        if let Some(diff) = &self.diff {
            if diff.omitted > 0 {
                writeln!(
                    out,
                    "Diff omitted for {} more paths; select them with --path.",
                    diff.omitted
                )?;
            }
        }
        for path in &plan.excluded {
            writeln!(out, "  Excluded {path:?}")?;
        }
        if let Some(id) = self.plan_id {
            writeln!(
                out,
                "{} write{} · {} bytes staged · {} bytes for undo",
                self.writes,
                if self.writes == 1 { "" } else { "s" },
                self.stage_bytes,
                self.undo_bytes
            )?;
            write!(
                out,
                "{}\nReview valid for 15 minutes: bay {}",
                self.warning, self.confirm_with
            )?;
            if let Some(draft) = &self.selected_draft {
                write!(out, " --id {}", draft.id)?;
            }
            writeln!(out, " --confirm {id}")?;
        } else if plan
            .entries
            .iter()
            .any(|row| row.action == Action::Conflict)
        {
            writeln!(
                out,
                "Blocked by conflicts. Review with bay resolve{} --direction {} --path FILE --choice source|destination|both|merge (both needs --save-as PATH; merge needs --merge-dir DIR).",
                self.selected_draft
                    .as_ref()
                    .map_or_else(String::new, |d| format!(" --id {}", d.id)),
                direction.command()
            )?;
        } else if plan
            .entries
            .iter()
            .any(|row| row.action == Action::RequiresExactPath)
        {
            writeln!(
                out,
                "Blocked: name additions, deletions and automation explicitly with --path FILE."
            )?;
        } else {
            writeln!(out, "Nothing to {}.", self.confirm_with)?;
        }
        Ok(())
    }
}

fn receipt(
    id: &str,
    plan: &Plan,
    already_committed: bool,
    json: bool,
    policy: Option<&dyn crate::BeforeWrite>,
) -> Result<()> {
    let mut out = io::stdout().lock();
    if json {
        serde_json::to_writer(
            &mut out,
            &serde_json::json!({"receipt": id, "direction": plan.request.direction,
            "undo_of": plan.request.undo, "already_committed": already_committed}),
        )?;
        writeln!(out)?;
    } else {
        let status = if already_committed {
            "Already committed"
        } else {
            "Committed"
        };
        writeln!(out, "{status}. Receipt: {id}")?;
        if plan.recovery {
            writeln!(
                out,
                "Recovery complete. Review a fresh transfer before retrying."
            )?;
        } else {
            write!(out, "Review reversal: bay undo {id}")?;
            if let Some(draft) = policy.and_then(|p| p.draft_id()) {
                write!(out, " --id {draft}")?;
            }
            writeln!(out, " --dry-run")?;
        }
    }
    Ok(())
}

fn confirmation(plan: &Plan) -> &'static str {
    if plan.request.undo.is_some() {
        "undo"
    } else {
        plan.request.direction.command()
    }
}

fn prompt(verb: &str, count: usize) -> Result<bool> {
    let phrase = format!("{verb} {count}");
    eprint!("Type {phrase:?} to confirm, or enter to cancel: ");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim() == phrase)
}

pub(crate) fn run(
    ws: &Path,
    host: &Path,
    args: &[String],
    policy: Option<&dyn crate::BeforeWrite>,
) -> Result<Option<String>> {
    let mut args = Args::try_parse_from(args)?;
    let (store, mut state) = Store::load(ws)?;
    if state.host != host {
        return Err(Error::Unsafe("unapproved host path"));
    }
    // A review belongs to this locked workspace, not to the shared host.
    // Reject a foreign ID even if another Draft currently holds the host lock.
    let confirmed = args
        .confirm
        .take()
        .map(|id| store.plan(&id).map(|plan| (id, plan)))
        .transpose()?;
    let mut pair = Pair::open(ws, host).map_err(|error| {
        let paths = confirmed
            .as_ref()
            .map_or(&args.path, |(_, plan)| &plan.request.paths);
        if let [path] = paths.as_slice() {
            if matches!(error, Error::HostBusy(_))
                && path.len() <= 256
                && crate::tree::validate(path).is_ok()
            {
                return Error::Path(path.clone(), Box::new(error));
            }
        }
        error
    })?;
    pair.revalidate(&state)?;
    let json = args.json;
    let (id, plan) = if let Some((id, plan)) = confirmed {
        let command = match args.command {
            Command::Apply => "apply",
            Command::Absorb => "absorb",
            Command::Undo => "undo",
            Command::Resolve => return Err(Error::Unsafe("resolve is review-only")),
        };
        if command != confirmation(&plan)
            && !(plan.request.undo.is_some() && command == plan.request.direction.command())
        {
            return Err(Error::Unsafe("wrong command for this plan"));
        }
        if state.receipts.contains_key(&id) {
            receipt(&id, &plan, true, json, policy)?;
            return Ok(None);
        }
        pair.select(&plan.request, policy)?;
        (id, plan)
    } else {
        let interactive = !args.dry_run
            && args.command != Command::Resolve
            && !json
            && io::stdin().is_terminal()
            && io::stdout().is_terminal();
        let show_diff = args.diff;
        let request = args.request(&store)?;
        pair.select(&request, policy)?;
        let plan = Plan::build(&pair, &state, &store, request, now()?)?;
        let id = if plan.executable() {
            Some(store.remember(&plan)?)
        } else {
            None
        };
        let mut preview = Preview {
            selected_draft: policy.and_then(|policy| policy.selected_draft()),
            plan_id: id.as_deref(),
            confirm_with: confirmation(&plan),
            writes: 0,
            undo_bytes: 0,
            stage_bytes: 0,
            warning: CONSENT,
            diff: show_diff
                .then(|| Diffs::new(&pair, &store, &plan))
                .transpose()?,
            plan: &plan,
        };
        for row in plan.entries.iter().filter(|e| e.writes()) {
            preview.writes += 1;
            preview.undo_bytes += row.before.as_ref().map_or(0, |i| i.bytes);
            preview.stage_bytes += row.source.as_ref().map_or(0, |i| i.bytes);
        }
        preview.print(json)?;
        let writes = preview.writes;
        let Some(id) = id else { return Ok(None) };
        if !interactive || !prompt(confirmation(&plan), writes)? {
            return Ok(None);
        }
        (id, plan)
    };
    if !plan.executable()
        || !matches!(now()?.checked_sub(plan.issued), Some(0..=TTL))
        || plan != Plan::build(&pair, &state, &store, plan.request.clone(), plan.issued)?
    {
        return Err(Error::Stale);
    }
    if let Some(policy) = policy {
        policy.capture(plan.request.direction.command(), &id)?;
        if !matches!(now()?.checked_sub(plan.issued), Some(0..=TTL))
            || plan != Plan::build(&pair, &state, &store, plan.request.clone(), plan.issued)?
        {
            return Err(Error::Stale);
        }
    }
    transaction::execute(&pair, &mut state, &store, &id, &plan)?;
    receipt(&id, &plan, false, json, policy)?;
    Ok((plan.request.direction == Direction::Apply && plan.request.undo.is_none()).then_some(id))
}
