use super::{SystemTime, UNIX_EPOCH, review};
use crate::{Result, config, store};
use serde_json::json;
use std::path::{Path, PathBuf};

const ID: &str = "11111111-1111-4111-8111-111111111111";

fn workspace(root: &Path) -> Result<(PathBuf, serde_json::Value)> {
    store::init(root)?;
    let ws = root.join("workspaces").join(ID);
    store::dir(&ws)?;
    let input = format!(
        "id='{ID}'\nname='sample'\n[workspace]\nmode='copy'\nseed='empty'\n[network]\nmode='balanced'\n"
    );
    let cfg = config::resolve(root, &input, 1)?;
    store::put(&ws.join("bay.lock"), toml::to_string(&cfg)?.as_bytes())?;
    let row = json!({"version":2,"id":ID,"generation":1,"name":"sample","owner":cfg.owner});
    Ok((ws, row))
}

#[test]
fn expired_and_withheld_are_not_live_and_targets_stay_private() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?.join("state");
    let (ws, mut row) = workspace(&root)?;
    let later = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 7200;
    let policy = serde_json::to_vec(&json!({"version":1,"grants":[
        {"name":"chat","kind":"model","model":"hidden-model","expires":later,
         "url":"https://hidden.example/v1/chat/completions"},
        {"name":"read","kind":"git","operation":"fetch","expires":1,
         "url":"https://hidden.example/project.git"},
        {"name":"publish","kind":"git","operation":"push","expires":later,
         "url":"https://hidden.example/project.git"}
    ]}))?;
    let file = ws.join("broker.json");
    store::put(&file, &policy)?;
    let page = review(&root, &row)?;
    assert!(page.contains(&format!("chat · model.chat · withheld · expiry {later}")));
    assert!(page.contains("read · git.fetch · expired · expiry 1\n"));
    assert!(page.contains("publish · git.push · withheld"));
    assert!(page.contains("not live access"));
    for private in ["hidden-model", "hidden.example", "project.git"] {
        assert!(!page.contains(private));
    }

    let mut cfg = config::load(&root, &ws)?;
    cfg.network.mode = "restricted".into();
    cfg.generation += 1;
    store::put(&ws.join("bay.lock"), toml::to_string(&cfg)?.as_bytes())?;
    row["generation"] = cfg.generation.into();
    let restricted = review(&root, &row)?;
    assert!(restricted.contains("Restricted: reviewed credential-free endpoints only"));
    assert!(restricted.contains("git.push · withheld") && !restricted.contains("Balanced"));
    cfg.network.mode = "off".into();
    cfg.generation += 1;
    store::put(&ws.join("bay.lock"), toml::to_string(&cfg)?.as_bytes())?;
    assert!(review(&root, &row).is_err());
    row["generation"] = cfg.generation.into();
    let offline = review(&root, &row)?;
    assert!(offline.contains("Network off") && offline.contains("git.push · withheld"));
    assert!(offline.contains("git.fetch · expired"));
    assert_eq!(std::fs::read(file)?, policy);
    assert!(!ws.join("broker.lock").try_exists()?);
    Ok(())
}

#[test]
fn sealed_counts_never_turn_contention_or_damage_into_empty_custody() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?.join("state");
    let (_, mut row) = workspace(&root)?;
    let read = store::DirectoryLock::Shared.acquire(&root)?;
    assert!(super::sealed(&root, &row)?.contains("Local revisions: 0"));
    drop(read);
    let writer = store::lock(&root)?;
    let error = super::sealed(&root, &row).unwrap_err().to_string();
    assert!(error.contains("Registry busy") && !error.contains(root.to_str().unwrap()));
    drop(writer);
    row["generation"] = 2.into();
    assert!(super::sealed(&root, &row).is_err());
    row["generation"] = 1.into();
    store::put(&root.join("sealed"), b"private-input")?;
    let error = super::sealed(&root, &row).unwrap_err().to_string();
    assert!(error.contains("Cannot verify sealed") && !error.contains("private-input"));
    assert!(error.contains(&format!("bay sealed audit --inventory --id {ID}")));
    Ok(())
}

#[test]
fn audit_hides_route_details_and_distinguishes_unknown_from_unreadable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?.join("state");
    let (ws, mut row) = workspace(&root)?;
    let journal = ws.join("broker-audit.jsonl");
    assert!(super::audit(&root, &row)?.contains("No local journal"));
    assert!(!journal.exists());
    let event = json!({
        "version":1, "workspace":ID, "generation":1, "time":123, "uid":1000,
        "epoch":ID, "policy":"a".repeat(64), "consumer":"workspace", "correlation":ID,
        "decision":"use-intent", "slot":"private-route", "operation":"model.chat", "expires":456
    });
    let record = format!("{event}\n");
    store::put(&journal, record.as_bytes())?;
    let view = super::audit(&root, &row)?;
    assert!(view.contains("Unknown outcomes: 1") && view.contains("Check before retrying"));
    assert!(!view.contains("private-route") && !view.contains("model.chat"));
    assert_eq!(std::fs::read_to_string(&journal)?, record);
    let mut approval = event;
    approval["epoch"] = serde_json::Value::Null;
    approval["decision"] = "approval-intent".into();
    store::put(&journal, format!("{approval}\n").as_bytes())?;
    let pending = super::audit(&root, &row)?;
    assert!(pending.contains("Unknown outcomes: 1") && pending.contains("inspect current grants"));
    assert!(!pending.contains("private-route"));
    use std::os::unix::fs::PermissionsExt;
    let lock = ws.join("bay.lock");
    std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o400))?;
    assert!(super::audit(&root, &row).is_err());
    std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o600))?;
    store::put(&journal, b"private-malformed-input\n")?;
    let err = super::audit(&root, &row).unwrap_err().to_string();
    assert!(err.contains("Cannot verify") && !err.contains("private-malformed-input"));
    assert!(err.contains(&format!("bay policy audit --capacity --id {ID}")));
    row["generation"] = 2.into();
    assert!(
        super::audit(&root, &row)
            .unwrap_err()
            .to_string()
            .contains("refresh")
    );
    Ok(())
}

#[test]
fn unverified_policy_is_not_empty_and_parse_errors_stay_private() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?.join("state");
    let (ws, row) = workspace(&root)?;
    assert!(review(&root, &row)?.contains("No saved service routes"));
    assert!(!ws.join("broker.lock").try_exists()?);
    store::put(&ws.join("broker.json"), b"hidden-policy")?;
    let error = review(&root, &row).unwrap_err().to_string();
    assert!(error.contains("Cannot verify") && !error.contains("hidden-policy"));
    store::put(&ws.join("bay.lock"), b"hidden-input = [")?;
    let error = review(&root, &row).unwrap_err().to_string();
    assert!(error.contains("Workspace changed") && !error.contains("hidden-input"));
    Ok(())
}
