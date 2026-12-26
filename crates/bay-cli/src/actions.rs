use crate::{
    Error, Result,
    config::{self, Config},
    runtime,
    sealed::automatic,
    store, workspace,
};
use serde::Serialize;
use std::path::Path;

pub(crate) fn output<T>(value: &T) -> Result<()>
where
    T: Serialize,
{
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

pub(crate) fn review_id<T>(cfg: &Config, kind: &str, state: T) -> Result<String>
where
    T: Serialize,
{
    config::digest(&(cfg.id, cfg.generation, kind, state))
}

fn preview(args: &[String], hash: &str) -> Result<bool> {
    match args {
        [] => Ok(true),
        [flag] if flag == "--dry-run" || flag == "-n" => Ok(true),
        [flag, value] if flag == "--confirm" && value == hash => Ok(false),
        _ => Err(Error::Refused(
            "invalid or stale review; run --dry-run first".into(),
        )),
    }
}

fn selected_draft<'a>(root: &Path, cfg: &'a Config) -> bay_reconcile::SelectedDraft<'a> {
    let id = cfg.id.to_string();
    // Advisory only. An unavailable sibling must not block a UUID-addressed
    // review or change which bytes the operator can approve.
    let siblings = || -> Result<Vec<String>> {
        use crate::group::WriterRoot;
        fn writer(cfg: &Config) -> Result<WriterRoot<&Path>> {
            cfg.workspace
                .source
                .as_deref()
                .map(WriterRoot::new)
                .ok_or_else(|| Error::Refused("missing exchange source".into()))
        }
        let selected = writer(cfg)?;
        let mut names = Vec::new();
        for ws in store::workspaces(root)? {
            if ws.file_name().is_some_and(|key| key == id.as_str()) {
                continue;
            }
            let other = config::load(root, &ws)?;
            if other.workspace.exchange && selected.overlaps(&writer(&other)?) {
                names.push(other.name);
            }
        }
        names.sort_unstable();
        Ok(names)
    };
    bay_reconcile::SelectedDraft {
        name: &cfg.name,
        shared_source_with: siblings().ok(),
        id,
    }
}

pub(crate) fn shared_source_warning(root: &Path, cfg: &Config) -> Option<String> {
    selected_draft(root, cfg).shared_source_warning()
}

pub(crate) struct BeforeWrite<'a> {
    pub(crate) ws: &'a Path,
    pub(crate) cfg: &'a Config,
}
impl bay_reconcile::BeforeWrite for BeforeWrite<'_> {
    fn draft_id(&self) -> Option<String> {
        Some(self.cfg.id.to_string())
    }

    fn selected_draft(&self) -> Option<bay_reconcile::SelectedDraft<'_>> {
        let registry = self.ws.parent().unwrap().parent().unwrap();
        Some(selected_draft(registry, self.cfg))
    }

    fn checkpoint(&self, id: &str) -> bay_reconcile::Result<(tempfile::TempDir, String)> {
        use std::os::unix::fs::PermissionsExt;
        let registry = self.ws.parent().unwrap().parent().unwrap();
        let staging = tempfile::Builder::new()
            .prefix(".bay-transfer-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(registry)?;
        let digest =
            bay_history::materialize(self.ws, id, staging.path()).map_err(std::io::Error::other)?;
        Ok((staging, digest))
    }

    fn capture(&self, direction: &str, plan: &str) -> bay_reconcile::Result<()> {
        if self.cfg.checkpoints.before(direction) {
            automatic::save(
                self.ws,
                self.cfg,
                direction,
                None,
                Some(&format!("before:{plan}")),
            )
            .map_err(std::io::Error::other)?;
        }
        Ok(())
    }
}

pub(crate) struct RestoreReview {
    pub changes: bay_history::Preview,
    pub before_save: Option<bay_history::NextSave>,
    pub plan_id: String,
}

impl RestoreReview {
    fn new(
        ws: &Path,
        cfg: &Config,
        kind: &str,
        source: impl Serialize,
        changes: bay_history::Preview,
    ) -> Result<Self> {
        let before_save = (cfg.checkpoints.before("restore")
            && changes.before_sha256 != changes.after_sha256)
            .then(|| bay_history::next_save(ws, cfg.checkpoints.limit()))
            .transpose()?;
        let protected = bay_history::index_summary(ws)?.protected;
        let plan_id = review_id(cfg, kind, (source, &changes, &before_save, protected))?;
        Ok(Self {
            changes,
            before_save,
            plan_id,
        })
    }

    pub(crate) fn undo(ws: &Path, cfg: &Config, receipt: &bay_history::Receipt) -> Result<Self> {
        Self::new(
            ws,
            cfg,
            "undo-restore",
            receipt,
            bay_history::preview_undo(ws, &receipt.id)?,
        )
    }

    pub(crate) fn restore(ws: &Path, cfg: &Config, id: &str, path: Option<&str>) -> Result<Self> {
        match path {
            Some(scope) => Self::new(
                ws,
                cfg,
                "restore-path",
                (id, scope),
                bay_history::selected_restore(ws, id, scope, None)?,
            ),
            None => Self::new(ws, cfg, "restore", id, bay_history::preview(ws, id)?),
        }
    }
}

pub(crate) fn restore_capture(
    ws: &Path,
    cfg: &Config,
    review: &RestoreReview,
) -> automatic::Capture {
    if review.before_save.is_some() {
        automatic::capture(ws, cfg)
    } else {
        automatic::Capture::Files
    }
}

pub(crate) fn restore_policy<'a>(
    cfg: &Config,
    capture: &'a automatic::Capture,
) -> bay_history::BeforeRestore<'a> {
    if cfg.checkpoints.before("restore") {
        bay_history::BeforeRestore::SaveWithSession {
            retain: cfg.checkpoints.limit(),
            capture: capture.view(),
        }
    } else {
        bay_history::BeforeRestore::Skip
    }
}

fn restore_result(
    ws: &Path,
    cfg: &Config,
    plan: &bay_history::Preview,
    path: Option<&str>,
    undo: bool,
) -> Result<()> {
    let changed = plan.before_sha256 != plan.after_sha256;
    if !changed {
        println!("Already matches the checkpoint. No changes or new restore receipt.");
    } else if undo {
        println!("Undo complete.");
    } else {
        println!("Restore complete.");
    }
    match cfg.workspace.original() {
        Some(host) => {
            println!("Target: Live Mode — Original Workspace · {host:?}");
            if changed {
                println!("Reopen the replaced folder before continuing.");
            }
        }
        None => println!("Target: private Draft {:?}", cfg.name),
    }
    if let Some(path) = path {
        println!("Path: {path:?}");
    }
    if !changed {
        return Ok(());
    }

    // The stopped workspace lock is still held. Only a changed tree appends
    // a receipt, and receipts() returns the newest first, including for Undo.
    let receipts = bay_history::receipts(ws).map_err(|e| {
        Error::Refused(format!(
            "Files changed but the receipt could not be read: {e}. Check bay checkpoint receipts --id {}",
            cfg.id
        ))
    })?;
    let receipt = receipts.first().filter(|r| {
        r.history_id == plan.history_id
            && r.before_sha256 == plan.before_sha256
            && r.after_sha256 == plan.after_sha256
    }).ok_or_else(|| Error::Refused(format!(
        "Files changed but the latest receipt does not match. Check bay checkpoint receipts --id {}",
        cfg.id
    )))?;
    println!("Receipt: {}", receipt.id);
    println!(
        "Preview Undo: bay restore --undo {} -n --id {}",
        receipt.id, cfg.id
    );
    Ok(())
}

