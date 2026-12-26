pub(crate) mod batch;
mod control;
mod durability;
pub(crate) use durability::{finish, retired};
mod empty;
mod stop;
use crate::clients::{self, Pending, Shell};
use crate::{
    Error, Result,
    config::{self, Config},
    scope::Scope,
    store, terminal,
};
pub(crate) use bay_execution::terminals::{MAX_SHELLS, MAX_VIEWERS};
use bay_execution::terminals::{Observation, Occupancy, Primary};
use std::time::Instant;
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use uuid::Uuid;

fn endpoint(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}/control.sock", dir.as_raw_fd()))
}
pub(crate) fn connect(ws: &Path) -> Result<UnixStream> {
    let directory = File::open(ws)?;
    let socket = UnixStream::connect(endpoint(&directory))?;
    socket.set_read_timeout(Some(Duration::from_secs(3)))?;
    Ok(socket)
}
pub(crate) fn request(s: &mut UnixStream, request: &str) -> Result<String> {
    require!(
        request.len() < 4096 && !request.contains('\n'),
        "invalid control message"
    );
    writeln!(s, "{request}")?;
    let reply = message(s)?;
    if let Some(reason) = reply.strip_prefix("err ") {
        return Err(Error::Refused(reason.into()));
    }
    Ok(reply)
}
fn message(s: &mut UnixStream) -> Result<String> {
    let mut line = Vec::new();
    let mut byte = [0];
    loop {
        s.read_exact(&mut byte)?;
        if byte == [b'\n'] {
            break;
        }
        require!(line.len() < 4096, "oversized control message");
        line.push(byte[0]);
    }
    String::from_utf8(line).map_err(|_| Error::Refused("invalid control message".into()))
}
pub(crate) fn state(ws: &Path) -> String {
    if ws.join("machine.json").exists() {
        return "VM custody".into();
    }
    if let Ok(mut s) = connect(ws) {
        return request(&mut s, "status").unwrap_or_else(|_| "unknown".into());
    }
    if store::lock(ws).is_err()
        || ws.join("scope").exists()
        || ws.join("updating").exists()
        || ws.join("migrating").exists()
    {
        return "unknown".into();
    }
    "stopped".into()
}

fn observation(cfg: &Config, occupancy: Occupancy) -> Observation {
    Observation {
        workspace_id: cfg.id,
        generation: cfg.generation,
        monotonic_ms: bay_execution::resources::now_ms(),
        occupancy,
    }
}

pub(crate) fn terminals(ws: &Path, cfg: &Config) -> Observation {
    if cfg.barrier.private_kernel() {
        return observation(cfg, Occupancy::Unsupported {});
    }
    let Ok(mut socket) = connect(ws) else {
        return observation(
            cfg,
            if state(ws) == "stopped" {
                Occupancy::Stopped {}
            } else {
                Occupancy::Unavailable {}
            },
        );
    };
    let query = format!("occupancy {} {} {}", cfg.owner, cfg.id, cfg.generation);
    let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
    request(&mut socket, &query)
        .ok()
        .and_then(|s| serde_json::from_str::<Observation>(&s).ok())
        .filter(|o| {
            o.valid_for(cfg.id, cfg.generation, bay_execution::resources::now_ms())
                && matches!(o.occupancy, Occupancy::Observed { .. })
        })
        .unwrap_or_else(|| observation(cfg, Occupancy::Unavailable {}))
}

pub(crate) struct Locks {
    workspace: File,
    _original: Option<File>,
}

/// Acquire a stopped workspace without settling a restore, cleaning up
/// a previous supervisor or acquiring authority over a Live project.
pub(crate) fn inspect_stopped(ws: &Path) -> Result<Locks> {
    let workspace = store::lock(ws)?;
    require_stopped(ws)?;
    require!(
        !bay_history::index_summary(ws)?.interrupted,
        "finish checkpoint recovery before inspection"
    );
    Ok(Locks {
        workspace,
        _original: None,
    })
}

/// The caller must verify the selected manifest and cleanup state under
/// a history read lock. Do not use this guard to inspect mutable files.
pub(crate) fn history_reader(ws: &Path) -> Result<File> {
    let workspace = store::DirectoryLock::Shared.acquire(ws)?;
    require_stopped(ws)?;
    Ok(workspace)
}

fn require_stopped(ws: &Path) -> Result<()> {
    for marker in [
        "scope",
        "machine.json",
        "updating",
        "migrating",
        "history/restore-stage",
        "history/capture",
    ] {
        require!(
            !crate::workspace::present(&ws.join(marker))?,
            "finish Stop or pending recovery before inspection"
        );
    }
    Ok(())
}

pub(crate) fn offline(ws: &Path) -> Result<Locks> {
    offline_guard(ws, false, bay_history::reconcile)
}

