//! Host-only transport for an already encrypted backup. The verified
//! ciphertext prefix is the progress record; no counter can get ahead of it.
//! Publication moves that exact inode, leaving the sealed manifest as a receipt.
mod manifest;

use std::fs::{File, Metadata};
use std::io::{self, Seek, Write};
use std::num::NonZeroU64;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

use rustix::fs::{self as sys, CWD, FlockOperation, Mode, OFlags, RenameFlags};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{Error, Result, storage};

const CHUNK: u64 = 1 << 20;
const PAYLOAD: &str = "payload";
const MANIFEST: &str = "manifest";
const CANCELLED: &str = "cancelled";
type Hash = [u8; 32];

#[derive(clap::Args)]
pub(super) struct Args {
    #[arg(long)]
    key: PathBuf,
    #[arg(long, value_name = "NEW_ARCHIVE")]
    out: PathBuf,
    /// Pin the exact encrypted backup. Repeat this digest on every invocation.
    #[arg(long)]
    sha256: Option<String>,
    /// Retire this unpublished copy and release its payload space.
    #[arg(long, requires = "resume", conflicts_with_all = ["inspect","repair","max_chunks","bytes_per_second"])]
    cancel: bool,
    /// Pick a UUID before the first call. Repeating Begin only inspects.
    #[arg(long, value_name = "ID", conflicts_with = "resume")]
    begin: Option<Uuid>,
    /// Refetch damaged staging chunks; never patch a published destination.
    #[arg(long, requires = "resume", conflicts_with_all = ["inspect","max_chunks"])]
    repair: bool,
    /// Continue or reverify a completed copy with the same source and destination.
    #[arg(long, value_name = "ID")]
    resume: Option<Uuid>,
    /// Authenticate progress without copying, finalizing or publishing.
    #[arg(long, requires = "resume", conflicts_with_all = ["max_chunks", "bytes_per_second"])]
    inspect: bool,
    /// Pause after at most N additional 1 MiB chunks (default: finish).
    #[arg(long, value_name = "N")]
    max_chunks: Option<NonZeroU64>,
    /// Stop at an absolute chunk count, even on a repeated Resume.
    #[arg(long,value_name="N",conflicts_with_all=["max_chunks","inspect","cancel","repair"])]
    through_chunk: Option<NonZeroU64>,
    /// Pace new destination writes in bytes per second for this invocation.
    #[arg(long, value_name = "BYTES")]
    bytes_per_second: Option<NonZeroU64>,
    archive: PathBuf,
}

#[derive(Serialize)]
pub(super) struct Progress {
    transfer_id: Uuid,
    phase: &'static str,
    chunk_bytes: u64,
    total_bytes: u64,
    reused_bytes: u64,
    copied_bytes: u64,
    #[serde(skip_serializing_if = "zero")]
    repaired_bytes: u64,
    #[serde(skip_serializing_if = "zero")]
    reused_tail_bytes: u64,
    verified_bytes: u64,
    missing_bytes: u64,
    total_chunks: u64,
    reused_chunks: u64,
    copied_chunks: u64,
    verified_chunks: u64,
    missing_chunks: u64,
}

fn zero(n: &u64) -> bool {
    *n == 0
}

impl Progress {
    fn new(id: Uuid, total: u64, reused: u64, verified: u64) -> Self {
        let total_chunks = total.div_ceil(CHUNK);
        let reused_chunks = reused.div_ceil(CHUNK);
        let verified_chunks = verified.div_ceil(CHUNK);
        Self {
            transfer_id: id,
            phase: if verified == total {
                "complete"
            } else {
                "paused"
            },
            chunk_bytes: CHUNK,
            total_bytes: total,
            reused_bytes: reused,
            copied_bytes: verified - reused,
            repaired_bytes: 0,
            reused_tail_bytes: 0,
            verified_bytes: verified,
            missing_bytes: total - verified,
            total_chunks,
            reused_chunks,
            copied_chunks: verified_chunks - reused_chunks,
            verified_chunks,
            missing_chunks: total_chunks - verified_chunks,
        }
    }
}

/// Operator-selected host paths stay on the host. The observer cannot create
/// a transfer, resume it or select another receipt from a client request.
pub struct TransferObserver(Args);

