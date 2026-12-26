//! Explicit review settles custody once, not once per peer. Never probe a
//! remote device or enumerate the registry to discover additional peers.
use super::{Endpoint, Kind, Peers, Uuid, store};
use crate::{Error, Result, device::Clock};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

impl Peers {
    /// Local offers needing this operator's decision. Unlike `channels`, this
    /// advances an existing journal and can retire expired or revoked offers.
    pub fn pending(&self, root: &Path, id: Uuid, generation: u64, owner: &str) -> Result<Value> {
        self.pending_at(root, id, generation, owner, crate::now)
    }

    pub(crate) fn pending_at<C>(
        &self,
        root: &Path,
        id: Uuid,
        generation: u64,
        owner: &str,
        clock: C,
    ) -> Result<Value>
    where
        C: Clock,
    {
        self.validate(id)?;
        let base = root.join("workspaces");
        store::directory(root)?;
        store::directory(&base)?;
        let mut ids = BTreeSet::from([id]);
        for row in &self.channels {
            if row.kind != Kind::Status
                && [false, true]
                    .into_iter()
                    .any(|out| self.direction.allows(out) && row.direction.allows(out))
            {
                ids.insert(row.peer);
            }
        }
        let mut locks = BTreeMap::new();
        let mut unavailable = Vec::new();
        for peer in ids {
            match store::lock(&base.join(peer.to_string())) {
                Ok(file) => {
                    locks.insert(peer, file);
                }
                Err(e) if peer == id => return Err(e),
                Err(_) => unavailable.push(peer),
            }
        }
        let _registry = store::lock(root)?;
        if store::owner(root)? != owner {
            return Err(Error::Approval);
        }
        let load = |peer: Uuid| Endpoint::load(&base.join(peer.to_string()), peer, owner);
        let actor = load(id);
        let current =
            matches!(&actor, Ok(a) if a.revision.generation == generation && &a.peers == self);
        let mut endpoints = BTreeMap::new();
        if current {
            for &peer in locks.keys().filter(|&&p| p != id) {
                let endpoint = load(peer);
                if endpoint.is_err() {
                    unavailable.push(peer);
                }
                endpoints.insert(peer, endpoint);
            }
        }
        unavailable.sort_unstable();
        let mut pending = Vec::new();
        if store::exists(&root.join("peers"))? {
            let mut custody = store::Store::open(root, owner)?;
            // Contention is not evidence of a withdrawal. Once locked, an
            // invalid approval or guest custody revokes that endpoint as in
            // pairwise list. Persist every observation even on refusal.
            let initial = clock().and_then(|now| custody.journal.advance(now));
            let mut check = custody.journal.observe(id, &actor);
            for (&peer, endpoint) in &endpoints {
                check = check.and(custody.journal.observe(peer, endpoint));
            }
            custody.commit()?;
            initial?;
            check?;
            pending = custody
                .journal
                .pending(id, |peer| matches!(endpoints.get(&peer), Some(Ok(_))));
            if let Some(first) = pending.first() {
                let expires = first["expires_at"].as_u64().ok_or(Error::Custody)?;
                custody.confirm_publication(
                    root,
                    owner,
                    actor.iter().chain(endpoints.values().flatten()),
                    &clock,
                    Some(expires),
                )?;
            }
        }
        actor?;
        if !current || store::owner(root)? != owner {
            return Err(Error::Approval);
        }
        Ok(
            json!({"workspace":id, "generation":generation,"pending":pending,"unavailable":unavailable}),
        )
    }
}
