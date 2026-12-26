pub(super) mod apply;
mod budget;
mod conversation;
pub(super) use conversation::confirm_pages;
mod recovery;
mod reset;
mod save;
pub(super) use recovery::prompt;

pub(super) fn label() -> Result<Option<String>> {
    recovery::prompt(
        "Name checkpoint",
        "Save workspace files and, if enabled, the selected conversation.",
        "Label",
    )
}
use super::{current, details::pager, modal_event, name, text};
use crate::Result;
use bay_history::Point;
use crossterm::{
    cursor,
    event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind},
    execute,
    terminal::{self, Clear, ClearType},
};
use serde_json::Value;
use std::{
    fmt::Write as _,
    io::{self, Write},
    path::Path,
};
use time::OffsetDateTime;

pub(super) fn review_key(size: (u16, u16)) -> Result<Option<KeyCode>> {
    loop {
        match modal_event()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let plain = (key.modifiers - KeyModifiers::SHIFT).is_empty();
                return Ok((plain && terminal::size()? == size).then_some(key.code));
            }
            Event::Resize(..) | Event::Paste(_) | Event::FocusLost => return Ok(None),
            _ => (),
        }
    }
}

fn change_pin(root: &Path, row: &Value, ws: &Path, point: &Point) -> Result<String> {
    let crate::actions::PinReview {
        plan_id: hash,
        expire: expired,
        expiring_details,
        ..
    } = {
        let _guard = crate::runtime::offline(ws)?;
        let cfg = current(root, row)?;
        crate::actions::pin_review(ws, &cfg, &point.id, !point.pinned, Some(point))?
    };
    let (verb, effect) = match (point.pinned, point.protected) {
        (true, true) => ("unpin", "Remove the pin. This point stays protected."),
        (true, false) => ("unpin", "Return this point to rolling retention."),
        (false, _) => ("pin", "Exempt from rolling expiry. Still uses disk space."),
    };
    let size = terminal::size()?;
    let mut lines = vec![
        format!("Bay: {}", point.workspace),
        format!("Checkpoint: {}", point.id),
        format!("Checkpoints expiring now: {}", expired.len()),
    ];
    budget::losses(&mut lines, size.0, &expired, &expiring_details);
    lines.push(format!("Review: {hash}"));
    if !conversation::confirm_with_key(size, "History", verb, effect, &lines, 'y')? {
        return Ok(" Cancelled".into());
    }
    match crate::actions::stopped(
        root,
        ws,
        &[
            "checkpoint".into(),
            verb.into(),
            point.id.clone(),
            "--confirm".into(),
            hash,
        ],
    ) {
        Ok(()) => Ok(format!(" Saved: {verb} {}", point.id)),
        Err(crate::Error::History(bay_history::Error::Cleanup(_))) => {
            Ok(format!(" Saved: {verb}. Cleanup pending."))
        }
        Err(error) => Err(error),
    }
}

fn storage(ws: &Path, stopped: bool) -> Result<Option<KeyCode>> {
    let usage = bay_history::try_usage(ws)?;
    let details = usage.storage.expect("usage includes the storage inventory");
    let budget = usage
        .max_storage
        .map_or_else(|| "unlimited".into(), |n| n.to_string());
    let inodes = details
        .available_inodes
        .map_or_else(|| "unknown".into(), |n| n.to_string());
    let size @ (width, height) = terminal::size()?;
    require!(
        width >= 60 && height >= 12,
        "Enlarge terminal for storage details"
    );
    let mut out = io::stdout().lock();
    execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
    writeln!(
        out,
        " BAY / History / Storage (bytes)  Cleanup pending: {}\r",
        details.cleanup_pending
    )?;
    writeln!(out, " Logical checkpoint data: {}\r", usage.logical_bytes)?;
    writeln!(
        out,
        " Points with encrypted sessions: {}\r",
        usage.session_points
    )?;
    writeln!(out, " Retention: {} / {budget}\r", usage.charged_bytes)?;
    writeln!(
        out,
        " Protected + pinned minimum: {}\r",
        details.protected_and_pinned_bytes
    )?;
    writeln!(
        out,
        " Rolling only: {} (not free space)\r",
        details.rolling_only_bytes
    )?;
    // Leave room for two 20-digit counters in the narrow layout.
    let gap = if width < 66 { "\r\n   " } else { " " };
    writeln!(
        out,
        " Undo only: {}{gap}({} receipts)\r",
        details.undo_only_bytes, details.receipts
    )?;
    writeln!(
        out,
        " History blocks on disk: {}\r",
        details.allocated_bytes
    )?;
    writeln!(
        out,
        " Filesystem available: {} bytes\r\n Available inodes: {inodes}\r",
        usage.available_bytes
    )?;
    let actions = if stopped {
        "Any key returns except: L budget  Z reset"
    } else {
        "Any key returns. Editing requires a stopped Bay."
    };
    write!(out, " {actions}")?;
    out.flush()?;
    drop(out);
    Ok(match review_key(size)? {
        Some(code @ KeyCode::Char('L' | 'Z')) if stopped => Some(code),
        _ => None,
    })
}

