use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::files::{self, Dir};
use crate::{Error, Result, require};

pub(super) mod tree;

pub(crate) const TEXT: usize = 512 << 10;
pub(crate) const TOTAL: usize = 4 << 20;
pub(crate) const BUNDLE: usize = 8 << 20;
const COUNT: usize = 128;
const DEPTH: usize = 16;

pub(crate) fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub(crate) fn is_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        && !is_digest(s)
        && !SECRET.is_match(s)
}

// A disclosure guard, not proof that arbitrary program text is safe. Every
// accepted byte is shown to the operator before publication.
static RESERVED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
    r"(?i)^(?:\.bay(?:$|[-.])|\.env(?:rc|$|\.)|\.git$|\.ssh$|\.gnupg$|\.netrc$|\.npmrc$|\.pypirc$|",
    r"\.aws$|\.azure$|\.kube$|\.docker$|gcloud$|\.password-store$|keyrings?$|\.git-credentials$|",
    r"\.?(?:credentials?|secrets?|tokens?|auth|oauth|cookies?|mcp|history|sessions?|transcripts?|",
    r"passwords?|passwd|api[_-]?keys?|private[_-]?keys?|authorization|known_hosts|authorized_keys)(?:$|[._-])|",
    r"id_(?:rsa|dsa|ecdsa|ed25519)|\.?\w+_history$|\.?mozilla$|firefox$|google-chrome$|chromium$|brave-browser$|\.pki$)|",
    r"\.(?:pem|key|p12|pfx|kdbx|sqlite3?|db|der|crt|sock)$"
)).expect("valid reserved path expression")
});

static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
    r"(?i)-----BEGIN [^\n]*PRIVATE KEY|sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[a-z0-9]{12,}|github_pat_[a-z0-9_]{12,}|",
    r"(?:AKIA|ASIA)[A-Z0-9]{16}|xox[baprs]-[a-z0-9-]{10,}|AIza[a-z0-9_-]{30,}|",
    r"[a-z][a-z0-9+.-]*://[^\s/@]+:[^\s/@]+@|\bbearer\s+[a-z0-9._/+=-]{6,}|",
    r#"(?:authorization|api[_-]?key|password|passwd|passphrase|(?:access|refresh|auth|session)[_-]?token|"#,
    r#"(?:client|api)[_-]?secret|secret|secret_access_key|token|private[_-]?key|mcpServers|cookie)["']?\s*[:=]|"#,
    r"\[credential(?:\s|\])|credential\.helper|(?:SSH_AUTH_SOCK|GPG_AGENT_INFO)\b|",
    r"--(?:api[-_]?key|password|token|secret|auth|credentials?)\b"
)).expect("valid credential guard expression")
});

pub(crate) fn safe_path(s: &str) -> Result<()> {
    require(
        s.len() <= 512
            && s.split('/').count() <= DEPTH
            && s.split('/').all(|c| {
                (1..=128).contains(&c.len())
                    && c != "."
                    && c != ".."
                    && c.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
                    && !RESERVED.is_match(c)
                    && !SECRET.is_match(c)
            }),
        "invalid, reserved or credential-related path",
    )
}

fn safe_text(s: &str) -> Result<()> {
    static HIDDEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[^\pL\pM\pN\pP\pS \n\t]").expect("valid printable text expression")
    });
    require(
        s.len() <= TEXT && !HIDDEN.is_match(s) && !SECRET.is_match(s),
        "unsafe or oversized text; contents withheld",
    )
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
    Managed,
    Seed,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::Seed => "seed",
        }
    }

    pub fn permissions(self) -> u32 {
        match self {
            Self::Managed => 0o400,
            Self::Seed => 0o600,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    #[serde(alias = "source")]
    from: String,
    #[serde(alias = "target")]
    to: String,
    mode: Mode,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Mappings {
    List(Vec<Mapping>),
    Named(BTreeMap<String, Mapping>),
}

// Keep v1 JSON strict: TOML's named tables and settings are not silently
// accepted as an alternate interpretation of the original wire format.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonManifest {
    version: u8,
    files: Vec<Mapping>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(alias = "schema")]
    version: u8,
    #[serde(default)]
    files: Option<Mappings>,
    #[serde(default)]
    settings: toml::Table,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub from: String,
    pub to: String,
    pub mode: Mode,
    pub text: String,
}

