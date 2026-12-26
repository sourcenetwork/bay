use crate::{
    Action, Error, Result, digest,
    policy::{Endpoint, Kind, MAX_TTL, Revision},
    store::{self, Key, Store},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeMap, path::Path};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Note<'a> {
    #[serde(rename = "type")]
    kind: Kind,
    #[serde(borrow)]
    text: Cow<'a, str>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Envelope {
    pub exchange_id: Uuid,
    source: Revision,
    target: Revision,
    channel: String,
    kind: Kind,
    created_at: u64,
    expires_at: u64,
    pub bytes: usize,
    pub payload_sha256: String,
}

impl Envelope {
    fn involves(&self, id: Uuid) -> bool {
        self.source.id == id || self.target.id == id
    }

    fn pair(&self, actor: Uuid, peer: Uuid) -> bool {
        self.involves(actor) && self.involves(peer)
    }
}

#[derive(Serialize, Deserialize, Copy, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum State {
    PendingLocal,
    Staged,
    Received,
    Rejected,
    Cancelled,
    Expired,
    Revoked,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    envelope: Envelope,
    state: State,
    pub key: Option<Key>,
    staged_receipt: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cancellation_requested: bool,
}

impl Record {
    fn retire(&mut self, state: State) {
        self.state = state;
        self.key = None;
    }

    fn view(&self, actor: Uuid) -> Value {
        let e = &self.envelope;
        // A staged receipt is not a read notification or an automatic reply.
        let state = if actor != e.source.id {
            self.state
        } else if self.cancellation_requested || self.state == State::Cancelled {
            State::Cancelled
        } else if self.staged_receipt.is_some() {
            // Expiry or revocation of an untouched offer must look the same
            // as expiry or revocation after a private receiver decision.
            State::Staged
        } else {
            self.state
        };
        json!({
            "exchange_id": e.exchange_id, "source": e.source.id, "target": e.target.id,
            "channel": e.channel, "type": e.kind, "expires_at": e.expires_at,
            "state": state, "staged_receipt": self.staged_receipt,
        })
    }

