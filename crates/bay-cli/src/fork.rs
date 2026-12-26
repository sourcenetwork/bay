//! Recovery never claims the source owner, binding, startup command or grants.
use crate::{Error, Result, actions, config, store, workspace};
use clap::Parser;
use serde_json::json;
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// A recovered tree can contain non-writable directories. TempDir alone
/// silently leaves those behind on cancelled previews and failed installs.
pub(crate) struct Scratch(pub tempfile::TempDir);

impl Scratch {
    pub(crate) fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.0.disable_cleanup(true);
        if let Err(error) = store::discard(self.path()) {
            eprintln!(
                "Recovery scratch cleanup failed at {:?}: {error}",
                self.path()
            );
        }
    }
}

#[derive(Parser)]
#[command(name = "bay fork")]
struct Args {
    name: String,
    #[arg(long)]
    key: PathBuf,
    #[arg(long)]
    sha256: Option<String>,
    /// Required for group kits, even if the kit contains only one workspace.
    #[arg(long, value_name = "UUID")]
    member: Option<Uuid>,
    /// Recover files without verifying local image availability. Never change the barrier.
    #[arg(long)]
    defer_images: bool,
    archive: PathBuf,
    #[arg(long)]
    budget: Option<String>,
    #[arg(short = 'n', long, conflicts_with = "confirm")]
    dry_run: bool,
    #[arg(long)]
    confirm: Option<String>,
}