impl Entry {
    fn capture(dir: &Dir, from: String, to: String, mode: Mode) -> Result<Self> {
        safe_path(&from)?;
        safe_path(&to)?;
        let bytes = dir.required(&from, TEXT)?;
        Self::from_bytes(bytes, from, to, mode)
    }

    fn from_bytes(bytes: Vec<u8>, from: String, to: String, mode: Mode) -> Result<Self> {
        let text =
            String::from_utf8(bytes).map_err(|_| Error::Invalid("expected UTF-8 profile text"))?;
        safe_text(&text)?;
        Ok(Self {
            from,
            to,
            mode,
            text,
        })
    }

    fn show(&self, out: &mut dyn Write, sign: &str) -> Result<()> {
        writeln!(
            out,
            "{sign} {} <- {} ({})",
            self.to,
            self.from,
            self.mode.label()
        )?;
        for line in self.text.lines() {
            writeln!(out, "{sign} | {line}")?;
        }
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            writeln!(out, "  \\ no final newline")?;
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bundle {
    pub version: u8,
    pub files: Vec<Entry>,
    #[serde(default, skip_serializing_if = "toml::Table::is_empty")]
    pub settings: toml::Table,
}

pub(crate) fn validate_targets<'a>(files: impl Iterator<Item = &'a Entry>) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut total = 0;
    for entry in files {
        total += entry.text.len();
        require(
            total <= TOTAL && seen.len() < COUNT,
            "too many files or too much profile text",
        )?;
        require(seen.insert(entry.to.as_str()), "duplicate profile target")?;
    }
    for path in &seen {
        for (i, _) in path.match_indices('/') {
            require(
                !seen.contains(&path[..i]),
                "profile target overlaps another file",
            )?;
        }
    }
    Ok(())
}

/// Names are local route aliases, not URLs or account slots. A name
/// cannot stand for two distinct operations in the same run.
pub fn valid_requirements(routes: &[String]) -> bool {
    let mut seen = BTreeSet::new();
    routes.len() <= 32
        && routes.iter().all(|spec| {
            spec.split_once(':').is_some_and(|(name, operation)| {
                (1..=64).contains(&name.len())
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                    && matches!(
                        operation,
                        "model.chat" | "git.fetch" | "git.push" | "package.download"
                    )
                    && seen.insert(name)
            })
        })
}

