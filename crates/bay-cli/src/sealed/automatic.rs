//! The caller excludes project writers (offline lock or frozen process scope).
//! No scan of arbitrary home files, no fallback to a plaintext conversation.
mod frames;
use super::{keys, source::Input};
use crate::{Result, config::Config};
use bay_entry::Conversation;
use bay_history::SessionCapture;
use std::path::Path;

const MANAGED: &[u8] = b"BAY-AUTO\x01";

pub(crate) enum Capture {
    Files,
    Sealed(Vec<u8>),
    Incomplete(&'static str),
}

impl Capture {
    pub(crate) fn view(&self) -> SessionCapture<'_> {
        match self {
            Self::Files => SessionCapture::Files,
            Self::Sealed(data) => SessionCapture::Encrypted(data),
            Self::Incomplete(reason) => SessionCapture::Incomplete(reason),
        }
    }
}

pub(super) fn managed(bytes: &[u8]) -> bool {
    bytes.starts_with(MANAGED) || bytes.starts_with(bay_history::FRAMED_SESSION)
}

fn context(source: &str, kind: &str, cwd: &str) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&("bay-managed-v1", source, kind, cwd))?)
}

pub(super) fn open(
    path: &Path,
    source: &str,
    kind: &str,
    cwd: &str,
    bytes: &[u8],
) -> Result<Vec<u8>> {
    if bytes.starts_with(bay_history::FRAMED_SESSION) {
        return frames::open(path, &context(source, kind, cwd)?, bytes, None);
    }
    let sealed = bytes
        .strip_prefix(MANAGED)
        .ok_or(bay_transfer::Error::Authentication)?;
    Ok(bay_transfer::open_session(
        path,
        &context(source, kind, cwd)?,
        sealed,
    )?)
}

pub(crate) fn snapshot(ws: &Path, cfg: &Config) -> Result<Option<Vec<u8>>> {
    Ok(selected_snapshot(ws, cfg, None)?.map(|(_, bytes)| bytes))
}

pub(crate) fn selected_snapshot(
    ws: &Path,
    cfg: &Config,
    expected: Option<&str>,
) -> Result<Option<(String, Vec<u8>)>> {
    let policy = &cfg.checkpoints;
    let kind = cfg.entry.kind.as_str();
    if !policy.include_session || !matches!(kind, "omp" | "pi") {
        return Ok(None);
    }
    require!(
        policy.encrypt_session,
        "unencrypted conversations are not supported"
    );
    let cwd = cfg.entry.path()?;
    let selected = if cfg.barrier.private_kernel() {
        bay_entry::guest_selected(ws, kind, &cwd)?
    } else {
        match bay_entry::preview(ws, kind, &cwd)? {
            Conversation::Resume(id) => Some(id),
            _ => None,
        }
    };
    require!(
        expected.is_none() || expected == selected.as_deref(),
        "Conversation changed; reopen Next open"
    );
    let Some(id) = selected else { return Ok(None) };
    let bytes = bay_entry::snapshot_with_options(
        ws,
        kind,
        &id,
        &cwd,
        policy.include_attachments,
        policy.include_private_notes,
    )?;
    Ok(Some((id, bytes)))
}

pub(crate) fn seal(ws: &Path, cfg: &Config, data: &[u8]) -> Result<Capture> {
    let previous = bay_history::latest_session(ws, managed)?;
    let root = ws.parent().unwrap().parent().unwrap();
    encrypt(
        root,
        cfg.id,
        &cfg.entry.kind,
        &cfg.entry.path()?,
        data,
        previous,
    )
}

pub(super) fn encrypt(
    root: &Path,
    id: uuid::Uuid,
    kind: &str,
    cwd: &str,
    data: &[u8],
    previous: Option<Vec<u8>>,
) -> Result<Capture> {
    let prior = previous.as_deref().is_some_and(managed);
    let path = keys::path(root, id, !prior)?;
    let key = Input::managed(&path)?;
    let lease = key.reader()?;
    let identity = keys::Identity::inspect(root, id, &lease)?;
    let source = id.to_string();
    let context = context(&source, kind, cwd)?;
    let mut index = frames::Index::new();
    let compared = previous.as_deref().filter(|_| prior).and_then(|bytes| {
        let opened = if bytes.starts_with(bay_history::FRAMED_SESSION) {
            frames::open(&path, &context, bytes, Some(&mut index))
        } else {
            open(&path, &source, kind, cwd, bytes)
        };
        opened.ok().map(|old| old == data)
    });
    // Absence of history is never evidence of first use: a files-only
    // checkpoint can evict the last conversation before encryption runs.
    identity.bind(compared.is_some())?;
    if compared.is_none() {
        index.clear();
    }
    let encrypted = if compared == Some(true) {
        previous.unwrap()
    } else {
        let bytes = if data.len() >= frames::THRESHOLD {
            frames::seal(&path, &context, data, &index)?
        } else {
            let sealed = bay_transfer::seal_session(&path, &context, data)?;
            let mut bytes = Vec::with_capacity(MANAGED.len() + sealed.len());
            bytes.extend_from_slice(MANAGED);
            bytes.extend_from_slice(&sealed);
            bytes
        };
        require!(
            open(&path, &source, kind, cwd, &bytes)? == data,
            "session verification failed"
        );
        bytes
    };
    key.check_reader(&lease)?;
    key.check(&path)?;
    Ok(Capture::Sealed(encrypted))
}

pub(crate) fn capture(ws: &Path, cfg: &Config) -> Capture {
    from_snapshot(ws, cfg, snapshot(ws, cfg))
}

pub(crate) fn from_snapshot(ws: &Path, cfg: &Config, session: Result<Option<Vec<u8>>>) -> Capture {
    let result = match session {
        Ok(None) => Capture::Files,
        Ok(Some(data)) => seal(ws, cfg, &data).unwrap_or(Capture::Incomplete("key")),
        Err(_) => Capture::Incomplete("unavailable"),
    };
    if let Capture::Incomplete(issue) = result {
        eprintln!(
            "Warning: checkpoint will omit conversation ({issue}); check bay checkpoint list"
        );
    }
    result
}

pub(crate) fn save(
    ws: &Path,
    cfg: &Config,
    cause: &str,
    label: Option<&str>,
    operation: Option<&str>,
) -> Result<String> {
    let capture = capture(ws, cfg);
    let append = |session| {
        bay_history::save_with_session(
            ws,
            cause,
            label,
            cfg.checkpoints.limit(),
            operation,
            session,
        )
    };
    append_optional(&capture, &append)
}

type Append<'capture, 'callback> =
    dyn Fn(SessionCapture<'capture>) -> bay_history::Result<String> + 'callback;

pub(crate) fn append_optional<'a>(capture: &'a Capture, append: &Append<'a, '_>) -> Result<String> {
    match append(capture.view()) {
        Err(bay_history::Error::Budget { .. }) if matches!(capture, Capture::Sealed(_)) => {
            eprintln!("Warning: checkpoint budget excludes conversation; saving files only");
            Ok(append(SessionCapture::Incomplete("budget"))?)
        }
        result => Ok(result?),
    }
}