#[derive(clap::Parser)]
#[command(name = "bay adapter transfer")]
struct Binding {
    #[arg(long)]
    key: PathBuf,
    #[arg(long)]
    out: PathBuf,
    #[arg(long)]
    resume: Uuid,
    #[arg(long)]
    sha256: Option<String>,
    archive: PathBuf,
}

impl TransferObserver {
    pub fn bind(args: &[String]) -> Result<Self> {
        use clap::Parser;
        Ok(Self::new(Binding::try_parse_from(args)?))
    }

    fn new(host: Binding) -> Self {
        Self(Args {
            key: host.key,
            out: host.out,
            archive: host.archive,
            resume: Some(host.resume),
            sha256: host.sha256,
            cancel: false,
            begin: None,
            repair: false,
            inspect: true,
            bytes_per_second: None,
            max_chunks: None,
            through_chunk: None,
        })
    }

    pub fn matches(&self, id: Uuid) -> bool {
        self.0.resume == Some(id)
    }

    pub fn inspect(&self, root: &Path) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&transfer(root, &self.0)?)?)
    }
}

/// Explicit launcher authority for one already pinned journal. Never offered
/// by the read-only transfer observer.
pub struct TransferStep {
    observer: TransferObserver,
    through_chunk: Option<NonZeroU64>,
}

fn required_chunk(offset: u64, size: u64) -> u64 {
    if offset == size {
        size.div_ceil(CHUNK)
    } else {
        offset / CHUNK + 1
    }
}

impl TransferStep {
    pub fn bind(args: &[String]) -> Result<Self> {
        use clap::Parser;
        #[derive(Parser)]
        #[command(name = "bay adapter advance")]
        struct Advance {
            #[command(flatten)]
            host: Binding,
            #[arg(long)]
            through_chunk: Option<NonZeroU64>,
            #[arg(long)]
            bytes_per_second: Option<NonZeroU64>,
        }
        let opts = Advance::try_parse_from(args)?;
        let mut observer = TransferObserver::new(opts.host);
        if !observer
            .0
            .sha256
            .as_deref()
            .is_some_and(bay_core::valid_digest)
        {
            return Err(Error::WrongDigest);
        }
        observer.0.max_chunks = NonZeroU64::new(1);
        observer.0.bytes_per_second = opts.bytes_per_second;
        Ok(Self {
            observer,
            through_chunk: opts.through_chunk,
        })
    }

    pub fn observer(&self) -> &TransferObserver {
        &self.observer
    }

    pub fn advance(&self, root: &Path, expected: u64) -> Result<Option<Vec<u8>>> {
        let args = &self.observer.0;
        let key = storage::key(&args.key)?;
        let plan = Plan::new(root, args)?;
        let stage = Stage::resume(&plan, &key, false)?;
        if stage.cancelled || stage.published {
            return Ok(None);
        }
        // Compare under the journal lock. Only a complete final chunk can
        // have an unaligned verified offset. copy authenticates all prior
        // chunks before extending the prefix, including any torn tail.
        let present = stage.payload.metadata()?.len();
        let offset = if present == plan.size {
            present
        } else {
            present / CHUNK * CHUNK
        };
        if expected != offset {
            return Ok(None);
        }
        // Absolute ceiling survives reconnect. A staged final chunk still
        // needs its own authorization before publishing, even at exact MiB.
        let requested = required_chunk(offset, plan.size);
        if self
            .through_chunk
            .is_some_and(|limit| requested > limit.get())
        {
            return Err(Error::ProgressLimit);
        }
        let progress = stage.publish_step(&plan, args, &key, present)?;
        let observed = Progress::new(
            plan.id,
            plan.size,
            progress.verified_bytes,
            progress.verified_bytes,
        );
        Ok(Some(serde_json::to_vec(&observed)?))
    }
}

struct Plan<'a> {
    root: &'a Path,
    id: Uuid,
    source: File,
    size: u64,
    binding: Hash,
    out: storage::Output,
    stage: PathBuf,
}

