use super::{current, recovery, review_key, terminal};
use crate::{Result, sealed::session};
use bay_history::Point;
use crossterm::{
    cursor,
    event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind},
    execute,
    terminal::{Clear, ClearType},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    io::{self, Write},
    path::Path,
};

#[derive(Clone, Copy)]
enum Mode {
    Everything,
    Workspace,
    Conversation,
    Fork,
}

const OPTIONS: &[(Mode, &str, [&str; 3])] = &[
    (
        Mode::Workspace,
        "Workspace only",
        [
            "Replace workspace files, including Git metadata, from this checkpoint.",
            "Leave conversations, the current selection and private home unchanged.",
            "Live mode replaces host files. Stop external writers first.",
        ],
    ),
    (
        Mode::Everything,
        "Everything",
        [
            "Import a fresh conversation, then replace workspace files.",
            "The import stays even if file restore fails. It is not selected.",
            "Live mode replaces host files. Stop external writers first.",
        ],
    ),
    (
        Mode::Conversation,
        "Conversation only",
        [
            "Import a fresh plaintext conversation into this Bay's private home.",
            "Keep existing conversations. The new conversation is not selected.",
            "Leave workspace and host files unchanged.",
        ],
    ),
    (
        Mode::Fork,
        "Open as a new Bay",
        [
            "Copy saved workspace files into a new offline Draft with shell startup.",
            "Import and select a fresh conversation in the new Bay only.",
            "Leave this Bay and host files unchanged. Enter a new name next.",
        ],
    ),
];

