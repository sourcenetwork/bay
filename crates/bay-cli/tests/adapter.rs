use bay_execution::{Action, Bundle, Client, Entry, Kind, Reply, Request, State, Target, Task};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;
struct Host {
    dir: tempfile::TempDir,
    id: Uuid,
}
struct Pipe {
    child: Child,
    client: Client<ChildStdout, ChildStdin>,
}
impl Drop for Pipe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Host {
    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bay"));
        cmd.env_clear()
            .env("BAY_HOME", self.dir.path().join("state"))
            .current_dir(self.dir.path());
        cmd
    }
    fn cli(&self, args: &[&str]) -> String {
        let out = self.command().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }
    fn new() -> Self {
        let mut host = Self {
            dir: tempfile::tempdir().unwrap(),
            id: Uuid::nil(),
        };
        host.cli(&["init"]);
        host.id = host
            .cli(&["enroll", "trial", "--empty", "--network", "off", "--yes"])
            .parse()
            .unwrap();
        host
    }
    fn connect(&self) -> Pipe {
        self.pipe(&[], "batch")
    }
    fn pipe(&self, args: &[&str], feature: &str) -> Pipe {
        let mut child = self
            .command()
            .arg("adapter")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let client = Client::connect(
            child.stdout.take().unwrap(),
            child.stdin.take().unwrap(),
            vec![feature.into()],
        )
        .unwrap();
        Pipe { child, client }
    }
    fn workspace(&self) -> std::path::PathBuf {
        self.dir
            .path()
            .join("state/workspaces")
            .join(self.id.to_string())
    }
}
impl Pipe {
    fn call(&mut self, action: Action, data: &[u8]) -> (Reply, Vec<u8>, Vec<u8>) {
        self.client
            .call(
                &Request {
                    request: Uuid::new_v4(),
                    action,
                },
                data,
            )
            .unwrap()
    }
    fn inspect(&mut self, id: Uuid) -> Target {
        self.call(Action::Inspect { workspace: id }, &[])
            .0
            .target
            .unwrap()
    }
}
#[test]
fn batch_refuses_unsettled_custody_before_read_or_mutation() {
    let host = Host::new();
    let mut pipe = host.connect();
    let id = host.id;
    let target = pipe.inspect(id);
    let ws = host.workspace();
    fs::write(ws.join("project/data"), "private").unwrap();
    let operation = Uuid::new_v4();
    for marker in [
        "updating",
        "machine.json",
        "migrating",
        "scope",
        "original.json",
        "history/capture",
        "history/restore-stage",
    ] {
        let file = ws.join(marker);
        for dangling in [false, true] {
            if dangling {
                std::os::unix::fs::symlink("absent", &file).unwrap();
            } else {
                fs::write(&file, b"unsettled").unwrap();
            }
            for request in [
                Action::Inspect { workspace: id },
                Action::Download {
                    target: target.clone(),
                    path: "data".into(),
                },
                Action::Run {
                    target: target.clone(),
                    operation,
                    task: Task::Checkpoint {},
                },
            ] {
                let (reply, out, err) = pipe.call(request, &[]);
                assert_eq!(reply.state, State::CleanupPending, "{marker}");
                assert!(reply.target.is_none() && reply.receipt.is_none());
                assert!(out.is_empty() && err.is_empty());
                if dangling {
                    assert_eq!(
                        fs::read_link(&file).unwrap(),
                        std::path::Path::new("absent")
                    );
                } else {
                    assert_eq!(fs::read(&file).unwrap(), b"unsettled");
                }
                assert!(!ws.join("operations").join(operation.to_string()).exists());
            }
            fs::remove_file(&file).unwrap();
        }
    }
    assert_eq!(pipe.inspect(id), target);
}

#[test]
fn observing_new_configuration_retires_the_old_meter_even_after_rollback() {
    use bay_execution::{Error, resources::FEATURE};
    let host = Host::new();
    let target = host.connect().inspect(host.id);
    let lock = host.workspace().join("bay.lock");
    let original = fs::read(&lock).unwrap();
    let mut pipe = host.pipe(&["resources", &host.id.to_string()], FEATURE);
    host.cli(&["rename", "changed", "--id", &host.id.to_string()]);
    let new = host.connect().inspect(host.id);
    assert_ne!(new.generation, target.generation);
    assert!(matches!(
        pipe.client
            .resources(&new.owner, new.workspace, new.generation),
        Err(Error::Resources(State::Stale))
    ));
    fs::write(lock, original).unwrap();
    assert!(matches!(
        pipe.client
            .resources(&target.owner, target.workspace, target.generation),
        Err(Error::Resources(State::Stale))
    ));
    host.pipe(&["resources", &host.id.to_string()], FEATURE)
        .client
        .resources(&target.owner, target.workspace, target.generation)
        .unwrap();
}

#[test]
fn status_observers_pin_generation_and_cannot_opt_into_a_git_probe() {
    use bay_execution::status::{FEATURE, GIT_FEATURE};
    let host = Host::new();
    let mut ordinary = host.connect();
    let target = ordinary.inspect(host.id);
    let request = |git| Action::Status {
        owner: target.owner.clone(),
        workspace: host.id,
        generation: target.generation,
        git,
    };
    assert_eq!(
        ordinary.call(request(false), &[]).0.state,
        State::Unsupported
    );
    let id = host.id.to_string();
    let mut limited = host.pipe(&["status", &id], FEATURE);
    let read = |pipe: &mut Pipe, git| {
        pipe.client
            .status(&target.owner, host.id, target.generation, git)
    };
    assert_eq!(limited.client.welcome.features, [FEATURE]);
    let first = read(&mut limited, false).unwrap();
    assert_eq!(first.status.name, "trial");
    assert_eq!(first.status.git_state, "not_requested");
    assert!(first.status.git.is_none());
    assert!(read(&mut limited, true).is_err());
    let mut git = host.pipe(&["status", &id, "--git"], GIT_FEATURE);
    let mut observed = read(&mut git, true).unwrap();
    assert_eq!(observed.status.git.as_ref().unwrap().kind, "none");
    let now = observed.monotonic_ms;
    let valid = |value: &bay_execution::status::Observation, age| {
        value.valid_for(host.id, target.generation, true, now + age)
    };
    assert!(valid(&observed, 1999));
    assert!(!valid(&observed, 2000));
    assert!(!observed.valid_for(host.id, target.generation, true, now - 1));
    observed.status.exchange_blocked = true;
    observed.status.attention = true;
    for barrier in ["microvm", "fullvm"] {
        observed.status.barrier = barrier.into();
        assert!(!valid(&observed, 0));
    }
    observed.status.barrier = "process".into();
    assert!(valid(&observed, 0));
    observed.status.exchange_blocked = false;
    observed.status.attention = false;
    observed.status.git.as_mut().unwrap().dirty = 1;
    assert!(!valid(&observed, 0));
    observed.status.git.as_mut().unwrap().dirty = 0;
    observed.status.name.push('\n');
    assert!(!valid(&observed, 0));
    assert_eq!(git.call(request(false), &[]).0.state, State::PolicyDenied);
    for (action, input) in [
        (request(true), &[][..]),
        (request(false), &b"x"[..]),
        (Action::Inspect { workspace: host.id }, &[][..]),
        (
            Action::Terminals {
                owner: target.owner.clone(),
                workspace: host.id,
                generation: target.generation,
            },
            &[][..],
        ),
        (
            exec(&target, Uuid::new_v4(), "touch forbidden", 1000),
            &[][..],
        ),
    ] {
        let (reply, out, err) = limited.call(action, input);
        assert_eq!(reply.state, State::PolicyDenied);
        assert!(out.is_empty() && err.is_empty());
    }
    for (owner, workspace, generation) in [
        ("wrong", host.id, target.generation),
        (&*target.owner, Uuid::new_v4(), target.generation),
        (&*target.owner, host.id, target.generation + 1),
    ] {
        let (reply, out, _) = limited.call(
            Action::Status {
                owner: owner.into(),
                workspace,
                generation,
                git: false,
            },
            &[],
        );
        assert_eq!(reply.state, State::Stale);
        assert!(out.is_empty());
    }
    assert!(read(&mut limited, false).is_ok());
    host.cli(&["rename", "changed", "--id", &id]);
    assert_eq!(limited.call(request(false), &[]).0.state, State::Stale);
    assert_eq!(git.call(request(true), &[]).0.state, State::Stale);
    assert!(!host.workspace().join("control.sock").exists());
    assert!(!host.workspace().join("project/forbidden").exists());
}