    fn preview(&self, actor: Uuid, text: &str, plan: String) -> Value {
        let mut view = self.view(actor);
        if self.envelope.kind == Kind::Files {
            view["hex"] = text.into();
        } else {
            view["escaped_text"] = Value::String(text.escape_default().to_string());
        }
        view["plan_id"] = Value::String(plan);
        view["bytes"] = self.envelope.bytes.into();
        view
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Journal {
    recorded_at: u64,
    #[serde(default, skip_serializing_if = "crate::device::Devices::empty")]
    pub(crate) devices: crate::device::Devices,
    revisions: BTreeMap<Uuid, Revision>,
    pub items: BTreeMap<Uuid, Record>,
}

pub(crate) trait IncludesPeer: Fn(Uuid) -> bool {}
impl<F> IncludesPeer for F where F: Fn(Uuid) -> bool {}

impl Journal {
    pub fn advance(&mut self, now: u64) -> Result<()> {
        if now < self.recorded_at {
            return Err(Error::Rollback);
        }
        self.recorded_at = now;
        self.devices.expire(now);
        self.items.retain(|_, record| {
            if record.key.is_some() && record.envelope.expires_at <= now {
                record.retire(State::Expired);
            }
            // Retain replay tombstones well beyond the longest valid offer.
            now - record.envelope.created_at <= MAX_TTL * 2
        });
        Ok(())
    }

    pub fn observe(&mut self, id: Uuid, endpoint: &Result<Endpoint>) -> Result<()> {
        let current = endpoint.as_ref().ok().map(|ep| &ep.revision);
        self.devices.observe(id, current);
        for record in self.items.values_mut().filter(|r| r.key.is_some()) {
            let e = &record.envelope;
            if (e.source.id == id && current != Some(&e.source))
                || (e.target.id == id && current != Some(&e.target))
            {
                record.retire(State::Revoked);
            }
        }
        if let Some(new) = current {
            if let Some(old) = self.revisions.get(&id) {
                if new == old {
                    return Ok(());
                }
                if new.generation <= old.generation {
                    return Err(Error::Rollback);
                }
            } else if self.revisions.len() >= 4096 {
                return Err(Error::Quota);
            }
            self.revisions.insert(id, new.clone());
        }
        Ok(())
    }

    pub fn recheck(&mut self, ws: &Path, endpoint: &Endpoint, owner: &str) -> Result<()> {
        let id = endpoint.revision.id;
        let latest = Endpoint::load(ws, id, owner);
        if matches!(&latest, Ok(active) if active.revision == endpoint.revision) {
            return Ok(());
        }
        self.observe(id, &latest)?;
        latest?;
        Err(Error::Approval)
    }

    pub(crate) fn pending<F>(&self, actor: Uuid, includes: F) -> Vec<Value>
    where
        F: IncludesPeer,
    {
        let mut rows: Vec<_> = self
            .items
            .values()
            .filter(|r| {
                let e = &r.envelope;
                (e.source.id == actor && r.state == State::PendingLocal && includes(e.target.id))
                    || (e.target.id == actor
                        && r.state == State::Staged
                        && r.staged_receipt.is_some()
                        && includes(e.source.id))
            })
            .collect();
        rows.sort_unstable_by_key(|r| (r.envelope.expires_at, r.envelope.exchange_id));
        rows.into_iter().map(|r| r.view(actor)).collect()
    }

    fn capacity(&self, id: Uuid, length: usize) -> Result<()> {
        let mut active = 0;
        let mut bytes = length;
        let mut recent = 0;
        for record in self.items.values().filter(|r| r.envelope.involves(id)) {
            if record.key.is_some() {
                active += 1;
                bytes += record.envelope.bytes;
            }
            if self.recorded_at - record.envelope.created_at < 60 {
                recent += 1;
            }
        }
        if self.items.len() >= 2048 || active >= 32 || bytes > 256 << 10 || recent >= 8 {
            return Err(Error::Quota);
        }
        Ok(())
    }
}

pub(crate) struct Consent<'a> {
    pub root: &'a Path,
    pub actor: &'a Endpoint,
    pub peer: &'a Endpoint,
    pub clock: &'a dyn crate::device::Clock,
}

impl Consent<'_> {
    // The workspace locks serialize Bay operations, not manual edits. Observe
    // both endpoints even on refusal so restoring a candidate cannot revive a
    // permit invalidated while a helper, checkpoint or journal sync was busy.
    pub fn recheck(&self, journal: &mut Journal, expires: u64) -> Result<()> {
        let owner = store::owner(self.root)?;
        let base = self.root.join("workspaces");
        let mut check = |endpoint: &Endpoint| {
            let ws = base.join(endpoint.revision.id.to_string());
            journal.recheck(&ws, endpoint, &owner)
        };
        let actor = check(self.actor);
        let peer = check(self.peer);
        let now = (self.clock)()?;
        journal.advance(now)?;
        actor?;
        peer?;
        if now >= expires {
            return Err(Error::Replay);
        }
        Ok(())
    }
}

