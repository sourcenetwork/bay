//! A stopped native conversation is a private component, never project data.
use super::{automatic, keys, source::Input};
mod branch;
use crate::{
    Error, Result, actions,
    config::{self, Config},
    runtime, store,
};
use clap::Parser;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(name = "bay checkpoint create")]
struct Create {
    #[arg(long, required = true)]
    include_session: bool,
    #[arg(long, default_value="workspace", value_parser=["workspace", "paired"])]
    scope: String,
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    quiesced: bool,
    #[command(flatten)]
    review: Review,
}

#[derive(Parser)]
#[command(name = "bay checkpoint reset")]
struct Reset {
    #[arg(long, required = true)]
    include_session: bool,
    #[arg(long, required = true)]
    quiesced: bool,
    #[command(flatten)]
    review: Review,
}

#[derive(clap::Args)]
struct Review {
    #[arg(long)]
    key: Option<PathBuf>,
    #[arg(short = 'n', long, conflicts_with = "confirm")]
    dry_run: bool,
    #[arg(long)]
    confirm: Option<String>,
}

#[derive(Parser)]
#[command(name = "bay checkpoint verify")]
struct Verify {
    #[arg(required_unless_present = "all", conflicts_with = "all")]
    point: Option<String>,
    #[arg(long)]
    all: bool,
    #[arg(long)]
    key: Option<PathBuf>,
    #[arg(long, requires_all = ["all", "key", "include_session"])]
    managed_key: Option<PathBuf>,
    #[arg(long, requires_all = ["all", "key"], conflicts_with_all = ["include_session", "managed_key"], value_name = "POINT=FILE")]
    point_key: Vec<String>,
    #[arg(long)]
    include_session: bool,
    #[arg(long)]
    ancestry: bool,
    #[arg(long, requires = "cwd", value_parser = ["omp", "pi"])]
    adapter: Option<String>,
    #[arg(long, requires = "adapter")]
    cwd: Option<String>,
}

#[derive(Parser)]
#[command(name = "bay restore")]
struct Restore {
    point: String,
    #[arg(
        long,
        required_unless_present_any = ["include_session", "new_bay"],
        conflicts_with_all = ["include_session", "new_bay"]
    )]
    session_only: bool,
    #[arg(long, requires = "session_only")]
    ancestry: bool,
    #[arg(long, requires_all = ["session_only", "cwd"], value_parser = ["omp", "pi"])]
    adapter: Option<String>,
    #[arg(long, requires = "adapter")]
    cwd: Option<String>,
    #[arg(long)]
    include_session: bool,
    #[arg(long, conflicts_with = "include_session")]
    new_bay: Option<String>,
    #[command(flatten)]
    review: Review,
}

struct Custody<'a> {
    ws: &'a Path,
    cfg: &'a Config,
    key: Input,
    lease: File,
    path: PathBuf,
    external: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Operation {
    Verify,
    Create,
    Reset,
    Restore,
}

impl Operation {
    pub(crate) fn parse(args: &[String]) -> Option<Self> {
        let rest = &args[1..];
        match (args[0].as_str(), rest.first().map(String::as_str)) {
            ("checkpoint", Some("verify")) => Some(Self::Verify),
            ("checkpoint", Some("create")) if rest.iter().any(|s| s == "--include-session") => {
                Some(Self::Create)
            }
            ("checkpoint", Some("reset")) if rest.iter().any(|s| s == "--include-session") => {
                Some(Self::Reset)
            }
            ("restore", _)
                if rest.iter().any(|s| {
                    matches!(
                        s.as_str(),
                        "--session-only" | "--include-session" | "--new-bay"
                    ) || s.starts_with("--new-bay=")
                }) =>
            {
                Some(Self::Restore)
            }
            _ => None,
        }
    }

    fn busy(self, resource: &str) -> Error {
        let action = match self {
            Self::Verify => "checkpoint verify",
            Self::Create => "checkpoint create",
            Self::Reset => "checkpoint reset",
            Self::Restore => "session restore",
        };
        let next = match self {
            Self::Verify => {
                "[retry=read] Wait for the other operation to finish, then retry verification."
            }
            _ => "[retry=review] Check each workspace's state and preview again before confirming.",
        };
        Error::Refused(format!("{resource} busy: {action} did not run. {next}"))
    }

