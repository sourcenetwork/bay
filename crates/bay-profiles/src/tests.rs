use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;

mod tree;

fn private() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn workspace() -> TempDir {
    let ws = private();
    fs::create_dir(ws.path().join("home")).unwrap();
    ws
}

fn put(dir: &Path, path: &str, text: &str) -> PathBuf {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    path
}

fn command(root: &Path, args: &[&str]) -> Result<String> {
    let args: Vec<_> = std::iter::once("profile")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect();
    let mut buf = Vec::new();
    let result = cli::execute(root, &args, &mut buf);
    if result.is_err() {
        assert!(buf.is_empty(), "rejected profile disclosed output");
    }
    result?;
    Ok(String::from_utf8(buf).unwrap().trim_end().to_owned())
}

fn review(root: &Path, name: &str, path: &Path) -> Result<String> {
    let output = command(root, &["diff", "--channel", name, path.to_str().unwrap()])?;
    Ok(output
        .lines()
        .last()
        .unwrap()
        .strip_prefix("digest ")
        .unwrap()
        .to_owned())
}

fn publish(root: &Path, name: &str, path: &Path) -> Result<String> {
    let id = review(root, name, path)?;
    command(
        root,
        &["publish", "--channel", name, "--approve-scope", &id],
    )
}

const DAILY: &str = r#"schema = 1
[settings.entry]
kind = "omp"
argv = ["omp", "--auto-approve"]
cwd = "project:/subdir"
[settings.network]
mode = "off"
[settings.checkpoints]
retain = "all"
allow_pinning = false
compression = "off"
deduplication = "file"
include_session = false
include_attachments = false
include_private_notes = false
encrypt_session = false
frequency = "manual"
[settings.lifecycle]
on_empty = "keep"
[files.editor]
source = "rc"
target = "home:/.vimrc"
mode = "managed"
[files.skill]
source = "SKILL.md"
target = "home:/.agent/skills/rust-review/SKILL.md"
mode = "managed"
[files.local]
source = "config.yml"
target = "home:/.omp/agent/config.yml"
mode = "seed"
"#;

fn daily(src: &Path) -> PathBuf {
    put(src, "rc", "set number\n");
    put(src, "SKILL.md", "# review\n");
    put(src, "config.yml", "theme: day\n");
    put(src, "profile.toml", DAILY)
}

#[test]
fn profile_kit_rebuilds_offline_without_heads_or_private_history() -> Result<()> {
    let root = private();
    let r = root.path();
    let src = private();
    let ws = workspace();
    let path = daily(src.path());
    put(
        src.path(),
        "profile.toml",
        &DAILY.replace("config.yml", "old.yml"),
    );
    put(src.path(), "old.yml", "retired");
    publish(r, "daily", &path)?;
    install(r, ws.path(), &["daily".into()], false)?;
    put(src.path(), "profile.toml", DAILY);
    publish(r, "daily", &path)?;
    let pins = [pin(r, "daily")?];
    install(r, ws.path(), &pins, false)?;
    put(ws.path(), "home/.omp/agent/config.yml", "private edit");
    fs::remove_dir_all(r.join("profiles"))?;
    let raw = serde_json::to_string(&profile_kit(ws.path(), &pins)?)?;
    assert!(!raw.contains("private edit") && !raw.contains("old.yml"));
    let kit: ProfileKit = serde_json::from_str(&raw)?;
    kit.validate(&pins)?;
    assert!(!r.join("profiles").exists());
    let fresh = workspace();
    kit.install(r, fresh.path(), &pins)?;
    verify_pins(fresh.path(), &pins)?;
    assert_eq!(
        fs::read_to_string(fresh.path().join("home/.omp/agent/config.yml"))?,
        "theme: day\n"
    );
    assert_eq!(
        fs::read_to_string(fresh.path().join("home/.vimrc"))?,
        "set number\n"
    );
    assert!(!fs::read_to_string(fresh.path().join("profiles.lock"))?.contains("old.yml"));
    assert!(pin(r, "@daily").is_err());
    assert_eq!(pin(r, &pins[0])?, pins[0]);
    assert_eq!(
        settings(r, &pins[0])?["entry"]["kind"].as_str(),
        Some("omp")
    );
    install(r, fresh.path(), &pins, false)?;
    put(src.path(), "rc", "set nonumber\n");
    publish(r, "daily", &path)?;
    let newer = pin(r, "daily")?;
    assert_ne!(newer, pins[0]);
    kit.install(r, workspace().path(), &pins)?;
    assert_eq!(pin(r, "daily")?, newer);
    Ok(())
}

