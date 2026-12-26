use super::{current, history::review_key, text};
use crate::{Error, Result, actions, config::Config, runtime};
use bay_reconcile::Receipt;
use crossterm::{
    cursor,
    event::KeyCode,
    execute,
    terminal::{self, Clear, ClearType},
};
use serde_json::Value;
use std::{
    io::{self, Write},
    path::Path,
};

fn receipt_id(out: &mut impl Write, width: u16, label: &str, id: &str) -> Result<()> {
    if label.len() + id.len() + 1 < usize::from(width) {
        writeln!(out, " {label}{id}\r")?;
    } else {
        let (first, second) = id.split_at(32);
        writeln!(
            out,
            " {label}{first}\r\n {:pad$}{second}\r",
            "",
            pad = label.len()
        )?;
    }
    Ok(())
}

pub(super) fn show(root: &Path, row: &Value) -> Result<String> {
    let cfg = current(root, row)?;
    let ws = root.join("workspaces").join(text(row, "id"));
    let records = actions::exchange_receipts(root, &ws, &cfg, None)?;
    if records.is_empty() {
        return Ok("No committed or pending exchanges".into());
    }
    let mut index = 0;
    loop {
        let size = terminal::size()?;
        require!(
            size.0 >= 60 && size.1 >= 12,
            "Enlarge terminal or use bay exchange receipts"
        );
        let record = &records[index];
        let blocked = !cfg.workspace.exchange
            || record.recovery
            || record.reversed_by.is_some()
            || (records[0].pending && index != 0);
        let mut out = io::stdout().lock();
        execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
        writeln!(
            out,
            " BAY / Exchange receipts  {}/{}\r",
            index + 1,
            records.len()
        )?;
        writeln!(out, " Draft ID: {}\r", cfg.id)?;
        writeln!(out, " Local records only. No file comparison or write.\r")?;
        let label = if record.pending {
            "Interrupted"
        } else if record.reversed_by.is_some() {
            "Reversed"
        } else if record.recovery {
            "Recovery committed"
        } else {
            "Committed"
        };
        writeln!(
            out,
            " {label} / {} / {} planned write{}\r",
            record.direction,
            record.writes,
            if record.writes == 1 { "" } else { "s" }
        )?;
        receipt_id(&mut out, size.0, "", &record.id)?;
        if let Some(id) = &record.undo_of {
            receipt_id(&mut out, size.0, "Undo of: ", id)?;
        }
        if let Some(id) = &record.reversed_by {
            receipt_id(&mut out, size.0, "Reversed by: ", id)?;
        }
        let hint = if !cfg.workspace.exchange {
            "Exchange disabled"
        } else if record.recovery {
            "Recovery complete; review a fresh transfer"
        } else if record.reversed_by.is_some() {
            "Already reversed"
        } else if blocked {
            "Recover the interrupted transfer first"
        } else if record.pending {
            "u review recovery of interrupted transfer"
        } else {
            "u review Undo"
        };
        writeln!(out, " {hint}\r")?;
        write!(out, " j/k select / Esc back")?;
        out.flush()?;
        drop(out);
        match review_key(size)? {
            Some(KeyCode::Down | KeyCode::Char('j')) => index = (index + 1).min(records.len() - 1),
            Some(KeyCode::Up | KeyCode::Char('k')) => index = index.saturating_sub(1),
            Some(KeyCode::Home) => index = 0,
            Some(KeyCode::End) => index = records.len() - 1,
            Some(KeyCode::Char('u')) if !blocked => return undo(root, row, &ws, &cfg, record),
            Some(KeyCode::Esc | KeyCode::Char('q')) | None => return Ok(String::new()),
            _ => (),
        }
    }
}

fn undo(root: &Path, row: &Value, ws: &Path, cfg: &Config, record: &Receipt) -> Result<String> {
    let host = cfg
        .workspace
        .source
        .as_deref()
        .ok_or_else(|| Error::Refused("No host destination".into()))?;
    let plan = {
        let _lock = runtime::offline(ws)?;
        current(root, row)?;
        bay_reconcile::review_undo(ws, host, &record.id)?
    };
    require!(
        record.pending == plan.recovery && record.direction == plan.direction,
        "Exchange changed; refresh first"
    );
    if !approve(cfg, host, record, &plan)? {
        return Ok("Cancelled".into());
    }
    actions::stopped_at(
        root,
        ws,
        &["undo".into(), "--confirm".into(), plan.id.clone()],
        Some(cfg.generation),
        None,
    )?;
    Ok(format!("Undo committed. Receipt: {}", plan.id))
}

// File names have already been escaped. Keep digests intact when wrapping
// both forward and reverse reviews on standard-width terminals.
pub(super) fn wrap<'a>(lines: impl Iterator<Item = &'a str>, width: u16) -> Result<Vec<&'a str>> {
    let cols = usize::from(width - 2);
    let mut rows = Vec::new();
    for mut line in lines {
        require!(line.is_ascii(), "Cannot render transfer review safely");
        while line.len() > cols {
            let at = line
                .find(" sha256:")
                .filter(|&n| n > 0 && n <= cols)
                .unwrap_or(cols);
            rows.push(&line[..at]);
            line = &line[at..];
        }
        rows.push(line);
    }
    Ok(rows)
}

fn approve(
    cfg: &Config,
    host: &Path,
    record: &Receipt,
    plan: &bay_reconcile::UndoReview,
) -> Result<bool> {
    let size @ (width, height) = terminal::size()?;
    require!(width >= 60 && height >= 12, "Enlarge terminal before Undo");
    let destination = if plan.direction == "apply" {
        "HOST"
    } else {
        "DRAFT"
    };
    let mut body = format!(
        "HOST: {}\nReceipt: {}\nStop external writers and watchers. No Git push.\n",
        host.as_os_str().as_encoded_bytes().escape_ascii(),
        record.id
    );
    if cfg.checkpoints.before(plan.direction) {
        body.push_str("Pre-write save enabled. Rolling checkpoints may expire.\n");
    }
    if plan.recovery {
        body.push_str("Recover interrupted transfer. Already original files stay untouched.\n");
    }
    if plan.changes.is_empty() {
        body.push_str("Clear pending journal only. No files to replace.\n");
    }
    for change in &plan.changes {
        body.push_str(change);
        body.push('\n');
    }
    body.push_str("Review: ");
    body.push_str(&plan.id);
    let lines = wrap(body.lines(), width)?;
    let pages = lines.chunks(usize::from(height - 5));
    let mut index = 0;
    let mut out = io::stdout().lock();
    loop {
        execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
        writeln!(
            out,
            " BAY / Undo {}  {}/{}\r",
            plan.direction,
            index + 1,
            pages.len()
        )?;
        if width < 70 {
            writeln!(
                out,
                " Destination: {destination}\r\n Draft ID: {}\r",
                cfg.id
            )?;
        } else {
            writeln!(out, " Destination: {destination} / Draft ID: {}\r", cfg.id)?;
        }
        for line in pages.clone().nth(index).unwrap() {
            writeln!(out, " {line}\r")?;
        }
        let last = index + 1 == pages.len();
        let prompt = if last {
            "U confirm Undo"
        } else {
            "Page Down to review more"
        };
        write!(out, " {prompt} / Esc cancels")?;
        out.flush()?;
        match review_key(size)? {
            Some(KeyCode::PageDown) if !last => index += 1,
            Some(KeyCode::PageUp) if index > 0 => index -= 1,
            Some(KeyCode::Char('U')) if last => return Ok(true),
            _ => return Ok(false),
        }
    }
}
