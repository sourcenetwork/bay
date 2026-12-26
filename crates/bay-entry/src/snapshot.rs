//! Plaintext adapter payload. Its caller must authenticate and encrypt it.
//! V1: adapter tag, length-prefixed native v3 JSONL, then one length-prefixed
//! blob per distinct referenced hash in lexical order, then SHA-256. No paths
//! or independently supplied inventory can authorize importing extra files.

//! OMP V2 appends a length-prefixed self-contained change journal before
//! the digest. Plain transcripts retain the original encoding.
//! V5 prefixes a single length-prefixed private note to the original V1–4
//! body. One digest covers the entire package; no note means no wrapper.

mod bases;
mod changes;
mod delta;
mod transcript;

use crate::history::{self, Sessions, Sessions::*};
use crate::{Error, Result, check_cwd, omp, pi, valid_id};
use rustix::fs::{AtFlags, Dir, OFlags, unlinkat};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use transcript::Journal;

const LIMIT: usize = 16 * 1024 * 1024;
const BLOBS: &str = "home/.omp/agent/blobs";
const PRIVATE_NOTE: &str = "home/private-note";
const RECOVERED_NOTES: &str = "home/.bay/recovered-notes";
const WITH_NOTE: &[u8] = b"bay-entry\0\x05";
const OMP_CHANGES: &[u8] = b"bay-entry\0\x02omp\x03";
const OMP_BASES: &[u8] = b"bay-entry\0\x03omp\x03";
const OMP_DELTAS: &[u8] = b"bay-entry\0\x04omp\x03";

fn adapter(kind: &str, cwd: &str) -> Result<Sessions> {
    check_cwd(cwd)?;
    match kind {
        "omp" => Ok(Omp),
        "pi" => Ok(Pi),
        _ => Err(Error::Arguments),
    }
}

fn tag(sessions: Sessions) -> &'static [u8] {
    match sessions {
        Omp => b"bay-entry\0\x01omp\x03",
        Pi => b"bay-entry\0\x01pi\x03",
    }
}

// OMP stores artifacts (including child conversations) beside foo.jsonl in
// foo/. Don't follow them, omit a sidecar, or adopt an orphan on import.
fn check_sidecars(
    dir: &File,
    name: &str,
    journal: Option<&Journal<'_>>,
    include_attachments: bool,
) -> Result<Option<(File, File)>> {
    let mut changes = None;
    let stem = name
        .strip_suffix(".jsonl")
        .ok_or(Error::UnsafeFile)?
        .as_bytes();
    for (i, entry) in Dir::read_from(dir)?.enumerate() {
        if i >= history::MAX_ENTRIES + 2 {
            return Err(Error::HistoryLimit);
        }
        let entry = entry?;
        let bytes = entry.file_name().to_bytes();
        if let Some(journal) = journal.filter(|_| bytes == stem) {
            changes = sidecar(
                dir,
                Path::new(name).with_extension(""),
                include_attachments.then_some(journal),
            )?;
            continue;
        }
        if bytes != name.as_bytes()
            && bytes
                .strip_prefix(stem)
                .is_some_and(|s| matches!(s.first(), None | Some(b'.' | b'-')))
        {
            return Err(Error::Attachment);
        }
    }
    Ok(changes)
}

fn sidecar(
    dir: &File,
    stem: PathBuf,
    journal: Option<&Journal<'_>>,
) -> Result<Option<(File, File)>> {
    let root = history::below(dir, &stem, history::DIRECTORY)?.ok_or(Error::Attachment)?;
    let mut local = false;
    let mut log = false;
    let mut blobs = false;
    for item in Dir::read_from(&root)? {
        match item?.file_name().to_bytes() {
            b"." | b".." => (),
            b"local" => local = true,
            b"changes.jsonl" => log = true,
            b"blobs" => blobs = true,
            _ => return Err(Error::Attachment),
        }
    }
    if log != blobs || (!local && !log) {
        return Err(Error::Attachment);
    }
    if let Some(journal) = journal.filter(|_| local) {
        mirrors(&root, journal)?;
    }
    log.then(|| changes::open(&root)).transpose()
}