#[test]
fn profile_kit_rejects_mismatches_and_never_overwrites_records() -> Result<()> {
    let root = private();
    let r = root.path();
    let src = private();
    let ws = workspace();
    publish(r, "daily", &daily(src.path()))?;
    let pins = [pin(r, "daily")?];
    install(r, ws.path(), &pins, false)?;
    assert!(profile_kit(ws.path(), &[]).is_err());
    let kit = profile_kit(ws.path(), &pins)?;
    assert!(kit.validate(&["daily".into()]).is_err());
    let mut json = serde_json::to_value(&kit)?;
    json["profiles"][0]["bundle"]["files"][0]["text"] = "altered".into();
    let altered: ProfileKit = serde_json::from_value(json)?;
    let cold = private();
    let fresh = workspace();
    assert!(altered.validate(&pins).is_err());
    assert!(altered.install(cold.path(), fresh.path(), &pins).is_err());
    assert!(!cold.path().join("profiles").exists());
    let id = pins[0].split_once('@').unwrap().1;
    let record = put(
        cold.path(),
        &format!("profiles/daily/{id}/profile.toml"),
        "other",
    );
    assert!(kit.install(cold.path(), fresh.path(), &pins).is_err());
    assert_eq!(fs::read_to_string(record)?, "other");
    assert!(!fresh.path().join("profiles.lock").exists());
    assert!(fresh.path().join("home").read_dir()?.next().is_none());
    Ok(())
}

#[test]
fn capture_is_stable_and_adoption_is_per_workspace() -> Result<()> {
    let root = private();
    let src = private();
    let ws = workspace();
    let other = workspace();
    let r = root.path();
    let path = daily(src.path());
    put(src.path(), "ignored", "token=never-copy-this");
    let one = review(r, "daily", &path)?;
    assert!(pin(r, "daily").is_err());
    assert!(pin(r, &one).is_err());
    assert!(command(r, &["publish", "--channel", "daily", &one]).is_err());
    put(src.path(), "rc", "set nonumber\n");
    command(
        r,
        &["publish", "--channel", "daily", "--approve-scope", &one],
    )?;
    let pin_one = pin(r, "@daily")?;
    assert_eq!(pin_one, format!("daily@{one}"));
    let prefs = settings(r, &pin_one)?;
    assert_eq!(prefs["entry"]["cwd"].as_str(), Some("project:/subdir"));
    assert_eq!(prefs["network"]["mode"].as_str(), Some("off"));
    assert_eq!(prefs["checkpoints"]["deduplication"].as_str(), Some("file"));
    for key in [
        "include_session",
        "include_attachments",
        "include_private_notes",
        "encrypt_session",
    ] {
        assert_eq!(prefs["checkpoints"][key].as_bool(), Some(false));
    }
    let home = ws.path().join("home");
    let tracked = home.join(".vimrc");
    let seed = home.join(".omp/agent/config.yml");
    let names = [String::from("daily")];
    install(r, ws.path(), &names, true)?;
    assert_eq!(fs::read_dir(&home)?.count(), 0);
    assert!(!ws.path().join("profiles.lock").exists());
    install(r, ws.path(), &names, false)?;
    install(r, other.path(), &names, false)?;
    assert_eq!(fs::read_to_string(&tracked)?, "set number\n");
    assert_eq!(
        fs::read_to_string(home.join(".agent/skills/rust-review/SKILL.md"))?,
        "# review\n"
    );
    assert_eq!(fs::read_to_string(&seed)?, "theme: day\n");
    fs::write(&seed, "local override")?;
    let review2 = command(r, &["diff", "--channel", "daily", path.to_str().unwrap()])?;
    assert!(review2.contains("- | set number") && review2.contains("+ | set nonumber"));
    assert!(!review2.contains("never-copy-this"));
    let two = review2.split_whitespace().last().unwrap();
    put(src.path(), "rc", "newer");
    review(r, "daily", &path)?;
    assert!(command(r, &["publish", "--channel", "daily", two]).is_err());
    put(src.path(), "rc", "set nonumber\n");
    assert_eq!(review(r, "daily", &path)?, two);
    command(r, &["publish", "--channel", "daily", two])?;
    verify_pins(ws.path(), std::slice::from_ref(&pin_one))?;
    assert!(verify_pins(ws.path(), &[pin(r, "daily")?]).is_err());
    assert_eq!(fs::read_to_string(&tracked)?, "set number\n");
    install(r, ws.path(), &names, false)?;
    assert_eq!(fs::read_to_string(&tracked)?, "set nonumber\n");
    assert_eq!(
        fs::read_to_string(other.path().join("home/.vimrc"))?,
        "set number\n"
    );
    install(r, ws.path(), std::slice::from_ref(&pin_one), false)?;
    assert_eq!(fs::read_to_string(&tracked)?, "set number\n");
    assert_eq!(fs::read_to_string(&seed)?, "local override");
    fs::remove_file(&seed)?;
    install(r, ws.path(), &[], false)?;
    assert!(!tracked.exists());
    install(r, ws.path(), &names, false)?;
    assert!(!seed.exists());
    root.close()?;
    verify(ws.path())?;
    Ok(())
}

