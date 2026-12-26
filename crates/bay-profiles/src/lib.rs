//! Host-only review, publication and cold installation of explicit home files.
//! Callers hold the workspace writer lock and exclude all guest processes while
//! installing. Never pass a workspace or registry path supplied by a guest.

mod catalog;
mod cli;
mod files;
mod home;
mod model;
mod signed;
mod tracking;

#[cfg(test)]
mod tests;

use std::io;

pub use catalog::{bundle, follower_files, pin, pin_vm, resolve, settings};
pub use cli::run;
pub use home::{
    BeginAdoption, ManagedFile, ProfileKit, Recovery, Repair, adopt, install, managed_files,
    profile_kit, recover_home, review_home, verify, verify_pins,
};
pub use model::valid_requirements;
pub use tracking::source_notices;

/// Validate a locked profile reference without consulting the mutable catalog.
/// Returns (channel, digest, follows channel) only for a matching pair.
pub fn revision<'a>(reference: &str, pin: &'a str) -> Option<(&'a str, &'a str, bool)> {
    let (name, digest) = pin.split_once('@')?;
    if !model::is_name(name) || !model::is_digest(digest) {
        return None;
    }
    let follows = reference.strip_prefix('@').unwrap_or(reference) == name;
    (follows || reference == pin || reference == digest).then_some((name, digest, follows))
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("profile: {0}")]
    Invalid(&'static str),
    #[error("profile conflict at {0}; preserve private changes and repair before refreshing")]
    Conflict(String),
    #[error("profile unavailable: {0}")]
    Unavailable(String),
    #[error("profile I/O: {0}")]
    Io(#[from] io::Error),
    #[error("profile serialization: {0}")]
    Json(#[from] serde_json::Error),
    #[error("profile serialization: {0}")]
    Toml(#[from] toml::ser::Error),
    #[error("{0}")]
    Usage(#[from] clap::Error),
    #[error(
        "activation failed ({cause}); incomplete recovery ({recovery}); keep the workspace stopped"
    )]
    Recovery {
        cause: Box<Error>,
        recovery: Box<Error>,
    },
}

impl From<rustix::io::Errno> for Error {
    fn from(error: rustix::io::Errno) -> Self {
        Self::Io(error.into())
    }
}

fn require(condition: bool, why: &'static str) -> Result<()> {
    if !condition {
        return Err(Error::Invalid(why));
    }
    Ok(())
}