impl<'a> Plan<'a> {
    fn new(root: &'a Path, args: &Args) -> Result<Self> {
        let id = args.resume.or(args.begin).unwrap_or_else(Uuid::new_v4);
        if id.is_nil() {
            return Err(Error::Transfer);
        }
        let source = storage::archive(&args.archive)?;
        let meta = source.metadata()?;
        let out = if args.resume.is_some() || args.begin.is_some() {
            storage::Output::resume_target(root, &args.out)?
        } else {
            storage::Output::new(root, &args.out, false)?
        };
        let binding =
            manifest::binding(id, &args.archive, &meta, out.path(), args.sha256.as_deref())?;
        let stage = out.path().with_file_name(format!(".bay-transfer-{id}"));
        if stage == out.path() {
            return Err(Error::Output);
        }
        Ok(Self {
            root,
            id,
            source,
            size: meta.len(),
            binding,
            out,
            stage,
        })
    }

    fn recheck(&self, args: &Args) -> Result<()> {
        let meta = self.source.metadata()?;
        let destination = storage::Output::resume_target(self.root, &args.out)?;
        if manifest::binding(
            self.id,
            &args.archive,
            &meta,
            destination.path(),
            args.sha256.as_deref(),
        )? != self.binding
        {
            return Err(Error::Transfer);
        }
        Ok(())
    }
}

fn lock(path: &Path) -> Result<File> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir = File::from(sys::open(path, flags, Mode::empty())?);
    let meta = dir.metadata()?;
    if meta.uid() != rustix::process::getuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(Error::Transfer);
    }
    sys::flock(&dir, FlockOperation::NonBlockingLockExclusive)?;
    Ok(dir)
}

// Relative journal members and the absolute published destination must all
// be single-link private files on the journal's filesystem.
fn member(dir: &File, name: impl AsRef<Path>, access: OFlags) -> Result<File> {
    let flags = access | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = File::from(sys::openat(
        dir,
        name.as_ref(),
        flags,
        Mode::RUSR | Mode::WUSR,
    )?);
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
        || meta.dev() != dir.metadata()?.dev()
    {
        return Err(Error::Transfer);
    }
    Ok(file)
}

struct Stage {
    dir: File,
    payload: File,
    manifest: Metadata,
    chunks: Vec<Hash>,
    published: bool,
    cancelled: bool,
}

impl Stage {
    fn begin(root: &Path, args: &Args, plan: &Plan, key: &[u8; 32]) -> Result<Self> {
        plan.out.require_new()?;
        let chunks = manifest::scan(&plan.source, key, plan.size, args.sha256.as_deref())?;
        plan.recheck(args)?;
        plan.out.check_space(plan.size)?;
        let journal = storage::Output::new(root, &plan.stage, false)?;
        let temp = journal.stage()?;
        let dir = lock(temp.dir.path())?;
        let create = OFlags::CREATE | OFlags::EXCL;
        let payload = member(&dir, PAYLOAD, create | OFlags::RDWR)?;
        payload.sync_all()?;
        let mut file = member(&dir, MANIFEST, create | OFlags::WRONLY)?;
        manifest::seal(&mut file, key, plan.binding, &payload, &chunks)?;
        let manifest = file.metadata()?;
        journal.install(temp)?;
        // A disconnect before the final JSON must not strand an unknown ID.
        writeln!(io::stderr().lock(), "bay transfer: --resume {}", plan.id)?;
        Ok(Self {
            dir,
            payload,
            manifest,
            chunks,
            published: false,
            cancelled: false,
        })
    }

    fn resume(plan: &Plan, key: &[u8; 32], inspect: bool) -> Result<Self> {
        let dir = lock(&plan.stage)?;
        // The rename is the commit point. Never accept an occupied target
        // while the staged payload exists, or fall back on any other error.
        let access = if inspect {
            OFlags::RDONLY
        } else {
            OFlags::RDWR
        };
        let present = |name| match member(&dir, name, access) {
            Ok(file) => Ok(Some(file)),
            Err(Error::Filesystem(rustix::io::Errno::NOENT)) => Ok(None),
            Err(e) => Err(e),
        };
        let (payload, published, cancelled) = match (present(PAYLOAD)?, present(CANCELLED)?) {
            (Some(payload), None) => {
                plan.out.require_new()?;
                (payload, false, false)
            }
            (None, Some(retired)) => (retired, false, true),
            (None, None) => (member(&dir, plan.out.path(), OFlags::RDONLY)?, true, false),
            (Some(_), Some(_)) => return Err(Error::Transfer),
        };
        let mut file = member(&dir, MANIFEST, OFlags::RDONLY)?;
        let manifest = file.metadata()?;
        let chunks = manifest::load(&mut file, key, plan.binding, &payload, plan.size)?;
        if !published {
            // Begin may have stopped between installing the journal and
            // syncing its directory entry. Fence every continuation first.
            File::open(plan.stage.parent().ok_or(Error::Output)?)?.sync_all()?;
        }
        Ok(Self {
            dir,
            payload,
            manifest,
            chunks,
            published,
            cancelled,
        })
    }

