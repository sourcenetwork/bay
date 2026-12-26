#[macro_use]
mod error;
mod actions;
mod adapter;
mod brand;
mod clients;
mod config;
mod dashboard;
mod followers;
mod fork;
mod git;
mod group;
mod herdr;
mod image;
mod join;
mod kit;
mod machine;
mod migration;
mod mux;
mod opening;
mod portable;
mod qemu;
mod recipe;
mod resource_view;
mod resources;
mod runtime;
mod scope;
mod sealed;
mod store;
mod task;
mod terminal;
mod tmux;
mod tools;
mod trash;
mod trial;
mod upgrade;
mod vault;
mod wip;
mod workspace;
mod zellij;
use error::{Error, Result};
use std::{
    env,
    io::{self, IsTerminal},
    path::Path,
    process::ExitCode,
};
use uuid::Uuid;

const HELP: &str = "Bay · Rust Linux preview
  bay init | owner                       create or inspect a private registry
  bay init --encrypted                   require unlocked NAME.bay-vault registry
  bay registry storage                   inspect active storage requirement
  bay registry backfill -n               review missing workspace markers
  bay group create NAME MEMBER... -n     review a named selection of local Bays
  bay group update GROUP MEMBER... -n    review complete replacement membership
  bay group remove GROUP -n              forget only the selection; --confirm PLAN
  bay group list | show GROUP            inspect identities and dependencies
  bay group memberships UUID             list selections retaining this workspace ID
  bay group check GROUP                  verify stopped Draft files, history and image pins
  bay group writers GROUP                check overlaps with other approved host writers
  bay group backup GROUP --key KEY --out NEW_ARCHIVE -n
  bay group fork --key KEY --sha256 DIGEST --out NEW_REGISTRY ARCHIVE [--defer-images] [-n | --confirm PLAN]
  bay group receipt --plan-id PLAN --sha256 DIGEST
  bay transfer --key KEY --out NEW_ARCHIVE [--sha256 DIGEST] [--begin ID | --resume ID [--inspect | --repair | --cancel]] [--max-chunks N | --through-chunk N] [--bytes-per-second N] ARCHIVE
  bay trash put NAME | list              quarantine a stopped Bay or inspect retained data
  bay trash restore | purge UUID         preview recovery or permanent removal; --confirm PLAN
  bay enroll NAME --from DIR --quiesced [--live | --allow-exchange] [-n [--inventory] | --confirm REVIEW | --yes]
  bay enroll NAME --empty --barrier container|gvisor --oci sha256:HEX
  bay enroll NAME --empty [--bind DIR] [--barrier process] [--network off|restricted|balanced]
  bay enroll NAME --empty --pi-binary FILE --entry pi [-- pi OPTIONS]
  bay                                    open from a binding or offer creation
  bay -i | --interactive [--id ID] [--plain]  browse workspaces; --plain is read-only
  bay -i [--id ID] --herdr-socket PATH --herdr-workspace w1   opt in to Herdr actions
  bay -i [--id ID] --tmux-socket PATH --tmux-session '$0' [--mux-bin PATH]
  bay -i [--id ID] --zellij-socket PATH [--mux-bin PATH]
  bay list [--json] [--runtime] [--git]  JSON skips runtime checks unless --runtime or --git
  bay desktop snapshot [--git]           frozen read-only display for registered Rust Bays
  bay terminals | attach UUID            inspect terminals or rejoin an extra shell
  bay capacity ID                        inspect VM capacity
  bay status | plan [ID] [--json] [--git]  inspect; --git probes a Rust workspace locally
  bay status [ID] --compact [--git] [--json]  one-line indicator or limited status for host clients
  bay status [ID] --tab-label        name and mode for a new tab; never rename existing tabs
  bay resources [ID] [--storage | --traffic | --recovery] [--json]
  bay open | shell | watch [--id ID]     attach; Ctrl-] detaches
  bay open --id UUID --expect OWNER GENERATION    review a pinned host terminal launch
  bay herdr new|focus --socket PATH --workspace w1 --id UUID --expect OWNER GENERATION
  bay tmux new|focus --socket PATH --session '$0' --id UUID --expect OWNER GENERATION [--bin ABSOLUTE_TMUX]
  bay zellij new|focus --socket PATH --id UUID --expect OWNER GENERATION [--bin ABSOLUTE_ZELLIJ]
  bay start | stop | emergency-stop ID   supervise or end a run
  bay stop [ID] --checkpoint             save once before stopping, even under Manual
  bay emergency-stop --all               stop owned terminals, batches and Trials (not VMs)
  bay emergency-stop ID|--all --revoke   also withdraw saved Process routes, even if inactive
  bay exec ID -- COMMAND ...             batch command on stopped workspace
  bay adapter                            private framed host stdio (v1)
  bay adapter resources UUID             read-only metrics for one pinned workspace
  bay adapter traffic UUID               broker socket totals only, no route access
  bay adapter terminals UUID             read-only terminal counts, no attachment rights
  bay adapter trials UUID                read-only Trial inventory for one parent
  bay adapter history UUID               recent checkpoint events, no labels or contents
  bay adapter status UUID [--git]        read-only compact status; Git opt-in at launch
  bay adapter transfer --resume ID --key KEY --out DEST ARCHIVE    read-only observation pipe
  bay adapter advance --resume ID --sha256 SHA --key KEY --out DEST [--through-chunk N] [--bytes-per-second BYTES] ARCHIVE
  bay trial create | list | inspect | exec | import | promote | discard
  bay trial compare UUID --path FILE [--text]   compare base, stopped Draft and result
  bay trial cleanup [UUID {-n | --confirm PLAN}]  find or finish interrupted discards
  bay trial cleanup --staged [UUID {-n | --confirm PLAN}]  recover interrupted staging
  bay wip save [--if-changed] | status   verified local Git bundle, separate from checkpoints
  bay wip publish --account SLOT --label LABEL (-n | --confirm PLAN)   create a private WIP ref
  bay wip schedule --account SLOT --prefix daily- --interval-seconds 300 (-n | --confirm PLAN)
  bay wip tick --policy UUID | unschedule   changed trees only; no timer installed
  bay checkpoint [--save-anyway] [--label TEXT]   save a recovery point
  bay checkpoint create --scope workspace|host|paired [--quiesced] [--files-only] [--name TEXT] [-n | --confirm PLAN]
  bay checkpoint create --include-session --key KEY [--scope workspace|paired] [--quiesced] [-n | --confirm PLAN]
  bay checkpoint browse ID [--host] [--text FILE]   list saved paths or show escaped text
  bay checkpoint browse ID --conversation [--adapter omp|pi --cwd project:/PATH]
  bay checkpoint extract ID --out NEW_DIRECTORY [--host | --receipt]   recover files separately
  bay checkpoint list [--latest | --cause CAUSE | --protected | --pinned | --automatic | --sessions | --session-issues]
  bay checkpoint list --limit N [--cursor TOKEN]   page through one history revision (1..100)
  bay checkpoint diff ID [--parent | --paired | TO [--host]]   compare current or saved files
  bay checkpoint receipts|usage|pin ID|unpin ID
  bay checkpoint verify ID|--all [--include-session | --key KEY] [--ancestry] [--adapter omp|pi --cwd project:/PATH]
  bay checkpoint verify --all --key DEFAULT --point-key POINT=FILE ... [--ancestry]
  bay checkpoint key --out NEW_FILE [--ancestry] [--adapter omp|pi --cwd project:/PATH] [-n | --confirm PLAN]
  bay checkpoint key recover --from FILE [--adapter omp|pi --cwd project:/PATH] [-n | --confirm PLAN]
  bay checkpoint key rotate --previous FILE --next FILE [-n | --confirm PLAN]
  bay checkpoint reset [--include-session --key KEY --quiesced] [-n | --confirm PLAN]
  bay checkpoint budget BYTES|10GiB|unlimited [-n | --confirm PLAN]
  bay restore POINT [--path RELATIVE] [-n | --confirm PLAN]
  bay restore POINT --session-only [--ancestry] [--adapter omp|pi --cwd project:/PATH] [--key KEY] [-n | --confirm PLAN]
  bay restore POINT --include-session [--key KEY] [-n | --confirm PLAN]
  bay restore POINT --new-bay NAME [--key KEY] [-n | --confirm PLAN]
  bay restore --undo RECEIPT [-n | --confirm PLAN]
  bay entry status|reset|select UUID      manage native conversation or exec receipt
  bay entry verify                        check selected OMP/Pi package without saving
  bay entry inspect UUID                  check one journal without selecting it
  bay entry --preset KIND [--cwd DIR] [--resume-id UUID] VM_ID [-- args...]
  bay policy list | revoke NAME|--account SLOT|--all
  bay policy inventory --account SLOT        saved grants across registered Bays
  bay policy audit [--unknown | --capacity]  broker decisions or journal space
  bay policy grant-package NAME --url URL --sha256 HEX --ttl TTL {-n | --confirm PLAN}
  bay policy grant-model NAME --model ID (--url URL | --account SLOT) --ttl TTL [-n | --confirm PLAN]
  bay policy grant-git NAME --operation fetch|push (--url URL | --account SLOT) --ttl TTL [-n | --confirm PLAN]
  bay peer channels [--id ID]                 compare channel policies without sending
  bay peer note|release|receive|cancel|reject
  bay peer list PEER_UUID [--pending]         local reviews first by expiry with --pending
  bay peer pending [--id ID]                  reviews across enabled local peers, plus gaps
  bay peer file PEER_UUID CHANNEL CHECKPOINT   review one approved saved file
  bay peer accept-file PEER_UUID EXCHANGE_ID [-n | --confirm PLAN]
  bay peer transform PEER_UUID CHANNEL MODULE < TEXT    review a pinned Wasm projection
  bay peer identity | request|answer|accept|receipt PEER_UUID CHANNEL
  bay peer poll|serve-status PEER_UUID CHANNEL  one direct PINC exchange
  bay image add --oci LAYOUT --digest sha256:HEX
  bay mode draft|live --quiesced --key KEY --out BACKUP -n   review where edits land
  bay migrate receipts [GENERATION]       list transitions or recover a committed receipt
  bay migrate --barrier process|container|gvisor [--oci DIGEST] --key KEY --out BACKUP -n
  bay migrate --barrier microvm|fullvm --image HEX --key KEY --out BACKUP -n
  bay image add --qemu BOOT_DIR           pin Q35 guest and firmware
  bay image add [--sha256 HEX] TAR       register a VM shell image
  bay enroll --image HEX [--entry shell|none|exec|omp|pi] ID [-- COMMAND ...]
  bay upgrade ID --as NAME [--image HEX] --key KEY --out ARCHIVE -n
  bay apply [--from current|POINT] [--path FILE] [-n [--diff] | --confirm PLAN]
  bay absorb [--path FILE] [-n [--diff] | --confirm PLAN]
  bay resolve | undo                     review before writing
  bay exchange enable|disable [-n | --confirm PLAN]
  bay exchange receipts [PLAN_ID]         inspect local Apply, Absorb and Undo outcomes
  bay config explain [--sources | entry | barrier | SECTION.FIELD]  settings and inheritance
  bay config refresh [-n | --confirm PLAN] review or adopt settings
  bay config recover [-n | --confirm PLAN] settle interrupted settings adoption
  bay kit export --key KEY --sign-key PEM --out FILE [--sealed UUID] [-n | --confirm PLAN]
  bay kit verify FILE --key KEY --signer HEX [--show-profiles]
  bay kit restore NAME FILE --key KEY --signer HEX [--artifacts DIR] [-n | --confirm PLAN]
  bay profile list|diff|publish|resolve|status|refresh
  bay profile diff-tree --channel NAME --mode managed|seed [--to DIR] [--seed FILE]... [--managed FILE]... SOURCE_DIR
  bay profile track --channel NAME --to DEST ABSOLUTE_FILE {-n | --confirm REVIEW_ID}
  bay profile track-tree --channel NAME [--to PREFIX] --file RELATIVE... ABSOLUTE_DIR {-n | --confirm REVIEW_ID}
  bay profile update|untrack --channel NAME {-n | --confirm REVIEW_ID}
  bay profile watch --channel NAME [--channel NAME]... [--once [--files] | --desktop]
  bay profile refresh --followers NAME -n | --confirm REVIEW_ID
  bay profile status --files              inspect all approved managed destinations while stopped
  bay profile repair PATH [-n | --confirm PLAN]  restore one approved managed file
  bay rename NEW_NAME                    keep workspace UUID and history
  bay remap DIR|--clear [-n | --confirm PLAN]  change or remove only the Draft shortcut
  bay default --id DRAFT|--clear {-n | --confirm PLAN}   choose only for opening here
  bay manifest                           inspect stopped portable Draft
  bay recipe [--install FILE --artifacts DIR {-n | --confirm PLAN}]
  bay recipe --bundle NEW_DIRECTORY {-n | --confirm PLAN}
  bay tool list | tool verify [--all] | tool prune SHA256 {-n | --confirm PLAN}
  bay tool restore SHA256 --from FILE {-n | --confirm PLAN}
  bay task task-v1|transform-v1 MODULE --module-sha256 HEX --engine-sha256 HEX < TEXT
  bay sealed list | sealed capture SLOT --from FILE --recipient PUBLIC --age BIN --age-sha256 HEX [--portable] -n
  bay sealed verify REVISION --identity FILE --age BIN --age-sha256 HEX {-n | --confirm PLAN}
    restored kit only: add --kit-source UUID --slot SLOT --ciphertext-sha256 HEX
  bay sealed validate REVISION --identity FILE --age BIN --age-sha256 HEX {-n | --confirm PLAN} < RECORD.json
  bay sealed export REVISION --out NEW_FILE -n    ciphertext only; separate approval
  bay sealed withdraw REVISION -n         block future local exports, not existing copies
  bay sealed audit [--unknown | --inventory | --budget REVISION]   inspect custody and attempts
  bay observe | catalog query            record or display private observations
  bay keygen FILE
  bay verify --key KEY [--sha256 DIGEST] [--receipt] ARCHIVE
  bay rekey --key OLD --new-key NEW --out NEW_ARCHIVE [--sha256 DIGEST] ARCHIVE
  bay export --key KEY --base ARCHIVE --out DELTA
  bay combine --key KEY --base ARCHIVE --delta DELTA --out NEW_ARCHIVE
  bay fork NAME --key KEY ARCHIVE [--sha256 DIGEST] [--member UUID] [--defer-images] [--budget SIZE|unlimited] [-n | --confirm PLAN]
  bay ancestry [--verify | --receipts | ID --out EMPTY_PRIVATE_DIR [--host | --receipt]] --id NAME
  bay export --key KEY --out ARCHIVE [--verify]  verify and record full export on request
  bay import [--vm] --key KEY [--sha256 DIGEST] --out NEW_DIR ARCHIVE
  bay export VM_ID [--preserve-guest] --key KEY --out ARCHIVE
  bay import --vm --as NEW_ID --key KEY ARCHIVE
  bay move VM_ID --to OWNER --key KEY --out ARCHIVE
  bay import --vm --handoff --key KEY ARCHIVE
  bay export --all --key KEY --out ARCHIVE
  bay import --vm --fork-prefix PREFIX --key KEY ARCHIVE

