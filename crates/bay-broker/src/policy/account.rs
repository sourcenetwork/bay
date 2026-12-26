//! Operator-owned templates. A name selects exactly one upstream operation;
//! it never confers authority or lets the caller redirect a credential.
use super::{Approval, Operation, Service};
use crate::credential::{Header, Stamp};
use crate::{Error, Result, verify};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};

const LIMIT: usize = 8192;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Account {
    version: u8,
    url: String,
    operation: String,
    model: Option<String>,
    header: Header,
    credential_ref: PathBuf,
    max_ttl_seconds: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Slot {
    pub name: String,
    path: PathBuf,
    stamp: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    digest: Option<[u8; 32]>,
}

fn private_parent(path: &Path) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    dir.symlink_metadata().is_ok_and(|m| {
        m.is_dir() && m.uid() == rustix::process::geteuid().as_raw() && m.mode() & 0o7777 == 0o700
    }) && dir.canonicalize().is_ok_and(|resolved| resolved == dir)
}

impl Slot {
    pub(crate) fn current(&self) -> bool {
        // An in-place edit can preserve length and land in the same timestamp
        // tick. Bind the nonsecret template bytes too, never the header value.
        let Some(expected) = &self.digest else {
            return false;
        };
        if !private_parent(&self.path) {
            return false;
        }
        let Ok(file) = super::open(&self.path) else {
            return false;
        };
        let Ok(metadata) = file.metadata() else {
            return false;
        };
        if !super::private(&metadata)
            || metadata.len() > LIMIT as u64
            || Stamp::from(&metadata) != self.stamp
        {
            return false;
        }
        let mut buf = [0; LIMIT];
        let bytes = &mut buf[..metadata.len() as usize];
        file.read_exact_at(bytes, 0).is_ok()
            && Sha256::digest(bytes).as_slice() == expected
            && self
                .path
                .symlink_metadata()
                .is_ok_and(|m| super::private(&m) && Stamp::from(&m) == self.stamp)
    }
}

pub(super) struct Resolved {
    pub slot: Slot,
    pub url: String,
    pub header: Header,
    pub credential_ref: PathBuf,
}

pub(super) fn validate_name(name: &str) -> Result<()> {
    verify(
        (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "invalid account name",
    )
}

pub(super) fn resolve(ws: &Path, name: &str, service: &Service, ttl: u64) -> Result<Resolved> {
    validate_name(name)?;
    let root = ws
        .parent()
        .filter(|p| p.ends_with("workspaces"))
        .and_then(Path::parent)
        .ok_or(Error::Credential)?;
    let path = root.join("accounts").join(format!("{name}.toml"));
    verify(
        private_parent(&path),
        "account requires a private accounts directory",
    )?;
    let (source, bytes) = Approval::read(path.clone(), LIMIT as u64)?
        .ok_or(Error::Invalid("missing account binding"))?;
    let invalid = || Error::Invalid("invalid account binding");
    let account: Account = toml::from_str(std::str::from_utf8(&bytes).map_err(|_| invalid())?)
        .map_err(|_| invalid())?;
    let (operation, model) = match service {
        Service::Package(_) => return Err(Error::Denied),
        Service::Model(model) => ("model.chat", Some(model)),
        Service::Git(Operation::Fetch) => ("git.fetch", None),
        Service::Git(Operation::Push) => ("git.push", None),
    };
    verify(
        account.version == 1
            && account.operation == operation
            && account.model.as_ref() == model
            && ttl <= account.max_ttl_seconds,
        "account does not allow this operation, model or lifetime",
    )?;
    let slot = Slot {
        name: name.to_owned(),
        path,
        stamp: Stamp::from(&source.metadata),
        digest: Some(Sha256::digest(&bytes).into()),
    };
    verify(slot.current(), "account changed during review")?;
    Ok(Resolved {
        slot,
        url: account.url,
        header: account.header,
        credential_ref: account.credential_ref,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn equal_metadata_does_not_authorize_a_different_template() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().join("work.toml");
        let contents = b"operation='git.push'";
        fs::write(&path, contents).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        // Model a coarse filesystem deterministically rather than racing its clock.
        let mut slot = Slot {
            name: "work".into(),
            stamp: Stamp::from(&path.metadata().unwrap()),
            path,
            digest: Some(Sha256::digest(b"operation='git.read'").into()),
        };
        assert!(!slot.current());
        slot.digest = Some(Sha256::digest(contents).into());
        assert!(slot.current());
        slot.digest = None;
        assert!(!slot.current());
    }
}