fn settings_valid(settings: &toml::Table) -> Result<()> {
    for (section, value) in settings {
        let table = value
            .as_table()
            .ok_or(Error::Invalid("expected settings table"))?;
        require(!table.is_empty(), "empty settings section")?;
        for (key, value) in table {
            let text = value.as_str().unwrap_or_default();
            let ok = match (section.as_str(), key.as_str()) {
                ("network", "mode") => matches!(text, "off" | "restricted" | "balanced"),
                ("network", "required") => value
                    .clone()
                    .try_into::<Vec<String>>()
                    .is_ok_and(|v| valid_requirements(&v)),
                ("updates", "approval") => matches!(text, "individual" | "followers"),
                ("entry", "kind") => matches!(text, "shell" | "omp" | "pi" | "exec" | "none"),
                ("entry", "cwd") => text
                    .strip_prefix("project:/")
                    .is_some_and(|path| path.is_empty() || safe_path(path).is_ok()),
                ("entry", "argv") => value.as_array().is_some_and(|argv| {
                    argv.len() <= 128
                        && argv.iter().all(|s| {
                            s.as_str().is_some_and(|s| {
                                s.len() <= 4096 && !s.contains(['\n', '\t']) && safe_text(s).is_ok()
                            })
                        })
                }),
                ("checkpoints", "compression") => matches!(text, "auto" | "off"),
                ("checkpoints", "deduplication") => matches!(text, "chunked" | "file"),
                ("checkpoints", "frequency") => {
                    matches!(text, "minimal" | "manual" | "balanced" | "frequent")
                }
                (
                    "checkpoints",
                    "on_open"
                    | "on_stop"
                    | "on_handoff"
                    | "allow_pinning"
                    | "include_session"
                    | "include_attachments"
                    | "include_private_notes"
                    | "encrypt_session",
                ) => value.is_bool(),
                ("lifecycle", "idle_shutdown_minutes") | ("checkpoints", "interval_minutes") => {
                    value
                        .as_integer()
                        .is_some_and(|n| (0..=525600).contains(&n))
                }
                ("checkpoints", "before_write") => value.as_array().is_some_and(|list| {
                    list.iter().all(|event| {
                        matches!(
                            event.as_str(),
                            Some("absorb" | "apply" | "migrate" | "restore" | "peer-accept")
                        )
                    })
                }),
                ("checkpoints", "retain") => {
                    text == "all" || value.as_integer().is_some_and(|n| n > 0)
                }
                ("lifecycle", "empty_grace_seconds") => value
                    .as_integer()
                    .is_some_and(|n| (0..=31_536_000).contains(&n)),
                ("lifecycle", "empty_preset") => matches!(text, "standalone" | "gentrix"),
                ("lifecycle", "on_empty" | "on_detach") => matches!(text, "keep" | "stop"),
                _ => false,
            };
            require(ok, "unknown or unsafe reusable setting")?;
        }
        if section == "checkpoints"
            && table.get("encrypt_session").and_then(toml::Value::as_bool) == Some(false)
        {
            require(
                table.get("include_session").and_then(toml::Value::as_bool) == Some(false),
                "disabling session encryption requires include_session = false",
            )?;
        }
        if section == "entry" {
            let kind = table.get("kind").and_then(toml::Value::as_str);
            let argv = table.get("argv").and_then(toml::Value::as_array);
            let empty = argv.is_none_or(Vec::is_empty);
            let first = argv.and_then(|a| a.first()).and_then(toml::Value::as_str);
            let valid = match kind {
                Some("omp" | "pi") => empty || first == kind,
                Some("shell") if empty => true,
                Some("exec" | "shell") => first.is_some_and(|s| !s.is_empty()),
                Some("none") => empty,
                _ => false,
            };
            require(valid, "incomplete or inconsistent profile entry")?;
        }
    }
    Ok(())
}

