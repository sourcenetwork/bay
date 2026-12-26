pub(crate) mod adoption;
mod picker;
use crate::{
    Result,
    config::{self, Config, Workspace},
    store,
};
use clap::Parser;
use serde::Serialize;
use std::{
    fs::File,
    io::{self, IsTerminal, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "bay enroll",
    about = "Create a Draft or explicitly edit the original with --live. Includes ignored and untracked files."
)]
struct Enroll {
    name: String,
    #[arg(long, requires = "quiesced", conflicts_with = "empty")]
    from: Option<PathBuf>,
    #[arg(long, required_unless_present = "from")]
    empty: bool,
    /// Confirm that other writers are paused while Bay captures the original.
    #[arg(long)]
    quiesced: bool,
    #[arg(long)]
    bind: Option<PathBuf>,
    /// Permit reviewed Apply and Absorb between this Draft and its source; never auto-sync.
    #[arg(long, requires = "from")]
    allow_exchange: bool,
    #[arg(long,requires="from",conflicts_with_all=["allow_exchange","bind","oci","barrier"])]
    live: bool,
    #[arg(long,value_parser=["process","container","gvisor"])]
    barrier: Option<String>,
    #[arg(long)]
    profile: Vec<String>,
    #[arg(long)]
    network: Option<String>,
    #[arg(
        long,
        help = "Run an imported OCI manifest digest with a private, offline /usr"
    )]
    oci: Option<String>,
    #[arg(long)]
    entry: Option<String>,
    #[arg(long)]
    omp_binary: Option<PathBuf>,
    #[arg(long)]
    pi_binary: Option<PathBuf>,
    #[arg(long)]
    gents_binary: Option<PathBuf>,
    #[arg(long)]
    yes: bool,
    #[arg(short = 'n', long, conflicts_with = "yes")]
    dry_run: bool,
    #[arg(long, requires_all = ["from", "dry_run"], conflicts_with_all = ["yes", "confirm", "empty"],
        help = "List escaped source paths, types, modes and sizes on stdout during preview")]
    inventory: bool,
    #[arg(long, conflicts_with_all = ["dry_run", "yes"], help = "Create only the reviewed enrollment; repeat all source and settings flags")]
    confirm: Option<String>,
    #[arg(last = true, requires = "entry")]
    argv: Vec<String>,
}

pub(crate) fn path(root: &Path, p: &Path) -> Result<PathBuf> {
    let abs = p.canonicalize()?;
    require!(
        abs.is_dir()
            && !abs.starts_with(root)
            && !root.starts_with(&abs)
            && abs.parent().is_some()
            && crate::vault::backing(root).is_none_or(|cipher| !abs.starts_with(cipher)),
        "project and Bay state must be separate directories"
    );
    if let Some(home) = std::env::var_os("HOME") {
        require!(
            !Path::new(&home).starts_with(&abs),
            "cannot enroll the host home or its ancestor"
        );
    }
    Ok(abs)
}

