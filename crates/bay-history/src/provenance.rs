//! Historical evidence only. Never reconstruct configuration or grant authority
//! from checkpoint data. The controller validates the full lock under its fence.
use crate::{Error, Result, check, disk};
use serde::{Deserialize, Serialize};
use std::{io::ErrorKind, path::Path};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub generation: u64,
    pub mode: String,
    pub barrier: String,
    pub image_sha256: Option<String>,
    pub profile_set_sha256: String,
    pub lock_sha256: String,
}

#[derive(Deserialize)]
struct Lock {
    schema: u32,
    id: String,
    generation: u64,
    #[serde(default)]
    pins: Vec<String>,
    workspace: Workspace,
    barrier: Barrier,
    #[serde(default)]
    checkpoints: Checkpoints,
}
#[derive(Default, Deserialize)]
struct Checkpoints {
    #[serde(default)]
    compression: crate::Compression,
}
#[derive(Deserialize)]
struct Workspace {
    mode: String,
}
#[derive(Deserialize)]
struct Barrier {
    kind: String,
    image: Option<String>,
}

impl Provenance {
    pub(crate) fn valid(&self) -> bool {
        self.generation > 0
            && disk::valid_hash(&self.profile_set_sha256)
            && disk::valid_hash(&self.lock_sha256)
            && matches!(self.mode.as_str(), "copy" | "original")
            && match self.barrier.as_str() {
                "process" => self.image_sha256.is_none(),
                "container" | "gvisor" | "microvm" | "fullvm" => {
                    self.mode == "copy"
                        && self.image_sha256.as_deref().is_some_and(disk::valid_hash)
                }
                _ => false,
            }
    }

    pub(crate) fn capture(ws: &Path, workspace: &str) -> Result<Option<Self>> {
        let path = ws.join("bay.lock");
        // The standalone history library also supports unconfigured trees.
        match path.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
            Ok(_) => (),
        }
        let bytes = disk::read_file(&path, 1 << 20)?;
        let invalid = || Error::Invalid("invalid checkpoint deployment metadata");
        let image_sha256 = match lock.barrier.kind.as_str() {
            "container" | "gvisor" => Some(
                lock.barrier
                    .image
                    .as_deref()
                    .and_then(|image| image.strip_prefix("sha256:"))
                    .ok_or_else(invalid)?
                    .to_owned(),
            ),
            _ => lock.barrier.image,
        };
        let record = Self {
            generation: lock.generation,
            mode: lock.workspace.mode,
            barrier: lock.barrier.kind,
            image_sha256,
            profile_set_sha256: disk::digest(&lock.pins)?,
            lock_sha256: disk::hash(&bytes),
        };
        check(record.valid(), "unsupported checkpoint deployment metadata")?;
        Ok(Some(record))
    }
}

fn deployment(ws: &Path, workspace: &str) -> Result<Option<(Lock, Vec<u8>)>> {
    let path = ws.join("bay.lock");
    // The standalone history library also supports unconfigured trees.
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(_) => (),
    }
    let bytes = disk::read_file(&path, 1 << 20)?;
    let invalid = || Error::Invalid("invalid checkpoint deployment metadata");
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
    let lock: Lock = toml::from_str(text).map_err(|_| invalid())?;
    check(
        lock.schema == 1 && lock.id == workspace,
        "wrong checkpoint deployment identity",
    )?;
    Ok(Some((lock, bytes)))
}