fn restore(ws: &Path, cfg: &Config, args: &[String]) -> Result<()> {
    let target = || match cfg.workspace.original() {
        Some(p) => format!(
            "Live Mode — Original Workspace · replace host directory {p:?}; stop external writers and reopen the folder afterwards"
        ),
        None => "private Draft".to_owned(),
    };
    let (id, options) = args
        .split_first()
        .ok_or_else(|| Error::Refused("restore CHECKPOINT [-n | --confirm PLAN]".into()))?;
    if id == "--undo" {
        let (receipt, options) = options
            .split_first()
            .ok_or_else(|| Error::Refused("restore --undo RECEIPT [-n | --confirm PLAN]".into()))?;
        let original = bay_history::receipts(ws)?
            .into_iter()
            .find(|r| r.id == *receipt)
            .ok_or_else(|| Error::Refused("missing receipt".into()))?;
        let review = RestoreReview::undo(ws, cfg, &original)?;
        if preview(options, &review.plan_id)? {
            return output(
                &serde_json::json!({"plan_id":review.plan_id,"undo":receipt,"source":original.source,"target":target(),"before":original.after_sha256,"after":original.before_sha256,"changes":review.changes,"before_save":review.before_save}),
            );
        }
        let capture = restore_capture(ws, cfg, &review);
        bay_history::undo_restore(ws, receipt, restore_policy(cfg, &capture))?;
        return restore_result(ws, cfg, &review.changes, None, true);
    }
    let (path, options) = match options {
        [flag, path, tail @ ..] if flag == "--path" => (Some(path.as_str()), tail),
        _ => (None, options),
    };
    let review = RestoreReview::restore(ws, cfg, id, path)?;
    if preview(options, &review.plan_id)? {
        return output(
            &serde_json::json!({"plan_id":review.plan_id,"changes":review.changes,"target":target(),"path":path,"before_save":review.before_save}),
        );
    }
    let capture = restore_capture(ws, cfg, &review);
    let policy = restore_policy(cfg, &capture);
    match path {
        Some(scope) => {
            bay_history::selected_restore(ws, id, scope, Some((&review.changes, policy)))?;
        }
        None => bay_history::restore_reviewed(ws, id, &review.changes, policy)?,
    }
    restore_result(ws, cfg, &review.changes, path, false)
}

fn extract(ws: &Path, cfg: &Config, id: &str, dest: &Path, options: &[String]) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    let parent = dest
        .parent()
        .ok_or_else(|| Error::Refused("expected an absolute output path".into()))?;
    store::private(parent)?;
    let registry = ws.parent().unwrap().parent().unwrap();
    require!(
        !dest.starts_with(registry)
            && !cfg
                .workspace
                .source
                .as_ref()
                .is_some_and(|src| dest.starts_with(src))
            && !dest.try_exists()?,
        "use a new directory outside the registry and original workspace"
    );
    if let Some(live) = cfg.workspace.original() {
        bay_history::check_live_extraction(ws, live, parent)?;
    }
    use std::os::unix::fs::PermissionsExt;
    let staging = tempfile::Builder::new()
        .prefix(".bay-extract-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    match options {
        [] => {
            bay_history::materialize(ws, id, staging.path())?;
        }
        [flag] if flag == "--host" => bay_history::materialize_host(ws, id, staging.path())?,
        [flag] if flag == "--receipt" => bay_history::materialize_receipt(ws, id, staging.path())?,
        _ => {
            return Err(Error::Refused(
                "checkpoint extract ID --out NEW_DIRECTORY [--host | --receipt]".into(),
            ));
        }
    }
    renameat_with(CWD, staging.path(), CWD, dest, RenameFlags::NOREPLACE)?;
    let _ = staging.keep();
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[derive(clap::Parser)]
pub(crate) struct CaptureOptions {
    #[arg(long, value_parser = ["workspace", "host", "paired"])]
    pub scope: String,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long)]
    pub quiesced: bool,
    #[arg(long)]
    pub files_only: bool,
    #[arg(short = 'n', long, conflicts_with = "confirm")]
    pub dry_run: bool,
    #[arg(long)]
    pub confirm: Option<String>,
}

fn capture_command(ws: &Path, cfg: &Config, args: &[String]) -> Result<()> {
    use clap::Parser;
    let opts = CaptureOptions::try_parse_from(args).map_err(|e| Error::Refused(e.to_string()))?;
    let result = capture_review(ws, cfg, &opts)?;
    if let Some(id) = result.as_str() {
        println!("{id}");
        Ok(())
    } else {
        output(&result)
    }
}