Use --id NAME_OR_UUID outside a bound folder. An enrollment copies ignored files
and Git metadata too. Do not use this preview on a live personal registry.";

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    let service = args.first().is_some_and(|s| s == "__serve");
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if service => {
            println!("{}", e.to_string().replace('\n', " "));
            ExitCode::FAILURE
        }
        Err(e) => e.report(),
    }
}

fn usage(cmd: &str) -> Result<()> {
    if cmd == "enroll" {
        return workspace::enroll(Path::new(""), &["enroll".into(), "--help".into()]).map(|_| ());
    }
    let mut found = false;
    for line in HELP.lines().filter_map(|line| line.strip_prefix("  bay ")) {
        let mut words = line.split_whitespace();
        let mut name = words.next();
        while name.is_some() && name != Some(cmd) && words.next() == Some("|") {
            name = words.next();
        }
        if name == Some(cmd) {
            println!("  bay {line}");
            found = true;
        }
    }
    if !found {
        return Err(clap::Error::raw(
            clap::error::ErrorKind::UnknownArgument,
            format!("unknown command {cmd:?}; see bay --help\n"),
        )
        .into());
    }
    println!(
        "\nUse --id NAME_OR_UUID outside a bound folder. A dry run (-n) never approves a change."
    );
    Ok(())
}