pub(super) fn choose<T>(
    heading: &str,
    options: &[(T, &'static str, [&str; 3])],
    hint: &str,
) -> Result<Option<(T, &'static str)>>
where
    T: Copy,
{
    let size @ (width, height) = terminal::size()?;
    require!(
        width >= 60 && height >= 12,
        "Enlarge terminal to review options"
    );
    let _pointer = super::super::Pointer::capture()?;
    let mut out = io::stdout().lock();
    let mut at = 0;
    let room = usize::from(width - 2);
    loop {
        let (mode, title, description) = options[at];
        let joined;
        let mut wrapped = Vec::new();
        let lines = if description.iter().any(|line| line.len() > room) {
            joined = description.join(" ");
            super::super::details::wrap(&mut wrapped, &joined, room);
            wrapped.as_slice()
        } else {
            &description[..]
        };
        require!(
            lines.len() + options.len() + 3 <= usize::from(height),
            "Enlarge terminal for the full description"
        );
        execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
        writeln!(out, " BAY / {heading}\r")?;
        for (index, (_, label, _)) in options.iter().enumerate() {
            let marker = if index == at { '>' } else { ' ' };
            writeln!(out, " {marker} {label}\r")?;
        }
        for line in lines {
            writeln!(out, " {line}\r")?;
        }
        writeln!(out, " {hint}\r")?;
        if width < 79 {
            write!(out, " Hover or j/k · Click or Enter previews · Esc cancels")?;
        } else {
            write!(
                out,
                " Hover or j/k for details / click or Enter previews / Esc cancels"
            )?;
        }
        out.flush()?;
        loop {
            let event = super::super::modal_event()?;
            if terminal::size()? != size {
                return Ok(None);
            }
            match event {
                Event::Mouse(mouse) if mouse.modifiers.is_empty() => {
                    let Some(index) = usize::from(mouse.row)
                        .checked_sub(1)
                        .filter(|index| *index < options.len())
                    else {
                        continue;
                    };
                    if mouse.column >= width.saturating_sub(1) {
                        continue;
                    }
                    match mouse.kind {
                        MouseEventKind::Moved if at != index => at = index,
                        MouseEventKind::Down(MouseButton::Left) => {
                            let (choice, label, _) = options[index];
                            return Ok(Some((choice, label)));
                        }
                        _ => continue,
                    }
                }
                Event::Key(key) if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                    match key.code {
                        KeyCode::Down | KeyCode::Char('j') => at = (at + 1).min(options.len() - 1),
                        KeyCode::Up | KeyCode::Char('k') => at = at.saturating_sub(1),
                        KeyCode::Enter => return Ok(Some((mode, title))),
                        _ => return Ok(None),
                    }
                }
                Event::Key(_) | Event::Resize(..) | Event::Paste(_) | Event::FocusLost => {
                    return Ok(None);
                }
                _ => continue,
            }
            break;
        }
    }
}

// Consume the JSON preview so a missing review field cannot silently hide a write.
#[derive(Deserialize)]
struct Preview {
    plan_id: String,
    adapter: String,
    cwd: String,
    conversation: String,
    recorded_stop_reason: Option<String>,
    new_id: String,
    inventory: serde_json::Map<String, Value>,
    effect: String,
    fork_name: Option<String>,
    files: Option<Files>,
    original: Option<String>,
    before_save: Option<Save>,
}

#[derive(Deserialize)]
struct Files {
    before_sha256: String,
    after_sha256: String,
    added: Vec<String>,
    removed: Vec<String>,
    modified: Vec<String>,
}

#[derive(Deserialize)]
struct Save {
    expiring: Vec<String>,
    #[serde(default)]
    expiring_sessions: BTreeSet<String>,
    byte_budget: Option<u64>,
}

fn file_details(
    lines: &mut Vec<String>,
    files: Files,
    original: Option<String>,
    save: Option<Save>,
) {
    let unchanged = files.before_sha256 == files.after_sha256;
    if let Some(path) = original {
        let action = if unchanged {
            "already matches"
        } else {
            "replace host folder"
        };
        lines.push(format!("LIVE: {action} {}", path.escape_default()));
        lines.push("Stop external writers first. Reopen the folder afterwards.".into());
    } else if unchanged {
        lines.push("DRAFT: private project already matches. Host untouched.".into());
    } else {
        lines.push("DRAFT: replace private project. Host folder untouched.".into());
    }
    if let Some(save) = save {
        lines.push(format!(
            "Pre-restore save. Expiring by count: {}",
            save.expiring.len()
        ));
        if let Some(bytes) = save.byte_budget {
            lines.push(format!(
                "Budget of {bytes} bytes may expire more checkpoints."
            ));
        }
        for id in save.expiring {
            let label = if save.expiring_sessions.contains(&id) {
                "EXPIRE + session"
            } else {
                "EXPIRE by count"
            };
            lines.push(format!("{label}  {id}"));
        }
    }
    lines.push(format!(
        "+{} added  -{} removed  ~{} changed",
        files.added.len(),
        files.removed.len(),
        files.modified.len()
    ));
    for (kind, paths) in [
        ("ADD", files.added),
        ("REMOVE", files.removed),
        ("CHANGE", files.modified),
    ] {
        for path in paths {
            lines.push(format!("{kind}  {}", path.escape_default()));
        }
    }
}

fn approve(title: &str, point: &Point, plan: Preview) -> Result<Option<String>> {
    let size @ (width, height) = terminal::size()?;
    require!(
        width >= 60 && height >= 12,
        "Enlarge terminal for restore review"
    );
    let destination = match (
        plan.files
            .as_ref()
            .map(|f| f.before_sha256 != f.after_sha256),
        plan.original.is_some(),
        plan.fork_name.is_some(),
    ) {
        (Some(false), true, _) => "LIVE: files match. Stop external writers first.",
        (Some(false), false, _) => "DRAFT: files match. Host unchanged.",
        (Some(true), true, _) => "LIVE: replace host files. Stop external writers first.",
        (Some(true), false, _) => "DRAFT: replace private project. Host unchanged.",
        (_, _, true) => "New offline Draft. Original Bay unchanged.",
        _ => "Private home only. Current selection unchanged.",
    };
    let mut lines = vec![
        format!("Bay: {}", point.workspace),
        format!("Checkpoint: {}", point.id),
        format!(
            "Adapter: {}   Directory: {}",
            plan.adapter,
            plan.cwd.escape_default()
        ),
        format!("Saved conversation: {}", plan.conversation),
        format!(
            "Journal stop reason: {}",
            plan.recorded_stop_reason
                .as_deref()
                .unwrap_or("unknown")
                .escape_default()
        ),
        "Not proof of completion or file changes.".into(),
        format!("Fresh conversation: {}", plan.new_id),
    ];
    if let Some(name) = plan.fork_name {
        lines.push(format!(
            "New Bay: {} (offline Draft, shell startup)",
            name.escape_default()
        ));
    }
    lines.push(plan.effect);
    lines.push("Conversation inventory (plaintext in private home):".into());
    if plan.inventory.contains_key("private_note_bytes") {
        lines.push("Private note copy (live note unchanged):".into());
        lines.push(format!("  /home/dev/.bay/recovered-notes/{}", plan.new_id));
    }
    for (key, value) in plan.inventory {
        lines.push(format!("  {}: {value}", key.replace('_', " ")));
    }
    if let Some(files) = plan.files {
        file_details(&mut lines, files, plan.original, plan.before_save);
    }
    lines.push(format!("Review: {}", plan.plan_id));
    Ok(confirm_pages(size, "Restore", title, destination, &lines)?.then_some(plan.plan_id))
}

pub(in crate::dashboard) fn confirm_pages(
    size: (u16, u16),
    action: &str,
    title: &str,
    destination: &str,
    lines: &[String],
) -> Result<bool> {
    confirm_with_key(size, action, title, destination, lines, 'Y')
}

pub(super) fn confirm_with_key(
    size: (u16, u16),
    action: &str,
    title: &str,
    destination: &str,
    lines: &[String],
    confirm: char,
) -> Result<bool> {
    let (width, height) = size;
    require!(width >= 60 && height >= 12, "Enlarge terminal for review");
    let mut rows = Vec::new();
    for line in lines {
        require!(
            line.is_ascii() && !line.bytes().any(|b| b.is_ascii_control()),
            "Cannot render review safely"
        );
        super::super::details::wrap(&mut rows, line, usize::from(width - 2));
    }
    let pages = rows.chunks(usize::from(height - 4));
    let total = pages.len();
    let mut out = io::stdout().lock();
    for (index, page) in pages.enumerate() {
        execute!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
        writeln!(out, " BAY / {action} / {title}  {}/{total}\r", index + 1)?;
        writeln!(out, " {destination}\r")?;
        for line in page {
            writeln!(out, " {line}\r")?;
        }
        if index + 1 == total {
            write!(
                out,
                " {confirm} confirm {} / any other key cancels",
                action.to_ascii_lowercase()
            )?;
            out.flush()?;
            return Ok(review_key(size)? == Some(KeyCode::Char(confirm)));
        }
        write!(out, " Space next page / any other key cancels")?;
        out.flush()?;
        if review_key(size)? != Some(KeyCode::Char(' ')) {
            return Ok(false);
        }
    }
    Ok(false)
}

pub(super) fn review(root: &Path, row: &Value, ws: &Path, point: &Point) -> Result<String> {
    let Some((mode, title)) = choose(
        &format!("Restore / Checkpoint #{}", point.sequence),
        OPTIONS,
        "External key? Use the CLI with --key.",
    )?
    else {
        return Ok(" Cancelled".into());
    };
    let (files, fork) = match mode {
        Mode::Workspace => return recovery::review(root, row, ws, point, 'r'),
        Mode::Everything => (true, None),
        Mode::Conversation => (false, None),
        Mode::Fork => {
            let Some(name) = recovery::prompt(
                title,
                "New offline Draft. Select the fresh conversation only in the new Bay.",
                "New Bay name",
            )?
            else {
                return Ok(" Cancelled".into());
            };
            (false, Some(name))
        }
    };
    let restore = |confirm: Option<&str>| {
        current(root, row)?;
        session::interactive(root, ws, point, files, fork.as_deref(), confirm)
    };
    let plan: Preview = serde_json::from_value(restore(None)?)?;
    require!(
        plan.files.is_some() == files && plan.fork_name == fork,
        "Restore scope changed; review again"
    );
    let Some(id) = approve(title, point, plan)? else {
        return Ok(" Cancelled".into());
    };
    let result = restore(Some(&id))?;
    if let Some(new_bay) = result["fork"].as_str() {
        return Ok(format!(" Fork (chat selected): {new_bay}"));
    }
    let imported = super::text(&result, "imported");
    let prefix = if !files {
        ""
    } else if result["files_restored"] == true {
        "Restored files. "
    } else {
        "Files unchanged. "
    };
    Ok(format!(" {prefix}New (not selected): {imported}"))
}