impl Store {
    // A successful clock tick may expire an offer outside the current
    // audience. Publish that tick, then recheck after the extra sync. Refuse
    // a snapshot if the journal is too slow to settle.
    pub(crate) fn confirm_publication<'a, I>(
        &mut self,
        root: &Path,
        owner: &str,
        endpoints: I,
        clock: &dyn crate::device::Clock,
        expires: Option<u64>,
    ) -> Result<()>
    where
        I: Iterator<Item = &'a Endpoint> + Clone,
    {
        let base = root.join("workspaces");
        for _ in 0..2 {
            let observed = self.journal.recorded_at;
            let mut check = Ok(());
            for active in endpoints.clone() {
                let ws = base.join(active.revision.id.to_string());
                check = check.and(self.journal.recheck(&ws, active, owner));
            }
            let time = clock().and_then(|now| {
                self.journal.advance(now)?;
                if expires.is_some_and(|until| now >= until) {
                    return Err(Error::Replay);
                }
                Ok(())
            });
            let binding = store::owner(root).and_then(|current| {
                if current == owner {
                    Ok(())
                } else {
                    Err(Error::Approval)
                }
            });
            if binding.is_err() {
                for active in endpoints.clone() {
                    check = check.and(
                        self.journal
                            .observe(active.revision.id, &Err(Error::Approval)),
                    );
                }
            }
            let result = binding.and(time).and(check);
            if result.is_ok() && observed == self.journal.recorded_at {
                return Ok(());
            }
            self.commit()?;
            result?;
        }
        Err(Error::Busy)
    }

    fn prepare(
        &mut self,
        source: &Endpoint,
        target: &Endpoint,
        channel: &str,
        kind: Kind,
        text: &str,
    ) -> Result<Value> {
        let note = Note {
            kind,
            text: Cow::Borrowed(text),
        };
        let mut data = Zeroizing::new(serde_json::to_vec(&note)?);
        let ttl = source.authorize(target, channel, data.len())?;
        self.journal.capacity(source.revision.id, data.len())?;
        self.journal.capacity(target.revision.id, data.len())?;
        let exchange_id = Uuid::new_v4();
        if self.journal.items.contains_key(&exchange_id) {
            return Err(Error::Replay);
        }
        let envelope = Envelope {
            exchange_id,
            source: source.revision.clone(),
            target: target.revision.clone(),
            channel: channel.into(),
            kind: note.kind,
            created_at: self.journal.recorded_at,
            expires_at: self.journal.recorded_at + ttl,
            bytes: data.len(),
            payload_sha256: digest(&data),
        };
        let plan = self.authenticate("release", &envelope)?;
        let key = self.seal_note(&envelope, &mut data)?;
        let record = Record {
            envelope,
            state: State::PendingLocal,
            key: Some(key),
            staged_receipt: None,
            cancellation_requested: false,
        };
        let mut view = record.preview(source.revision.id, text, plan);
        if note.kind == Kind::Files {
            view["path"] = source.file_path(target, channel)?.into();
        }
        self.journal.items.insert(exchange_id, record);
        Ok(view)
    }

    fn review(
        &mut self,
        consent: &Consent<'_>,
        id: Uuid,
        release: bool,
        confirm: Option<&str>,
        file: Option<crate::Acceptance>,
    ) -> Result<Value> {
        let (source, target) = if release {
            (consent.actor, consent.peer)
        } else {
            (consent.peer, consent.actor)
        };
        let record = self.journal.items.get(&id).ok_or(Error::Replay)?;
        let e = &record.envelope;
        let (action, actor, expected) = if release {
            ("release", source.revision.id, State::PendingLocal)
        } else {
            ("receive", target.revision.id, State::Staged)
        };
        if e.source != source.revision || e.target != target.revision || record.state != expected {
            return Err(Error::Replay);
        }
        let ttl = source.authorize(target, &e.channel, e.bytes)?;
        if e.expires_at != e.created_at + ttl || self.journal.recorded_at >= e.expires_at {
            return Err(Error::Replay);
        }
        let receipt = self.authenticate("staged", e)?;
        if !release && record.staged_receipt.as_ref() != Some(&receipt) {
            return Err(Error::Custody);
        }
        let expires = e.expires_at;
        let bridge = source.bridge(target, &e.channel)?;
        if !release {
            if let Some(adapter) = bridge {
                adapter.authorize(consent.root, target, &e.payload_sha256)?;
            }
        }
        let data = self.open_note(e, record.key.as_ref().ok_or(Error::Custody)?)?;
        let note: Note<'_> = serde_json::from_slice(&data).map_err(|_| Error::Custody)?;
        if note.kind != e.kind {
            return Err(Error::Custody);
        }
        if !release && (e.kind == Kind::Files) != file.is_some() {
            return Err(Error::Denied);
        }
        if let Some(policy) = file {
            let offer = crate::files::Offer {
                root: consent.root,
                target,
                path: source.file_path(target, &e.channel)?,
                id,
                receipt: &receipt,
                text: &note.text,
            };
            let mut view = record.view(actor);
            let check = || consent.recheck(&mut self.journal, expires);
            if offer.accept(policy, confirm, &mut view, check)? {
                self.journal
                    .items
                    .get_mut(&id)
                    .ok_or(Error::Replay)?
                    .retire(State::Received);
                view["state"] = "received".into();
            }
            return Ok(view);
        }
        let plan = self.authenticate(action, e)?;
        let Some(confirm) = confirm else {
            let mut view = record.preview(actor, &note.text, plan);
            if e.kind == Kind::Files {
                view["path"] = source.file_path(target, &e.channel)?.into();
            }
            return Ok(view);
        };
        if confirm != plan {
            return Err(Error::Review);
        }
        let delivered = if let Some(adapter) = bridge.filter(|_| release) {
            adapter.authorize(consent.root, target, &e.payload_sha256)?;
            let sealed = self.sealed(e)?;
            consent.recheck(&mut self.journal, expires)?;
            adapter.deliver(consent.root, &sealed)
        } else {
            Ok(())
        };
        consent.recheck(&mut self.journal, expires)?;
        delivered?;
        let record = self.journal.items.get_mut(&id).ok_or(Error::Replay)?;
        if release {
            record.state = State::Staged;
            record.staged_receipt = Some(receipt);
        } else {
            record.retire(State::Received);
        }
        Ok(record.view(actor))
    }

    pub fn apply(&mut self, consent: &Consent<'_>, action: Action<'_>) -> Result<Value> {
        let actor = consent.actor;
        let peer = consent.peer;
        let a = actor.revision.id;
        let b = peer.revision.id;
        match action {
            Action::Note { channel, text } => {
                if actor.transform(peer, channel)?.is_some() {
                    return Err(Error::Denied);
                }
                self.prepare(actor, peer, channel, Kind::Note, &text)
            }
            Action::Projected { permit, text } => {
                permit.check(actor, peer, text.len())?;
                self.prepare(actor, peer, &permit.channel, Kind::Note, &text)
            }
            Action::File {
                channel,
                checkpoint,
            } => {
                let path = actor.file_path(peer, channel)?;
                let ws = consent.root.join("workspaces").join(a.to_string());
                let bytes = Zeroizing::new(
                    bay_history::saved_file(&ws, checkpoint, path, crate::policy::MAX_BYTES / 2)
                        .map_err(|_| Error::Selection)?,
                );
                let text = Zeroizing::new(hex::encode(bytes.as_slice()));
                self.prepare(actor, peer, channel, Kind::Files, &text)
            }
            Action::Release(id, plan) => self.review(consent, id, true, plan, None),
            Action::Receive(id, plan) => self.review(consent, id, false, plan, None),
            Action::AcceptFile(id, plan, policy) => {
                self.review(consent, id, false, plan, Some(policy))
            }
            Action::Cancel(id) | Action::Reject(id) => {
                let record = self.journal.items.get_mut(&id).ok_or(Error::Replay)?;
                if !record.envelope.pair(a, b) {
                    return Err(Error::Replay);
                }
                match action {
                    Action::Cancel(_) if record.envelope.source.id == a => {
                        // Acknowledge closing the sender's offer, not whether
                        // the recipient could still act on it.
                        if record.key.is_some() {
                            record.retire(State::Cancelled);
                        } else if record.staged_receipt.is_some() {
                            record.cancellation_requested = true;
                        } else {
                            return Err(Error::Replay);
                        }
                    }
                    Action::Reject(_)
                        if record.envelope.target.id == a && record.state == State::Staged =>
                    {
                        record.retire(State::Rejected);
                    }
                    _ => return Err(Error::Replay),
                }
                Ok(record.view(a))
            }
            Action::Pending => Ok(Value::Array(self.journal.pending(a, |id| id == b))),
            Action::List => Ok(Value::Array(
                self.journal
                    .items
                    .values()
                    .filter(|r| {
                        r.envelope.pair(a, b)
                            && (r.envelope.source.id == a || r.staged_receipt.is_some())
                    })
                    .map(|r| r.view(a))
                    .collect(),
            )),
        }
    }
}