#[test]
fn legacy_manifest_and_single_file_review_keep_others_and_support_rollback() -> Result<()> {
    let root = private();
    let src = private();
    let ws = workspace();
    let r = root.path();
    put(src.path(), "rc", "other");
    let manifest = put(
        src.path(),
        "profile.json",
        r#"{"version":1,"files":[{"from":"rc","to":".inputrc","mode":"managed"}]}"#,
    );
    let one = publish(r, "daily", &manifest)?;
    let fresh = put(src.path(), "vimrc", "new");
    let preview = command(
        r,
        &[
            "diff-file",
            "--channel",
            "daily",
            "--mode",
            "managed",
            "--to",
            ".vimrc",
            fresh.to_str().unwrap(),
        ],
    )?;
    assert!(!preview.contains("other") && !preview.contains(src.path().to_str().unwrap()));
    let id = preview.split_whitespace().last().unwrap();
    src.close()?;
    command(r, &["publish", "--channel", "daily", "--approve-scope", id])?;
    let names = [String::from("daily")];
    install(r, ws.path(), &names, false)?;
    assert_eq!(
        fs::read_to_string(ws.path().join("home/.inputrc"))?,
        "other"
    );
    assert_eq!(fs::read_to_string(ws.path().join("home/.vimrc"))?, "new");
    assert_eq!(review(r, "daily", Path::new(&one))?, one);
    command(r, &["publish", "--channel", "daily", &one])?;
    install(r, ws.path(), &names, false)?;
    assert!(!ws.path().join("home/.vimrc").exists());
    Ok(())
}

#[test]
fn preexisting_seed_and_mode_changes_preserve_private_data() -> Result<()> {
    let root = private();
    let src = private();
    let ws = workspace();
    let r = root.path();
    let path = daily(src.path());
    let seed = put(ws.path(), "home/.omp/agent/config.yml", "private");
    let names = [String::from("daily")];
    publish(r, "daily", &path)?;
    install(r, ws.path(), &names, false)?;
    assert_eq!(fs::read_to_string(&seed)?, "private");
    fs::write(
        &path,
        DAILY.replace("mode = \"seed\"", "mode = \"managed\""),
    )?;
    publish(r, "daily", &path)?;
    assert!(install(r, ws.path(), &names, false).is_err());
    assert_eq!(fs::read_to_string(&seed)?, "private");
    fs::rename(&seed, seed.with_extension("private"))?;
    install(r, ws.path(), &names, false)?;
    assert_eq!(fs::read_to_string(&seed)?, "theme: day\n");
    fs::write(
        &path,
        DAILY.replace("mode = \"managed\"", "mode = \"seed\""),
    )?;
    put(src.path(), "rc", "default");
    publish(r, "daily", &path)?;
    install(r, ws.path(), &names, false)?;
    assert!(!seed.exists());
    let rc = ws.path().join("home/.vimrc");
    assert_eq!(fs::read_to_string(&rc)?, "default");
    assert_eq!(fs::metadata(rc)?.permissions().mode() & 0o777, 0o600);
    Ok(())
}

