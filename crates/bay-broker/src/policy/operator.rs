use super::{
    Active, Approval, Config, FILE, Grant, LOCK, MAX_CONFIG, MAX_TTL, Operation, Record, available,
    open, private, unix_time, workspace,
};
use crate::credential::{Credential, Header, Reference, Stamp};
use crate::{Error, Result, verify};
use clap::{Args, Parser};
use rustix::fs::{FlockOperation, OFlags, flock};
use rustix::io::Errno;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Parser)]
#[command(name = "policy", disable_help_subcommand = true)]
enum Command {
    List,
    Audit {
        #[arg(long)]
        unknown: bool,
        #[arg(long, conflicts_with = "unknown")]
        capacity: bool,
    },
    GrantModel {
        #[command(flatten)]
        options: Options,
        #[arg(long)]
        model: String,
    },
    GrantPackage {
        #[command(flatten)]
        options: Options,
        #[arg(long)]
        sha256: String,
    },
    GrantGit {
        #[command(flatten)]
        options: Options,
        #[arg(long)]
        operation: Operation,
    },
    Revoke {
        #[arg(required_unless_present_any = ["all", "account"], conflicts_with_all = ["all", "account"])]
        name: Option<String>,
        #[arg(long, conflicts_with = "all")]
        account: Option<String>,
        #[arg(long)]
        all: bool,
    },
}

#[derive(Args)]
struct Options {
    name: String,
    #[arg(long, required_unless_present = "account")]
    url: Option<String>,
    #[arg(long, conflicts_with_all = ["url", "credential_ref", "header"])]
    account: Option<String>,
    #[arg(long)]
    ttl: String,
    #[arg(long, requires = "credential_ref")]
    header: Option<Header>,
    #[arg(long, requires = "header")]
    credential_ref: Option<PathBuf>,
    #[arg(short = 'n', long, conflicts_with = "confirm")]
    dry_run: bool,
    #[arg(long)]
    confirm: Option<String>,
}

impl Options {
    fn seconds(&self) -> Result<u64> {
        let invalid = || Error::Invalid("use a positive TTL in s, m or h (maximum 24h)");
        let unit = match self.ttl.as_bytes().last() {
            Some(b's') => 1,
            Some(b'm') => 60,
            Some(b'h') => 3600,
            _ => return Err(invalid()),
        };
        let count: u64 = self.ttl[..self.ttl.len() - 1]
            .parse()
            .map_err(|_| invalid())?;
        if !(1..=MAX_TTL.as_secs() / unit).contains(&count) {
            return Err(invalid());
        }
        Ok(count * unit)
    }

    fn credential(&mut self, ws: &Path, roots: &super::Roots) -> Result<Option<Reference>> {
        let Some((header, path)) = self.header.zip(self.credential_ref.take()) else {
            return Ok(None);
        };
        let registry = ws
            .parent()
            .and_then(Path::parent)
            .ok_or(Error::Credential)?;
        let mut excluded = vec![registry];
        excluded.extend(roots.source.as_deref());
        excluded.extend(roots.binding.as_deref());
        Reference::inspect(header, path, &excluded).map(Some)
    }
}

fn lock(ws: &Path) -> Result<File> {
    acquire(ws, false)
}

fn acquire(ws: &Path, first: bool) -> Result<File> {
    workspace(ws)?;
    // Independent of the run's exclusive workspace lock: a live lease must
    // always be revocable without waiting for the whole workspace to stop.
    let guard = File::options()
        .read(true)
        .write(true)
        .create(true)
        .create_new(first)
        .truncate(false)
        .mode(0o600)
        .custom_flags((OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::NOCTTY).bits() as i32)
        .open(ws.join(LOCK))?;
    verify(private(&guard.metadata()?), "invalid broker lock")?;
    flock(&guard, FlockOperation::NonBlockingLockExclusive).map_err(|_| Error::Busy)?;
    Ok(guard)
}

/// Hold this guard through publication of the migration fence. Even expired or
/// withheld grants must be explicitly withdrawn before migration.
pub fn require_ungranted(ws: &Path) -> Result<File> {
    let guard = lock(ws)?;
    check_ungranted(ws)?;
    Ok(guard)
}

/// Read-only preflight. Publication must still hold `require_ungranted`.
pub fn check_ungranted(ws: &Path) -> Result<()> {
    if Config::read(ws)?.is_some_and(|record| !record.config.grants.is_empty()) {
        return Err(Error::Granted);
    }
    Ok(())
}