    fn recheck(&self, plan: &Plan, args: &Args, key: &[u8; 32]) -> Result<()> {
        plan.recheck(args)?;
        let named = plan.stage.symlink_metadata()?;
        let opened = self.dir.metadata()?;
        let manifest = member(&self.dir, MANIFEST, OFlags::RDONLY)?.metadata()?;
        // A reconnect must find exactly the same journal state. Reject even
        // dangling names rather than treating an unusable member as absent.
        for (name, expected) in [
            (PAYLOAD, !self.published && !self.cancelled),
            (CANCELLED, self.cancelled),
        ] {
            if !expected
                && !matches!(
                    sys::statat(&self.dir, name, sys::AtFlags::SYMLINK_NOFOLLOW),
                    Err(rustix::io::Errno::NOENT)
                )
            {
                return Err(Error::Transfer);
            }
        }
        if !named.is_dir()
            || named.mode() & 0o077 != 0
            || named.uid() != rustix::process::getuid().as_raw()
            || (named.dev(), named.ino()) != (opened.dev(), opened.ino())
            || self.manifest.ino() != manifest.ino()
            || self.manifest.ctime() != manifest.ctime()
            || self.manifest.ctime_nsec() != manifest.ctime_nsec()
            || self.manifest.len() != manifest.len()
            || *storage::key(&args.key)? != *key
        {
            return Err(Error::Transfer);
        }
        Ok(())
    }

    fn retire(mut self, plan: &Plan, args: &Args, key: &[u8; 32]) -> Result<Progress> {
        self.recheck(plan, args, key)?;
        self.check_name(&self.payload.metadata()?, plan)?;
        if args.cancel && !self.cancelled {
            plan.out.require_new()?;
            sys::renameat_with(
                &self.dir,
                PAYLOAD,
                &self.dir,
                CANCELLED,
                RenameFlags::NOREPLACE,
            )?;
            self.cancelled = true;
        }
        // The rename is the decision. Persist it before reclaiming space
        // or acknowledging an interrupted Cancel on a fresh connection.
        self.dir.sync_all()?;
        if args.cancel && self.payload.metadata()?.len() != 0 {
            self.payload.set_len(0)?;
        }
        self.payload.sync_all()?;
        self.recheck(plan, args, key)?;
        let meta = self.payload.metadata()?;
        self.check_name(&meta, plan)?;
        let mut progress = Progress::new(plan.id, plan.size, 0, 0);
        progress.phase = if meta.len() == 0 {
            "cancelled"
        } else {
            "cancelling"
        };
        Ok(progress)
    }

    fn check(&self, offset: u64, buf: &mut [u8], digest: &Hash) -> Result<()> {
        self.payload.read_exact_at(buf, offset)?;
        if Hash::from(Sha256::digest(buf)) != *digest {
            return Err(Error::Chunk);
        }
        Ok(())
    }