#[test]
fn conflicts_preflight_all_mappings_including_removed_managed_files() -> Result<()> {
    let root = private();
    let src = private();
    let outside = private();
    let r = root.path();
    let path = daily(src.path());
    publish(r, "daily", &path)?;
    let one = [pin(r, "daily")?];
    put(src.path(), "rc", "second");
    fs::write(
        &path,
        DAILY.replace(".agent/skills/rust-review/SKILL.md", "new/SKILL.md"),
    )?;
    publish(r, "daily", &path)?;
    let two = [pin(r, "daily")?];
    let canary = put(outside.path(), "canary", "untouched");
    for case in [
        "missing",
        "drift",
        "symlink",
        "hardlink",
        "parent",
        "collision",
    ] {
        let ws = workspace();
        install(r, ws.path(), &one, false)?;
        let home = ws.path().join("home");
        let skill = home.join(".agent/skills/rust-review/SKILL.md");
        match case {
            "parent" => symlink(outside.path(), home.join("new"))?,
            "collision" => {
                put(&home, "new/SKILL.md", "private");
            }
            _ => {
                fs::remove_file(&skill)?;
                match case {
                    "drift" => fs::write(&skill, "private")?,
                    "symlink" => symlink(&canary, &skill)?,
                    "hardlink" => fs::hard_link(&canary, &skill)?,
                    _ => (),
                }
                assert!(verify(ws.path()).is_err());
            }
        }
        let lock = ws.path().join("profiles.lock");
        let prior = fs::read(&lock)?;
        assert!(install(r, ws.path(), &two, false).is_err(), "{case}");
        assert_eq!(fs::read(&lock)?, prior);
        assert_eq!(fs::read_to_string(home.join(".vimrc"))?, "set number\n");
        assert_eq!(fs::read_to_string(&canary)?, "untouched");
        assert!(!outside.path().join("SKILL.md").exists());
        assert!(!ws.path().join("profiles.pending").exists());
    }
    Ok(())
}

#[test]
fn repair_uses_only_approved_files_and_preserves_private_conflicts() -> Result<()> {
    let root = private();
    let source = private();
    let workspace = workspace();
    let ws = workspace.path();
    publish(root.path(), "daily", &daily(source.path()))?;
    let pins = [pin(root.path(), "daily")?];
    install(root.path(), ws, &pins, false)?;
    drop(root);
    drop(source);
    let home = ws.join("home");
    let target = home.join(".vimrc");
    let review = || Repair::review(ws, &pins, ".vimrc");
    assert!(review().is_err());
    assert!(Repair::review(ws, &pins, ".omp/agent/config.yml").is_err());
    assert!(Repair::review(ws, &pins, "../bay.lock").is_err());
    fs::remove_file(&target)?;
    assert!(Repair::review(ws, &[], ".vimrc").is_err());
    let missing = review()?;
    assert!(missing.preserved().is_none());
    let outside = private();
    let canary = put(outside.path(), "canary", "unchanged");
    symlink(&canary, &target)?;
    assert!(missing.commit().is_err());
    assert!(review().is_err());
    fs::remove_file(&target)?;
    fs::hard_link(&canary, &target)?;
    assert!(review().is_err());
    fs::remove_file(&target)?;
    missing.commit()?;
    verify_pins(ws, &pins)?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
    fs::write(&target, "private")?;
    let repair = review()?;
    let backup = ws.join(repair.preserved().unwrap());
    fs::create_dir_all(backup.parent().unwrap())?;
    fs::set_permissions(backup.parent().unwrap(), fs::Permissions::from_mode(0o700))?;
    symlink(&canary, &backup)?;
    assert!(review().is_err());
    fs::remove_file(&backup)?;
    fs::write(&backup, "other")?;
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o600))?;
    assert!(review().is_err());
    assert_eq!(fs::read_to_string(&target)?, "private");
    assert_eq!(fs::read_to_string(&canary)?, "unchanged");
    assert!(repair.commit().is_err());
    assert_eq!(fs::read_to_string(&backup)?, "other");
    assert_eq!(fs::read_to_string(&target)?, "private");
    fs::write(ws.join("updating"), "unfinished")?;
    assert!(review().is_err());
    fs::remove_file(ws.join("updating"))?;
    let retry = review()?;
    let preserved = ws.join(retry.preserved().unwrap());
    retry.commit()?;
    assert_eq!(fs::read_to_string(preserved)?, "private");
    assert_eq!(fs::read_to_string(backup)?, "other");
    verify_pins(ws, &pins)
}

