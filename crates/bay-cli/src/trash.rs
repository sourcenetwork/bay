//! Quarantine moves the private registration, never its bound host directory.
//! A purge decision survives partial removal so cleanup needs no readable lockfile.
use crate::{Error, Result, actions, config, store, trial, workspace};
use rustix::fs::{AtFlags, CWD, RenameFlags, StatxFlags, renameat_with, statx};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn archived(root: &Path, key: &str) -> Result<bool> {
    let base = root.join("trash");
    if !exists(&base)? {
        return Ok(false);
    }
    store::private(&base)?;
    let ws = base.join(key);
    if !exists(&ws)? {
        return Ok(false);
    }
    store::private(&ws)?;
    config::load(root, &ws)?;
    Ok(true)
}

fn receipt(root: &Path, key: &str) -> PathBuf {
    root.join("registrations").join(key).join("purge")
}

pub(crate) fn purged(root: &Path, key: &str) -> Result<bool> {
    let path = receipt(root, key);
    if !exists(&path)? {
        return Ok(false);
    }
    let text = store::read(&path)?;
    let (binding, proof) = text
        .rsplit_once(':')
        .ok_or_else(|| Error::Refused("invalid purge record".into()))?;
    require!(
        proof == config::digest(&(store::owner(root)?, key, binding))?,
        "invalid purge record"
    );
    Ok(true)
}

fn mount(path: &Path) -> Result<u64> {
    let stat = statx(CWD, path, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::MNT_ID)?;
    require!(
        stat.stx_mask & StatxFlags::MNT_ID.bits() != 0,
        "mount identity unavailable"
    );
    Ok(stat.stx_mnt_id)
}

#[derive(Default)]
struct Inventory {
    allocated: u64,
    logical: u64,
    stamp: Sha256,
}

impl Inventory {
    fn visit(&mut self, path: &Path, volume: u64, depth: usize) -> Result<()> {
        require!(
            depth < 256 && mount(path)? == volume,
            "nested mount or excessive depth; quarantine refused"
        );
        let m = path.symlink_metadata()?;
        let name = path.file_name().unwrap().as_encoded_bytes();
        self.stamp.update((name.len() as u64).to_le_bytes());
        self.stamp.update(name);
        self.stamp.update(m.ino().to_le_bytes());
        self.stamp.update(m.mode().to_le_bytes());
        self.stamp.update(m.ctime().to_le_bytes());
        self.stamp.update(m.ctime_nsec().to_le_bytes());
        self.stamp.update(m.len().to_le_bytes());
        self.allocated = self
            .allocated
            .saturating_add(m.blocks().saturating_mul(512));
        if m.is_dir() {
            let mut entries = fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
            entries.sort_by_key(fs::DirEntry::file_name);
            self.stamp.update((entries.len() as u64).to_le_bytes());
            for child in entries {
                self.visit(&child.path(), volume, depth + 1)?;
            }
        } else {
            self.logical = self.logical.saturating_add(m.len());
        }
        Ok(())
    }
}

fn inventory(ws: &Path) -> Result<Inventory> {
    let mut inventory = Inventory::default();
    inventory.visit(ws, mount(ws.parent().unwrap())?, 0)?;
    Ok(inventory)
}

fn describe(root: &Path, ws: &Path) -> Result<Value> {
    store::private(ws)?;
    let cfg = config::load(root, ws)?;
    let inv = inventory(ws)?;
    let points = bay_history::list(ws)?;
    let sealed = crate::sealed::inventory(root, cfg.id)?;
    Ok(
        json!({"id":cfg.id,"owner":cfg.owner,"name":cfg.name,"mode":cfg.workspace.label(),
        "generation":cfg.generation,"checkpoints":points.len(),
        "sealed_revisions_retained_outside_trash":sealed.len(),
        "pinned":points.iter().filter(|p|p.pinned).count(),
        "protected":points.iter().filter(|p|p.protected).count(),
        "logical_bytes":inv.logical,"allocated_bytes":inv.allocated,
        "inventory":format!("{:x}",inv.stamp.finalize())}),
    )
}

fn list(root: &Path) -> Result<()> {
    let mut rows = Vec::new();
    for dir in ["trash", "purging"] {
        let base = root.join(dir);
        if !exists(&base)? {
            continue;
        }
        store::private(&base)?;
        for item in fs::read_dir(base)? {
            let path = item?.path();
            store::private(&path)?;
            let _lock = store::lock(&path)?;
            let id = path.file_name().unwrap().to_string_lossy();
            if dir == "purging" {
                require!(purged(root, &id)?, "missing purge decision");
                rows.push(json!({"id":id,"phase":"purging","retry_confirmation":store::read(&receipt(root,&id))?.split(':').next()}));
            } else {
                let mut row = describe(root, &path)?;
                row["phase"] = "quarantined".into();
                rows.push(row);
            }
        }
    }
    rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    actions::output(&rows)
}

fn relocate(ws: &Path, dest: &Path) -> Result<()> {
    let base = dest.parent().unwrap();
    store::dir(base)?;
    renameat_with(CWD, ws, CWD, dest, RenameFlags::NOREPLACE)?;
    File::open(base)?.sync_all()?;
    File::open(ws.parent().unwrap())?.sync_all()?;
    Ok(())
}

fn binding(ws: &Path, hash: &str) -> Result<String> {
    let meta = ws.symlink_metadata()?;
    Ok(format!("{hash}:{}:{}", meta.dev(), meta.ino()))
}