/// Committed history does not depend on the current Live directory. Pending
/// recovery still needs the ordinary exclusive source lock and binding check.
pub(crate) fn offline_history(ws: &Path) -> Result<Locks> {
    offline_guard(ws, true, bay_history::reconcile)
}

fn offline_config(ws: &Path) -> Result<Config> {
    let cfg = config::load(ws.parent().unwrap().parent().unwrap(), ws)?;
    require!(
        cfg.workspace.original().is_some() == ws.join("original.json").try_exists()?,
        "workspace binding disagrees with Live authority"
    );
    Ok(cfg)
}

/// Only settled, saved data can be verified under a shared workspace lease.
/// Never upgrade in place: a repair needs fresh checks under exclusive custody.
pub(crate) fn verification(ws: &Path, external_key: bool) -> Result<Locks> {
    if external_key {
        return offline_guard(ws, false, bay_history::try_reconcile);
    }
    let workspace = store::DirectoryLock::Shared.acquire(ws)?;
    for marker in [
        "scope",
        "control.sock",
        "machine.json",
        "migrating",
        "updating",
        "history/restore-stage",
    ] {
        if crate::workspace::present(&ws.join(marker))? {
            drop(workspace);
            return offline_guard(ws, true, bay_history::try_reconcile);
        }
    }
    match bay_history::index_summary(ws) {
        Ok(index) if !index.interrupted => {
            offline_config(ws)?;
            Ok(Locks {
                workspace,
                _original: None,
            })
        }
        Err(e @ bay_history::Error::Filesystem(rustix::io::Errno::AGAIN)) => Err(e.into()),
        _ => {
            drop(workspace);
            offline_guard(ws, true, bay_history::try_reconcile)
        }
    }
}

type Reconcile = fn(&Path) -> bay_history::Result<()>;

fn offline_guard(ws: &Path, saved_only: bool, reconcile: Reconcile) -> Result<Locks> {
    let lock = store::lock(ws)?;
    Scope::reconcile(ws)?;
    crate::migration::recover(ws)?;
    require!(
        !ws.join("machine.json").try_exists()?,
        "microVM holds the current Draft; finish bay stop before host operations"
    );
    // Only a reconciled, exclusively owned workspace may retire a stale socket.
    let socket = endpoint(&lock);
    if socket.try_exists()? {
        fs::remove_file(socket)?;
    }
    let cfg = offline_config(ws)?;
    let original = cfg.workspace.original();
    if saved_only
        && original.is_some()
        && bay_history::index_summary(ws).is_ok_and(|s| !s.interrupted)
    {
        return Ok(Locks {
            workspace: lock,
            _original: None,
        });
    }
    let host = original.map(store::lock_directory).transpose()?;
    reconcile(ws)?;
    if let Some(path) = original {
        bay_history::original_directory(ws, path)?;
    }
    Ok(Locks {
        workspace: lock,
        _original: host,
    })
}
pub(crate) fn preflight(cfg: &Config, usr: Option<&Path>) -> Result<()> {
    if cfg.barrier.kind == "gvisor" {
        bay_sandbox::gvisor::preflight(
            usr.ok_or_else(|| Error::Refused("missing gVisor image".into()))?,
        )?;
    } else {
        bay_sandbox::preflight_image(usr)?;
    }
    Ok(())
}
pub(crate) fn prepare(ws: &Path, cfg: &Config) -> Result<(Scope, Option<bay_broker::Broker>)> {
    require!(
        !cfg.barrier.private_kernel(),
        "refusing to run a microVM Draft under process isolation"
    );
    require!(
        !ws.join("updating").try_exists()?,
        "configuration update incomplete; keep stopped and review bay config recover -n"
    );
    bay_history::verify_protected(ws)?;
    if cfg.workspace.exchange {
        bay_reconcile::ensure_ready(ws)?;
    }
    bay_profiles::verify_pins(ws, &cfg.pins)?;
    require!(
        ws.join("home").symlink_metadata()?.is_dir(),
        "invalid private home"
    );
    if let Some(path) = cfg.workspace.original() {
        bay_history::original_directory(ws, path)?;
        bay_history::fingerprint(path)?;
    } else {
        require!(
            ws.join("project").symlink_metadata()?.is_dir(),
            "invalid writable root"
        );
    }
    preflight(cfg, crate::image::runtime(ws, cfg)?.as_deref())?;
    let scope = Scope::create(ws)?;
    let broker = if matches!(cfg.network.mode.as_str(), "balanced" | "restricted") {
        Some(bay_broker::start_managed(ws, cfg.generation)?)
    } else {
        None
    };
    require_routes(cfg, broker.as_ref())?;
    Ok((scope, broker))
}

pub(crate) fn require_routes(cfg: &Config, broker: Option<&bay_broker::Broker>) -> Result<()> {
    for spec in cfg.network.required.iter().flatten() {
        if !spec
            .split_once(':')
            .is_some_and(|(name, op)| broker.is_some_and(|b| b.admits(name, op)))
        {
            return Err(Error::Refused(format!(
                "Required route {spec} unavailable. Check bay policy list --id {} and restart after approval.",
                cfg.id
            )));
        }
    }
    Ok(())
}

