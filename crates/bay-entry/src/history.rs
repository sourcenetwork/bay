use crate::{Error, Result, valid_id};
use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, ResolveFlags, mkdirat, openat2, statat,
};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Sessions {
    Omp,
    Pi,
}

impl Sessions {
    pub(super) fn root(self) -> &'static str {
        match self {
            Self::Omp => "home/.omp/agent/sessions",
            Self::Pi => "home/.pi/agent/sessions",
        }
    }

    pub(super) fn guest(self) -> &'static str {
        match self {
            Self::Omp => "/home/dev/.omp/agent/sessions",
            Self::Pi => "/home/dev/.pi/agent/sessions",
        }
    }
}

pub(super) const DIRECTORY: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY);
pub(super) const MAX_ENTRIES: usize = 100_000;

pub(super) fn workspace(ws: &Path) -> Result<File> {
    Ok(openat2(
        CWD,
        ws,
        DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?
    .into())
}

pub(super) fn below(dir: &File, path: &Path, flags: OFlags) -> Result<Option<File>> {
    match openat2(
        dir,
        path,
        flags | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
    ) {
        Ok(fd) => Ok(Some(fd.into())),
        Err(Errno::NOENT) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A cold preview may inspect the nearest existing parent but must never
/// materialize private state. Check effective access, including ACLs.
pub(super) fn writable_dir(dir: &File) -> Result<()> {
    use rustix::fs::{Access, accessat};
    accessat(
        dir,
        ".",
        Access::WRITE_OK | Access::EXEC_OK,
        AtFlags::EACCESS,
    )?;
    Ok(())
}

pub(super) fn preview_dir(ws: &File, path: &str) -> Result<Option<File>> {
    let path = Path::new(path);
    if let Some(dir) = below(ws, path, DIRECTORY)? {
        return Ok(Some(dir));
    }
    for parent in path.ancestors().skip(1) {
        if parent.as_os_str().is_empty() {
            writable_dir(ws)?;
        } else if let Some(dir) = below(ws, parent, DIRECTORY)? {
            writable_dir(&dir)?;
            break;
        }
    }
    Ok(None)
}

pub(super) fn private_dir(ws: &File, path: &str) -> Result<File> {
    if let Some(dir) = below(ws, Path::new(path), DIRECTORY)? {
        return Ok(dir);
    }
    let (parent, leaf) = path.rsplit_once('/').map_or(("", path), |pair| pair);
    let dir;
    let parent = if parent.is_empty() {
        ws
    } else {
        dir = private_dir(ws, parent)?;
        &dir
    };
    mkdirat(parent, leaf, Mode::RWXU)?;
    parent.sync_all()?;
    below(parent, Path::new(leaf), DIRECTORY)?.ok_or(Error::UnsafeFile)
}

pub(super) fn save(ws: &File, name: &str, record: &impl Serialize) -> Result<()> {
    let dir = PathBuf::from(format!("/proc/self/fd/{}", ws.as_raw_fd()));
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(&mut file, record).map_err(std::io::Error::other)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name)).map_err(|e| e.error)?;
    ws.sync_all()?;
    Ok(())
}

// Inspect an O_PATH descriptor first: even opening a special file for a
// nonblocking read can have side effects. Reopen only the pinned regular file.
fn pin_regular(dir: &File, path: &Path) -> Result<Option<File>> {
    let Some(handle) = below(dir, path, OFlags::PATH)? else {
        return Ok(None);
    };
    let meta = handle.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(Error::UnsafeFile);
    }
    Ok(Some(handle))
}

pub(super) fn regular(dir: &File, path: &Path) -> Result<Option<File>> {
    let Some(handle) = pin_regular(dir, path)? else {
        return Ok(None);
    };
    Ok(Some(reopen(&handle)?))
}

pub(super) fn reopen(handle: &File) -> Result<File> {
    Ok(File::open(format!("/proc/self/fd/{}", handle.as_raw_fd()))?)
}

// Pi's --session-id first opens *every* .jsonl in this directory looking
// for a matching header. Do not let discovery follow a link or block on a
// special file, even on the first launch after reset.
pub(super) fn prepare_pi(ws: &File) -> Result<()> {
    check_pi_sessions(&private_dir(ws, Sessions::Pi.root())?)
}