    // Never write a source range until its full chunk has authenticated.
    // A cut during repair is still detectable against the original manifest.
    fn fetch(
        &self,
        source: &File,
        offset: u64,
        partial: usize,
        buf: &mut [u8],
        args: &Args,
    ) -> Result<usize> {
        let digest = self.chunks[(offset / CHUNK) as usize];
        let prior = if partial > 0 {
            self.payload.read_exact_at(&mut buf[..partial], offset)?;
            Some(Sha256::digest(&buf[..partial]))
        } else {
            None
        };
        source.read_exact_at(buf, offset)?;
        if Hash::from(Sha256::digest(&*buf)) != digest {
            return Err(Error::Chunk);
        }
        let keep = if prior.is_some_and(|hash| Sha256::digest(&buf[..partial]) != hash) {
            if !args.repair {
                return Err(Error::Chunk);
            }
            0
        } else {
            partial
        };
        let suffix = &buf[keep..];
        let mut pos = offset + keep as u64;
        if let Some(rate) = args.bytes_per_second {
            // Never accumulate credit while verifying old chunks or waiting
            // for storage. Bound a single write to 100 ms or 64 KiB of credit.
            let burst = (rate.get() / 10).clamp(1, 64 << 10) as usize;
            for bytes in suffix.chunks(burst) {
                let ns = (bytes.len() as u64 * 1_000_000_000).div_ceil(rate.get());
                std::thread::sleep(std::time::Duration::from_nanos(ns));
                self.payload.write_all_at(bytes, pos)?;
                pos += bytes.len() as u64;
            }
        } else {
            self.payload.write_all_at(suffix, pos)?;
        }
        self.payload.sync_data()?;
        self.check(offset, buf, &digest)?;
        Ok(keep)
    }

    fn copy(&mut self, plan: &Plan, args: &Args, present: u64) -> Result<Progress> {
        if present > plan.size {
            return Err(Error::Chunk);
        }
        plan.out.check_space(plan.size - present)?;
        let mut buf = vec![0; CHUNK.min(plan.size) as usize];
        let mut reused = 0;
        let mut verified = 0;
        let mut repaired = 0;
        let mut tail = 0;
        let mut remaining = if let Some(limit) = args.through_chunk {
            limit.get().saturating_sub(present / CHUNK)
        } else {
            args.max_chunks.map_or(u64::MAX, NonZeroU64::get)
        };
        while verified < plan.size {
            let n = CHUNK.min(plan.size - verified);
            let bytes = &mut buf[..n as usize];
            if verified + n <= present {
                match self.check(verified, bytes, &self.chunks[(verified / CHUNK) as usize]) {
                    Ok(()) => reused += n,
                    Err(Error::Chunk) if args.repair => {
                        self.fetch(&plan.source, verified, 0, bytes, args)?;
                        repaired += n;
                    }
                    Err(err) => return Err(err),
                }
            } else if remaining > 0 {
                let partial = present.saturating_sub(verified) as usize;
                let kept = self.fetch(&plan.source, verified, partial, bytes, args)? as u64;
                tail += kept;
                repaired += partial as u64 - kept;
                remaining -= 1;
            } else {
                break;
            }
            verified += n;
        }
        self.payload.sync_all()?;
        if self.payload.metadata()?.len() != verified {
            return Err(Error::Chunk);
        }
        let mut status = Progress::new(plan.id, plan.size, reused, verified);
        status.repaired_bytes = repaired;
        status.reused_tail_bytes = tail;
        status.copied_bytes -= tail;
        status.reused_bytes += tail;
        Ok(status)
    }

    // A fresh reader may see a previous process's writes in the page cache,
    // or a publication rename that has not reached both directories yet.
    fn observe(self, plan: &Plan, args: &Args, key: &[u8; 32]) -> Result<Progress> {
        if self.published {
            self.sync_publication(plan)?;
        } else {
            self.payload.sync_all()?;
        }
        self.inspect(plan, args, key)
    }

    fn inspect(mut self, plan: &Plan, args: &Args, key: &[u8; 32]) -> Result<Progress> {
        let meta = self.payload.metadata()?;
        let present = meta.len();
        if present > plan.size || (self.published && present != plan.size) {
            return Err(Error::Transfer);
        }
        let verified = if present == plan.size {
            self.verify_complete(plan, args, key)?;
            present
        } else {
            // Torn tails are not a complete authenticated object. Re-read
            // their source chunk only on Resume, never charge them as reuse.
            let end = present / CHUNK * CHUNK;
            if end > 0 {
                let mut bytes = vec![0; CHUNK as usize];
                for index in 0..end / CHUNK {
                    self.check(index * CHUNK, &mut bytes, &self.chunks[index as usize])?;
                }
            }
            self.recheck(plan, args, key)?;
            plan.out.require_new()?;
            self.check_name(&meta, plan)?;
            end
        };
        let mut status = Progress::new(plan.id, plan.size, verified, verified);
        if !self.published && verified == plan.size {
            status.phase = "staged";
        }
        Ok(status)
    }