#[test]
fn history_observer_is_bounded_and_never_repairs_or_exposes_labels() {
    let host = Host::new();
    let target = host.connect().inspect(host.id);
    let id = host.id.to_string();
    let mut pipe = host.pipe(&["history", &id], bay_execution::history::FEATURE);
    let query = || Action::History {
        workspace: host.id,
        owner: target.owner.clone(),
        generation: target.generation,
    };
    let read = |pipe: &mut Pipe| {
        pipe.client
            .history(&target.owner, host.id, target.generation)
            .unwrap()
    };
    let initial = read(&mut pipe);
    assert_eq!(initial.events[0].cause, "beginning");
    assert!(initial.events[0].protected);
    for _ in 0..6 {
        host.cli(&["checkpoint", "--id", &id, "--label", "PRIVATE-label"]);
        let points: serde_json::Value =
            serde_json::from_str(&host.cli(&["checkpoint", "list", "--id", &id])).unwrap();
        let point = points[0]["id"].as_str().unwrap();
        let plan: serde_json::Value =
            serde_json::from_str(&host.cli(&["checkpoint", "pin", point, "--id", &id, "-n"]))
                .unwrap();
        host.cli(&[
            "checkpoint",
            "pin",
            point,
            "--id",
            &id,
            "--confirm",
            plan["plan_id"].as_str().unwrap(),
        ]);
    }
    let data = read(&mut pipe);
    assert_eq!(data.retained, 7);
    assert_eq!(
        data.events.iter().map(|e| e.sequence).collect::<Vec<_>>(),
        [7, 6, 5, 4, 3]
    );
    assert!(
        data.events
            .iter()
            .all(|e| e.pinned && !e.protected && e.cause == "manual")
    );
    let raw = String::from_utf8(pipe.call(query(), &[]).1).unwrap();
    assert!(!raw.contains("PRIVATE") && !raw.contains("label") && !raw.contains("path"));
    let history = host.workspace().join("history");
    let lock = fs::File::open(&history).unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    assert_eq!(pipe.call(query(), &[]).0.state, State::Capacity);
    drop(lock);
    let marker = history.join("capture");
    fs::write(&marker, "1").unwrap();
    let (reply, out, err) = pipe.call(query(), &[]);
    assert_eq!(reply.state, State::SetupFailed);
    assert!(out.is_empty() && err.is_empty() && marker.exists());
    fs::remove_file(&marker).unwrap();
    std::os::unix::fs::symlink("missing", &marker).unwrap();
    let (reply, out, err) = pipe.call(query(), &[]);
    assert_eq!(reply.state, State::SetupFailed);
    assert!(out.is_empty() && err.is_empty() && marker.is_symlink());
    assert!(
        bay_history::index_summary(&host.workspace())
            .unwrap()
            .interrupted
    );
    bay_history::reconcile(&host.workspace()).unwrap();
    assert!(!marker.is_symlink());
    assert_eq!(read(&mut pipe).retained, 7);
    assert_eq!(pipe.call(query(), b"x").0.state, State::PolicyDenied);
    assert_eq!(
        pipe.call(Action::Inspect { workspace: host.id }, &[])
            .0
            .state,
        State::PolicyDenied
    );
    assert_eq!(
        host.connect().call(query(), &[]).0.state,
        State::Unsupported
    );
    host.cli(&["rename", "changed", "--id", &id]);
    assert_eq!(pipe.call(query(), &[]).0.state, State::Stale);
}

#[test]
fn trial_inventory_follows_only_the_original_parent_without_execution_rights() {
    let host = Host::new();
    let target = host.connect().inspect(host.id);
    let id = host.id.to_string();
    let mut pipe = host.pipe(&["trials", &id], bay_execution::trials::FEATURE);
    let query = || Action::Trials {
        workspace: host.id,
        owner: target.owner.clone(),
        generation: target.generation,
    };
    assert!(
        pipe.client
            .trials(&target.owner, host.id, target.generation)
            .unwrap()
            .trials
            .is_empty()
    );
    let lock = fs::File::open(host.dir.path().join("state")).unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    let (busy, out, err) = pipe.call(query(), &[]);
    assert_eq!(busy.state, State::Capacity);
    assert!(out.is_empty() && err.is_empty());
    drop(lock);
    let other = host.cli(&["enroll", "other", "--empty", "--network", "off", "--yes"]);
    let create = |parent: &str| {
        let project = host
            .dir
            .path()
            .join("state/workspaces")
            .join(parent)
            .join("project");
        fs::write(project.join("private-filename"), "private-content").unwrap();
        host.cli(&["checkpoint", "--id", parent]);
        let mut args = vec![
            "trial",
            "create",
            "--id",
            parent,
            "--path",
            "private-filename",
            "-n",
        ];
        let plan: serde_json::Value = serde_json::from_str(&host.cli(&args)).unwrap();
        args.pop();
        args.extend(["--confirm", plan["plan_id"].as_str().unwrap()]);
        host.cli(&args)
    };
    let secret = create(&other);
    let child = create(&id);
    let reading = pipe
        .client
        .trials(&target.owner, host.id, target.generation)
        .unwrap();
    assert_eq!(reading.trials.len(), 1);
    assert_eq!(reading.trials[0].id.to_string(), child);
    assert_eq!(reading.trials[0].inputs, 1);
    assert!(!reading.trials[0].expired);
    let raw = String::from_utf8(pipe.call(query(), &[]).1).unwrap();
    assert!(!raw.contains("private-") && !raw.contains(&secret) && !raw.contains(&other));
    assert_eq!(
        host.connect().call(query(), &[]).0.state,
        State::Unsupported
    );
    for (action, data) in [
        (query(), &b"x"[..]),
        (Action::Inspect { workspace: host.id }, &[][..]),
        (
            exec(&target, Uuid::new_v4(), "touch forbidden", 1000),
            &[][..],
        ),
    ] {
        let (reply, out, err) = pipe.call(action, data);
        assert_eq!(reply.state, State::PolicyDenied);
        assert!(out.is_empty() && err.is_empty() && reply.target.is_none());
    }
    host.cli(&["rename", "renamed", "--id", &id]);
    assert_eq!(pipe.call(query(), &[]).0.state, State::Stale);
    assert!(!host.workspace().join("project/forbidden").exists());
}