pub(crate) fn execute(ws: &Path, cfg: &Config, argv: &[String]) -> Result<()> {
    require!(!argv.is_empty(), "exec needs a command after --");
    let _lock = offline(ws).map_err(|error| match error {
        Error::Busy(path) if path == ws && matches!(state(ws).as_str(), "running" | "detached") =>
            Error::Refused(format!("Workspace busy. Use bay open --id {0} to join, or bay stop {0} before batch execution.", cfg.id)),
        other => other,
    })?;
    let active = config::load(ws.parent().unwrap().parent().unwrap(), ws)?;
    require!(&active == cfg, "workspace settings changed; retry");
    let (scope, broker) = prepare(ws, cfg)?;
    if cfg.checkpoints.open() {
        crate::sealed::automatic::save(ws, cfg, "open", None, None)?;
    }
    let mut cmd = if let Some(path) = cfg.workspace.original() {
        eprintln!("Live Mode — Original Workspace · Edits change {path:?} immediately");
        bay_sandbox::live_command(
            ws,
            bay_history::original_directory(ws, path)?,
            argv,
            &cfg.entry.path()?,
        )?
    } else if let Some(usr) = crate::image::runtime(ws, cfg)? {
        if cfg.barrier.kind == "gvisor" {
            bay_sandbox::gvisor::command(ws, argv, &cfg.entry.path()?, &usr)?
        } else {
            bay_sandbox::container(ws, argv, &cfg.entry.path()?, &usr)?
        }
    } else {
        bay_sandbox::command(
            ws,
            argv,
            &cfg.entry.path()?,
            broker.as_ref().map(|b| b.socket()),
        )?
    };
    // No host terminal descriptor is passed to a batch program.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scope.join(&mut cmd)?;
    let stop = batch::Stop::bind(ws, cfg)?;
    require_routes(cfg, broker.as_ref())?;
    let status = stop.stream(cmd.spawn()?, &scope)?;
    drop(broker);
    drop(scope);
    retired(ws)?;
    finish(ws, cfg, false, None)?;
    if !status.success() {
        return Err(Error::Exit(status.code().unwrap_or(1) as u8));
    }
    Ok(())
}

fn launch(ws: &Path, cfg: &Config, pin: &str) -> Result<UnixStream> {
    if let Ok(s) = connect(ws) {
        return Ok(s);
    }
    let mut cmd = Command::new(env::current_exe()?);
    let (mut parent, child) = UnixStream::pair()?;
    let fd: std::os::fd::OwnedFd = child.into();
    cmd.args(["__serve", &cfg.id.to_string()])
        .env_clear()
        .env("BAY_LAUNCH_PIN", pin)
        .env("BAY_HOME", ws.parent().unwrap().parent().unwrap())
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::from(fd))
        .stderr(Stdio::null());
    if cfg.barrier.kind == "gvisor" {
        if let Some(path) = env::var_os("BAY_RUNSC") {
            cmd.env("BAY_RUNSC", path);
        }
    }
    // SAFETY: setsid is async-signal-safe; no descriptor from the host TTY is retained.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut proc = cmd.spawn()?;
    drop(cmd);
    parent.set_read_timeout(Some(Duration::from_secs(60)))?;
    let msg = message(&mut parent)?;
    if msg != "ready" {
        let _ = proc.wait();
        if let Ok(s) = connect(ws) {
            return Ok(s);
        }
        return Err(Error::Refused(msg));
    }
    connect(ws)
}

pub(crate) fn account_inventory(root: &Path, alias: &str) -> Result<()> {
    let filter = bay_broker::AccountFilter::new(alias)?;
    let paths = store::workspaces(root)?;
    let mut matches = Vec::new();
    let mut unavailable = Vec::new();
    for ws in &paths {
        let id = ws.file_name().unwrap().to_str().unwrap();
        let result = config::load(root, ws).and_then(|_| Ok(filter.inventory(ws)?));
        match result {
            Ok(saved) if !saved.is_empty() => {
                matches.push(serde_json::json!({"id":id,"saved":saved}))
            }
            Ok(_) => {}
            Err(_) => unavailable.push(id),
        }
    }
    require!(
        store::workspaces(root)? == paths,
        "workspace inventory changed; retry"
    );
    crate::actions::output(&serde_json::json!({
        "examined":paths.len(), "matches":matches, "unavailable":unavailable,
    }))?;
    require!(
        unavailable.is_empty(),
        "account inventory incomplete; check unavailable workspaces"
    );
    Ok(())
}

