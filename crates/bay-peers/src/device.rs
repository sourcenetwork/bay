//! One signed, single-use question per observation. Transport is untrusted;
//! only the host operator can install the other workspace's verification key.
mod direct;
pub(crate) use direct::Direct;
mod wire;
use crate::{
    Endpoint, Error, Result, now,
    policy::Revision,
    store::{self, Store},
    uuid,
};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    path::Path,
};
use uuid::Uuid;
pub use wire::Status;
pub(crate) use wire::verify_key;
use wire::{Challenge, Grant, Response};
use zeroize::Zeroizing;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Devices {
    keys: BTreeMap<Uuid, Seed>,
    requests: BTreeMap<Uuid, Slot>,
}

#[derive(Serialize, Deserialize)]
struct Seed([u8; 32]);
impl Drop for Seed {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Slot {
    revision: Revision,
    question: Challenge,
    answer: Option<Response>,
    retired: bool,
    recorded: u64,
}

impl Devices {
    pub fn empty(&self) -> bool {
        self.keys.is_empty() && self.requests.is_empty()
    }

    pub fn expire(&mut self, now: u64) {
        self.requests
            .retain(|_, slot| now < slot.question.until || now - slot.recorded < 60);
    }

    pub fn observe(&mut self, id: Uuid, revision: Option<&Revision>) {
        for slot in self.requests.values_mut().filter(|s| s.revision.id == id) {
            if Some(&slot.revision) != revision {
                slot.retired = true;
                slot.answer = None;
            }
        }
    }

    fn reserve(
        &mut self,
        grant: &Grant<'_>,
        question: Challenge,
        answer: Option<Response>,
    ) -> Result<()> {
        let recent = self
            .requests
            .values()
            .filter(|s| s.revision.id == grant.local.id && grant.now - s.recorded < 60);
        if self.requests.len() >= 512 || recent.take(8).count() == 8 {
            return Err(Error::Quota);
        }
        if self.requests.contains_key(&question.nonce) {
            return Err(Error::Conflict);
        }
        self.requests.insert(
            question.nonce,
            Slot {
                revision: grant.local.clone(),
                question,
                answer,
                retired: false,
                recorded: grant.now,
            },
        );
        Ok(())
    }

    fn identity(&mut self, id: Uuid, create: bool) -> Result<SigningKey> {
        if let std::collections::btree_map::Entry::Vacant(entry) = self.keys.entry(id) {
            if !create {
                return Err(Error::Identity);
            }
            let mut seed = Seed([0; 32]);
            getrandom::fill(&mut seed.0)?;
            entry.insert(seed);
        }
        Ok(SigningKey::from_bytes(&self.keys[&id].0))
    }

    fn answer(&mut self, grant: &Grant<'_>, bytes: &[u8], probe: impl Probe) -> Result<Value> {
        let question = grant.question(bytes)?;
        if let Some(slot) = self.requests.get(&question.nonce) {
            if slot.retired || slot.revision != *grant.local || slot.question != question {
                return Err(Error::Replay);
            }
            let response = slot.answer.as_ref().ok_or(Error::Replay)?;
            if grant.now >= response.until {
                return Err(Error::Replay);
            }
            return grant.sign(response);
        }
        let response = grant.reply(&question, probe())?;
        let packet = grant.sign(&response)?;
        if serde_json::to_vec(&packet)?.len() > question.max_bytes {
            return Err(Error::Quota);
        }
        self.reserve(grant, question, Some(response))?;
        Ok(packet)
    }

    fn receive(&mut self, grant: &Grant<'_>, bytes: &[u8], lookup: bool) -> Result<Value> {
        let answer: Response = grant.open(bytes)?;
        let slot = self.requests.get_mut(&answer.nonce).ok_or(Error::Replay)?;
        if slot.retired || &slot.revision != grant.local {
            return Err(Error::Replay);
        }
        grant.check(&slot.question, &answer)?;
        match &slot.answer {
            Some(old) if old != &answer => return Err(Error::Conflict),
            Some(_) if !lookup => return Err(Error::Replay),
            None if lookup => return Err(Error::Replay),
            _ => {}
        }
        let receipt = json!({"source":grant.remote, "channel": grant.channel, "status":answer.status,
            "request":answer.nonce, "observed_at":answer.observed, "expires_at":answer.until});
        if !lookup {
            slot.answer = Some(answer);
        }
        Ok(receipt)
    }