// OMP creates local display copies. Omit only byte-for-byte duplicates
// of media already authorized by the transcript. No child or artifact trees.
fn mirrors(root: &File, journal: &Journal<'_>) -> Result<()> {
    let local =
        history::below(root, Path::new("local"), history::DIRECTORY)?.ok_or(Error::Attachment)?;
    let mut remaining = LIMIT as u64;
    let mut found = false;
    for (index, item) in Dir::read_from(&local)?.enumerate() {
        let item = item?;
        let name = item.file_name().to_str().map_err(|_| Error::Attachment)?;
        if matches!(name, "." | "..") {
            continue;
        }
        // OMP uses an unpadded hexadecimal hint and the image subtype.
        // Neither establishes identity: the entire file must match below.
        let valid = name
            .strip_prefix("image-")
            .and_then(|n| n.split_once('.'))
            .is_some_and(|(key, ext)| {
                matches!(ext, "webp" | "png" | "jpg" | "gif")
                    && (1..=16).contains(&key.len())
                    && key.bytes().all(|b| b.is_ascii_hexdigit())
            });
        if !valid || index >= 4098 {
            return Err(Error::Attachment);
        }
        let file = history::regular(&local, Path::new(name))?.ok_or(Error::Attachment)?;
        let mut hash = Sha256::new();
        let count = std::io::copy(&mut file.take(remaining + 1), &mut hash)?;
        remaining = remaining.checked_sub(count).ok_or(Error::SnapshotLimit)?;
        if !journal.hashes.contains(&format!("{:x}", hash.finalize())) {
            return Err(Error::Attachment);
        }
        found = true;
    }
    found.then_some(()).ok_or(Error::Attachment)
}

// Native OMP can hardlink a typed display alias to the canonical blob.
// Account for *every* link before reopening. No other hardlinks are safe.
fn blob(dir: &File, hash: &str) -> Result<Option<File>> {
    let Some(handle) = history::below(dir, Path::new(hash), OFlags::PATH)? else {
        return Ok(None);
    };
    let meta = handle.metadata()?;
    if !meta.is_file() {
        return Err(Error::Attachment);
    }
    let mut links = 1;
    for ext in [
        "png", "jpg", "gif", "webp", "svg", "mp3", "wav", "m4a", "ogg", "webm", "pcm",
    ] {
        if links == meta.nlink() {
            break;
        }
        let alias = format!("{hash}.{ext}");
        if let Some(link) = history::below(dir, Path::new(&alias), OFlags::PATH)? {
            let other = link.metadata()?;
            if other.dev() == meta.dev() && other.ino() == meta.ino() {
                links += 1;
            }
        }
    }
    if links != meta.nlink() {
        return Err(Error::Attachment);
    }
    Ok(Some(history::reopen(&handle)?))
}

fn append(out: &mut Vec<u8>, file: File) -> Result<&[u8]> {
    let len = file.metadata()?.len();
    let remaining = LIMIT
        .checked_sub(out.len() + 4 + 32)
        .ok_or(Error::SnapshotLimit)?;
    if len > remaining as u64 {
        return Err(Error::SnapshotLimit);
    }
    out.reserve(4 + len as usize + 32);
    out.extend_from_slice(&(len as u32).to_be_bytes());
    let start = out.len();
    if file.take(len + 1).read_to_end(out)? as u64 != len {
        return Err(Error::UnsafeFile);
    }
    Ok(&out[start..])
}

fn verify_blob(hash: &str, data: &[u8]) -> Result<()> {
    if data.is_empty() || format!("{:x}", Sha256::digest(data)) != hash {
        return Err(Error::Attachment);
    }
    Ok(())
}