// Caller owns the stopped workspace lock. Never keep it while waiting for input.
pub(crate) fn capture_review(
    ws: &Path,
    cfg: &Config,
    opts: &CaptureOptions,
) -> Result<serde_json::Value> {
    let workspace = opts.scope == "workspace";
    let paired = opts.scope == "paired";
    require!(
        opts.quiesced || (workspace && cfg.workspace.original().is_none()),
        "stop external writers and pass --quiesced before capturing the host"
    );
    let host = if workspace {
        None
    } else {
        require!(
            (paired || opts.scope == "host")
                && cfg.workspace.exchange
                && cfg.workspace.original().is_none(),
            "host capture requires an exchange-enabled Draft"
        );
        Some(
            cfg.workspace
                .source
                .as_deref()
                .ok_or_else(|| Error::Refused("no host source".into()))?,
        )
    };
    let comparison = host
        .map(|path| bay_reconcile::comparison_base(ws, path))
        .transpose()?;
    let generation = comparison.as_ref().map(|(_, generation, _)| *generation);
    let base = comparison.as_ref().map(|(_, _, base)| base);
    let path = ws.join("history");
    let review = match host {
        Some(host) => bay_history::review_host(ws, host, paired)?,
        None => bay_history::review_session(ws, None)?,
    };
    let with_session = (workspace || paired)
        && !opts.files_only
        && cfg.checkpoints.include_session
        && matches!(cfg.entry.kind.as_str(), "omp" | "pi");
    use sha2::{Digest, Sha256};
    let session = if with_session {
        automatic::snapshot(ws, cfg)
    } else {
        Ok(None)
    };
    let digest = session
        .as_ref()
        .map(|data| {
            data.as_deref().map(|bytes| {
                let hash: [u8; 32] = Sha256::digest(bytes).into();
                hash
            })
        })
        .map_err(|_| "unavailable");
    let retention = bay_history::next_save(ws, cfg.checkpoints.limit())?;
    let space = bay_history::capacity(&path)?;
    space.check_write(1)?;
    // A warning changes the decision. Ordinary filesystem activity must not.
    let hash = review_id(
        cfg,
        &opts.scope,
        (
            host,
            generation,
            base,
            &review,
            &opts.name,
            opts.files_only,
            with_session,
            digest,
            &retention,
            space.low(),
        ),
    )?;
    let Some(approval) = &opts.confirm else {
        let selected = if let Ok(Some(data)) = &session {
            Some(serde_json::json!({
                "adapter": cfg.entry.kind,
                "id": bay_entry::inspect_snapshot(data, &cfg.entry.kind, &cfg.entry.path()?)?,
                "inventory": bay_entry::snapshot_summary(data)?,
            }))
        } else {
            None
        };
        return Ok(serde_json::json!({
            "plan_id":hash, "scope":opts.scope, "name":opts.name, "host":host,
            "mode":cfg.workspace.mode, "original":cfg.workspace.original(), "selected":selected,
            "session_if_available":with_session,
            "conversation": match &session {
                Ok(Some(_)) => "selected",
                Err(_) => "unavailable",
                Ok(None) if with_session => "none selected",
                Ok(None) => "excluded",
            },
            "attachments":with_session && cfg.checkpoints.include_attachments,
            "private_notes":with_session && cfg.checkpoints.include_private_notes,
            "comparison_generation":generation, "base_sha256":base, "capture":review,
            "retention":retention,
            "storage":{"path":path, "available_bytes":space.available_bytes,
                "available_inodes":space.available_inodes, "low":space.low(),
                "warning":space.low().then_some("Low checkpoint space. Confirm only to save anyway. The hard reserve still applies.")},
            "effect":if workspace && cfg.workspace.original().is_some() {
                "Live: save the original host folder including ignored files and Git metadata. Retention applies. No full home, transfer or change of protection."
            } else if workspace {
                "Save workspace files including ignored files and Git metadata. Retention applies. No full home, transfer or change of protection."
            } else if paired {
                "Save both complete project trees including ignored files and Git metadata. Retention applies. No full home, transfer or change of protection."
            } else {
                "Save only the original host project including ignored files and Git metadata. Retention applies. No Draft, private home, transfer or change of protection."
            }
        }));
    };
    require!(
        approval == &hash,
        "checkpoint capture review changed; preview again"
    );
    if space.low() {
        warn_space(&path, space);
    }
    let operation = match &comparison {
        Some((_, generation, base)) => format!("{}:{generation}:{base}:{hash}", opts.scope),
        None => format!("workspace:{hash}"),
    };
    let capture = automatic::from_snapshot(ws, cfg, session);
    let id = automatic::append_optional(&capture, &|session| {
        bay_history::save_reviewed_with_session(
            ws,
            host,
            &review,
            &operation,
            opts.name.as_deref(),
            cfg.checkpoints.limit(),
            session,
        )
    })?;
    after_save(&path);
    Ok(serde_json::Value::String(id))
}

#[derive(Serialize)]
pub(crate) struct PinReview {
    pub plan_id: String,
    pub expire: Vec<String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub expiring_details: std::collections::BTreeMap<String, bay_history::Expiry>,
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub expiring_sessions: std::collections::BTreeSet<String>,
}

pub(crate) fn pin_review(
    ws: &Path,
    cfg: &Config,
    id: &str,
    pin: bool,
    selected: Option<&bay_history::Point>,
) -> Result<PinReview> {
    if pin && !cfg.checkpoints.allow_pinning {
        return Err(Error::PinsDisabled);
    }
    let pending = bay_history::pin(ws, id, pin, true, cfg.checkpoints.limit())?;
    let verb = if pin { "pin" } else { "unpin" };
    let points = bay_history::list(ws)?;
    if let Some(point) = selected {
        require!(
            points
                .iter()
                .any(|p| p.manifest_sha256 == point.manifest_sha256
                    && p.pinned == point.pinned
                    && p.protected == point.protected),
            "History changed; reload before pinning"
        );
    }
    let plan_id = review_id(cfg, verb, (id, &pending, &points))?;
    let expired: std::collections::HashSet<_> = pending.iter().collect();
    let mut expiring_sessions = std::collections::BTreeSet::new();
    let mut expiring_details = std::collections::BTreeMap::new();
    for p in points.into_iter().filter(|p| expired.contains(&p.id)) {
        if p.session {
            expiring_sessions.insert(p.id.clone());
        }
        expiring_details.insert(
            p.id,
            bay_history::Expiry {
                cause: p.cause,
                label: p.label,
                coverage: p.coverage,
                session: p.session,
            },
        );
    }
    Ok(PinReview {
        plan_id,
        expire: pending,
        expiring_details,
        expiring_sessions,
    })
}

pub(crate) struct SaveImpact {
    pub next: bay_history::NextSave,
    pub space: bay_history::Capacity,
}

pub(crate) fn save_review(
    ws: &Path,
    cfg: &Config,
    op: &str,
) -> Result<(String, Option<SaveImpact>)> {
    require!(
        matches!(op, "stop" | "checkpoint-stop" | "checkpoint")
            || op.strip_prefix("checkpoint ").is_some_and(|label| {
                !label.is_empty() && label.len() <= 512 && !label.contains(char::is_control)
            }),
        "invalid save operation"
    );
    if op == "stop" && !cfg.checkpoints.stop() {
        return Ok((review_id(cfg, op, ())?, None));
    }
    let space = bay_history::capacity(&ws.join("history"))?;
    space.check_write(1)?;
    let next = bay_history::next_save(ws, cfg.checkpoints.limit())?;
    // Ordinary free-block fluctuations must not invalidate a review, but
    // crossing the warning threshold requires a fresh operator decision.
    let hash = review_id(cfg, op, (&next, space.low()))?;
    Ok((hash, Some(SaveImpact { next, space })))
}

// Check under the same controller ownership as capture, not at keypress:
// a timer or another terminal can advance the queue while the prompt is open.
pub(crate) fn check_save(ws: &Path, cfg: &Config, op: &str, review: &str) -> Result<()> {
    require!(
        save_review(ws, cfg, op)?.0 == review,
        "Checkpoint history or settings changed, or storage warning changed; review again"
    );
    Ok(())
}

pub(crate) fn warn_space(path: &Path, space: bay_history::Capacity) {
    let inodes = space
        .available_inodes
        .map_or_else(|| "unknown".into(), |n| n.to_string());
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr().lock(),
        "Low checkpoint space at {path:?}: {} bytes, {inodes} inodes available.",
        space.available_bytes
    );
}

pub(crate) fn after_save(path: &Path) {
    match bay_history::capacity(path) {
        Ok(after) if after.low() => warn_space(path, after),
        Err(e) => {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Checkpoint saved; available storage unknown: {e}"
            );
        }
        _ => (),
    }
}

