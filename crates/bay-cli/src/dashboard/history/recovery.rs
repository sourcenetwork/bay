use super::{KeyCode, current, review_key, terminal};
use crate::{Result, actions, runtime};
use bay_history::{Point, Preview};
use crossterm::{
    cursor, execute,
    terminal::{Clear, ClearType},
};
use serde_json::Value;
use std::{
    io::{self, Write},
    path::Path,
};

fn comparison_size() -> Result<(u16, u16)> {
    let size @ (width, height) = terminal::size()?;
    require!(
        width >= 60 && height >= 12,
        "Enlarge to 60x12 for comparison"
    );
    Ok(size)
}

fn display(
    target: &str,
    source: &str,
    plan: &Preview,
    approval: Option<&actions::RestoreReview>,
) -> Result<bool> {
    let (width, height) = comparison_size()?;
    let cols = usize::from(width - 1);
    // Keep the destination warning on every page. Long source and target
    // names are reviewed in full before the first changed path.
    let long_target = target.len() > cols;
    let long_source = source.len() + 18 > cols;
    let header = if long_source {
        "selected checkpoint or receipt"
    } else {
        source
    };
    let warning = if long_target {
        " LIVE: replace host folder. Stop external writers first."
    } else {
        target
    };
    // At 60x12: header, destination, scope, optional save, two digest
    // lines, counts, two path rows, prompt and two spare terminal rows.
    let page = usize::from(height - 10);
    let mut out = io::stdout().lock();
    let save = approval.and_then(|review| review.before_save.as_ref());
    let expiring = save.into_iter().flat_map(|save| {
        save.expiring.iter().map(|id| {
            let label = if save.expiring_sessions.contains(id) {
                "EXPIRE + session"
            } else {
                "EXPIRE by count"
            };
            (label, id)
        })
    });
    let fields = [
        ("SOURCE", source, long_source),
        ("TARGET", target, long_target),
    ]
    .into_iter()
    .filter(|(_, _, show)| *show)
    .map(|(kind, value, _)| format!(" {kind}  {value}"));
    let changes = expiring
        .chain(
            [
                ("ADD", &plan.added),
                ("REMOVE", &plan.removed),
                ("CHANGE", &plan.modified),
            ]
            .into_iter()
            .flat_map(|(kind, paths)| paths.iter().map(move |p| (kind, p))),
        )
        .map(|(kind, path)| format!(" {kind}  {}", path.escape_default()));
    let mut paths = fields.chain(changes).peekable();
    let mut offset = 0;
    loop {
        execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
        if let Some(review) = approval {
            writeln!(out, " BAY / Restore / {header}\r\n{warning}\r")?;
            writeln!(
                out,
                " Project only. No private home, session or Git push.\r"
            )?;
            if let Some(save) = save {
                match save.byte_budget {
                    Some(bytes) => writeln!(out, " Save first. {bytes} B cap may expire more.\r")?,
                    None => writeln!(
                        out,
                        " Pre-restore save. Expiring by count: {}\r",
                        save.expiring.len()
                    )?,
                }
            }
            if review.plan_id.len() + 9 > cols {
                let (left, right) = review.plan_id.split_at(32);
                writeln!(out, " Review: {left}\r\n         {right}\r")?;
            } else {
                writeln!(out, " Review: {}\r", review.plan_id)?;
            }
        } else {
            writeln!(out, " BAY / Compare / {header}\r\n{warning}\r")?;
            writeln!(
                out,
                " Read only. Includes Git metadata. No Apply or Restore.\r"
            )?;
        }
        writeln!(
            out,
            " +{} added  -{} removed  ~{} changed\r",
            plan.added.len(),
            plan.removed.len(),
            plan.modified.len()
        )?;
        for _ in 0..page {
            let Some(line) = paths.peek() else { break };
            let prefix = if offset == 0 { "" } else { "   | " };
            // All variable fields are escaped ASCII, including Live paths.
            let end = line.len().min(offset + cols - prefix.len());
            writeln!(out, "{prefix}{}\r", &line[offset..end])?;
            if end == line.len() {
                paths.next();
                offset = 0;
            } else {
                offset = end;
            }
        }
        let more = paths.peek().is_some();
        let prompt = if more {
            "Space next page / other keys return"
        } else if approval.is_some() {
            "Y confirm restore / any other key cancels"
        } else {
            "Any key returns"
        };
        writeln!(out, " {prompt}\r")?;
        out.flush()?;
        let key = review_key((width, height))?;
        if !more || key != Some(KeyCode::Char(' ')) {
            return Ok(approval.is_some() && !more && key == Some(KeyCode::Char('Y')));
        }
    }
}