/// Capture just the requested materialized conversation under the stopped
/// workspace lock. Never consume a live pointer or traverse an artifact tree.
pub fn snapshot(ws: &Path, kind: &str, id: &str, cwd: &str) -> Result<Vec<u8>> {
    snapshot_with_options(ws, kind, id, cwd, true, false)
}

/// Capture an importable conversation, optionally omitting media and including
/// the guest's `/home/dev/private-note`. Other home files are never notes.
/// Like `snapshot`, the returned plaintext requires authenticated encryption.
pub fn snapshot_with_options(
    ws: &Path,
    kind: &str,
    id: &str,
    cwd: &str,
    include_attachments: bool,
    include_private_notes: bool,
) -> Result<Vec<u8>> {
    let sessions = adapter(kind, cwd)?;
    if !valid_id(id) {
        return Err(Error::Id);
    }
    let root = history::workspace(ws)?;
    let guest = history::find(&root, sessions, id, cwd)?.ok_or(Error::Missing)?;
    let relative = Path::new(&guest)
        .strip_prefix(sessions.guest())
        .map_err(|_| Error::UnsafeFile)?;
    let path = Path::new(sessions.root()).join(relative);
    let dir =
        history::below(&root, path.parent().unwrap(), history::DIRECTORY)?.ok_or(Error::Missing)?;
    let name = path
        .file_name()
        .unwrap()
        .to_str()
        .ok_or(Error::UnsafeFile)?;
    let file = history::regular(&dir, Path::new(name))?.ok_or(Error::Missing)?;
    let mut out = Vec::new();
    if include_private_notes {
        if let Some(note) = history::regular(&root, Path::new(PRIVATE_NOTE))? {
            out.extend_from_slice(WITH_NOTE);
            append(&mut out, note)?;
        }
    }
    let start = out.len();
    out.extend_from_slice(tag(sessions));
    let mut raw = Vec::new();
    let journal = if include_attachments {
        Journal::parse(append(&mut out, file)?, sessions, Some(cwd), None)?
    } else {
        let offset = out.len();
        out.extend_from_slice(&[0; 4]);
        let journal = Journal::parse(append(&mut raw, file)?, sessions, Some(cwd), Some(&mut out))?;
        let size = (out.len() - offset - 4) as u32;
        out[offset..offset + 4].copy_from_slice(&size.to_be_bytes());
        journal
    };
    if journal.id != id {
        return Err(Error::Header);
    }
    let changes = check_sidecars(
        &dir,
        name,
        (sessions == Omp).then_some(&journal),
        include_attachments,
    )?;
    if !journal.hashes.is_empty() {
        let dir = history::below(&root, Path::new(BLOBS), history::DIRECTORY)?
            .ok_or(Error::Attachment)?;
        for hash in journal.hashes {
            let source = blob(&dir, &hash)?.ok_or(Error::Attachment)?;
            verify_blob(&hash, append(&mut out, source)?)?;
        }
    }
    drop(raw);
    if let Some((file, dir)) = changes {
        let mut stored = Vec::new();
        let log = append(&mut out, file)?;
        let bases = changes::validate(log, &mut bases::Source::Disk(&dir, &mut stored))?;
        bases.check_inventory(&dir)?;
        if out.len() + stored.len() + 32 > LIMIT {
            return Err(Error::SnapshotLimit);
        }
        let prefix = bases.prefix();
        out[start..start + prefix.len()].copy_from_slice(prefix);
        out.extend_from_slice(&stored);
    }
    out.extend_from_slice(&Sha256::digest(&out));
    Ok(out)
}

fn take<'a>(input: &mut &'a [u8]) -> Result<&'a [u8]> {
    let (length, body) = input.split_first_chunk::<4>().ok_or(Error::Snapshot)?;
    let (part, rest) = body
        .split_at_checked(u32::from_be_bytes(*length) as usize)
        .ok_or(Error::Snapshot)?;
    *input = rest;
    Ok(part)
}