/// Never launch or signal a PID discovered in a file. The live supervisor
/// checks the registry and workspace identity on the same request as Stop.
pub(crate) fn emergency_all(root: &Path, owner: &str, revoke: bool) -> Result<()> {
    let mut incomplete = false;
    for kind in ["workspaces", "trials"] {
        if let Err(error) = sweep(root, owner, kind, revoke && kind == "workspaces") {
            eprintln!("{kind}: {error}");
            incomplete = true;
        }
    }
    require!(!incomplete, "some workspaces require operator attention");
    Ok(())
}

fn sweep(root: &Path, owner: &str, kind: &str, revoke: bool) -> Result<()> {
    let base = root.join(kind);
    if kind == "trials" && !base.try_exists()? {
        return Ok(());
    }
    store::private(&base)?;
    let mut paths = Vec::new();
    let mut incomplete = false;
    for entry in fs::read_dir(base)? {
        let ws = entry?.path();
        let id = ws.file_name().unwrap().to_string_lossy();
        if !Uuid::parse_str(&id).is_ok_and(|uuid| uuid.to_string() == id)
            || store::private(&ws).is_err()
        {
            eprintln!("unverified {kind} entry: {ws:?}");
            incomplete = true;
            continue;
        }
        match emergency_one(&ws, owner, &id) {
            Ok(status) => println!("{id}: {status}"),
            Err(error) => {
                incomplete = true;
                eprintln!("{id}: shutdown unverified: {error}");
            }
        }
        paths.push(ws);
    }
    // Stop reachable workloads before waiting for any broker to drain.
    // A broken supervisor must not prevent withdrawal on a verified Bay.
    if revoke {
        for ws in &paths {
            if let Err(error) = config::load(root, ws).and_then(|cfg| withdraw(ws, &cfg)) {
                incomplete = true;
                eprintln!(
                    "{:?}: route withdrawal unverified: {error}",
                    ws.file_name().unwrap()
                );
            }
        }
    }
    if kind == "workspaces" {
        paths.sort();
        store::check_inventory(root, &paths)?;
    }
    require!(!incomplete, "some workspaces require operator attention");
    Ok(())
}

fn withdraw(ws: &Path, cfg: &Config) -> Result<()> {
    if cfg.barrier.kind == "process" {
        bay_broker::revoke_all(ws)?;
        println!("{}: saved routes revoked", cfg.id);
    }
    Ok(())
}

pub(crate) fn stop_and_revoke(ws: &Path, cfg: &Config) -> Result<()> {
    require!(
        cfg.barrier.kind == "process",
        "--revoke requires a Process workspace"
    );
    let stopped = emergency_one(ws, &cfg.owner, &cfg.id.to_string());
    match &stopped {
        Ok(status) => println!("{status}"),
        Err(error) => eprintln!("shutdown unverified: {error}"),
    }
    withdraw(ws, cfg)?;
    stopped.map(|_| ())
}

fn emergency_one(ws: &Path, owner: &str, id: &str) -> Result<&'static str> {
    require!(
        !ws.join("machine.json").try_exists()?,
        "VM custody; stop separately"
    );
    if let Ok(_lock) = store::lock(ws) {
        // A killed batch controller can release its lock before the sandbox
        // finishes exiting. Never signal a task based on a saved path.
        Scope::reconcile_shutdown(ws)?;
        return Ok("inactive");
    }
    let msg = format!("emergency-stop {owner} {id}");
    if let Ok(mut socket) = batch::connect(ws) {
        require!(
            request(&mut socket, &msg)? == "stopping batch",
            "unexpected batch response"
        );
    } else {
        let mut socket = connect(ws)?;
        require!(
            request(&mut socket, &msg)?.starts_with("stopped"),
            "unexpected stop response"
        );
    }
    wait_for_shutdown(ws)?;
    Ok("stopped without checkpoint")
}