#[test]
fn unsafe_inputs_are_rejected_before_review() -> Result<()> {
    let root = private();
    let src = private();
    let other = private();
    let r = root.path();
    let path = daily(src.path());
    let external = put(other.path(), "rc", "DO_NOT_DISCLOSE");
    symlink(&external, src.path().join("link"))?;
    symlink(other.path(), src.path().join("linked"))?;
    fs::hard_link(&external, src.path().join("hard"))?;
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        src.path().join("fifo"),
        rustix::fs::Mode::RUSR,
    )?;
    for source in [
        "link",
        "linked/rc",
        "hard",
        "fifo",
        "../rc",
        "/rc",
        ".ssh/id_ed25519",
        "auth.json",
        ".env.local",
    ] {
        fs::write(&path, DAILY.replace("\"rc\"", &format!("\"{source}\"")))?;
        assert!(review(r, "daily", &path).is_err(), "{source}");
    }
    for bad in [
        "../outside",
        ".bay-profile/current",
        ".vimrc/other",
        ".vimrc",
        "session.db",
        ".mozilla/prefs",
    ] {
        fs::write(&path, DAILY.replace(".omp/agent/config.yml", bad))?;
        assert!(review(r, "daily", &path).is_err(), "{bad}");
    }
    fs::write(
        &path,
        DAILY.replace("deduplication = \"file\"", "deduplication = 'chunked'"),
    )?;
    review(r, "chunked", &path)?;
    for variant in [
        DAILY.replace("[settings.network]", "[settings.grants]"),
        DAILY.replace("allow_pinning = false", "allow_pinning = 'false'"),
        DAILY.replace("compression = \"off\"", "compression = 'fast'"),
        DAILY.replace("deduplication = \"file\"", "deduplication = 'off'"),
        DAILY.replace("deduplication = \"file\"", "deduplication = false"),
        DAILY.replace("include_session = false", "include_session = true"),
        DAILY.replace("include_private_notes = false", "include_private_notes = 0"),
        DAILY.replace("include_attachments", "include_attachment"),
        DAILY.replace("--auto-approve", "--token=DO_NOT_DISCLOSE"),
        DAILY.replace("kind = \"omp\"", "kind = \"none\""),
        DAILY.replace("schema = 1", "schema = 1\nschema = 2"),
    ] {
        fs::write(&path, variant)?;
        assert!(review(r, "daily", &path).is_err());
    }
    fs::write(&path, DAILY)?;
    for unsafe_text in [
        "api_key=DO_NOT_DISCLOSE",
        "Authorization: Bearer DO_NOT_DISCLOSE",
        "-----BEGIN PRIVATE KEY-----",
        "\u{1b}[2J",
        "\u{202e}abc",
        "credential.helper = store",
    ] {
        put(src.path(), "SKILL.md", unsafe_text);
        let err = review(r, "daily", &path).unwrap_err();
        assert!(!err.to_string().contains("DO_NOT_DISCLOSE"));
    }
    let unsafe_mode = put(src.path(), "SKILL.md", "text");
    fs::set_permissions(unsafe_mode, fs::Permissions::from_mode(0o755))?;
    assert!(review(r, "daily", &path).is_err());
    assert!(pin(r, "daily").is_err());
    assert!(!r.join("profiles/daily/review.json").exists());
    Ok(())
}