struct Package<'a> {
    note: Option<&'a [u8]>,
    journal: Journal<'a>,
    blobs: Vec<&'a [u8]>,
    changes: Option<&'a [u8]>,
    bases: bases::Bases,
    stored: &'a [u8],
}

fn decode<'a>(data: &'a [u8], expected: Option<(Sessions, &str)>) -> Result<Package<'a>> {
    if data.len() > LIMIT {
        return Err(Error::SnapshotLimit);
    }
    let (body, digest) = data.split_last_chunk::<32>().ok_or(Error::Snapshot)?;
    if Sha256::digest(body)[..] != digest[..] {
        return Err(Error::Snapshot);
    }
    let (note, body) = match body.strip_prefix(WITH_NOTE) {
        Some(mut rest) => (Some(take(&mut rest)?), rest),
        None => (None, body),
    };
    let prefix = change_prefix(body);
    let sessions = if body.starts_with(tag(Omp)) || prefix.is_some() {
        Omp
    } else {
        Pi
    };
    if expected.is_some_and(|(kind, _)| kind != sessions) {
        return Err(Error::Snapshot);
    }
    let mut input = body
        .strip_prefix(prefix.unwrap_or(tag(sessions)))
        .ok_or(Error::Snapshot)?;
    let cwd = expected.map(|(_, cwd)| cwd);
    let journal = Journal::parse(take(&mut input)?, sessions, cwd, None)?;
    let mut blobs = Vec::with_capacity(journal.hashes.len());
    for hash in &journal.hashes {
        let raw = take(&mut input)?;
        verify_blob(hash, raw)?;
        blobs.push(raw);
    }
    let changes = prefix.map(|_| take(&mut input)).transpose()?;
    let stored = input;
    let bases = match changes {
        Some(log) => changes::validate(log, &mut bases::Source::Package(&mut input))?,
        None => bases::Bases::default(),
    };
    if prefix.is_some_and(|p| p != bases.prefix()) || !input.is_empty() {
        return Err(Error::Snapshot);
    }
    Ok(Package {
        note,
        journal,
        blobs,
        changes,
        bases,
        stored,
    })
}

/// Verify all records, the working directory and every attachment without I/O.
pub fn inspect_snapshot(data: &[u8], kind: &str, cwd: &str) -> Result<String> {
    Ok(decode(data, Some((adapter(kind, cwd)?, cwd)))?
        .journal
        .id
        .to_owned())
}

fn change_prefix(data: &[u8]) -> Option<&'static [u8]> {
    [OMP_CHANGES, OMP_BASES, OMP_DELTAS]
        .into_iter()
        .find(|tag| data.starts_with(tag))
}

/// Sizes and versions only. Inline media counts toward the journal size;
/// attachment totals count the unique external blobs in this package.
pub fn snapshot_summary(data: &[u8]) -> Result<serde_json::Value> {
    Ok(inventory(&decode(data, None)?))
}

/// Only for an explicit host review of a conversation. The stop reason
/// describes the last recorded branch, not a trusted result or file changes.
pub fn snapshot_inspection(
    data: &[u8],
    kind: &str,
    cwd: &str,
) -> Result<(serde_json::Value, Option<&'static str>)> {
    let package = decode(data, Some((adapter(kind, cwd)?, cwd)))?;
    Ok((inventory(&package), package.journal.recorded_stop_reason))
}

fn inventory(package: &Package<'_>) -> serde_json::Value {
    let mut summary = serde_json::json!({
        "adapter_version": 1,
        "transcript_version": 3,
        "transcript_bytes": package.journal.bytes.len(),
        "attachment_count": package.blobs.len(),
        "attachment_bytes": package.blobs.iter().map(|b| b.len()).sum::<usize>(),
    });
    if let Some(bytes) = package.changes {
        summary["adapter_version"] = 2.into();
        summary["change_journal_bytes"] = bytes.len().into();
    }
    if !package.stored.is_empty() {
        summary["adapter_version"] = 3.into();
        package.bases.describe(&mut summary);
    }
    if let Some(note) = package.note {
        summary["adapter_version"] = 5.into();
        summary["private_note_bytes"] = note.len().into();
    }
    summary
}