    fn apply(
        &mut self,
        endpoint: &Endpoint,
        args: &[String],
        bytes: &[u8],
        now: u64,
        probe: impl Probe,
    ) -> Result<Value> {
        let id = endpoint.revision.id;
        let key = self.identity(id, args == ["identity"])?;
        if args == ["identity"] {
            return Ok(
                json!({"workspace":id, "peer_key":hex::encode(key.verifying_key().as_bytes()),
                    "pinc_key":direct::public_key(&key)}),
            );
        }
        let [verb, other, channel] = args else {
            return Err(Error::DeviceUsage);
        };
        let grant = Grant::new(endpoint, key, uuid(other)?, channel, verb == "answer", now)?;
        match verb.as_str() {
            "request" => {
                if endpoint
                    .status_grant(grant.remote, channel, false)?
                    .direct
                    .is_some()
                {
                    // An uncertain network failure must retry the same challenge.
                    if let Some(slot) = self.requests.values().find(|s| {
                        !s.retired
                            && s.answer.is_none()
                            && s.revision == endpoint.revision
                            && s.question.source == grant.remote
                            && s.question.channel == grant.channel
                            && s.question.until > now
                    }) {
                        return grant.sign(&slot.question);
                    }
                }
                let question = grant.ask();
                let packet = grant.sign(&question)?;
                self.reserve(&grant, question, None)?;
                Ok(packet)
            }
            "answer" => self.answer(&grant, bytes, probe),
            "accept" | "receipt" => self.receive(&grant, bytes, verb == "receipt"),
            _ => Err(Error::DeviceUsage),
        }
    }
}

pub(super) trait Probe: FnOnce() -> Status {}
impl<F> Probe for F where F: FnOnce() -> Status {}
pub(super) trait Clock: Fn() -> Result<u64> {}
impl<F> Clock for F where F: Fn() -> Result<u64> {}
pub type WorktreeProbe = fn(&Path) -> Status;

pub(super) fn transact(
    root: &Path,
    ws: &Path,
    args: &[String],
    bytes: &[u8],
    clock: impl Clock,
    probe: impl Probe,
) -> Result<Value> {
    process(root, ws, args, bytes, clock, probe, None)
}

fn process(
    root: &Path,
    ws: &Path,
    args: &[String],
    bytes: &[u8],
    clock: impl Clock,
    probe: impl Probe,
    connection: Option<&direct::Route>,
) -> Result<Value> {
    let id = uuid(
        ws.file_name()
            .and_then(|s| s.to_str())
            .ok_or(Error::Identity)?,
    )?;
    if ws != root.join("workspaces").join(id.to_string()) {
        return Err(Error::Identity);
    }
    let _locks = [store::lock(ws)?, store::lock(root)?];
    let owner = store::owner(root)?;
    let endpoint = Endpoint::load(ws, id, &owner);
    if endpoint.as_ref().is_ok_and(|e| e.original.is_some()) {
        return Err(Error::Denied);
    }
    let mut state = if store::exists(&root.join("peers"))? {
        Store::open(root, &owner)?
    } else if args == ["identity"] && endpoint.is_ok() {
        Store::create(root, &owner)?
    } else {
        return Err(Error::Identity);
    };
    let start = clock()?;
    state.journal.advance(start)?;
    let result = state.journal.observe(id, &endpoint).and_then(|()| {
        let endpoint = endpoint?;
        if let [verb, other, channel] = args {
            let peer = uuid(other)?;
            let outbound = verb == "answer";
            let grant = endpoint.status_grant(peer, channel, outbound)?;
            match (connection, grant.direct) {
                (Some(route), Some(_)) if route.matches(&endpoint, peer, channel) => {
                    if verb == "accept" {
                        route.authorize(root, id, bytes)?;
                    }
                }
                (None, None) => {}
                _ => return Err(Error::Denied),
            }
        }
        let packet = state
            .journal
            .devices
            .apply(&endpoint, args, bytes, start, probe)?;
        if let Some(route) = connection.filter(|_| args[0] == "answer") {
            route.authorize(root, uuid(&args[1])?, &serde_json::to_vec(&packet)?)?;
        }
        // A config editor need not honor Bay's locks during the Git probe.
        state.journal.recheck(ws, &endpoint, &owner)?;
        Ok((packet, endpoint))
    });
    let end = clock()?;
    state.journal.advance(end)?;
    state.commit()?;
    let (packet, endpoint) = result?;
    // Signing, observation and durable publication can outlive consent.
    // Retire a changed binding before any cached answer or receipt escapes.
    let expires = packet
        .pointer("/body/until")
        .or_else(|| packet.get("expires_at"))
        .and_then(Value::as_u64);
    state.confirm_publication(root, &owner, std::iter::once(&endpoint), &clock, expires)?;
    Ok(packet)
}

pub fn device(root: &Path, ws: &Path, args: &[String], probe: WorktreeProbe) -> Result<()> {
    let mut bytes = Zeroizing::new(Vec::new());
    if args
        .first()
        .is_some_and(|s| matches!(s.as_str(), "answer" | "accept" | "receipt"))
    {
        io::stdin()
            .lock()
            .take(wire::LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > wire::LIMIT {
            return Err(Error::Quota);
        }
    }
    let packet = match args {
        [verb, other, channel] if matches!(verb.as_str(), "poll" | "serve-status") => {
            direct::exchange(root, ws, verb, uuid(other)?, channel, probe)?
        }
        _ => transact(root, ws, args, &bytes, now, || probe(ws))?,
    };
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &packet)?;
    writeln!(output)?;
    Ok(())
}