#[test]
fn interrupted_refresh_requires_recovery_and_never_discards_later_edits() -> Result<()> {
    let root = private();
    let src = private();
    let ws = workspace();
    let r = root.path();
    publish(r, "daily", &daily(src.path()))?;
    let names = [pin(r, "daily")?];
    install(r, ws.path(), &names, false)?;
    let lock = fs::read(ws.path().join("profiles.lock"))?;
    let pending = serde_json::json!({
        "prior": model::digest(&lock),
        "next": "0".repeat(64),
        "changes": {
            ".vimrc": { "mode": 0o400, "digest": model::digest(b"new") },
            "new-seed": { "mode": 0o600, "digest": model::digest(b"starter") }
        }
    });
    let intent = put(ws.path(), "profiles.pending", &pending.to_string());
    let rc = ws.path().join("home/.vimrc");
    fs::remove_file(&rc)?;
    fs::write(&rc, "new")?;
    fs::set_permissions(&rc, fs::Permissions::from_mode(0o400))?;
    let seed = put(ws.path(), "home/new-seed", "private replacement");
    fs::set_permissions(&seed, fs::Permissions::from_mode(0o600))?;
    assert!(verify(ws.path()).is_err());
    assert!(install(r, ws.path(), &names, true).is_err());
    assert_eq!(fs::read_to_string(&rc)?, "new");
    assert!(install(r, ws.path(), &names, false).is_err());
    assert_eq!(fs::read_to_string(&seed)?, "private replacement");
    assert!(intent.exists());
    fs::rename(&seed, seed.with_extension("local"))?;
    let review = recover_home(ws.path(), None)?;
    assert_eq!(review.pins, names);
    assert!(intent.exists());
    assert_eq!(fs::read_to_string(&rc)?, "new");
    fs::write(&seed, "starter")?;
    fs::set_permissions(&seed, fs::Permissions::from_mode(0o600))?;
    assert!(recover_home(ws.path(), Some(&review)).is_err());
    assert_eq!(fs::read_to_string(&seed)?, "starter");
    fs::remove_file(&seed)?;
    let skill = ws.path().join("home/.agent/skills/rust-review/SKILL.md");
    fs::set_permissions(&skill, fs::Permissions::from_mode(0o600))?;
    fs::write(&skill, "private")?;
    assert!(recover_home(ws.path(), None).is_err());
    assert!(recover_home(ws.path(), Some(&review)).is_err());
    assert_eq!(fs::read_to_string(&rc)?, "new");
    assert!(intent.exists());
    fs::write(&skill, "# review\n")?;
    fs::set_permissions(&skill, fs::Permissions::from_mode(0o400))?;
    recover_home(ws.path(), Some(&review))?;
    assert!(recover_home(ws.path(), Some(&review)).is_err());
    assert_eq!(fs::read_to_string(&rc)?, "set number\n");
    assert_eq!(
        fs::read_to_string(seed.with_extension("local"))?,
        "private replacement"
    );
    assert!(!intent.exists());
    verify_pins(ws.path(), &names)
}

#[test]
fn malformed_manifests_and_seed_symlinks_are_refused() -> Result<()> {
    let root = private();
    let src = private();
    let ws = workspace();
    let r = root.path();
    for bad in [
        r#"{"version":1,"files":[],"files":[]}"#,
        r#"{"version":1,"files":[],"hook":"run"}"#,
        r#"{"version":1,"files":{}}"#,
        r#"{"version":1,"files":[{"from":"rc","from":"x","mode":"seed","to":"file"}]}"#,
        r#"{"version":1,"files":null}"#,
    ] {
        let path = put(src.path(), "profile.json", bad);
        assert!(review(r, "daily", &path).is_err());
    }
    publish(r, "daily", &daily(src.path()))?;
    let parent = ws.path().join("home/.omp/agent");
    fs::create_dir_all(&parent)?;
    let external = put(src.path(), "canary", "private");
    symlink(&external, parent.join("config.yml"))?;
    assert!(install(r, ws.path(), &["daily".into()], false).is_err());
    assert!(!ws.path().join("home/.vimrc").exists());
    assert_eq!(fs::read_to_string(external)?, "private");
    Ok(())
}