pub(super) fn compare(ws: &Path, point: &Point, parent: bool) -> Result<()> {
    let guard = runtime::inspect_stopped(ws)?;
    let (plan, label) = if parent {
        let comparison = bay_history::parent_diff(ws, &point.id)?;
        (
            comparison.changes,
            format!(" Parent {} -> selected", comparison.parent),
        )
    } else {
        (
            bay_history::saved_diff(ws, &point.id, None, false)?,
            " Saved host -> saved Draft".into(),
        )
    };
    require!(
        plan.manifest_sha256 == point.manifest_sha256,
        "Checkpoint changed; reload first"
    );
    drop(guard);
    display(&label, &point.id, &plan, None)?;
    Ok(())
}

pub(super) fn choose_path(title: &str, effect: &str) -> Result<Option<String>> {
    prompt(title, effect, "Project-relative path")
}

pub(in crate::dashboard) fn prompt(
    title: &str,
    effect: &str,
    field: &str,
) -> Result<Option<String>> {
    let heading = format!("BAY / {title}\n{effect}\n{field}. Enter previews / Esc cancels");
    input(terminal::size()?, &heading)
}

pub(super) fn input((width, height): (u16, u16), heading: &str) -> Result<Option<String>> {
    require!(
        width >= 60 && height >= 6,
        "Enlarge terminal for text entry"
    );
    let mut lines = Vec::new();
    super::super::details::wrap(&mut lines, heading, usize::from(width - 3));
    require!(
        lines.len() + 2 <= usize::from(height),
        "Enlarge terminal for text entry"
    );
    let mut input = String::new();
    let mut overflow = false;
    let mut out = io::stdout().lock();
    loop {
        execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
        for line in &lines {
            writeln!(out, " {line}\r")?;
        }
        // Keep consuming text inside this modal. An overflow must never turn
        // the tail of a path or label into library shortcuts.
        let room = usize::from(width - 8);
        let escaped = input.escape_default();
        let skip = escaped.clone().count().saturating_sub(room);
        if overflow {
            write!(out, " Input too long. Esc or Enter cancels.")?;
        } else if skip > 0 {
            write!(out, " > ...")?;
            for ch in escaped.skip(skip) {
                write!(out, "{ch}")?;
            }
        } else {
            write!(out, " > {escaped}")?;
        }
        out.flush()?;
        match review_key((width, height))? {
            Some(code) => match code {
                KeyCode::Enter if !overflow && !input.is_empty() => return Ok(Some(input)),
                KeyCode::Esc | KeyCode::Enter => return Ok(None),
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(c) if !c.is_control() => {
                    overflow |= input.len() + c.len_utf8() > 4096;
                    if !overflow {
                        input.push(c);
                    }
                }
                _ => return Ok(None),
            },
            None => return Ok(None),
        }
    }
}

pub(super) fn review(
    root: &Path,
    row: &Value,
    ws: &Path,
    point: &Point,
    operation: char,
) -> Result<String> {
    comparison_size()?;
    let undo = operation == 'u';
    let path = if operation == 't' {
        let Some(path) = choose_path(
            "Restore one file or directory",
            "Exact replacement. Later additions inside the selection disappear.",
        )?
        else {
            return Ok(" Cancelled".into());
        };
        Some(path)
    } else {
        None
    };
    let (cfg, id, review) = {
        let _guard = runtime::offline(ws)?;
        let cfg = current(root, row)?;
        if undo {
            let receipt = bay_history::receipts(ws)?
                .into_iter()
                .next()
                .ok_or_else(|| crate::Error::Refused("No restore receipt".into()))?;
            let review = actions::RestoreReview::undo(ws, &cfg, &receipt)?;
            (cfg, receipt.id, review)
        } else {
            actions::check_protection(ws, point)?;
            let review = actions::RestoreReview::restore(ws, &cfg, &point.id, path.as_deref())?;
            require!(
                review.changes.manifest_sha256 == point.manifest_sha256,
                "Checkpoint changed; reload before restore"
            );
            (cfg, point.id.clone(), review)
        }
    };
    let plan = &review.changes;
    if plan.before_sha256 == plan.after_sha256 {
        return Ok(" Already matches checkpoint".into());
    }
    let target = match cfg.workspace.original() {
        Some(path) => format!(
            " LIVE: replace host folder \"{}\". Stop external writers first.",
            path.as_os_str().as_encoded_bytes().escape_ascii()
        ),
        None => " DRAFT: replace private project. Host folder untouched.".into(),
    };
    let source = if undo {
        format!("Undo receipt {id}")
    } else if let Some(scope) = &path {
        format!("Checkpoint {id} / {}", scope.escape_default())
    } else {
        format!("Checkpoint {id}")
    };
    if !display(&target, &source, plan, Some(&review))? {
        return Ok(" Cancelled".into());
    }
    let mut args = vec!["restore".into()];
    if undo {
        args.push("--undo".into());
    }
    args.push(id);
    let status = if let Some(scope) = path {
        args.extend(["--path".into(), scope]);
        " Restored path"
    } else if undo {
        " Undid restore"
    } else {
        " Restored project"
    };
    args.extend(["--confirm".into(), review.plan_id]);
    actions::stopped(root, ws, &args)?;
    Ok(status.into())
}