fn verify(root: &Path, row: &Value, ws: &Path, point: &Point) -> Result<()> {
    let _guard = crate::runtime::history_reader(ws)?;
    current(root, row).map_err(|_| {
        crate::Error::Refused("Workspace changed or unavailable. Refresh the list.".into())
    })?;
    Ok(point.verify_selected(ws)?)
}

fn inspect_occupied(root: &Path, row: &Value, ws: &Path, id: &str) -> Result<()> {
    let read = || -> Result<Value> {
        let _guard = crate::runtime::inspect_stopped(ws)?;
        let cfg = current(root, row)?;
        if cfg.workspace.exchange {
            bay_reconcile::ensure_ready(ws)?;
        }
        crate::actions::inspect_entry(ws, &cfg, id)
    };
    let content = match read() {
        Ok(report) => format!(
            "Journal: {id}\nRecorded stop reason: {}\nSelection unchanged. Notes and files not checked.\nNot proof of an exact import.\n\n{}",
            report["recorded_stop_reason"].as_str().unwrap_or("unknown"),
            serde_json::to_string_pretty(&report["inventory"])?
        ),
        Err(_) => {
            "Journal unavailable. Preserve existing data and check the stopped Bay before retrying."
                .into()
        }
    };
    pager("Restore / Existing journal", &content)
}