#[test]
fn traffic_observation_is_distinct_from_resources_and_route_authority() {
    use bay_execution::traffic::{FEATURE, Traffic};
    let host = Host::new();
    let mut ordinary = host.connect();
    let target = ordinary.inspect(host.id);
    let mut pipe = host.pipe(&["traffic", &host.id.to_string()], FEATURE);
    let query = || Action::Traffic {
        workspace: host.id,
        owner: target.owner.clone(),
        generation: target.generation,
    };
    assert_eq!(
        pipe.client
            .traffic(&target.owner, host.id, target.generation)
            .unwrap()
            .traffic,
        Traffic::Stopped {}
    );
    assert_eq!(ordinary.call(query(), &[]).0.state, State::Unsupported);
    let mut resources = host.pipe(
        &["resources", &host.id.to_string()],
        bay_execution::resources::FEATURE,
    );
    assert_eq!(resources.call(query(), &[]).0.state, State::PolicyDenied);
    for (action, input) in [
        (query(), &b"x"[..]),
        (
            Action::Resources {
                workspace: host.id,
                owner: target.owner.clone(),
                generation: target.generation,
            },
            &[][..],
        ),
        (
            exec(&target, Uuid::new_v4(), "touch forbidden", 1000),
            &[][..],
        ),
    ] {
        let (reply, out, err) = pipe.call(action, input);
        assert_eq!(reply.state, State::PolicyDenied);
        assert!(out.is_empty() && err.is_empty() && reply.target.is_none());
    }
    assert!(matches!(
        pipe.client
            .traffic(&target.owner, Uuid::new_v4(), target.generation),
        Err(bay_execution::Error::Traffic(State::Stale))
    ));
    host.cli(&["rename", "changed", "--id", &host.id.to_string()]);
    assert_eq!(pipe.call(query(), &[]).0.state, State::Stale);
    assert!(!host.workspace().join("control.sock").exists());
    assert!(!host.workspace().join("project/forbidden").exists());
}

#[test]
fn terminal_observers_do_not_inherit_resource_or_batch_access() {
    use bay_execution::terminals::{FEATURE, Occupancy};
    let host = Host::new();
    let target = host.connect().inspect(host.id);
    let mut pipe = host.pipe(&["terminals", &host.id.to_string()], FEATURE);
    let observed = pipe
        .client
        .terminals(&target.owner, host.id, target.generation)
        .unwrap();
    assert_eq!(observed.occupancy, Occupancy::Stopped {});
    let request = || Action::Terminals {
        workspace: host.id,
        owner: target.owner.clone(),
        generation: target.generation,
    };
    let resources = Action::Resources {
        workspace: host.id,
        owner: target.owner.clone(),
        generation: target.generation,
    };
    for (op, input) in [
        (request(), &b"x"[..]),
        (resources, &[][..]),
        (
            exec(&target, Uuid::new_v4(), "touch forbidden", 1000),
            &[][..],
        ),
    ] {
        let (reply, out, err) = pipe.call(op, input);
        assert_eq!(reply.state, State::PolicyDenied);
        assert!(out.is_empty() && err.is_empty() && reply.target.is_none());
    }
    let mut meter = host.pipe(
        &["resources", &host.id.to_string()],
        bay_execution::resources::FEATURE,
    );
    assert_eq!(meter.call(request(), &[]).0.state, State::PolicyDenied);
    host.cli(&["rename", "changed", "--id", &host.id.to_string()]);
    assert_eq!(pipe.call(request(), &[]).0.state, State::Stale);
    assert!(!host.workspace().join("control.sock").exists());
    assert!(!host.workspace().join("project/forbidden").exists());
}

#[test]
fn pinned_resources_are_read_only_and_retire_on_workspace_replacement() {
    use bay_execution::resources::{FEATURE, State as Reading};
    let host = Host::new();
    let mut ordinary = host.connect();
    let target = ordinary.inspect(host.id);
    let action = || Action::Resources {
        owner: target.owner.clone(),
        workspace: host.id,
        generation: target.generation,
    };
    assert_eq!(ordinary.call(action(), &[]).0.state, State::Unsupported);
    let mut pipe = host.pipe(&["resources", &host.id.to_string()], FEATURE);
    assert_eq!(pipe.client.welcome.features, [FEATURE]);
    let observe = |pipe: &mut Pipe| {
        pipe.client
            .resources(&target.owner, host.id, target.generation)
    };
    let stopped = observe(&mut pipe).unwrap();
    assert_eq!(stopped.state, Reading::Stopped);
    assert!(stopped.scope.is_none() && stopped.run_epoch.is_none());
    for (action, data) in [
        (action(), &b"unexpected"[..]),
        (Action::Inspect { workspace: host.id }, &[][..]),
        (
            exec(&target, Uuid::new_v4(), "touch unintended", 1000),
            &[][..],
        ),
    ] {
        let (reply, out, err) = pipe.call(action, data);
        assert_eq!(reply.state, State::PolicyDenied);
        assert!(out.is_empty() && err.is_empty() && reply.receipt.is_none());
    }
    for (owner, workspace, generation) in [
        ("other", host.id, target.generation),
        (&*target.owner, Uuid::new_v4(), target.generation),
        (&*target.owner, host.id, target.generation + 1),
    ] {
        let (reply, out, _) = pipe.call(
            Action::Resources {
                owner: owner.into(),
                workspace,
                generation,
            },
            &[],
        );
        assert_eq!(reply.state, State::Stale);
        assert!(out.is_empty());
    }
    assert_eq!(observe(&mut pipe).unwrap().state, Reading::Stopped);
    let ws = host.workspace();
    assert!(!ws.join("control.sock").exists() && !ws.join("project/unintended").exists());
    let prior = ws.with_file_name("retired");
    fs::rename(&ws, &prior).unwrap();
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&ws).unwrap();
    fs::copy(prior.join("bay.lock"), ws.join("bay.lock")).unwrap();
    assert!(matches!(
        observe(&mut pipe),
        Err(bay_execution::Error::Resources(State::Stale))
    ));
    fs::remove_file(ws.join("bay.lock")).unwrap();
    fs::remove_dir(&ws).unwrap();
    fs::rename(prior, ws).unwrap();
    assert!(matches!(
        observe(&mut pipe),
        Err(bay_execution::Error::Resources(State::Stale))
    ));
}