pub(crate) fn manual_save(
    root: &Path,
    ws: &Path,
    cfg: &Config,
    args: &[String],
    approved: bool,
    review: Option<&str>,
) -> Result<()> {
    use std::io::{self, IsTerminal, Write};
    let path = ws.join("history");
    let space = bay_history::capacity(&path)?;
    space.check_write(1)?;
    if space.low() && review.is_none() {
        warn_space(&path, space);
        if !approved {
            require!(
                io::stdin().is_terminal() && io::stderr().is_terminal(),
                "checkpoint not saved; free space or pass --save-anyway before the label"
            );
            eprint!("Save anyway? [y/N] ");
            io::stderr().flush()?;
            let mut reply = String::new();
            io::stdin().read_line(&mut reply)?;
            require!(matches!(reply.trim(), "y" | "Y"), "checkpoint cancelled");
        }
    }
    let action = args.get(2).map_or_else(
        || "checkpoint".to_owned(),
        |label| format!("checkpoint {label}"),
    );
    if matches!(runtime::state(ws).as_str(), "running" | "detached") {
        let message = match review {
            Some(hash) => format!("reviewed {hash} {action}"),
            None if args.len() == 1 => "checkpoint ".into(),
            None => action,
        };
        runtime::client(ws, cfg, &message)?;
    } else if let Some(hash) = review {
        let _guard = runtime::offline(ws)?;
        let current = config::load(root, ws)?;
        if current.workspace.exchange {
            bay_reconcile::ensure_ready(ws)?;
        }
        check_save(ws, &current, &action, hash)?;
        checkpoint(ws, &current, &args[1..])?;
    } else {
        stopped(root, ws, args)?;
    }
    after_save(&path);
    Ok(())
}

fn reset_history(ws: &Path, cfg: &Config, options: &[String]) -> Result<()> {
    use std::io::{self, IsTerminal, Write};
    let result = if options.first().is_some_and(|s| s == "--confirm") {
        require!(options.len() == 2, "expected --confirm REVIEW_ID");
        reset_commit(ws, cfg, &options[1])?
    } else {
        let (id, lines) = reset_preview(ws, cfg)?;
        preview(options, &id)?;
        for line in lines {
            println!("{line}");
        }
        println!("Review ID: {id}");
        if !options.is_empty() || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Ok(());
        }
        print!("Type reset to replace this history [Cancel]: ");
        io::stdout().flush()?;
        let mut reply = String::new();
        io::stdin().read_line(&mut reply)?;
        require!(reply.trim() == "reset", "history reset cancelled");
        reset_commit(ws, cfg, &id)?
    };
    println!("Created a new protected Beginning. Workspace files unchanged.");
    println!("{}", reset_result(&result));
    Ok(())
}

fn reset_source<'a>(
    ws: &Path,
    cfg: &'a Config,
) -> Result<(Option<&'a Path>, Option<std::fs::File>)> {
    require!(
        !workspace::present(&ws.join("updating"))?,
        "settings update interrupted; review bay config recover -n before reset"
    );
    let source = cfg
        .workspace
        .source
        .as_deref()
        .filter(|_| cfg.workspace.original().is_none());
    require!(
        source.is_none() || cfg.workspace.exchange,
        "reset requires explicit paired host read approval"
    );
    if let Some(host) = source {
        bay_reconcile::check_pair(ws, host)?;
    }
    Ok((source, source.map(store::lock_directory).transpose()?))
}

fn reset_id(
    cfg: &Config,
    source: Option<&Path>,
    review: &bay_history::CaptureReview,
    session: Option<&[u8]>,
) -> Result<String> {
    use sha2::Digest;
    let digest = session.map(|data| <[u8; 32]>::from(sha2::Sha256::digest(data)));
    review_id(cfg, "reset", (review, source, digest))
}

pub(crate) fn reset_preview(ws: &Path, cfg: &Config) -> Result<(String, Vec<String>)> {
    let (source, _host) = reset_source(ws, cfg)?;
    let session = automatic::snapshot(ws, cfg)?;
    let impact = bay_history::reset_impact(ws, source)?;
    let id = reset_id(cfg, source, &impact.review, session.as_deref())?;
    let mut lines = reset_summary(ws, cfg, source, &impact);
    if let Some(data) = session {
        lines.push(format!(
            "New Beginning includes an encrypted conversation ({} bytes before encryption).",
            data.len()
        ));
    } else {
        lines.push("New Beginning: files only. No conversation backup.".into());
    }
    Ok((id, lines))
}

pub(crate) fn reset_result(result: &bay_history::ResetResult) -> String {
    let allocation = match (
        result.allocated_before,
        result.allocated_after,
        result.allocation_change(),
    ) {
        (Some(before), Some(after), Some(change)) => {
            format!("{before} -> {after} bytes ({change:+} bytes)")
        }
        _ => "unknown; check bay checkpoint usage".into(),
    };
    format!(
        "History {} / origin. Restore receipts kept for extraction: {}.\nHistory allocation: {allocation}. Not filesystem free space.",
        result.history_id, result.receipts
    )
}

pub(crate) fn reset_commit(ws: &Path, cfg: &Config, id: &str) -> Result<bay_history::ResetResult> {
    let (source, _host) = reset_source(ws, cfg)?;
    // Re-read managed journals after interactive approval, not just on --confirm.
    let session = automatic::snapshot(ws, cfg)?;
    let review = bay_history::review_reset(ws, source)?;
    require!(
        reset_id(cfg, source, &review, session.as_deref())? == id,
        "invalid or stale review; run --dry-run first"
    );
    let capture = match session {
        Some(data) => automatic::seal(ws, cfg, &data)?,
        None => automatic::Capture::Files,
    };
    Ok(bay_history::reset_with_capture(
        ws,
        source,
        &review,
        capture.view(),
    )?)
}

fn reset_summary(
    ws: &Path,
    cfg: &Config,
    source: Option<&Path>,
    impact: &bay_history::ResetImpact,
) -> Vec<String> {
    let root = cfg
        .workspace
        .original()
        .map_or_else(|| ws.join("project"), Path::to_path_buf);
    let mut lines = vec![
        format!(
            "{} / {:?} ({}) / {root:?}",
            cfg.workspace.label(),
            cfg.name,
            cfg.id
        ),
        format!(
            "Replace all {} retained checkpoints with a new Beginning from current files. Stop host writers before confirming.",
            impact.points.len()
        ),
    ];
    if let Some(host) = source {
        let state = if impact.host_matches == Some(true) {
            "match"
        } else {
            "differ"
        };
        lines.push(format!("Includes a separate host capture of {host:?}. Project files {state} (excluding Git metadata). No Apply or Absorb."));
    }
    lines.push(format!("Retiring history {}:", impact.points[0].history_id));
    for p in &impact.points {
        let protection = if p.protected { " protected" } else { "" };
        let session = if p.session {
            " + encrypted session"
        } else {
            ""
        };
        lines.push(format!(
            "  #{} {} {} {}{session}{protection} {:?} ({} logical bytes)",
            p.sequence,
            p.id,
            p.cause,
            p.coverage,
            p.label.as_deref().unwrap_or(""),
            p.logical_bytes
        ));
    }
    if let Some(point) = impact.points.iter().find(|p| p.tree_sha256.is_some()) {
        lines.push(format!(
            "Workspace changes since {} (included in new Beginning):",
            point.id
        ));
    }
    for (kind, paths) in [
        ("add", &impact.changes.added),
        ("remove", &impact.changes.removed),
        ("change", &impact.changes.modified),
    ] {
        for path in paths {
            lines.push(format!("  {kind} {path:?}"));
        }
    }
    lines.push(format!(
        "Retiring {} encoded bytes before new data; actual space freed may differ. Keeping {} restore receipts for extraction only, not in-place Undo.",
        impact.retiring_bytes, impact.receipts
    ));
    lines.push(
        "Independent backup not verified. Cancel and use bay export first to keep this history."
            .into(),
    );
    lines
}