fn inherited(root: &Path, row: &Value, ws: &Path, verify: bool) -> Result<String> {
    let _lock = crate::store::lock(ws)?;
    let cfg = current(root, row)?;
    require!(
        !ws.join("machine.json").try_exists()?,
        "Stop the guest before inspecting ancestry"
    );
    require!(
        ws.join("fork.json").try_exists()?,
        "No inherited history for this workspace"
    );
    let old = crate::fork::ancestor(ws)?;
    let source = old.file_name().unwrap().to_string_lossy();
    if verify {
        let count = bay_history::verify_all(&old)?;
        return Ok(format!(
            "Source: {source}\nVerified inherited checkpoints: {count}\nIncludes saved objects and Undo data. Conversations were not decrypted.\nCurrent workspace files and local checkpoints were not checked."
        ));
    }
    let points = bay_history::list(&old)?;
    let mut out = format!(
        "Source: {source}\nRead-only · {} inherited checkpoints · metadata only\nOutside local retention. Return to History and press V to verify.\n\
         Extract separately: bay ancestry --id {} POINT --out EMPTY_PRIVATE_DIR\n",
        points.len(),
        cfg.id
    );
    for point in points {
        writeln!(
            out,
            "\n{} | {} | {} | {} bytes{}",
            point.id.escape_default(),
            point.cause.escape_default(),
            point.coverage.escape_default(),
            point.logical_bytes,
            if point.session {
                " | encrypted session"
            } else {
                ""
            }
        )
        .unwrap();
        if let Some(label) = point.label {
            writeln!(out, "Label: {}", label.escape_default()).unwrap();
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Cause,
    Protected,
    Pinned,
    Beginning,
    Manual,
    Automatic,
    Sessions,
    Issues,
}

impl Filter {
    fn includes(self, candidate: &Point, selected: &Point) -> bool {
        match self {
            Self::All => true,
            Self::Cause => candidate.cause == selected.cause,
            Self::Protected => candidate.protected,
            Self::Pinned => candidate.pinned,
            Self::Beginning => candidate.cause == "beginning",
            Self::Manual => candidate.cause == "manual",
            Self::Automatic => candidate.automatic(),
            Self::Sessions => candidate.session,
            Self::Issues => candidate.session_issue.is_some(),
        }
    }
}

fn help(root: &Path, row: &Value, ws: &Path, point: &Point) -> Result<()> {
    let mut keys = String::from(
        "j/k, arrows or wheel   Move between checkpoints.\n\
         Home/End        First or last visible match.\n\
         Click a row     Select only. Moving the pointer never changes the target.\n\
         PgUp/PgDn       Move one page.\n\
         Enter           Details, Unix seconds and full notice.\n\
         R               Reload, keeping the selected point.\n\
         s               Inspect storage and retention.\n\
         Esc or q        Back to the library.\n\n\
         Press the same filter again to show all.\n\
         f   Same event as the selected checkpoint.\n\
         P   Protected now. B shows Beginning if retained.\n\
         I   Pinned points, including a pinned protected point.\n\
         m   Manual saves. g shows event saves, including Stop and matched Apply.\n\
         S   Checkpoints with encrypted conversations.\n\
         !   Conversation capture issues.\n",
    );
    if row["phase"] == "stopped" {
        let cfg = current(root, row)?;
        keys.push_str(
            "\nSome reviews need a larger terminal.\n\
             c   Review a save and choose what to include.\n\
             C   Save with a label.\n\
             L   Change the byte budget. Review any losses first.\n\
             Z   Reset all history to current files. Retires protection too.\n\
             v   Verify saved contents.\n",
        );
        if point.session {
            keys.push_str("J   Inspect managed journal metadata. No import or selection change.\n");
        }
        if point.pinned {
            keys.push_str("p   Review unpinning and possible expiration.\n");
        } else if cfg.checkpoints.allow_pinning {
            keys.push_str("p   Review pinning outside rolling retention.\n");
        }
        if ws.join("fork.json").try_exists()? {
            keys.push_str("A   Browse inherited checkpoints.\nV   Verify ancestry.\n");
        }
        if point.tree_sha256.is_some() {
            keys.push_str("D   Compare parent -> selected saved workspace. No turn attribution.\n");
            keys.push_str("w   Browse saved workspace paths (no contents).\n");
            keys.push_str("x   Read one saved workspace text file by path.\n");
        }
        if point.host_sha256.is_some() {
            keys.push_str("W   Browse saved host paths (no contents).\n");
            keys.push_str("X   Read one saved host text file by path.\n");
        }
        if point.coverage == "paired" {
            keys.push_str("d   Compare the saved host and Draft.\n");
        }
        if cfg.workspace.original().is_some() {
            keys.push_str("\nLIVE: Restore and Undo replace host files.\n");
        } else if cfg.workspace.exchange
            && cfg.workspace.source.is_some()
            && point.tree_sha256.is_some()
        {
            keys.push_str("a   Review Apply of one saved file to the HOST.\n");
        }
        if point.tree_sha256.is_some() {
            keys.push_str("r   Review Restore.\nt   Review restoring one path.\n");
        }
        keys.push_str("u   Review Undo of the latest restore, if any.");
    } else {
        keys.push_str("\nStop the workspace before saving or recovering.");
    }
    pager("History / Keys", &keys)
}

fn summary(p: &Point, live: bool, message: &str) -> String {
    let mut out = String::new();
    match i64::try_from(p.created_at)
        .ok()
        .and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok())
    {
        Some(t) => write!(
            out,
            " {} {:02}:{:02}:{:02} UTC",
            t.date(),
            t.hour(),
            t.minute(),
            t.second()
        )
        .unwrap(),
        None => out.push_str(" UTC time unavailable"),
    }
    writeln!(
        out,
        "   {} bytes\n ID: {}",
        p.logical_bytes,
        p.id.escape_default()
    )
    .unwrap();
    if let Some(reason) = &p.reason {
        let explicit = if p.explicit_stop { " (explicit)" } else { "" };
        writeln!(out, " Reason: {}{explicit}", reason.escape_default()).unwrap();
    }
    if let Some(issue) = &p.session_issue {
        // The code can be 48 characters. Keep both warnings intact at 60 columns.
        if issue.len() <= 20 {
            writeln!(
                out,
                " WARNING: Conversation not saved ({}).\n Workspace files are available.",
                issue.escape_default()
            )
            .unwrap();
        } else {
            writeln!(
                out,
                " WARNING: Conversation not saved. Files are available.\n Issue: {}",
                issue.escape_default()
            )
            .unwrap();
        }
    } else if p.session {
        out.push_str(" Last turn: unknown. Changed files: not verified.\n");
        out.push_str(if p.pinned {
            " Session pinned: exempt from rolling retention.\n"
        } else if p.protected {
            " Session protected: exempt while protected.\n"
        } else {
            " Rolling session: later saves can expire this conversation.\n"
        });
    }
    if live {
        out.push_str(" LIVE: Restore and Undo replace files in the host folder.\n");
    }
    if !message.is_empty() {
        writeln!(out, " {}", message.trim().escape_default()).unwrap();
    }
    out
}

fn browse(root: &Path, row: &Value, ws: &Path, point: &Point, op: char) -> Result<()> {
    let host = op.is_ascii_uppercase();
    let side = if host { "host" } else { "workspace" };
    let path = if matches!(op, 'x' | 'X') {
        require!(
            if host {
                point.host_sha256.is_some()
            } else {
                point.tree_sha256.is_some()
            },
            "No saved {side} component"
        );
        let Some(path) = recovery::choose_path(
            &format!("Read saved {side} text / {}", point.id),
            "Private data may appear in terminal logs. UTF-8 up to 64 KiB. No links or Git metadata.",
        )?
        else {
            return Ok(());
        };
        Some(path)
    } else {
        None
    };
    let guard = crate::runtime::inspect_stopped(ws)?;
    current(root, row)?;
    let saved = bay_history::browse(ws, &point.id, host, Some(&point.manifest_sha256))?;
    if let Some(path) = path {
        let body = saved.text(&path)?;
        drop(guard);
        let mut content = format!(
            "Checkpoint {}\n{} ({} bytes)\n",
            point.id,
            path.escape_default(),
            body.len()
        );
        for (i, line) in body.split_inclusive('\n').enumerate() {
            writeln!(content, "{:>5} | {}", i + 1, line.escape_default()).unwrap();
        }
        return pager(&format!("Saved {side} text"), &content);
    }
    drop(guard);
    let mut out = Vec::new();
    let omitted = saved.inventory(&mut out, 256)?;
    let title = format!("Saved {side} files");
    let mut content = format!("Checkpoint {} · type / mode / bytes / path\n", point.id);
    if omitted != 0 {
        let flag = if host { " --host" } else { "" };
        writeln!(
            content,
            "{omitted} entries omitted. Full list: bay checkpoint browse {}{flag} --id {}",
            point.id,
            text(row, "id")
        )
        .unwrap();
    }
    content.push_str(
        &String::from_utf8(out)
            .expect("escaped paths")
            .replace('\t', "  "),
    );
    pager(&title, &content)
}

fn journal(root: &Path, row: &Value, ws: &Path, point: &Point) -> Result<()> {
    let cfg = current(root, row)?;
    let review = crate::sealed::session::journal(
        root,
        ws,
        &point.id,
        Some(cfg.generation),
        Some(point),
        None,
    )?;
    pager(
        "History / Saved journal",
        &format!(
            "Checkpoint: {}\nSaved: authenticated {} conversation\nRecorded stop reason: {}\nLast turn: outcome unknown. No request was sent.\nChanged files: not checked. Use D to compare saves.\nNo import or selection change.\n\nPackage sizes and versions:\n{}",
            review.checkpoint,
            review.adapter,
            review.recorded_stop_reason.unwrap_or("unknown"),
            serde_json::to_string_pretty(&review.inventory)?
        ),
    )
}

fn inspect(p: &Point, mut summary: String) -> Result<()> {
    writeln!(
        summary,
        "\nUnix time {} (seconds)\nEvent: {}\nCoverage: {}\nConsistency: {}\nLogical bytes: {}",
        p.created_at,
        p.cause.escape_default(),
        p.coverage,
        p.consistency,
        p.logical_bytes
    )
    .unwrap();
    if let Some(label) = &p.label {
        writeln!(summary, "Label: {}", label.escape_default()).unwrap();
    }
    if let Some(record) = &p.provenance {
        let mode = if record.mode == "original" {
            "Live"
        } else {
            "Draft"
        };
        writeln!(
            summary,
            "At capture: {mode} / {} · generation {}",
            record.barrier, record.generation
        )
        .unwrap();
        if let Some(image) = &record.image_sha256 {
            writeln!(summary, "Image SHA-256: {image}").unwrap();
        }
        writeln!(summary,"Profile set SHA-256: {}\nApproved lock SHA-256: {}\nFor comparison only. Restore does not adopt these settings.",record.profile_set_sha256,record.lock_sha256).unwrap();
    } else {
        summary.push_str("Deployment at capture: not recorded\n");
    }
    pager("History / Details", &summary)
}

fn shortcuts(width: usize, stopped: bool, point: &Point) -> String {
    const BACK: &str = "  ? keys  Esc back";
    let mut keys = String::from(" j/k move  Enter details");
    let review = stopped && width >= 78;
    for (available, hint) in [
        (review, "  c save"),
        (review && point.tree_sha256.is_some(), "  r restore"),
        (stopped && point.session, "  J journal"),
        (review, "  C named save"),
        (stopped, "  v verify"),
        (true, "  s storage"),
        (true, "  R reload"),
    ] {
        if available && keys.len() + hint.len() + BACK.len() <= width {
            keys.push_str(hint);
        }
    }
    keys.push_str(BACK);
    keys
}

fn point_line(line: &mut String, point: &Point, marker: char, width: usize) {
    line.clear();
    write!(
        line,
        " {marker} #{:<5} {}",
        point.sequence,
        point.cause.escape_default()
    )
    .unwrap();
    let gap = 25usize.saturating_sub(line.len()).max(1);
    write!(line, "{:gap$}{:<10}", "", point.coverage).unwrap();
    if point.protected {
        line.push_str(" Protected");
    }
    if point.pinned {
        line.push_str(" Pinned");
    }
    if point.session {
        line.push_str(if line.len() + " + encrypted session".len() <= width {
            " + encrypted session"
        } else {
            " + chat"
        });
    } else if point.session_issue.is_some() {
        line.push_str(if line.len() + " ! conversation not saved".len() <= width {
            " ! conversation not saved"
        } else {
            " ! chat"
        });
    }
    // Never let a long label displace or truncate the checkpoint state.
    if let Some(label) = point.label.as_deref().filter(|_| line.len() + 7 <= width) {
        write!(line, " \"{}\"", label.escape_default()).unwrap();
    }
}

pub(super) fn plain(root: &Path, row: &Value, command: &str) -> Result<()> {
    let filter = match command {
        "history protected" => Filter::Protected,
        "history pinned" => Filter::Pinned,
        "history beginning" => Filter::Beginning,
        "history manual" => Filter::Manual,
        "history automatic" => Filter::Automatic,
        "history sessions" => Filter::Sessions,
        "history issues" => Filter::Issues,
        "history" => Filter::All,
        _ => unreachable!(),
    };
    let cfg = current(root, row)?;
    let ws = root.join("workspaces").join(text(row, "id"));
    let points = bay_history::list(&ws)?;
    let Some(first) = points.first() else {
        return Err(crate::Error::Refused("No retained checkpoints".into()));
    };
    current(root, row)?;
    let mut out = io::stdout().lock();
    writeln!(out, "Retained checkpoints · index only, not verified")?;
    if cfg.workspace.original().is_some() {
        writeln!(
            out,
            "LIVE: Restore and Undo replace files in the host folder."
        )?;
    }
    let mut line = String::new();
    for point in &points {
        if filter.includes(point, first) {
            point_line(&mut line, point, ' ', usize::MAX);
            writeln!(out, "{line}\n   ID: {}", point.id.escape_default())?;
            if let Some(issue) = &point.session_issue {
                writeln!(out, "   Issue: {}", issue.escape_default())?;
            }
        }
    }
    if line.is_empty() {
        writeln!(out, "No matching checkpoints.")?;
    }
    Ok(())
}

struct Page {
    size: (u16, u16),
    count: usize,
}

enum Navigation {
    Redraw,
    Select(usize),
    Key(KeyEvent),
}

impl Page {
    fn read(&self, at: usize, len: usize) -> Result<Navigation> {
        // Drop capture before entering any review, prompt or nested chooser.
        let _pointer = (self.count != 0)
            .then(super::Pointer::capture)
            .transpose()?;
        loop {
            let event = modal_event()?;
            if terminal::size()? != self.size {
                return Ok(Navigation::Redraw);
            }
            match event {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    return Ok(Navigation::Key(key));
                }
                Event::Resize(..) | Event::FocusLost => return Ok(Navigation::Redraw),
                Event::Mouse(mouse) if self.count != 0 && mouse.modifiers.is_empty() => {
                    let start = at / self.count * self.count;
                    let Some(row) = usize::from(mouse.row).checked_sub(3).filter(|&i| {
                        i < self.count && start + i < len && mouse.column < self.size.0 - 1
                    }) else {
                        continue;
                    };
                    let next = match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) => start + row,
                        MouseEventKind::ScrollDown => (at + 1).min(len - 1),
                        MouseEventKind::ScrollUp => at.saturating_sub(1),
                        _ => continue,
                    };
                    if next != at {
                        return Ok(Navigation::Select(next));
                    }
                }
                _ => (),
            }
        }
    }
}