fn wait_for_shutdown(ws: &Path) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(_lock) = store::lock(ws) {
            return retired(ws);
        }
        require!(
            Instant::now() < deadline,
            "shutdown acknowledged; workspace still busy"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn reviewed(op: &str) -> Option<(&str, &str)> {
    op.strip_prefix("reviewed ")?.split_once(' ')
}

fn stopping(op: &str) -> bool {
    matches!(
        reviewed(op).map_or(op, |(_, action)| action),
        "stop" | "checkpoint-stop"
    )
}

pub(crate) fn client(ws: &Path, cfg: &Config, op: &str) -> Result<()> {
    if op == "emergency-stop" {
        let status = emergency_one(ws, &cfg.owner, &cfg.id.to_string())?;
        require!(status != "inactive", "workspace is not running");
        println!("{status}");
        return Ok(());
    }
    if let ("open", Some(agent)) = (op, crate::dashboard::process_agent(cfg)) {
        if state(ws) == "stopped" {
            let routes = bay_broker::routes(ws).ok();
            let readiness = crate::dashboard::readiness(ws, &cfg.entry.kind, routes.as_deref());
            eprintln!(
                "{agent} {readiness}\nHost: bay -i → r for routes. Private provider: docs/reference/rust.md.\nWhen stopped: bay shell --id {} skips {agent}, not the approved network policy.",
                cfg.id
            );
        }
    }
    let pin = if matches!(op, "open" | "shell" | "start" | "watch") {
        Some(config::digest(cfg)?)
    } else {
        None
    };
    let reply = if stopping(op) {
        stop::send(ws, cfg, op)?
    } else {
        let mut s = if let Some(pin) = pin.as_deref().filter(|_| op != "watch") {
            launch(ws, cfg, pin)?
        } else {
            connect(ws)?
        };
        s.set_read_timeout(None)?;
        let reply = match pin {
            Some(pin) => request(&mut s, &format!("selected {pin} {op}"))?,
            None => request(&mut s, op)?,
        };
        if reply.starts_with("attached ") {
            return clients::notify(&mut s, op == "watch", ws, cfg, &reply);
        }
        if let Some(lease) = reply.strip_prefix("occupied ") {
            return clients::occupied(ws, cfg, lease);
        }
        reply
    };
    if stopping(op) || op.contains("checkpoint ") {
        let id = reply.strip_prefix("stopped · ").unwrap_or(&reply);
        if let Some(issue) = bay_history::list(ws)
            .ok()
            .and_then(|points| points.into_iter().find(|p| p.id == id)?.session_issue)
        {
            eprintln!("Warning: checkpoint {id} has no conversation ({issue})");
        }
    }
    println!("{reply}");
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct StopCensus {
    pub revision: String,
    primary: bool,
    writer: bool,
    viewers: usize,
    shells: usize,
    attached: usize,
    handoff: bool,
}

impl StopCensus {
    pub(crate) fn other_clients(&self) -> bool {
        self.writer || self.viewers > 0 || self.attached > 0 || self.handoff
    }
}

impl std::fmt::Display for StopCensus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let primary = if self.writer {
            "controlled"
        } else if self.primary {
            "detached"
        } else {
            "none"
        };
        write!(
            f,
            "Ending: primary {primary}. Viewers: {}. Extra shells: {} ({} attached).\nPending handoff: {}.",
            self.viewers,
            self.shells,
            self.attached,
            if self.handoff {
                "will be cancelled"
            } else {
                "none"
            }
        )
    }
}