pub(crate) fn budget_review(
    ws: &Path,
    cfg: &Config,
    amount: &str,
) -> Result<(bay_history::BudgetReview, String)> {
    let review = bay_history::review_budget(ws, budget_limit(amount)?)?;
    let hash = review_id(cfg, "budget", review.approval())?;
    Ok((review, hash))
}

pub(crate) fn budget_limit(amount: &str) -> Result<Option<u64>> {
    if amount == "unlimited" {
        return Ok(None);
    }
    let (digits, factor) = [("MiB", 1 << 20), ("GiB", 1 << 30), ("TiB", 1u64 << 40)]
        .into_iter()
        .find_map(|(suffix, factor)| amount.strip_suffix(suffix).map(|n| (n, factor)))
        .unwrap_or((amount, 1));
    let bytes = digits
        .parse::<u64>()
        .ok()
        .filter(|&n| n > 0 && !digits.starts_with('+'))
        .and_then(|n| n.checked_mul(factor))
        .ok_or_else(|| {
            Error::Refused("expected positive bytes, whole MiB, GiB, TiB or unlimited".into())
        })?;
    Ok(Some(bytes))
}

#[derive(clap::Parser)]
struct Browse {
    id: String,
    #[arg(long,conflicts_with_all=["host","text"])]
    conversation: bool,
    #[arg(long,requires_all=["conversation","cwd"],value_parser=["omp","pi"])]
    adapter: Option<String>,
    #[arg(long,requires_all=["conversation","adapter"])]
    cwd: Option<String>,
    #[arg(long)]
    host: bool,
    #[arg(long)]
    text: Option<String>,
}

fn browse(root: &Path, ws: &Path, args: &[String], generation: Option<u64>) -> Result<()> {
    use clap::Parser;
    use std::io::Write;
    let request = Browse::try_parse_from(args).map_err(|e| Error::Refused(e.to_string()))?;
    if request.conversation {
        return output(&crate::sealed::session::journal(
            root,
            ws,
            &request.id,
            generation,
            None,
            request.adapter.as_deref().zip(request.cwd.as_deref()),
        )?);
    }
    let guard = runtime::inspect_stopped(ws)?;
    let cfg = config::load(root, ws)?;
    require!(
        generation.is_none_or(|g| g == cfg.generation),
        "Workspace changed; review again"
    );
    let saved = bay_history::browse(ws, &request.id, request.host, None)?;
    if let Some(path) = request.text {
        let text = saved.text(&path)?;
        drop(guard);
        writeln!(std::io::stdout().lock(), "{}", text.escape_default())?;
    } else {
        drop(guard);
        saved.inventory(&mut std::io::stdout().lock(), usize::MAX)?;
    }
    Ok(())
}

fn compare_saved(root: &Path, ws: &Path, args: &[String], generation: Option<u64>) -> Result<()> {
    let guard = runtime::inspect_stopped(ws)?;
    let cfg = config::load(root, ws)?;
    require!(
        generation.is_none_or(|g| g == cfg.generation),
        "Workspace changed; review again"
    );
    let diff = match args {
        [id, flag] if flag == "--parent" => {
            let comparison = bay_history::parent_diff(ws, id)?;
            drop(guard);
            return output(&comparison);
        }
        [id, flag] if flag == "--paired" => bay_history::saved_diff(ws, id, None, false)?,
        [from, to, opts @ ..]
            if !to.starts_with('-') && (opts.is_empty() || opts == ["--host"]) =>
        {
            bay_history::saved_diff(ws, from, Some(to), !opts.is_empty())?
        }
        _ => {
            return Err(Error::Refused(
                "checkpoint diff ID [--parent | --paired | TO [--host]]".into(),
            ));
        }
    };
    drop(guard);
    output(&diff)
}

fn history_page(ws: &Path, args: &[String]) -> Result<()> {
    let (count, cursor) = match args {
        [count] => (count, None),
        [count, opt, token] if opt == "--cursor" => (count, Some(token.as_str())),
        _ => {
            return Err(Error::Refused(
                "checkpoint list --limit N [--cursor TOKEN]".into(),
            ));
        }
    };
    let count = count
        .parse()
        .map_err(|_| Error::Refused("expected checkpoint page size 1..100".into()))?;
    output(&bay_history::page(ws, count, cursor)?)
}

fn checkpoint(ws: &Path, cfg: &Config, args: &[String]) -> Result<()> {
    let retain = cfg.checkpoints.limit();
    match args {
        []=>println!("{}",automatic::save(ws,cfg,"manual",None,None)?),
        [cmd,..] if cmd=="create"=>return capture_command(ws,cfg,args),
        [flag,label] if flag=="--label"=>println!("{}",automatic::save(ws,cfg,"manual",Some(label),None)?),
        [cmd] if cmd=="list"=>return output(&bay_history::list(ws)?),
        [cmd,flag] if cmd=="list" && flag=="--latest"=>return output(&[bay_history::latest_point(ws)?]),
        [cmd,flag,rest @ ..] if cmd=="list" && flag=="--limit"=>return history_page(ws,rest),
        [cmd,flag] if cmd=="list"=>{
            type Matches = fn(&bay_history::Point) -> bool;
            let matches: Matches = match flag.as_str() {
                "--protected" => |p| p.protected,
                "--pinned" => |p| p.pinned,
                "--automatic" => bay_history::Point::automatic,
                "--sessions" => |p| p.session,
                "--session-issues" => |p| p.session_issue.is_some(),
                _ => return Err(Error::Refused("checkpoint list [--latest | --limit N [--cursor TOKEN] | --cause CAUSE | --protected | --pinned | --automatic | --sessions | --session-issues]".into())),
            };
            let mut points = bay_history::list(ws)?;
            points.retain(matches);
            return output(&points)
        }
        [cmd,flag,cause] if cmd=="list" && flag=="--cause"=>{
            require!(!cause.is_empty() && cause.bytes().all(|b|b.is_ascii_lowercase() || b==b'-'), "expected a checkpoint cause");
            let mut points = bay_history::list(ws)?;
            points.retain(|p| p.cause == *cause);
            return output(&points)
        }
        [cmd] if cmd=="receipts"=>return output(&bay_history::receipts(ws)?),
        [cmd] if cmd=="usage"=>return output(&bay_history::usage(ws)?),
        [cmd,amount,options @ ..] if cmd=="budget"=>{
            let (review,hash)=budget_review(ws,cfg,amount)?;
            if preview(options,&hash)?{return output(&serde_json::json!({
                "plan_id":hash,"previous_limit":review.previous_limit,"usage":review.usage()
            }))}
            return output(&bay_history::set_budget(ws,&review)?)
        }
        [cmd,id] if cmd=="diff"=>return output(&bay_history::preview(ws,id)?),
        [cmd,id,flag,path,options @ ..] if cmd=="extract" && flag=="--out"=>{
            return extract(ws,cfg,id,Path::new(path),options)
        }
        [cmd,id,options @ ..] if cmd=="pin"||cmd=="unpin"=>{
            let review=pin_review(ws,cfg,id,cmd=="pin",None)?;
            if preview(options,&review.plan_id)?{return output(&review);}
            bay_history::pin(ws,id,cmd=="pin",false,retain)?;
        }
        [cmd,options @ ..] if cmd=="reset"=>return reset_history(ws,cfg,options),
        _=>return Err(Error::Refused("checkpoint [--label LABEL | list | receipts | browse ID [--host] [--text FILE] | diff ID | verify ID|--all | extract ID --out NEW_DIRECTORY [--host] | pin ID | unpin ID | reset]".into())),
    }
    Ok(())
}

