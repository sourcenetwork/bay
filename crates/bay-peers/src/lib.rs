//! Host-only exchanges: local sealed notes and signed cross-device status.
mod device;
pub use device::{Status, device};
mod bridge;
mod exchange;
mod files;
pub use files::{Acceptance, accept_file};
mod policy;
mod projection;
pub use projection::{Projection, projection};
mod store;
#[cfg(test)]
mod tests;

use exchange::{Consent, Envelope, Journal};
use policy::Endpoint;
pub use policy::{Channels, Peers};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "peer note TARGET_UUID CHANNEL < TEXT | file TARGET_UUID CHANNEL CHECKPOINT | release TARGET_UUID EXCHANGE_ID [-n | --confirm PLAN] | receive|accept-file SOURCE_UUID EXCHANGE_ID [-n | --confirm PLAN] | list OTHER_UUID [--pending] | cancel TARGET_UUID EXCHANGE_ID | reject SOURCE_UUID EXCHANGE_ID"
    )]
    Usage,
    #[error("peer requires distinct, canonical local workspace UUIDs")]
    Identity,
    #[error(
        "invalid peer policy; expected reviewed note.v1, exact files.v1 or pinned automatic status.v1"
    )]
    Policy,
    #[error("workspace approval is missing, stale or belongs to another owner")]
    Approval,
    #[error(
        "peer identity | request|answer|accept|receipt OTHER_UUID CHANNEL (answer, accept and receipt read signed JSON from stdin)"
    )]
    DeviceUsage,
    #[error("conflicting signed responses for the same request; no replacement accepted")]
    Conflict,
    #[error("peer channel not permitted at both endpoints")]
    Denied,
    #[error("peer size, item or rate limit exceeded")]
    Quota,
    #[error("expected bounded, nonempty UTF-8 text on standard input")]
    Text,
    #[error("expected private, operator-owned host state")]
    Unsafe,
    #[error("registry or workspace busy; stop both workspaces and finish pending updates")]
    Busy,
    #[error("peer journal clock or lock revision moved backwards; reconcile host state")]
    Rollback,
    #[error("unknown, expired, revoked or already consumed peer exchange; inspect peer list")]
    Replay,
    #[error("invalid peer confirmation; preview again at the correct endpoint")]
    Review,
    #[error("pinned PINC or Vera helper refused the exchange; no fallback")]
    Bridge,
    #[error("select one independent saved file on an approved files.v1 channel")]
    Selection,
    #[error(
        "file acceptance requires a new path under an existing share directory; inspect history and pending operations"
    )]
    Destination,
    #[error(
        "file import committed; inspect bay checkpoint receipts --id {0} and peer list before retrying: {1}"
    )]
    Imported(Uuid, #[source] Box<Error>),
    #[error(transparent)]
    History(#[from] bay_history::Error),
    #[error("peer storage failed authentication or validation")]
    Custody,
    #[error("peer storage I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("could not generate peer custody key")]
    Random(#[from] getrandom::Error),
    #[error("could not encode peer record")]
    Encoding(#[from] serde_json::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

fn now() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Rollback)?
        .as_secs())
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn uuid(text: &str) -> Result<Uuid> {
    let id = Uuid::parse_str(text).map_err(|_| Error::Identity)?;
    if !policy::valid_uuid(id) || id.to_string() != text {
        return Err(Error::Identity);
    }
    Ok(id)
}

enum Action<'a> {
    Note {
        channel: &'a str,
        text: Zeroizing<String>,
    },
    File {
        channel: &'a str,
        checkpoint: &'a str,
    },
    AcceptFile(Uuid, Option<&'a str>, Acceptance),
    Projected {
        permit: &'a Projection,
        text: Zeroizing<String>,
    },
    Release(Uuid, Option<&'a str>),
    Receive(Uuid, Option<&'a str>),
    Cancel(Uuid),
    Reject(Uuid),
    List,
    Pending,
}

fn parse<R>(args: &[String], input: R) -> Result<(Uuid, Action<'_>)>
where
    R: Read,
{
    let [peer, verb, other, rest @ ..] = args else {
        return Err(Error::Usage);
    };
    if peer != "peer" {
        return Err(Error::Usage);
    }
    let other = uuid(other)?;
    let action = match (verb.as_str(), rest) {
        ("file", [channel, checkpoint]) => Action::File {
            channel,
            checkpoint,
        },
        ("note", [channel]) => {
            let mut text = Zeroizing::new(String::new());
            input
                .take(policy::MAX_BYTES as u64 + 1)
                .read_to_string(&mut text)
                .map_err(|_| Error::Text)?;
            if text.is_empty() || text.len() > policy::MAX_BYTES {
                return Err(Error::Text);
            }
            Action::Note { channel, text }
        }
        ("release" | "receive", [id, options @ ..]) => {
            let plan = match options {
                [] => None,
                [flag] if flag == "-n" || flag == "--dry-run" => None,
                [flag, plan] if flag == "--confirm" => Some(plan.as_str()),
                _ => return Err(Error::Usage),
            };
            if verb == "release" {
                Action::Release(uuid(id)?, plan)
            } else {
                Action::Receive(uuid(id)?, plan)
            }
        }
        ("cancel", [id]) => Action::Cancel(uuid(id)?),
        ("reject", [id]) => Action::Reject(uuid(id)?),
        ("list", []) => Action::List,
        ("list", [flag]) if flag == "--pending" => Action::Pending,
        _ => return Err(Error::Usage),
    };
    Ok((other, action))
}

struct Host<'a> {
    _locks: [File; 3],
    root: &'a Path,
    actor: (Uuid, &'a Path),
    peer: (Uuid, PathBuf),
}

impl<'a> Host<'a> {
    fn lock(root: &'a Path, ws: &'a Path, peer: Uuid) -> Result<Self> {
        let actor = uuid(
            ws.file_name()
                .and_then(|name| name.to_str())
                .ok_or(Error::Identity)?,
        )?;
        let base = root.join("workspaces");
        if actor == peer || ws != base.join(actor.to_string()) {
            return Err(Error::Identity);
        }
        let other = base.join(peer.to_string());
        store::directory(&base)?;
        let (first, second) = if actor < peer {
            (ws, other.as_path())
        } else {
            (other.as_path(), ws)
        };
        let locks = [
            store::lock(first)?,
            store::lock(second)?,
            store::lock(root)?,
        ];
        Ok(Self {
            _locks: locks,
            root,
            actor: (actor, ws),
            peer: (peer, other),
        })
    }

    fn execute(self, action: Action<'_>, clock: impl device::Clock) -> Result<Value> {
        let owner = store::owner(self.root)?;
        let actor = Endpoint::load(self.actor.1, self.actor.0, &owner);
        let peer = Endpoint::load(&self.peer.1, self.peer.0, &owner);
        // Failed lookups and unapproved channels must not bootstrap custody.
        // An existing ledger, conversely, must retire stale grants on refusal.
        let (mut store, actor, peer) = if store::exists(&self.root.join("peers"))? {
            (store::Store::open(self.root, &owner)?, actor, peer)
        } else {
            let actor = actor?;
            let peer = peer?;
            match &action {
                Action::Note { channel, text } => {
                    actor.authorize(&peer, channel, text.len())?;
                    if actor.transform(&peer, channel)?.is_some() {
                        return Err(Error::Denied);
                    }
                }
                Action::Projected { permit, text } => {
                    permit.check(&actor, &peer, text.len())?;
                }
                Action::File { channel, .. } => {
                    actor.file_path(&peer, channel)?;
                }
                Action::List | Action::Pending => return Ok(Value::Array(Vec::new())),
                _ => return Err(Error::Replay),
            }
            (
                store::Store::create(self.root, &owner)?,
                Ok(actor),
                Ok(peer),
            )
        };
        store.journal.advance(clock()?)?;
        let a = store.journal.observe(self.actor.0, &actor);
        let b = store.journal.observe(self.peer.0, &peer);
        // Persist expiry and revocation even when the requested operation is
        // refused. Never report a receipt before publishing the journal head.
        let (actor, peer) = match (a, b, actor, peer) {
            (Ok(()), Ok(()), Ok(actor), Ok(peer)) => (actor, peer),
            (Err(e), _, _, _) | (_, Err(e), _, _) | (_, _, Err(e), _) | (_, _, _, Err(e)) => {
                store.commit()?;
                return Err(e);
            }
        };
        let consent = Consent {
            root: self.root,
            actor: &actor,
            peer: &peer,
            clock: &clock,
        };
        // Never publish a stale preview or staging acknowledgment. A completed
        // receive/import, cancellation or rejection reports the actual decision.
        let pending = matches!(action, Action::Pending);
        let publish = !matches!(
            action,
            Action::List
                | Action::Cancel(_)
                | Action::Reject(_)
                | Action::Receive(_, Some(_))
                | Action::AcceptFile(_, Some(_), _)
        );
        let result = store.apply(&consent, action);
        if let Err(err) = store.commit() {
            if result
                .as_ref()
                .is_ok_and(|view| view.get("undo_receipt").is_some())
            {
                return Err(Error::Imported(self.actor.0, Box::new(err)));
            }
            // Do not hide an already completed directory exchange behind
            // an unrelated failure to publish the peer journal.
            if matches!(
                result,
                Err(Error::Imported(..) | Error::History(bay_history::Error::Exchanged(..)))
            ) {
                return result;
            }
            return Err(err);
        }
        let view = result?;
        if publish {
            // Pending rows are ordered by deadline. If the earliest has
            // expired during publication, withhold the entire stale queue.
            let first = if pending {
                let Some(first) = view.as_array().ok_or(Error::Custody)?.first() else {
                    return Ok(view);
                };
                first
            } else {
                &view
            };
            let expires = first["expires_at"].as_u64().ok_or(Error::Custody)?;
            store.confirm_publication(
                self.root,
                &owner,
                [&actor, &peer].into_iter(),
                &clock,
                Some(expires),
            )?;
        }
        Ok(view)
    }
}

/// `args` starts with `peer`; the CLI resolves and removes the acting --id.
pub fn run(root: &Path, ws: &Path, args: &[String]) -> Result<()> {
    // Read bounded standard input before taking either workspace lock. The
    // note never appears in command arguments, subprocesses or diagnostics.
    let (peer, action) = parse(args, io::stdin().lock())?;
    let host = Host::lock(root, ws, peer)?;
    let result = host.execute(action, now)?;
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &result)?;
    writeln!(output)?;
    Ok(())
}
