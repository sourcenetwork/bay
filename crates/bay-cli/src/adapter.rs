//! Private host pipe. Never mount the transport in the workspace.
use crate::{
    Result,
    config::{self, Config},
    runtime, store,
};
use bay_execution::{
    self as api, Action, Hello, Kind, Receipt, Reply, Request, State, Target, Task, Usage, Welcome,
};
use sha2::{Digest, Sha256};
use std::{
    io::{self, BufRead, Write},
    os::unix::{fs::MetadataExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(crate) fn serve(root: &Path, owner: String, args: &[String]) -> Result<()> {
    let mut meter = None;
    let step;
    let read_only;
    let (observer, advance) = match args {
        [] => (None, None),
        [cmd, id, options @ ..]
            if matches!(
                cmd.as_str(),
                "resources" | "traffic" | "terminals" | "status" | "trials" | "history"
            ) =>
        {
            let feature = match (cmd.as_str(), options) {
                ("resources", []) => api::resources::FEATURE,
                ("traffic", []) => api::traffic::FEATURE,
                ("terminals", []) => api::terminals::FEATURE,
                ("trials", []) => api::trials::FEATURE,
                ("history", []) => api::history::FEATURE,
                ("status", []) => api::status::FEATURE,
                ("status", [flag]) if flag == "--git" => api::status::GIT_FEATURE,
                _ => {
                    return Err(crate::Error::Refused(
                        "unexpected observer arguments".into(),
                    ));
                }
            };
            let id = Uuid::parse_str(id)
                .map_err(|_| crate::Error::Refused("expected workspace UUID".into()))?;
            let ws = root.join("workspaces").join(id.to_string());
            store::private(&ws)?;
            let directory = std::fs::File::open(&ws)?;
            let cfg = config::load(root, &ws)?;
            meter = Some((ws, directory, cfg, [feature]));
            (None, None)
        }
        [cmd, ..] if cmd == "transfer" => {
            read_only = bay_transfer::TransferObserver::bind(args)?;
            (Some(&read_only), None)
        }
        [cmd, ..] if cmd == "advance" => {
            step = bay_transfer::TransferStep::bind(args)?;
            (Some(step.observer()), Some(&step))
        }
        _ => {
            return Err(crate::Error::Refused(
                "expected adapter, adapter resources UUID, adapter traffic UUID, adapter terminals UUID, adapter trials UUID, adapter history UUID, adapter status UUID [--git], adapter transfer or adapter advance"
                    .into(),
            ));
        }
    };
    let features: &[&str] = if let Some((_, _, _, features)) = &meter {
        features
    } else if advance.is_some() {
        &[api::TRANSFER_INSPECT, api::TRANSFER_ADVANCE]
    } else if observer.is_some() {
        &[api::TRANSFER_INSPECT]
    } else {
        api::FEATURES
    };
    // Hold the original inode open so a detached client cannot follow a
    // restored copy at the same path, even if the copy has the same owner.
    let registry = std::fs::File::open(root)?;
    let original = registry.metadata()?;
    let current = || -> Result<bool> {
        let named = root.symlink_metadata()?;
        Ok(
            (named.dev(), named.ino()) == (original.dev(), original.ino())
                && store::owner(root)? == owner,
        )
    };
    let mut stale = false;
    let mut reader = io::stdin().lock();
    let mut writer = io::stdout().lock();
    let hello: Hello = api::read_json(&mut reader)?;
    require!(
        hello.major == 1
            && (advance.is_none() || hello.required.iter().any(|s| s == api::TRANSFER_ADVANCE))
            && (meter.is_none() || hello.required.iter().any(|s| s == features[0]))
            && hello
                .required
                .iter()
                .all(|f| features.contains(&f.as_str())),
        "unsupported protocol or required capability"
    );
    api::write_json(
        &mut writer,
        &Welcome {
            major: 1,
            features: features.iter().map(|s| s.to_string()).collect(),
            owner: owner.clone(),
            max_data: api::MAX_DATA,
            max_ms: api::MAX_MS,
        },
    )?;
    writer.flush()?;
    while !reader.fill_buf()?.is_empty() {
        let req: Request = api::read_json(&mut reader)?;
        let bytes = Kind::Input.read(&mut reader)?;
        let mut response = Response::new(req.request);
        stale = stale || !current().unwrap_or(false);
        if stale {
            response.meta.state = State::Stale;
        } else if let Some((ws, directory, cfg, [feature])) = &meter {
            let valid = || -> Result<bool> {
                store::private(ws)?;
                let pinned = directory.metadata()?;
                let named = ws.symlink_metadata()?;
                Ok((pinned.dev(), pinned.ino()) == (named.dev(), named.ino())
                    && config::load(root, ws)? == *cfg)
            };
            response.meta.state = match (*feature, req.action) {
                _ if !valid().unwrap_or(false) => {
                    stale = true;
                    State::Stale
                }
                (
                    api::traffic::FEATURE,
                    Action::Traffic {
                        owner,
                        workspace,
                        generation,
                    },
                )
                | (
                    api::history::FEATURE,
                    Action::History {
                        owner,
                        workspace,
                        generation,
                    },
                )
                | (
                    api::trials::FEATURE,
                    Action::Trials {
                        owner,
                        workspace,
                        generation,
                    },
                )
                | (
                    api::resources::FEATURE,
                    Action::Resources {
                        owner,
                        workspace,
                        generation,
                    },
                )
                | (
                    api::terminals::FEATURE,
                    Action::Terminals {
                        owner,
                        workspace,
                        generation,
                    },
                )
                | (
                    api::status::FEATURE,
                    Action::Status {
                        owner,
                        workspace,
                        generation,
                        git: false,
                    },
                )
                | (
                    api::status::GIT_FEATURE,
                    Action::Status {
                        owner,
                        workspace,
                        generation,
                        git: true,
                    },
                ) if bytes.is_empty() => {
                    if owner != cfg.owner || workspace != cfg.id || generation != cfg.generation {
                        State::Stale
                    } else {
                        'sample: {
                            let mut started = matches!(
                                *feature,
                                api::status::FEATURE
                                    | api::status::GIT_FEATURE
                                    | api::trials::FEATURE
                                    | api::history::FEATURE
                            )
                            .then(api::resources::now_ms);
                            let reading = match *feature {
                                api::traffic::FEATURE => {
                                    let sample =
                                        crate::resource_view::traffic::Reading::read(ws, cfg)
                                            .observation();
                                    // A cached sample can already be nearly a second old.
                                    started = Some(sample.monotonic_ms);
                                    Some(serde_json::to_vec(&sample)?)
                                }
                                api::history::FEATURE => match recent(ws, cfg, started.unwrap()) {
                                    Ok(value) => Some(serde_json::to_vec(&value)?),
                                    Err(state) => break 'sample state,
                                },
                                api::trials::FEATURE => {
                                    match crate::trial::inventory(root, cfg, started.unwrap()) {
                                        Ok(value) => Some(serde_json::to_vec(&value)?),
                                        Err(crate::Error::Busy(_)) => {
                                            break 'sample State::Capacity;
                                        }
                                        Err(_) => None,
                                    }
                                }
                                api::terminals::FEATURE => {
                                    let sample = runtime::terminals(ws, cfg);
                                    started = Some(sample.monotonic_ms);
                                    Some(serde_json::to_vec(&sample)?)
                                }
                                api::resources::FEATURE => Some(serde_json::to_vec(
                                    &crate::resource_view::sample(ws, cfg),
                                )?),
                                _ => crate::dashboard::indicator_snapshot(
                                    root,
                                    ws,
                                    cfg,
                                    *feature == api::status::GIT_FEATURE,
                                )
                                .ok()
                                .map(|status| {
                                    serde_json::to_vec(&serde_json::json!({
                                        "monotonic_ms":started, "status":status
                                    }))
                                })
                                .transpose()?,
                            };
                            if let Some(reading) = reading
                                .filter(|_| valid().unwrap_or(false) && current().unwrap_or(false))
                            {
                                if started.is_some_and(|start| {
                                    api::resources::now_ms().saturating_sub(start)
                                        >= api::status::MAX_AGE_MS
                                }) {
                                    State::TimedOut
                                } else {
                                    response.out = reading;
                                    State::Ready
                                }
                            } else {
                                stale = true;
                                State::Stale
                            }
                        }
                    }
                }
                _ => State::PolicyDenied,
            };
        } else if let Some(bound) = observer {
            response.meta.state = transfer_request(
                root,
                &owner,
                bound,
                advance,
                req.action,
                &bytes,
                &mut response.out,
            );
        } else if dispatch(root, req.action, &bytes, &mut response).is_err() {
            response = Response::new(req.request);
        }
        api::write_json(&mut writer, &response.meta)?;
        Kind::Output.write(&mut writer, &response.out)?;
        Kind::Error.write(&mut writer, &response.err)?;
        writer.flush()?;
    }
    Ok(())
}

fn recent(
    ws: &Path,
    cfg: &Config,
    monotonic_ms: u64,
) -> std::result::Result<api::history::Observation, State> {
    let (retained, events) = bay_history::recent_events(ws).map_err(|err| match err {
        bay_history::Error::Filesystem(rustix::io::Errno::AGAIN) => State::Capacity,
        _ => State::SetupFailed,
    })?;
    let value = api::history::Observation {
        workspace: cfg.id,
        generation: cfg.generation,
        monotonic_ms,
        retained,
        events: events
            .into_iter()
            .map(|e| api::history::Event {
                sequence: e.sequence,
                cause: e.cause,
                protected: e.protected,
                pinned: e.pinned,
                session: e.session,
                incomplete: e.incomplete,
            })
            .collect(),
    };
    if !value.valid_for(cfg.id, cfg.generation, monotonic_ms) {
        return Err(State::SetupFailed);
    }
    Ok(value)
}

fn transfer_request(
    root: &Path,
    owner: &str,
    bound: &bay_transfer::TransferObserver,
    advance: Option<&bay_transfer::TransferStep>,
    action: Action,
    input: &[u8],
    out: &mut Vec<u8>,
) -> State {
    if !input.is_empty() {
        return State::PolicyDenied;
    }
    let (expected, transfer, step) = match (action, advance) {
        (Action::TransferInspect { owner, transfer }, _) => (owner, transfer, None),
        (
            Action::TransferAdvance {
                owner,
                transfer,
                verified_bytes,
            },
            Some(step),
        ) => (owner, transfer, Some((step, verified_bytes))),
        _ => return State::PolicyDenied,
    };
    if !bound.matches(transfer) || owner != expected {
        return State::Stale;
    }
    let result = match step {
        Some((step, offset)) => step.advance(root, offset),
        None => bound.inspect(root).map(Some),
    };
    match result {
        Ok(Some(progress)) => {
            *out = progress;
            State::Ready
        }
        Ok(None) => State::Stale,
        Err(bay_transfer::Error::ProgressLimit) => State::PolicyDenied,
        Err(_) => State::SetupFailed,
    }
}

struct Response {
    meta: Reply,
    out: Vec<u8>,
    err: Vec<u8>,
}
impl Response {
    fn new(id: Uuid) -> Self {
        Self {
            meta: Reply::new(id, State::SetupFailed),
            out: vec![],
            err: vec![],
        }
    }
    fn finish(&mut self, receipt: Receipt, replay: bool) {
        self.meta.state = receipt.state;
        self.meta.receipt = Some(receipt);
        self.meta.replay = replay;
    }
}
fn target(ws: &Path, cfg: &Config, access: Option<&crate::trial::Access>) -> Result<Target> {
    // Bind the approved tool set, not the bytes of a large executable on each call.
    // Old workspaces with inline ELFs need a full recipe review.
    let dir = ws.join("tools");
    let policy = if dir.try_exists()? {
        store::private(&dir)?;
        let mut pins = Vec::new();
        for name in bay_sandbox::tools::NAMES {
            let path = dir.join(name);
            if path.try_exists()? {
                if std::os::unix::fs::MetadataExt::mode(&path.symlink_metadata()?) & 0o7777 != 0o400
                {
                    pins.push((
                        name,
                        bay_sandbox::tools::installed_digest(ws, name)?.unwrap_or_default(),
                    ));
                } else {
                    pins.push((name, store::read(&path)?));
                }
            }
        }
        config::digest(&(cfg, pins))?
    } else {
        config::digest(cfg)?
    };
    let policy = match access.and_then(|a| a.model.as_ref()) {
        Some(model) => config::digest(&(&policy, model))?,
        None => policy,
    };
    Ok(Target {
        workspace: cfg.id,
        owner: cfg.owner.clone(),
        generation: cfg.generation,
        policy,
    })
}
pub(crate) fn trial_exec(root: &Path, id: Uuid, argv: Vec<String>) -> Result<()> {
    let ws = root.join("trials").join(id.to_string());
    store::private(&ws)?;
    let cfg = config::load(root, &ws)?;
    let target = target(&ws, &cfg, Some(&crate::trial::access(&ws, &cfg)?))?;
    let task = Task::Exec {
        argv,
        timeout_ms: api::MAX_MS,
        limit: api::MAX_DATA,
    };
    let mut response = Response::new(Uuid::new_v4());
    dispatch(
        root,
        Action::Run {
            target,
            operation: Uuid::new_v4(),
            task,
        },
        &[],
        &mut response,
    )?;
    io::stdout().write_all(&response.out)?;
    io::stderr().write_all(&response.err)?;
    require!(
        response.meta.state == State::Exited,
        "Trial execution: {:?}",
        response.meta.state
    );
    let receipt = response.meta.receipt.unwrap();
    require!(
        !receipt.stdout_truncated && !receipt.stderr_truncated,
        "Trial output truncated"
    );
    match receipt.code {
        Some(0) => Ok(()),
        code => Err(crate::Error::Exit(code.unwrap_or(1) as u8)),
    }
}
fn dispatch(root: &Path, action: Action, input: &[u8], response: &mut Response) -> Result<()> {
    use crate::group::Observation;
    let id = match action {
        Action::Resources { .. }
        | Action::Traffic { .. }
        | Action::Terminals { .. }
        | Action::Trials { .. }
        | Action::History { .. }
        | Action::Status { .. }
        | Action::TransferInspect { .. }
        | Action::TransferAdvance { .. } => {
            response.meta.state = State::Unsupported;
            return Ok(());
        }
        Action::GroupWriters {
            ref owner,
            group,
            revision,
        }
        | Action::GroupInventory {
            ref owner,
            group,
            revision,
        }
        | Action::GroupCheck {
            ref owner,
            group,
            revision,
        } => {
            let kind = match action {
                Action::GroupWriters { .. } => Observation::Writers,
                Action::GroupCheck { .. } => Observation::Check,
                _ => Observation::Inventory,
            };
            if !input.is_empty() {
                response.meta.state = State::PolicyDenied;
            } else if let Some(graph) =
                crate::group::observation(root, owner, group, revision, kind)?
            {
                if graph.len() > api::MAX_DATA {
                    response.meta.state = State::Capacity;
                } else {
                    response.out = graph;
                    response.meta.state = State::Ready;
                }
            } else {
                response.meta.state = State::Stale;
            }
            return Ok(());
        }
        Action::Provision(spec) => {
            require!(input.is_empty(), "unexpected lifecycle input");
            let workspace = spec.operation;
            crate::trial::provision(root, spec)?;
            return dispatch(root, Action::Inspect { workspace }, input, response);
        }
        Action::Dispose {
            operation,
            approval,
        } => {
            require!(input.is_empty(), "unexpected lifecycle input");
            crate::trial::dispose(root, operation, approval)?;
            response.meta.state = State::Collected;
            return Ok(());
        }
        Action::Inspect { workspace } | Action::Receipt { workspace, .. } => workspace,
        Action::Run { ref target, .. }
        | Action::Cancel { ref target, .. }
        | Action::Download { ref target, .. } => target.workspace,
    };
    let trial = root.join("trials").join(id.to_string());
    let normal = root.join("workspaces").join(id.to_string());
    let is_trial = trial.try_exists()?;
    let ws = if is_trial {
        store::private(&root.join("trials"))?;
        require!(!normal.try_exists()?, "ambiguous identity");
        trial
    } else {
        normal
    };
    store::private(&ws)?;
    let cfg = config::load(root, &ws)?;
    if !input.is_empty()
        && !matches!(
            action,
            Action::Run {
                task: Task::Exec { .. } | Task::Upload { .. },
                ..
            }
        )
    {
        response.meta.state = State::PolicyDenied;
        return Ok(());
    }
    match action {
        Action::Receipt { operation, .. } => return observe(&ws, &cfg, operation, None, response),
        Action::Cancel { target, operation } => {
            return observe(&ws, &cfg, operation, Some(target), response);
        }
        _ => (),
    }
    if cfg.barrier.kind != "process"
        || cfg.network.mode != "off"
        || cfg.workspace.original().is_some()
    {
        response.meta.state = State::Unsupported;
        return Ok(());
    }
    // Even a stale client can send these requests. Do not recover an old
    // supervisor or finish a host restore on the client's behalf.
    let _guard = match runtime::inspect_stopped(&ws) {
        Ok(lock) => lock,
        Err(error) => {
            response.meta.state = if matches!(error, crate::Error::Busy(_)) {
                State::Capacity
            } else {
                State::CleanupPending
            };
            return Ok(());
        }
    };
    let current = config::load(root, &ws)?;
    if current != cfg {
        response.meta.state = State::Stale;
        return Ok(());
    }
    if crate::workspace::present(&ws.join("original.json"))?
        || (current.workspace.exchange && bay_reconcile::ensure_ready(&ws).is_err())
    {
        response.meta.state = State::CleanupPending;
        return Ok(());
    }
    let access = is_trial
        .then(|| crate::trial::access(&ws, &current))
        .transpose()?;
    let active = target(&ws, &current, access.as_ref())?;
    let deadline = if let Some(lease) = &access {
        let ms = lease.remaining_ms;
        if ms == 0 {
            response.meta.state = State::PolicyDenied;
            return Ok(());
        }
        Some(Instant::now() + Duration::from_millis(ms))
    } else {
        None
    };
    match action {
        Action::Inspect { .. } => {
            response.meta.target = Some(active);
            response.meta.state = State::Ready;
        }
        Action::Download { target, path } if target == active => {
            let (bundle, data) = api::download(&ws.join("project"), &path)?;
            response.meta.bundle = Some(bundle);
            response.out = data;
            response.meta.state = State::Collected;
        }
        Action::Run {
            target,
            operation,
            task,
        } if target == active => {
            let job = Job {
                access: access.as_ref(),
                deadline,
                ws: &ws,
                cfg: &current,
                target,
                operation,
            };
            job.run(task, input, response)?;
        }
        _ => response.meta.state = State::Stale,
    }
    Ok(())
}

fn journal(ws: &Path, operation: Uuid) -> PathBuf {
    ws.join("operations").join(operation.to_string())
}
fn observe(
    ws: &Path,
    cfg: &Config,
    op: Uuid,
    cancel: Option<Target>,
    response: &mut Response,
) -> Result<()> {
    let dir = journal(ws, op);
    store::private(&dir)?;
    let mut receipt: Receipt = serde_json::from_str(&store::read(&dir.join("receipt"))?)?;
    require!(
        receipt.target.workspace == cfg.id
            && receipt.target.owner == cfg.owner
            && receipt.operation == op,
        "wrong operation owner"
    );
    if receipt.state == State::Running {
        if let Ok(_guard) = store::lock(&dir) {
            // A lost writer must never turn a receipt lookup into another execution.
            receipt = serde_json::from_str(&store::read(&dir.join("receipt"))?)?;
            if receipt.state == State::Running {
                receipt.state = if ws.join("scope").try_exists()? {
                    State::CleanupPending
                } else {
                    State::Lost
                };
            }
        } else if let Some(expected) = cancel {
            if expected != receipt.target {
                response.meta.state = State::Stale;
                return Ok(());
            }
            store::put(&dir.join("cancel"), b"")?;
            response.meta.state = State::CancelRequested;
            return Ok(());
        }
    }
    response.finish(receipt, true);
    Ok(())
}
struct Job<'a> {
    access: Option<&'a crate::trial::Access>,
    deadline: Option<Instant>,
    ws: &'a Path,
    cfg: &'a Config,
    target: Target,
    operation: Uuid,
}
impl Job<'_> {
    fn run(&self, task: Task, input: &[u8], response: &mut Response) -> Result<()> {
        let dir = journal(self.ws, self.operation);
        store::dir(dir.parent().unwrap())?;
        store::dir(&dir)?;
        let _lease = store::lock(&dir)?;
        let path = dir.join("receipt");
        let digest = config::digest(&(&self.target, &task, Sha256::digest(input).as_slice()))?;
        if path.try_exists()? {
            let mut receipt: Receipt = serde_json::from_str(&store::read(&path)?)?;
            if receipt.digest != digest || receipt.operation != self.operation {
                response.meta.state = State::Stale;
                return Ok(());
            }
            if receipt.state == State::Running {
                receipt.state = State::Lost;
            }
            response.finish(receipt, true);
            return Ok(());
        }
        let mut receipt = Receipt {
            operation: self.operation,
            target: self.target.clone(),
            digest,
            state: State::Running,
            code: None,
            signal: None,
            checkpoint: None,
            stdout_truncated: false,
            stderr_truncated: false,
            usage: Usage {
                input_bytes: input.len(),
                ..Usage::default()
            },
        };
        let start = Instant::now();
        store::put(&path, &serde_json::to_vec(&receipt)?)?;
        let result = self.perform(task, input, &mut receipt, response);
        if result.is_err() {
            receipt.state = if self.ws.join("scope").try_exists()? {
                State::CleanupPending
            } else if receipt.state == State::Running {
                State::SetupFailed
            } else {
                State::Lost
            };
        }
        receipt.usage.elapsed_ms = start.elapsed().as_millis() as u64;
        receipt.usage.stdout_bytes = response.out.len();
        receipt.usage.stderr_bytes = response.err.len();
        store::put(&path, &serde_json::to_vec(&receipt)?)?;
        response.finish(receipt, false);
        Ok(())
    }
    fn perform(
        &self,
        task: Task,
        input: &[u8],
        record: &mut Receipt,
        response: &mut Response,
    ) -> Result<()> {
        match task {
            Task::Checkpoint {} => {
                record.checkpoint = Some(crate::sealed::automatic::save(
                    self.ws, self.cfg, "manual", None, None,
                )?);
                record.state = State::Collected;
            }
            Task::Upload { bundle } => {
                api::upload(&self.ws.join("project"), &bundle, input)?;
                record.state = State::Collected;
            }
            Task::Exec {
                argv,
                timeout_ms,
                limit,
            } => {
                if !(1..=api::MAX_MS).contains(&timeout_ms)
                    || limit > api::MAX_DATA
                    || argv.is_empty()
                {
                    record.state = State::PolicyDenied;
                    return Ok(());
                }
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let deadline = self
                    .deadline
                    .map_or(deadline, |expiry| expiry.min(deadline));
                let exec = Batch {
                    argv,
                    input,
                    deadline,
                    limit,
                };
                self.execute(exec, record, response)?;
            }
        }
        Ok(())
    }
    fn execute(
        &self,
        exec: Batch<'_>,
        record: &mut Receipt,
        response: &mut Response,
    ) -> Result<()> {
        let (scope, broker) = runtime::prepare(self.ws, self.cfg)?;
        let broker = match self.access {
            Some(access) => access.broker(self.ws.parent().unwrap().parent().unwrap())?,
            None => broker,
        };
        let policy = &self.cfg.checkpoints;
        if policy.open() {
            crate::sealed::automatic::save(self.ws, self.cfg, "open", None, None)?;
        }
        let (mut command, mut ready) = bay_sandbox::batch_ready(
            self.ws,
            &exec.argv,
            &self.cfg.entry.path()?,
            broker.as_ref().map(bay_broker::Broker::socket),
        )?;
        scope.join(&mut command)?;
        let cancel = journal(self.ws, self.operation).join("cancel");
        let stop = runtime::batch::Stop::bind(self.ws, self.cfg)?;
        let emergency = std::cell::Cell::new(false);
        let control = api::Control {
            deadline: exec.deadline,
            limit: exec.limit,
            cancelled: &|| {
                emergency.set(stop.requested(&scope).unwrap_or(true));
                emergency.get() || cancel.try_exists().unwrap_or(true)
            },
            clear: &|| scope.clear().map_err(io::Error::other),
        };
        if Instant::now() >= exec.deadline {
            record.state = State::TimedOut;
            return Ok(());
        }
        if (control.cancelled)() {
            record.state = State::Cancelled;
            return Ok(());
        }
        record.state = State::Lost;
        runtime::require_routes(self.cfg, broker.as_ref())?;
        let output = api::run(&mut command, exec.input, control)?;
        // A child may exit between the pump's cancellation polls.
        if !emergency.get() {
            emergency.set(stop.emergency()?);
        }
        drop(stop);
        drop(command);
        let admitted = io::Read::read(&mut ready, &mut [0u8; 1])? == 1;
        scope.account(&mut record.usage);
        drop(scope);
        runtime::retired(self.ws)?;
        record.code = output.status.code();
        record.signal = output.status.signal();
        record.stdout_truncated = output.stdout_truncated;
        record.stderr_truncated = output.stderr_truncated;
        response.out = output.stdout;
        response.err = output.stderr;
        if !emergency.get() {
            record.checkpoint = runtime::finish(self.ws, self.cfg, false, None)?;
        }
        record.state = if output.cancelled || emergency.get() {
            State::Cancelled
        } else if output.timed_out {
            State::TimedOut
        } else if !admitted {
            State::SetupFailed
        } else {
            State::Exited
        };
        Ok(())
    }
}
struct Batch<'a> {
    argv: Vec<String>,
    input: &'a [u8],
    deadline: Instant,
    limit: usize,
}