#[test]
fn open_pipe_never_follows_registry_replacement_or_recovers_authority_implicitly() {
    let h = Host::new();
    let registry = h.dir.path().join("state");
    let held = h.dir.path().join("held");
    let mut pipe = h.connect();
    let target = pipe.inspect(h.id);
    let inspect = || Action::Inspect { workspace: h.id };
    fs::rename(&registry, &held).unwrap();
    assert!(
        Command::new("/usr/bin/cp")
            .arg("-a")
            .arg(&held)
            .arg(&registry)
            .status()
            .unwrap()
            .success()
    );
    let (reply, out, err) = pipe.call(inspect(), &[]);
    assert_eq!(reply.state, State::Stale);
    assert!(reply.target.is_none() && out.is_empty() && err.is_empty());
    fs::rename(&registry, h.dir.path().join("copy")).unwrap();
    fs::rename(&held, &registry).unwrap();
    assert_eq!(pipe.call(inspect(), &[]).0.state, State::Stale);

    let mut fresh = h.connect();
    assert_eq!(fresh.inspect(h.id).owner, target.owner);
    let owner = registry.join("owner");
    let original = fs::read(&owner).unwrap();
    fs::write(&owner, Uuid::new_v4().simple().to_string()).unwrap();
    assert_eq!(fresh.call(inspect(), &[]).0.state, State::Stale);
    fs::write(owner, original).unwrap();
    assert_eq!(fresh.call(inspect(), &[]).0.state, State::Stale);
    assert_eq!(h.connect().inspect(h.id).owner, target.owner);
}

#[test]
fn group_writers_report_nested_access_without_disclosing_other_projects() {
    let h = Host::new();
    let owner = h.cli(&["owner"]);
    let parent = h.dir.path().join("source");
    let nested = parent.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let enroll = |name, path: &std::path::Path| {
        h.cli(&[
            "enroll",
            name,
            "--from",
            path.to_str().unwrap(),
            "--quiesced",
            "--allow-exchange",
            "--yes",
        ])
    };
    let first = enroll("outer", &parent);
    let second = enroll("private-neighbor", &nested);
    let select = |verb, member| {
        let plan: serde_json::Value =
            serde_json::from_str(&h.cli(&["group", verb, "team", "outer", member, "-n"])).unwrap();
        let graph: serde_json::Value = serde_json::from_str(&h.cli(&[
            "group",
            verb,
            "team",
            "outer",
            member,
            "--confirm",
            plan["plan_id"].as_str().unwrap(),
        ]))
        .unwrap();
        graph["id"].as_str().unwrap().parse::<Uuid>().unwrap()
    };
    let id = select("create", "trial");
    let mut pipe = h.pipe(&[], bay_execution::GROUP_WRITERS);
    let graph = pipe.client.group_inventory(&owner, id, 1).unwrap();
    let report = pipe.client.group_writers(&owner, &graph).unwrap();
    assert_eq!(report.writer_closure, "outside_selection");
    assert_eq!(report.writers.len(), 1);
    assert_eq!(report.writers[0].member.to_string(), first);
    assert_eq!(report.writers[0].outside_selection, 1);
    assert!(report.writers[0].shared_with.is_empty());
    assert!(!format!("{report:?}").contains(&second));
    assert_eq!(select("update", "private-neighbor"), id);
    assert!(pipe.client.group_writers(&owner, &graph).is_err());
    let graph = pipe.client.group_inventory(&owner, id, 2).unwrap();
    let report = pipe.client.group_writers(&owner, &graph).unwrap();
    assert_eq!(report.writer_closure, "unknown");
    assert_eq!(report.writers.len(), 2);
    assert_eq!(report.writers[0].shared_with, [report.writers[1].member]);
    fs::remove_dir(nested).unwrap();
    assert!(
        !pipe
            .client
            .group_writers(&owner, &graph)
            .unwrap()
            .roots_complete
    );
}

#[test]
fn cold_group_and_adapter_require_the_same_named_operation_without_starting() {
    use std::os::unix::fs::PermissionsExt;
    let h = Host::new();
    let defaults = h.dir.path().join("state/defaults.toml");
    fs::write(&defaults, "[network]\nrequired=['service:model.chat']\n").unwrap();
    fs::set_permissions(&defaults, fs::Permissions::from_mode(0o600)).unwrap();
    let id = h.cli(&["enroll", "limited", "--empty", "--yes"]);
    let owner = h.cli(&["owner"]);
    let group = ["group", "create", "readiness", &id];
    let plan: serde_json::Value =
        serde_json::from_str(&h.cli(&[&group[..], &["-n"]].concat())).unwrap();
    let graph: serde_json::Value = serde_json::from_str(
        &h.cli(
            &[
                &group[..],
                &["--confirm", plan["plan_id"].as_str().unwrap()],
            ]
            .concat(),
        ),
    )
    .unwrap();
    let mut pipe = h.connect();
    let inventory = pipe
        .client
        .group_inventory(&owner, graph["id"].as_str().unwrap().parse().unwrap(), 1)
        .unwrap();
    let mut check = |expected: bool| {
        let report: serde_json::Value =
            serde_json::from_str(&h.cli(&["group", "check", "readiness"])).unwrap();
        let adapter = pipe.client.group_check(&owner, &inventory).unwrap();
        assert_eq!(adapter.ok, expected);
        assert_eq!(report["ok"], expected);
        if !expected {
            assert_eq!(
                report["members"][0]["blocked"],
                "required_route_unavailable"
            );
            assert!(
                matches!(&adapter.members[0],bay_execution::MemberCheck::Blocked{blocked,..} if blocked=="required_route_unavailable")
            );
        }
        assert!(
            !h.dir
                .path()
                .join("state/workspaces")
                .join(&id)
                .join("control.sock")
                .exists()
        );
    };
    check(false);
    h.cli(&[
        "policy",
        "grant-git",
        "service",
        "--id",
        &id,
        "--operation",
        "fetch",
        "--url",
        "https://example.invalid/project.git",
        "--ttl",
        "5m",
    ]);
    check(false);
    h.cli(&["policy", "revoke", "--all", "--id", &id]);
    h.cli(&[
        "policy",
        "grant-model",
        "service",
        "--id",
        &id,
        "--model",
        "fixture",
        "--url",
        "https://example.invalid/v1/chat/completions",
        "--ttl",
        "5m",
    ]);
    check(true);
    h.cli(&["policy", "revoke", "--all", "--id", &id]);
    check(false);
}