fn draw(row: &Value, points: &[Point], at: usize, filtered: Filter, message: &str) -> Result<Page> {
    let size @ (cols, rows) = terminal::size()?;
    let width = usize::from(cols.saturating_sub(1));
    let mut out = io::stdout().lock();
    execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
    if cols < 60 || rows < 12 {
        write!(
            out,
            "{:.width$}",
            " Esc back | History read only | Enlarge to 60x12"
        )?;
        out.flush()?;
        return Ok(Page { size, count: 0 });
    }

    let p = &points[at];
    let details = summary(p, row["mode"] == "original", message);
    // Three header lines, up to seven detail lines and a fixed footer.
    let bottom = usize::from(rows) - 1;
    let page = bottom - 3 - details.lines().count();
    let start = at / page * page;
    let visible = &points[start..(start + page).min(points.len())];
    let styled = crate::brand::color();
    // All variable text is printable ASCII or escaped before measuring.
    const BOLD: &str = "\x1b[1m";
    const SELECTED: &str = "\x1b[7m";
    let mut paint = |y: usize, style: &str, text: &str| -> io::Result<()> {
        write!(out, "{}", cursor::MoveTo(0, y as u16))?;
        let styled = styled && !style.is_empty();
        if styled {
            write!(out, "{style}")?;
        }
        if text.len() > width {
            write!(out, "{}...", &text[..width - 3])?;
        } else if styled && style == SELECTED {
            write!(out, "{text:<width$}")?;
        } else {
            write!(out, "{text}")?;
        }
        if styled {
            write!(out, "\x1b[0m")?;
        }
        Ok(())
    };
    let mut line = format!(" BAY / History   {}/{}   ", at + 1, points.len());
    let project = name(row);
    let room = width.saturating_sub(line.len());
    if project.len() > room && room > 3 {
        let tail = (room - 3) / 2;
        write!(
            line,
            "{}...{}",
            &project[..room - 3 - tail],
            &project[project.len() - tail..]
        )
        .unwrap();
    } else {
        line.push_str(project);
    }
    paint(0, BOLD, &line)?;
    let filter = match filtered {
        Filter::All => " Saved checkpoints only.  f event  S sessions  ! issues",
        Filter::Cause => {
            line.clear();
            write!(line, " Cause: {}   f show all", p.cause.escape_default()).unwrap();
            &line
        }
        Filter::Protected => " Protected checkpoint   P show all",
        Filter::Pinned => " Pinned checkpoints   I show all",
        Filter::Beginning => " Beginning of this history   B show all",
        Filter::Manual => " Manual saves   m show all",
        Filter::Automatic => " Automatic event saves (includes Stop)   g show all",
        Filter::Sessions => " Encrypted conversation checkpoints   S show all",
        Filter::Issues => " Conversation capture issues   ! show all",
    };
    paint(1, "", filter)?;
    paint(2, "", "   Point  Event          Coverage   State / Label")?;
    for (i, point) in visible.iter().enumerate() {
        let selected = start + i == at;
        let marker = if selected { '>' } else { ' ' };
        point_line(&mut line, point, marker, width);
        paint(3 + i, if selected { SELECTED } else { "" }, &line)?;
    }
    for (i, text) in details.lines().enumerate() {
        let emphasis = text.starts_with(" WARNING:")
            || text.starts_with(" LIVE:")
            || text.starts_with(" Rolling session:");
        paint(
            3 + visible.len() + i,
            if emphasis { BOLD } else { "" },
            text,
        )?;
    }
    paint(bottom, "", &shortcuts(width, row["phase"] == "stopped", p))?;
    out.flush()?;
    Ok(Page { size, count: page })
}