    pub(crate) fn registry_busy(self) -> Error {
        self.busy("[registry_busy] Registry")
    }

    // External-key exclusions and registry publication remain exclusive for
    // writes. Private managed imports select their registry lock after parsing.
    fn mode(self) -> store::DirectoryLock {
        match self {
            Self::Verify => store::DirectoryLock::Shared,
            _ => store::DirectoryLock::Exclusive,
        }
    }

    fn guards(
        self,
        root: &Path,
        ws: &Path,
        mode: store::DirectoryLock,
        verify: Option<&Verify>,
    ) -> Result<(File, runtime::Locks)> {
        let registry = mode.acquire(root).map_err(|e| match e {
            Error::Busy(_) => self.registry_busy(),
            other => other,
        })?;
        let guard = match (self, verify) {
            (Self::Verify, Some(opts)) => runtime::verification(ws, opts.key.is_some()),
            _ => runtime::offline(ws),
        }
        .map_err(|e| match e {
            Error::Busy(path) if path == ws => self.busy("[workspace_busy] Workspace"),
            Error::Busy(_) => self.busy("[source_busy] Live source"),
            Error::History(bay_history::Error::Filesystem(rustix::io::Errno::AGAIN)) => {
                self.busy("[history_busy] Checkpoint history")
            }
            other => other,
        })?;
        Ok((registry, guard))
    }

    pub(crate) fn run(self, root: &Path, ws: &Path, args: &[String]) -> Result<()> {
        if matches!(self, Self::Restore) {
            let opts = Restore::try_parse_from(args)?;
            return actions::output(&opts.reviewed(root, ws, None)?);
        }
        let verify = matches!(self, Self::Verify)
            .then(|| Verify::try_parse_from(&args[1..]))
            .transpose()?;
        let (registry, _guard) = self.guards(root, ws, self.mode(), verify.as_ref())?;
        let cfg = config::load(root, ws)?;
        require!(
            !cfg.barrier.private_kernel() || matches!(self, Self::Verify),
            "use a normal checkpoint to capture the stopped guest conversation"
        );
        if cfg.workspace.exchange {
            bay_reconcile::ensure_ready(ws)?;
        }
        let open = |path: Option<&Path>, ancestry| {
            Custody::acquire(root, ws, &cfg, &registry, path, ancestry, self)
        };
        match self {
            Self::Verify => {
                let opts = verify.expect("verification parsed before locking");
                if opts.key.is_none() && !opts.include_session {
                    require!(
                        !opts.ancestry && opts.adapter.is_none(),
                        "ancestry and adapter options require --include-session or --key"
                    );
                    if let Some(id) = opts.point {
                        bay_history::verify(ws, &id)?;
                        println!("verified {id}");
                        return Ok(());
                    }
                    let count = bay_history::verify_all(ws)?;
                    return actions::output(&serde_json::json!({
                        "workspace":cfg.id, "verified_points":count
                    }));
                }
                let custody = open(opts.key.as_deref(), opts.ancestry)?;
                let managed = (opts.all && opts.include_session && custody.external)
                    .then(|| open(opts.managed_key.as_deref(), opts.ancestry))
                    .transpose()?;
                let mut assignments = std::collections::BTreeMap::new();
                let mut backups = std::collections::BTreeMap::new();
                for mapping in &opts.point_key {
                    let (point, file) = mapping
                        .split_once('=')
                        .filter(|(point, file)| !point.is_empty() && !file.is_empty())
                        .ok_or_else(|| Error::Refused("expected --point-key POINT=FILE".into()))?;
                    // Path equality ignores trailing separators. Validate each exact spelling.
                    require!(
                        assignments.insert(point, file).is_none(),
                        "duplicate checkpoint key assignment"
                    );
                    if let std::collections::btree_map::Entry::Vacant(entry) = backups.entry(file) {
                        entry.insert(open(Some(Path::new(file)), opts.ancestry)?);
                    }
                }
                custody.verify(&opts, managed.as_ref(), assignments, &backups)
            }
            Self::Reset => {
                let opts = Reset::try_parse_from(&args[1..])?;
                let paired = cfg.workspace.source.is_some() && cfg.workspace.original().is_none();
                require!(
                    opts.review.key.is_some(),
                    "explicit session reset requires --key; use checkpoint reset for managed capture"
                );
                open(opts.review.key.as_deref(), false)?.capture(&opts.review, paired, None, true)
            }
            Self::Create => {
                let opts = Create::try_parse_from(&args[1..])?;
                let paired = opts.scope == "paired";
                require!(
                    opts.quiesced || (!paired && cfg.workspace.original().is_none()),
                    "stop external writers and pass --quiesced for host reads"
                );
                require!(
                    opts.review.key.is_some(),
                    "explicit session capture requires --key; use checkpoint for managed capture"
                );
                open(opts.review.key.as_deref(), false)?.capture(
                    &opts.review,
                    paired,
                    opts.name.as_deref(),
                    false,
                )
            }
            Self::Restore => unreachable!("parsed before locking"),
        }
    }
}