#[test]
fn group_graph_requires_owner_and_revision_but_never_starts_the_member() {
    let h = Host::new();
    let owner = h.cli(&["owner"]);
    let plan: serde_json::Value =
        serde_json::from_str(&h.cli(&["group", "create", "team", "trial", "-n"])).unwrap();
    let graph: serde_json::Value = serde_json::from_str(&h.cli(&[
        "group",
        "create",
        "team",
        "trial",
        "--confirm",
        plan["plan_id"].as_str().unwrap(),
    ]))
    .unwrap();
    let id = graph["id"].as_str().unwrap().parse().unwrap();
    let mut pipe = h.connect();
    let inventory = pipe.client.group_inventory(&owner, id, 1).unwrap();
    let checked = pipe.client.group_check(&owner, &inventory).unwrap();
    assert!(checked.ok && !checked.runtime_probed && !checked.writer_transfer);
    assert!(matches!(
        checked.members[0],
        bay_execution::MemberCheck::Checked {
            verified_points: Some(1),
            image_verified: None,
            ..
        }
    ));
    let hold = h.workspace().join("transfer.hold");
    fs::write(&hold, "sensitive reason").unwrap();
    let blocked = pipe.client.group_check(&owner, &inventory).unwrap();
    assert!(!blocked.ok);
    assert!(
        matches!(&blocked.members[0], bay_execution::MemberCheck::Blocked {
        blocked, .. } if blocked == "stop_or_recover")
    );
    fs::remove_file(hold).unwrap();
    let mut stale = pipe.client.group_inventory(&owner, id, 1).unwrap();
    if let bay_execution::GroupMember::Registered {
        config_generation, ..
    } = &mut stale.members[0]
    {
        *config_generation += 1;
    }
    assert!(pipe.client.group_check(&owner, &stale).is_err());
    stale.members.clear();
    assert!(pipe.client.group_check(&owner, &stale).is_err());
    assert_eq!(inventory.members[0].id(), h.id);
    assert!(!inventory.move_supported);
    for (expected, revision, state, data) in [
        ("different", 1, State::Stale, &[][..]),
        (owner.as_str(), 2, State::Stale, &[][..]),
        (owner.as_str(), 1, State::PolicyDenied, &b"unexpected"[..]),
    ] {
        let (reply, out, err) = pipe.call(
            Action::GroupWriters {
                owner: expected.into(),
                group: id,
                revision,
            },
            data,
        );
        assert_eq!(reply.state, state);
        assert!(out.is_empty() && err.is_empty());
        let (reply, out, err) = pipe.call(
            Action::GroupCheck {
                owner: expected.into(),
                group: id,
                revision,
            },
            data,
        );
        assert_eq!(reply.state, state);
        assert!(out.is_empty() && err.is_empty());
        let (reply, out, err) = pipe.call(
            Action::GroupInventory {
                owner: expected.into(),
                group: id,
                revision,
            },
            data,
        );
        assert_eq!(reply.state, state);
        assert!(out.is_empty() && err.is_empty());
    }
    let (reply, out, _) = pipe.call(
        Action::GroupInventory {
            owner,
            group: id,
            revision: 1,
        },
        &[],
    );
    assert_eq!(reply.state, State::Ready);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out).unwrap(),
        graph
    );
    assert!(!h.workspace().join("scope").exists());
    assert!(!h.workspace().join("control.sock").exists());
}

#[test]
fn advancing_a_pinned_copy_is_offset_bound_across_reconnects() {
    for staged in [false, true] {
        advance_pinned_copy(staged);
    }
}