    fn verify_complete(&mut self, plan: &Plan, args: &Args, key: &[u8; 32]) -> Result<()> {
        let before = self.payload.metadata()?;
        self.payload.rewind()?;
        if before.len() != plan.size
            || manifest::scan(&self.payload, key, plan.size, None)? != self.chunks
        {
            return Err(Error::Transfer);
        }
        self.recheck(plan, args, key)?;
        self.check_name(&before, plan)
    }

    fn check_name(&self, before: &Metadata, plan: &Plan) -> Result<()> {
        let path = if self.published {
            plan.out.path()
        } else if self.cancelled {
            Path::new(CANCELLED)
        } else {
            Path::new(PAYLOAD)
        };
        let named = member(&self.dir, path, OFlags::RDONLY)?.metadata()?;
        if named.ino() != before.ino()
            || named.len() != before.len()
            || named.ctime() != before.ctime()
            || named.ctime_nsec() != before.ctime_nsec()
        {
            return Err(Error::Transfer);
        }
        Ok(())
    }

    fn publish_step(
        mut self,
        plan: &Plan,
        args: &Args,
        key: &[u8; 32],
        present: u64,
    ) -> Result<Progress> {
        let progress = if self.published {
            Progress::new(plan.id, plan.size, plan.size, plan.size)
        } else {
            self.copy(plan, args, present)?
        };
        if progress.missing_bytes == 0 {
            self.finish(plan, args, key)?;
        } else {
            // A paced write can outlive an earlier verified range or a path
            // binding. Acknowledge only the prefix a reconnect would observe.
            let paused = self.inspect(plan, args, key)?;
            if paused.phase != "paused" || paused.verified_bytes != progress.verified_bytes {
                return Err(Error::Transfer);
            }
        }
        Ok(progress)
    }

    fn finish(mut self, plan: &Plan, args: &Args, key: &[u8; 32]) -> Result<()> {
        self.verify_complete(plan, args, key)?;
        if !self.published {
            sys::renameat_with(
                &self.dir,
                PAYLOAD,
                CWD,
                plan.out.path(),
                RenameFlags::NOREPLACE,
            )?;
        }
        self.sync_publication(plan)
    }

    fn sync_publication(&self, plan: &Plan) -> Result<()> {
        // A retry may have arrived just after rename, before either fsync.
        File::open(plan.out.path().parent().ok_or(Error::Output)?)?.sync_all()?;
        self.dir.sync_all()?;
        Ok(())
    }
}

pub(super) fn transfer(root: &Path, args: &Args) -> Result<Progress> {
    let key = storage::key(&args.key)?;
    let plan = Plan::new(root, args)?;
    let observe = args.inspect || (args.begin.is_some() && plan.stage.try_exists()?);
    let stage = if args.resume.is_some() || observe {
        Stage::resume(&plan, &key, observe)?
    } else {
        Stage::begin(root, args, &plan, &key)?
    };
    if stage.cancelled || (args.cancel && !stage.published) {
        return stage.retire(&plan, args, &key);
    }
    if observe || args.cancel {
        return stage.observe(&plan, args, &key);
    }
    let present = stage.payload.metadata()?.len();
    // An earlier call may have reached the ceiling or left a torn suffix
    // beyond it. Recheck the durable prefix without truncating or publishing.
    if !stage.published
        && args
            .through_chunk
            .is_some_and(|limit| required_chunk(present, plan.size) > limit.get())
    {
        return stage.observe(&plan, args, &key);
    }
    stage.publish_step(&plan, args, &key, present)
}

#[cfg(test)]
mod tests {
    use super::{CHUNK, required_chunk};

    #[test]
    fn publication_requires_the_last_chunk_not_an_extra_one() {
        assert_eq!(required_chunk(CHUNK, CHUNK), 1);
        assert_eq!(required_chunk(CHUNK, CHUNK + 1), 2);
        assert_eq!(required_chunk(CHUNK + 1, CHUNK + 1), 2);
        assert_eq!(required_chunk(2 * CHUNK, 2 * CHUNK), 2);
    }
}