pub(crate) fn prompt(label: &str) -> Result<String> {
    require!(
        io::stdin().is_terminal() && io::stderr().is_terminal(),
        "interactive terminal required"
    );
    eprint!("{label}");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

fn folder_label(folder: &Path) -> String {
    let mut name = String::new();
    for byte in folder.file_name().unwrap_or_default().as_encoded_bytes() {
        let c = byte.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || b"._-".contains(&c) {
            name.push(char::from(c));
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let stem = name.trim_matches(['.', '-', '_']);
    let mut label = if stem.is_empty() {
        "project".to_owned()
    } else if stem.as_bytes()[0].is_ascii_digit() || Uuid::parse_str(stem).is_ok() {
        format!("project-{stem}")
    } else {
        stem.to_owned()
    };
    label.truncate(64);
    label
}

fn suggested_name(root: &Path, folder: &Path) -> Result<String> {
    let mut used = std::collections::HashSet::new();
    for ws in store::workspaces(root)? {
        used.insert(config::load(root, &ws)?.name);
    }
    let projects = root.join("projects");
    let stem = folder_label(folder);
    let mut label = stem.clone();
    let mut next = 2u64;
    while used.contains(&label) || projects.join(format!("{label}.json")).try_exists()? {
        let suffix = format!("-{next}");
        label.clear();
        label.push_str(&stem[..stem.len().min(64 - suffix.len())]);
        label.push_str(&suffix);
        next += 1;
    }
    Ok(label)
}

pub(crate) fn wizard(root: &Path) -> Result<()> {
    let Some(id) = guided_folder(root, false)? else {
        return Ok(());
    };
    crate::dispatch(
        root,
        vec!["open".into(), "--id".into(), id.to_string()],
        false,
    )
}

/// Review and register only. The console must not launch the configured
/// command merely because an operator approved copying a folder.
pub(crate) fn guided_folder(root: &Path, console: bool) -> Result<Option<Uuid>> {
    require!(
        root.join("workspaces").try_exists()?,
        "workspace storage unavailable; check the registry before creating a Draft"
    );
    let folder = std::env::current_dir()?;
    let suggestion = suggested_name(root, &folder)?;
    if let Some(mut ui) = picker::Picker::begin(!console)? {
        let Some(name) = ui.name(root, Some(&folder), suggestion)? else {
            return Ok(None);
        };
        let Some(mode) = ui.mode()? else {
            return Ok(None);
        };
        let mut opt = Enroll::try_parse_from(["enroll", &name, "--from", ".", "--quiesced"])?;
        opt.live = mode == picker::Mode::Live;
        opt.allow_exchange = mode == picker::Mode::Exchange;
        return create(root, opt, true, Some(ui));
    }
    let kind = if console { "workspace" } else { "Draft" };
    let name = prompt(&format!(
        "Unbound folder {folder:?} · review a new {kind}\nType . for {suggestion}, or enter a name (blank cancels)\nName: "
    ))?;
    if name.is_empty() {
        return Ok(None);
    }
    let name = if name == "." { suggestion } else { name };
    let mut args = vec![
        "enroll".into(),
        name,
        "--from".into(),
        ".".into(),
        "--quiesced".into(),
    ];
    if console {
        let choice = prompt(
            "Stop external writers. Beginning includes .git, ignored and untracked files.\n\
             copy      Draft Mode - Copy Workspace. No host exchange.\n\
             exchange  Draft Mode - Copy Workspace. Review Apply and Absorb separately.\n\
             live      Live Mode - Original Workspace. Edits and deletions immediately affect the host. Offline only.\n\
             Choose copy, exchange or live (blank cancels): ",
        )?;
        match choice.as_str() {
            "copy" => (),
            "exchange" => args.push("--allow-exchange".into()),
            "live" => args.push("--live".into()),
            _ => return Ok(None),
        }
    } else if prompt(
        "Copy this folder including .git, ignored and untracked files? Stop all external writers first. Type copy: ",
    )? != "copy"
    {
        return Ok(None);
    }
    create(root, Enroll::try_parse_from(args)?, true, None)
}

pub(crate) fn guided_empty(root: &Path) -> Result<Option<Uuid>> {
    if let Some(mut ui) = picker::Picker::begin(false)? {
        let Some(name) = ui.name(root, None, suggested_name(root, Path::new("project"))?)? else {
            return Ok(None);
        };
        return create(
            root,
            Enroll::try_parse_from(["enroll", &name, "--empty"])?,
            false,
            Some(ui),
        );
    }
    let name = prompt(
        "Empty Draft · no folder copied or bound. Open by name or UUID.\nName (blank cancels): ",
    )?;
    if name.is_empty() {
        return Ok(None);
    }
    create(
        root,
        Enroll::try_parse_from(["enroll", &name, "--empty"])?,
        false,
        None,
    )
}

struct ReviewedTool {
    name: &'static str,
    path: PathBuf,
    input: File,
    digest: String,
}

impl ReviewedTool {
    fn stage(self, root: &Path, ws: &Path) -> Result<()> {
        let held = self.input.metadata()?;
        let current = self.path.symlink_metadata()?;
        require!(
            held.dev() == current.dev() && held.ino() == current.ino(),
            "executable replaced during enrollment; review again"
        );
        let tools = ws.join("tools");
        store::dir(&tools)?;
        let objects = root.join("tool-store");
        store::dir(&objects)?;
        bay_sandbox::tools::stage(&objects, &tools, self.name, self.input, &self.digest)?;
        File::open(tools)?.sync_all()?;
        Ok(())
    }
}

pub(crate) fn unique(root: &Path, name: &str, except: Option<Uuid>) -> Result<()> {
    require!(
        !root
            .join("projects")
            .join(format!("{name}.json"))
            .try_exists()?,
        "name already belongs to a VM"
    );
    for ws in store::workspaces(root)? {
        let config = config::load(root, &ws)?;
        require!(
            config.name != name || Some(config.id) == except,
            "workspace name already in use"
        );
    }
    Ok(())
}

#[derive(Serialize)]
struct Request<'a> {
    schema: u32,
    id: Uuid,
    name: String,
    profiles: Option<Vec<String>>,
    network: Option<config::Network>,
    barrier: Option<config::Barrier>,
    entry: Option<config::Entry>,
    workspace: &'a Workspace,
}

pub(crate) fn check_overlap(
    root: &Path,
    workspace: &Workspace,
    except: Option<Uuid>,
) -> Result<()> {
    let Some(src) = workspace.source.as_deref() else {
        return Ok(());
    };
    for other in store::workspaces(root)? {
        let cfg = config::load(root, &other)?;
        if Some(cfg.id) == except {
            continue;
        }
        let existing = cfg.workspace;
        if let Some(target) = existing.source.as_deref() {
            require!(
                (workspace.original().is_none() && existing.original().is_none())
                    || (!src.starts_with(target) && !target.starts_with(src)),
                "source overlaps a Live workspace; use a separate directory"
            );
        }
    }
    Ok(())
}

pub(crate) fn enroll(root: &Path, args: &[String]) -> Result<Option<Uuid>> {
    create(root, Enroll::try_parse_from(args)?, false, None)
}

fn review_source(
    src: &Path,
    inventory: bool,
    out: &mut dyn Write,
) -> Result<bay_history::SeedReview> {
    let mut hints = Vec::new();
    const LIMIT: usize = 8;
    let mut count = 0;
    let mut nested = 0;
    let mut list = inventory.then(|| io::BufWriter::new(io::stdout().lock()));
    let seed = bay_history::review_seed(
        src,
        list.as_mut().map(|out| out as &mut dyn Write),
        &mut |path| {
            if let Some(below_root) = crate::portable::project_input(path) {
                nested += usize::from(below_root);
                if !below_root || nested <= LIMIT {
                    hints.push(format!(
                        "Inspect project input: {} (not trusted Bay policy; tools may load it)",
                        path.escape_default()
                    ));
                }
            }
            let leaf = path.rsplit('/').next().unwrap();
            if matches!(
                leaf,
                ".env"
                    | ".netrc"
                    | ".npmrc"
                    | ".pypirc"
                    | ".git-credentials"
                    | ".ssh"
                    | ".aws"
                    | ".gnupg"
                    | ".kube"
                    | "id_rsa"
                    | "id_ed25519"
                    | "credentials.json"
                    | "auth.json"
            ) || leaf.starts_with(".env.")
                || leaf.ends_with(".pem")
                || leaf.ends_with(".key")
            {
                count += 1;
                if count <= LIMIT {
                    hints.push(format!(
                        "Check possible private input: {}",
                        path.escape_default()
                    ));
                }
            }
        },
    )?;
    for hint in hints {
        writeln!(out, "{hint}")?;
    }
    if nested > LIMIT {
        writeln!(
            out,
            "{} more nested project inputs. Review the full inventory.",
            nested - LIMIT
        )?;
    }
    if count > LIMIT {
        writeln!(
            out,
            "{} more possible private inputs. Review the full inventory.",
            count - LIMIT
        )?;
    }
    if count > 0 {
        writeln!(
            out,
            "These names are hints only. Remove private data first: workspace files are visible to the agent and retained in Beginning."
        )?;
    }
    Ok(seed)
}

fn approve_source(source: Option<(&Path, &bay_history::SeedReview)>) -> Result<bool> {
    if source.is_some() {
        eprintln!("Type files to list all paths before approval. Blank cancels.");
    }
    loop {
        let answer = prompt("Type create to approve: ")?;
        match (answer.as_str(), source) {
            ("files", Some((path, reviewed))) => {
                eprintln!("Kind · mode · logical bytes · escaped path");
                let mut output = io::BufWriter::new(io::stderr().lock());
                let listed = bay_history::review_seed(path, Some(&mut output), &mut |_| {})?;
                require!(
                    &listed == reviewed,
                    "source changed during enrollment; review again"
                );
            }
            ("create", _) => return Ok(true),
            _ => return Ok(false),
        }
    }
}

pub(crate) fn enrollment_id(confirmation: Option<&str>) -> Result<Uuid> {
    let Some(value) = confirmation else {
        return Ok(Uuid::new_v4());
    };
    let id = value
        .split_once(':')
        .and_then(|(id, _)| Uuid::parse_str(id).ok())
        .ok_or_else(|| crate::Error::Refused("invalid enrollment review; run -n again".into()))?;
    require!(id.get_version_num() == 4, "invalid enrollment identity");
    Ok(id)
}

fn enrollment_review(
    locked: &Config,
    storage: &File,
    seed: Option<&bay_history::SeedReview>,
    tools: &[ReviewedTool],
    low: bool,
) -> Result<String> {
    let meta = storage.metadata()?;
    let binaries: Vec<_> = tools
        .iter()
        .map(|tool| (tool.name, &tool.path, &tool.digest))
        .collect();
    let hash = config::digest(&(
        "enroll-v5",
        meta.dev(),
        meta.ino(),
        locked,
        seed,
        binaries,
        low,
    ))?;
    Ok(format!("{}:{hash}", locked.id))
}

fn review_access(root: &Path, cfg: &Config, out: &mut dyn Write) -> Result<()> {
    let project = if cfg.workspace.original().is_some() {
        "original folder; writes immediately affect the host"
    } else if cfg.workspace.exchange {
        "private copy; Apply requires separate host approval"
    } else if cfg.workspace.source.is_some() {
        "private copy; host exchange disabled"
    } else {
        "empty private project; host exchange disabled"
    };
    writeln!(
        out,
        "Writable: /work/repo ({project}), /home/dev (private), /tmp (temporary)"
    )?;
    if cfg.network.mode == "restricted" {
        writeln!(
            out,
            "Network: Restricted starts without routes. Review each credential-free endpoint; model prompts can disclose code. No direct Internet or brokered push."
        )?;
    } else if cfg.network.mode == "balanced" {
        writeln!(
            out,
            "Network: Balanced starts without service grants. No direct Internet access."
        )?;
    } else {
        writeln!(out, "Network: Off. No external routes.")?;
    }
    if let Some(routes) = cfg.network.required.as_ref().filter(|r| !r.is_empty()) {
        writeln!(
            out,
            "Required before launch (not granted): {}",
            routes.join(", ")
        )?;
    }
    writeln!(
        out,
        "Recovery: Bay verifies Beginning before publishing. Project checkpoints do not back up the private home."
    )?;
    if !cfg.pins.is_empty() {
        writeln!(
            out,
            "Profile files readable by the workload (seed = initial copy; managed = checked on cold start):"
        )?;
        bay_profiles::review_home(root, &cfg.pins, out)?;
    }
    Ok(())
}

fn create(
    root: &Path,
    opt: Enroll,
    first_open: bool,
    ui: Option<picker::Picker>,
) -> Result<Option<Uuid>> {
    let base = root.join("workspaces");
    store::private(&base)?;
    let storage = File::open(&base)?;
    let source = opt.from.as_ref().map(|p| path(root, p)).transpose()?;
    let binding = opt
        .bind
        .as_ref()
        .map(|p| path(root, p))
        .transpose()?
        .or_else(|| source.clone());
    let workspace = Workspace {
        mode: if opt.live { "original" } else { "copy" }.into(),
        seed: if opt.live {
            "original"
        } else if source.is_some() {
            "copy"
        } else {
            "empty"
        }
        .into(),
        source,
        binding,
        exchange: opt.allow_exchange,
    };
    let barrier = opt
        .barrier
        .or_else(|| opt.oci.as_ref().map(|_| "container".into()));
    require!(
        barrier.as_deref().is_some_and(|kind| kind != "process") == opt.oci.is_some(),
        "container and gvisor require --oci; process takes no image"
    );
    let id = enrollment_id(opt.confirm.as_deref())?;
    let text = toml::to_string_pretty(&Request {
        schema: 1,
        id,
        name: opt.name,
        profiles: (!opt.profile.is_empty()).then_some(opt.profile),
        network: opt
            .network
            .or_else(|| (opt.live || opt.oci.is_some()).then(|| "off".into()))
            .map(|mode| config::Network {
                required: (mode == "off").then(Vec::new),
                mode,
            }),
        barrier: barrier.map(|kind| config::Barrier {
            kind,
            image: opt.oci,
            inventory: None,
        }),
        entry: opt.entry.map(|kind| config::Entry {
            kind,
            argv: opt.argv,
            cwd: "project:/".into(),
        }),
        workspace: &workspace,
    })?;
    let mut locked = config::resolve(root, &text, 1)?;
    require!(
        !locked.barrier.private_kernel(),
        "create a Draft and review bay migrate --barrier microvm before activating a private disk"
    );
    let origins = locked.origins.take().unwrap();
    let mut summary = Vec::new();
    let mut details = Vec::new();
    let mut stderr = io::stderr();
    let out: &mut dyn Write = if ui.is_some() {
        &mut summary
    } else {
        &mut stderr
    };
    if ui.is_some() {
        writeln!(
            out,
            "{}  /  {}",
            workspace.label().replace('—', "-"),
            locked.barrier.kind
        )?;
        writeln!(out, "Name: {}", locked.name)?;
        if let Some(path) = &workspace.source {
            writeln!(out, "Folder: {path:?}")?;
        }
    } else {
        writeln!(out, "{} · {}", workspace.label(), locked.barrier.kind)?;
    }
    let info: &mut dyn Write = if ui.is_some() {
        &mut details
    } else {
        &mut *out
    };
    writeln!(info, "{}", toml::to_string_pretty(&locked)?)?;
    if ui.is_some() {
        writeln!(
            out,
            "Entry command: {:?}  /  cwd {:?}",
            locked.entry.projected_command(&locked.barrier)?,
            locked.entry.path()?
        )?;
        let policy = &locked.checkpoints;
        writeln!(
            out,
            "History: {}  /  keep {} rolling  /  save on Stop: {}",
            policy.frequency,
            policy
                .limit()
                .map_or_else(|| "all".into(), |n| n.to_string()),
            policy.stop()
        )?;
        if matches!(locked.entry.kind.as_str(), "omp" | "pi") {
            writeln!(
                out,
                "Encrypted conversations: {}  /  attachments: {}  /  private notes: {}",
                policy.include_session,
                policy.include_session && policy.include_attachments,
                policy.include_session && policy.include_private_notes
            )?;
        }
        writeln!(details, "{}", policy.to_string().replace('·', "|"))?;
    } else {
        writeln!(out, "{}", locked.checkpoints)?;
        writeln!(
            out,
            "Entry command: {:?} · cwd {:?}",
            locked.entry.projected_command(&locked.barrier)?,
            locked.entry.path()?
        )?;
    }
    let info: &mut dyn Write = if ui.is_some() {
        &mut details
    } else {
        &mut *out
    };
    writeln!(
        info,
        "Policy sources (bay.toml = new private preferences, not project files):"
    )?;
    if let Some(revision) = &locked.defaults_sha256 {
        writeln!(info, "  defaults.toml SHA-256: {revision}")?;
    }
    for (field, source) in Config::enrollment_sources(&origins) {
        writeln!(info, "  {field}: {source}")?;
    }
    locked.origins = Some(origins);
    review_access(root, &locked, out)?;
    if let Some(original) = workspace.original() {
        writeln!(
            out,
            "Edits and deletions immediately change {original:?}. Keep all external writers stopped while Bay owns it."
        )?;
        bay_history::check_original(root, original)?;
    }
    check_overlap(root, &workspace, None)?;
    let seed = if let Some(src) = &workspace.source {
        let seed = review_source(src, opt.inventory, out)?;
        writeln!(
            out,
            "{} files/links | {} logical file bytes | includes ignored files and Git metadata\nSource SHA-256: {}",
            seed.files, seed.bytes, seed.digest
        )?;
        Some(seed)
    } else {
        None
    };
    let capacity = bay_history::capacity(&base)?;
    let low = capacity.low();
    let working = if opt.live {
        0
    } else {
        seed.as_ref().map_or(0, |review| review.bytes)
    };
    writeln!(
        out,
        "Registry {base:?}: {} bytes available. New working copy: {working} logical bytes before sharing.",
        capacity.available_bytes
    )?;
    writeln!(
        out,
        "Beginning is a local checkpoint, not an independent backup. History, tools and metadata need additional space."
    )?;
    if low {
        if ui.is_some() {
            writeln!(
                out,
                "Low checkpoint space. Available inodes: {}",
                capacity
                    .available_inodes
                    .map_or_else(|| "unknown".into(), |v| v.to_string())
            )?;
        } else {
            crate::actions::warn_space(&base, capacity);
        }
    }
    capacity.check_write(1)?;
    let binaries = [
        ("omp", opt.omp_binary),
        ("pi", opt.pi_binary),
        ("gents", opt.gents_binary),
    ];
    let mut tools = Vec::new();
    for (name, binary) in binaries {
        if let Some(path) = binary {
            let (input, digest) = crate::recipe::inspect(&path)?;
            eprintln!("Stage executable {name}: {path:?}\nSHA-256: {digest}");
            tools.push(ReviewedTool {
                name,
                path,
                input,
                digest,
            });
        }
    }
    if opt.dry_run {
        eprintln!(
            "Enrollment review: {}",
            enrollment_review(&locked, &storage, seed.as_ref(), &tools, low)?
        );
        return Ok(None);
    }
    if let Some(mut picker) = ui {
        if !picker.approve(
            &summary,
            &details,
            workspace.source.as_deref().zip(seed.as_ref()),
            opt.live,
        )? {
            return Ok(None);
        }
    } else if let Some(token) = &opt.confirm {
        require!(
            *token == enrollment_review(&locked, &storage, seed.as_ref(), &tools, low)?,
            "enrollment changed; run -n and review again"
        );
    } else if !opt.yes && !approve_source(workspace.source.as_deref().zip(seed.as_ref()))? {
        return Ok(None);
    }
    let registry = store::lock(root)?;
    store::private(&base)?;
    let prior = storage.metadata()?;
    let current = base.metadata()?;
    require!(
        prior.dev() == current.dev() && prior.ino() == current.ino(),
        "workspace storage changed during enrollment; review again"
    );
    let available = bay_history::capacity(&base)?;
    available.check_write(1)?;
    require!(
        available.low() == low,
        "storage warning changed during enrollment; review again"
    );
    if !opt.yes {
        require!(
            config::resolve(root, &text, 1)? == locked,
            "settings changed during enrollment; review again"
        );
    }
    if first_open {
        // Another prompt can win while this operator is reviewing the seed.
        // Explicit enrollment, unlike first use, permits multiple bindings.
        let cwd = std::env::current_dir()?.canonicalize()?;
        let legacy = bay_core::list_locked(&registry)?;
        require!(
            workspace.binding.as_ref() == Some(&cwd)
                && select(root, None, false)?.is_none()
                && !legacy.iter().any(|p| {
                    !p.binding.is_empty() && p.phase != "retired" && cwd.starts_with(&p.binding)
                }),
            "binding changed during setup; reopen Bay to select the workspace"
        );
    }
    unique(root, &locked.name, None)?;
    require!(
        !present(&root.join("registrations").join(id.to_string()))?,
        "enrollment already used; inspect the original UUID"
    );
    let staging = tempfile::Builder::new()
        .prefix(".enroll-")
        .tempdir_in(root)?;
    let ws = staging.path().join(id.to_string());
    store::dir(&ws)?;
    let project = ws.join("project");
    if !opt.live {
        store::dir(&project)?;
    }
    store::dir(&ws.join("home"))?;
    store::put(&ws.join("bay.toml"), text.as_bytes())?;
    store::put(
        &ws.join("bay.lock"),
        toml::to_string_pretty(&locked)?.as_bytes(),
    )?;
    check_overlap(root, &workspace, None)?;
    let _original_lock = workspace
        .original()
        .map(store::lock_directory)
        .transpose()?;
    if let Some(src) = workspace.original() {
        require!(path(root, src)? == *src, "original moved during review");
        bay_history::bind_original(&ws, src)?;
        bay_history::save(&ws, "origin", None, locked.checkpoints.limit())?;
    } else if let Some(src) = &workspace.source {
        require!(path(root, src)? == *src, "source changed during review");
        copy_project(src, &project)?;
        bay_history::save_origin_copy(&ws, src, locked.checkpoints.limit())?;
    } else {
        bay_history::save(&ws, "origin", None, locked.checkpoints.limit())?;
    }
    if let Some(seed) = seed {
        seed.verify_beginning(&ws)?;
    } else {
        bay_history::verify_protected(&ws)?;
    }
    if let Some(src) = workspace.source.as_deref().filter(|_| workspace.exchange) {
        bay_reconcile::seed(&ws, src)?;
    }
    for tool in tools {
        tool.stage(root, &ws)?;
    }
    if !locked.pins.is_empty() {
        bay_profiles::install(root, &ws, &locked.pins, false)?;
    }
    File::open(&ws)?.sync_all()?;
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
    Ok(Some(id))
}

pub(crate) fn copy_project(src: &Path, project: &Path) -> Result<()> {
    let status = Command::new("/usr/bin/cp")
        .env_clear()
        .args(["--archive", "--one-file-system", "--reflink=auto", "--"])
        .arg(src.join("."))
        .arg(project)
        .status()?;
    require!(status.success(), "could not make an independent copy");
    Ok(())
}

pub(crate) fn present(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn select(
    root: &Path,
    query: Option<&str>,
    opening: bool,
) -> Result<Option<(PathBuf, Config)>> {
    // UUIDs cannot be names. Recovery must not depend on readable siblings.
    if let Some(key) = query.filter(|q| Uuid::parse_str(q).is_ok_and(|id| id.to_string() == *q)) {
        let base = root.join("workspaces");
        let ws = base.join(key);
        if present(&base)? {
            store::private(&base)?;
            if present(&ws)? {
                store::private(&ws)?;
                let cfg = config::load(root, &ws)?;
                return Ok(Some((ws, cfg)));
            }
        }
        let records = root.join("registrations");
        if present(&records)? {
            store::private(&records)?;
            require!(
                !crate::trash::archived(root, key)?,
                "workspace in trash; review bay trash restore {key} -n"
            );
            require!(
                !crate::trash::purged(root, key)?,
                "workspace permanently purged"
            );
            require!(
                !present(&records.join(key))?,
                "registered workspace unavailable: {ws:?}; restore the original storage"
            );
        }
        return Ok(None);
    }
    let cwd = std::env::current_dir()?.canonicalize()?;
    let mut matches = Vec::new();
    let mut depth = 0;
    let paths = if query.is_some() {
        store::available(root)?
    } else {
        store::workspaces(root)?
    };
    for ws in paths {
        let state = config::load(root, &ws)?;
        if let Some(q) = query {
            if q == state.name || q == state.id.to_string() {
                matches.push((ws, state));
            }
        } else if let Some(dir) = &state.workspace.binding {
            if cwd.starts_with(dir) {
                let n = dir.components().count();
                if n > depth {
                    matches.clear();
                    depth = n;
                }
                if n == depth {
                    matches.push((ws, state));
                }
            }
        }
    }
    if opening && query.is_none() {
        crate::opening::choose(root, &mut matches)?;
    }
    require!(
        matches.len() <= 1,
        "ambiguous binding; select a workspace with --id"
    );
    Ok(matches.pop())
}

fn proposal(root: &Path, ws: &Path, cfg: &Config) -> Result<Config> {
    let next = config::resolve(
        root,
        &store::read(&ws.join("bay.toml"))?,
        cfg.generation + 1,
    )?;
    require!(
        cfg.id == next.id
            && cfg.workspace == next.workspace
            && cfg.name == next.name
            && cfg.barrier == next.barrier,
        "identity or workspace changes require rename or migration"
    );
    Ok(next)
}

fn settings_review(ws: &Path, cfg: &Config, next: &Config, explain: bool) -> Result<String> {
    let limit = next.checkpoints.limit();
    if limit.unwrap_or(usize::MAX) >= cfg.checkpoints.limit().unwrap_or(usize::MAX) {
        return config::digest(next);
    }
    if !explain {
        return config::digest(&(next, bay_history::next_save(ws, limit)?));
    }
    let (impact, details) = bay_history::next_save_review(ws, limit)?;
    println!(
        "Lower rolling limit: adoption deletes nothing. Next ordinary save would expire by count: {}",
        impact.expiring.len()
    );
    for id in &impact.expiring {
        let session = if impact.expiring_sessions.contains(id) {
            " + encrypted session"
        } else {
            ""
        };
        let loss = &details[id];
        println!(
            "  {id}{session} · {} / {}",
            loss.cause.escape_default(),
            loss.coverage
        );
        if let Some(label) = &loss.label {
            // Keep user text distinct from the machine-readable Review ID.
            println!(
                "    Label: {}",
                label.escape_default().to_string().replace(':', "\\x3a")
            );
        }
    }
    if let Some(bytes) = impact.byte_budget {
        println!("The {bytes}-byte budget may expire more points.");
    }
    println!("Cancel and pin important checkpoints before adopting.");
    config::digest(&(next, impact))
}

fn preview(root: &Path, ws: &Path, cfg: &Config, next: &Config, hash: &str) -> Result<()> {
    println!(
        "Active:\n{}\n{}\nProposed:\n{}\n{}",
        toml::to_string_pretty(cfg)?,
        cfg.checkpoints,
        toml::to_string_pretty(next)?,
        next.checkpoints
    );
    bay_profiles::install(root, ws, &next.pins, true)?;
    println!("Review ID: {hash}");
    io::stdout().flush()?;
    Ok(())
}

pub(crate) fn offer(root: &Path, ws: &Path, cfg: &Config) -> Result<Option<Config>> {
    require!(
        !ws.join("updating").try_exists()?,
        "configuration update incomplete; keep stopped and review bay config recover -n"
    );
    if !io::stderr().is_terminal() || crate::runtime::state(ws) != "stopped" {
        return Ok(None);
    }
    for notice in bay_profiles::source_notices(root, &cfg.profiles) {
        eprintln!("{notice}");
    }
    match config::pending(root, ws, cfg) {
        Ok(false) => return Ok(None),
        Err(_) => {
            eprintln!(
                "Preferences unavailable · using approved settings. Inspect with bay config refresh -n."
            );
            return Ok(None);
        }
        Ok(true) => {}
    }
    match prompt(&format!(
        "{} · Preferences changed. Type review, cancel, or Enter for later: ",
        cfg.name
    ))?
    .as_str()
    {
        "" => return Ok(None),
        "review" => {}
        _ => return Err(crate::Error::Refused("open cancelled".into())),
    }
    let _guard = crate::runtime::offline(ws)?;
    require!(config::load(root, ws)? == *cfg, "workspace changed; reopen");
    if cfg.workspace.exchange {
        bay_reconcile::ensure_ready(ws)?;
    }
    let next = proposal(root, ws, cfg)?;
    let hash = settings_review(ws, cfg, &next, true)?;
    preview(root, ws, cfg, &next, &hash)?;
    match prompt("Type adopt to approve these settings, cancel, or Enter for later: ")?.as_str() {
        "" => Ok(None),
        "adopt" => {
            review(root, ws, cfg, Some(&hash))?;
            Ok(Some(next))
        }
        _ => Err(crate::Error::Refused("open cancelled".into())),
    }
}

pub(crate) fn review(root: &Path, ws: &Path, cfg: &Config, confirm: Option<&str>) -> Result<()> {
    require!(
        !ws.join("updating").try_exists()?,
        "configuration update incomplete; keep stopped and review bay config recover -n"
    );
    let next = proposal(root, ws, cfg)?;
    let hash = settings_review(ws, cfg, &next, confirm.is_none())?;
    match confirm {
        None => preview(root, ws, cfg, &next, &hash)?,
        Some(id) => {
            require!(hash == id, "review expired; preview again");
            adoption::commit(root, ws, cfg, &next, id)?;
        }
    }
    Ok(())
}