fn drain(file: &File) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match flock(file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(()),
            Err(Errno::AGAIN) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(_) => return Err(Error::Draining),
        }
    }
}

// The locked inode doubles as a local head. Fence the old approval before
// replacing its body. A crash between writes leaves a mismatched (closed)
// policy; copying a withdrawn broker.json back cannot renew authority.
fn fence(guard: &File, revision: Option<&str>) -> Result<()> {
    guard.set_len(0)?;
    if let Some(revision) = revision {
        guard.write_all_at(revision.as_bytes(), 0)?;
    }
    guard.sync_all()?;
    Ok(())
}

fn publish(ws: &Path, config: &Config, previous: Option<&Approval>, guard: &File) -> Result<()> {
    let path = ws.join(FILE);
    if config.grants.is_empty() {
        fence(guard, None)?;
        fs::remove_file(path)?;
    } else {
        let bytes =
            serde_json::to_vec(config).map_err(|_| Error::Invalid("invalid broker record"))?;
        verify(bytes.len() as u64 <= MAX_CONFIG, "policy exceeds 64 KiB")?;
        let mut file = tempfile::NamedTempFile::new_in(ws)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        verify(
            previous.is_none_or(Approval::unchanged),
            "policy changed during update",
        )?;
        fence(guard, config.revision.as_deref())?;
        if previous.is_some() {
            file.persist(path).map_err(|e| e.error)?;
        } else {
            file.persist_noclobber(path).map_err(|e| e.error)?;
        }
    }
    File::open(ws)?.sync_all()?;
    if let Some(old) = previous {
        drain(&old.file)?;
    }
    Ok(())
}

impl Grant {
    fn scope(&self) -> (&str, &'static str, u64) {
        let (name, _, expires, _) = self.fields();
        let op = match self {
            Self::Package { .. } => "package.download",
            Self::Model { .. } => "model.chat",
            Self::Git {
                operation: Operation::Fetch,
                ..
            } => "git.fetch",
            Self::Git {
                operation: Operation::Push,
                ..
            } => "git.push",
        };
        (name, op, expires)
    }

    fn disclosure(&self) -> &'static str {
        match self {
            Self::Package { .. } => {
                "Every process can request this exact package repeatedly. The upstream sees each request. Verify the publisher before executing it."
            }
            Self::Model { .. } => {
                "Every process in the run can send project data to this model. Prompts, code and tool results can leave even without credentials."
            }
            Self::Git {
                operation: Operation::Fetch,
                ..
            } => {
                "Every process in the run can fetch from this repository, not push through this route. The server receives Git negotiation data and request bodies."
            }
            Self::Git {
                operation: Operation::Push,
                ..
            } => "Every process in the run can push to any ref accepted by this repository.",
        }
    }

    fn uses_account(&self, alias: &str) -> bool {
        self.fields()
            .3
            .and_then(|c| c.slot.as_ref())
            .is_some_and(|slot| slot.name == alias)
    }

    fn status(&self, approved: bool) -> &'static str {
        let (_, _, expires, credential) = self.fields();
        if unix_time() >= expires {
            "expired"
        } else if approved && credential.is_none_or(Credential::current) {
            "eligible"
        } else {
            "withheld"
        }
    }

    fn summary(&self, approved: bool) -> Value {
        let (name, url, expires, credential) = self.fields();
        let status = self.status(approved);
        let mut value = json!({"name":name, "url":url, "expires":expires, "status":status,
            "header":credential.map(|c| c.header)});
        if let Some(slot) = credential.and_then(|c| c.slot.as_ref()) {
            value["account"] = json!(slot.name);
        }
        match self {
            Self::Package { sha256, .. } => {
                value["kind"] = json!("package");
                value["sha256"] = json!(sha256);
            }
            Self::Model { model, .. } => {
                value["kind"] = json!("model");
                value["model"] = json!(model);
            }
            Self::Git { operation, .. } => {
                value["kind"] = json!("git");
                value["operation"] = json!(operation);
            }
        }
        value
    }
}

