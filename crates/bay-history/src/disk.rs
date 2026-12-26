use crate::{Error, Result, check};
use rustix::fs::{AtFlags, CWD, StatxFlags};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use tempfile::NamedTempFile;

const RECORD_LIMIT: usize = 128 << 20;

pub(crate) fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

pub(crate) fn digest<T>(value: &T) -> Result<String>
where
    T: Serialize,
{
    let mut hasher = Sha256::new();
    serde_json::to_writer(&mut hasher, value)?;
    Ok(format!("{:x}", hasher.finalize()))
}

pub(crate) fn valid_hash(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub(crate) fn private_dir(path: &Path) -> Result<File> {
    directory_with_mode(path, 0o700)
}

pub(crate) fn directory_with_mode(path: &Path, mode: u32) -> Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let m = dir.metadata()?;
    if m.uid() != rustix::process::geteuid().as_raw() || m.mode() & 0o7777 != mode {
        return Err(Error::Unsupported(
            path.to_owned(),
            if mode == 0o700 {
                "expected an operator-owned mode 0700 directory"
            } else {
                "expected an operator-owned directory matching the saved permissions"
            },
        ));
    }
    Ok(dir)
}

pub(crate) fn mkdir(path: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
}

pub(crate) fn mount(path: &Path) -> Result<u64> {
    let stat = rustix::fs::statx(CWD, path, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::MNT_ID)?;
    check(
        stat.stx_mask & StatxFlags::MNT_ID.bits() != 0,
        "Linux mount identity unavailable",
    )?;
    Ok(stat.stx_mnt_id)
}

pub(crate) fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let m = path.symlink_metadata()?;
    check(
        m.is_file()
            && m.uid() == rustix::process::geteuid().as_raw()
            && m.nlink() == 1
            && m.mode() & 0o7077 == 0
            && m.len() <= limit as u64,
        "unsafe or oversized history file",
    )?;
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOATIME)
        .open(path)?;
    let mut data = Vec::with_capacity(m.len() as usize);
    f.take(m.len() + 1).read_to_end(&mut data)?;
    check(
        data.len() as u64 == m.len(),
        "history file changed during read",
    )?;
    Ok(data)
}

#[derive(Clone, Copy)]
pub struct Capacity {
    pub available_bytes: u64,
    pub available_inodes: Option<u64>,
    block: u64,
}

impl Capacity {
    pub const WRITE_RESERVE_BYTES: u64 = 1 << 20;
    pub const MIN_WRITE_INODES: u64 = 4;

    /// Read the filesystem of an already approved, pinned directory.
    pub fn for_directory(directory: &File) -> Result<Self> {
        Self::from_stat(rustix::fs::fstatvfs(directory)?)
    }

    fn from_stat(stat: rustix::fs::StatVfs) -> Result<Self> {
        check(stat.f_frsize > 0, "invalid filesystem block size")?;
        Ok(Self {
            available_bytes: stat.f_bavail.saturating_mul(stat.f_frsize),
            available_inodes: (stat.f_files != 0).then_some(stat.f_favail),
            block: stat.f_frsize,
        })
    }

    pub fn low(self) -> bool {
        self.available_bytes < 256 << 20 || self.available_inodes.is_some_and(|n| n < 256)
    }

    pub fn check_write(self, bytes: u64) -> Result<()> {
        check(
            self.available_inodes
                .is_none_or(|n| n >= Self::MIN_WRITE_INODES),
            "insufficient checkpoint inodes; free files locally and retry",
        )?;
        let blocks = bytes.div_ceil(self.block);
        check(
            self.available_bytes
                >= blocks
                    .saturating_mul(self.block)
                    .saturating_add(Self::WRITE_RESERVE_BYTES),
            "insufficient checkpoint space; preserve the 1 MiB reserve, free space locally and retry",
        )
    }
}

#[test]
fn storage_checks_inodes_and_whole_blocks_separately() {
    let mut space = Capacity {
        available_bytes: (1 << 20) + 4096,
        available_inodes: Some(0),
        block: 4096,
    };
    assert!(
        space
            .check_write(1)
            .unwrap_err()
            .to_string()
            .contains("inodes")
    );
    space.available_inodes = Some(4);
    assert!(space.low());
    assert!(space.check_write(4096).is_ok());
    assert!(space.check_write(4097).is_err());
    space.available_bytes = 256 << 20;
    assert!(space.low());
    space.available_inodes = None;
    assert!(!space.low());
}

pub fn capacity(path: &Path) -> Result<Capacity> {
    Capacity::from_stat(rustix::fs::statvfs(path)?)
}

// Data files are installed without replacement. Only the checksummed decision
// record is replaced; callers sync each parent before publishing references.
pub(crate) fn write_file(path: &Path, parts: &[&[u8]], replace: bool) -> Result<()> {
    let parent = path
        .parent()
        .ok_or(Error::Invalid("missing store parent"))?;
    let bytes = parts.iter().map(|p| p.len() as u64).sum::<u64>();
    capacity(parent)?.check_write(bytes)?;
    let mut temp = if replace {
        tempfile::Builder::new()
            .prefix(".index-")
            .tempfile_in(parent)?
    } else {
        NamedTempFile::new_in(parent)?
    };
    for part in parts {
        temp.write_all(part)?;
    }
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o400))?;
    temp.as_file().sync_all()?;
    if replace {
        #[cfg(test)]
        crate::publication::interrupt("staged");
        temp.persist(path)
    } else {
        temp.persist_noclobber(path)
    }
    .map_err(|err| err.error)?;
    Ok(())
}

pub(crate) fn seal<T>(dir: &Path, value: &T) -> Result<String>
where
    T: Serialize,
{
    let bytes = serde_json::to_vec(value)?;
    check(
        bytes.len() <= RECORD_LIMIT,
        "checkpoint manifest exceeds size limit",
    )?;
    let key = hash(&bytes);
    let path = dir.join(&key);
    if !path.try_exists()? {
        write_file(&path, &[&bytes], false)?;
    }
    private_dir(dir)?.sync_all()?;
    Ok(key)
}

pub(crate) fn unseal<T>(dir: &Path, key: &str) -> Result<T>
where
    T: DeserializeOwned,
{
    check(valid_hash(key), "invalid manifest digest")?;
    let data = read_file(&dir.join(key), RECORD_LIMIT)?;
    check(hash(&data) == key, "manifest checksum mismatch")?;
    Ok(serde_json::from_slice(&data)?)
}

pub(crate) fn commit<T>(dir: &Path, value: &T) -> Result<()>
where
    T: Serialize,
{
    let bytes = serde_json::to_vec(value)?;
    check(
        bytes.len() <= RECORD_LIMIT,
        "history index exceeds size limit",
    )?;
    write_file(
        &dir.join("index"),
        &[hash(&bytes).as_bytes(), b"\n", &bytes],
        true,
    )?;
    #[cfg(test)]
    crate::publication::interrupt("renamed");
    private_dir(dir)?.sync_all()?;
    #[cfg(test)]
    crate::publication::interrupt("published");
    Ok(())
}

pub(crate) fn load<T>(dir: &Path) -> Result<(T, String)>
where
    T: DeserializeOwned,
{
    let data = read_file(&dir.join("index"), RECORD_LIMIT + 65)?;
    let body = data
        .get(65..)
        .ok_or(Error::Invalid("history index checksum mismatch"))?;
    let digest = hash(body);
    check(
        !body.is_empty() && data[64] == b'\n' && data[..64] == *digest.as_bytes(),
        "history index checksum mismatch",
    )?;
    Ok((serde_json::from_slice(body)?, digest))
}