#[derive(serde::Serialize)]
pub(crate) struct JournalReview<'a> {
    pub checkpoint: &'a str,
    pub adapter: &'static str,
    pub recorded_stop_reason: Option<&'static str>,
    pub inventory: serde_json::Value,
    outcome: &'static str,
    changed_files: &'static str,
}

/// Inspect one managed package. Never consult current journals, mint an
/// import ID, or run recovery as a side effect of browsing.
pub(crate) fn journal<'a>(
    root: &Path,
    ws: &Path,
    id: &'a str,
    generation: Option<u64>,
    selected: Option<&bay_history::Point>,
    context: Option<(&str, &str)>,
) -> Result<JournalReview<'a>> {
    let registry = store::DirectoryLock::Shared.acquire(root)?;
    let _guard = runtime::inspect_stopped(ws)?;
    let cfg = config::load(root, ws)?;
    require!(
        generation.is_none_or(|g| g == cfg.generation),
        "Workspace changed; review again"
    );
    let ciphertext = match selected {
        Some(point) => {
            require!(
                point.id == id && point.workspace == cfg.id.to_string() && point.session,
                "Select a checkpoint with a saved conversation"
            );
            point.selected_session(ws)?
        }
        None => bay_history::session_bytes(ws, id)?,
    };
    require!(
        automatic::managed(&ciphertext),
        "Use checkpoint verify with the external key for this conversation"
    );
    let (kind, cwd) = adapter(&cfg, None, context.map(|v| v.0), context.map(|v| v.1))?;
    let custody = Custody::acquire(root, ws, &cfg, &registry, None, false, Operation::Verify)?;
    let data = automatic::open(&custody.path, &cfg.id.to_string(), kind, &cwd, &ciphertext)?;
    let (inventory, recorded_stop_reason) = bay_entry::snapshot_inspection(&data, kind, &cwd)?;
    custody.check()?;
    Ok(JournalReview {
        checkpoint: id,
        adapter: kind,
        recorded_stop_reason,
        inventory,
        outcome: "unknown",
        changed_files: "not_checked",
    })
}

impl Restore {
    fn reviewed(
        &self,
        root: &Path,
        ws: &Path,
        point: Option<&bay_history::Point>,
    ) -> Result<serde_json::Value> {
        // A managed session-only import publishes exclusively into this Bay's
        // private home. Never infer that scope from raw argv or a preview.
        let mode = if self.session_only
            && self.review.key.is_none()
            && !self.ancestry
            && self.new_bay.is_none()
            && !self.include_session
        {
            store::DirectoryLock::Shared
        } else {
            store::DirectoryLock::Exclusive
        };
        let (registry, _guard) = Operation::Restore.guards(root, ws, mode, None)?;
        let cfg = config::load(root, ws)?;
        if cfg.workspace.exchange {
            bay_reconcile::ensure_ready(ws)?;
        }
        let custody = Custody::acquire(
            root,
            ws,
            &cfg,
            &registry,
            self.review.key.as_deref(),
            self.ancestry,
            Operation::Restore,
        )?;
        custody.restore(self, point)
    }
}

