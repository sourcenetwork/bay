use super::{Manifest, Opened, custody};
use crate::{Result, actions, config, recipe, store, workspace};
use serde_json::json;
use std::{fs::File, os::unix::fs::MetadataExt, path::Path};
use uuid::Uuid;

impl Manifest {
    fn request(&self, id: Uuid, name: &str) -> Result<toml::Table> {
        let mut prefs = toml::toml! {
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
            [updates]
            approval="individual"
        };
        prefs.insert("id".into(), id.to_string().into());
        prefs.insert("name".into(), name.into());
        let mut barrier = self.recipe.barrier.clone();
        barrier.inventory = None;
        prefs.insert("barrier".into(), toml::Value::try_from(barrier)?);
        prefs.insert(
            "checkpoints".into(),
            toml::Value::try_from(self.checkpoints.effective())?,
        );
        let mut lifecycle = self.lifecycle.clone();
        lifecycle.empty_grace_seconds = Some(lifecycle.grace());
        lifecycle
            .empty_preset
            .get_or_insert_with(|| "standalone".into());
        prefs.insert("lifecycle".into(), toml::Value::try_from(lifecycle)?);
        Ok(prefs)
    }

    fn artifacts(&self, dir: Option<&Path>) -> Result<Vec<File>> {
        let tools = &self.recipe.tools;
        let Some(dir) = dir else {
            require!(
                tools.is_empty(),
                "provide --artifacts DIR containing each approved executable by SHA-256"
            );
            return Ok(Vec::new());
        };
        require!(!tools.is_empty(), "kit does not request host executables");
        store::private(dir)?;
        tools
            .values()
            .map(|pin| {
                let (input, digest) = recipe::inspect(&dir.join(pin))?;
                require!(
                    *pin == digest,
                    "kit executable does not match the approved digest"
                );
                Ok(input)
            })
            .collect()
    }
}

pub(super) fn install(
    root: &Path,
    name: &str,
    opened: Opened<'_>,
    artifacts: Option<&Path>,
    approval: Option<&str>,
) -> Result<()> {
    let manifest = &opened.kit.inventory;
    let id = workspace::enrollment_id(approval)?;
    let base = root.join("workspaces");
    store::private(&base)?;
    let storage = File::open(&base)?;
    let destination = storage.metadata()?;
    let capacity = bay_history::capacity(&base)?;
    capacity.check_write(1)?;
    // Resolve every section explicitly, without requiring a catalog write at
    // preview. After installation require exactly the same resolved behavior.
    let mut prefs = manifest.request(id, name)?;
    let expected = config::resolve(root, &toml::to_string(&prefs)?, 1)?;
    require!(
        expected.barrier == manifest.recipe.barrier,
        "restore the exact approved image before recreating this Bay"
    );
    workspace::unique(root, name, None)?;
    let marker = root.join("registrations").join(id.to_string());
    require!(
        !marker.try_exists()? && !base.join(id.to_string()).try_exists()? && id != manifest.source,
        "kit restore identity already used"
    );
    let inputs = manifest.artifacts(artifacts)?;
    prefs.insert("profiles".into(), toml::Value::try_from(&manifest.pins)?);
    let text = toml::to_string_pretty(&prefs)?;
    let review = json!({"kit":opened.review,"new_id":id,"name":name,"storage_low":capacity.low(),"artifacts":artifacts,"changes":"Install exact approved profile revisions and tool pins. No channel changes. Startup files can execute on first open."});
    let plan = format!(
        "{id}:{}",
        config::digest(&(
            "kit-restore-v1",
            &expected,
            &review,
            &text,
            destination.dev(),
            destination.ino()
        ))?
    );
    let Some(approval) = approval else {
        return actions::output(&json!({"plan_id":plan,"review":review}));
    };
    require!(approval == plan, "kit restore review expired");
    let scratch = crate::fork::Scratch(tempfile::Builder::new().prefix(".kit-").tempdir_in(root)?);
    let ws = scratch.path().join(id.to_string());
    store::dir(&ws)?;
    store::dir(&ws.join("project"))?;
    store::dir(&ws.join("home"))?;
    opened.kit.snapshots.install(root, &ws, &manifest.pins)?;
    let cfg = config::resolve(root, &text, 1)?;
    require!(
        cfg.pins == manifest.pins
            && cfg.barrier == expected.barrier
            && cfg.entry == expected.entry
            && cfg.network == expected.network
            && cfg.lifecycle == expected.lifecycle
            && cfg.checkpoints == expected.checkpoints
            && cfg.updates == expected.updates
            && cfg.defaults_sha256 == expected.defaults_sha256
            && cfg.owner == expected.owner,
        "restored settings differ from review"
    );
    store::put(&ws.join("bay.toml"), text.as_bytes())?;
    store::put(
        &ws.join("bay.lock"),
        toml::to_string_pretty(&cfg)?.as_bytes(),
    )?;
    bay_profiles::verify_pins(&ws, &cfg.pins)?;
    if !inputs.is_empty() {
        let objects = root.join("tool-store");
        let tools = ws.join("tools");
        store::dir(&objects)?;
        store::dir(&tools)?;
        for ((name, pin), input) in manifest.recipe.tools.iter().zip(inputs) {
            bay_sandbox::tools::stage(&objects, &tools, name, input, pin)?;
        }
        File::open(tools)?.sync_all()?;
    }
    let inert = ws.join("kit-records");
    store::dir(&inert)?;
    store::put(
        &inert.join("inventory.json"),
        &serde_json::to_vec(&opened.review)?,
    )?;
    store::put(&inert.join("policy.json"), opened.policy)?;
    custody::members(&manifest.sealed, opened.sealed, Some(&inert))?;
    bay_history::save(&ws, "origin", None, cfg.checkpoints.limit())?;
    bay_history::verify_protected(&ws)?;
    if let Some(bytes) = manifest.max_storage {
        let budget = bay_history::review_budget(&ws, Some(bytes))?;
        bay_history::set_budget(&ws, &budget)?;
    }
    File::open(&ws)?.sync_all()?;
    store::private(&base)?;
    let current = base.metadata()?;
    require!(
        (current.dev(), current.ino()) == (destination.dev(), destination.ino()),
        "workspace storage changed during recovery"
    );
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        &ws,
        &storage,
        id.to_string(),
        rustix::fs::RenameFlags::NOREPLACE,
    )?;
    storage.sync_all()?;
    store::remember(root, id)?;
    println!("{id}");
    Ok(())
}