// The restored workspace can be renamed or purged. Keep the publication
// generation in the destination registry, not inside the new workspace.
fn publication(path: &Path) -> Result<Option<Uuid>> {
    match store::read(path) {
        Ok(value) => Uuid::try_parse(&value)
            .map(Some)
            .map_err(|_| Error::Refused("invalid fork review marker".into())),
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn run(root: &Path, args: &[String]) -> Result<()> {
    let opts = Args::try_parse_from(args)?;
    if let Some(expected) = &opts.sha256 {
        require!(
            bay_core::valid_digest(expected),
            "expected a lowercase SHA-256 digest"
        );
    }
    let base = root.join("workspaces");
    store::private(&base)?;
    let storage = File::open(&base)?;
    let destination = storage.metadata()?;
    let override_limit = opts
        .budget
        .as_deref()
        .map(actions::budget_limit)
        .transpose()?;
    let marker = root.join(format!("fork-review-{}", config::digest(&opts.name)?));
    let generation = publication(&marker)?;
    workspace::unique(root, &opts.name, None)?;
    let (scratch, inventory, archive_sha256) =
        bay_transfer::import_fork(root, &opts.key, &opts.archive, opts.member)?;
    let scratch = Scratch(scratch);
    require!(
        opts.sha256
            .as_ref()
            .is_none_or(|expected| expected == &archive_sha256),
        "archive SHA-256 differs from the supplied receipt"
    );
    let [source] = inventory.projects.as_slice() else {
        return Err(Error::Refused(
            "fork needs a single workspace backup".into(),
        ));
    };
    // History checks its workspace directory's UUID against the saved index.
    let old = scratch.path().join(source);
    let prepared = prepare(root, &old, source, Some(&opts.name), opts.defer_images)?;
    let cfg = &prepared.cfg;
    let source_limit = prepared.source_limit;
    let limit = override_limit.unwrap_or(source_limit);
    let mut receipt = json!({
        "source":source,"source_points":prepared.points,"name":cfg.name,"owner":cfg.owner,
        "archive_sha256":archive_sha256,
        "barrier":cfg.barrier,"checkpoint_policy":cfg.checkpoints.effective(),"lifecycle":cfg.lifecycle,
        "source_max_storage":source_limit,"max_storage":limit,
        "destination":[destination.dev(),destination.ino()],
        "project":bay_history::fingerprint(&old.join("project"))?,
        "home":bay_history::fingerprint(&old.join("home"))?,
        "history":bay_history::fingerprint(&old.join("history"))?,
        "mode":"Draft Mode — Copy Workspace","entry":"shell","network":"off",
        "authority":"New UUID and Beginning. No host binding, grants, peer approvals or automatic agent. Review restored startup files before opening."
    });
    if let Some(revision) = &cfg.defaults_sha256 {
        receipt["defaults_sha256"] = json!(revision);
    }
    if opts.defer_images {
        receipt["defer_images"] = true.into();
        receipt["image_verification_deferred"] = cfg.barrier.image.is_some().into();
    }
    let plan = if let Some(group) = inventory.group {
        receipt["group"] = json!({"id":group.id,"revision":group.revision});
        receipt["writer_transfer"] = false.into();
        let key = opts.key.symlink_metadata()?;
        config::digest(&(
            &receipt,
            &opts.key,
            key.dev(),
            key.ino(),
            key.ctime(),
            key.ctime_nsec(),
        ))?
    } else {
        config::digest(&receipt)?
    };
    let plan = config::digest(&("fork-publication-v1", plan, generation))?;
    // Archive verification runs outside the lock. A competing fork may
    // already have published and been renamed while we were decrypting.
    let _guard = store::lock(root)?;
    workspace::unique(root, &opts.name, None)?;
    require!(publication(&marker)? == generation, "fork review expired");
    let Some(approval) = opts.confirm else {
        drop(_guard);
        return actions::output(&json!({"plan_id":plan,"fork":receipt}));
    };
    require!(approval == plan, "fork review expired");
    let new = Uuid::new_v4();
    let stage = scratch.path().join(new.to_string());
    prepared.install(&old, &stage, new, &receipt, limit)?;
    store::private(&base)?;
    let current = base.metadata()?;
    require!(
        current.dev() == destination.dev() && current.ino() == destination.ino(),
        "workspace storage changed during recovery; review again"
    );
    // A failed or interrupted publication must require another review too.
    store::put(&marker, new.to_string().as_bytes())?;
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        &stage,
        &storage,
        new.to_string(),
        rustix::fs::RenameFlags::NOREPLACE,
    )?;
    storage.sync_all()?;
    store::remember(root, new)?;
    println!("{new}");
    Ok(())
}

pub(crate) struct Prepared {
    pub cfg: config::Config,
    pub source_limit: Option<u64>,
    pub points: usize,
    request: toml::Table,
}

pub(crate) fn prepare(
    root: &Path,
    old: &Path,
    source: &str,
    name: Option<&str>,
    defer_images: bool,
) -> Result<Prepared> {
    // A portable lock intentionally excludes the owner and host authority.
    #[derive(serde::Deserialize)]
    struct Portable {
        id: Uuid,
        name: String,
        barrier: config::Barrier,
        lifecycle: config::Lifecycle,
        checkpoints: config::Checkpoints,
    }
    let prefs: Portable = toml::from_str(&store::read(&old.join("bay.lock"))?)?;
    require!(prefs.id.to_string() == source, "source identity changed");
    let points = bay_history::verify_all(old)?;
    let mut barrier = prefs.barrier.clone();
    barrier.inventory = None;
    let request = toml::toml! {
        schema=1
        profiles=[]
        [workspace]
        mode="copy"
        seed="empty"
        [entry]
        kind="shell"
        [network]
        mode="off"
        required=[]
    };
    let mut request = request;
    request.insert("id".into(), source.into());
    request.insert("name".into(), name.unwrap_or(&prefs.name).into());
    request.insert("barrier".into(), toml::Value::try_from(barrier)?);
    // Old locks omit preset-derived triggers and true allow_pinning. Seal
    // their effective values, not unrelated defaults from the new host.
    let mut triggers = prefs.checkpoints.effective();
    // Preserve an explicit event list for normal validation, including any
    // unsupported event from a newer version of Bay.
    if let Some(events) = prefs.checkpoints.before_write {
        triggers["before_write"] = json!(events);
    }
    request.insert("checkpoints".into(), toml::Value::try_from(triggers)?);
    let mut lifecycle = prefs.lifecycle;
    lifecycle.empty_grace_seconds = Some(lifecycle.grace());
    lifecycle
        .empty_preset
        .get_or_insert_with(|| "standalone".into());
    request.insert("lifecycle".into(), toml::Value::try_from(lifecycle)?);
    let source_limit = bay_history::retention(old)?.max_storage;
    let text = toml::to_string(&request)?;
    let cfg = if defer_images {
        config::offline_lock(root, &text, &prefs.barrier)?
    } else {
        config::resolve(root, &text, 1)?
    };
    require!(
        cfg.barrier == prefs.barrier,
        "reinstall the exact approved image before forking"
    );
    Ok(Prepared {
        cfg,
        source_limit,
        points,
        request,
    })
}

impl Prepared {
    pub fn install(
        self,
        old: &Path,
        stage: &Path,
        new: Uuid,
        receipt: &serde_json::Value,
        limit: Option<u64>,
    ) -> Result<()> {
        let Self {
            mut request,
            mut cfg,
            ..
        } = self;
        let source = cfg.id.to_string();
        store::dir(stage)?;
        for name in ["project", "home"] {
            fs::rename(old.join(name), stage.join(name))?;
        }
        let ancestor = stage.join("ancestry");
        store::dir(&ancestor)?;
        fs::rename(old, ancestor.join(source))?;
        File::open(&ancestor)?.sync_all()?;
        request.insert("id".into(), new.to_string().into());
        let text = toml::to_string_pretty(&request)?;
        cfg.id = new;
        cfg.digest = config::digest_source(&text);
        cfg.validate()?;
        store::put(&stage.join("bay.toml"), text.as_bytes())?;
        store::put(
            &stage.join("bay.lock"),
            toml::to_string_pretty(&cfg)?.as_bytes(),
        )?;
        store::put(&stage.join("fork.json"), &serde_json::to_vec(receipt)?)?;
        bay_history::save(stage, "origin", None, cfg.checkpoints.limit())?;
        bay_history::verify_protected(stage)?;
        if let Some(bytes) = limit {
            let budget = bay_history::review_budget(stage, Some(bytes))?;
            bay_history::set_budget(stage, &budget)?;
        }
        Ok(())
    }
}

pub(crate) fn ancestor(ws: &Path) -> Result<PathBuf> {
    let receipt: serde_json::Value = serde_json::from_str(&store::read(&ws.join("fork.json"))?)?;
    let source = receipt["source"]
        .as_str()
        .ok_or_else(|| Error::Refused("invalid fork receipt".into()))?;
    require!(
        Uuid::try_parse(source).is_ok_and(|id| id.to_string() == source),
        "invalid ancestor UUID"
    );
    let ancestry = ws.join("ancestry");
    store::private(&ancestry)?;
    let old = ancestry.join(source);
    store::private(&old)?;
    Ok(old)
}

pub(crate) fn ancestry(ws: &Path, args: &[String]) -> Result<()> {
    let old = ancestor(ws)?;
    let source = old.file_name().unwrap().to_str().unwrap();
    match args {
        [] => actions::output(&json!({"source":source,"points":bay_history::list(&old)?})),
        [flag] if flag == "--verify" => {
            let count = bay_history::verify_all(&old)?;
            actions::output(&json!({"source":source,"verified_points":count}))
        }
        [flag] if flag == "--receipts" => actions::output(&bay_history::receipts(&old)?),
        [point, flag, path, options @ ..]
            if flag == "--out"
                && (options.is_empty() || options == ["--host"] || options == ["--receipt"]) =>
        {
            let dest = Path::new(path);
            let registry = ws.parent().unwrap().parent().unwrap();
            require!(
                !dest.canonicalize()?.starts_with(registry),
                "extract outside BAY_HOME"
            );
            if options == ["--receipt"] {
                bay_history::materialize_receipt(&old, point, dest)?;
            } else if options == ["--host"] {
                bay_history::materialize_host(&old, point, dest)?;
            } else {
                bay_history::materialize(&old, point, dest)?;
            }
            Ok(())
        }
        _ => Err(Error::Refused(
            "ancestry [--verify | --receipts | ID --out EMPTY_PRIVATE_DIR [--host | --receipt]]"
                .into(),
        )),
    }
}