pub(crate) fn interactive(
    root: &Path,
    ws: &Path,
    point: &bay_history::Point,
    files: bool,
    fork: Option<&str>,
    confirm: Option<&str>,
) -> Result<serde_json::Value> {
    let request = Restore {
        point: point.id.clone(),
        session_only: !files && fork.is_none(),
        include_session: files,
        new_bay: fork.map(str::to_owned),
        ancestry: false,
        adapter: None,
        cwd: None,
        review: Review {
            key: None,
            dry_run: confirm.is_none(),
            confirm: confirm.map(str::to_owned),
        },
    };
    request.reviewed(root, ws, Some(point))
}

impl<'a> Custody<'a> {
    fn acquire(
        root: &Path,
        ws: &'a Path,
        cfg: &'a Config,
        registry: &File,
        requested: Option<&Path>,
        ancestry: bool,
        op: Operation,
    ) -> Result<Self> {
        let (key, path, managed) = match requested {
            Some(path) => {
                let key =
                    Input::inspect_with(root, registry, path, op.mode()).map_err(|e| match e {
                        Error::Busy(_) => op.busy("[profiles_busy] Profile catalog"),
                        other => other,
                    })?;
                (key, path.to_path_buf(), None)
            }
            None => {
                let source = if ancestry {
                    let old = crate::fork::ancestor(ws)?;
                    uuid::Uuid::parse_str(old.file_name().unwrap().to_str().unwrap())
                        .map_err(|_| Error::Refused("invalid ancestor".into()))?
                } else {
                    cfg.id
                };
                let path = keys::path(root, source, false).map_err(|_| {
                    Error::Refused("No local conversation key; supply --key on the CLI".into())
                })?;
                (Input::managed(&path)?, path, Some(source))
            }
        };
        require!(key.stamp.len == 32, "expected a 32-byte Bay recovery key");
        let lease = key.reader()?;
        if let Some(id) = managed {
            keys::Identity::inspect(root, id, &lease)?;
        }
        Ok(Self {
            ws,
            cfg,
            key,
            lease,
            path,
            external: requested.is_some(),
        })
    }
    fn context(source: &str, kind: &str, cwd: &str, operation: &str) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "bay-session-v1",
            source,
            kind,
            cwd,
            operation,
        ))?)
    }

    fn check(&self) -> Result<()> {
        self.key.check_reader(&self.lease)?;
        self.key.check(&self.path)
    }

    fn decrypt(
        &self,
        source: &str,
        kind: &str,
        cwd: &str,
        operation: &str,
        sealed: &[u8],
    ) -> Result<Vec<u8>> {
        if automatic::managed(sealed) {
            return automatic::open(&self.path, source, kind, cwd, sealed);
        }
        require!(
            self.external,
            "External conversation key required; use --key on the CLI"
        );
        let context = Self::context(source, kind, cwd, operation)?;
        Ok(bay_transfer::open_session(&self.path, &context, sealed)?)
    }

    fn capture(
        &self,
        request: &Review,
        paired: bool,
        name: Option<&str>,
        reset: bool,
    ) -> Result<()> {
        let cfg = self.cfg;
        let ws = self.ws;
        let host = if paired {
            require!(
                cfg.workspace.exchange && cfg.workspace.original().is_none(),
                "paired capture needs an exchange-enabled Draft"
            );
            Some(
                cfg.workspace
                    .source
                    .as_deref()
                    .ok_or_else(|| Error::Refused("missing host source".into()))?,
            )
        } else {
            None
        };
        let pair = host
            .map(|path| bay_reconcile::comparison_base(ws, path))
            .transpose()?;
        let base = pair
            .as_ref()
            .map(|(_, generation, digest)| (generation, digest));
        let kind = &cfg.entry.kind;
        let cwd = cfg.entry.path()?;
        let id = bay_entry::selected(ws, kind)?.ok_or_else(|| {
            Error::Refused("select a saved conversation with bay entry select first".into())
        })?;
        let snapshot = || {
            bay_entry::snapshot_with_options(
                ws,
                kind,
                &id,
                &cwd,
                cfg.checkpoints.include_attachments,
                cfg.checkpoints.include_private_notes,
            )
        };
        let data = snapshot()?;
        let (review, retention, retiring) = if reset && request.confirm.is_some() {
            (bay_history::review_reset(ws, host)?, None, None)
        } else if reset {
            let impact = bay_history::reset_impact(ws, host)?;
            let retiring = json!({"points":impact.points,"changes":impact.changes,
                "host_matches":impact.host_matches,"retiring_bytes":impact.retiring_bytes,
                "preserved_receipts":impact.receipts});
            (impact.review, None, Some(retiring))
        } else {
            (
                bay_history::review_session(ws, host)?,
                Some(bay_history::next_save(ws, cfg.checkpoints.limit())?),
                None,
            )
        };
        let folder = ws.join("history");
        let space = bay_history::capacity(&folder)?;
        space.check_write(data.len() as u64)?;
        let checksum: [u8; 32] = Sha256::digest(&data).into();
        let hash = actions::review_id(
            cfg,
            if reset {
                "session-reset-v1"
            } else {
                "session-save-v1"
            },
            (
                &review,
                base,
                host,
                name,
                &id,
                checksum,
                &self.key.stamp,
                &retention,
                space.low(),
            ),
        )?;
        self.check()?;
        let Some(approval) = &request.confirm else {
            let scope = if paired { "paired" } else { "workspace" };
            let effect = if reset {
                "Discard ALL retained checkpoints, including previous encrypted sessions and the protected point. Back up first. Replace them with one protected Beginning from current files and the selected conversation. Only the conversation is encrypted. Keep the key separately. Confirming accepts any low-space warning."
            } else {
                "Save project files plus the selected private conversation. Transcripts can contain secrets. Only the conversation component is encrypted. Keep the key separately. Confirming accepts any low-space warning."
            };
            return actions::output(
                &json!({"plan_id":hash,"workspace":cfg.id,"scope":scope,"name":name,"host":host,"comparison":base,"capture":review,"retention":retention,"reset":retiring,
                "session":{"adapter":kind,"id":id,"bytes":data.len(),"cwd":cwd,"inventory":bay_entry::snapshot_summary(&data)?},
                "storage":{"low":space.low(),"available_bytes":space.available_bytes,"available_inodes":space.available_inodes},
                "effect":effect}),
            );
        };
        require!(
            approval == &hash,
            "session, key, project or history changed; preview again"
        );
        let operation = match base {
            Some((generation, digest)) => format!("session:paired:{generation}:{digest}:{hash}"),
            None => format!("session:workspace:{hash}"),
        };
        let context = Self::context(&cfg.id.to_string(), kind, &cwd, &operation)?;
        let encrypted = bay_transfer::seal_session(&self.path, &context, &data)?;
        require!(
            bay_transfer::open_session(&self.path, &context, &encrypted)? == data,
            "encrypted session verification failed"
        );
        require!(snapshot()? == data, "conversation changed during capture");
        self.check()?;
        if space.low() {
            actions::warn_space(&folder, space);
        }
        if reset {
            let result =
                bay_history::reset_with_session(ws, host, &review, &operation, &encrypted)?;
            println!("origin");
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr().lock(),
                "{}",
                actions::reset_result(&result)
            );
        } else {
            let point = bay_history::save_session(
                ws,
                host,
                &review,
                &operation,
                name,
                cfg.checkpoints.limit(),
                &encrypted,
            )?;
            println!("{point}");
        }
        actions::after_save(&folder);
        Ok(())
    }
}

