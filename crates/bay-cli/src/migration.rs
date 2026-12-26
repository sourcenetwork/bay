//! Same-volume migrations never copy the writable tree or start a parallel
//! writer. The bay.lock rename is the cutover point. Before it, roll back the
//! candidate; afterwards finish publishing it and the receipt on recovery.
use crate::{
    Error, Result, actions,
    config::{self, Barrier, Config},
    image, store,
};
pub(crate) mod mode;
use clap::Parser;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(name = "bay migrate")]
struct Options {
    #[arg(long)]
    barrier: String,
    #[arg(long)]
    oci: Option<String>,
    #[arg(long, conflicts_with = "oci")]
    image: Option<String>,
    #[arg(long)]
    key: PathBuf,
    #[arg(long)]
    out: PathBuf,
    #[arg(short = 'n', long, conflicts_with = "confirm")]
    dry_run: bool,
    #[arg(long, alias = "apply")]
    confirm: Option<String>,
    #[arg(long, requires = "confirm")]
    approve_startup: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    switch: Option<mode::Switch>,
    before: String,
    after: String,
    prior: String,
    next: String,
    receipt: serde_json::Value,
}

pub(crate) fn recover(ws: &Path) -> Result<()> {
    let path = ws.join("migrating");
    if !path.try_exists()? {
        return Ok(());
    }
    let intent: Intent = serde_json::from_str(&store::read(&path)?)?;
    let active = config::digest_source(&store::read(&ws.join("bay.lock"))?);
    let requested = store::read(&ws.join("bay.toml"))?;
    require!(
        requested == intent.prior || requested == intent.next,
        "preferences edited while switching barriers; reconcile explicitly"
    );
    require!(
        active == intent.before || active == intent.after,
        "unknown barrier generation; refusing to resume"
    );
    if let Some(switch) = &intent.switch {
        switch.settle(ws, active == intent.after)?;
    }
    let text = if active == intent.before {
        &intent.prior
    } else {
        require!(
            active == intent.after && bay_core::valid_digest(&intent.after),
            "unknown barrier generation; refusing to resume"
        );
        let log = ws.join("migrations");
        store::dir(&log)?;
        store::put(
            &log.join(&intent.after),
            &serde_json::to_vec(&intent.receipt)?,
        )?;
        &intent.next
    };
    if &requested != text {
        store::put(&ws.join("bay.toml"), text.as_bytes())?;
    }
    fs::remove_file(path)?;
    File::open(ws)?.sync_all()?;
    Ok(())
}

fn target(root: &Path, opts: &Options) -> Result<Barrier> {
    if let Some(id) = &opts.image {
        require!(
            matches!(opts.barrier.as_str(), "microvm" | "fullvm"),
            "--image requires --barrier microvm or fullvm"
        );
        if opts.barrier == "fullvm" {
            crate::qemu::check(root, id)?;
        } else {
            bay_msb::draft_image(root, id)?;
        }
        return Ok(Barrier {
            kind: opts.barrier.clone(),
            image: Some(id.clone()),
            inventory: None,
        });
    }
    match (opts.barrier.as_str(),opts.oci.as_deref()){
        ("process",None)=>Ok(Barrier{kind:opts.barrier.clone(),image:None,inventory:None}),
        ("container"|"gvisor",Some(id))=>Ok(Barrier{kind:opts.barrier.clone(),image:Some(id.into()),inventory:Some(image::resolve(root,id)?.1)}),
        _=>Err(Error::Refused("choose process, container|gvisor --oci sha256:… or microvm|fullvm --image HEX; no fallback to another engine".into()))
    }
}