fn run(mut args: Vec<String>) -> Result<()> {
    let bare = args.is_empty();
    if bare {
        args.push("open".into())
    }
    let cmd = args[0].as_str();
    match cmd {
        "help" if args.len() == 2 => return usage(&args[1]),
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        "version" | "--version" => {
            println!("bay {} (Rust preview)", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ if args.len() == 2 && matches!(args[1].as_str(), "--help" | "-h") => return usage(cmd),
        "verify" => return Ok(bay_transfer::run(Path::new(""), &args)?),
        _ => (),
    }
    let root = store::root()?;
    let mount = vault::admit(&root)?;
    match cmd {
        "export" if args.iter().any(|a| a == "--all") => {
            store::owner(&root)?;
            return Ok(bay_msb::backup(&root, &args)?);
        }
        "import"
            if args
                .iter()
                .any(|a| a == "--fork-prefix" || a.starts_with("--fork-prefix=")) =>
        {
            store::owner(&root)?;
            return Ok(bay_msb::backup(&root, &args)?);
        }
        "move" | "import"
            if cmd == "move"
                || args.iter().any(|a| {
                    matches!(a.as_str(), "--as" | "--handoff") || a.starts_with("--as=")
                }) =>
        {
            store::owner(&root)?;
            return Ok(bay_msb::backup(&root, &args)?);
        }
        "group" => return group::run(&root, &args[1..]),
        "combine" => return portable::combine(&root, &args),
        "keygen" | "import" | "transfer" | "rekey" => {
            return Ok(bay_transfer::run(&root, &args)?);
        }
        _ => (),
    }
    if cmd == "init" {
        require!(
            args.len() == 1 || args[1..] == ["--encrypted"],
            "usage: bay init [--encrypted]"
        );
        require!(
            args.len() == 1 || mount.is_some(),
            "set BAY_HOME to an unlocked NAME.bay-vault mount"
        );
        println!("{}", store::init(&root)?);
        return Ok(());
    }
    let owner = store::owner(&root)?;
    match cmd {
        "emergency-stop" if args[1..].iter().any(|arg| arg == "--all") => {
            let flags = &args[1..];
            require!(
                flags == ["--all"]
                    || flags == ["--all", "--revoke"]
                    || flags == ["--revoke", "--all"],
                "usage: bay emergency-stop --all [--revoke]"
            );
            runtime::emergency_all(&root, &owner, flags.len() == 2)
        }
        "policy" if args.get(1).is_some_and(|verb| verb == "inventory") => {
            let [flag, alias] = &args[2..] else {
                return Err(Error::Refused(
                    "usage: bay policy inventory --account SLOT".into(),
                ));
            };
            require!(
                flag == "--account",
                "usage: bay policy inventory --account SLOT"
            );
            runtime::account_inventory(&root, alias)
        }
        "registry" if args[1..] == ["storage"] => actions::output(&serde_json::json!({
            "owner": owner,
            "required_mount": mount.as_ref().map(|_| "fuse.gocryptfs"),
            "scope": "registry",
        })),
        "registry" if args.get(1).is_some_and(|verb| verb == "backfill") => {
            store::backfill(&root, &owner, &args[2..])
        }
        "adapter" => adapter::serve(&root, owner, &args[1..]),
        "herdr" => herdr::run(&root, &args),
        "tmux" => tmux::run(&root, &args),
        "zellij" => zellij::run(&root, &args),
        "zellij-present" => zellij::present(&root, &args[1..]),
        "owner" if args.len() == 1 => {
            println!("{owner}");
            Ok(())
        }
        "__serve" if args.len() == 2 => {
            let id = Uuid::parse_str(&args[1])
                .map_err(|_| Error::Refused("invalid workspace".into()))?;
            let ws = root.join("workspaces").join(id.to_string());
            store::private(&ws)?;
            runtime::serve(&root, &ws)
        }
        "trial" => trial::run(&root, &args),
        "tool" => tools::run(&root, &owner, &args[1..]),
        "trash" => trash::run(&root, &args[1..]),
        "default" => opening::run(&root, &owner, &args),
        "fork" => fork::run(&root, &args),
        "kit" if args.get(1).is_some_and(|s| s == "export") => dispatch(&root, args, false),
        "kit" => kit::run(&root, &args),
        "upgrade" => upgrade::run(&root, &args),
        "entry"
            if args
                .iter()
                .take_while(|s| s.as_str() != "--")
                .any(|s| s == "--preset" || s.starts_with("--preset=")) =>
        {
            Ok(bay_msb::run(&root, &args)?)
        }
        "catalog" => Ok(bay_catalog::run(&root, &args)?),
        "profile" if matches!(&args[1..], [verb, flag, ..] if verb == "refresh" && flag == "--followers") => {
            followers::run(&root, &args[3..])
        }
        "profile"
            if !matches!(
                args.get(1).map(String::as_str),
                Some("status" | "refresh" | "repair")
            ) =>
        {
            Ok(bay_profiles::run(&root, &args)?)
        }
        "image" if matches!(args.as_slice(),[_,add,flag,_] if add=="add" && flag=="--qemu") => {
            qemu::add(&root, Path::new(&args[3]))
        }
        "image" if args.get(2).is_some_and(|s| s == "--oci") => {
            let [_, add, _, path, flag, digest] = args.as_slice() else {
                return Err(Error::Refused(
                    "image add --oci LAYOUT --digest sha256:HEX".into(),
                ));
            };
            require!(
                add == "add" && flag == "--digest",
                "image add --oci LAYOUT --digest sha256:HEX"
            );
            image::import(&root, path, digest)
        }
        "image" => Ok(bay_msb::create(&root, &args)?),
        "enroll"
            if args
                .iter()
                .take_while(|s| s.as_str() != "--")
                .any(|s| s == "--image" || s.starts_with("--image=")) =>
        {
            Ok(bay_msb::create(&root, &args)?)
        }
        "enroll" => workspace::enroll(&root, &args).map(|_| ()),
        "list" => dashboard::list(&root, &args[1..]),
        "desktop" => dashboard::desktop::snapshot(&root, &args[1..]),
        "-i" | "--interactive" => dashboard::browse(&root, &args[1..]),
        "open" | "start" | "stop" | "emergency-stop" | "shell" | "exec" | "watch" | "attach"
        | "terminals" | "capacity" | "resources" | "status" | "plan" | "checkpoint" | "wip"
        | "ancestry" | "restore" | "peer" | "sealed" | "policy" | "migrate" | "mode"
        | "manifest" | "task" | "recipe" | "remap" | "exchange" | "entry" | "rename" | "config"
        | "profile" | "apply" | "absorb" | "undo" | "resolve" | "export" | "observe" => {
            dispatch(&root, args, bare)
        }
        _ => Err(clap::Error::raw(
            clap::error::ErrorKind::UnknownArgument,
            format!("invalid command or arguments for {cmd:?}; see bay --help\n"),
        )
        .into()),
    }
}

fn take_id(args: &mut Vec<String>) -> Result<Option<String>> {
    let n = args.iter().position(|s| s == "--").unwrap_or(args.len());
    if args[0] == "export" && args.get(1).is_some_and(|a| !a.starts_with('-')) {
        return Ok(Some(args.remove(1)));
    }
    if let Some(index) = args[..n].iter().position(|s| s == "--id") {
        require!(
            index + 1 < n && !args[index + 1].starts_with('-'),
            "expected an ID after --id"
        );
        args.remove(index);
        return Ok(Some(args.remove(index)));
    }
    if matches!(
        args[0].as_str(),
        "start"
            | "stop"
            | "shell"
            | "status"
            | "plan"
            | "open"
            | "watch"
            | "exec"
            | "emergency-stop"
            | "capacity"
            | "resources"
    ) {
        if let Some(i) = args[1..n].iter().position(|s| !s.starts_with('-')) {
            return Ok(Some(args.remove(i + 1)));
        }
    }
    Ok(None)
}

fn dispatch(root: &Path, mut args: Vec<String>, bare: bool) -> Result<()> {
    if args[0] == "open" && args.iter().any(|arg| arg == "--expect") {
        return opening::pinned(root, &args[1..]);
    }
    let id = take_id(&mut args)?;
    let selected = workspace::select(root, id.as_deref(), args[0] == "open")?;
    let Some((ws, cfg)) = selected else {
        let selected = match bay_core::resolve(root, id.as_deref()) {
            Ok(p) => p,
            Err(bay_core::Error::Unbound) if bare => return workspace::wizard(root),
            Err(e) => return Err(e.into()),
        };
        require!(
            !(args[0] == "stop" && args.len() > 1),
            "independent VM stop does not support checkpoint flags"
        );
        return vm(root, args, &selected.id);
    };
    let session = sealed::session::Operation::parse(&args);
    if id.is_none() {
        // Implicit selection checks for overlapping VM bindings under a
        // shared registry lock before the selected command takes its locks.
        match (bay_core::resolve(root, None), session) {
            (Err(bay_core::Error::Unbound), _) => (),
            (Err(bay_core::Error::Io(e)), Some(op)) if e.kind() == io::ErrorKind::WouldBlock => {
                return Err(op.registry_busy());
            }
            (Err(e), _) => return Err(e.into()),
            (Ok(_), _) => {
                return Err(Error::Refused(
                    "binding overlaps a legacy VM; use --id".into(),
                ));
            }
        }
    }
    let cmd = args[0].as_str();
    let rest = &args[1..];
    let vm = cfg.barrier.private_kernel();
    if (vm
        && matches!(
            cmd,
            "start" | "open" | "shell" | "exec" | "stop" | "emergency-stop"
        ))
        || (ws.join("machine.json").try_exists()? && matches!(cmd, "stop" | "emergency-stop"))
    {
        return machine::handle(root, &ws, &cfg, &args, None);
    }
    require!(
        !vm || !matches!(cmd, "watch" | "terminals" | "attach" | "policy")
            || (cmd == "policy" && rest.first().is_some_and(|verb| verb == "audit")),
        "microVM Draft supports open, shell, start, exec and stop; no process terminal or network grants"
    );
    if let Some(op) = session {
        return op.run(root, &ws, &args);
    }
    match cmd {
        "peer"
            if matches!(
                rest.first().map(String::as_str),
                Some(
                    "identity"
                        | "request"
                        | "answer"
                        | "accept"
                        | "receipt"
                        | "poll"
                        | "serve-status"
                )
            ) =>
        {
            Ok(bay_peers::device(root, &ws, rest, git::remote_status)?)
        }
        "peer" if rest == ["pending"] => {
            actions::output(
                &cfg.peers
                    .pending(root, cfg.id, cfg.generation, &cfg.owner)?,
            )
        }
        "peer" if rest == ["channels"] => {
            actions::output(
                &cfg.peers
                    .channels(root, cfg.id, cfg.generation, &cfg.owner)?,
            )
        }
        "peer" if rest.first().is_some_and(|v| v == "accept-file") => {
            let policy = bay_peers::Acceptance {
                generation: cfg.generation,
                before_save: cfg
                    .checkpoints
                    .before("peer-accept")
                    .then_some(|ws, operation| {
                        let root = ws.parent().unwrap().parent().unwrap();
                        let cfg = config::load(root, ws).map_err(io::Error::other)?;
                        sealed::automatic::save(ws, &cfg, "peer-accept", None, Some(operation))
                            .map(|_| ())
                            .map_err(io::Error::other)
                    }),
                retain: cfg.checkpoints.limit(),
            };
            actions::output(&bay_peers::accept_file(root, &ws, &rest[1..], policy)?)
        }
        "peer" if rest.first().is_some_and(|v| v == "transform") => {
            task::project(root, &ws, &rest[1..])
        }
        "exchange" if rest.first().is_some_and(|s| s == "receipts") => {
            let selected = match &rest[1..] {
                [] => None,
                [id] => Some(id.as_str()),
                _ => return Err(Error::Refused("exchange receipts [PLAN_ID]".into())),
            };
            let records = actions::exchange_receipts(root, &ws, &cfg, selected)?;
            if selected.is_some() {
                actions::output(&records[0])
            } else {
                actions::output(&records)
            }
        }
        "wip" => wip::run(root, &ws, &cfg, rest),
        "sealed" => sealed::run(root, &ws, &args),
        "checkpoint" if rest.first().is_some_and(|s| s == "key") => {
            sealed::keys::run(root, &ws, rest)
        }
        "peer" => Ok(bay_peers::run(root, &ws, &args)?),
        "attach" if rest.len() == 1 => {
            require!(
                io::stdin().is_terminal() && io::stdout().is_terminal(),
                "attach needs a terminal"
            );
            let id = Uuid::parse_str(&rest[0])
                .map_err(|_| Error::Refused("expected terminal UUID".into()))?;
            runtime::client(&ws, &cfg, &format!("attach {id}"))
        }
        "terminals" if rest.is_empty() => runtime::client(&ws, &cfg, "terminals"),
        "resources" => resource_view::report(&ws, &cfg, rest),
        "policy" => Ok(bay_broker::run(&ws, &args)?),
        "status" if rest == ["--tab-label"] => {
            println!("{}", clients::tab_label(&cfg));
            Ok(())
        }
        "status" if rest.iter().any(|s| s == "--compact") => {
            let git = rest.iter().any(|v| v == "--git");
            let json = rest.iter().any(|v| v == "--json");
            require!(
                rest.len() == 1 + usize::from(git) + usize::from(json),
                "usage: bay status [ID] --compact [--git] [--json]"
            );
            dashboard::indicator(root, &ws, &cfg, git, json)
        }
        "status" | "plan" => {
            require!(
                rest.iter()
                    .all(|v| matches!(v.as_str(), "--json" | "--git")),
                "usage: bay {cmd} [ID] [--json] [--git]"
            );
            dashboard::describe(
                root,
                &ws,
                &cfg,
                cmd == "plan" || rest.iter().any(|v| v == "--json"),
                rest.iter().any(|v| v == "--git"),
            )
        }
        "stop" if rest == ["--checkpoint"] => runtime::client(&ws, &cfg, "checkpoint-stop"),
        "emergency-stop" if rest == ["--revoke"] => runtime::stop_and_revoke(&ws, &cfg),
        "open" | "watch" | "shell" | "start" | "stop" | "emergency-stop" => {
            require!(rest.is_empty(), "unexpected arguments");
            terminal_action(root, &ws, &cfg, cmd)
        }
        "exec" => {
            require!(
                rest.first().is_some_and(|s| s == "--"),
                "usage: bay exec [ID] -- COMMAND ..."
            );
            runtime::execute(&ws, &cfg, &rest[1..])
        }
        "checkpoint"
            if rest.is_empty()
                || matches!(
                    rest.first().map(String::as_str),
                    Some("--label" | "--save-anyway")
                ) =>
        {
            let approved = rest.first().is_some_and(|s| s == "--save-anyway");
            if approved {
                args.remove(1);
            }
            let rest = &args[1..];
            require!(
                rest.is_empty() || matches!(rest,[label,_] if label=="--label"),
                "checkpoint [--save-anyway] [--label TEXT]"
            );
            actions::manual_save(root, &ws, &cfg, &args, approved, None)
        }
        _ => actions::stopped(root, &ws, &args),
    }
}

fn terminal_action(root: &Path, ws: &Path, cfg: &config::Config, cmd: &str) -> Result<()> {
    if matches!(cmd, "watch" | "shell" | "open") {
        require!(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            "use a terminal or bay exec"
        );
    }
    if cmd == "open" {
        if let Some(approved) = workspace::offer(root, ws, cfg)? {
            return runtime::client(ws, &approved, cmd);
        }
    }
    runtime::client(ws, cfg, cmd)
}

fn vm(root: &Path, mut args: Vec<String>, id: &str) -> Result<()> {
    let cmd = args[0].as_str();
    match cmd {
        "status" | "plan" => {
            require!(
                args.len() == 1 || args[1..] == ["--json"],
                "unexpected arguments"
            );
            return Ok(bay_core::inspect(
                root,
                cmd,
                Some(id),
                cmd == "plan" || args.len() == 2,
            )?);
        }
        "open" => {
            args.splice(1..1, ["--id".to_owned(), id.to_owned()]);
        }
        "export" => {
            args.insert(1, id.into());
            return Ok(bay_msb::backup(root, &args)?);
        }
        "start" | "stop" | "shell" | "capacity" | "exec" => {
            let index = args.iter().position(|s| s == "--").unwrap_or(args.len());
            args.insert(index, id.into());
        }
        _ => {
            return Err(Error::Refused(
                "unsupported VM operation in Rust preview".into(),
            ));
        }
    }
    Ok(bay_msb::run(root, &args)?)
}