struct Run<'a> {
    ws: &'a Path,
    cfg: Config,
    scope: Scope,
    samples: crate::resource_view::Collector,
    traffic: Option<crate::resource_view::traffic::Reading>,
    broker: Option<bay_broker::Broker>,
    job: Option<(File, Child)>,
    one_shot: bool,
    writer: Option<UnixStream>,
    watchers: Vec<UnixStream>,
    admissions: u64,
    screen: terminal::Screen,
    lease: Uuid,
    pending: Option<Pending>,
    shells: Vec<Shell>,
    empty: empty::Monitor,
    last_save: Instant,
    problem: Option<String>,
}
impl Run<'_> {
    fn census(&self) -> Result<StopCensus> {
        let shells: Vec<_> = self
            .shells
            .iter()
            .map(|sh| (sh.id, sh.stream.is_some()))
            .collect();
        let primary = self.job.is_some();
        let writer = self.writer.is_some();
        let viewers = self.watchers.len();
        let request = self.pending.as_ref().map(|p| p.id);
        let revision = crate::actions::review_id(
            &self.cfg,
            "stop-census",
            (
                self.lease,
                self.admissions,
                primary,
                writer,
                viewers,
                request,
                &shells,
            ),
        )?;
        Ok(StopCensus {
            revision,
            primary,
            writer,
            viewers,
            shells: shells.len(),
            attached: shells.iter().filter(|(_, attached)| *attached).count(),
            handoff: request.is_some(),
        })
    }

    fn phase(&self) -> &str {
        if self.job.is_some() && self.writer.is_none() {
            "detached"
        } else {
            "running"
        }
    }
    fn entry(&mut self, shell: bool) -> Result<()> {
        let argv = if shell {
            vec!["/bin/bash".into(), "-i".into()]
        } else {
            self.cfg.entry.command()?
        };
        require!(!argv.is_empty(), "no automatic entry; use bay shell");
        let kind = if shell { "shell" } else { &self.cfg.entry.kind };
        self.job = Some(self.spawn_terminal(kind, &argv, true)?);
        self.one_shot = kind == "exec";
        self.empty.busy();
        Ok(())
    }
    fn spawn_terminal(&self, kind: &str, argv: &[String], primary: bool) -> Result<(File, Child)> {
        let cwd = self.cfg.entry.path()?;
        let usr = crate::image::runtime(self.ws, &self.cfg)?;
        let prepared;
        let argv = if primary {
            prepared = bay_entry::prepare(self.ws, kind, argv, &cwd)?;
            prepared.as_slice()
        } else {
            argv
        };
        let (mut cmd, mut ready) = if let Some(path) = self.cfg.workspace.original() {
            bay_sandbox::live_terminal(
                self.ws,
                bay_history::original_directory(self.ws, path)?,
                argv,
                &cwd,
            )?
        } else if let Some(usr) = usr {
            if self.cfg.barrier.kind == "gvisor" {
                bay_sandbox::gvisor::terminal(self.ws, argv, &cwd, &usr)?
            } else {
                bay_sandbox::container_terminal(self.ws, argv, &cwd, &usr)?
            }
        } else {
            bay_sandbox::terminal_ready(
                self.ws,
                argv,
                &cwd,
                self.broker.as_ref().map(|x| x.socket()),
            )?
        };
        self.scope.join(&mut cmd)?;
        require_routes(&self.cfg, self.broker.as_ref())?;
        let (master, mut child) = terminal::open(cmd, (kind == "omp").then_some(self.ws))?;
        let mut byte = [0];
        if !terminal::ready(ready.as_raw_fd(), -1, 8000)?.0
            || ready.read_exact(&mut byte).is_err()
            || byte != [b'1']
        {
            let _ = child.kill();
            child.wait()?;
            return Err(Error::Refused(
                "sandbox setup failed; no terminal attached".into(),
            ));
        }
        Ok((master, child))
    }
    fn capture(&self, cause: &str, label: Option<&str>) -> Result<String> {
        self.scope.freeze()?;
        let result = crate::sealed::automatic::save(self.ws, &self.cfg, cause, label, None);
        self.scope.thaw()?;
        result
    }
    fn prepare_stop(&self, explicit: bool, reason: Option<&str>) -> Result<Option<String>> {
        self.scope.freeze()?;
        let result = finish(self.ws, &self.cfg, explicit, reason);
        if result.is_err() {
            self.scope.thaw()?;
        }
        result
    }
    fn notify_clients(&mut self, notice: &[u8]) {
        // Best effort: a blocked viewer must not hold up a shutdown.
        for stream in self
            .writer
            .iter()
            .chain(&self.watchers)
            .chain(self.shells.iter().filter_map(|sh| sh.stream.as_ref()))
        {
            let _ = rustix::net::send(
                stream,
                notice,
                rustix::net::SendFlags::DONTWAIT | rustix::net::SendFlags::NOSIGNAL,
            );
        }
    }

    fn handle(&mut self, s: &mut UnixStream, op: &str, census_ms: u64) -> Result<bool> {
        let (op, ticket) = stop::parse(op, self.scope.epoch)?;
        let op = if let Some((hash, action)) = reviewed(op) {
            let hash = if matches!(action, "stop" | "checkpoint-stop") {
                let (save, census) = hash.split_once(':').ok_or_else(|| {
                    Error::Refused("Missing terminal review; refresh and review Stop again".into())
                })?;
                require!(
                    self.census()?.revision == census,
                    "Terminal occupancy changed; review Stop again"
                );
                save
            } else {
                hash
            };
            crate::actions::check_save(self.ws, &self.cfg, action, hash)?;
            if action == "checkpoint" {
                "checkpoint "
            } else {
                action
            }
        } else if let Some(target) = op.strip_prefix("emergency-stop ") {
            require!(
                target == format!("{} {}", self.cfg.owner, self.cfg.id),
                "supervisor belongs to another registry or workspace"
            );
            "emergency-stop"
        } else {
            op
        };
        match op {
            "status" => writeln!(s, "{}", self.phase())?,
            query if query.starts_with("traffic ") => {
                require!(
                    query
                        == format!(
                            "traffic {} {} {}",
                            self.cfg.owner, self.cfg.id, self.cfg.generation
                        ),
                    "workspace changed"
                );
                let sample = crate::resource_view::traffic::Reading::current(
                    &mut self.traffic,
                    &self.cfg,
                    self.scope.epoch,
                    self.broker.as_ref(),
                );
                writeln!(s, "{}", serde_json::to_string(&sample)?)?;
            }
            query if query.starts_with("resources ") => {
                require!(
                    query
                        == format!(
                            "resources {} {} {}",
                            self.cfg.owner, self.cfg.id, self.cfg.generation
                        ),
                    "workspace changed"
                );
                let sample = self.samples.latest(self.cfg.id, &self.scope);
                writeln!(s, "{}", serde_json::to_string(&sample)?)?;
            }
            query if query.starts_with("occupancy ") => {
                require!(
                    query
                        == format!(
                            "occupancy {} {} {}",
                            self.cfg.owner, self.cfg.id, self.cfg.generation
                        ),
                    "workspace changed"
                );
                let primary = match (self.job.is_some(), self.writer.is_some()) {
                    (true, true) => Primary::Controlled,
                    (true, false) => Primary::Detached,
                    _ => Primary::Absent,
                };
                let occupied = Occupancy::Observed {
                    run_epoch: self.scope.epoch,
                    primary,
                    viewers: self.watchers.len(),
                    shells: self.shells.len(),
                    attached: self.shells.iter().filter(|sh| sh.stream.is_some()).count(),
                    request_pending: self.pending.is_some(),
                    needs_attention: self.problem.is_some(),
                };
                writeln!(
                    s,
                    "{}",
                    serde_json::to_string(&Observation {
                        workspace_id: self.cfg.id,
                        generation: self.cfg.generation,
                        monotonic_ms: census_ms,
                        occupancy: occupied,
                    })?
                )?;
            }
            "stop-census" => writeln!(s, "{}", serde_json::to_string(&self.census()?)?)?,
            "terminals" => writeln!(
                s,
                "{}",
                serde_json::json!({"primary":self.job.is_some(),"writer":self.writer.is_some(),"viewers":self.watchers.len(),"request_pending":self.pending.is_some(),"error":self.problem,
                    "shutdown":self.empty.report(&self.cfg.lifecycle, self.problem.is_some()),
                    "shells":self.shells.iter().map(|sh|serde_json::json!({"id":sh.id,"attached":sh.stream.is_some()})).collect::<Vec<_>>()})
            )?,
            "start" => writeln!(s, "running")?,
            "stop" | "checkpoint-stop" | "emergency-stop" => {
                if let Some(mut pending) = self.pending.take() {
                    let _ = writeln!(pending.socket, "err request cancelled: workspace stopping");
                }
                let point = if op == "emergency-stop" {
                    None
                } else {
                    self.notify_clients(b"\r\nBay: host requested Stop. Pausing work.\r\n");
                    match self.prepare_stop(op == "checkpoint-stop", None) {
                        Ok(point) => point,
                        Err(error) => {
                            self.last_save = Instant::now();
                            self.empty.cancel();
                            self.notify_clients(
                                b"\r\nBay: Stop failed. Check workspace status.\r\n",
                            );
                            return Err(error);
                        }
                    }
                };
                self.broker.take();
                self.scope.clear()?;
                if let Some((_, mut job)) = self.job.take() {
                    job.wait()?;
                }
                for mut shell in self.shells.drain(..) {
                    shell.child.wait()?;
                }
                let reply = format!(
                    "stopped · {}",
                    point.as_deref().unwrap_or("no new checkpoint")
                );
                if op != "emergency-stop" {
                    self.record_stop(ticket, "operator", op == "checkpoint-stop", point);
                }
                let _ = writeln!(s, "{reply}");
                return Ok(true);
            }
            "open" | "shell" | "watch" => {
                if op == "watch" {
                    self.watch(s)?;
                    return Ok(false);
                }
                if self.writer.is_some() {
                    writeln!(s, "occupied {}", self.lease)?;
                    return Ok(false);
                }
                if self.job.is_none() {
                    require!(
                        self.shells.is_empty() || op == "shell" || self.cfg.entry.kind == "shell",
                        "close extra shells before launching the configured entry"
                    );
                    if op == "open" && self.cfg.entry.kind == "none" {
                        self.empty.cancel();
                        writeln!(s, "running · no entry configured · use bay shell")?;
                        return Ok(false);
                    }
                    require_routes(&self.cfg, self.broker.as_ref())?;
                    if self.cfg.checkpoints.open() {
                        self.capture("open", None)?;
                    }
                    self.entry(op == "shell")?;
                } else if self.cfg.checkpoints.open() {
                    self.capture("reattach", None)?;
                }
                self.writer(s)?;
            }
            _ if op.starts_with("checkpoint ") => {
                let label = &op["checkpoint ".len()..];
                let point = self.capture("manual", (!label.is_empty()).then_some(label))?;
                self.problem = None;
                writeln!(s, "{point}")?;
            }
            _ => return self.control(s, op),
        }
        Ok(false)
    }
    fn pump(&mut self) -> Result<bool> {
        let Some((master, child)) = &mut self.job else {
            return Ok(false);
        };
        let mut buf = [0u8; 8192];
        loop {
            match master.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    self.screen.process(&buf[..n]);
                    if self
                        .writer
                        .as_mut()
                        .is_some_and(|s| s.write_all(&buf[..n]).is_err())
                    {
                        self.writer = None;
                    }
                    self.watchers.retain_mut(|s| s.write_all(&buf[..n]).is_ok());
                    if n == buf.len() {
                        break;
                    }
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.raw_os_error() == Some(libc::EIO) =>
                {
                    break;
                }
                Err(e) => return Err(e.into()),
            }
        }
        if let Some(writer) = &mut self.writer {
            if terminal::ready(writer.as_raw_fd(), -1, 0)?.0
                && terminal::forward(writer, master, &mut self.screen).is_err()
            {
                self.writer = None;
            }
        }
        if let Some(exit) = child.try_wait()? {
            if self.one_shot {
                let entry = &self.cfg.entry;
                if let Err(e) = bay_entry::record_exit(self.ws, &entry.argv, &entry.path()?, exit) {
                    self.problem = Some(format!("Could not record one-shot exit: {e}"));
                }
            }
            self.screen = terminal::Screen::default();
            self.job = None;
            self.writer = None;
            self.watchers.clear();
        }
        Ok(false)
    }
    // Sleep on every client and PTY, not just the primary's output.
    // Bound child reaping and lifecycle housekeeping even without an I/O event.
    fn wait_for_io(&self, listener: &UnixListener) -> Result<bool> {
        let mut fds = [libc::pollfd {
            fd: -1,
            events: libc::POLLIN,
            revents: 0,
        }; 4 + MAX_VIEWERS + 2 * MAX_SHELLS];
        let mut count = 0;
        let mut add = |fd| {
            fds[count].fd = fd;
            count += 1;
        };
        add(listener.as_raw_fd());
        if let Some((master, _)) = &self.job {
            add(master.as_raw_fd());
        }
        if let Some(writer) = &self.writer {
            add(writer.as_raw_fd());
        }
        if let Some(pending) = &self.pending {
            add(pending.socket.as_raw_fd());
        }
        for viewer in &self.watchers {
            add(viewer.as_raw_fd());
        }
        for shell in &self.shells {
            add(shell.master.as_raw_fd());
            if let Some(stream) = &shell.stream {
                add(stream.as_raw_fd());
            }
        }
        let timeout = if count > 1 || self.empty.armed(&self.cfg.lifecycle) {
            1000
        } else {
            -1
        };
        terminal::wait(&mut fds[..count], timeout)?;
        Ok(fds[0].revents != 0)
    }

    fn serve(&mut self, listener: UnixListener, launch_pin: &str) -> Result<()> {
        loop {
            let accept = self.wait_for_io(&listener)?;
            // The request body may arrive slowly. Timestamp the client census,
            // not the later serialization of that observation.
            let census_ms = if accept {
                bay_execution::resources::now_ms()
            } else {
                0
            };
            self.pump()?;
            if self.maintain(&listener)? {
                break;
            }
            if accept {
                let (mut stream, _) = listener.accept()?;
                stream.set_read_timeout(Some(Duration::from_millis(250)))?;
                stream.set_write_timeout(Some(Duration::from_millis(250)))?;
                if let Ok(op) = message(&mut stream) {
                    let selected = match selected(&op) {
                        Some((pin, _)) if pin != launch_pin => Err(Error::Refused(
                            "workspace settings changed; review again".into(),
                        )),
                        Some((_, action)) => Ok(action),
                        None => Ok(op.as_str()),
                    };
                    let opening = matches!(selected, Ok("open" | "shell"));
                    match selected.and_then(|action| self.handle(&mut stream, action, census_ms)) {
                        Ok(true) => break,
                        Ok(false) => (),
                        Err(e) => {
                            let _ = writeln!(stream, "err {}", e.to_string().replace('\n', " "));
                            if opening && self.job.is_none() && self.shells.is_empty() {
                                break;
                            }
                        }
                    }
                }
                // Frequent status observations must not indefinitely postpone
                // shutdown. Pending work still wins over the empty deadline.
                if self.job.is_none() && self.shells.is_empty() && self.maintain(&listener)? {
                    break;
                }
            }
            self.timed_save(&listener)?;
        }
        Ok(())
    }
}