// `decode` already validated every length and the exact end of these regions.
fn frames(mut bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        if bytes.is_empty() {
            return None;
        }
        let start = bytes;
        let record = take(&mut bytes).expect("verified snapshot frame");
        Some(&start[..4 + record.len()])
    })
}

/// Split verified plaintext into independently reusable records. Concatenating
/// in order recovers the exact snapshot. Growing JSONL changes its length field
/// and the final digest, not the boundaries of existing rows or blobs.
pub fn snapshot_records(data: &[u8]) -> Result<impl Iterator<Item = &[u8]>> {
    let package = decode(data, None)?;
    let note_len = package.note.map_or(0, |n| WITH_NOTE.len() + 4 + n.len());
    let (note, body) = data.split_at(note_len);
    let journal = package.journal.bytes;
    let offset = journal.as_ptr() as usize - body.as_ptr() as usize;
    let (header, body) = body.split_at(offset);
    let blob_len = package.blobs.iter().map(|b| 4 + b.len()).sum();
    let (blobs, tail) = body[journal.len()..].split_at(blob_len);
    let change_header = package.changes.map(|_| &tail[..4]);
    let changes = package.changes.unwrap_or_default();
    Ok(package
        .note
        .map(|_| note)
        .into_iter()
        .chain([header])
        .chain(journal.split_inclusive(|&b| b == b'\n'))
        .chain(frames(blobs))
        .chain(change_header)
        .chain(changes.split_inclusive(|&b| b == b'\n'))
        .chain(frames(package.stored))
        .chain([&data[data.len() - 32..]]))
}

fn pinned(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn publish(file: NamedTempFile, path: &Path) -> Result<()> {
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            Error::Collision
        } else {
            Error::Io(e.error)
        }
    })?;
    Ok(())
}

fn install_blob(dir: &File, hash: &str, data: &[u8]) -> Result<bool> {
    if let Some(mut existing) = blob(dir, hash)? {
        if existing.metadata()?.len() != data.len() as u64 {
            return Err(Error::Attachment);
        }
        let mut buf = [0; 8192];
        for chunk in data.chunks(buf.len()) {
            existing.read_exact(&mut buf[..chunk.len()])?;
            if &buf[..chunk.len()] != chunk {
                return Err(Error::Attachment);
            }
        }
        return Ok(false);
    }
    let path = pinned(dir);
    let mut file = NamedTempFile::new_in(&path)?;
    file.write_all(data)?;
    publish(file, &path.join(hash))?;
    Ok(true)
}

impl Package<'_> {
    // Publishing the transcript is the commit point. Stage dependencies first.
    fn install_with_note(
        &self,
        root: &File,
        parent: &File,
        file: NamedTempFile,
        name: &str,
        new_id: &str,
    ) -> Result<()> {
        let Some(note) = self.note else {
            return self.install(root, parent, file, name);
        };
        let dir = history::private_dir(root, RECOVERED_NOTES)?;
        let path = pinned(&dir);
        let mut copy = NamedTempFile::new_in(&path)?;
        copy.write_all(note)?;
        publish(copy, &path.join(new_id))?;
        let result = (|| {
            dir.sync_all()?;
            self.install(root, parent, file, name)
        })();
        if result.is_err() {
            unlinkat(&dir, new_id, AtFlags::empty())?;
            dir.sync_all()?;
        }
        result
    }

    fn install(&self, root: &File, parent: &File, file: NamedTempFile, name: &str) -> Result<()> {
        let commit = || {
            let path = pinned(parent);
            let Some(bytes) = self.changes else {
                return publish(file, &path.join(name));
            };
            let stem = Path::new(name).with_extension("");
            changes::install(parent, &stem, bytes, &self.bases, self.stored)?;
            let result = (|| {
                parent.sync_all()?;
                publish(file, &path.join(name))
            })();
            if result.is_err() {
                std::fs::remove_dir_all(path.join(stem))?;
                parent.sync_all()?;
            }
            result
        };
        if self.blobs.is_empty() {
            return commit();
        }
        let dir = history::private_dir(root, BLOBS)?;
        let mut added = Vec::new();
        let result = (|| {
            for (hash, data) in self.journal.hashes.iter().zip(&self.blobs) {
                if install_blob(&dir, hash, data)? {
                    added.push(hash);
                }
            }
            dir.sync_all()?;
            commit()
        })();
        if result.is_err() && !added.is_empty() {
            for hash in added {
                unlinkat(&dir, hash.as_str(), AtFlags::empty())?;
            }
            dir.sync_all()?;
        }
        result
    }
}

