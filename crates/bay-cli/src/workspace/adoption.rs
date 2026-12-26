//! The home ledger commits before bay.lock. Never resolve a newer channel
//! head to finish a previously approved transaction.
use crate::{
    Error, Result, actions,
    config::{self, Config},
    store,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io,
    path::Path,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    prior: String,
    reviewed: String,
    prior_ledger: bool,
    target: String,
    lock: String,
}

fn finish(ws: &Path) -> Result<()> {
    fs::remove_file(ws.join("updating"))?;
    File::open(ws)?.sync_all()?;
    Ok(())
}

pub(super) fn commit(root: &Path, ws: &Path, cfg: &Config, next: &Config, id: &str) -> Result<()> {
    let lock = toml::to_string_pretty(next)?;
    let intent = Intent {
        prior: config::digest(cfg)?,
        reviewed: id.to_owned(),
        // Even an empty selection can carry a ledger of deleted seeds.
        prior_ledger: ws.join("profiles.lock").try_exists()?,
        target: config::digest_source(&lock),
        lock,
    };
    let bytes = serde_json::to_vec(&intent)?;
    require!(
        bytes.len() <= 1 << 20,
        "settings transaction exceeds recovery limit"
    );
    bay_profiles::adopt(root, ws, &next.pins, || {
        store::put(&ws.join("updating"), &bytes).map_err(io::Error::other)
    })?;
    store::put(&ws.join("bay.lock"), intent.lock.as_bytes())?;
    finish(ws)
}

fn target(
    root: &Path,
    ws: &Path,
    cfg: &Config,
    raw: &str,
    home: &bay_profiles::Recovery,
) -> Result<Option<Config>> {
    if bay_core::valid_digest(raw) {
        // Older releases stored just the review hash. When the old pins
        // are still active we can safely settle without reconstructing it.
        if home.pins == cfg.pins {
            return Ok(None);
        }
        require!(
            home.ledger_present,
            "missing profile ledger; cannot verify committed removal"
        );
        let mut next = super::proposal(root, ws, cfg)?;
        // Bare markers predate defaults fingerprints. Authenticate and publish
        // only the fields that the old controller actually reviewed.
        next.defaults_sha256 = None;
        require!(
            super::settings_review(ws, cfg, &next, false)? == raw && home.pins == next.pins,
            "restore the exact previously reviewed settings and pins before recovering this legacy update"
        );
        return Ok(Some(next));
    }
    let intent: Intent = serde_json::from_str(raw)
        .map_err(|_| Error::Refused("invalid settings transaction".into()))?;
    require!(
        bay_core::valid_digest(&intent.reviewed)
            && config::digest_source(&intent.lock) == intent.target,
        "damaged settings transaction"
    );
    let next: Config = toml::from_str(&intent.lock)
        .map_err(|_| Error::Refused("invalid reviewed settings".into()))?;
    next.validate()?;
    require!(
        !intent.prior_ledger || home.ledger_present,
        "missing previously installed profile ledger"
    );
    if &next == cfg {
        require!(
            home.pins == cfg.pins,
            "committed settings disagree with the home ledger"
        );
        return Ok(None);
    }
    require!(
        config::digest(cfg)? == intent.prior
            && cfg.generation.checked_add(1) == Some(next.generation)
            && cfg.id == next.id
            && cfg.name == next.name
            && cfg.owner == next.owner
            && cfg.barrier == next.barrier
            && cfg.workspace == next.workspace,
        "settings transaction belongs to a different workspace or generation"
    );
    if home.pins == cfg.pins {
        return Ok(None);
    }
    require!(
        home.ledger_present && home.pins == next.pins,
        "missing home ledger or unrecognized profile selection"
    );
    Ok(Some(next))
}

pub(crate) fn recover(root: &Path, ws: &Path, cfg: &Config, options: &[String]) -> Result<()> {
    let marker = ws.join("updating");
    require!(marker.try_exists()?, "no interrupted configuration update");
    let raw = store::read(&marker)?;
    let home = bay_profiles::recover_home(ws, None)?;
    let next = target(root, ws, cfg, &raw, &home)?;
    let selected = next.as_ref().unwrap_or(cfg);
    let limit = selected.checkpoints.limit();
    let impact = if limit.unwrap_or(usize::MAX) < cfg.checkpoints.limit().unwrap_or(usize::MAX) {
        Some(bay_history::next_save(ws, limit)?)
    } else {
        None
    };
    let plan = actions::review_id(
        cfg,
        "config-recovery-v1",
        (
            config::digest_source(&raw),
            &home,
            config::digest(selected)?,
            &impact,
        ),
    )?;
    let review = serde_json::json!({
        "workspace":cfg.id,"generation":cfg.generation,"result_generation":selected.generation,
        "effect":if next.is_some() {"finish approved settings for the committed profile files"} else {"keep current settings and settle any unfinished home writes"},
        "profile_count":home.pins.len(),"launch":false,
        "lower_retention_next_save":impact,
    });
    match options {
        [] => return actions::output(&serde_json::json!({"plan_id":plan,"recovery":review})),
        [flag] if flag == "-n" || flag == "--dry-run" => {
            return actions::output(&serde_json::json!({"plan_id":plan,"recovery":review}));
        }
        [flag, id] if flag == "--confirm" && id == &plan => (),
        _ => {
            return Err(Error::Refused(
                "invalid or stale recovery review; run bay config recover -n".into(),
            ));
        }
    }
    bay_profiles::recover_home(ws, Some(&home))?;
    bay_profiles::verify_pins(ws, &selected.pins)?;
    require!(
        store::read(&marker)? == raw && config::load(root, ws)? == *cfg,
        "settings changed during recovery"
    );
    if let Some(next) = next {
        store::put(
            &ws.join("bay.lock"),
            toml::to_string_pretty(&next)?.as_bytes(),
        )?;
    }
    finish(ws)?;
    actions::output(&review)
}