fn record(root: &Path, key: &str, owner: &str, binding: &str) -> Result<()> {
    let proof = config::digest(&(owner, key, binding))?;
    store::put(&receipt(root, key), format!("{binding}:{proof}").as_bytes())
}

fn finish(root: &Path, key: &str, hash: &str) -> Result<()> {
    let dir = root.join("purging");
    store::private(&dir)?;
    let dest = dir.join(key);
    let decision = store::read(&receipt(root, key))?;
    require!(
        purged(root, key)? && decision.split(':').next() == Some(hash),
        "purge confirmation changed"
    );
    if exists(&dest)? {
        store::private(&dest)?;
        require!(
            decision.starts_with(&format!("{}:", binding(&dest, hash)?)),
            "purge directory changed"
        );
        inventory(&dest)?;
        store::discard(&dest)?;
    }
    let done = format!("{hash}:done");
    if !decision.starts_with(&format!("{done}:")) {
        record(root, key, &store::owner(root)?, &done)?;
    }
    actions::output(&json!({"id":key,"phase":"purged"}))
}

pub(crate) fn run(root: &Path, args: &[String]) -> Result<()> {
    let _registry = store::lock(root)?;
    if matches!(args, [cmd] if cmd == "list") {
        return list(root);
    }
    let [action, id, flags @ ..] = args else {
        return Err(Error::Refused(
            "usage: bay trash put|restore|purge UUID -n|--confirm ID".into(),
        ));
    };
    require!(
        matches!(action.as_str(), "put" | "restore" | "purge"),
        "unknown trash operation"
    );
    let key = if action == "put" {
        workspace::select(root, Some(id), false)?
            .ok_or_else(|| Error::Refused("workspace not found".into()))?
            .1
            .id
            .to_string()
    } else {
        require!(
            Uuid::parse_str(id).is_ok_and(|x| x.to_string() == *id),
            "use the full UUID from bay trash list"
        );
        id.clone()
    };
    let active = root.join("workspaces").join(&key);
    let cold = root.join("trash").join(&key);
    store::private(&root.join("registrations"))?;
    store::private(&root.join("registrations").join(&key))?;
    let confirmed = match flags {
        [] => None,
        [flag] if matches!(flag.as_str(), "-n" | "--dry-run") => None,
        [flag, hash] if flag == "--confirm" => Some(hash),
        _ => return Err(Error::Refused("expected -n or --confirm PLAN".into())),
    };
    if action == "purge" && !archived(root, &key)? && !exists(&active)? && purged(root, &key)? {
        return finish(
            root,
            &key,
            confirmed.ok_or_else(|| {
                Error::Refused("purge committed; see bay trash list for cleanup".into())
            })?,
        );
    }
    let ws = if action == "put" { &active } else { &cold };
    store::private(ws.parent().unwrap())?;
    store::private(ws)?;
    let _lock = store::lock(ws)?;
    require!(
        !exists(if action == "put" { &cold } else { &active })?,
        "duplicate registration; resolve collision first"
    );
    for marker in [
        "scope",
        "machine.json",
        "control.sock",
        "transfer.hold",
        "updating",
        "migrating",
    ] {
        require!(
            !exists(&ws.join(marker))?,
            "stop and recover this Bay before quarantine or removal"
        );
    }
    let cfg = config::load(root, ws)?;
    bay_broker::check_ungranted(ws)?;
    require!(
        cfg.peers == bay_peers::Peers::default(),
        "remove peer channels before quarantine"
    );
    if action == "restore" {
        workspace::unique(root, &cfg.name, None)?;
        workspace::check_overlap(root, &cfg.workspace, None)?;
        if let Some(path) = cfg.workspace.original() {
            bay_history::original_directory(ws, path)?;
        }
    }
    require!(
        !trial::rows(root)?
            .iter()
            .any(|row| row["trial"]["parent"] == key || row["trial"]["promotion"] == key),
        "resolve dependent Trials first"
    );
    let info = describe(root, ws)?;
    let mut details = json!({"action":action,"workspace":info,"permanent":action=="purge","host_tree":"unchanged"});
    let groups = crate::group::memberships(root, cfg.id)?;
    if !groups.is_empty() {
        details["groups"] = serde_json::to_value(groups)?;
        details["group_effect"] = match action.as_str() {
            "put" => "This member becomes unavailable until restored. Group backups will be blocked.",
            "restore" => "This UUID becomes available to these group selections again.",
            _ => "This UUID becomes permanently unavailable. Update or remove these selections before another group backup.",
        }.into();
    }
    let hash = config::digest(&details)?;
    let Some(review) = confirmed else {
        return actions::output(&json!({"plan_id":hash,"review":details}));
    };
    require!(*review == hash, "stale trash review; preview again");
    let _policy = bay_broker::require_ungranted(ws)?;
    if action == "purge" {
        record(root, &key, &cfg.owner, &binding(ws, &hash)?)?;
        relocate(ws, &root.join("purging").join(&key))?;
        return finish(root, &key, &hash);
    }
    if exists(&receipt(root, &key))? {
        fs::remove_file(receipt(root, &key))?;
        File::open(root.join("registrations").join(&key))?.sync_all()?;
    }
    relocate(ws, if action == "put" { &cold } else { &active })?;
    actions::output(&details)
}