/// Do not use offline(): inspecting a lost reply must not run recovery or
/// require that the host destination is still mounted.
pub(crate) fn exchange_receipts(
    root: &Path,
    ws: &Path,
    cfg: &Config,
    selected: Option<&str>,
) -> Result<Vec<bay_reconcile::Receipt>> {
    let _lock = store::lock(ws)?;
    require!(
        config::load(root, ws)? == *cfg,
        "Workspace changed; refresh first"
    );
    require!(
        cfg.workspace.mode == "copy"
            && !ws.join("machine.json").try_exists()?
            && ws.join("reconcile").try_exists()?,
        "Requires a stopped Draft with exchange history"
    );
    Ok(bay_reconcile::receipts(ws, selected)?)
}

fn exchange_guidance(cfg: &Config, cmd: &str) -> String {
    let id = cfg.id;
    let preview = match cmd {
        "undo" => format!("bay undo RECEIPT --id {id} -n"),
        "resolve" => format!("bay resolve --id {id} --direction DIRECTION --path FILE -n"),
        _ => format!("bay {cmd} --id {id} --path FILE -n"),
    };
    format!(
        "Do not repeat the confirmation. Check bay exchange receipts --id {id} first, then review a fresh preview with your original options: {preview}."
    )
}

fn exchange_error(cfg: &Config, host: &Path, cmd: &str, error: bay_reconcile::Error) -> Error {
    use bay_reconcile::Error as Transfer;
    let reason = match &error {
        Transfer::HostBusy(_) => error.to_string(),
        Transfer::Path(path, source) if matches!(source.as_ref(), Transfer::HostBusy(_)) => {
            format!(
                "{source}. Selected path (display only): \"{}\"",
                path.escape_default()
            )
        }
        Transfer::Pending(id) | Transfer::Interrupted { id, .. } => {
            let cause = match &error {
                Transfer::Interrupted { source, .. } => format!("transfer interrupted: {source}; "),
                _ => String::new(),
            };
            return Error::Refused(format!(
                "{cmd} · Draft {} ({}) · host {host:?}: {cause}recovery required. Check bay exchange receipts {id} --id {} first. Review bay undo {id} --id {} --dry-run before continuing. Do not repeat the confirmation.",
                cfg.name, cfg.id, cfg.id, cfg.id
            ));
        }
        Transfer::MissingPlan(_) | Transfer::Stale => format!("host {host:?}: {error}"),
        Transfer::DamagedJournal { .. } => {
            return Error::Refused(format!(
                "{cmd} · Draft {} ({}) · host {host:?}: {error}",
                cfg.name, cfg.id
            ));
        }
        _ => return error.into(),
    };
    Error::Refused(format!(
        "{cmd} · Draft {} ({}): {reason}. {}",
        cfg.name,
        cfg.id,
        exchange_guidance(cfg, cmd)
    ))
}

// The receipt is already durable and printed. A separate comparison cannot
// turn a committed transfer into a failed one, even if reporting also fails.
fn protect_apply(ws: &Path, cfg: &Config, host: &Path, receipt: &str) {
    use std::io::Write;
    let result = bay_reconcile::HostGuard::acquire(ws, host)
        .map_err(Error::from)
        .and_then(|_host_lock| {
            let capture = automatic::capture(ws, cfg);
            Ok(bay_history::promote_matched_with_session(
                ws,
                host,
                receipt,
                cfg.checkpoints.limit(),
                capture.view(),
            )?)
        });
    let mut out = std::io::stderr().lock();
    let _ = match result {
        Ok(point) => writeln!(out, "Protected matched Apply: {point}"),
        Err(Error::History(bay_history::Error::Cleanup(error))) => writeln!(
            out,
            "Apply and matched protection committed · Draft {} ({}) → host {host:?}. Receipt: {receipt}. Cleanup pending: {error}. Do not repeat the confirmation. Check bay exchange receipts --id {} and bay checkpoint list --id {}.",
            cfg.name, cfg.id, cfg.id, cfg.id
        ),
        Err(error) => writeln!(
            out,
            "Apply committed · Draft {} ({}) → host {host:?}. Receipt: {receipt}. Protection unchanged: {error}. {}",
            cfg.name,
            cfg.id,
            exchange_guidance(cfg, "apply")
        ),
    };
}

// Only fixed descriptions may cross the read-only preview boundary. In
// particular, a native path, raw I/O error or journal record is not UI text.
pub(crate) fn conversation_issue(
    kind: &str,
    error: &bay_entry::Error,
) -> (&'static str, &'static str) {
    use bay_entry::Error::*;
    match error {
        Missing if kind == "pi" => (
            "missing",
            "Missing history. Pi may not have saved its first turn, or a journal was lost. Inspect saved sessions before resetting.",
        ),
        Missing => (
            "missing",
            "Missing history. Restore or select a complete conversation.",
        ),
        IncompleteRecord => (
            "unfinished",
            "Unfinished journal. Preserve it and restore or select a complete conversation.",
        ),
        DirectoryChanged => (
            "directory_changed",
            "Working directory changed. Review the entry directory.",
        ),
        Ambiguous => (
            "ambiguous",
            "Multiple journals match this session. Preserve both and check the selected history.",
        ),
        Header => (
            "header",
            "Unverified session header. Check the format, session ID and working directory.",
        ),
        Pointer => (
            "pointer",
            "Conflicting or invalid native session pointer. Review the selection.",
        ),
        _ => (
            "unavailable",
            "Cannot verify selection. Review the entry before opening.",
        ),
    }
}

pub(crate) fn inspect_entry(ws: &Path, cfg: &Config, id: &str) -> Result<serde_json::Value> {
    entry_package(ws, cfg, Journal::Named(id))
}

pub(crate) fn verify_entry(
    ws: &Path,
    cfg: &Config,
    expected: Option<&str>,
) -> Result<serde_json::Value> {
    entry_package(ws, cfg, Journal::Current(expected))
}