// Review the key revision, not its contents. A directory's ctime changes when
// the archive is staged, so bind only its identity and recheck its permissions.
fn backup_binding(root: &Path, cfg: &Config, key: &Path, out: &Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let dest = out
        .parent()
        .ok_or_else(|| Error::Refused("missing backup directory".into()))?;
    let private = key.symlink_metadata()?;
    let parent = dest.symlink_metadata()?;
    require!(
        key.is_absolute()
            && key.canonicalize()? == key
            && private.is_file()
            && private.nlink() == 1
            && private.len() == 32
            && private.mode() & 0o077 == 0
            && private.uid() == rustix::process::getuid().as_raw()
            && out.is_absolute()
            && dest.canonicalize()? == dest
            && parent.is_dir()
            && parent.uid() == private.uid()
            && parent.mode() & 0o022 == 0,
        "use a private standalone key and an operator-controlled backup directory"
    );
    for tree in [
        Some(root),
        cfg.workspace.source.as_deref(),
        cfg.workspace.binding.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        require!(
            !key.starts_with(tree) && !out.starts_with(tree),
            "keep the key and backup outside Bay storage and project folders"
        );
    }
    config::digest(&(
        key,
        private.dev(),
        private.ino(),
        private.ctime(),
        private.ctime_nsec(),
        out,
        parent.dev(),
        parent.ino(),
    ))
}

#[derive(serde::Serialize)]
struct Transition {
    generation: u64,
    operation: &'static str,
    lock_sha256: String,
    backup: serde_json::Value,
    backup_sha256: serde_json::Value,
}

fn receipts(ws: &Path, cfg: &Config, args: &[String]) -> Result<()> {
    let wanted = match args {
        [] => None,
        [value] => Some(
            value
                .parse::<u64>()
                .map_err(|_| Error::Refused("expected a generation number".into()))?,
        ),
        _ => {
            return Err(Error::Refused(
                "usage: bay migrate receipts [GENERATION]".into(),
            ));
        }
    };
    let (entries, detail) = transition_index(ws, cfg, wanted)?;
    if wanted.is_some() {
        return actions::output(
            &detail.ok_or_else(|| {
                Error::Refused("no transition receipt for this generation".into())
            })?,
        );
    }
    actions::output(&entries)
}

// Receipt paths describe a past operation. Never follow one to discover
// whether a backup, key or former host folder still exists.
fn transition_index(
    ws: &Path,
    cfg: &Config,
    wanted: Option<u64>,
) -> Result<(Vec<Transition>, Option<serde_json::Value>)> {
    let log = ws.join("migrations");
    let mut entries = std::collections::BTreeMap::new();
    let mut detail = None;
    let workspace = cfg.id.to_string();
    if log.try_exists()? {
        store::private(&log)?;
        for item in fs::read_dir(&log)? {
            let item = item?;
            let name = item.file_name();
            let Some(digest) = name.to_str().filter(|s| bay_core::valid_digest(s)) else {
                // Mode switches also archive retired exchange directories here.
                continue;
            };
            let value: serde_json::Value = serde_json::from_str(&store::read(&item.path())?)?;
            let generation = value["generation"]
                .as_u64()
                .ok_or_else(|| Error::Refused("missing transition generation".into()))?;
            require!(
                value["workspace"] == workspace
                    && (2..=cfg.generation).contains(&generation)
                    && !entries.contains_key(&generation),
                "foreign, future or duplicate transition receipt"
            );
            let action = if value.get("previous_name").is_some() {
                require!(
                    value["previous_name"].is_string() && value["name"].is_string(),
                    "invalid rename receipt"
                );
                "rename"
            } else if value.get("strategy").is_some() {
                "migrate"
            } else if value.get("approve_live").is_some() {
                "mode"
            } else if value.get("binding").is_some() {
                "remap"
            } else {
                require!(value["exchange"].is_boolean(), "unknown transition receipt");
                "exchange"
            };
            if let Some(pin) = value.get("backup_sha256") {
                require!(
                    pin.as_str().is_some_and(bay_core::valid_digest) && value["backup"].is_string(),
                    "invalid rollback archive reference"
                );
            }
            entries.insert(
                generation,
                Transition {
                    generation,
                    operation: action,
                    lock_sha256: digest.to_owned(),
                    backup: value["backup"].clone(),
                    backup_sha256: value["backup_sha256"].clone(),
                },
            );
            if wanted == Some(generation) {
                detail = Some(value);
            }
        }
    }
    Ok((entries.into_values().rev().collect(), detail))
}