fn destination(
    root: &File,
    sessions: Sessions,
    cwd: &str,
    package: &Package<'_>,
    new_id: &str,
    create: bool,
) -> Result<Option<File>> {
    if !valid_id(new_id) {
        return Err(Error::Id);
    }
    let reserved = match sessions {
        Omp => omp::reserved(root, new_id)?,
        Pi => pi::reserved(root, new_id)?,
    };
    if new_id == package.journal.id || reserved {
        return Err(Error::Collision);
    }
    if package.note.is_some()
        && history::below(root, &Path::new(RECOVERED_NOTES).join(new_id), OFlags::PATH)?.is_some()
    {
        return Err(Error::Collision);
    }
    let bucket;
    let path = match sessions {
        Omp => {
            bucket = omp::bucket(cwd);
            bucket.as_str()
        }
        Pi => sessions.root(),
    };
    let dir = if create {
        Some(history::private_dir(root, path)?)
    } else {
        history::below(root, Path::new(path), history::DIRECTORY)?
    };
    history::require_unused(root, sessions, new_id, cwd)?;
    if let Some(dir) = &dir {
        // Here a matching sidecar belongs to the destination, possibly
        // from an interrupted import. Source validation stays unchanged.
        check_sidecars(dir, &package.journal.filename(new_id), None, false).map_err(|error| {
            match error {
                Error::Attachment => Error::Collision,
                other => other,
            }
        })?;
    }
    Ok(dir)
}

/// Check the actual import namespace without creating the native history directory.
/// This is not a reservation. Import repeats these checks under exclusive custody.
pub fn preview_import(
    ws: &Path,
    data: &[u8],
    kind: &str,
    cwd: &str,
    new_id: &str,
) -> Result<(serde_json::Value, Option<&'static str>)> {
    let sessions = adapter(kind, cwd)?;
    let package = decode(data, Some((sessions, cwd)))?;
    let root = history::workspace(ws)?;
    destination(&root, sessions, cwd, &package, new_id, false)?;
    Ok((inventory(&package), package.journal.recorded_stop_reason))
}

/// Import under the exclusive stopped-workspace lock. Never replace a journal,
/// change an entry selection, or make an already selected lazy ID materialize.
/// Notes go to `/home/dev/.bay/recovered-notes/<new_id>`, never the live note.
pub fn import_snapshot(ws: &Path, data: &[u8], kind: &str, cwd: &str, new_id: &str) -> Result<()> {
    let sessions = adapter(kind, cwd)?;
    let package = decode(data, Some((sessions, cwd)))?;
    let root = history::workspace(ws)?;
    let dir = destination(&root, sessions, cwd, &package, new_id, true)?.ok_or(Error::Missing)?;
    let name = package.journal.filename(new_id);
    let path = pinned(&dir);
    let mut file = NamedTempFile::new_in(&path)?;
    package.journal.write_as(&mut file, new_id)?;
    package.install_with_note(&root, &dir, file, &name, new_id)?;
    dir.sync_all()?;
    Ok(())
}