impl Bundle {
    pub fn empty() -> Self {
        Self {
            version: 1,
            files: Vec::new(),
            settings: toml::Table::new(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        require(
            self.version == 1 && self.files.windows(2).all(|w| w[0].to < w[1].to),
            "unsupported profile or unsorted mappings",
        )?;
        validate_targets(self.files.iter())?;
        for e in &self.files {
            safe_path(&e.from)?;
            safe_path(&e.to)?;
            safe_text(&e.text)?;
        }
        settings_valid(&self.settings)
    }

    pub fn bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let raw = canonical(self)?;
        require(raw.len() <= BUNDLE, "oversized encoded profile")?;
        Ok(raw)
    }

    pub fn id(&self) -> Result<String> {
        Ok(digest(&self.bytes()?))
    }

    pub fn capture(root: &Path, path: &Path) -> Result<Self> {
        let (dir, leaf) = source(root, path)?;
        let bytes = dir.required(leaf, 64 << 10)?;
        let invalid = || Error::Invalid("invalid profile manifest; contents withheld");
        let manifest: Manifest = if leaf.ends_with(".json") {
            let json: JsonManifest = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            Manifest {
                version: json.version,
                files: Some(Mappings::List(json.files)),
                settings: toml::Table::new(),
            }
        } else {
            toml::from_str(std::str::from_utf8(&bytes).map_err(|_| invalid())?)
                .map_err(|_| invalid())?
        };
        require(manifest.version == 1, "expected profile schema 1")?;
        let mappings = match manifest.files {
            Some(Mappings::List(list)) => list,
            Some(Mappings::Named(map)) => map.into_values().collect(),
            None if !manifest.settings.is_empty() => Vec::new(),
            None => return Err(invalid()),
        };
        require(mappings.len() <= COUNT, "too many file mappings")?;
        let mut files = Vec::with_capacity(mappings.len());
        let mut total = 0;
        for mapping in mappings {
            let to = mapping
                .to
                .strip_prefix("home:/")
                .map(str::to_owned)
                .unwrap_or(mapping.to);
            let entry = Entry::capture(&dir, mapping.from, to, mapping.mode)?;
            total += entry.text.len();
            require(total <= TOTAL, "too much profile text")?;
            files.push(entry);
        }
        files.sort_unstable_by(|a, b| a.to.cmp(&b.to));
        Ok(Self {
            version: 1,
            files,
            settings: manifest.settings,
        })
    }

    pub fn update_file(&self, root: &Path, path: &Path, to: String, mode: Mode) -> Result<Self> {
        let (dir, leaf) = source(root, path)?;
        let entry = Entry::capture(&dir, leaf.to_owned(), to, mode)?;
        let mut next = self.clone();
        match next.files.binary_search_by(|e| e.to.cmp(&entry.to)) {
            Ok(i) => next.files[i] = entry,
            Err(i) => next.files.insert(i, entry),
        }
        Ok(next)
    }

    pub fn expanded(&self, old: &Self) -> bool {
        self.settings != old.settings
            || self.files.iter().any(|e| {
                !old.files
                    .iter()
                    .any(|a| a.to == e.to && a.from == e.from && a.mode == e.mode)
            })
    }

    pub fn review(&self, old: &Self, out: &mut dyn Write) -> Result<()> {
        writeln!(
            out,
            "Review every change. Skills and startup files can run code in the workspace."
        )?;
        if self.expanded(old) {
            writeln!(out, "Mapping or settings changes require --approve-scope.")?;
        }
        if self.settings != old.settings {
            for (prefix, table) in [("-", &old.settings), ("+", &self.settings)] {
                for line in toml::to_string(table)?.lines() {
                    writeln!(out, "{prefix} settings | {line}")?;
                }
            }
        }
        for (sign, before, after) in [("-", old, self), ("+", self, old)] {
            for entry in &before.files {
                if !after.files.contains(entry) {
                    entry.show(out, sign)?;
                }
            }
        }
        Ok(())
    }
}

fn check_source(abs: &Path) -> Result<()> {
    for component in abs {
        let part = component
            .to_str()
            .ok_or(Error::Invalid("invalid source path"))?;
        require(
            !RESERVED.is_match(part) && !SECRET.is_match(part),
            "unsafe source path",
        )?;
    }
    Ok(())
}

fn source<'a>(root: &Path, path: &'a Path) -> Result<(Dir, &'a str)> {
    check_source(&std::path::absolute(path)?)?;
    let (dir, leaf) = files::external(root, path)?;
    safe_path(leaf)?;
    Ok((dir, leaf))
}

// Go v1 encodes these three ASCII characters with its HTML-safe JSON escapes.
// Match that byte representation to preserve existing hashes and signatures.
pub(crate) fn canonical<T>(value: &T) -> Result<Vec<u8>>
where
    T: Serialize,
{
    let mut json = serde_json::to_string(value)?;
    for (c, replacement) in [('<', "\\u003c"), ('>', "\\u003e"), ('&', "\\u0026")] {
        if json.contains(c) {
            json = json.replace(c, replacement);
        }
    }
    Ok(json.into_bytes())
}