pub(super) fn adapter(
    cfg: &Config,
    old: Option<&Path>,
    adapter: Option<&str>,
    cwd: Option<&str>,
) -> Result<(&'static str, String)> {
    // The archived entry supplies only format and working directory. Never
    // adopt the source's command, selection, identity or permissions.
    #[derive(serde::Deserialize)]
    struct Archived {
        entry: config::Entry,
    }
    // A shell migration can retire the original adapter. Operator-supplied
    // hints must authenticate against the saved context, never change it.
    let saved;
    let entry = if let (Some(kind), Some(cwd)) = (adapter, cwd) {
        saved = config::Entry {
            kind: kind.to_owned(),
            cwd: cwd.to_owned(),
            argv: Vec::new(),
        };
        &saved
    } else if let Some(source) = old {
        saved = toml::from_str::<Archived>(&store::read(&source.join("bay.lock"))?)?.entry;
        &saved
    } else {
        &cfg.entry
    };
    let kind = match entry.kind.as_str() {
        "omp" => "omp",
        "pi" => "pi",
        _ => {
            return Err(Error::Refused(
                "supply the original --adapter omp|pi and --cwd project:/PATH".into(),
            ));
        }
    };
    Ok((kind, entry.path()?))
}

impl Custody<'_> {
    fn verify(
        &self,
        opts: &Verify,
        managed: Option<&Custody<'_>>,
        mut assignments: std::collections::BTreeMap<&str, &str>,
        backups: &std::collections::BTreeMap<&str, Custody<'_>>,
    ) -> Result<()> {
        let old = opts
            .ancestry
            .then(|| crate::fork::ancestor(self.ws))
            .transpose()?;
        let source = old.as_deref().unwrap_or(self.ws);
        let (kind, cwd) = adapter(
            self.cfg,
            old.as_deref(),
            opts.adapter.as_deref(),
            opts.cwd.as_deref(),
        )?;
        // Never silently substitute a local key for a supplied recovery key.
        // Mixed custody is opt-in, and still requires both keys to validate.
        let mut checked_external = false;
        let mut checked_managed = false;
        let (points, sessions) = bay_history::verify_sessions(
            source,
            opts.point.as_deref(),
            &mut |point, workspace, operation, sealed| -> Result<()> {
                let key = if let Some(path) = assignments.remove(point) {
                    &backups[path]
                } else if let Some(key) = managed.filter(|_| automatic::managed(sealed)) {
                    checked_managed = true;
                    key
                } else {
                    checked_external = true;
                    self
                };
                let data = key.decrypt(workspace, kind, &cwd, operation, sealed)?;
                bay_entry::inspect_snapshot(&data, kind, &cwd)?;
                Ok(())
            },
        )?;
        require!(
            assignments.is_empty(),
            "point key did not match a retained conversation"
        );
        require!(
            backups.is_empty() || checked_external,
            "no conversation used the default --key"
        );
        for backup in backups.values() {
            backup.check()?;
        }
        if let Some(key) = managed {
            require!(
                checked_external && checked_managed,
                "expected both managed and externally keyed sessions; verify with --key alone"
            );
            key.check()?;
        }
        self.check()?;
        actions::output(
            &json!({"workspace": self.cfg.id, "source": source.file_name().unwrap().to_str(),
            "verified_points": points, "verified_sessions": sessions}),
        )
    }

    fn restore(
        &self,
        opts: &Restore,
        expected: Option<&bay_history::Point>,
    ) -> Result<serde_json::Value> {
        let cfg = self.cfg;
        let ws = self.ws;
        let old = opts
            .ancestry
            .then(|| crate::fork::ancestor(ws))
            .transpose()?;
        let source = old.as_deref().unwrap_or(ws);
        let (kind, cwd) = adapter(
            self.cfg,
            old.as_deref(),
            opts.adapter.as_deref(),
            opts.cwd.as_deref(),
        )?;
        require!(
            !cfg.barrier.private_kernel() || opts.new_bay.is_none(),
            "guest conversation forks require migration to a host-managed barrier"
        );
        let point = bay_history::list(source)?
            .into_iter()
            .find(|p| p.id == opts.point && p.session)
            .ok_or_else(|| Error::Refused("no retained conversation at this checkpoint".into()))?;
        require!(
            expected.is_none_or(|selected| selected.manifest_sha256 == point.manifest_sha256
                && selected.protected == point.protected),
            "Checkpoint changed; reload History"
        );
        let operation = point.operation.as_deref().unwrap_or_default();
        let ciphertext = point.selected_session(source)?;
        let data = self.decrypt(&point.workspace, kind, &cwd, operation, &ciphertext)?;
        let id = bay_entry::inspect_snapshot(&data, kind, &cwd)?;
        self.check()?;
        let root = ws.parent().unwrap().parent().unwrap();
        if let Some(name) = &opts.new_bay {
            crate::workspace::unique(root, name, None)?;
            config::isolated(root, cfg.id, name)?;
            bay_history::verify(ws, &point.id)?;
        }
        let files = opts
            .include_session
            .then(|| actions::RestoreReview::restore(ws, cfg, &point.id, None))
            .transpose()?;
        let current = if cfg.barrier.private_kernel() {
            bay_entry::guest_selected(ws, kind, &cwd)?
        } else {
            bay_entry::selected(ws, kind)?
        };
        let hash = actions::review_id(
            cfg,
            "session-restore-v1",
            (
                &point.manifest_sha256,
                point.protected,
                &opts.new_bay,
                &self.key.stamp,
                &current,
                files.as_ref().map(|f| &f.plan_id),
            ),
        )?;
        // A repeated confirmation can never allocate a second conversation.
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&Sha256::digest(hash.as_bytes())[..16]);
        let new_id = uuid::Builder::from_random_bytes(bytes)
            .into_uuid()
            .to_string();
        let replace = files
            .as_ref()
            .is_some_and(|review| review.changes.before_sha256 != review.changes.after_sha256);
        let import_error = |error| match error {
            bay_entry::Error::Collision => {
                let inspect = cfg.checkpoints.include_session
                    && cfg.entry.kind == kind
                    && cfg.entry.path().is_ok_and(|path| path == cwd);
                let mut guidance = if cfg.barrier.private_kernel() {
                    format!("Guest selection: {}", current.as_deref().unwrap_or("none"))
                } else {
                    format!("Check selection: bay entry status --id {}", cfg.id)
                };
                if inspect {
                    guidance.push_str(&format!(
                        "\nInspect: bay entry inspect {new_id} --id {}",
                        cfg.id
                    ));
                }
                Error::ImportOccupied {
                    id: new_id.clone(),
                    guidance,
                    inspect,
                }
            }
            other => Error::Session(other),
        };
        let Some(approval) = &opts.review.confirm else {
            let effect = if opts.new_bay.is_some() {
                "Create a separate offline Draft with a shell and a fresh selected conversation. No host binding, credentials, tools, grants or previous history. The source is unchanged."
            } else if files.is_none() {
                "Import a new plaintext conversation in private home. Existing conversations and selection stay unchanged. No workspace or host files will change."
            } else if !replace {
                "Import a new plaintext conversation into private home without selecting it. Project files already match. No file replacement or new Undo receipt."
            } else {
                "Import a new plaintext conversation into private home without selecting it. Existing conversations remain. If requested, restore files second; the new conversation remains if that restore fails."
            };
            let (inventory, recorded_stop_reason) = if opts.new_bay.is_some() {
                bay_entry::snapshot_inspection(&data, kind, &cwd)?
            } else {
                bay_entry::preview_import(ws, &data, kind, &cwd, &new_id).map_err(import_error)?
            };
            return Ok(
                json!({"plan_id":hash,"workspace":cfg.id,"point":point.id,"adapter":kind,"conversation":id,"bytes":data.len(),"new_id":new_id,"selected":current,
                "inventory":inventory,"recorded_stop_reason":recorded_stop_reason,"source":point.workspace,"cwd":cwd,
                "files":files.as_ref().map(|r| &r.changes),"before_save":files.as_ref().and_then(|r| r.before_save.as_ref()),"original":files.as_ref().and_then(|_|cfg.workspace.original()),
                "effect":effect,"fork_name":opts.new_bay}),
            );
        };
        require!(
            approval == &hash,
            "session restore review changed; preview again"
        );
        if let Some(name) = &opts.new_bay {
            let fork = branch::publish(ws, cfg, &point, name, &data, &new_id)?;
            return Ok(json!({"fork":fork,"imported":new_id,"selected":new_id}));
        }
        let capture = files
            .as_ref()
            .map(|review| actions::restore_capture(ws, cfg, review));
        bay_entry::import_snapshot(ws, &data, kind, &cwd, &new_id).map_err(import_error)?;
        if let Some(files) = files {
            bay_history::restore_reviewed(
                ws,
                &point.id,
                &files.changes,
                actions::restore_policy(cfg, capture.as_ref().unwrap()),
            )
            .map_err(|error| {
                Error::Refused(format!(
                    "Imported conversation {new_id}; project restore failed: {error}"
                ))
            })?;
        }
        Ok(json!({"imported":new_id,"selected":current,"files_restored":replace}))
    }
}