pub(super) fn show(root: &Path, row: &Value) -> Result<()> {
    require!(row["version"] == 2, "History requires a Rust workspace");
    let ws = root.join("workspaces").join(text(row, "id"));
    let load = || -> Result<Vec<Point>> {
        current(root, row)?;
        let points = bay_history::list(&ws)?;
        require!(!points.is_empty(), "No retained checkpoints");
        Ok(points)
    };
    let mut points = load()?;
    let mut at = 0;
    let mut message = String::new();
    let mut filtered = Filter::All;
    loop {
        let page = draw(row, &points, at, filtered, &message)?;
        let key = match page.read(at, points.len())? {
            Navigation::Redraw => continue,
            Navigation::Select(index) => {
                at = index;
                message.clear();
                continue;
            }
            Navigation::Key(key) => key,
        };
        let page = page.count;
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
            _ if page == 0 => continue,
            KeyCode::Char('?') => {
                help(root, row, &ws, &points[at])?;
                continue;
            }
            KeyCode::Enter => {
                inspect(
                    &points[at],
                    summary(&points[at], row["mode"] == "original", &message),
                )?;
                continue;
            }
            _ => message.clear(),
        }
        let code = if key.code == KeyCode::Char('s') && key.modifiers.is_empty() {
            match storage(&ws, row["phase"] == "stopped") {
                Ok(Some(action)) => action,
                Ok(None) => continue,
                Err(crate::Error::History(bay_history::Error::Filesystem(
                    rustix::io::Errno::AGAIN,
                ))) => {
                    message = " History busy. Wait, then retry s.".into();
                    continue;
                }
                Err(error) => {
                    message = format!(" Storage unavailable: {error}");
                    continue;
                }
            }
        } else {
            key.code
        };
        match code {
            KeyCode::Char('Z') if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                message = match reset::review(root, row, &ws) {
                    Ok(reset::Outcome::Unchanged(status)) => status.into(),
                    Ok(result) => {
                        points = load()?;
                        filtered = Filter::All;
                        at = 0;
                        match result {
                            reset::Outcome::CleanupPending => {
                                " New Beginning protected. Cleanup pending.".into()
                            }
                            reset::Outcome::Replaced {
                                allocation_change: Some(delta),
                            } => format!(" New Beginning protected. History {delta:+} B"),
                            _ => " New Beginning protected. Allocation unknown.".into(),
                        }
                    }
                    Err(crate::Error::Busy(_)) => {
                        " Busy. Stop and check History before reset.".into()
                    }
                    Err(crate::Error::History(bay_history::Error::Invalid(
                        "unpin all pinned checkpoints before reset",
                    ))) => " Reset blocked by pins. Use I to inspect.".into(),
                    Err(_) => " Reset unconfirmed. Reload; check checkpoint reset -n.".into(),
                };
            }
            KeyCode::Char('L') if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                message = match budget::review(root, row, &ws) {
                    Ok(Some(status)) => {
                        points = load()?;
                        filtered = Filter::All;
                        at = 0;
                        status
                    }
                    Ok(None) => " Cancelled".into(),
                    Err(crate::Error::History(bay_history::Error::Budget { minimum, .. })) => {
                        format!(" Need at least {minimum} bytes. Review pins with I.")
                    }
                    Err(crate::Error::Busy(_)) => {
                        " Workspace busy. Stop or wait and retry L.".into()
                    }
                    Err(_) => " Budget not confirmed. Check usage and refresh.".into(),
                };
            }
            KeyCode::Char(op @ ('c' | 'C')) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                match save::review(root, row, &ws, op == 'C') {
                    Ok(Some(status)) => {
                        points = load()?;
                        filtered = Filter::All;
                        at = 0;
                        message = status;
                    }
                    Ok(None) => message = " Cancelled".into(),
                    Err(e) => message = format!(" Save failed: {e}"),
                }
            }
            KeyCode::Down | KeyCode::Char('j') => at = (at + 1).min(points.len() - 1),
            KeyCode::Up | KeyCode::Char('k') => at = at.saturating_sub(1),
            KeyCode::Home => at = 0,
            KeyCode::End => at = points.len() - 1,
            KeyCode::PageDown => at = (at + page).min(points.len() - 1),
            KeyCode::PageUp => at = at.saturating_sub(page),
            KeyCode::Char(
                'R' | 'f' | 'S' | '!' | 'P' | 'I' | 'B' | 'm' | 'g' | 'p' | 'r' | 't' | 'u' | 'a',
            ) => {
                if key.code == KeyCode::Char('a') {
                    let point = &points[at];
                    let source = bay_reconcile::Source::Checkpoint {
                        id: &point.id,
                        manifest: &point.manifest_sha256,
                    };
                    message = match apply::review(root, row, &ws, source, Some(point)) {
                        Ok(status) => status,
                        Err(e) => format!(" Apply failed: {e}"),
                    };
                }
                if let KeyCode::Char(op @ ('r' | 't' | 'u')) = key.code {
                    let point = &points[at];
                    let result = if op == 'r' && point.session {
                        conversation::review(root, row, &ws, point)
                    } else {
                        recovery::review(root, row, &ws, point, op)
                    };
                    message = match result {
                        Ok(status) => status,
                        Err(
                            ref e @ crate::Error::ImportOccupied {
                                ref id, inspect, ..
                            },
                        ) => {
                            if super::details::read_page(
                                "Restore / Occupied ID",
                                &e.to_string(),
                                inspect,
                            )? {
                                inspect_occupied(root, row, &ws, id)?;
                            }
                            " Import refused: check the existing conversation".into()
                        }
                        Err(e) => format!(" Restore failed: {e}"),
                    };
                }
                if key.code == KeyCode::Char('p') {
                    message = match change_pin(root, row, &ws, &points[at]) {
                        Ok(status) => status,
                        Err(crate::Error::Busy(_)) => {
                            " Pin review failed: workspace busy. Stop or wait.".into()
                        }
                        Err(e @ crate::Error::PinsDisabled) => format!(" {e}"),
                        Err(_) => " Pin review failed. Check settings and refresh.".into(),
                    };
                }
                let mut next = load()?;
                let requested = match key.code {
                    KeyCode::Char('f') => Some(Filter::Cause),
                    KeyCode::Char('P') => Some(Filter::Protected),
                    KeyCode::Char('I') => Some(Filter::Pinned),
                    KeyCode::Char('B') => Some(Filter::Beginning),
                    KeyCode::Char('m') => Some(Filter::Manual),
                    KeyCode::Char('g') => Some(Filter::Automatic),
                    KeyCode::Char('S') => Some(Filter::Sessions),
                    KeyCode::Char('!') => Some(Filter::Issues),
                    _ => None,
                };
                if let Some(filter) = requested {
                    filtered = if filtered == filter {
                        Filter::All
                    } else {
                        filter
                    };
                }
                if filtered != Filter::All {
                    let matches = |p: &Point| filtered.includes(p, &points[at]);
                    if next.iter().any(matches) {
                        next.retain(matches);
                    } else {
                        let reason = match filtered {
                            Filter::Beginning => "Beginning expired".into(),
                            Filter::Protected => "No protected checkpoint".into(),
                            Filter::Pinned => "No pinned checkpoints".into(),
                            Filter::Manual => "No retained manual saves".into(),
                            Filter::Automatic => "No retained automatic saves".into(),
                            Filter::Sessions => "No retained conversations".into(),
                            Filter::Issues => "No recorded capture issues".into(),
                            _ => format!("No retained {} points", points[at].cause),
                        };
                        filtered = Filter::All;
                        message = format!("{message} {reason}. Showing all.");
                    }
                }
                at = next
                    .iter()
                    .position(|p| p.manifest_sha256 == points[at].manifest_sha256)
                    .unwrap_or(0);
                points = next;
            }
            KeyCode::Char(op @ ('A' | 'V')) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                if op == 'V' {
                    draw(
                        row,
                        &points,
                        at,
                        filtered,
                        " Verifying inherited checkpoints...",
                    )?;
                }
                match inherited(root, row, &ws, op == 'V') {
                    Ok(content) => pager("Ancestry", &content)?,
                    Err(e) => message = format!(" Ancestry unavailable: {e}"),
                }
            }
            KeyCode::Char(op @ ('w' | 'W' | 'x' | 'X'))
                if (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
            {
                if let Err(e) = browse(root, row, &ws, &points[at], op) {
                    message = format!(" Saved files unavailable: {e}");
                }
            }
            KeyCode::Char(op @ ('d' | 'D')) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                if let Err(e) = recovery::compare(&ws, &points[at], op == 'D') {
                    message = format!(" Comparison unavailable: {e}");
                }
            }
            KeyCode::Char('J') if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                if !points[at].session {
                    message = " No saved conversation at this checkpoint.".into();
                } else if journal(root, row, &ws, &points[at]).is_err() {
                    message = format!(
                        " Journal unavailable: reload History or run bay checkpoint browse {} --conversation --id {}",
                        points[at].id, points[at].workspace
                    );
                }
            }
            KeyCode::Char('v') => {
                draw(row, &points, at, filtered, " Verifying saved contents...")?;
                message = match verify(root, row, &ws, &points[at]) {
                    Ok(()) => format!(" Verified checkpoint {}", points[at].id),
                    Err(crate::Error::Busy(_)) => {
                        " Workspace busy. Stop or wait, then retry v.".into()
                    }
                    Err(crate::Error::History(bay_history::Error::Filesystem(
                        rustix::io::Errno::AGAIN,
                    ))) => " History busy. Wait, then retry v.".into(),
                    Err(crate::Error::History(
                        bay_history::Error::Expired(_) | bay_history::Error::Missing(_),
                    )) => " Checkpoint unavailable. Press R to reload History.".into(),
                    Err(crate::Error::History(bay_history::Error::Invalid(reason))) => {
                        format!(" {reason}")
                    }
                    Err(crate::Error::Refused(reason)) => format!(" {reason}"),
                    Err(_) => " Verification failed. Check with bay checkpoint verify.".into(),
                };
            }
            _ => (),
        }
    }
}