fn selected(op: &str) -> Option<(&str, &str)> {
    op.strip_prefix("selected ")?
        .split_once(' ')
        .filter(|(_, action)| matches!(*action, "open" | "shell" | "start" | "watch"))
}

pub(crate) fn serve(root: &Path, ws: &Path) -> Result<()> {
    let lock = offline(ws)?;
    let cfg = config::load(root, ws)?;
    let launch_pin = config::digest(&cfg)?;
    require!(
        env::var("BAY_LAUNCH_PIN").ok().as_ref() == Some(&launch_pin),
        "workspace settings changed; review again"
    );
    let (scope, broker) = prepare(ws, &cfg)?;
    stop::announce(ws, scope.epoch)?;
    let sock = endpoint(&lock.workspace);
    let listener = UnixListener::bind(&sock)?;
    println!("ready");
    io::stdout().flush()?;
    let mut run = Run {
        ws,
        cfg,
        empty: empty::Monitor::new(scope.epoch),
        scope,
        samples: Default::default(),
        traffic: None,
        broker,
        writer: None,
        watchers: vec![],
        admissions: 0,
        job: None,
        one_shot: false,
        screen: Default::default(),
        lease: Uuid::new_v4(),
        pending: None,
        shells: vec![],
        last_save: Instant::now(),
        problem: None,
    };
    let result = run.serve(listener, &launch_pin);
    drop(run);
    fs::remove_file(sock)?;
    lock.workspace.sync_all()?;
    result
}