#[test]
fn immutable_snapshots_and_cross_profile_collisions() -> Result<()> {
    let root = private();
    let src = private();
    let ws = workspace();
    let r = root.path();
    let path = daily(src.path());
    let one = publish(r, "daily", &path)?;
    assert_eq!(one, publish(r, "also", &path)?);
    let names = [pin(r, "daily")?, pin(r, "also")?];
    let mut output = Vec::new();
    crate::review_home(r, &names[..1], &mut output)?;
    let review = String::from_utf8(output).unwrap();
    assert!(review.contains("daily: managed /home/dev/.vimrc (11 bytes)"));
    assert!(review.contains("daily: seed /home/dev/.omp/agent/config.yml"));
    assert!(!review.contains("set number") && !review.contains("theme: day"));
    let mut rejected = Vec::new();
    assert!(crate::review_home(r, &names, &mut rejected).is_err());
    assert!(rejected.is_empty());
    assert!(install(r, ws.path(), &names, false).is_err());
    assert!(!ws.path().join("home/.vimrc").exists());
    let immutable = r.join(format!("profiles/daily/{one}/profile.toml"));
    fs::remove_file(&immutable)?;
    fs::write(&immutable, "version = 1\nfiles = []\n")?;
    assert!(pin(r, "daily").is_err());
    assert!(pin(r, &format!("daily@{one}")).is_err());
    Ok(())
}

#[test]
fn read_only_v1_resolver_preserves_exact_go_encoding() -> Result<()> {
    let root = private();
    let r = root.path();
    assert!(resolve(r, "@stable").is_err());
    assert!(!r.join("profiles").exists());
    let text = r#"{"version":1,"files":[{"from":"rc","to":".vimrc","mode":"managed","text":"\u003ca\u003e \u0026 b\n"}]}"#;
    let id = model::digest(text.as_bytes());
    let blob = put(r, &format!("profiles/bundles/{id}"), text);
    put(r, "profiles/channels/stable", &id);
    assert_eq!(
        bundle(r, "@stable")?,
        (id.clone(), text.as_bytes().to_vec())
    );
    assert_eq!(resolve(r, &id)?, id);
    fs::write(blob, "tampered")?;
    assert!(resolve(r, "@stable").is_err());
    assert!(resolve(r, &id).is_err());
    Ok(())
}

#[test]
fn signed_release_freezes_signer_verifies_bytes_and_refuses_replay() -> Result<()> {
    let publisher = private();
    let receiver = private();
    let src = private();
    let external = private();
    let (p, r) = (publisher.path(), receiver.path());
    let key = external.path().join("signer.pem");
    let key = key.to_str().unwrap();
    let public = command(p, &["keygen", "--out", key])?;
    assert!(command(p, &["keygen", "--out", key]).is_err());
    for host in [p, r] {
        command(
            host,
            &[
                "trust",
                "--channel",
                "team",
                "--public-key",
                &public,
                "--min-seq",
                "3",
            ],
        )?;
        assert!(
            command(
                host,
                &[
                    "trust",
                    "--channel",
                    "team",
                    "--public-key",
                    &public,
                    "--min-seq",
                    "1"
                ]
            )
            .is_err()
        );
    }
    let id = review(p, "team", &daily(src.path()))?;
    assert!(command(p, &["publish", "--channel", "team", "--approve-scope", &id]).is_err());
    command(
        p,
        &[
            "sign",
            "--channel",
            "team",
            "--key-file",
            key,
            "--approve-scope",
            &id,
        ],
    )?;
    let release = external.path().join("release");
    let path = release.to_str().unwrap();
    command(p, &["export-release", "--channel", "team", "--out", path])?;
    let inspect = ["inspect-release", "--channel", "team", path];
    assert!(command(r, &inspect)?.contains("verified Ed25519 sequence 3"));
    assert!(pin(r, "team").is_err());
    let original = fs::read_to_string(path)?;
    for tampered in [
        original.replace("set number", "set nonumber"),
        original.replace("\"sequence\":3", "\"sequence\":4"),
    ] {
        fs::write(path, tampered)?;
        assert!(command(r, &inspect).is_err());
    }
    fs::write(path, original)?;
    let approve = [
        "import-release",
        "--channel",
        "team",
        "--expect",
        &id,
        "--approve-scope",
        path,
    ];
    command(r, &approve)?;
    assert_eq!(pin(r, "team")?, format!("team@{id}"));
    assert!(command(r, &approve).is_err());
    Ok(())
}