fn advance_pinned_copy(fully_staged: bool) {
    use bay_execution::{TRANSFER_ADVANCE, TRANSFER_INSPECT, TransferPhase};
    use std::os::unix::fs::PermissionsExt;
    let h = Host::new();
    let dir = h.dir.path();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    let owner = h.cli(&["owner"]);
    let key = dir.join("key");
    let key = key.to_str().unwrap();
    let source = dir.join("archive");
    let from = source.to_str().unwrap();
    let out = dir.join("copy");
    let to = out.to_str().unwrap();
    fs::write(h.workspace().join("project/blob"), vec![27u8; 3 << 20]).unwrap();
    h.cli(&["keygen", key]);
    h.cli(&["export", "--id", "trial", "--key", key, "--out", from]);
    let bytes = fs::read(from).unwrap();
    let pin = format!("{:x}", Sha256::digest(&bytes));
    let begin: serde_json::Value = serde_json::from_str(&h.cli(&[
        "transfer",
        "--key",
        key,
        "--out",
        to,
        "--sha256",
        &pin,
        "--max-chunks",
        "1",
        from,
    ]))
    .unwrap();
    let id = begin["transfer_id"].as_str().unwrap();
    let transfer = id.parse().unwrap();
    let mut args = [
        "transfer", "--key", key, "--out", to, "--resume", id, "--sha256", &pin, from,
    ];
    let mut watch = h.pipe(&args, TRANSFER_INSPECT);
    let prior = watch.client.inspect_transfer(&owner, transfer).unwrap();
    let action = |name: &str| Action::TransferAdvance {
        owner: name.into(),
        transfer,
        verified_bytes: prior.verified_bytes,
    };
    assert_eq!(watch.call(action(&owner), &[]).0.state, State::PolicyDenied);
    assert_eq!(
        h.connect().call(action(&owner), &[]).0.state,
        State::Unsupported
    );
    for option in ["--through-chunk", "--bytes-per-second"] {
        for (kind, number) in [("transfer", "1"), ("advance", "0")] {
            let result = h
                .command()
                .args(["adapter", kind])
                .args(&args[1..])
                .args([option, number])
                .output()
                .unwrap();
            assert!(!result.status.success() && result.stdout.is_empty());
            assert!(String::from_utf8_lossy(&result.stderr).contains(option));
        }
    }
    args[0] = "advance";
    let bounded = [
        &args[..],
        &["--through-chunk", "2", "--bytes-per-second", "4194304"],
    ]
    .concat();
    let mut step = h.pipe(&bounded, TRANSFER_ADVANCE);
    assert_eq!(step.call(action("foreign"), &[]).0.state, State::Stale);
    assert_eq!(
        step.call(action(&owner), b"extra").0.state,
        State::PolicyDenied
    );
    let payload = dir.join(format!(".bay-transfer-{id}/payload"));
    let mut staged = fs::OpenOptions::new().append(true).open(&payload).unwrap();
    staged.write_all(&bytes[1 << 20..(1 << 20) + 13]).unwrap();
    drop(staged);
    let start = Instant::now();
    assert_eq!(
        step.client
            .advance_transfer(&owner, &prior)
            .unwrap()
            .verified_bytes,
        2 << 20
    );
    assert!(start.elapsed() >= Duration::from_millis(249));
    for mut limited in [step, h.pipe(&bounded, TRANSFER_ADVANCE)] {
        let observed = limited.client.inspect_transfer(&owner, transfer).unwrap();
        assert_eq!(observed.verified_bytes, 2 << 20);
        assert!(matches!(
            limited.client.advance_transfer(&owner, &observed),
            Err(bay_execution::Error::Transfer(State::PolicyDenied))
        ));
        assert_eq!(payload.metadata().unwrap().len(), 2 << 20);
    }
    let mut torn = fs::OpenOptions::new().append(true).open(&payload).unwrap();
    torn.write_all(&bytes[2 << 20..(2 << 20) + 27]).unwrap();
    drop(torn);
    let mut capped = h.pipe(&bounded, TRANSFER_ADVANCE);
    let partial = capped.client.inspect_transfer(&owner, transfer).unwrap();
    assert!(matches!(
        capped.client.advance_transfer(&owner, &partial),
        Err(bay_execution::Error::Transfer(State::PolicyDenied))
    ));
    let maximum = u64::MAX.to_string();
    let expanded = [
        &args[..],
        &["--through-chunk", &maximum, "--bytes-per-second", &maximum],
    ]
    .concat();
    let mut step = h.pipe(&expanded, TRANSFER_ADVANCE);
    assert_eq!(step.call(action(&owner), &[]).0.state, State::Stale);
    assert_eq!(payload.metadata().unwrap().len(), (2 << 20) + 27);
    assert!(!out.exists());
    let progress = step.client.inspect_transfer(&owner, transfer).unwrap();
    let next = step.client.advance_transfer(&owner, &progress).unwrap();
    assert_eq!(next.verified_bytes, 3 << 20);
    assert!(!out.exists());
    if !fully_staged {
        let complete = step.client.advance_transfer(&owner, &next).unwrap();
        assert_eq!(complete.phase, TransferPhase::Complete);
        assert!(step.client.advance_transfer(&owner, &next).is_err());
        assert_eq!(fs::read(out).unwrap(), bytes);
        return;
    }
    let mut staged = fs::OpenOptions::new().append(true).open(&payload).unwrap();
    staged.write_all(&bytes[3 << 20..]).unwrap();
    staged.sync_all().unwrap();
    drop(staged);
    let mut limited = h.pipe(&bounded, TRANSFER_ADVANCE);
    let staged = limited.client.inspect_transfer(&owner, transfer).unwrap();
    assert_eq!(staged.phase, TransferPhase::Staged);
    assert!(matches!(
        limited.client.advance_transfer(&owner, &staged),
        Err(bay_execution::Error::Transfer(State::PolicyDenied))
    ));
    assert!(!out.exists());
    let exact = [&args[..], &["--through-chunk", "4"]].concat();
    let mut step = h.pipe(&exact, TRANSFER_ADVANCE);
    let complete = step.client.advance_transfer(&owner, &staged).unwrap();
    assert_eq!(complete.phase, TransferPhase::Complete);
    assert!(step.client.advance_transfer(&owner, &next).is_err());
    assert_eq!(fs::read(out).unwrap(), bytes);
}

#[test]
fn transfer_pipe_can_only_observe_one_preselected_copy() {
    use bay_execution::{TRANSFER_INSPECT, TransferPhase};
    use std::os::unix::fs::PermissionsExt;
    let h = Host::new();
    let dir = h.dir.path();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    let owner = h.cli(&["owner"]);
    let key = dir.join("key");
    let key = key.to_str().unwrap();
    let out = dir.join("copy");
    let to = out.to_str().unwrap();
    let source = dir.join("archive");
    let from = source.to_str().unwrap();
    fs::write(h.workspace().join("project/payload"), vec![42u8; 2 << 20]).unwrap();
    h.cli(&["keygen", key]);
    h.cli(&["export", "--id", "trial", "--key", key, "--out", from]);
    let start: serde_json::Value = serde_json::from_str(&h.cli(&[
        "transfer",
        "--key",
        key,
        "--out",
        to,
        "--max-chunks",
        "1",
        from,
    ]))
    .unwrap();
    let id = start["transfer_id"].as_str().unwrap();
    let transfer = id.parse().unwrap();
    let args = ["transfer", "--key", key, "--out", to, "--resume", id, from];
    let mut pipe = h.pipe(&args, TRANSFER_INSPECT);
    assert_eq!(pipe.client.welcome.features, [TRANSFER_INSPECT]);
    let progress = pipe.client.inspect_transfer(&owner, transfer).unwrap();
    assert_eq!(progress.phase, TransferPhase::Paused);
    assert_eq!(progress.verified_bytes, 1 << 20);
    assert_eq!(progress.missing_bytes, start["missing_bytes"]);
    assert!(
        pipe.client
            .inspect_transfer(&owner, Uuid::new_v4())
            .is_err()
    );
    assert!(
        h.connect()
            .client
            .inspect_transfer(&owner, transfer)
            .is_err()
    );
    for (action, data, expected) in [
        (
            Action::TransferInspect {
                owner: "other".into(),
                transfer,
            },
            &[][..],
            State::Stale,
        ),
        (
            Action::TransferInspect {
                owner: owner.clone(),
                transfer,
            },
            &b"resume"[..],
            State::PolicyDenied,
        ),
        (
            Action::Inspect { workspace: h.id },
            &[][..],
            State::PolicyDenied,
        ),
    ] {
        let (reply, out, err) = pipe.call(action, data);
        assert_eq!(reply.state, expected);
        assert!(out.is_empty() && err.is_empty());
    }
    assert!(!out.exists());
    h.cli(&args);
    assert_eq!(
        pipe.client
            .inspect_transfer(&owner, transfer)
            .unwrap()
            .phase,
        TransferPhase::Complete
    );
    fs::write(&out, "changed").unwrap();
    assert!(pipe.client.inspect_transfer(&owner, transfer).is_err());
    assert_eq!(fs::read(out).unwrap(), b"changed");
    use sha2::{Digest, Sha256};
    let pin = format!("{:x}", Sha256::digest(fs::read(from).unwrap()));
    let other = dir.join("other");
    let target = other.to_str().unwrap();
    let begin = [
        "transfer", "--key", key, "--out", target, "--sha256", &pin, from,
    ];
    let started: serde_json::Value =
        serde_json::from_str(&h.cli(&[&begin[..], &["--max-chunks", "1"]].concat())).unwrap();
    let uid = started["transfer_id"].as_str().unwrap();
    let resume = [&begin[..], &["--resume", uid]].concat();
    let mut watch = h.pipe(&resume, TRANSFER_INSPECT);
    let mut args = resume.clone();
    args[0] = "advance";
    let mut step = h.pipe(&args, bay_execution::TRANSFER_ADVANCE);
    let prior = step
        .client
        .inspect_transfer(&owner, uid.parse().unwrap())
        .unwrap();
    h.cli(&[&resume[..], &["--cancel"]].concat());
    assert!(step.client.advance_transfer(&owner, &prior).is_err());
    let stopped = watch
        .client
        .inspect_transfer(&owner, uid.parse().unwrap())
        .unwrap();
    assert_eq!(stopped.phase, TransferPhase::Cancelled);
    assert_eq!(stopped.verified_bytes, 0);
    assert!(!other.exists());
}

