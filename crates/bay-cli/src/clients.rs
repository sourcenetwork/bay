use crate::{
    Error, Result,
    config::Config,
    runtime::{connect, request},
    terminal,
};
use std::{
    fs::File,
    io::{self, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::Child,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(crate) struct Pending {
    pub id: Uuid,
    pub socket: UnixStream,
    pub until: Instant,
    pub pid: u32,
}
pub(crate) struct Shell {
    pub id: Uuid,
    pub screen: terminal::Screen,
    pub master: File,
    pub child: Child,
    pub stream: Option<UnixStream>,
}
impl Shell {
    pub fn pump(&mut self, delivery: &mut terminal::Delivery) -> Result<bool> {
        let exited = self.child.try_wait()?.is_some();
        Ok(terminal::pump(
            &mut self.master,
            &mut self.screen,
            &mut self.stream,
            None,
            delivery,
        )? && exited)
    }
}

pub(crate) fn notify(
    s: &mut UnixStream,
    viewer: bool,
    ws: &Path,
    cfg: &Config,
    reply: &str,
) -> Result<()> {
    let lease = reply
        .strip_prefix("attached ")
        .ok_or_else(|| Error::Refused(reply.into()))?;
    let token =
        Uuid::parse_str(lease).map_err(|_| Error::Refused("invalid terminal attachment".into()))?;
    eprintln!(
        "{} · {} · {}",
        cfg.name,
        cfg.barrier.kind,
        cfg.workspace.label()
    );
    if let Some(path) = cfg.workspace.original() {
        eprintln!("Edits change {path:?} immediately");
    }
    terminal::attach(
        s.try_clone()?,
        viewer,
        ws,
        token,
        cfg.lifecycle.on_detach == "stop",
        tab_label(cfg),
    )
}

pub(crate) fn tab_label(cfg: &Config) -> String {
    let mode = if cfg.workspace.original().is_some() {
        "LIVE"
    } else {
        "Draft"
    };
    format!("{} / {mode}", cfg.name.escape_default())
}

pub(crate) fn occupied(ws: &Path, cfg: &Config, lease: &str) -> Result<()> {
    let token =
        Uuid::parse_str(lease).map_err(|_| Error::Refused("invalid session owner".into()))?;
    let status = request(&mut connect(ws)?, "terminals")?;
    let Some(action) =
        crate::join::choose(cfg, &token.to_string(), &serde_json::from_str(&status)?)?
    else {
        return Ok(());
    };
    let mut stream = connect(ws)?;
    stream.set_read_timeout(Some(Duration::from_secs(35)))?;
    if action == "request" {
        eprintln!(
            "Waiting up to 30 seconds. Ask the current writer to press Ctrl-] to review your request."
        );
    }
    let reply = request(&mut stream, &format!("{action} {token}"))?;
    notify(&mut stream, action == "watch", ws, cfg, &reply)
}

/// Only the attached client issues a decision on its own trusted host socket.
/// Untrusted terminal output is never interpreted as a handoff or stop request.
pub(crate) fn leave(ws: &Path, lease: Uuid, on_detach: bool) -> Result<bool> {
    use crossterm::{
        cursor,
        event::{self, Event, KeyCode, KeyEventKind},
        execute,
        terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
    };
    let mut socket = connect(ws)?;
    let reply = request(&mut socket, &format!("leaving {lease}"))?;
    if reply == "detach" || reply == "last" && !on_detach {
        return Ok(true);
    }
    let question = if reply == "last" {
        "Checkpoint policy applies. End this run? Files remain, unsaved process memory will be lost. y stop · Esc cancel".to_owned()
    } else {
        format!(
            "Hand control to {reply}? You will disconnect. The new writer gets the same file access. y approve · Esc decline"
        )
    };
    let mut output = io::stdout();
    let size = crossterm::terminal::size()?;
    let cols = usize::from(size.0.saturating_sub(1)).max(1);
    let fits = cols >= 32 && usize::from(size.1) >= 2 + question.chars().count().div_ceil(cols);
    execute!(
        output,
        EnterAlternateScreen,
        Clear(ClearType::All),
        cursor::MoveTo(0, 0)
    )?;
    if fits {
        write!(output, "Bay · Host review\r\n{question}\r\n")?;
    } else {
        write!(output, "Resize and retry. Any key cancels.")?;
    }
    output.flush()?;
    let key = event::read();
    execute!(output, LeaveAlternateScreen)?;
    let approve = matches!(key?, Event::Key(k) if k.kind == KeyEventKind::Press
        && k.code == KeyCode::Char('y') && k.modifiers.is_empty())
        && fits
        && crossterm::terminal::size()? == size;
    if reply == "last" && !approve {
        return Ok(false);
    }
    let mut decision = connect(ws)?;
    decision.set_read_timeout(None)?;
    let verb = if reply == "last" {
        "end"
    } else if approve {
        "grant"
    } else {
        "decline"
    };
    let status = request(&mut decision, &format!("{verb} {lease} {reply}"))?;
    Ok(status != "declined")
}
