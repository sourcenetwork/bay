use crate::object::{Content, Deduplication, Destination, Writer};
use crate::{Error, Result, check, disk};
use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, UTIME_OMIT};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

type Entries = BTreeMap<String, Entry>;

// Only for one locked pass over retained file trees in the same object store.
// No paths, plaintext, session objects or cross-invocation trust.
#[derive(Default)]
pub(crate) struct VerifiedFiles(HashSet<[u8; 32]>);

impl VerifiedFiles {
    const LIMIT: usize = 2048;

    fn verify(&mut self, objects: &Path, content: &Content, layout: Deduplication) -> Result<()> {
        if content.size < 64 << 10 {
            return content.stream(objects, layout, io::sink());
        }
        // A whole-file hash alone cannot authenticate the chunk references
        // in another manifest. Include lengths, order and multiplicity.
        let mut hash = Sha256::new();
        serde_json::to_writer(&mut hash, &(layout, content))?;
        let key: [u8; 32] = hash.finalize().into();
        if !self.0.contains(&key) {
            content.stream(objects, layout, io::sink())?;
            if self.0.len() < Self::LIMIT {
                self.0.insert(key);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, Copy, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    dev: u64,
    ino: u64,
}

impl Identity {
    pub fn of(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tree {
    pub root: Identity,
    entries: Entries,
    // Storage is not part of the portable logical tree digest. A partial
    // Restore may temporarily combine two layouts while staging its output.
    #[serde(default, skip_serializing_if = "Deduplication::is_chunked")]
    pub(crate) deduplication: Deduplication,
    #[serde(skip)]
    selection: Option<(String, Deduplication)>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Entry {
    mode: u32,
    seconds: i64,
    nanos: i64,
    kind: Kind,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Directory,
    File(Content),
    Symlink(String),
    Hardlink(String),
}

fn selected(scope: &str, name: &str) -> bool {
    name == scope || name.strip_prefix(scope).is_some_and(|s| s.starts_with('/'))
}

fn parent(name: &str) -> &str {
    name.rsplit_once('/').map_or("", |(p, _)| p)
}

fn git_admin(path: &str) -> bool {
    path.split('/')
        .any(|part| part.eq_ignore_ascii_case(".git"))
}

// Expand links within the inventory, never against the host filesystem. Checking
// each link lexically in isolation misses a/../ escapes through a second link.
fn safe_link(entries: &Entries, name: &str, target: &str) -> Result<()> {
    check(
        !target.is_empty()
            && !target.starts_with('/')
            && !target.contains('\0')
            && target.len() < 4096,
        "absolute, empty or malformed symlink",
    )?;
    let mut current = PathBuf::from(parent(name));
    let mut pending: VecDeque<_> = target.split('/').collect();
    let mut links = 1;
    while let Some(part) = pending.pop_front() {
        match part {
            "" | "." => continue,
            ".." => check(current.pop(), "symlink escapes project")?,
            next => {
                current.push(next);
                let key = current
                    .to_str()
                    .ok_or(Error::Invalid("invalid link text"))?;
                if let Some(Entry {
                    kind: Kind::Symlink(link),
                    ..
                }) = entries.get(key)
                {
                    links += 1;
                    check(
                        links <= 40 && !link.starts_with('/'),
                        "cyclic or escaping symlink chain",
                    )?;
                    current.pop();
                    for part in link.split('/').rev() {
                        pending.push_front(part);
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate(entries: &Entries) -> Result<()> {
    let is_dir = |p: &str| matches!(entries.get(p).map(|e| &e.kind), Some(Kind::Directory));
    check(is_dir(""), "missing directory root")?;
    for (path, entry) in entries {
        if !path.is_empty() {
            check(
                path.len() < 4096
                    && !path.contains('\0')
                    && path.split('/').all(|c| !matches!(c, "" | "." | ".."))
                    && is_dir(parent(path)),
                "unsafe path or non-directory parent in checkpoint",
            )?;
        }
        check(
            entry.mode <= 0o777 && (0..1_000_000_000).contains(&entry.nanos),
            "invalid mode or timestamp",
        )?;
        if git_admin(path) {
            let leaf = path.rsplit('/').next().unwrap_or("");
            if leaf.eq_ignore_ascii_case(".git") && !is_dir(path)
                || matches!(entry.kind, Kind::Symlink(_))
                || path.ends_with("/objects/info/alternates")
                || path.ends_with("/objects/info/http-alternates")
                || leaf == "commondir"
            {
                return Err(Error::Unsupported(
                    path.into(),
                    "external or linked Git metadata",
                ));
            }
        }
        match &entry.kind {
            Kind::Symlink(target) => safe_link(entries, path, target)?,
            Kind::Hardlink(target) => {
                let main = entries
                    .get(target)
                    .ok_or(Error::Invalid("unknown hardlink target"))?;
                check(
                    target < path
                        && matches!(main.kind, Kind::File(_))
                        && entry.mode == main.mode
                        && entry.seconds == main.seconds
                        && entry.nanos == main.nanos,
                    "invalid hardlink group",
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn metadata(path: &Path, dev: u64, mount: u64) -> Result<Metadata> {
    let meta = path.symlink_metadata()?;
    let reason = if meta.dev() != dev || disk::mount(path)? != mount {
        "nested mount or subvolume"
    } else if meta.uid() != rustix::process::geteuid().as_raw()
        || meta.gid() != rustix::process::getegid().as_raw()
    {
        "foreign ownership"
    } else if meta.mode() & 0o7000 != 0 {
        "special permission bits"
    } else if !meta.is_dir() && !meta.is_file() && !meta.is_symlink() {
        "special file"
    } else if meta.is_dir() && meta.mode() & 0o500 != 0o500
        || meta.is_file() && meta.mode() & 0o400 == 0
    {
        "unreadable project entry"
    } else if rustix::fs::llistxattr_query(path)? != 0 {
        "extended attributes or ACLs"
    } else {
        return Ok(meta);
    };
    Err(Error::Unsupported(path.to_owned(), reason))
}

#[cfg(test)]
#[test]
fn a_full_verification_cache_still_checks_uncached_files() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut checked = VerifiedFiles::default();
    for n in 0..VerifiedFiles::LIMIT {
        let mut key = [0u8; 32];
        key[..8].copy_from_slice(&(n as u64).to_le_bytes());
        checked.0.insert(key);
    }
    let file = tmp.path().join("data");
    fs::write(&file, vec![42; 65536])?;
    let content = Writer::new(None).capture(&mut File::open(file)?, 65536)?;
    assert!(
        checked
            .verify(tmp.path(), &content, Deduplication::Chunked)
            .is_err()
    );
    Ok(())
}

#[test]
fn final_inventory_detects_late_edits_on_each_entry_kind() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("project");
    let objects = tmp.path().join("objects");
    disk::mkdir(&root)?;
    disk::mkdir(&objects)?;
    let file = root.join("a");
    let alias = root.join("alias");
    let link = root.join("link");
    let empty = root.join("empty");
    fs::write(&file, "initial")?;
    fs::hard_link(&file, &alias)?;
    symlink("a", &link)?;
    disk::mkdir(&empty)?;
    // Exercise the full fallback even on a host where inotify works.
    let capture = || {
        Tree::capture(
            &root,
            Destination {
                dir: &objects,
                encoding: crate::object::Encoding::default(),
            },
            &mut ChangeWatch {
                fd: None,
                remaining: 0,
            },
        )
    };
    let (tree, stamp) = capture()?;
    stamp.recheck(&root, &tree)?;
    let (mut tree, stamp) = capture()?;
    tree.root = Identity::of(&empty.symlink_metadata()?);
    assert!(stamp.recheck(&root, &tree).is_err());
    let (tree, stamp) = capture()?;
    fs::write(&alias, "changed length")?;
    assert!(stamp.recheck(&root, &tree).is_err());
    let (tree, stamp) = capture()?;
    fs::remove_file(&alias)?;
    fs::copy(&file, &alias)?;
    assert!(stamp.recheck(&root, &tree).is_err());
    let (tree, stamp) = capture()?;
    symlink("alias", root.join("new"))?;
    fs::rename(root.join("new"), link)?;
    assert!(stamp.recheck(&root, &tree).is_err());
    let (tree, stamp) = capture()?;
    disk::mkdir(&empty.join("new"))?;
    assert!(stamp.recheck(&root, &tree).is_err());
    Ok(())
}

// Ephemeral only. The ordered manifest already owns the path, mode and mtime.
// A stamp detects writers missed by the caller's fence, not snapshot isolation.
#[derive(PartialEq)]
struct Stamp {
    inode: u64,
    links: u64,
    size: u64,
    changed: i64,
    nanos: i64,
}

impl Stamp {
    fn of(m: &Metadata) -> Self {
        Self {
            inode: m.ino(),
            links: m.nlink(),
            size: m.len(),
            changed: m.ctime(),
            nanos: m.ctime_nsec(),
        }
    }
}

// One bounded notification queue per capture, shared across both sides. Any
// event invalidates the pass, including overflow and watch loss. A quiet or
// unavailable queue is never evidence of equality: still hash and restat.
pub(crate) struct ChangeWatch {
    fd: Option<std::os::fd::OwnedFd>,
    remaining: usize,
}

impl ChangeWatch {
    pub(crate) fn new() -> Self {
        use rustix::fs::inotify::{CreateFlags, init};
        Self {
            fd: init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).ok(),
            remaining: 4096,
        }
    }

    fn directory(&mut self, path: &Path) {
        use rustix::fs::inotify::{WatchFlags as W, add_watch};
        let Some(fd) = &self.fd else { return };
        if self.remaining == 0 {
            return;
        }
        let events = W::ONLYDIR
            | W::DONT_FOLLOW
            | W::ATTRIB
            | W::CREATE
            | W::DELETE
            | W::DELETE_SELF
            | W::MODIFY
            | W::MOVE_SELF
            | W::MOVED_FROM
            | W::MOVED_TO;
        if add_watch(fd, path, events).is_ok() {
            self.remaining -= 1;
        } else {
            // Preserve invalidations already queued. Avoid further resource
            // pressure and rely on the full scan for unwatched directories.
            self.remaining = 0;
        }
    }

    pub(crate) fn check(self) -> Result<()> {
        if let Some(fd) = self.fd {
            let mut buffer = [0u8; 512];
            match rustix::io::read(&fd, &mut buffer[..]) {
                Err(rustix::io::Errno::AGAIN) => (),
                Err(err) => return Err(io::Error::from(err).into()),
                Ok(_) => {
                    return Err(Error::Invalid(
                        "project change or watch interruption during checkpoint; stop external writers and review again",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[test]
fn change_watch_invalidates_an_already_rechecked_side() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let mut watch = ChangeWatch::new();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    for dir in [&first, &second] {
        disk::mkdir(dir)?;
        watch.directory(dir);
    }
    assert!(
        watch.fd.is_some() && watch.remaining > 0,
        "live invalidation test requires two available inotify watches"
    );
    let path = first.join("file");
    // Failed registration later in the scan must not discard earlier watches.
    watch.directory(&temp.path().join("missing"));
    fs::write(&path, "new")?;
    assert!(watch.check().is_err());
    let mut watch = ChangeWatch::new();
    watch.directory(&second);
    assert!(
        watch.fd.is_some() && watch.remaining > 0,
        "watch loss test requires inotify"
    );
    fs::remove_dir(&second)?;
    assert!(watch.check().is_err());
    Ok(())
}

pub(crate) struct Inventory {
    mount: u64,
    stamps: Vec<Stamp>,
}

impl Inventory {
    pub(crate) fn recheck(self, root: &Path, tree: &Tree) -> Result<()> {
        check(
            self.stamps.len() == tree.entries.len(),
            "checkpoint inventory mismatch",
        )?;
        // Children before parents: detect additions, removals and replacements
        // in previously visited directories, including initially empty ones.
        for ((name, entry), stamp) in tree.entries.iter().zip(self.stamps).rev() {
            let path = if name.is_empty() {
                root.to_owned()
            } else {
                root.join(name)
            };
            let now = path.symlink_metadata()?;
            check(
                now.dev() == tree.root.dev
                    && (!name.is_empty() || now.ino() == tree.root.ino)
                    && Stamp::of(&now) == stamp
                    && now.mode() & 0o777 == entry.mode
                    && now.mtime() == entry.seconds
                    && now.mtime_nsec() == entry.nanos
                    && disk::mount(&path)? == self.mount,
                "project entry changed during checkpoint",
            )?;
        }
        Ok(())
    }
}

impl Tree {
    pub fn scan(root: &Path, objects: Option<Destination<'_>>) -> Result<Self> {
        Self::scan_inner(root, objects, None, None)
    }

    pub(crate) fn capture(
        root: &Path,
        objects: Destination<'_>,
        watch: &mut ChangeWatch,
    ) -> Result<(Self, Inventory)> {
        Self::watched(root, Some(objects), watch)
    }

    pub(crate) fn watched(
        root: &Path,
        objects: Option<Destination<'_>>,
        watch: &mut ChangeWatch,
    ) -> Result<(Self, Inventory)> {
        let mut stamps = Vec::new();
        let mount = disk::mount(root)?;
        let tree = Self::scan_inner(root, objects, Some(&mut stamps), Some(watch))?;
        Ok((tree, Inventory { mount, stamps }))
    }

    // Requires an externally fenced root. Inventory hardlink groups and mounts
    // before reading any file bytes, including those of externally linked files.
    fn scan_inner(
        root: &Path,
        objects: Option<Destination<'_>>,
        stamps: Option<&mut Vec<Stamp>>,
        mut watch: Option<&mut ChangeWatch>,
    ) -> Result<Self> {
        let root_meta = root.symlink_metadata()?;
        check(
            root_meta.is_dir(),
            "project root is missing or not a physical directory",
        )?;
        let identity = Identity::of(&root_meta);
        let mount = disk::mount(root)?;
        let mut inventory = BTreeMap::new();
        let mut pending = vec![String::new()];
        while let Some(name) = pending.pop() {
            let path = root.join(&name);
            let meta = metadata(&path, identity.dev, mount)?;
            if name.is_empty() {
                check(
                    Identity::of(&meta) == identity,
                    "project root changed before inventory",
                )?;
            }
            if meta.is_dir() {
                if let Some(watch) = watch.as_deref_mut() {
                    watch.directory(if name.is_empty() { root } else { &path });
                }
                for item in fs::read_dir(&path)? {
                    let leaf = item?
                        .file_name()
                        .into_string()
                        .map_err(|_| Error::Invalid("unsupported non-UTF-8 path"))?;
                    let relative = if name.is_empty() {
                        leaf
                    } else {
                        format!("{name}/{leaf}")
                    };
                    pending.push(relative);
                }
                if objects.is_some() {
                    File::open(&path)?.sync_all()?;
                }
            }
            check(
                inventory.insert(name, meta).is_none(),
                "duplicate project path",
            )?;
        }
        let mut links: HashMap<u64, (String, u64)> = HashMap::new();
        for (name, meta) in &inventory {
            if meta.is_file() && meta.nlink() > 1 {
                let (_, count) = links
                    .entry(meta.ino())
                    .or_insert_with(|| (name.clone(), meta.nlink()));
                *count = count
                    .checked_sub(1)
                    .ok_or(Error::Invalid("hardlink count changed"))?;
            } else if meta.is_symlink() {
                check(meta.nlink() == 1, "hard-linked symlink unsupported")?;
            }
        }
        check(
            links.values().all(|(_, n)| *n == 0),
            "hardlink escapes project",
        )?;
        if let Some(stamps) = stamps {
            stamps.extend(inventory.values().map(Stamp::of));
        }
        let mut entries = Entries::new();
        let mut writer = Writer::new(objects);
        for (name, meta) in inventory {
            let path = root.join(&name);
            let kind = if meta.is_dir() {
                Kind::Directory
            } else if meta.is_symlink() {
                let text = fs::read_link(&path)?
                    .into_os_string()
                    .into_string()
                    .map_err(|_| Error::Invalid("unsupported non-UTF-8 symlink"))?;
                Kind::Symlink(text)
            } else if let Some((target, _)) = links.get(&meta.ino()).filter(|(p, _)| *p != name) {
                Kind::Hardlink(target.clone())
            } else {
                let mut file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOATIME)
                    .open(&path)?;
                let start = file.metadata()?;
                check(
                    start.is_file() && Identity::of(&start) == Identity::of(&meta),
                    "file replaced during capture",
                )?;
                if objects.is_some() {
                    file.sync_all()?;
                }
                let content = writer.capture(&mut file, meta.len())?;
                let end = file.metadata()?;
                check(
                    end.len() == meta.len()
                        && end.ctime() == meta.ctime()
                        && end.ctime_nsec() == meta.ctime_nsec(),
                    "file changed during capture",
                )?;
                Kind::File(content)
            };
            entries.insert(
                name,
                Entry {
                    mode: meta.mode() & 0o777,
                    seconds: meta.mtime(),
                    nanos: meta.mtime_nsec(),
                    kind,
                },
            );
        }
        validate(&entries)?;
        if let Some(dest) = objects {
            disk::private_dir(dest.dir)?.sync_all()?;
        }
        Ok(Self {
            root: identity,
            entries,
            deduplication: objects
                .map(|d| d.encoding.deduplication)
                .unwrap_or_default(),
            selection: None,
        })
    }

    pub(crate) fn paths(&self) -> impl Iterator<Item = &str> {
        self.entries
            .keys()
            .map(String::as_str)
            .filter(|p| !p.is_empty())
    }

    /// One line per reviewed path. Do not print content, link targets or
    /// per-file digests. Escape even printable Unicode to avoid bidi controls.
    pub(crate) fn write_inventory(&self, out: &mut dyn io::Write, limit: usize) -> Result<usize> {
        for (name, entry) in self.entries.iter().take(limit) {
            let (kind, size) = match &entry.kind {
                Kind::Directory => ("directory", 0),
                Kind::File(content) => ("file", content.size),
                Kind::Symlink(_) => ("symlink", 0),
                Kind::Hardlink(_) => ("hardlink", 0),
            };
            let path = if name.is_empty() { "." } else { name };
            writeln!(
                out,
                "{kind}\t{:04o}\t{size}\t{}",
                entry.mode,
                path.escape_default()
            )?;
        }
        out.flush()?;
        Ok(self.entries.len().saturating_sub(limit))
    }

    pub fn file_count(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| !matches!(entry.kind, Kind::Directory))
            .count()
    }

    pub(crate) fn root_mode(&self) -> u32 {
        self.entries[""].mode
    }

    pub fn digest(&self) -> Result<String> {
        disk::digest(&self.entries)
    }

    pub fn bytes(&self) -> Result<u64> {
        self.entries
            .values()
            .try_fold(0u64, |total, e| match &e.kind {
                Kind::File(content) => total
                    .checked_add(content.size)
                    .ok_or(Error::Invalid("project size overflow")),
                _ => Ok(total),
            })
    }

    pub(crate) fn read_file(&self, objects: &Path, path: &str, limit: usize) -> Result<Vec<u8>> {
        validate(&self.entries)?;
        let Some(Kind::File(content)) = self.entries.get(path).map(|entry| &entry.kind) else {
            return Err(Error::Invalid("expected a saved regular file"));
        };
        check(
            !git_admin(path)
                && content.size <= limit as u64
                && !self
                    .entries
                    .values()
                    .any(|entry| matches!(&entry.kind, Kind::Hardlink(to) if to == path)),
            "selected file is protected, linked or exceeds the limit",
        )?;
        let mut data = Vec::with_capacity(content.size as usize);
        content.stream(objects, self.layout(path), &mut data)?;
        Ok(data)
    }

    pub(crate) fn add_private_file(
        &mut self,
        objects: Destination<'_>,
        path: &str,
        bytes: &[u8],
    ) -> Result<()> {
        check(
            !git_admin(path)
                && !self
                    .entries
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case(path)),
            "expected a new private file",
        )?;
        self.write_result(objects, path, bytes, 0o600)
    }

    fn write_result(
        &mut self,
        objects: Destination<'_>,
        path: &str,
        bytes: &[u8],
        mode: u32,
    ) -> Result<()> {
        let content = Content::capture_bytes(objects, bytes)?;
        // A result can replace a source built earlier in this same second.
        let modified = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::Invalid("system clock predates Unix epoch"))?;
        let entry = Entry {
            mode,
            seconds: modified.as_secs() as i64,
            nanos: i64::from(modified.subsec_nanos()),
            kind: Kind::File(content),
        };
        self.entries.insert(path.into(), entry);
        validate(&self.entries)
    }

    pub(crate) fn accept_file(
        &mut self,
        objects: Destination<'_>,
        path: &str,
        bytes: &[u8],
        mode: u32,
    ) -> Result<()> {
        check(
            !git_admin(path)
                && path
                    .split('/')
                    .all(|part| !part.is_empty() && !part.starts_with('.'))
                && !path.contains('\\')
                && !path.chars().any(char::is_control)
                && matches!(
                    self.entries.get(parent(path)).map(|e| &e.kind),
                    Some(Kind::Directory)
                )
                && mode & !0o755 == 0
                && mode & 0o400 != 0
                && self
                    .entries
                    .get(path)
                    .is_none_or(|old| matches!(old.kind, Kind::File(_)))
                && !self
                    .entries
                    .values()
                    .any(|e| matches!(&e.kind,Kind::Hardlink(target) if target==path)),
            "Trial import requires an independent regular project file",
        )?;
        self.write_result(objects, path, bytes, mode)
    }

    // Select before extraction, including both ends of every hard link in
    // the check. Dropping an unselected alias must not make a file eligible.
    pub(crate) fn trial_inputs(&mut self, paths: &[String], limit: u64) -> Result<()> {
        let mut roots = HashSet::new();
        for path in paths {
            check(
                !path.is_empty()
                    && !path.starts_with('.')
                    && !path.contains('/')
                    && self.entries.contains_key(path)
                    && roots.insert(path.as_str()),
                "select distinct existing non-hidden top-level inputs",
            )?;
        }
        check(!roots.is_empty(), "select at least one Trial input")?;
        let selected = |path: &str| roots.contains(path.split('/').next().unwrap());
        for (path, entry) in &self.entries {
            if let Kind::Hardlink(target) = &entry.kind {
                check(
                    !selected(path) && !selected(target),
                    "linked files cannot be Trial selections",
                )?;
            }
            if selected(path) {
                check(
                    !path.split('/').any(|part| part.starts_with('.')),
                    "hidden input in Trial selection",
                )?;
                check(
                    !matches!(entry.kind, Kind::Symlink(_)),
                    "Symbolic links may be in the workspace but cannot be Trial selections. Review and select the regular file instead.",
                )?;
            }
        }
        self.entries.retain(|p, _| p.is_empty() || selected(p));
        check(self.bytes()? <= limit, "Trial input byte limit exceeded")
    }

    pub(crate) fn trial_entries(&self) -> impl Iterator<Item = crate::TrialEntry<'_>> {
        self.entries
            .iter()
            .filter(|(path, _)| !path.is_empty())
            .map(|(path, entry)| {
                let file = match &entry.kind {
                    Kind::File(content) => Some((content.size, content.sha256.as_str())),
                    Kind::Directory => None,
                    _ => unreachable!("trial_inputs rejects links"),
                };
                crate::TrialEntry {
                    path,
                    mode: entry.mode,
                    file,
                }
            })
    }

    /// Compose a complete replacement while retaining all unselected entries.
    /// Scope is an inventory key, not a pathname resolved through symlinks.
    pub fn select(&mut self, saved: Self, scope: &str) -> Result<crate::Preview> {
        let inside = |name: &str| selected(scope, name);
        check(
            !scope.is_empty()
                && (saved.entries.contains_key(scope) || self.entries.contains_key(scope)),
            "select an existing project entry in either tree",
        )?;
        for (name, entry) in self.entries.iter().chain(&saved.entries) {
            check(
                !inside(name) || !git_admin(name),
                "Git administration requires whole-project restore",
            )?;
            if let Kind::Hardlink(target) = &entry.kind {
                check(
                    inside(name) == inside(target),
                    "hardlink crosses restore selection",
                )?;
            }
        }
        let changes = self.changes_matching(&saved, Some(scope));
        if saved.deduplication != self.deduplication {
            self.selection = Some((scope.to_owned(), saved.deduplication));
        }
        self.entries.retain(|name, _| !inside(name));
        self.entries
            .extend(saved.entries.into_iter().filter(|(name, _)| inside(name)));
        validate(&self.entries)?;
        Ok(changes)
    }

    pub(crate) fn same_files(&self, other: &Self) -> bool {
        fn all(tree: &Tree) -> impl Iterator<Item = (&String, u32, &Kind)> {
            tree.entries
                .iter()
                .map(|(name, entry)| (name, entry.mode, &entry.kind))
        }
        all(self).eq(all(other))
    }

    pub fn matches_project(&self, other: &Self) -> bool {
        fn project(tree: &Tree) -> impl Iterator<Item = (&String, u32, &Kind)> {
            tree.entries
                .iter()
                .filter(|(name, _)| !name.is_empty() && !git_admin(name))
                .map(|(name, entry)| (name, entry.mode, &entry.kind))
        }
        project(self).eq(project(other))
    }

    pub fn changes(&self, target: &Self) -> crate::Preview {
        self.changes_matching(target, None)
    }

    fn changes_matching(&self, target: &Self, scope: Option<&str>) -> crate::Preview {
        let include = |name: &str| scope.is_none_or(|key| selected(key, name));
        let mut preview = crate::Preview::default();
        for (name, next) in &target.entries {
            if !include(name) {
                continue;
            }
            match self.entries.get(name) {
                None => preview.added.push(name.clone()),
                Some(old) if old != next => preview.modified.push(if name.is_empty() {
                    ".".to_owned()
                } else {
                    name.clone()
                }),
                _ => {}
            }
        }
        for name in self.entries.keys() {
            if include(name) && !target.entries.contains_key(name) {
                preview.removed.push(name.clone());
            }
        }
        preview
    }

    fn layout(&self, name: &str) -> Deduplication {
        match &self.selection {
            Some((scope, layout)) if selected(scope, name) => *layout,
            _ => self.deduplication,
        }
    }

    pub fn objects(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .filter_map(|(name, entry)| {
                let Kind::File(content) = &entry.kind else {
                    return None;
                };
                let packed = content.packed(self.layout(name));
                let chunks = if packed { &[][..] } else { &content.chunks[..] };
                Some(
                    packed
                        .then_some(content.sha256.as_str())
                        .into_iter()
                        .chain(chunks.iter().map(|chunk| chunk.sha256.as_str())),
                )
            })
            .flatten()
    }

    pub fn verify(&self, objects: &Path) -> Result<()> {
        self.verify_files(objects, None)
    }

    pub(crate) fn verify_files(
        &self,
        objects: &Path,
        mut checked: Option<&mut VerifiedFiles>,
    ) -> Result<()> {
        validate(&self.entries)?;
        for (name, entry) in &self.entries {
            if let Kind::File(content) = &entry.kind {
                let layout = self.layout(name);
                match checked.as_deref_mut() {
                    Some(files) => files.verify(objects, content, layout)?,
                    None => content.stream(objects, layout, io::sink())?,
                }
            }
        }
        Ok(())
    }

    // The root and every parent are created privately. Paths are canonical,
    // parent-first and never descend through a link, even in a forged manifest.
    pub fn extract(&self, objects: &Path, dest: &Path, private: bool) -> Result<Identity> {
        validate(&self.entries)?;
        let root = disk::private_dir(dest)?;
        check(
            fs::read_dir(dest)?.next().is_none(),
            "extraction destination must be empty",
        )?;
        let stat = rustix::fs::statvfs(dest)?;
        check(
            stat.f_bavail.saturating_mul(stat.f_frsize) >= self.bytes()?.saturating_add(1 << 20)
                && (stat.f_files == 0 || stat.f_favail >= self.entries.len() as u64 + 4),
            "insufficient space or inodes for extraction",
        )?;
        for (name, entry) in &self.entries {
            if name.is_empty() {
                continue;
            }
            let path = dest.join(name);
            match &entry.kind {
                Kind::Directory => disk::mkdir(&path)?,
                Kind::Symlink(text) => symlink(text, path)?,
                Kind::Hardlink(target) => fs::hard_link(dest.join(target), path)?,
                Kind::File(content) => {
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&path)?;
                    content.stream(objects, self.layout(name), &mut file)?;
                }
            }
        }
        for (name, entry) in self.entries.iter().rev() {
            if matches!(entry.kind, Kind::Hardlink(_)) {
                continue;
            }
            let path = dest.join(name);
            let times = Timestamps {
                last_access: Timespec {
                    tv_sec: 0,
                    tv_nsec: UTIME_OMIT,
                },
                last_modification: Timespec {
                    tv_sec: entry.seconds,
                    tv_nsec: entry.nanos,
                },
            };
            rustix::fs::utimensat(CWD, &path, &times, AtFlags::SYMLINK_NOFOLLOW)?;
            if !matches!(entry.kind, Kind::Symlink(_)) {
                let file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(path)?;
                if !name.is_empty() || !private {
                    file.set_permissions(fs::Permissions::from_mode(entry.mode))?;
                }
                file.sync_all()?;
            }
        }
        root.sync_all()?;
        let mut actual = Self::scan(dest, None)?;
        if private {
            // An extraction may not relax the caller's private root permissions.
            if let Some(entry) = actual.entries.get_mut("") {
                entry.mode = self.entries[""].mode;
            }
        }
        check(
            actual.entries == self.entries,
            "extracted tree differs from checkpoint",
        )?;
        Ok(actual.root)
    }
}