pub(crate) fn overview(ws: &Path, cfg: &Config) -> Result<String> {
    use std::fmt::Write;
    let (entries, _) = transition_index(ws, cfg, None)?;
    let id = cfg.id;
    let mut out = format!("{id}\nGeneration {} · newest first\n", cfg.generation);
    if entries.is_empty() {
        out.push_str("No recorded transitions.");
    } else {
        writeln!(out, "A recorded pin does not prove the backup is available.\nPrivate details: bay migrate receipts GENERATION --id {id}").unwrap();
        for entry in entries {
            let pin = if entry.backup_sha256.is_string() {
                "archive pin recorded"
            } else {
                "no archive pin"
            };
            writeln!(out, "{} · {} · {pin}", entry.generation, entry.operation).unwrap();
        }
    }
    Ok(out)
}

pub(crate) fn run(root: &Path, ws: &Path, cfg: &Config, args: &[String]) -> Result<()> {
    if args.get(1).is_some_and(|verb| verb == "receipts") {
        return receipts(ws, cfg, &args[2..]);
    }
    let opt = Options::try_parse_from(args)?;
    require!(
        cfg.workspace.original().is_none(),
        "migration needs a stopped Draft; never copy an original implicitly"
    );
    require!(
        opt.key.is_absolute()
            && opt.out.is_absolute()
            && matches!(opt.out.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
        "use absolute --key and a new absolute --out path for the cold backup"
    );
    require!(
        !ws.join("updating").try_exists()?,
        "finish the profile update before migration"
    );
    let _policy = bay_broker::require_ungranted(ws)?;
    let prior = store::read(&ws.join("bay.toml"))?;
    require!(
        config::digest_source(&prior) == cfg.digest,
        "review pending edits before switching barriers"
    );
    let mut prefs: toml::Table = toml::from_str(&prior)?;
    require!(
        !prefs.contains_key("peers"),
        "remove peer channels and approve the change before migration"
    );
    let manual = cfg.entry.kind == "none" && opt.barrier != "fullvm";
    require!(
        cfg.entry.argv.is_empty() && (cfg.entry.kind == "shell" || manual),
        "select the default shell before switching toolchains; Full VM requires the default shell at project root"
    );
    let cwd = cfg.entry.path()?;
    bay_sandbox::check_draft_cwd(ws, &cwd)?;
    let resume = if opt.barrier == "microvm" && (manual || cwd != "/work/repo") {
        bay_entry::guest_resume_directory(ws, &cfg.entry.kind, &cwd)?
    } else {
        None
    };
    if let Some(saved) = &resume {
        bay_sandbox::check_draft_cwd(ws, saved).map_err(|_| {
            Error::Refused("saved guest directory unavailable; restore it or review a different entry directory before migration".into())
        })?;
    }
    bay_profiles::verify_pins(ws, &cfg.pins)?;
    bay_history::verify_all(ws)?;
    let mut updated = cfg.clone();
    updated.barrier = target(root, &opt)?;
    require!(
        updated.barrier.kind != cfg.barrier.kind || updated.barrier.image != cfg.barrier.image,
        "already using this barrier and image"
    );
    updated.generation += 1;
    updated.record_offline_transition(true);
    updated.workspace.exchange = false;
    let mut barrier = updated.barrier.clone();
    barrier.inventory = None;
    prefs.insert("barrier".into(), toml::Value::try_from(&barrier)?);
    prefs.insert("network".into(), toml::Value::try_from(&updated.network)?);
    prefs.insert(
        "workspace".into(),
        toml::Value::try_from(&updated.workspace)?,
    );
    let next = toml::to_string_pretty(&prefs)?;
    updated.digest = config::digest_source(&next);
    updated.validate()?;
    let old_lock = store::read(&ws.join("bay.lock"))?;
    let lock = toml::to_string_pretty(&updated)?;
    let (tree, mut startup) = crate::portable::migration_manifest(ws, cfg, &updated.barrier.kind)?;
    if let Some(review) = &mut startup {
        // Different images of one provider may run different autoloaders.
        // Never carry startup consent across two such previews.
        let id = config::digest(&(
            "migration.startup.v1",
            &review["review_id"],
            &updated.barrier,
        ))?;
        review["review_id"] = id.into();
    }
    let binding = backup_binding(root, cfg, &opt.key, &opt.out)?;
    let receipt = serde_json::json!({
        "backup_binding":binding,
        "workspace":cfg.id,"generation":updated.generation,"source":cfg.barrier,
        "target":updated.barrier,"network":"off","exchange":false,"mode":"copy",
        "entry":updated.entry,
        "guest_resume_directory":resume,
        "open_command":{"before":cfg.entry.projected_command(&cfg.barrier)?,
                        "after":updated.entry.projected_command(&updated.barrier)?},
        "previous_access":{"network":cfg.network.mode,"exchange":cfg.workspace.exchange},
        "backup":opt.out,"key_path":opt.key,"state":tree,"startup_review":startup,
        "strategy":if updated.barrier.private_kernel() {"private-volume-import"} else if cfg.barrier.private_kernel() {"verified-cold-volume"} else {"local-remap"},
        "preserved":["/work/repo","/home/dev","history","profiles","binding"],
        "changes":"Process uses host tools. Container and gVisor use a pinned read-only /usr. Leaving gVisor removes its userspace kernel. Only microVM and Full VM supply separate guest kernels. Host exchange is revoked; processes and account grants do not cross.",
        "vm":if updated.barrier.private_kernel(){Some("Offline shell, 1 CPU, 768 MiB RAM, 2 GiB disk. Only project and private home return on Stop. Requires cold capture space; no automatic terminal transfer.")}else{None}
    });
    let plan = actions::review_id(cfg, "migrate", (&receipt, &old_lock, &lock))?;
    let Some(confirm) = opt.confirm else {
        return actions::output(&serde_json::json!({"plan_id":plan,"transition":receipt}));
    };
    require!(plan == confirm, "migration review expired");
    require!(
        opt.approve_startup.as_deref() == startup.as_ref().and_then(|v| v["review_id"].as_str()),
        "startup files held at source; inspect the private trees and supply --approve-startup REVIEW_ID"
    );
    if updated.barrier.private_kernel() {
        crate::machine::qualify(root, ws, cfg, &updated.barrier)?;
    } else {
        let usr = image::runtime(ws, &updated)?;
        crate::runtime::preflight(&updated, usr.as_deref())?;
    }
    // The automatic checkpoint may expire older points. Back up exactly
    // what the operator reviewed before changing retention or the runtime.
    require!(
        binding == backup_binding(root, cfg, &opt.key, &opt.out)?,
        "backup review expired"
    );
    let mut backup = bay_transfer::export(ws, &opt.key, &opt.out)?;
    let mut receipt = receipt;
    receipt["backup_sha256"] = backup.authenticate(&opt.key, &opt.out, cfg.id)?.into();
    require!(
        binding == backup_binding(root, cfg, &opt.key, &opt.out)?
            && tree == crate::portable::manifest(ws, cfg)?
            && store::read(&ws.join("bay.toml"))? == prior
            && store::read(&ws.join("bay.lock"))? == old_lock,
        "workspace changed during migration backup"
    );
    let intent = Intent {
        switch: None,
        before: config::digest_source(&old_lock),
        after: config::digest_source(&lock),
        prior,
        next,
        receipt,
    };
    let bytes = serde_json::to_vec(&intent)?;
    require!(bytes.len() <= 1 << 20, "migration journal exceeds 1 MiB");
    if cfg.checkpoints.before("migrate") {
        crate::sealed::automatic::save(ws, cfg, "migrate", None, Some(&plan))?;
    }
    backup.check_path(&opt.out)?;
    require!(
        binding == backup_binding(root, cfg, &opt.key, &opt.out)?,
        "backup review expired"
    );
    commit(ws, &lock, &bytes, &intent.receipt)
}

fn commit(ws: &Path, lock: &str, intent: &[u8], receipt: &serde_json::Value) -> Result<()> {
    publish(ws, lock, intent)?;
    actions::output(receipt)
}

fn publish(ws: &Path, lock: &str, intent: &[u8]) -> Result<()> {
    store::put(&ws.join("migrating"), intent)?;
    store::put(&ws.join("bay.lock"), lock.as_bytes())?;
    recover(ws)
}

pub(crate) fn rename(root: &Path, ws: &Path, mut cfg: Config, name: &str) -> Result<()> {
    let _guard = store::lock(root)?;
    require!(
        !ws.join("updating").try_exists()?,
        "finish the interrupted settings review before renaming"
    );
    let previous = std::mem::replace(&mut cfg.name, name.into());
    cfg.validate()?;
    crate::workspace::unique(root, name, Some(cfg.id))?;
    let prior = store::read(&ws.join("bay.toml"))?;
    require!(
        config::digest_source(&prior) == cfg.digest,
        "review pending workspace edits before renaming"
    );
    if previous == name {
        return Ok(());
    }
    let mut prefs: toml::Table = toml::from_str(&prior)?;
    prefs.insert("name".into(), name.into());
    let next = toml::to_string_pretty(&prefs)?;
    cfg.digest = config::digest_source(&next);
    cfg.generation += 1;
    let lock = toml::to_string_pretty(&cfg)?;
    let intent = Intent {
        switch: None,
        before: config::digest_source(&store::read(&ws.join("bay.lock"))?),
        after: config::digest_source(&lock),
        prior,
        next,
        receipt: serde_json::json!({
            "workspace":cfg.id, "generation":cfg.generation, "previous_name":previous, "name":name,
        }),
    };
    let bytes = serde_json::to_vec(&intent)?;
    require!(
        bytes.len() <= 1 << 20 && lock.len() <= 1 << 20,
        "rename exceeds the recoverable transition size"
    );
    publish(ws, &lock, &bytes)
}

pub(crate) fn exchange(ws: &Path, cfg: &Config, args: &[String]) -> Result<()> {
    let Some((verb, options)) = args.split_first() else {
        return Err(Error::Refused(
            "exchange enable|disable [-n | --confirm PLAN]".into(),
        ));
    };
    let enable = match verb.as_str() {
        "enable" => true,
        "disable" => false,
        _ => return Err(Error::Refused("expected enable or disable".into())),
    };
    require!(
        cfg.workspace.mode == "copy"
            && cfg.workspace.exchange != enable
            && !cfg.barrier.private_kernel()
            && !ws.join("updating").try_exists()?,
        "requires a stopped host Draft and a change of exchange setting"
    );
    let host = cfg
        .workspace
        .source
        .as_deref()
        .ok_or_else(|| Error::Refused("no original exchange enrollment".into()))?;
    let pair = if enable {
        Some(bay_reconcile::check_pair(ws, host)?)
    } else {
        bay_reconcile::ensure_ready(ws)?;
        None
    };
    let receipt = serde_json::json!({"workspace":cfg.id,"generation":cfg.generation+1,"host":host,"exchange":enable,"base_generation":pair,"effect":"Host-side Apply and Absorb require separate review. The sandbox never mounts this folder."});
    let mut workspace = cfg.workspace.clone();
    workspace.exchange = enable;
    change_workspace(ws, cfg, workspace, "exchange", receipt, options)
}

pub(crate) fn change_workspace(
    ws: &Path,
    cfg: &Config,
    workspace: config::Workspace,
    verb: &str,
    receipt: serde_json::Value,
    options: &[String],
) -> Result<()> {
    let prior = store::read(&ws.join("bay.toml"))?;
    require!(
        config::digest_source(&prior) == cfg.digest,
        "review pending edits before changing workspace settings"
    );
    let mut prefs: toml::Table = toml::from_str(&prior)?;
    let mut updated = cfg.clone();
    updated.workspace = workspace;
    updated.generation += 1;
    prefs.insert(
        "workspace".into(),
        toml::Value::try_from(&updated.workspace)?,
    );
    let next = toml::to_string_pretty(&prefs)?;
    updated.digest = config::digest_source(&next);
    updated.validate()?;
    let old = store::read(&ws.join("bay.lock"))?;
    let lock = toml::to_string_pretty(&updated)?;
    let plan = actions::review_id(cfg, verb, (&receipt, &old, &lock))?;
    match options {
        [] => return actions::output(&serde_json::json!({"plan_id":plan,"transition":receipt})),
        [flag] if flag == "-n" || flag == "--dry-run" => {
            return actions::output(&serde_json::json!({"plan_id":plan,"transition":receipt}));
        }
        [flag, value] if flag == "--confirm" && value == &plan => (),
        _ => return Err(Error::Refused(format!("invalid or stale {verb} review"))),
    }
    let intent = Intent {
        switch: None,
        before: config::digest_source(&old),
        after: config::digest_source(&lock),
        prior,
        next,
        receipt,
    };
    let bytes = serde_json::to_vec(&intent)?;
    require!(bytes.len() <= 1 << 20, "transition record too large");
    commit(ws, &lock, &bytes, &intent.receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutover_recovers_each_publication_boundary_without_switching_back() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ws = dir.path();
        let journal = ws.join("migrating");
        let lock = ws.join("bay.lock");
        let prefs = ws.join("bay.toml");
        let log = ws.join("migrations");
        let intent = Intent {
            switch: None,
            before: config::digest_source("first"),
            after: config::digest_source("second"),
            prior: "process".into(),
            next: "fullvm".into(),
            receipt: serde_json::json!({"target":{"kind":"fullvm"},"generation":2}),
        };
        let receipt = log.join(&intent.after);
        let bytes = serde_json::to_vec(&intent)?;
        store::put(&lock, b"first")?;
        store::put(&prefs, intent.prior.as_bytes())?;

        // An unavailable receipt store fails after the authoritative rename.
        // It must not roll a committed generation back to the old provider.
        store::put(&log, b"occupied")?;
        assert!(commit(ws, "second", &bytes, &intent.receipt).is_err());
        assert_eq!(store::read(&lock)?, "second");
        assert_eq!(store::read(&prefs)?, "process");
        assert_eq!(fs::read(&journal)?, bytes);
        fs::remove_file(&log)?;
        recover(ws)?;
        let expected = serde_json::to_vec(&intent.receipt)?;
        assert_eq!(fs::read(&receipt)?, expected);
        assert_eq!(store::read(&prefs)?, "fullvm");

        // Crash after receipt, then after preferences but before journal removal.
        for text in [&intent.prior, &intent.next] {
            store::put(&journal, &bytes)?;
            store::put(&prefs, text.as_bytes())?;
            recover(ws)?;
            recover(ws)?;
            assert_eq!(fs::read_dir(&log)?.count(), 1);
            assert_eq!(fs::read(&receipt)?, expected);
            assert_eq!(store::read(&lock)?, "second");
            assert_eq!(store::read(&prefs)?, "fullvm");
            assert!(!journal.exists());
        }

        // Neither side of a stale transition may override a newer owner.
        store::put(&lock, b"third")?;
        store::put(&journal, &bytes)?;
        assert!(recover(ws).is_err());
        assert_eq!(store::read(&lock)?, "third");
        assert_eq!(fs::read(&journal)?, bytes);
        assert_eq!(fs::read(&receipt)?, expected);
        Ok(())
    }

    #[test]
    fn interrupted_switch_uses_durable_lock_not_candidate() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ws = dir.path();
        let journal = ws.join("migrating");
        let lock = ws.join("bay.lock");
        let prefs = ws.join("bay.toml");
        let switch = Intent {
            switch: None,
            before: config::digest_source("old"),
            after: config::digest_source("new"),
            prior: "process".into(),
            next: "container".into(),
            receipt: serde_json::json!({"generation":2}),
        };
        let bytes = serde_json::to_vec(&switch)?;
        let receipt = ws.join("migrations").join(&switch.after);
        store::put(&journal, &bytes)?;
        store::put(&prefs, b"container")?;
        store::put(&lock, b"old")?;
        recover(ws)?;
        assert_eq!(store::read(&prefs)?, "process");
        assert!(!receipt.exists() && !journal.exists());

        store::put(&journal, &bytes)?;
        store::put(&lock, b"new")?;
        recover(ws)?;
        assert_eq!(store::read(&prefs)?, "container");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&store::read(&receipt)?)?,
            switch.receipt
        );
        assert!(!journal.exists());

        store::put(&journal, &bytes)?;
        store::put(&prefs, b"operator edit")?;
        assert!(recover(ws).is_err());
        assert_eq!(store::read(&prefs)?, "operator edit");
        assert!(journal.exists());
        Ok(())
    }
}