fn exec(target: &Target, operation: Uuid, cmd: &str, ms: u64) -> Action {
    Action::Run {
        target: target.clone(),
        operation,
        task: Task::Exec {
            argv: vec!["bash".into(), "-ec".into(), cmd.into()],
            timeout_ms: ms,
            limit: 5,
        },
    }
}

#[test]
fn bounded_binary_exit_receipt_is_not_authority_to_repeat() {
    let host = Host::new();
    let mut pipe = host.connect();
    let target = pipe.inspect(host.id);
    let op = Uuid::new_v4();
    let action = || {
        exec(
            &target,
            op,
            "cat; echo status >&2; echo ok >> marker; exit 7",
            3000,
        )
    };
    let (result, out, err) = pipe.call(action(), b"a\0b\xffcd");
    assert_eq!(result.state, State::Exited);
    assert_eq!(out, b"a\0b\xffc");
    assert_eq!(err, b"statu");
    let receipt = result.receipt.unwrap();
    assert_eq!(receipt.code, Some(7));
    assert!(receipt.stdout_truncated && receipt.stderr_truncated);
    assert!(receipt.checkpoint.is_some());
    let (again, out, err) = host.connect().call(action(), b"a\0b\xffcd");
    assert!(again.replay && out.is_empty() && err.is_empty());
    assert_eq!(again.receipt.unwrap().digest, receipt.digest);
    assert_eq!(pipe.call(action(), b"different").0.state, State::Stale);
    assert_eq!(
        fs::read(host.workspace().join("project/marker")).unwrap(),
        b"ok\n"
    );
    let missing = Action::Run {
        target,
        operation: Uuid::new_v4(),
        task: Task::Exec {
            argv: vec!["missing-program".into()],
            timeout_ms: 3000,
            limit: 200,
        },
    };
    assert_eq!(pipe.call(missing, &[]).0.state, State::SetupFailed);
}
#[test]
fn cancellation_and_timeout_end_all_writers_before_release() {
    let host = Host::new();
    let mut pipe = host.connect();
    let target = pipe.inspect(host.id);
    let operation = Uuid::new_v4();
    let action = exec(&target, operation, "sleep 30 & touch started; wait", 10000);
    let reader = std::thread::spawn(move || pipe.call(action, &[]).0.state);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !host.workspace().join("project/started").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut host2 = host.connect();
    assert_eq!(
        host2
            .call(
                Action::Receipt {
                    workspace: host.id,
                    operation
                },
                &[]
            )
            .0
            .state,
        State::Running
    );
    assert_eq!(
        host2
            .call(
                Action::Cancel {
                    target: target.clone(),
                    operation
                },
                &[]
            )
            .0
            .state,
        State::CancelRequested
    );
    assert_eq!(reader.join().unwrap(), State::Cancelled);
    let timeout = exec(&target, Uuid::new_v4(), "sleep 30", 100);
    assert_eq!(host2.call(timeout, &[]).0.state, State::TimedOut);
    assert!(!host.workspace().join("scope").exists());
    assert_eq!(
        host2
            .call(
                Action::Receipt {
                    workspace: host.id,
                    operation
                },
                &[]
            )
            .0
            .state,
        State::Cancelled
    );
}
#[test]
fn transfer_is_exact_and_generation_bound() {
    let host = Host::new();
    let mut pipe = host.connect();
    let mut target = pipe.inspect(host.id);
    let data = b"raw\xff";
    let path = "input".to_string();
    let bundle = Bundle {
        path: path.clone(),
        entries: vec![Entry::File {
            path: String::new(),
            mode: 0o600,
            bytes: data.len() as u64,
            sha256: format!("{:x}", Sha256::digest(data)),
        }],
    };
    let upload = |t: &Target| Action::Run {
        operation: Uuid::new_v4(),
        target: t.clone(),
        task: Task::Upload {
            bundle: bundle.clone(),
        },
    };
    assert_eq!(pipe.call(upload(&target), data).0.state, State::Collected);
    assert_ne!(pipe.call(upload(&target), data).0.state, State::Collected);
    let (reply, bytes, _) = pipe.call(
        Action::Download {
            target: target.clone(),
            path,
        },
        &[],
    );
    assert_eq!(reply.state, State::Collected);
    assert_eq!(bytes, data);
    target.generation += 1;
    assert_eq!(pipe.call(upload(&target), data).0.state, State::Stale);
}
#[test]
fn abandoned_intent_never_repeats_or_saves_raw_streams() {
    let host = Host::new();
    let mut pipe = host.connect();
    let target = pipe.inspect(host.id);
    let op = Uuid::new_v4();
    let action = || exec(&target, op, "cat >> result; echo synthetic-output", 3000);
    let data = b"synthetic-input";
    assert_eq!(pipe.call(action(), data).0.state, State::Exited);
    let file = host
        .workspace()
        .join("operations")
        .join(op.to_string())
        .join("receipt");
    let text = fs::read_to_string(&file).unwrap();
    assert!(!text.contains("synthetic") && !text.contains("result"));
    let mut interrupted: serde_json::Value = serde_json::from_str(&text).unwrap();
    interrupted["state"] = "running".into();
    fs::write(&file, serde_json::to_vec(&interrupted).unwrap()).unwrap();
    assert_eq!(pipe.call(action(), data).0.state, State::Lost);
    assert_eq!(
        fs::read(host.workspace().join("project/result")).unwrap(),
        data
    );
    let manual = Action::Run {
        target,
        operation: Uuid::new_v4(),
        task: Task::Checkpoint {},
    };
    let receipt = pipe.call(manual, &[]).0.receipt.unwrap();
    assert!(receipt.checkpoint.is_some());
}