pub(super) fn check_pi_sessions(dir: &File) -> Result<()> {
    for (index, entry) in Dir::read_from(dir)?.enumerate() {
        if index >= MAX_ENTRIES + 2 {
            // The flat directory scan also counts '.' and '..'.
            return Err(Error::HistoryLimit);
        }
        let entry = entry?;
        let bytes = entry.file_name().to_bytes();
        if bytes.ends_with(b".jsonl") {
            let name = Path::new(std::ffi::OsStr::from_bytes(bytes));
            pin_regular(dir, name)?.ok_or(Error::UnsafeFile)?;
        }
    }
    Ok(())
}

/// Match the guest's private state directory, read/write lock and bounded
/// record reader without creating metadata during a migration preview.
pub(super) fn guest_terminal_bytes(ws: &File) -> Result<Option<Vec<u8>>> {
    let Some(dir) = preview_dir(ws, "home/.bay")? else {
        return Ok(None);
    };
    if dir.metadata()?.mode() & 0o722 != 0o700 {
        return Err(Error::UnsafeFile);
    }
    if let Some(lock) = pin_regular(&dir, Path::new("lock"))? {
        if lock.metadata()?.mode() & 0o600 != 0o600 {
            return Err(Error::UnsafeFile);
        }
    }
    let Some(handle) = pin_regular(&dir, Path::new("terminal.json"))? else {
        return Ok(None);
    };
    const MAX: u64 = 512 * 1024;
    let before = handle.metadata()?;
    if before.mode() & 0o7533 != 0o400 || before.len() > MAX {
        return Err(Error::UnsafeFile);
    }
    let file = reopen(&handle)?;
    let mut data = Vec::with_capacity(before.len() as usize);
    (&file).take(MAX + 1).read_to_end(&mut data)?;
    let after = file.metadata()?;
    if before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
        || after.nlink() != 1
        || data.len() as u64 != before.len()
    {
        return Err(Error::UnsafeFile);
    }
    Ok(Some(data))
}

pub(super) fn small(ws: &File, path: &str, limit: u64) -> Result<Option<Vec<u8>>> {
    let Some(file) = regular(ws, Path::new(path))? else {
        return Ok(None);
    };
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        return Err(Error::UnsafeFile);
    }
    Ok(Some(data))
}

pub(super) fn transcript_id(sessions: Sessions, path: &str) -> Option<&str> {
    let relative = path.strip_prefix(sessions.guest())?.strip_prefix('/')?;
    if path.len() > 4096
        || path.chars().any(char::is_control)
        || relative.split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return None;
    }
    let name = relative.rsplit('/').next()?;
    let (prefix, id) = name.strip_suffix(".jsonl")?.rsplit_once('_')?;
    (!prefix.is_empty() && valid_id(id)).then_some(id)
}

#[derive(Deserialize)]
struct Header {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    cwd: String,
    version: Option<u32>,
    v: Option<u32>,
}

/// Guest observation must still permit quiesce and switching away from an
/// unsupported transcript. Only a cold launch authorizes future appends.
pub fn guest_journal_cwd(file: File, id: &str, mode: &str, cold_launch: bool) -> Result<String> {
    let sessions = match mode {
        "omp" => Sessions::Omp,
        "pi" => Sessions::Pi,
        _ => return Err(Error::Arguments),
    };
    read_header(file, id, cold_launch.then_some(sessions))
}

fn read_header(file: File, id: &str, launch: Option<Sessions>) -> Result<String> {
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    for slot in 0..2 {
        line.clear();
        reader.by_ref().take(65536).read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Err(Error::Header);
        }
        let header: Header = serde_json::from_slice(&line).map_err(|_| Error::Header)?;
        if slot == 0 && header.kind == "title" {
            // Pi reads the first line as its session header. Only OMP
            // understands the optional v1 title preceding a v3 session.
            if launch.is_some() && (launch == Some(Sessions::Pi) || header.v != Some(1)) {
                return Err(Error::Header);
            }
            continue;
        }
        if header.kind != "session" || header.id != id {
            return Err(Error::Header);
        }
        if launch.is_some() {
            if header.version != Some(3) {
                return Err(Error::Header);
            }
            check_journal_tail(reader.get_ref())?;
        }
        return Ok(header.cwd);
    }
    Err(Error::Header)
}