enum Journal<'a> {
    Current(Option<&'a str>),
    Named(&'a str),
}

// Rehearse only the native package, without a project walk, key creation,
// retention preview, or mutation of the active session breadcrumb.
fn entry_package(ws: &Path, cfg: &Config, journal: Journal<'_>) -> Result<serde_json::Value> {
    let kind = &cfg.entry.kind;
    require!(
        matches!(kind.as_str(), "omp" | "pi"),
        "journal inspection requires a managed OMP or Pi entry"
    );
    require!(
        cfg.checkpoints.include_session,
        "conversation capture disabled by checkpoint policy"
    );
    let redacted = |error: bay_entry::Error| {
        let message = match error {
            bay_entry::Error::Id => "Expected a lowercase conversation UUID.",
            bay_entry::Error::Missing if matches!(journal, Journal::Named(_)) => {
                "No journal found for this ID. Preserve any notes or sidecars; do not assume the import completed."
            }
            bay_entry::Error::UnsupportedHistory | bay_entry::Error::Snapshot => {
                "Unsupported or incomplete conversation records. Preserve the journal and review recovery options."
            }
            bay_entry::Error::Attachment => {
                "Attachment or sidecar missing, unsafe or unsupported. Preserve the original conversation."
            }
            bay_entry::Error::SnapshotLimit => "Conversation exceeds the 16 MiB package limit.",
            _ => conversation_issue(kind, &error).1,
        };
        Error::Refused(message.into())
    };
    let cwd = cfg.entry.path()?;
    let (id, data, notes) = match journal {
        Journal::Current(expected) => {
            let selected =
                automatic::selected_snapshot(ws, cfg, expected).map_err(|error| match error {
                    Error::Session(issue) => redacted(issue),
                    other => other,
                })?;
            let (id, data) = selected.ok_or_else(|| {
                Error::Refused("No saved conversation to verify. Inspect bay entry status.".into())
            })?;
            (id, data, cfg.checkpoints.include_private_notes)
        }
        Journal::Named(id) => {
            // An imported journal is not the current conversation. Neither
            // the live note nor an orphan note proves what was imported.
            let data = bay_entry::snapshot_with_options(
                ws,
                kind,
                id,
                &cwd,
                cfg.checkpoints.include_attachments,
                false,
            )
            .map_err(redacted)?;
            (id.to_owned(), data, false)
        }
    };
    let (inventory, recorded_stop_reason) =
        bay_entry::snapshot_inspection(&data, kind, &cwd).map_err(redacted)?;
    Ok(serde_json::json!({
        "workspace":cfg.id, "generation":cfg.generation, "adapter":kind, "id":id,
        "verified":"conversation_package", "inventory":inventory,
        "recorded_stop_reason":recorded_stop_reason,
        "attachments":cfg.checkpoints.include_attachments,
        "private_notes":notes,
        "saved":false
    }))
}

pub(crate) fn stopped(root: &Path, ws: &Path, args: &[String]) -> Result<()> {
    stopped_at(root, ws, args, None, None)
}

// Call under the workspace guard after interactive selection and again before
// committing. A released checkpoint may still exist with identical contents.
pub(crate) fn check_protection(ws: &Path, point: &bay_history::Point) -> Result<()> {
    require!(
        (bay_history::index_summary(ws)?.protected == point.id) == point.protected,
        "Protection changed; reload History"
    );
    Ok(())
}

pub(crate) fn stopped_at(
    root: &Path,
    ws: &Path,
    args: &[String],
    generation: Option<u64>,
    selected: Option<&bay_history::Point>,
) -> Result<()> {
    if matches!(args,[cmd,sub,..] if cmd=="checkpoint" && sub=="browse") {
        return browse(root, ws, &args[1..], generation);
    }
    if matches!(args,[cmd,sub,_,_,..] if cmd=="checkpoint" && sub=="diff") {
        return compare_saved(root, ws, &args[2..], generation);
    }
    let bounded_history = matches!(args,[cmd,op,flag,..] if cmd=="checkpoint" && op=="list" && matches!(flag.as_str(),"--latest"|"--limit"));
    let inspecting = args.first().is_some_and(|cmd| cmd == "entry")
        && !args
            .get(1)
            .is_some_and(|op| matches!(op.as_str(), "select" | "reset"));
    let saved_only = matches!(args,[cmd,sub,..] if cmd=="checkpoint" && matches!(sub.as_str(),"list"|"receipts"|"extract"));
    let lock = if inspecting || bounded_history || args == ["profile", "status", "--files"] {
        runtime::inspect_stopped(ws)
    } else if saved_only {
        runtime::offline_history(ws)
    } else {
        runtime::offline(ws)
    };
    let _guard = lock.map_err(|error| match error {
        Error::Busy(path) if path == ws && inspecting => Error::Refused(format!(
            "Workspace busy. Use bay status --id {} for runtime state. Stop before inspecting cold conversation selection.",
            ws.file_name().unwrap().to_string_lossy()
        )),
        other => other,
    })?;
    let cfg = config::load(root, ws)?;
    require!(
        generation.is_none_or(|g| g == cfg.generation),
        "Workspace changed; review again"
    );
    if let Some(point) = selected {
        check_protection(ws, point)?;
    }
    let cmd = args[0].as_str();
    let rest = &args[1..];
    if cfg.workspace.exchange && !matches!(cmd, "undo" | "resolve" | "apply" | "absorb") {
        bay_reconcile::ensure_ready(ws)?;
    }
    match cmd {
        "checkpoint" => return checkpoint(ws, &cfg, rest),
        "ancestry" => return crate::fork::ancestry(ws, rest),
        "restore" => return restore(ws, &cfg, rest),
        "migrate" => return crate::migration::run(root, ws, &cfg, args),
        "mode" => return crate::migration::mode::run(root, ws, &cfg, args),
        "manifest" if rest.is_empty() => return output(&crate::portable::manifest(ws, &cfg)?),
        "task" => return crate::task::run(root, &cfg, args),
        "recipe" => return crate::recipe::run(ws, &cfg, args),
        "kit" => return crate::kit::export(root, ws, &cfg, rest),
        "remap" => return crate::portable::remap(root, ws, &cfg, rest),
        "exchange" => return crate::migration::exchange(ws, &cfg, rest),
        "entry" if matches!(rest,[op,_] if op=="inspect") => {
            return output(&inspect_entry(ws, &cfg, &rest[1])?);
        }
        "entry" if cfg.barrier.private_kernel() => {
            require!(
                matches!(rest, [op] if op == "status"),
                "VM entries use guest records; edit and approve the stopped configuration instead"
            );
            return output(&serde_json::json!({"entry":cfg.entry,"state":"guest"}));
        }
        "entry" => match rest {
            [op] if op == "verify" => return output(&verify_entry(ws, &cfg, None)?),
            [op] if op == "status" => {
                let mut status = serde_json::json!({
                    "entry":cfg.entry,
                    "omp":bay_entry::selected(ws, "omp")?,
                    "pi":bay_entry::selected(ws, "pi")?
                });
                if matches!(cfg.entry.kind.as_str(), "omp" | "pi") {
                    let kind = &cfg.entry.kind;
                    let last = &status[kind.as_str()];
                    let preview = bay_entry::preview(ws, kind, &cfg.entry.path()?);
                    let (state, resume) = match &preview {
                        Ok(bay_entry::Conversation::Resume(id)) => ("resume", Some(id)),
                        Ok(bay_entry::Conversation::AwaitingFirstTurn(_)) => {
                            ("awaiting_first_turn", None)
                        }
                        Ok(bay_entry::Conversation::New) => ("new", None),
                        Err(_) => ("unverified", None),
                    };
                    let mut conversation = serde_json::json!({
                        "last_selection": last, "will_resume": resume, "state": state,
                        "meaning": "Last launched or explicitly selected. Will resume follows the native switch on cold open."
                    });
                    if let Err(error) = preview {
                        let (reason, guidance) = conversation_issue(kind, &error);
                        conversation["reason"] = reason.into();
                        conversation["guidance"] = guidance.into();
                    }
                    status["conversation"] = conversation;
                }
                if cfg.entry.kind == "exec" {
                    status["one_shot"] = serde_json::to_value(bay_entry::one_shot(
                        ws,
                        &cfg.entry.argv,
                        &cfg.entry.path()?,
                    )?)?;
                }
                return output(&status);
            }
            [op] if op == "reset" => bay_entry::reset(
                ws,
                &cfg.entry.kind,
                &cfg.entry.command()?,
                &cfg.entry.path()?,
            )?,
            [op, id] if op == "select" && matches!(cfg.entry.kind.as_str(), "omp" | "pi") => {
                bay_entry::select(ws, &cfg.entry.kind, id, &cfg.entry.path()?)?
            }
            _ => {
                return Err(Error::Refused(
                    "entry status | verify | inspect UUID | reset | select UUID (OMP or Pi)".into(),
                ));
            }
        },
        "rename" if rest.len() == 1 => return crate::migration::rename(root, ws, cfg, &rest[0]),
        "config" | "profile" => match rest {
            [verb, flag] if cmd == "profile" && verb == "status" && flag == "--files" => {
                require!(
                    !cfg.barrier.private_kernel(),
                    "managed file inspection requires a host-managed workspace"
                );
                let files = bay_profiles::managed_files(ws, &cfg.pins)?;
                return output(
                    &serde_json::json!({"workspace":cfg.id,"generation":cfg.generation,"managed":files}),
                );
            }
            [verb, path, options @ ..] if cmd == "profile" && verb == "repair" => {
                require!(
                    !cfg.barrier.private_kernel(),
                    "managed home repair requires a host-managed workspace"
                );
                let path = path.strip_prefix("./").unwrap_or(path);
                let repair = bay_profiles::Repair::review(ws, &cfg.pins, path)?;
                let plan = review_id(&cfg, "managed-file-repair-v1", (&cfg.owner, &repair))?;
                let dry_run = preview(options, &plan)?;
                if !dry_run {
                    repair.commit()?;
                }
                return output(&serde_json::json!({
                    "workspace":cfg.id,"plan_id":plan,"profile":repair.profile(),
                    "target":path,"preserved":repair.preserved(),"repaired":!dry_run,
                    "effect":"Restore the approved 0400 file inside the private home. Keep any previous bytes under the host workspace record, outside the sandbox and backups. No profile update or change to the host source."
                }));
            }
            [verb, options @ ..] if cmd == "config" && verb == "recover" => {
                return workspace::adoption::recover(root, ws, &cfg, options);
            }
            [verb] if verb == "explain" => println!("{}", toml::to_string_pretty(&cfg)?),
            [verb, field] if verb == "explain" => {
                let key = (field != "--sources").then_some(field.as_str());
                return output(&config::explain_sources(root, ws, &cfg, key)?);
            }
            [verb] if verb == "status" || verb == "refresh" => {
                return workspace::review(root, ws, &cfg, None);
            }
            [verb, opt] if verb == "refresh" && (opt == "--dry-run" || opt == "-n") => {
                return workspace::review(root, ws, &cfg, None);
            }
            [verb, opt, hash] if verb == "refresh" && opt == "--confirm" => {
                return workspace::review(root, ws, &cfg, Some(hash));
            }
            _ => {
                return Err(Error::Refused(
                    "config explain [--sources | entry | barrier | SECTION.FIELD] | config refresh [-n | --confirm PLAN]".into(),
                ));
            }
        },
        "apply" | "absorb" | "undo" | "resolve" => {
            require!(
                cfg.workspace.original().is_none(),
                "Live edits already change the original. Apply and Absorb are for Drafts."
            );
            if !cfg.workspace.exchange {
                if !cfg.barrier.private_kernel()
                    && cfg.workspace.source.is_some()
                    && ws.join("reconcile").try_exists()?
                {
                    return Err(Error::Refused(format!(
                        "exchange is disabled for this Draft; review bay exchange enable --id {} -n",
                        cfg.id
                    )));
                }
                return Err(Error::Refused(
                    "no approved exchange: enroll a host Draft with --allow-exchange".into(),
                ));
            }
            let host = cfg
                .workspace
                .source
                .as_deref()
                .ok_or_else(|| Error::Refused("no approved host destination".into()))?;
            require!(host.canonicalize()? == host, "host destination moved");
            // Reconciliation holds its own host lock; reacquire for the
            // independent, full-tree comparison only after it returns.
            if let Some(receipt) =
                bay_reconcile::run_guarded(ws, host, args, &BeforeWrite { ws, cfg: &cfg })
                    .map_err(|error| exchange_error(&cfg, host, cmd, error))?
            {
                protect_apply(ws, &cfg, host, &receipt);
            }
        }
        "export" => {
            #[derive(clap::Parser)]
            #[command(name = "bay export")]
            struct Export {
                #[arg(long)]
                key: std::path::PathBuf,
                #[arg(long)]
                out: std::path::PathBuf,
                #[arg(long)]
                base: Option<std::path::PathBuf>,
                #[arg(long, conflicts_with = "base")]
                verify: bool,
            }
            let Export {
                key: path,
                out: dest,
                base,
                verify,
            } = <Export as clap::Parser>::try_parse_from(args)?;
            require!(
                !verify || cfg.barrier.kind == "process",
                "--verify requires a full Process export"
            );
            require!(
                !ws.join("updating").try_exists()?,
                "configuration update incomplete"
            );
            // Import authenticates the archive, not the history it contains.
            // Reject a damaged rolling save before publishing an unusable kit.
            let verified_index = if verify {
                Some(bay_history::verified_index(ws)?)
            } else {
                bay_history::verify_all(ws)?;
                None
            };
            bay_profiles::verify_pins(ws, &cfg.pins)?;
            let mut published = if let Some(original) = cfg.workspace.original() {
                require!(
                    base.is_none(),
                    "incremental export requires a stopped Draft"
                );
                bay_transfer::export_original(
                    ws,
                    &path,
                    &dest,
                    original,
                    bay_history::original_directory(ws, original)?,
                )?
            } else if let Some(base) = base {
                bay_transfer::export_incremental(ws, &path, &base, &dest)?;
                return Ok(());
            } else {
                bay_transfer::export(ws, &path, &dest)?
            };
            if let Some(index) = verified_index {
                let digest = published.authenticate(&path, &dest, cfg.id).map_err(|_| Error::Refused(
                    "Archive published but verification failed. Check the archive with bay verify before relying on it.".into()))?;
                crate::resource_view::recovery::record(ws, &cfg, digest,index).map_err(|_| Error::Refused(
                    "Archive published and verified but recording the local receipt failed. Use bay verify --receipt.".into()))?;
            }
        }
        "observe" if rest.is_empty() => {
            let changed = if cfg.workspace.exchange {
                Some(bay_reconcile::changed(ws)?)
            } else {
                None
            };
            bay_catalog::observe(root, &cfg.id.to_string(), "stopped", changed)?;
        }
        _ => {
            return Err(Error::Refused(
                "invalid command or arguments; see bay --help".into(),
            ));
        }
    }
    Ok(())
}