fn active_scope(workspace: &std::path::Path) -> std::path::PathBuf {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !workspace.join("project/running").exists() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    fs::read_to_string(workspace.join("scope")).unwrap().into()
}

const WAIT: &str = "sleep 20 & touch running; wait";

fn observe_active_batch(host: &Host, scope: &std::path::Path) {
    use bay_execution::resources::{FEATURE, State as Reading};
    let owner = host.cli(&["owner"]);
    let generation =
        serde_json::from_str::<serde_json::Value>(&host.cli(&["status", "trial", "--json"]))
            .unwrap()["generation"]
            .as_u64()
            .unwrap();
    let mut reader = host.pipe(&["resources", &host.id.to_string()], FEATURE);
    let first = reader
        .client
        .resources(&owner, host.id, generation)
        .unwrap();
    assert_eq!(first.state, Reading::Observed);
    assert_eq!(
        scope.file_name().unwrap().to_str().unwrap(),
        format!("bay-{}", first.run_epoch.unwrap())
    );
    assert!(first.scope.unwrap().processes.is_some_and(|n| n >= 2));
    use std::os::fd::AsRawFd;
    let dir = fs::File::open(host.workspace()).unwrap();
    let endpoint = format!("/proc/self/fd/{}/batch-metrics.sock", dir.as_raw_fd());
    let mut stale = std::os::unix::net::UnixStream::connect(&endpoint).unwrap();
    writeln!(stale, "resources {owner} {} {}", host.id, generation + 1).unwrap();
    stale
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut buf = [0u8; 64];
    assert_eq!(std::io::Read::read(&mut stale, &mut buf).unwrap(), 0);
    for input in [
        format!("resources {owner} {} {generation}\n", host.id),
        "invalid".into(),
    ] {
        let mut socket = std::os::unix::net::UnixStream::connect(&endpoint).unwrap();
        socket.write_all(input.as_bytes()).unwrap();
    }
    let cli = host.cli(&["resources", "trial", "--json"]);
    assert!(!cli.contains("sleep") && !cli.contains("running"));
    let next: bay_execution::resources::Sample = serde_json::from_str(&cli).unwrap();
    assert_eq!(next, first);
}

#[test]
fn emergency_batch_requires_owner_and_never_saves_on_stop() {
    let host = Host::new();
    let mut pipe = host.connect();
    let target = pipe.inspect(host.id);
    let op = Uuid::new_v4();
    let action = exec(&target, op, WAIT, 15000);
    let reader = std::thread::spawn(move || pipe.call(action, &[]).0);
    let scope = active_scope(&host.workspace());
    observe_active_batch(&host, &scope);
    let owner = host.dir.path().join("state/owner");
    let original = fs::read(&owner).unwrap();
    fs::write(&owner, Uuid::new_v4().simple().to_string()).unwrap();
    let refused = host
        .command()
        .args(["emergency-stop", "--all"])
        .output()
        .unwrap();
    assert!(!refused.status.success() && scope.exists());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("wrong batch identity"));
    fs::write(owner, original).unwrap();
    host.cli(&["emergency-stop", "trial"]);
    let result = reader.join().unwrap();
    assert_eq!(result.state, State::Cancelled);
    assert!(result.receipt.unwrap().checkpoint.is_none());
    assert!(!scope.exists());
    let receipt = host
        .connect()
        .call(
            Action::Receipt {
                workspace: host.id,
                operation: op,
            },
            &[],
        )
        .0;
    assert_eq!(receipt.state, State::Cancelled);
}

#[test]
fn sweep_stops_trial_and_exec_despite_invalid_sibling_but_not_other_registry() {
    let host = Host::new();
    let foreign = Host::new();
    fs::write(host.workspace().join("project/input"), "fixture").unwrap();
    host.cli(&["checkpoint", "--id", "trial"]);
    let mut create = vec!["trial", "create", "--id", "trial", "--path", "input"];
    create.push("-n");
    let plan: serde_json::Value = serde_json::from_str(&host.cli(&create)).unwrap();
    create.pop();
    create.extend(["--confirm", plan["plan_id"].as_str().unwrap()]);
    let id = host.cli(&create);
    let trial = host.dir.path().join("state/trials").join(&id);
    let mut attempt = host
        .command()
        .args(["trial", "exec", &id, "--", "bash", "-ec", WAIT])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let attempt_scope = active_scope(&trial);
    let history = || host.cli(&["checkpoint", "list", "--id", "trial"]);
    let before = history();
    let launch = |h: &Host| {
        h.command()
            .args(["exec", "trial", "--", "bash", "-ec", WAIT])
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut child = launch(&host);
    let mut unrelated = launch(&foreign);
    let scope = active_scope(&host.workspace());
    let other = active_scope(&foreign.workspace());
    observe_active_batch(&host, &scope);
    let invalid = host.dir.path().join("state/workspaces/bad");
    fs::create_dir(&invalid).unwrap();
    let report = host
        .command()
        .args(["emergency-stop", "--all"])
        .output()
        .unwrap();
    assert!(!report.status.success());
    assert_eq!(
        String::from_utf8_lossy(&report.stdout)
            .matches("stopped without checkpoint")
            .count(),
        2
    );
    assert!(!child.wait().unwrap().success() && !attempt.wait().unwrap().success());
    assert!(!scope.exists() && !attempt_scope.exists());
    assert!(other.exists() && unrelated.try_wait().unwrap().is_none());
    foreign.cli(&["emergency-stop", "--all"]);
    assert!(!unrelated.wait().unwrap().success() && !other.exists());
    fs::remove_dir(invalid).unwrap();
    assert_eq!(before, history());
    assert_eq!(
        host.cli(&["exec", "trial", "--", "cat", "input"]),
        "fixture"
    );
}

#[test]
fn unknown_features_or_excessive_frame_lengths_refuse_before_mutation() {
    let host = Host::new();
    for bad in [
        br#"{"major":2,"required":[]}"#.as_slice(),
        br#"{"major":1,"required":["root"]}"#,
        br#"{"major":1,"required":[],"extra":true}"#,
        b"",
    ] {
        let mut child = host
            .command()
            .arg("adapter")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut pipe = child.stdin.take().unwrap();
        if bad.is_empty() {
            pipe.write_all(&[1, 255, 255, 255, 255]).unwrap();
        } else {
            Kind::Json.write(&mut pipe, bad).unwrap();
        }
        drop(pipe);
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
    }
    assert!(!host.workspace().join("operations").exists());
}
