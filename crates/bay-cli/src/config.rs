use crate::{Error, Result, store};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Workspace {
    pub mode: String,
    pub seed: String,
    pub source: Option<PathBuf>,
    pub binding: Option<PathBuf>,
    #[serde(default)]
    pub exchange: bool,
}

impl Workspace {
    pub fn original(&self) -> Option<&Path> {
        self.source.as_deref().filter(|_| self.mode == "original")
    }
    pub fn label(&self) -> &'static str {
        if self.original().is_some() {
            "Live Mode — Original Workspace"
        } else {
            "Draft Mode — Copy Workspace"
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub kind: String,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default = "root_cwd")]
    pub cwd: String,
}
fn root_cwd() -> String {
    "project:/".into()
}
impl Entry {
    pub fn command(&self) -> Result<Vec<String>> {
        require!(self.argv.iter().all(|s| !s.contains('\0')), "invalid argv");
        match self.kind.as_str() {
            "none" if self.argv.is_empty() => Ok(vec![]),
            "shell" if self.argv.is_empty() => Ok(vec!["/bin/bash".into(), "-i".into()]),
            "omp" | "pi" if self.argv.is_empty() => Ok(vec![self.kind.clone()]),
            "omp" | "pi" if self.argv[0] == self.kind => Ok(self.argv.clone()),
            "shell" | "exec" if !self.argv.is_empty() && !self.argv[0].is_empty() => {
                Ok(self.argv.clone())
            }
            _ => Err(Error::Refused("invalid entry kind or argv".into())),
        }
    }
    pub fn path(&self) -> Result<String> {
        let sub = self
            .cwd
            .strip_prefix("project:/")
            .ok_or_else(|| Error::Refused("cwd must start with project:/".into()))?;
        require!(
            Path::new(sub)
                .components()
                .all(|p| matches!(p, std::path::Component::Normal(_)))
                && !sub.contains('\0'),
            "invalid working directory"
        );
        Ok(if sub.is_empty() {
            "/work/repo".into()
        } else {
            format!("/work/repo/{sub}")
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub(crate) enum Retain {
    Count(usize),
    All(String),
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Checkpoints {
    pub frequency: String,
    pub retain: Retain,
    pub on_stop: Option<bool>,
    pub on_open: Option<bool>,
    pub on_handoff: Option<bool>,
    pub before_write: Option<Vec<String>>,
    #[serde(default = "enabled", skip_serializing_if = "is_enabled")]
    pub allow_pinning: bool,
    #[serde(default, skip_serializing_if = "bay_history::Compression::is_auto")]
    pub compression: bay_history::Compression,
    #[serde(
        default,
        skip_serializing_if = "bay_history::Deduplication::is_chunked"
    )]
    pub deduplication: bay_history::Deduplication,
    #[serde(default)]
    pub interval_minutes: u64,
    // Omit enabled defaults so old approved locks retain their digest.
    #[serde(default = "enabled", skip_serializing_if = "is_enabled")]
    pub include_session: bool,
    #[serde(default = "enabled", skip_serializing_if = "is_enabled")]
    pub include_attachments: bool,
    #[serde(default = "enabled", skip_serializing_if = "is_enabled")]
    pub include_private_notes: bool,
    #[serde(default = "enabled", skip_serializing_if = "is_enabled")]
    pub encrypt_session: bool,
}
fn enabled() -> bool {
    true
}
fn is_enabled(value: &bool) -> bool {
    *value
}
fn keep() -> String {
    "keep".into()
}
impl Checkpoints {
    const WRITES: [&'static str; 5] = ["apply", "absorb", "restore", "migrate", "peer-accept"];
    const SESSION_FIELDS: [&'static str; 4] = [
        "checkpoints.include_session",
        "checkpoints.include_attachments",
        "checkpoints.include_private_notes",
        "checkpoints.encrypt_session",
    ];

    fn writes(&self) -> impl Iterator<Item = &'static str> + '_ {
        Self::WRITES.into_iter().filter(|event| self.before(event))
    }

    pub fn effective(&self) -> serde_json::Value {
        serde_json::json!({
            "frequency": self.frequency, "retain": self.retain,
            "allow_pinning": self.allow_pinning,
            "compression": self.compression,
            "deduplication": self.deduplication,
            "include_session": self.include_session,
            "include_attachments": self.include_attachments,
            "include_private_notes": self.include_private_notes,
            "encrypt_session": self.encrypt_session,
            "on_open": self.open(), "on_stop": self.stop(), "on_handoff": self.handoff(),
            "before_write": self.writes().collect::<Vec<_>>(),
            "interval_minutes": self.interval_minutes
        })
    }

    pub fn stop(&self) -> bool {
        self.on_stop.unwrap_or(self.frequency != "manual")
    }
    pub fn open(&self) -> bool {
        self.on_open.unwrap_or(self.frequency == "frequent")
    }
    pub fn handoff(&self) -> bool {
        self.on_handoff.unwrap_or(self.frequency == "frequent")
    }
    pub fn before(&self, event: &str) -> bool {
        self.before_write.as_ref().map_or(
            matches!(self.frequency.as_str(), "balanced" | "frequent"),
            |list| list.iter().any(|e| e == event),
        )
    }
    pub fn limit(&self) -> Option<usize> {
        match self.retain {
            Retain::Count(n) => Some(n),
            Retain::All(_) => None,
        }
    }
}
impl std::fmt::Display for Checkpoints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let on = |enabled| if enabled { "on" } else { "off" };
        write!(f, "Checkpoints: {} · retain ", self.frequency)?;
        match self.limit() {
            Some(count) => write!(f, "{count}")?,
            None => f.write_str("all")?,
        }
        write!(
            f,
            "\nSave on Stop: {} · Open or reattach: {} · Handoff: {}\nBefore writes: ",
            on(self.stop()),
            on(self.open()),
            on(self.handoff())
        )?;
        let mut writes = self.writes();
        f.write_str(writes.next().unwrap_or("none"))?;
        for event in writes {
            write!(f, ",{event}")?;
        }
        match self.interval_minutes {
            0 => f.write_str(" · timer off")?,
            n => write!(f, " · every {n} min")?,
        }
        write!(
            f,
            " · Pinning: {} · Compression: {} · Deduplication: {}\nOMP/Pi conversations: {} · Attachments: {} · Private notes: {} · Encryption: {}",
            on(self.allow_pinning),
            if self.compression.is_auto() {
                "auto"
            } else {
                "off"
            },
            if self.deduplication.is_chunked() {
                "chunked"
            } else {
                "file"
            },
            on(self.include_session),
            on(self.include_attachments),
            on(self.include_private_notes),
            on(self.encrypt_session)
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Network {
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<Vec<String>>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lifecycle {
    pub on_empty: String,
    #[serde(default = "keep")]
    pub on_detach: String,
    #[serde(default)]
    pub idle_shutdown_minutes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_grace_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_preset: Option<String>,
}

impl Lifecycle {
    fn preset_grace(&self) -> u64 {
        if self.empty_preset.as_deref() == Some("gentrix") {
            600
        } else {
            0
        }
    }

    pub(crate) fn grace(&self) -> u64 {
        self.empty_grace_seconds
            .unwrap_or_else(|| self.preset_grace())
    }

    pub(crate) fn summary(&self) -> serde_json::Value {
        let active = self.on_empty == "stop";
        serde_json::json!({
            "on_empty":self.on_empty, "on_detach":self.on_detach,
            "idle_shutdown_minutes":self.idle_shutdown_minutes,
            "requested_seconds":self.empty_grace_seconds,
            "effective_seconds":active.then(|| self.grace()),
            "preset":self.empty_preset.as_deref().unwrap_or("standalone"),
            "source":if self.empty_grace_seconds.is_some() {"explicit"} else {"preset"},
            "inactive_reason":(!active).then_some("on_empty=keep"),
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Barrier {
    pub kind: String,
    pub image: Option<String>,
    pub inventory: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Updates {
    pub approval: Approval,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Approval {
    Individual,
    Followers,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub schema: u32,
    pub id: Uuid,
    pub name: String,
    pub owner: String,
    pub generation: u64,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defaults_sha256: Option<String>,
    pub profiles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<Updates>,
    pub pins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origins: Option<Origins>,
    pub workspace: Workspace,
    pub entry: Entry,
    pub checkpoints: Checkpoints,
    pub network: Network,
    pub lifecycle: Lifecycle,
    pub barrier: Barrier,
    #[serde(default)]
    pub peers: bay_peers::Peers,
}
impl Barrier {
    pub fn private_kernel(&self) -> bool {
        matches!(self.kind.as_str(), "fullvm" | "microvm")
    }
}
impl Config {
    pub(crate) fn shutdown_summary(&self) -> serde_json::Value {
        let mut policy = self.lifecycle.summary();
        if self.barrier.private_kernel() {
            policy["effective_seconds"] = serde_json::Value::Null;
            policy["inactive_reason"] = "guest_managed".into();
        }
        policy
    }

    pub fn validate(&self) -> Result<()> {
        require!(
            self.schema == 1 && self.generation > 0,
            "unsupported workspace version"
        );
        require!(
            self.defaults_sha256
                .as_deref()
                .is_none_or(bay_core::valid_digest),
            "invalid defaults revision"
        );
        require!(
            self.name.len() <= 64
                && self
                    .name
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_lowercase)
                && self
                    .name
                    .bytes()
                    .all(|v| v.is_ascii_alphanumeric() || b"._-".contains(&v))
                && Uuid::parse_str(&self.name).is_err(),
            "invalid workspace name"
        );
        require!(
            (self.workspace.mode == "copy"
                || (self.workspace.original().is_some()
                    && self.barrier.kind == "process"
                    && self.network.mode == "off"
                    && !self.workspace.exchange
                    && self.workspace.binding == self.workspace.source))
                && match self.barrier.kind.as_str() {
                    "process" => self.barrier.image.is_none() && self.barrier.inventory.is_none(),
                    "microvm" | "fullvm" =>
                        (self.barrier.kind != "fullvm"
                            || (self.entry.kind == "shell"
                                && self.entry.argv.is_empty()
                                && self.entry.cwd == "project:/"))
                            && self.network.mode == "off"
                            && self.workspace.mode == "copy"
                            && !self.workspace.exchange
                            && self.barrier.inventory.is_none()
                            && self
                                .barrier
                                .image
                                .as_deref()
                                .is_some_and(bay_core::valid_digest)
                            && self.lifecycle.on_detach == "keep"
                            && self.lifecycle.idle_shutdown_minutes == 0
                            && self.lifecycle.grace() == 0
                            && self.checkpoints.interval_minutes == 0
                            && !self.checkpoints.handoff(),
                    "container" | "gvisor" =>
                        self.network.mode == "off"
                            && self
                                .barrier
                                .image
                                .as_deref()
                                .and_then(|id| id.strip_prefix("sha256:"))
                                .is_some_and(bay_core::valid_digest)
                            && self
                                .barrier
                                .inventory
                                .as_deref()
                                .is_some_and(bay_core::valid_digest),
                    _ => false,
                },
            "Live requires an offline process at the original. Container and gVisor need an offline OCI Draft. A microVM Draft needs an offline image, no exchange, timer or handoff policy, and keep on detach."
        );
        require!(
            matches!(
                self.network.mode.as_str(),
                "off" | "restricted" | "balanced"
            ),
            "unsupported network policy"
        );
        if let Some(routes) = &self.network.required {
            require!(
                bay_profiles::valid_requirements(routes)
                    && (routes.is_empty() || self.network.mode != "off")
                    && (self.network.mode != "restricted"
                        || !routes.iter().any(|r| r.ends_with(":git.push"))),
                "invalid network.required: use unique name:operation routes compatible with this network"
            );
        }
        require!(
            matches!(
                self.checkpoints.frequency.as_str(),
                "manual" | "minimal" | "balanced" | "frequent"
            ) && self.checkpoints.interval_minutes <= 525600
                && self
                    .checkpoints
                    .before_write
                    .as_ref()
                    .is_none_or(|list| list
                        .iter()
                        .all(|e| Checkpoints::WRITES.contains(&e.as_str())))
                && !matches!(&self.checkpoints.retain,Retain::All(s) if s!="all"),
            "unsupported checkpoint policy"
        );
        require!(
            self.checkpoints.limit() != Some(0),
            "retention must be positive or all"
        );
        require!(
            !self.checkpoints.include_session || self.checkpoints.encrypt_session,
            "checkpoints.encrypt_session must be true when checkpoints.include_session is true"
        );
        require!(
            matches!(self.lifecycle.on_empty.as_str(), "keep" | "stop")
                && matches!(self.lifecycle.on_detach.as_str(), "keep" | "stop")
                && self.lifecycle.idle_shutdown_minutes <= 525600
                && self.lifecycle.grace() <= 31_536_000
                && matches!(
                    self.lifecycle.empty_preset.as_deref(),
                    None | Some("standalone" | "gentrix")
                ),
            "invalid lifecycle policy"
        );
        require!(
            matches!(
                (self.workspace.seed.as_str(), &self.workspace.source),
                ("empty", None) | ("copy", Some(_)) | ("original", Some(_))
            ) && (self.workspace.seed == "original") == self.workspace.original().is_some()
                && (!self.workspace.exchange || self.workspace.source.is_some()),
            "invalid seed or exchange target"
        );
        self.peers.validate(self.id)?;
        let cwd = self.entry.path()?;
        let command = self.entry.command()?;
        if self.barrier.kind == "microvm" && matches!(self.entry.kind.as_str(), "omp" | "pi") {
            bay_entry::guest_options(&self.entry.kind, &command)?;
            bay_entry::validate("none", &[], &cwd)?;
        } else {
            bay_entry::validate(&self.entry.kind, &command, &cwd)?;
        }
        Ok(())
    }
}

pub(crate) fn eligible(routes: &[bay_broker::RouteSummary], spec: &str) -> bool {
    spec.split_once(':').is_some_and(|(name, op)| {
        routes
            .iter()
            .any(|r| r.name == name && r.operation == op && r.status == "eligible")
    })
}

/// Metadata-only cold-start check. A running listener may have admitted an
/// entirely different policy, so never use this for warm attachment.
#[derive(Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RouteCheck {
    NotRequired,
    NotChecked,
    Eligible,
    Blocked,
    Unavailable,
}

impl RouteCheck {
    pub(crate) fn inspect(ws: &Path, cfg: &Config, phase: &str) -> Self {
        let Some(required) = cfg.network.required.as_ref().filter(|r| !r.is_empty()) else {
            return Self::NotRequired;
        };
        if phase != "stopped" {
            return Self::NotChecked;
        }
        let Ok(routes) = bay_broker::routes(ws) else {
            return Self::Unavailable;
        };
        if required.iter().all(|spec| eligible(&routes, spec)) {
            Self::Eligible
        } else {
            Self::Blocked
        }
    }

    pub(crate) fn blocked(&self) -> bool {
        matches!(self, Self::Blocked | Self::Unavailable)
    }

    pub(crate) fn message(&self) -> Option<&'static str> {
        match self {
            Self::NotRequired => None,
            Self::NotChecked => Some("Required routes: live admission not checked."),
            Self::Eligible => {
                Some("Required routes: eligible for launch checks. Provider not verified.")
            }
            Self::Blocked => Some("Required route missing, expired, withheld or wrong operation."),
            Self::Unavailable => Some("Cannot verify required service routes."),
        }
    }
}

fn replaces_section(key: &str, value: &toml::Value) -> bool {
    key == "entry" || key == "barrier" && value.get("kind").is_some()
}

fn merge(base: &mut toml::Table, overlay: toml::Table) {
    for (key, value) in overlay {
        // Provider and image form one selection. Never carry an unrelated
        // image into a Process override or a recovered workspace.
        if !replaces_section(&key, &value) {
            if let (Some(toml::Value::Table(existing)), toml::Value::Table(new)) =
                (base.get_mut(&key), &value)
            {
                merge(existing, new.clone());
                continue;
            }
        }
        base.insert(key, value);
    }
}

const BASE: &str = r#"
schema=1
[barrier]
kind="process"
[entry]
kind="shell"
[checkpoints]
retain=3
frequency="minimal"
[network]
mode="balanced"
[lifecycle]
on_empty="stop"
"#;

/// Isolated attempts must never inherit a default startup command or account.
pub(crate) fn isolated(root: &Path, id: Uuid, name: &str) -> Result<(String, Config)> {
    let mut table: toml::Table = toml::from_str(BASE)?;
    table.insert("id".into(), id.to_string().into());
    table.insert("name".into(), name.into());
    table.insert("profiles".into(), toml::Value::Array(Vec::new()));
    table.insert(
        "workspace".into(),
        toml::Value::Table(toml::toml! {mode="copy"
        seed="empty"}),
    );
    table.insert(
        "network".into(),
        toml::Value::Table(toml::toml! {mode="off"}),
    );
    let text = toml::to_string_pretty(&table)?;
    table.insert("pins".into(), toml::Value::Array(Vec::new()));
    table.insert("generation".into(), 1.into());
    table.insert("owner".into(), store::owner(root)?.into());
    table.insert("digest".into(), digest_source(&text).into());
    let cfg: Config = toml::Value::Table(table).try_into()?;
    cfg.validate()?;
    Ok((text, cfg))
}

pub(crate) fn resolve(root: &Path, text: &str, generation: u64) -> Result<Config> {
    resolve_source(root, text, generation, None)
}

fn preferences(root: &Path, text: &str, generation: u64) -> Result<Config> {
    read_preferences(root, text, generation, &mut Sources::default())
}

#[derive(Default)]
struct Sources {
    winners: Origins,
    field: Option<String>,
    layers: Vec<serde_json::Value>,
    inherited: Option<(toml::Value, serde_json::Value)>,
}

fn note_sources(sources: &mut Sources, name: &str, layer: &toml::Table) {
    for (section, value) in layer {
        if !matches!(
            section.as_str(),
            "entry" | "barrier" | "network" | "checkpoints" | "lifecycle" | "updates"
        ) {
            continue;
        }
        let prefix = format!("{section}.");
        if replaces_section(section, value) || !value.is_table() {
            sources.winners.retain(|key, _| !key.starts_with(&prefix));
            if sources
                .field
                .as_ref()
                .is_some_and(|key| key.starts_with(&prefix))
            {
                sources.layers.clear();
            }
        }
        if let Some(fields) = value.as_table() {
            for field in fields.keys() {
                let key = format!("{prefix}{field}");
                if sources.field.as_ref() == Some(&key) {
                    sources
                        .layers
                        .push(serde_json::json!({"source":name,"value":fields[field]}));
                }
                sources.winners.insert(key, name.to_owned());
            }
        }
    }
}

fn read_preferences(
    root: &Path,
    text: &str,
    generation: u64,
    trace: &mut Sources,
) -> Result<Config> {
    let local: toml::Table = toml::from_str(text)?;
    let mut table: toml::Table = toml::from_str(BASE)?;
    note_sources(trace, "built-in", &table);
    // Only an absent file means no defaults. Open without following links
    // rather than probing a link target and silently skipping a broken one.
    let defaults = match store::read(&root.join("defaults.toml")) {
        Ok(text) => Some(text),
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if let Some(text) = defaults {
        let overlay: toml::Table = toml::from_str(&text)?;
        // Commit to the same bytes we parsed, including shadowed preferences.
        // Do not copy unrelated commands or comments into portable locks.
        table.insert("defaults_sha256".into(), digest_source(&text).into());
        require!(
            overlay.keys().all(|k| matches!(
                k.as_str(),
                "schema"
                    | "entry"
                    | "checkpoints"
                    | "network"
                    | "lifecycle"
                    | "barrier"
                    | "profiles"
            )),
            "invalid global settings"
        );
        require!(
            overlay
                .get("schema")
                .is_none_or(|v| v.as_integer() == Some(1)),
            "unsupported defaults schema"
        );
        note_sources(trace, "defaults.toml", &overlay);
        merge(&mut table, overlay);
    }
    let names: Vec<String> = local
        .get("profiles")
        .or_else(|| table.get("profiles"))
        .cloned()
        .map(toml::Value::try_into)
        .transpose()?
        .unwrap_or_default();
    let mut pins = Vec::new();
    for name in &names {
        let pin = bay_profiles::pin(root, name)?;
        let settings = bay_profiles::settings(root, &pin)?;
        require!(
            settings.keys().all(|k| matches!(
                k.as_str(),
                "entry" | "checkpoints" | "network" | "lifecycle" | "updates"
            )),
            "profile cannot set workspace identity or access"
        );
        note_sources(trace, &pin, &settings);
        merge(&mut table, settings);
        pins.push(pin);
    }
    require!(
        ![
            "pins",
            "owner",
            "generation",
            "digest",
            "origins",
            "defaults_sha256"
        ]
        .iter()
        .any(|k| local.contains_key(*k)),
        "lock fields in workspace preferences"
    );
    if let Some(section @ ("entry" | "barrier")) = trace.field.as_deref() {
        if local.contains_key(section) {
            // Capture the actual merged lower layers, not individual fields:
            // removing an entry must never splice together unrelated commands.
            let value = table
                .get(section)
                .ok_or_else(|| Error::Refused("missing inherited section".into()))?
                .clone();
            trace.inherited = Some((
                value,
                serde_json::to_value(section_sources(section, &trace.winners))?,
            ));
        }
    }
    note_sources(trace, "bay.toml", &local);
    merge(&mut table, local);
    table.insert("profiles".into(), toml::Value::try_from(names)?);
    table.insert("pins".into(), toml::Value::try_from(pins)?);
    table.insert("generation".into(), toml::Value::try_from(generation)?);
    table.insert("owner".into(), store::owner(root)?.into());
    table.insert("digest".into(), digest_source(text).into());
    let mut config: Config = toml::Value::Table(table).try_into()?;
    config.origins = Some(effective_origins(std::mem::take(&mut trace.winners)));
    require!(
        config.barrier.inventory.is_none(),
        "image inventory is a resolved lock field"
    );
    Ok(config)
}

/// Restore an authenticated image pin into a fresh offline registry. This
/// validates only the lock, not image availability or launch readiness.
pub(crate) fn offline_lock(root: &Path, text: &str, barrier: &Barrier) -> Result<Config> {
    let mut cfg = preferences(root, text, 1)?;
    cfg.barrier.inventory.clone_from(&barrier.inventory);
    require!(
        cfg.barrier == *barrier,
        "restored barrier differs from the archived pin"
    );
    cfg.validate()?;
    Ok(cfg)
}

fn settings(config: &Config) -> serde_json::Value {
    serde_json::json!({
        "barrier": {"kind": config.barrier.kind, "image": config.barrier.image},
        "entry": config.entry, "network": config.network, "checkpoints": config.checkpoints.effective(),
        "lifecycle": config.lifecycle,
        "updates": {"approval": config.updates.as_ref().map_or(&Approval::Individual, |u| &u.approval)},
        "profiles": config.profiles, "pins": config.pins,
        "defaults_sha256":config.defaults_sha256,
    })
}

type Origins = std::collections::BTreeMap<String, String>;

fn effective_origins(mut winners: Origins) -> Origins {
    // Fields defaulted by serde or the frequency preset, rather than BASE.
    for key in [
        "entry.argv",
        "entry.cwd",
        "lifecycle.on_detach",
        "lifecycle.idle_shutdown_minutes",
        "checkpoints.allow_pinning",
        "checkpoints.interval_minutes",
    ] {
        winners
            .entry(key.into())
            .or_insert_with(|| "built-in".into());
    }
    for key in [
        "checkpoints.on_open",
        "checkpoints.on_stop",
        "checkpoints.on_handoff",
        "checkpoints.before_write",
    ] {
        winners
            .entry(key.into())
            .or_insert_with(|| "checkpoints.frequency".into());
    }
    winners
}

impl Config {
    /// Display implicit sources without changing old lock digests.
    pub(crate) fn enrollment_sources(origins: &Origins) -> impl Iterator<Item = (&str, &str)> {
        origins.iter().map(|(k, v)| (k.as_str(), v.as_str())).chain(
            Checkpoints::SESSION_FIELDS
                .into_iter()
                .chain(["checkpoints.compression", "checkpoints.deduplication"])
                .filter(|key| !origins.contains_key(*key))
                .map(|key| (key, "built-in")),
        )
    }

    /// A migration writes these fields into private preferences, without
    /// adopting unrelated changes in today's defaults and profiles.
    pub(crate) fn record_offline_transition(&mut self, barrier_changed: bool) {
        self.network.mode = "off".into();
        self.network.required = Some(Vec::new());
        if let Some(origins) = &mut self.origins {
            origins.insert("network.mode".into(), "bay.toml".into());
            origins.insert("network.required".into(), "bay.toml".into());
            if barrier_changed {
                origins.insert("barrier.kind".into(), "bay.toml".into());
                origins.remove("barrier.image");
                if self.barrier.image.is_some() {
                    origins.insert("barrier.image".into(), "bay.toml".into());
                }
            }
        }
    }
}

// Record only explicit policy sources for new fields in locks. Otherwise resolving
// unchanged preferences would invalidate approvals and flag settings drift.
fn policy_source<'a>(origins: &'a Origins, key: &str) -> Option<&'a str> {
    origins.get(key).map(String::as_str).or_else(|| match key {
        "lifecycle.empty_preset"
        | "updates.approval"
        | "network.required"
        | "checkpoints.compression"
        | "checkpoints.deduplication" => Some("built-in"),
        "lifecycle.empty_grace_seconds" => Some("lifecycle.empty_preset"),
        _ => Checkpoints::SESSION_FIELDS
            .contains(&key)
            .then_some("built-in"),
    })
}

// Include defaults supplied by deserialization, without serializing them into
// preferences or a historical lock. A preset delay is derived, not a layer.
fn implicit_layer(key: &str) -> Option<serde_json::Value> {
    match key {
        "lifecycle.empty_preset" => Some("standalone".into()),
        "updates.approval" => Some(serde_json::json!(Approval::Individual)),
        "network.required" => Some(serde_json::json!([])),
        "lifecycle.on_detach" => Some(keep().into()),
        "lifecycle.idle_shutdown_minutes" | "checkpoints.interval_minutes" => Some(0.into()),
        "checkpoints.allow_pinning" => Some(enabled().into()),
        "checkpoints.compression" => Some("auto".into()),
        "checkpoints.deduplication" => Some("chunked".into()),
        _ if Checkpoints::SESSION_FIELDS.contains(&key) => Some(enabled().into()),
        _ => None,
    }
}

fn explained_value(config: &Config, section: &str, name: &str) -> serde_json::Value {
    match (section, name) {
        ("network", "required") => {
            serde_json::json!(config.network.required.as_deref().unwrap_or_default())
        }
        ("lifecycle", "empty_preset") => config
            .lifecycle
            .empty_preset
            .as_deref()
            .unwrap_or("standalone")
            .into(),
        ("lifecycle", "empty_grace_seconds") => config.lifecycle.grace().into(),
        _ => settings(config)[section][name].take(),
    }
}

// Report only reductions relative to what is running, not to a proposal
// which the operator may never adopt.
fn retention_impact(
    ws: &Path,
    active: &Config,
    value: &serde_json::Value,
) -> Result<serde_json::Value> {
    if value == "all" {
        return Ok(serde_json::Value::Null);
    }
    let Some(limit) = value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
    else {
        return Ok(serde_json::json!({"error":"invalid inherited retention"}));
    };
    if active
        .checkpoints
        .limit()
        .is_some_and(|current| limit >= current)
    {
        return Ok(serde_json::Value::Null);
    }
    Ok(serde_json::to_value(bay_history::next_save(
        ws,
        Some(limit),
    )?)?)
}

fn section_sources<'a>(
    section: &str,
    origins: &'a Origins,
) -> std::collections::BTreeMap<&'a str, &'a str> {
    let mut fields: std::collections::BTreeMap<_, _> = origins
        .iter()
        .filter_map(|(key, source)| {
            let (group, field) = key.split_once('.')?;
            (group == section).then_some((field, source.as_str()))
        })
        .collect();
    if section == "entry" {
        for name in ["argv", "cwd"] {
            fields.entry(name).or_insert("built-in");
        }
    }
    fields
}

impl Entry {
    pub(crate) fn projected_command(&self, barrier: &Barrier) -> Result<Vec<String>> {
        let manual = barrier.kind == "microvm" && self.kind == "none";
        if (manual || (barrier.private_kernel() && self.kind == "shell")) && self.argv.is_empty() {
            let mut argv = vec!["/bin/sh".into()];
            if manual || self.cwd != "project:/" {
                argv.push("-i".into());
            }
            Ok(argv)
        } else {
            self.command()
        }
    }
}

fn entry_view(entry: &Entry, barrier: &Barrier) -> Result<serde_json::Value> {
    Ok(
        serde_json::json!({"kind":entry.kind,"argv":entry.argv,"cwd":entry.cwd,
        "command":entry.projected_command(barrier)?,"directory":entry.path()?,"barrier":barrier.kind}),
    )
}

fn barrier_view(barrier: &Barrier) -> serde_json::Value {
    serde_json::json!({"kind":barrier.kind,"image":barrier.image})
}

fn explain_section(
    root: &Path,
    ws: &Path,
    active: &Config,
    section: &str,
    mut trace: Sources,
) -> Result<serde_json::Value> {
    let text = store::read(&ws.join("bay.toml"))?;
    let mut candidate = read_preferences(root, &text, active.generation, &mut trace)?;
    let migration_required = candidate.barrier.kind != active.barrier.kind
        || candidate.barrier.image != active.barrier.image;
    // A new provider may have no image on this host. Do not reuse inventory
    // from another image, or require the operator to install it to inspect it.
    if !migration_required {
        candidate
            .barrier
            .inventory
            .clone_from(&active.barrier.inventory);
        candidate.validate()?;
    }
    let pending = policy_changed(active, &mut candidate);
    let view = |cfg: &Config| {
        if section == "entry" {
            entry_view(&cfg.entry, &cfg.barrier)
        } else {
            Ok(barrier_view(&cfg.barrier))
        }
    };
    let inherited = if let Some((raw, origins)) = trace.inherited {
        let value = if section == "entry" {
            entry_view(&raw.try_into()?, &candidate.barrier)?
        } else {
            let barrier: Barrier = raw.try_into()?;
            require!(
                barrier.inventory.is_none(),
                "image inventory is a resolved lock field"
            );
            barrier_view(&barrier)
        };
        serde_json::json!({"value":value,"sources":origins})
    } else {
        serde_json::Value::Null
    };
    Ok(serde_json::json!({
        "id":active.id,"generation":active.generation,"pending":pending,"section":section,"migration_required":migration_required,
        "active":view(active)?,"active_sources":active.origins.as_ref().map(|s|section_sources(section,s)),
        "candidate":view(&candidate)?,"candidate_sources":section_sources(section,candidate.origins.as_ref().unwrap()),
        "without_override":inherited,
    }))
}

pub(crate) fn explain_sources(
    root: &Path,
    ws: &Path,
    active: &Config,
    field: Option<&str>,
) -> Result<serde_json::Value> {
    let mut sources = Sources {
        field: field.map(str::to_owned),
        ..Sources::default()
    };
    if let Some(section @ ("entry" | "barrier")) = field {
        return explain_section(root, ws, active, section, sources);
    }
    if let Some(value) = field.and_then(implicit_layer) {
        sources
            .layers
            .push(serde_json::json!({"source":"built-in","value":value}));
    }
    let mut candidate = candidate_settings(root, ws, active, &mut sources)?;
    let pending = policy_changed(active, &mut candidate);
    let winners = candidate.origins.as_ref().unwrap();
    let saved = active.origins.as_ref();
    if let Some(key) = field {
        let (section, name) = key.split_once('.').ok_or_else(|| {
            Error::Refused("use section.field, for example checkpoints.retain".into())
        })?;
        let source = policy_source(winners, key).ok_or_else(|| {
            Error::Refused("unknown or unset policy field; see config explain --sources".into())
        })?;
        let mut without_override = serde_json::Value::Null;
        if source == "bay.toml" && !matches!(section, "entry" | "barrier") {
            if let Some(previous) = sources.layers.iter().rev().nth(1) {
                without_override = previous.clone();
            } else if key == "lifecycle.empty_grace_seconds" {
                without_override = serde_json::json!({
                    "source":"lifecycle.empty_preset",
                    "value":candidate.lifecycle.preset_grace()
                });
            } else if section == "checkpoints" {
                let mut inherited = candidate.checkpoints.clone();
                match name {
                    "on_stop" => inherited.on_stop = None,
                    "on_open" => inherited.on_open = None,
                    "on_handoff" => inherited.on_handoff = None,
                    "before_write" => inherited.before_write = None,
                    _ => (),
                }
                if matches!(name, "on_stop" | "on_open" | "on_handoff" | "before_write") {
                    without_override = serde_json::json!({"source":"checkpoints.frequency","value":inherited.effective()[name]});
                }
            }
        }
        let mut report = serde_json::json!({
            "id": active.id, "generation": active.generation, "pending": pending,
            "active_source": saved.and_then(|origins| policy_source(origins, key)),
            "field": key, "active": explained_value(active, section, name),
            "candidate": explained_value(&candidate, section, name),
            "source": source, "layers": sources.layers, "without_override": without_override,
        });
        if key == "checkpoints.retain" {
            report["lower_retention_next_save"] = serde_json::json!({
                "candidate": retention_impact(ws, active, &report["candidate"])?,
                "without_override": without_override.get("value")
                    .map(|v| retention_impact(ws, active, v)).transpose()?,
            });
        }
        return Ok(report);
    }
    let mut review = approved_settings(active);
    review["pending"] = pending.into();
    review["candidate"] = settings(&candidate);
    review["candidate_sources"] = display_sources(Some(winners));
    review["candidate_shutdown"] = candidate.shutdown_summary();
    Ok(review)
}

fn display_sources(saved: Option<&Origins>) -> serde_json::Value {
    let mut sources = serde_json::json!(saved);
    if let Some(origins) = sources.as_object_mut() {
        for key in Checkpoints::SESSION_FIELDS.into_iter().chain([
            "updates.approval",
            "checkpoints.compression",
            "checkpoints.deduplication",
        ]) {
            origins.entry(key).or_insert_with(|| "built-in".into());
        }
    }
    sources
}

pub(crate) fn approved_settings(active: &Config) -> serde_json::Value {
    serde_json::json!({
        "id": active.id, "generation": active.generation,
        "active": settings(active),
        "active_sources": display_sources(active.origins.as_ref()),
        "active_shutdown": active.shutdown_summary(),
    })
}

/// Compare policy inputs without opening a runtime image or installing files.
pub(crate) fn pending(root: &Path, ws: &Path, active: &Config) -> Result<bool> {
    let mut candidate = candidate_settings(root, ws, active, &mut Sources::default())?;
    Ok(policy_changed(active, &mut candidate))
}

fn policy_changed(active: &Config, candidate: &mut Config) -> bool {
    // Old locks cannot tell us the historical inputs. Only explicit refresh
    // may start recording provenance; discovery never rewrites a lock.
    if active.origins.is_some() {
        return candidate != active;
    }
    let sources = candidate.origins.take();
    let revision = std::mem::replace(
        &mut candidate.defaults_sha256,
        active.defaults_sha256.clone(),
    );
    let changed = candidate != active;
    candidate.origins = sources;
    candidate.defaults_sha256 = revision;
    changed
}

fn candidate_settings(
    root: &Path,
    ws: &Path,
    active: &Config,
    trace: &mut Sources,
) -> Result<Config> {
    let text = store::read(&ws.join("bay.toml"))?;
    let mut candidate = read_preferences(root, &text, active.generation, trace)?;
    candidate
        .barrier
        .inventory
        .clone_from(&active.barrier.inventory);
    candidate.validate()?;
    Ok(candidate)
}

pub(crate) fn resolve_source(
    root: &Path,
    text: &str,
    generation: u64,
    source: Option<&bay_msb::Upgrade<'_>>,
) -> Result<Config> {
    resolve_image(root, preferences(root, text, generation)?, source)
}

fn resolve_image(
    root: &Path,
    mut config: Config,
    source: Option<&bay_msb::Upgrade<'_>>,
) -> Result<Config> {
    if let Some(id) = config.barrier.image.as_deref() {
        if config.barrier.kind == "fullvm" {
            crate::qemu::check(root, id)?;
        } else if config.barrier.kind == "microvm" {
            if let Some(upgrade) = source {
                upgrade.check_image(id)?;
            } else if matches!(config.entry.kind.as_str(), "omp" | "pi") {
                bay_msb::draft_agent(root, id, &config.entry.kind)?;
            } else {
                bay_msb::draft_image(root, id)?;
            }
        } else {
            config.barrier.inventory = Some(crate::image::resolve(root, id)?.1);
        }
    }
    config.validate()?;
    Ok(config)
}

pub(crate) fn load(root: &Path, ws: &Path) -> Result<Config> {
    let config: Config = toml::from_str(&store::read(&ws.join("bay.lock"))?)?;
    require!(
        ws.file_name().unwrap() == config.id.to_string().as_str()
            && config.owner == store::owner(root)?,
        "workspace ID or owner mismatch"
    );
    config.validate()?;
    Ok(config)
}

pub(crate) fn digest_source(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}
pub(crate) fn digest<T>(value: &T) -> Result<String>
where
    T: Serialize,
{
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

#[cfg(test)]
mod tests;