fn listed(ws: &Path) -> Result<(Vec<Grant>, bool)> {
    workspace(ws)?;
    let Some(Record { config, .. }) = Config::read(ws)? else {
        return Ok((Vec::new(), false));
    };
    config.validate()?;
    // Operator displays describe managed runs, never standalone relays.
    let approved = available(ws).is_ok()
        && Active::load(ws)?.is_some_and(|active| config.matches(Some(&active)));
    Ok((config.grants, approved))
}

fn list(ws: &Path) -> Result<Value> {
    let (grants, approved) = listed(ws)?;
    Ok(Value::Array(
        grants.iter().map(|g| g.summary(approved)).collect(),
    ))
}

/// Exact saved alias, independent of whether the host binding still exists.
pub struct AccountFilter<'a>(&'a str);

impl<'a> AccountFilter<'a> {
    pub fn new(alias: &'a str) -> Result<Self> {
        super::account::validate_name(alias)?;
        Ok(Self(alias))
    }

    /// Report saved scope only. No account file or credential is consulted.
    pub fn inventory(&self, ws: &Path) -> Result<Vec<Value>> {
        workspace(ws)?;
        let record = Config::read(ws)?;
        if record.as_ref().is_none_or(|r| r.head.is_none()) {
            verify(
                Approval::read(ws.join(LOCK), 64)?.is_none_or(|(_, bytes)| bytes.is_empty()),
                "missing managed policy body",
            )?;
        }
        let Some(record) = record else {
            return Ok(Vec::new());
        };
        record.config.validate()?;
        let rows = record
            .config
            .grants
            .iter()
            .filter(|g| g.uses_account(self.0))
            .map(|g| {
                let (_, operation, expires) = g.scope();
                json!({"operation":operation,"expires":expires})
            })
            .collect();
        verify(
            record.source.unchanged() && record.head.as_ref().is_none_or(Approval::unchanged),
            "policy changed during inventory",
        )?;
        Ok(rows)
    }
}

/// Saved authority for host displays, without destinations or credential references.
pub struct RouteSummary {
    pub name: String,
    pub operation: &'static str,
    pub expires: u64,
    pub status: &'static str,
}

/// Inspect saved routes, not the policy admitted by any particular running broker.
/// Eligibility checks the reference's metadata without reading its secret.
pub fn routes(ws: &Path) -> Result<Vec<RouteSummary>> {
    let (grants, approved) = listed(ws)?;
    Ok(
        grants
            .into_iter()
            .map(|grant| {
                let (_, operation, expires) = grant.scope();
                let status = grant.status(approved);
                let (Grant::Model { name, .. }
                | Grant::Git { name, .. }
                | Grant::Package { name, .. }) = grant;
                RouteSummary {
                    name,
                    operation,
                    expires,
                    status,
                }
            })
            .collect(),
    )
}

/// Withdraw all saved routes, including approvals for an inactive workspace.
pub fn revoke_all(ws: &Path) -> Result<()> {
    revoke(ws, Withdrawal::All, &lock(ws)?)
}

