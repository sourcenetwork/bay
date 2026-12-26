//! Local membership only. A selection is never authority to start or move a writer.
mod backup;
mod check;
mod inventory;
mod receipt;
mod recovery;
mod registry;
mod writers;
pub(crate) use writers::WriterRoot;

use crate::{Error, Result, actions, config, store, workspace};
use clap::Parser;
use inventory::Inventory;
use registry::{Group, Registry};
use serde::Serialize;
use std::{collections::BTreeSet, path::Path};
use uuid::Uuid;

#[derive(Parser)]
#[command(name = "bay group", no_binary_name = true)]
enum Command {
    Create(Change),
    /// Inspect each stopped Draft without booting providers or repairing data.
    Check {
        group: String,
    },
    Backup(backup::Backup),
    /// Rebuild independent offline Drafts in a fresh registry.
    Fork(recovery::Options),
    /// Match a published fork against its reviewed plan and backup digest.
    Receipt {
        #[arg(long)]
        plan_id: String,
        #[arg(long)]
        sha256: String,
    },
    Update(Change),
    /// Forget only the selection, even if a member is unavailable.
    Remove {
        group: String,
        #[arg(
            short = 'n',
            long,
            conflicts_with = "confirm",
            required_unless_present = "confirm"
        )]
        dry_run: bool,
        #[arg(long)]
        confirm: Option<String>,
    },
    Show {
        group: String,
    },
    Writers {
        group: String,
    },
    /// List only matching selections, even for a quarantined or missing UUID.
    Memberships {
        workspace: Uuid,
    },
    List,
}

#[derive(clap::Args)]
struct Change {
    group: String,
    /// The complete replacement selection, by workspace name or UUID.
    #[arg(required = true)]
    members: Vec<String>,
    #[arg(
        short = 'n',
        long,
        conflicts_with = "confirm",
        required_unless_present = "confirm"
    )]
    dry_run: bool,
    #[arg(long)]
    confirm: Option<String>,
}

#[derive(Serialize)]
struct Review<'a> {
    plan_id: String,
    previous: Option<&'a Group>,
    proposed: &'a Inventory,
}

pub(crate) fn run(root: &Path, args: &[String]) -> Result<()> {
    let command = Command::try_parse_from(args)?;
    if let Command::Fork(opts) = command {
        return recovery::recover(root, opts);
    }
    store::private(root)?;
    let _registry = if matches!(command, Command::Memberships { .. }) {
        store::DirectoryLock::Shared.acquire(root)?
    } else {
        store::lock_directory(root)?
    };
    let mut registry = Registry::load(root)?;
    match command {
        Command::Fork(_) => unreachable!(),
        Command::Receipt { plan_id, sha256 } => {
            receipt::inspect(root, &registry, &plan_id, &sha256)
        }
        Command::Check { group } => actions::output(&check::inspect(
            root,
            &registry.groups[registry.find(&group)?],
        )?),
        Command::Backup(opts) => {
            let selected = &registry.groups[registry.find(&opts.group)?];
            backup::run(root, selected, opts)
        }
        Command::Create(change) => {
            registry.check_name(&change.group)?;
            apply(root, &mut registry, change, None)
        }
        Command::Update(change) => {
            let index = registry.find(&change.group)?;
            apply(root, &mut registry, change, Some(index))
        }
        Command::Remove { group, confirm, .. } => {
            let index = registry.find(&group)?;
            let selected = &registry.groups[index];
            let plan = config::digest(&("bay.group.remove.v1", &registry.owner, selected))?;
            let Some(approval) = confirm else {
                return actions::output(&serde_json::json!({
                    "plan_id":plan, "previous":selected, "proposed":null,
                    "effect":"Forget this selection only. All workspaces, history and backup files stay in place. Group receipt checks require the original selection."
                }));
            };
            require!(approval == plan, "group changed; review removal again");
            let removed = selected.id;
            registry.remove(root, index)?;
            actions::output(&serde_json::json!({"removed":removed}))
        }
        Command::Writers { group } => {
            let selected = &registry.groups[registry.find(&group)?];
            actions::output(&writers::inspect(root, selected)?)
        }
        Command::Show { group } => {
            let selected = &registry.groups[registry.find(&group)?];
            actions::output(&Inventory::inspect(root, selected)?)
        }
        Command::Memberships { workspace } => {
            require!(!workspace.is_nil(), "expected non-nil workspace UUID");
            actions::output(&registry.memberships(workspace))
        }
        Command::List => {
            let groups = registry
                .groups
                .iter()
                .map(|g| Inventory::inspect(root, g))
                .collect::<Result<Vec<_>>>()?;
            actions::output(&groups)
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Membership {
    pub id: Uuid,
    pub name: String,
    pub revision: u64,
}

impl Registry {
    fn memberships(self, id: Uuid) -> Vec<Membership> {
        self.groups
            .into_iter()
            .filter(|group| group.members.binary_search(&id).is_ok())
            .map(|group| Membership {
                id: group.id,
                name: group.name,
                revision: group.revision,
            })
            .collect()
    }
}

/// The caller holds the registry lock throughout review or publication.
pub(crate) fn memberships(root: &Path, id: Uuid) -> Result<Vec<Membership>> {
    Ok(Registry::load(root)?.memberships(id))
}

pub(crate) enum Observation {
    Inventory,
    Check,
    Writers,
}

pub(crate) fn observation(
    root: &Path,
    owner: &str,
    group: Uuid,
    revision: u64,
    kind: Observation,
) -> Result<Option<Vec<u8>>> {
    let _registry = store::lock(root)?;
    let registry = Registry::load(root)?;
    if owner != registry.owner {
        return Ok(None);
    }
    let Some(selected) = registry
        .groups
        .iter()
        .find(|g| g.id == group && g.revision == revision)
    else {
        return Ok(None);
    };
    let report = match kind {
        Observation::Check => serde_json::to_vec(&check::inspect(root, selected)?)?,
        Observation::Inventory => serde_json::to_vec(&Inventory::inspect(root, selected)?)?,
        Observation::Writers => serde_json::to_vec(&writers::inspect(root, selected)?)?,
    };
    Ok(Some(report))
}

fn resolve(root: &Path, queries: &[String]) -> Result<BTreeSet<Uuid>> {
    let mut selected = BTreeSet::new();
    for query in queries {
        let (_, cfg) = workspace::select(root, Some(query), false)?.ok_or_else(|| {
            Error::Refused("expected a current local workspace name or UUID".into())
        })?;
        selected.insert(cfg.id);
    }
    Ok(selected)
}

fn apply(root: &Path, registry: &mut Registry, change: Change, index: Option<usize>) -> Result<()> {
    let previous = index.map(|i| &registry.groups[i]);
    let members = resolve(root, &change.members)?;
    let mut group = Group::propose(previous, change.group, members)?;
    // Keep the selected lock generations stable through publication. Removed
    // members need no access: the prior UUID set and revision are reviewed too.
    let _guards = inventory::lock_members(root, &group.members)?;
    let mut proposed = Inventory::inspect(root, &group)?;
    let plan_id = config::digest(&(
        "bay.group.selection.v1",
        &registry.owner,
        previous,
        &proposed,
        proposed.approvals()?,
    ))?;
    let Some(approval) = change.confirm else {
        return actions::output(&Review {
            plan_id,
            previous,
            proposed: &proposed,
        });
    };
    require!(
        approval == plan_id,
        "group or selection changed; review again"
    );
    if index.is_none() {
        group.id = Uuid::new_v4();
        proposed.id = Some(group.id);
    }
    registry.publish(root, index, group)?;
    actions::output(&proposed)
}