/// Check the same open file as the session header, without reading message
/// bodies or moving the cursor. Only for a stopped native writer.
fn check_journal_tail(file: &File) -> Result<()> {
    let end = file.metadata()?.len().checked_sub(1).ok_or(Error::Header)?;
    let mut last = [0];
    file.read_exact_at(&mut last, end)?;
    if last != [b'\n'] {
        return Err(Error::IncompleteRecord);
    }
    Ok(())
}

struct Search<'a> {
    sessions: Sessions,
    id: &'a str,
    // None observes a retired guest entry before reconfiguration, never
    // authorizing a launch or an append to the old journal.
    launch_cwd: Option<&'a str>,
    suffix: String,
    remaining: usize,
    found: Option<String>,
}

impl Search<'_> {
    fn visit(&mut self, dir: &File, guest: &mut PathBuf, depth: usize) -> Result<()> {
        if depth > 16 {
            return Err(Error::HistoryLimit);
        }
        for entry in Dir::read_from(dir)? {
            let entry = entry?;
            let bytes = entry.file_name().to_bytes();
            if matches!(bytes, b"." | b"..") {
                continue;
            }
            self.remaining = self.remaining.checked_sub(1).ok_or(Error::HistoryLimit)?;
            let name = Path::new(std::ffi::OsStr::from_bytes(bytes));
            let kind = match entry.file_type() {
                FileType::Unknown => {
                    FileType::from_raw_mode(statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode)
                }
                known => known,
            };
            if bytes.ends_with(self.suffix.as_bytes()) {
                if self.found.is_some() {
                    return Err(Error::Ambiguous);
                }
                let file = regular(dir, name)?.ok_or(Error::Missing)?;
                guest.push(name);
                let path = guest.to_str().ok_or(Error::UnsafeFile)?;
                if let Some(cwd) = self.launch_cwd {
                    if transcript_id(self.sessions, path) != Some(self.id) {
                        return Err(Error::UnsafeFile);
                    }
                    if read_header(file, self.id, Some(self.sessions))? != cwd {
                        return Err(Error::Header);
                    }
                } else {
                    super::check_cwd(&read_header(file, self.id, None)?)?;
                }
                self.found = Some(path.to_owned());
                guest.pop();
            } else if kind == FileType::Directory {
                let child = below(dir, name, DIRECTORY)?.ok_or(Error::UnsafeFile)?;
                guest.push(name);
                self.visit(&child, guest, depth + 1)?;
                guest.pop();
            } else if kind == FileType::Symlink {
                return Err(Error::UnsafeFile);
            }
        }
        Ok(())
    }
}

pub(super) fn find(ws: &File, sessions: Sessions, id: &str, cwd: &str) -> Result<Option<String>> {
    search(ws, sessions, id, Some(cwd), MAX_ENTRIES)
}

pub(super) fn observe_guest(ws: &Path, mode: &str, id: &str) -> Result<()> {
    let sessions = match mode {
        "omp" => Sessions::Omp,
        "pi" => Sessions::Pi,
        _ => return Err(Error::Record),
    };
    if !valid_id(id) {
        return Err(Error::Record);
    }
    search(&workspace(ws)?, sessions, id, None, MAX_ENTRIES).map(drop)
}

pub(super) fn require_unused(ws: &File, sessions: Sessions, id: &str, cwd: &str) -> Result<()> {
    // Keep the resulting history discoverable after adding one journal.
    if search(ws, sessions, id, Some(cwd), MAX_ENTRIES - 1)?.is_some() {
        return Err(Error::Collision);
    }
    Ok(())
}

fn search(
    ws: &File,
    sessions: Sessions,
    id: &str,
    launch_cwd: Option<&str>,
    remaining: usize,
) -> Result<Option<String>> {
    let Some(root) = below(ws, Path::new(sessions.root()), DIRECTORY)? else {
        return Ok(None);
    };
    let mut search = Search {
        sessions,
        id,
        launch_cwd,
        suffix: format!("{id}.jsonl"),
        remaining,
        found: None,
    };
    search.visit(&root, &mut PathBuf::from(sessions.guest()), 0)?;
    Ok(search.found)
}