enum Withdrawal<'a> {
    All,
    Name(&'a str),
    Account(&'a str),
}

fn revoke(ws: &Path, target: Withdrawal<'_>, guard: &File) -> Result<()> {
    let Record {
        mut config, source, ..
    } = match Config::read(ws) {
        Ok(Some(record)) => record,
        Ok(None) if matches!(target, Withdrawal::All) => return fence(guard, None),
        Ok(None) => return Err(Error::Denied),
        Err(_) if matches!(target, Withdrawal::All) => {
            // A malformed record must not prevent emergency withdrawal. Never
            // follow a link or republish a single byte of an unknown format.
            let path = ws.join(FILE);
            let old = open(&path)?;
            verify(old.metadata()?.is_file(), "invalid policy file")?;
            fence(guard, None)?;
            fs::remove_file(path)?;
            File::open(ws)?.sync_all()?;
            return drain(&old);
        }
        Err(error) => return Err(error),
    };
    let audit = config.audit(ws, false);
    let removed = if matches!(target, Withdrawal::All) {
        config.grants.clear();
        Vec::new()
    } else {
        // Match the saved alias, not today's binding. Withdrawal must work
        // even after an account was rotated, removed or made unreadable.
        let (removed, retained): (Vec<_>, Vec<_>) =
            config.grants.into_iter().partition(|grant| match target {
                Withdrawal::Name(route) => grant.fields().0 == route,
                Withdrawal::Account(alias) => grant.uses_account(alias),
                Withdrawal::All => unreachable!(),
            });
        if removed.is_empty() {
            return Err(Error::Denied);
        }
        config.grants = retained;
        removed
    };
    if config.version == 2 {
        config.revision = Some(config.digest()?);
    }
    publish(ws, &config, Some(&source), guard)?;
    if let Some(log) = audit {
        if removed.is_empty() {
            log.record(Uuid::new_v4(), "revoked", None)?;
        }
        for grant in removed {
            log.record(Uuid::new_v4(), "revoked", Some(grant.scope()))?;
        }
    }
    Ok(())
}

fn review_grant(
    ws: &Path,
    config: &Config,
    seconds: u64,
    options: &Options,
    input: Option<&Reference>,
    account: Option<&super::account::Slot>,
) -> Result<Option<File>> {
    let binding = config.binding.as_ref().ok_or(Error::Denied)?;
    let proposed = config.grants.last().ok_or(Error::Denied)?;
    let head = Approval::read(ws.join(LOCK), 64)?.map(|(pin, _)| Stamp::from(&pin.metadata));
    let mut route = proposed.summary(false);
    let fields = route.as_object_mut().ok_or(Error::Denied)?;
    fields.remove("status");
    fields.remove("expires");
    fields.insert("header".into(), json!(input.map(|value| value.header)));
    if let Some(slot) = account {
        fields.insert("account".into(), json!(slot.name));
    }
    let review = json!({
        "workspace": binding.id, "generation": binding.generation,
        "route": route, "operation":proposed.scope().1, "ttl_seconds": seconds, "scope": proposed.disclosure(),
        "activation": "Changing policy interrupts existing routes. Start a new run for the new policy.",
        "existing_routes": config.grants.len() - 1,
    });
    let reference = input.map(Reference::binding);
    let bytes = serde_json::to_vec(&(
        "grant-v1",
        binding,
        &head,
        &config.revision,
        reference,
        account,
        &review,
    ))
    .map_err(|_| Error::Invalid("cannot review grant"))?;
    let plan_id = format!("{:x}", Sha256::digest(bytes));
    if options.dry_run {
        let mut out = io::stdout().lock();
        serde_json::to_writer_pretty(&mut out, &json!({"plan_id":plan_id,"review":review}))
            .map_err(|_| Error::Invalid("cannot write grant preview"))?;
        writeln!(out)?;
        return Ok(None);
    }
    verify(
        options.confirm.as_ref() == Some(&plan_id),
        "grant changed; review again with -n",
    )?;
    // No lock file is created during preview. A first approval must win an
    // exclusive create; an intervening grant/revoke cycle invalidates review.
    let guard = acquire(ws, head.is_none())?;
    if let Some(expected) = head {
        verify(
            Stamp::from(&guard.metadata()?) == expected,
            "policy changed during approval",
        )?;
    }
    Ok(Some(guard))
}

fn grant(ws: &Path, command: Command) -> Result<()> {
    available(ws)?;
    let active = Active::load(ws)?
        .filter(|a| a.mode != super::Mode::Off)
        .ok_or(Error::Invalid(
            "grants require a locked Restricted or Balanced Process workspace",
        ))?;
    let (mut options, service) = match command {
        Command::GrantModel { options, model } => (options, super::Service::Model(model)),
        Command::GrantGit { options, operation } => (options, super::Service::Git(operation)),
        Command::GrantPackage { options, sha256 } => {
            verify(
                (options.dry_run || options.confirm.is_some())
                    && options.account.is_none()
                    && options.header.is_none()
                    && options.credential_ref.is_none(),
                "package downloads require review and cannot use credentials",
            )?;
            (options, super::Service::Package(sha256))
        }
        _ => unreachable!(),
    };
    let seconds = options.seconds()?;
    let direct = !options.dry_run && options.confirm.is_none();
    if active.mode == super::Mode::Restricted {
        verify(
            !direct
                && options.account.is_none()
                && options.header.is_none()
                && options.credential_ref.is_none()
                && !matches!(service, super::Service::Git(Operation::Push)),
            "Restricted requires reviewed credential-free model, Git fetch or pinned package endpoints",
        )?;
    }
    let account = if let Some(alias) = &options.account {
        verify(!direct, "account grants require --dry-run or --confirm")?;
        let resolved = super::account::resolve(ws, alias, &service, seconds)?;
        options.url = Some(resolved.url);
        options.header = Some(resolved.header);
        options.credential_ref = Some(resolved.credential_ref);
        Some(resolved.slot)
    } else {
        None
    };
    let guard = direct.then(|| lock(ws)).transpose()?;
    let expires = unix_time() + seconds;
    let name = std::mem::take(&mut options.name);
    let url = options
        .url
        .take()
        .ok_or(Error::Invalid("missing endpoint"))?;
    let grant = match service {
        super::Service::Package(sha256) => Grant::Package {
            name,
            url,
            sha256,
            expires,
        },
        super::Service::Model(model) => Grant::Model {
            name,
            url,
            model,
            expires,
            credential: None,
        },
        super::Service::Git(operation) => Grant::Git {
            name,
            url,
            operation,
            expires,
            credential: None,
        },
    };
    let (mut config, previous) = match Config::read(ws)? {
        Some(Record { config, source, .. }) => {
            verify(
                config.matches(Some(&active)),
                "revoke old policy before granting under a new workspace revision",
            )?;
            (config, Some(source))
        }
        None => (
            Config {
                version: 2,
                binding: Some(active.binding),
                revision: None,
                grants: vec![],
            },
            None,
        ),
    };
    config.grants.push(grant);
    config.validate()?;
    let input = options.credential(ws, &active.roots)?;
    let guard = match guard {
        Some(guard) => guard,
        None => {
            let Some(guard) = review_grant(
                ws,
                &config,
                seconds,
                &options,
                input.as_ref(),
                account.as_ref(),
            )?
            else {
                return Ok(());
            };
            guard
        }
    };
    if let Some(reference) = input {
        let Some(Grant::Model { credential, .. } | Grant::Git { credential, .. }) =
            config.grants.last_mut()
        else {
            return Err(Error::Denied);
        };
        *credential = Some(reference.approve(account)?);
    }
    let proposed = config.grants.last().ok_or(Error::Denied)?;
    eprintln!(
        "{} Changing policy interrupts existing routes; new grants require a new run.",
        proposed.disclosure()
    );
    config.revision = Some(config.digest()?);
    let audit = config.audit(ws, false).ok_or(Error::Audit)?;
    let correlation = Uuid::new_v4();
    let scope = config.grants.last().map(Grant::scope);
    audit.record(correlation, "approval-intent", scope)?;
    available(ws)?;
    verify(
        active.source.unchanged(),
        "workspace revision changed during approval",
    )?;
    publish(ws, &config, previous.as_ref(), &guard)?;
    audit.record(correlation, "approved", scope)
}

/// Dispatch operator arguments including `policy` but excluding the caller's
/// workspace selector. Listing does not resolve credentials. Changes fence all
/// current routes; only a fresh run can admit a new revision.
pub fn run(ws: &Path, args: &[String]) -> Result<()> {
    verify(
        args.first().is_some_and(|arg| arg == "policy"),
        "expected policy command",
    )?;
    let command = Command::try_parse_from(args).map_err(|_| Error::Invalid(
        "policy list | audit [--unknown | --capacity] | revoke NAME|--account SLOT|--all | grant-package NAME --url URL --sha256 HEX --ttl DURATION {-n | --confirm PLAN} | grant-model NAME --model ID | grant-git NAME --operation fetch|push; model and Git require --ttl DURATION with --account NAME {-n | --confirm PLAN} or --url URL [--header Authorization|X-Api-Key --credential-ref PATH] [-n | --confirm PLAN]",
    ))?;
    if let Command::Audit { unknown, capacity } = command {
        return super::decisions::inspect(ws, unknown, capacity);
    }
    if let Command::List = command {
        let value = list(ws)?;
        let mut out = io::stdout().lock();
        serde_json::to_writer_pretty(&mut out, &value)
            .map_err(|_| Error::Invalid("cannot write policy list"))?;
        writeln!(out)?;
        return Ok(());
    }
    match command {
        Command::Revoke { name, account, all } => {
            let target = match (name.as_deref(), account.as_deref(), all) {
                (Some(route), None, false) => Withdrawal::Name(route),
                (None, Some(alias), false) => Withdrawal::Account(alias),
                (None, None, true) => Withdrawal::All,
                _ => return Err(Error::Denied),
            };
            revoke(ws, target, &lock(ws)?)
        }
        command => grant(ws, command),
    }
}
