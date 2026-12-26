# Bay on Linux · Rust preview

Start with a **disposable, synthetic project**. This is a separate binary from the [Go release](../getting-started.md). Don't point it at your personal registry. Keep a separate backup. A Draft protects the original, not the copy you allow an agent to edit. The host operator and other unrestricted processes under that account are trusted.

**Before opening a terminal:** [choose the operator account](../operator-boundaries.md#before-opening-a-rust-bay-from-herdr). Keep the registry, keys, originals and trusted terminal under that account. If you still run unconfined agents, keep them under a separate low-authority login and separate desktop session or on another machine. A different `BAY_HOME` is for organizing state, not isolating same-UID programs.

### Which executable do I need?

For a Process shell, build **only the Rust host**. `make build` is the separate Go microVM workflow. No guest image, Go, KVM, OMP or model service is required to try the Rust shell. On unprivileged x86-64 Linux, check the pinned Rust 1.85.1 compiler from the checkout (not just `cargo --version`), Bubblewrap 0.13.1, user namespaces, cgroup v2 and the seccomp development files (`libseccomp-dev` and `pkg-config` on Debian). Managed wrappers may select their own compiler.

```bash
(
  set -e
  rustc --version
  /usr/bin/bwrap --version
  pkg-config --modversion libseccomp
  test -f /sys/fs/cgroup/cgroup.controllers
  cargo build --locked -p bay-cli --bin bay
  cli="$PWD/target/debug/bay"
  "$cli" --version
  lab=$(mktemp -d)
  export BAY_HOME="$lab/state"
  "$cli" init
  "$cli" enroll example --empty --network off --yes
  systemd-run --user --scope -q -p Delegate=yes "$cli" exec example -- pwd
)
```

Expect the **Rust preview** version and `/work/repo` in the disposable workspace. A failing admission check is not permission to launch an unrestricted shell. If the registry isn't found, check `BAY_HOME` and the mount before initializing anything. `bay init` is for a **new** registry, not a recovery operation. See [First open](#first-open--draft-mode--copy-workspace) to use an existing folder instead.

## Build a private preview kit

Use a trusted checkout with the prerequisites below. Run `cargo fetch --locked --target x86_64-unknown-linux-gnu`, install the `x86_64-unknown-linux-musl` Rust target and run `scripts/rust-guest-image.py --fetch` once. Then `make rust-package` builds the optimized GNU/Linux host and paired musl guest image offline. It checks the extracted package in an empty registry and exercises Process and Container terminals, including loss of the controller. No KVM or Go is needed to package. The command prints the digest and local path of a successful tarball. It never replaces an installed CLI.

```sh
# Obtain all three pins independently of the download.
parent=$(mktemp -d) || exit 1
preview="$parent/kit"
python3 -I scripts/rust-verify-kit.py "$kit" --archive-sha256 "$expected_sha256" \
  --host-sha256 "$host_sha256" --guest-sha256 "$guest_sha256" --out "$preview" || exit 1
export BAY_HOME="$preview/state"
"$preview/bay" init
```

A digest is not a signature. This is a local qualification artifact, not a public distribution. The host still needs compatible system libraries and confinement tools. The image does not include the host VM runtime. To qualify optional providers from the checkout, pass `--bay "$preview/bay"` to `scripts/rust-workspaces.py --runsc "$BAY_RUNSC"` or `scripts/rust-vm.py --image "$preview/shell.tar"`.

**Check an independent rebuild.** Use a trusted source revision and the matching compiler, linker, dependency locks and guest inputs. Build in a separate checkout with empty target directories. Run the same verifier on the rebuilt tarball with the original trusted pins, omitting `--out` for a read-only comparison. It checks the outer archive before reading members, then the host, guest and exact checksum manifest without executing the package. Extraction requires a new destination in a trusted private parent. Neither a matching build nor a receipt establishes who authorized the source.

### Check an operator signature

For signed evaluation, require all three flags below **in addition to** the three independent pins. The trusted signer signs the exact tar file with OpenSSH `ssh-keygen -Y sign -n bay-preview-linux-x86_64-v1 -f KEY "$kit"` on a separate trusted system. The verifier never needs the private key. Obtain an OpenSSH allowed-signers file independently of the archive. Use a dedicated public key restricted to that namespace and the expected principal. Do not accept trust policy from the download.

```sh
python3 -I scripts/rust-verify-kit.py "$kit" --archive-sha256 "$expected_sha256" \
  --host-sha256 "$host_sha256" --guest-sha256 "$guest_sha256" \
  --signer release@example.invalid --allowed-signers "$trusted_policy" --signature "$kit.sig" \
  --out "$preview"
```

Check `verified_signer` in the result. `null` is a digest-only verification, not a signed release. Never retry without the signature flags after a refusal. Extraction requires an operator-owned `0700` parent without symlink components. Signature verification does not establish freshness, independent reproduction or approval for personal use.

### Rehearse an upgrade and rollback

**History compatibility:** new checkpoints record deployment provenance and require history index version 5 or newer. Whole-file storage requires version 6, even for Undo. This includes Beginning and automatic saves. Older controllers cannot manage the upgraded history. Make a verified backup **before** first use, not after the first Stop.

For a **stopped Process Draft**, keep the prior verified executable and its registry intact. Do not run two releases against the same registry or point an older binary at a registry written by a newer version. From the old version, export a full encrypted backup and verify it. Keep the key separately. Record the selected conversation, tool recipe, private notes and retained checkpoint IDs for comparison.

1. Extract the new kit privately and check both digests above. Initialize a **separate** `BAY_HOME` with the new binary. Use `fork` with the pre-upgrade backup. Review the new identity, policy and offline shell. Check ignored files, the Git index, notes and `ancestry` before starting an agent. Reinstall only reviewed dependencies. No subscription, binding or exchange authority follows the fork.
2. If validation fails, stop the new Bay. Export and verify any newer work under **another filename** before reverting. If the new Bay cannot export, preserve its entire registry and matching kit offline. Do not overwrite either copy or apply conflicting changes blindly.
3. Return to the untouched previous installation, or use that version with a fresh registry and the **pre-upgrade** backup. Verify the restored state. Use the matching newer kit to import post-upgrade changes into an inert directory for manual comparison. This is recovery into a new identity, not an in-place downgrade. Keep both archives: exporting a fork does not include its ancestry.

The [rollback drill](../../scripts/rust-rollback.py) uses disposable registries, two approved binaries, a dirty Git tree and a synthetic grant. Run unprivileged in a delegated scope, using the **host executable** digests from trusted records, not archive digests:

```sh
python3 -I scripts/rust-rollback.py \
  --previous "$old/bay" --previous-sha256 "$old_host_sha256" \
  --candidate "$preview/bay" --candidate-sha256 "$new_host_sha256" \
  --receipt "$parent/rollback.json"
```

The drill substitutes another valid backup made with the same key and project identity after preview. Both the old approval and the wrong archive pin must fail before a new review can succeed. Both versions verify inherited objects and extract a pinned tree distinct from Beginning and current work. `occupied_fork_name` means the second fork was refused because the name was taken, not that the approval was consumed.

`--receipt` writes a new private file after temporary registries are gone and both executable digests are checked again. Compare `prior`, `candidate` and `rollback` inventory digests; separately compare `later` with `inert`. The receipt has no file names, contents or keys. The drill deletes its synthetic backups. For a real upgrade, keep both backups; a receipt cannot restore anything.

### What does Process cost?

For a small, repeatable comparison, run this on the extracted host. `--sysroot` explicitly selects a trusted GNU/Linux x86-64 compiler. The script copies compiler files into a disposable private home, not the developer's account settings. Without it, the Rust measurement requires a working `/usr/bin/rustc`.

```sh
scripts/rust-cost.py --bay "$preview/bay" --sysroot "$(rustc --print sysroot)" --samples 11
```

One Linux 7.3.8 x86-64 run with Git 2.56.1, Rust 1.85.1, offline Draft mode and the optimized preview. Times below are **median / p95 milliseconds**, eleven measured samples after one warmup, zero failed commands. With this few samples p95 is the slowest observation.

| Operation | Native | Process Draft |
| --- | ---: | ---: |
| Launch `true` and exit, including Bay's stop checkpoint | 0.44 / 0.53 | 52.67 / 59.48 |
| Git status inside the workload | 8.11 / 8.52 | 8.07 / 8.85 |
| SHA-256 of 4 MiB | 3.95 / 4.45 | 4.00 / 4.21 |
| Incremental `rustc` metadata after a one-line edit | 16.90 / 17.53 | 16.54 / 17.62 |

The batch comparison includes launching and tearing down the barrier each time. The other rows run within one invocation per side, native first. Small differences may be noise. This is not interactive prompt latency, a large Cargo build, or a fleet test. The synthetic project used 4,411,392 allocated bytes, history 221,184 and the private home 416,976,896 **including the compiler copy**. These are filesystem blocks, not a disk reservation. The JSON includes child CPU time but not idle controller cost or aggregate cgroup usage.

## First open · Draft Mode — Copy Workspace

Start, Open, Shell and Watch carry the selected settings through to the supervisor. If another terminal adopts settings or migrates the workspace between selection and startup, review the refreshed workspace instead of retrying blindly. After upgrading Bay, stop an older supervisor with `bay stop UUID` before opening it again if it rejects the new request format. Bay checks the running supervisor’s capabilities first. Older supervisors cannot prove a lost Stop reply.

Use unprivileged x86-64 Linux, the pinned Rust toolchain, `/usr/bin/bwrap` 0.13.1, user namespaces, seccomp and a delegated cgroup v2 user session. Use a local filesystem and a short private path for Unix sockets. A refusal is not a request to launch the agent outside Bay.

```sh
cargo build --locked -p bay-cli
export PATH="$PWD/target/debug:$PATH"
lab=$(mktemp -d)
export BAY_HOME="$lab/state"
bay init
mkdir "$lab/example"
cd "$lab/example"
printf 'original\n' > hello
bay enroll demo --from . --quiesced --allow-exchange -n --inventory
# Inspect the paths and settings, then paste the Enrollment review value:
read -r review
bay enroll demo --from . --quiesced --allow-exchange --confirm "$review"
bay plan
bay
```

`--quiesced` means **you stopped other writers**. Enrollment copies the source, including ignored files and Git metadata. Remove sensitive inputs first. `--allow-exchange` opts into reviewed host changes; omit it for a private experiment. `--empty` starts without a copy. Keep the registry outside the source. The name can change; the UUID identifies the workspace. Use `--id demo` outside the binding or when ambiguous.

`--inventory` with `-n` lists every source path on stdout, including empty directories, hidden files and Git administration. Columns are kind, octal mode, logical bytes and escaped relative path. Only regular files count toward bytes; links do not duplicate their targets. No content or link targets are printed. Names and configuration can still be private. Keep any saved output outside the project. This is not secret detection.

First use and explicit enrollment also flag common private names such as `.env.local`, `.ssh`, `.npmrc` and `auth.json`, even inside nested or ignored directories. The summary shows at most eight paths and counts additional matches. These warnings neither exclude files nor certify that a project is safe. Cancel, remove private material and preview again before granting access. Deleting a file later does not remove it from the Beginning checkpoint.

Check **Registry** and **New working copy** before approval. The first reports available space, the second logical copy bytes (zero for Live or empty). Neither predicts actual allocation: reflinks may share blocks, and tools, history and metadata cost extra. Beginning lives in this registry, not on independent storage. A change in the low-space warning invalidates approval. Even `--yes` cannot bypass the checkpoint reserve. Free space locally and review again.

**Check what the agent can change.** Read `Writable` to distinguish the original from a private copy or empty project. A Draft needs separate host approval for Apply even when exchange is enabled. `/home/dev` is private to the Bay, not the host’s home; `/tmp` is temporary. Balanced starts without service grants. If you selected profiles, review each destination, mode and byte count on stderr. Seed files are initial copies; managed files are checked on cold start. Both are readable by the workload. Overlapping destinations block the preview. Beginning is verified before publication and covers the project, not arbitrary private home files. Use a full backup for the latter.

**Check what will run.** `Entry command` shows the configured argument list and working directory; `Policy sources` identifies built-ins, registry defaults, pinned profiles and the new workspace’s private `bay.toml`. A project file with that name does not control Bay. Look for `Inspect project input` warnings: tools may load nested hooks, MCP definitions and build settings. Bay shows known root names and up to eight nested hints. Absence of a warning is not clearance. Inspect the full inventory before copying unfamiliar code.

Before approving OMP or Pi, check the `Checkpoints` line for conversation, attachment and private-note inclusion. Each choice and the encryption requirement has its own `Policy sources` entry, even when no profile sets it.

The `Enrollment review:` value on stderr binds the proposed UUID, registry storage, source root and digest, resolved settings, their displayed origins and imported executable paths and digests. Repeat the same arguments, replacing `-n --inventory` with `--confirm VALUE`. Even moving an unchanged setting from built-ins to registry defaults can require another review. Regenerate earlier preview tokens. After a lost reply, check the UUID before the colon with `bay status --id UUID`; the approval cannot recreate a quarantined or purged registration. `--yes` skips review and does **not** bind an earlier preview.

**Multiple Drafts in one folder.** Run `bay default --id demo -n` in the exact bound directory. Review the UUID and other bindings, then `bay default --id demo --confirm "$plan_id"`. Bare `bay` and `bay open` now select that Draft by UUID, even after a rename. An explicit selection wins, and a deeper binding wins in a subdirectory. Replacing the bound directory requires a fresh review. Use `bay default --clear -n` and confirm separately to remove the preference. This host-only choice never resolves an ambiguous Stop, checkpoint, Apply, Trial or other operation. Supply `--id` for those.

**Rename a stopped workspace:** `bay rename new-name --id UUID` keeps its identity and history. An unchanged name does not rotate the generation. After an interruption, use `bay migrate receipts --id UUID` to settle the local journal and inspect the result. Before the new lock became durable, Bay keeps the old name; after it, Bay completes the new preferences and records the rename. Do not edit preferences during recovery. After a name change, withdraw the old routes and approve only the ones you still need.

**Upgrading manual broker settings:** Stop old runs first. New managed runs and Trials withhold unbound version-1 `broker.json` routes even on Balanced. Review `bay policy list --id UUID` on the host. Record the destinations you still want, then `bay policy revoke --all --id UUID` removes all saved routes for that workspace. Recreate selected grants using `bay policy` below. Copying an old file back does not authorize it.

**Name a new Bay.** Bare `bay` and **n** in `bay -i` suggest a name from the folder, not from repository settings. For example, `DefraDB.rs` suggests `defradb.rs`, then `defradb.rs-2` if taken. Press **Enter** to accept it, type to replace it, or move the cursor to edit. **Esc** cancels. Naming does not approve copying or opening. A concurrent registration can still take the name before approval; Bay refuses rather than silently picking another name.

If you type `Test`, **Tab** accepts the displayed `test` correction. Bay does not silently change your name. In the library, **!** expands a long notice, including receipt IDs that do not fit on the screen.

**Review from the terminal.** Press **f** during guided review or type `files` at a plain `create` prompt to inspect all paths. Bay checks the listing against the initial review and asks again. A changed tree cancels the request. For a large project, redirect `-n --inventory` to a private file outside the project instead.

Before typing `create`, check the source path, tree fingerprint, effective settings and any executable paths and SHA-256 digests. The tree fingerprint covers contents, paths, links, permissions and modification times. Bay compares the saved Beginning with that review and refuses a changed source, replaced executable, changed effective settings or replaced workspace store. Review again rather than bypassing a refusal. `-n` previews only; a later `--yes` approves the inputs at that later invocation. Neither a digest nor a checkpoint filters secrets.

Safe internal symbolic links can remain in the seed. Bay compares the link targets as text without following them. Apply and Absorb transfer regular files only: select the exact file with `--path`, not a link or a path through one. Selecting a link refuses the review.

**Check for unpublished work.** Use `bay status --git` for this workspace or `bay list --git` for all. `bay plan --git` and `bay status --git --json` include the same `git` label as `bay -i`. These are local observations, not a fetch. Ahead/behind counts compare the locally recorded upstream, not the current GitHub server. `unknown` is not clean. Stop a guest that holds the latest files before inspecting them. Omit `--git` to skip the probe.

The selected row in `bay -i` and `bay status --git` show **Git observed**. JSON includes `git_observed_at` (RFC 3339, or `null` when unavailable). This is the time Bay checked the working tree, **not** the time a remote was last contacted. A cached `last:` label keeps the original observation time. Press `R` for another local check. `clean` describes files only: a clean branch can still be ahead or diverged.

A partial inspection is not a clean result. Bay reports `unknown` for submodules, tracked paths marked `assume-unchanged` or `skip-worktree` (including sparse checkouts), and warnings during `git status`, such as an unreadable subtree. Inspect those cases separately. Bay never clears index flags or changes permissions to obtain a result.

In the new terminal, write `echo edited > hello`. Press **Ctrl-]**. The shell stays alive. From the host, use `bay` again to reattach, or `bay -i` to browse. Git observations don't fetch and can't establish that a remote tracking ref is fresh.

Reattaching to a Process terminal redraws the supervisor's current visible cells, not an arbitrary suffix of terminal output. The process owns unsent input. This isn't a transcript, scrollback archive or terminal-memory checkpoint: Stop ends the process. Workspace labels in supported terminal titles distinguish a **Draft** from **LIVE**. The title is a convenience, not a trusted identity check; review the host UUID and target before a write.

For Rust workspaces, `bay list --json` is registry-only: `phase_observed: false` with `phase: "unknown"` means **not checked**. `bay list --runtime --json` requests runtime checks without Git. `--git` requests both. If a probe returns `unknown` with `phase_observed: true`, don't assume the workspace is stopped. Recheck with `bay status --id NAME --json`. A second Stop doesn't create a second checkpoint.


Alternatively, with an initialized registry, run bare `bay` in an unbound folder. Stop outside writers. Name the Bay, highlight a workspace mode with the arrows and press **Enter** to review. The default is a private Draft. Read the entry command, permissions, recovery settings and file warnings. Press **f** for the inventory, **v** for settings and policy sources, **Esc** to return from either. **Space** advances one page. Only **Y** on the last review page creates and opens the Bay. If two terminals review the same unbound folder, only one first-use approval can succeed. Reopen after a binding change. If the workspace store is missing, check the mount and registry instead of initializing over missing data. Explicit `enroll` can intentionally create additional bindings; choose among them with `--id`.

**Plain text:** `BAY_PLAIN=1 bay` uses line prompts, as do dumb or very small terminals. Type `.` for the suggested name, `copy` for the private Draft, `files` to inspect paths and `create` to approve. Blank cancels. `NO_COLOR=1` keeps keyboard navigation without color. For scripts use `bay enroll` with explicit flags, not piped answers.

**Read-only library:** `bay -i --plain` (automatic for `TERM=dumb`) prints a snapshot and waits for a line. Add `--id ID` to select a particular Bay. Type `/text` to filter by name, ID or entry. Cycle `f` (state), `m` (mode) and `v` (barrier) to narrow the results. `/` clears **all** filters. Use `list` to repeat the snapshot and `r` to refresh without following a replacement name. `>` marks the selection. Inspect it with `plan`, `settings`, `routes`, `resources`, `storage` or `git`.

Use `history` for saved checkpoint IDs, events, coverage, labels and protection. Add one filter, for example `history protected`, `history beginning`, `history manual`, `history automatic` or `history pinned`. `history sessions` lists encrypted conversations; `history issues` lists failed conversation captures. These views inspect the index, not message contents or recovery integrity. No background refresh, cursor movement, launch or restore commands. Use `q` or Ctrl-D to leave. For scripts, use `bay list --json --git` instead. Nonempty `NO_COLOR` keeps the full-screen interface but disables styling.

**Find one Bay by ID.** In either console, type `/` followed by the full workspace UUID **with its hyphens** and press Enter. A complete UUID matches only the displayed ID, even if another workspace has it in its name. A missing ID has no match. Shorter fragments still search names, IDs and entry types; check the selected ID before acting.

**Short panes:** At 60 columns by 12 rows or larger, use **N** to rename a stopped Bay or **l** to label a new checkpoint. Enter opens review, not approval. Check the workspace UUID on every page; use Page Down to reach the confirmation. Escape, resizing or losing focus cancels text entry. Below that size the library stays read-only.

History also supports scoped Save, Restore, conversation recovery and Undo at 60×12. Hover or use **j/k** to read each option before previewing. Press Space through every comparison page. A wrapped review ID continues on the next line. Check the source or destination on every page: **LIVE** recovery can replace host files. Only uppercase **Y** on the final page confirms.

**Draft exchange in short panes:** **a** reviews Apply to the original, **b** reviews Absorb into the Draft and **e** shows exchange receipts. Use **d** to inspect a local diff only if it is safe to show the contents, and **i** to review hashes. Page Down through the full review. Confirm only on the last page with **A** for host writes, **B** for Draft writes or **U** for Undo. Wrapped receipt IDs continue directly below the first half.

With **Everything** (`restore --include-session`), if the project already matches, Bay imports a new conversation but does not replace files or create a new Undo receipt. `files_restored` reports actual replacement, not whether you requested it. The current conversation selection stays unchanged.

New registrations keep a UUID marker in `$BAY_HOME/registrations` separate from the workspace. If a marked directory disappears, Bay refuses automatic selection, listing and reinitialization rather than silently selecting an ancestor or starting fresh. Check the storage mount and restore the missing directory. If another workspace has a damaged configuration, use the intact workspace’s full lowercase UUID, for example `bay emergency-stop --id UUID` or `bay checkpoint list --id UUID`. Name lookup still needs readable sibling configurations. A missing registered UUID never selects a legacy VM. Keep the whole registry together: markers are not backups and cannot detect loss of both copies or directories that predate registration tracking.

For a registry created before tracking, stop any unmarked workspaces and run `bay registry backfill -n`. Compare the listed UUIDs, names and generations with your independent inventory. `bay registry backfill --confirm PLAN_ID` adds missing markers for intact workspaces only. Discovery never backfills them. A marker cannot identify a workspace that was already missing at the time of review.

Enrollment flags known project inputs such as `.envrc`, `.mcp.json`, Git hooks and a repository `bay.toml`. These are project files, not host policy. Review them before starting tools that load them. The list is not exhaustive.

`bay -i` shows the workspace list while Git checks run one at a time. Press **?** for keys. Use **/** to search by name, ID or entry type, **Enter** to keep the filter, then **Enter** again to review opening the selected workspace. **Esc** during typing restores the previous filter and selection if still available. Outside search it clears the filter. **Home/End** jump to the first/last match. The selected workspace shows retained and expired Trial counts when present. Press **R** to refresh after outside edits or Trial cleanup. The console keeps your filter and selected workspace when possible across refreshes and actions, discards stale observations and refuses confirmation if the workspace configuration generation changed. No dashboard database or background service is needed.

Combine **f** (run state), **m** (Draft or Live) and **v** (barrier) with search. Press again to cycle each filter back to all. **Attention** includes unknown, failed or maintenance states and pending or unavailable settings. VM custody alone does not establish a running agent. Legacy VMs have no Draft/Live mode. **Esc** cancels an unfinished search; outside search it clears all filters. A refresh never selects a replacement for a row that stopped matching.

Start on a particular row with `bay -i --id ID` or a unique name. An unknown or ambiguous selection fails. Otherwise the console selects the nearest unique folder binding or, outside a binding, the first name alphabetically. Rows sort by name ignoring ASCII case, with stable identity as the tie-breaker. Renaming a Bay moves its row, not your selection. Tied bindings require an explicit selection even when a default exists for bare `bay`. Below 60 columns or 12 rows the list is read-only. Resizing or losing focus cancels a pending list confirmation.

Search results group name matches first, then IDs, then entry types, keeping alphabetical order inside each group. A Bay appears once. If you search `/shell`, `Name: [shell]` distinguishes a project called `my-shell` from an `Entry: [shell]` match. Look in the title for the selected match when space allows, or next to each result in `--plain`. A still-matching selection stays put even if another result sorts above it. Press **Home** to select the first result.

If an individual `bay.lock` is unreadable, the console shows **Unavailable** and its workspace UUID, without inspecting Git or guessing the barrier. No automatic selection or startup by name: choose a healthy row explicitly or use its full UUID. Restore the damaged lock from trusted storage, press **R**, then reselect. A missing registered directory or invalid registry still blocks the entire inventory. `bay list` never reports a partial inventory as complete.

Press **p** on a Rust workspace to preview the next open. Check which files edits affect, the approved network and entry type, pending preferences, checkpoint policy and shutdown settings. **Pending** does not mean adopted. Inspect whether the primary terminal has a controller, viewer and extra shell counts, and the latest and protected checkpoint IDs. The preview reads the index without waiting for a capture. It does not verify objects or repair interrupted saves; use History for verification. It hides command arguments and terminal contents, does not start or attach anything, and cannot approve the next open. Use the arrows or Page Up/Down to scroll, **Esc** to return. For a legacy VM use `bay plan ID`.

For a stopped, host-managed OMP or Pi entry, **p** checks the conversation the next cold launch would select. **Resume** shows the native conversation UUID, not the Bay ID. This can differ from the last committed `bay entry status` after an in-app switch. **Awaiting first turn** is an OMP reservation, not saved messages. **Missing history** does not switch to the newest file. Preview checks metadata, the selected header and the final newline, not attachments or message contents. It never commits a switch. Guest-managed and running sessions are not inspected.

**Review who will be disconnected.** For a running Process, Container or gVisor Bay, **S** (Stop) and **C** (Checkpoint & Stop) show primary control, viewers, extra shells and pending handoff. When clients are connected, press **d** to acknowledge disconnection, then **y** to confirm. Successful Stop ends detached shells too. A changed writer, viewer, shell attachment or pending request invalidates the review. Reopen it before stopping. This review belongs to the console, not the noninteractive `bay stop ID` or emergency shutdown. Before pausing work, ordinary Stop cancels pending handoffs and sends a best-effort notice to connected terminals. If capture fails, request control again.

**Supported journal format.** A managed cold launch requires a version 3 session header. Pi expects it first. OMP can have a version 1 title record before it. Bay refuses unsupported versions rather than letting the harness rewrite them. Preserve the original; don't change just the version number. Matching the header is necessary but not sufficient for a session-inclusive checkpoint, which also checks the records and attachments.

**Unfinished journal** means the selected file doesn't end at a record boundary. Bay refuses a managed cold launch rather than appending to the partial record. It doesn't truncate the file, switch to another conversation or repair invalid JSON. The newline check alone cannot prove all earlier records are intact. Output printed by the harness is not proof that it saved the turn.

**Check before saving.** On a stopped, host-managed OMP or Pi Bay, run `bay entry verify --id demo` to validate the conversation the next cold launch would select. Unlike `entry status`, this reads the conversation records and checks their parent links and supported attachments under your approved checkpoint preferences. It reports the conversation ID, format versions, counts and lengths, not message text. No conversation selected, capture disabled, malformed records or a package over 16 MiB? Verification refuses; the original stays in place.

`"saved": false` is deliberate. This does not scan the project, test an encryption key, save a checkpoint or promise the harness will resume. To check an **existing encrypted save**, use `bay checkpoint verify POINT --include-session` instead.

**Did the last answer finish?** A saved reply can be a partial stream. In `bay -i` press **p** for Next open. For a stopped host-managed OMP or Pi Bay with conversation capture enabled, **J** checks the displayed resume journal, like `bay entry verify`. If the selected conversation changed, reopen the preview. Escape returns to a refreshed plan. No save or launch occurs. To check an encrypted checkpoint instead, use **h** → **J** or `bay checkpoint browse POINT --conversation`. Neither preview reads messages for this purpose until you request the check.

`error` or `aborted` can follow visible text. `length` means a limit; `toolUse` is a tool handoff. `stop` means the journal recorded a normal end, **not** proof of a successful task or a file edit. Check the diff separately before retrying. Bay follows parent links from the last record rather than borrowing another branch's answer. A new unanswered user message, an unsupported stop reason or no identifiable answer returns `null`. Auxiliary usage is not an answer. The workspace can write its own journal; this report never authorizes a retry.

**Check an import without selecting it.** `bay entry inspect CONVERSATION_UUID --id BAY_UUID` checks one named journal in a stopped Bay, including a stopped guest whose home has returned to the host. It uses the approved OMP or Pi adapter, working directory and attachment policy. Conversation capture must be enabled. It reports sizes, versions and the recorded stop reason, not message text. It reads neither the current private note nor a recovered note. No selection, checkpoint or launch occurs. This validates the journal, not its equality to a saved package. In History, press **J** on an occupied-ID warning when offered to run this same inspection.

Neither `entry status` nor `entry verify` finishes an interrupted Restore for you. If recovery is pending, preserve both trees before requesting recovery. Don't delete a restore stage to unblock inspection.

Keep the damaged file. To recover from an earlier session-inclusive checkpoint, run `bay restore POINT --session-only --key KEY -n`, review the inventory, then repeat with `--confirm PLAN_ID` instead of `-n`. This imports a new conversation without rewinding your project. Run `bay entry select NEW_UUID` to use it, or explicitly select another complete conversation. A project-only checkpoint has no conversation to import.

**Before relying on a conversation checkpoint**, pin it in History or review `bay checkpoint pin POINT -n` and confirm with `bay checkpoint pin POINT --confirm PLAN_ID`. Normal Stop points, including those from batch commands, can otherwise push the only conversation checkpoint out of rolling retention. Newer project-only points do not replace that conversation. Keep a separate verified backup and its key outside the Bay.

Press **h** on a Rust workspace to browse its saved checkpoints. **j/k** or the arrows select a point. Page Up/Down move through longer histories. **Protected** and **Pinned** are independent. **R** reloads the timeline and keeps the selected point if it still exists. With the workspace stopped, **v** verifies the selected manifest and stored contents, including the host side of a paired point. This does not compare or restore current files. **Esc** or **q** returns to the same filtered workspace list.

**v** checks only the displayed revision. It can run alongside another settled check and never repairs interrupted storage. If the workspace or history is busy, wait for the writer before retrying. After Reset or expiry, press **R** and review the new selection. To check every point and undo receipt, use `bay checkpoint verify --all`.

| Second terminal | Result |
| --- | --- |
| Watch | Output only. Ctrl-] leaves the viewer. |
| Request control | The writer presses Ctrl-] and reviews on the host. The request expires after 30 seconds. |
| Open separate shell | A different prompt with the same writable files and routes. Use `bay terminals` then `bay attach SHELL_UUID` to return. |
| Cancel | No change. |

**If a terminal stops reading:** a busy Process, Container or gVisor session can disconnect that terminal without ending the job. Live output shares one 250 ms wait allowance across blocked recipients per supervisor pass. A disconnected viewer loses its scrollback; reconnect to see the current screen. Check `bay terminals` before opening a second shell. Rejoin the primary with `bay` or an existing extra shell with `bay attach SHELL_UUID`. Check what ran before typing a command again.

Hover previews the full consequence without selecting it. Click to focus, then Enter to act. If the pointer previews another row, the first Enter only restores keyboard help. Control and separate-shell help identify the actual writable workspace. Unavailable options explain why. Use Page Down to read each page of long help. Enter can activate a choice only on its last page. Page Up goes back. Resizing, pasting or losing focus resets the choice to Cancel. Escape cancels.

A connection menu ignores input while the terminal reports it is unfocused. To approve a handoff or the last writer's `on_detach = "stop"` prompt, the current writer must press plain **y** with the complete question visible. If the window is too small or changes size during review, the writer keeps control. Resize and retry with Ctrl-]. A declined handoff needs a new request.

## Save and bring back work

**What settings produced this checkpoint?** In `bay -i`, press **h**, select a point and press **Enter**. **At capture** shows Live or Draft, the barrier and the approved generation. `bay checkpoint list` returns the same `provenance` record, including the image SHA-256 when applicable, a digest of ordered profile pins (`profile_set` in `bay manifest`), and the SHA-256 of the exact approved `bay.lock` bytes. Pending edits to `bay.toml` are not approved settings. Earlier points without this evidence stay **not recorded**. These are historical fingerprints, not a copy of your configuration. Restoring files does not restore permissions, switch barriers or reactivate old profiles. See [upgrade and rollback](#rehearse-an-upgrade-and-rollback) before upgrading an existing history.

**Stop and save are different.** On a Linux Process Draft, `bay stop` freezes the workload and flushes regular files and directories in the private home and project before reporting success. With Manual checkpoints this still happens, but no point is added. With the default policy the Stop checkpoint covers the project, **not** the private home. A large home or slow disk can make Stop take longer. In Live Mode without a checkpoint, the original folder remains your responsibility.

If a flush or required save fails, the supervisor resumes the workload. Check status, fix unreadable files or storage problems and retry. A finished batch cannot be resumed; check its result before rerunning it. If confirmation is lost, inspect status and history first. **Emergency Stop** bypasses the normal save and file flush. No Stop can recover an editor buffer never written to disk, guarantee application consistency or protect against loss of the storage device.

In `bay -i`, press **i** to compare approved and proposed settings and their sources without adopting changes. Arguments, working directory and image values stay hidden. For the complete plan use `bay config refresh -n`. Press **N** on a stopped workspace to rename it. Type the new name, press **Enter**, review the old name, UUID and new name, then **y** to confirm or **Esc** to cancel. A rename preserves the folder and history, clears the name search and advances the approved generation. Review service grants again before use.

Press **u** in the library for a stopped workspace with pending changes. Type `review` to print the complete proposal in the host terminal, including arguments and paths that remain in scrollback. Press **Enter** to defer, or type `adopt` after inspecting the proposal. This uses the same approval as a cold open but returns to the library without starting anything. If inputs change during review, check the updated proposal again.

In `bay -i`, **c** reviews an unnamed checkpoint. Press lowercase **l** for a labeled checkpoint instead. Type the label, press **Enter** to review it alongside estimated retention impact, then **y** to save. **Esc** cancels. A concurrent save invalidates the review. Neither option saves terminal memory or the private home. **C** is different: save once and stop.

If space runs low, the review shows available bytes and inodes before **y**. A change across the warning threshold invalidates the review. At the reserve, Bay refuses the save rather than asking you to override it. Free space and retry. A Stop configured without a checkpoint does not require save space.

**Create without opening.** From an unbound folder, run `bay -i` and press **n**. This uses the current host folder, not the selected row. Stop external writers, name the workspace and choose:

- `copy` — Draft Mode, private copy without host exchange.
- `exchange` — Draft Mode with separate reviews for Apply and Absorb. Nothing is applied on creation.
- `live` — Live Mode, offline Process. Writes and deletions affect the original folder immediately once opened.

Review the settings, source digest and included paths (even ignored files and `.git`). Press **f** for inventory, **Y** to create stopped or **Esc** to cancel the review. If another terminal binds the folder first, review its workspace instead. Unlike the console, bare `bay` opens immediately after approval.

Press **E** from any folder, even a bound one, for an **empty Draft** with no host binding or project copy. Open it later by name or ID. Both creation paths select the new workspace in the library and leave it stopped. Use `bay enroll` for other sources or intentional multiple bindings.

Library confirmations use a separate review showing the workspace name and UUID, mode, entry, network and effect. Long values wrap. If the review needs more than one screen, **Page Down** through it; approval is available only on the last page after reading the earlier pages. Resizing, pasting or leaving the window cancels the review. A stale review needs a refresh.

**One-shot commands.** For host-managed `entry.kind = "exec"`, press **p** for the receipt without showing arguments. Once stopped, `bay entry status` includes the configured arguments and `one_shot`. `unclaimed` means the exact command and working directory have no claim in this workspace. Bay records `claimed` before launch: it might still be running, never have started, or have finished without a recorded outcome. Forced Stop or loss of the supervisor can leave it there. `exited` with `code` or `signaled` with `signal` reports the supervised process, not proof that a requested change succeeded. No claimed command automatically repeats. Inspect the files with `bay shell`, then stop. Only use `bay entry reset` if running it again is safe. This local receipt is not a cross-machine guarantee. VM guests manage their own records.

In `bay -i`, select a stopped Draft with approved host exchange. Press **a** to Apply a current Draft file to the original folder or **b** to Absorb a host file into the private Draft. Use **↑/↓** and **Enter** on a changed path or type an exact project-relative path. **h → a** selects the saved version from History. Suggestions never authorize writes. Live already edits the original and doesn't use Apply.

- Compare the destination, sizes and modes, including any `absent` side. **i** toggles the exact hashes and review ID. **d** reveals an escaped local text comparison. It can expose secrets on the screen. `-` is the destination; `+` is incoming; `>` marks a wrapped continuation. **Enter** returns to review; **Esc** cancels.
- Only uppercase **A** confirms Apply; only uppercase **B** confirms Absorb. The other direction's key cancels. A conflicting file stays untouched. A changed configuration or file invalidates the review. Use `bay undo RECEIPT -n` to review a reversal.
- CLI: `bay apply --path hello -n --diff` or `bay absorb --path hello -n --diff`. Text is opt-in, including with `--json`. Protect redirected output. Bay shows a single replacement span between common lines, not a minimal patch. Binary and non-UTF-8 data and sides over 256 KiB are omitted. At most 16 files, 100 changed lines and approximately 8 KiB per side are shown. An omitted or truncated diff is **not** a complete review. Never infer an empty change from missing text.


**Two Drafts, one destination.** Look for the selected name and UUID and warnings about shared or nested originals. An incomplete inventory is not proof of exclusivity. For machine readers, `selected_draft.shared_source_with` is advisory: `null` means unknown. Bay excludes overlapping exchanges during the write. If another writer wins, check `bay exchange receipts --id NAME` and preview again. An old confirmation doesn't authorize the new file. A committed receipt with a protection or cleanup warning means the file transfer already happened. Check History separately; do not repeat Apply.

**Keep both in the console.** When both versions exist and the destination has its own edits, press **k** at the conflict review instead of replacing either file. For `src/parser.rs`, enter an unused sibling such as `src/parser.incoming.rs`. Check the incoming hash and destination again. **A** adds the Draft or selected checkpoint version on the host; **B** adds the host version inside the Draft. Neither changes the originals. A collision or changed review blocks the copy. Keep the receipt for `bay undo`. For a deletion or a manual merge, use `bay resolve` instead.

**Review the right Draft.** The `Review reversal` line on a committed Apply or Absorb includes the workspace UUID. Keep `--id UUID` when copying the Undo preview, especially if another Draft shares the original. The same applies to Resolve instructions after a conflict.

When the original is busy, Bay can identify a single selected file from your request or the saved review. The escaped name is for display, not shell input. It is omitted for multiple selections, directory scopes and invalid or long paths. Inspect receipts first. Use your original options and actual filename for a new preview, not a previous confirmation.

**If Apply or Absorb loses its reply**, stop the Draft. Press **e** in `bay -i` or run `bay exchange receipts` for local records, newest generation first. `bay exchange receipts PLAN_ID` looks up an exact record without opening the host tree or authorizing another write. Previews alone are not receipts. A missing record is not permission to retry. Inspection still works with exchange disabled; it never re-enables writes.

- `pending: true` means the transfer may have written some, all or none of its planned files. A stopped Draft shows the block in `bay status`, `bay plan` (`exchange_block`) and the **p** preview. Review `bay undo PLAN_ID -n` before proceeding. Recovery produces a separate receipt with `recovery: true` and `undo_of` pointing to the interrupted plan. If Undo itself was interrupted, recover that interrupted Undo first: this returns to the state before the reversal, not before the original transfer.
- `pending: false` records a committed operation. `reversed_by` identifies a later Undo. This is not a comparison with today's files, proof of checkpoint promotion or permission to overwrite a later edit. Inspect `bay checkpoint list` separately.
- After recovery, looking up the interrupted ID returns the **recovery receipt**, not a successful original write. Check `recovery`, `id` and `undo_of`. Never reverse the recovery itself: doing so could reintroduce only part of the interrupted transfer. Review a fresh operation instead.
- Repeating `bay apply --confirm PLAN_ID --json` can execute an uncommitted approval. Only use it if you still approve the change. `already_committed: true` returns the existing receipt without repeating the write or advancing protection.

**Undo in `bay -i`.** Press **e**, select a record with **j/k**, then **u**. Check the destination, paths, current and replacement hashes, and any pre-write save. Undo of Apply changes the host; Undo of Absorb changes the private Draft. Stop external writers and watchers first. Page through all changes, then press uppercase **U** to confirm on the final page. A later edit can block the whole reversal. An interrupted operation must be reconciled first. If every affected file already has its original contents, recovery can clear the outstanding journal without replacing files. Undo does not rewind protected checkpoints or publish to Git.

After a batch controller crashes, emergency shutdown waits up to three seconds for its abandoned scope to drain. With the workspace locked, Bay retires only an absent or verified empty scope. It never uses saved paths to signal a process. An invalid receipt or surviving workload still blocks clearance. Preserve the registry and investigate rather than deleting the scope record.

**Emergency stop from a trusted host terminal:** `bay emergency-stop NAME` stops a terminal, `bay exec` or adapter command in that workspace without a Stop checkpoint. `bay emergency-stop --all` also covers registered Trials. Check `BAY_HOME` first. Stop new launches: this is a sweep, not a persistent lockout. Bay asks each reachable controller to stop its own workload, then checks workspace release and scope removal. The report lists UUIDs; nonzero means shutdown was not fully verified. An absent or invalid entry does not prevent other valid entries from being checked. An interrupted adapter run reports `cancelled` without a Stop checkpoint; saved files are not rolled back. This does not stop external agents, other registries or legacy guests. For a VM in custody, use its individual stop command.

**Manual text merge.** For a stopped Draft, review `bay apply -n` or `bay absorb -n`. In a separate private directory (0700, outside the workspace and host project), put the last agreed file in `base` and your manually edited combination in `result`. Use a trusted copy or extract a matching checkpoint. Compare both sides yourself; Bay checks the base digest, not whether your edit is correct.

```sh
bay resolve --direction apply --path src/parser.rs --choice merge --merge-dir "$HOME/private-merge" -n
bay apply --confirm PLAN_ID
```

Use `absorb` in both commands to change only the Draft. Review the source, destination and result hashes before confirming. Keep staging unchanged until confirmation. Each file must be regular UTF-8 text without NUL, at most 256 KiB. Missing bases, mode conflicts and standard unresolved conflict markers are refused. The destination retains its permissions. Merge never marks unlike copies as agreed. `bay undo RECEIPT -n` works without the staging directory.

From the host:

```sh
bay checkpoint --label 'before review'
bay stop
bay checkpoint list
bay checkpoint list --cause stop
bay checkpoint verify --all
bay checkpoint usage
review=$(mktemp -d)
bay checkpoint extract origin --out "$review/beginning"
bay apply --path hello --dry-run --json
```

Review the direction, paths and content. `bay apply --confirm PLAN_ID` commits the reviewed Draft → original change. **Absorb** goes the other way. Resolve divergent edits before overwriting either side. `bay restore POINT -n` previews recovery, `bay restore POINT --confirm PLAN_ID` executes it. Keep the receipt for `bay restore --undo RECEIPT -n`. Re-review if inputs change. A running shell is not a checkpoint; after a crash, saved files can survive but process memory and unflushed edits cannot. `bay emergency-stop` skips the stop checkpoint.

In a Git project, select each file explicitly. Apply does **not** copy `.git`, stage, commit or push. A change only on the destination stays there unless you explicitly Resolve it. When Apply leaves the project trees matching, Bay protects a new paired checkpoint; each side retains its own Git metadata. Undo reverses the approved writes, not the protected recovery point. A partial transfer that leaves differences does not promote protection.

**Check saved work before moving it.** On a stopped workspace, `bay checkpoint verify --all` reads every retained manifest and its referenced data, including paired components, sealed session bytes and the previous files kept for Restore Undo. It reports the UUID and checkpoint count only after all pass. Receipts are not extra checkpoints. A verified receipt does not mean Undo is applicable: the history must still be current and the files must match the result of that Restore.

The check does not decrypt sessions, check independent backups, inspect a fork’s ancestry or compare the latest working files. `bay checkpoint verify POINT` checks one save. A successful `list` is not a data check. Full and incremental exports run the same complete history check. If it fails, preserve your newer working files and the registry separately before attempting recovery. Do not reset history or overwrite your last good kit.

**Apply earlier work without rewinding your Draft.** On a stopped, exchange-enabled Draft, run `bay apply --from POINT --path hello -n`. Use a retained ID from `bay checkpoint list`, not a label. Bay stages the full saved workspace privately, even for one path; allow space for that copy. A paired point supplies the Draft side only. Compare the incoming and host bytes. If they conflict, use `bay resolve --direction apply --from POINT --path hello --choice source -n` to review replacing the host version. Confirm with `bay apply --confirm PLAN_ID` alone. Omit `--from` or use `current` to apply today's Draft instead.

A missing, expired or replaced point invalidates the preview, even if a new history also has an `origin`. An enabled pre-Apply save captures today's Draft, not the selected point. This save can expire the selected point after verification; the staged files still supply the approved transfer. Protection moves only if the host now matches today's entire project. `bay undo RECEIPT -n` works independently of the selected point.

In `bay -i`, press **h**, select a checkpoint, then press **a** and type one exact file path. Review the host destination, operation, permissions and SHA-256 digests. **A** applies that change to the host; other keys cancel. A deletion removes the host file. A conflict or host-only change requires a separate Resolve review. Copy the receipt for `bay undo`. Unlike **t** (Restore path), **a** never edits the Draft.

**When will Bay save?** `bay status` and the `checkpoints` object in `bay plan` show the approved triggers after overrides. `bay config refresh -n` shows both active and proposed triggers. `retain` counts rolling points, not protected or pinned saves. The [preset table](../design/checkpoints.md#what-is-saved-and-when) describes the events. A configured trigger does not grant an operation: for example, receiving a note never edits the project or triggers `peer-accept`.

`interval_minutes` defaults to zero (off). A running terminal with a timer skips unchanged trees and coalesces missed intervals. A waiting Stop takes priority. If a timer fails, `bay terminals` reports `error`; fix the cause and make a successful manual checkpoint or wait for the next successful timer. Until then empty or idle shutdown is suspended. A failed Stop does not silently fall back to an unsaved exit.

For a stopped workspace, `bay checkpoint extract POINT --out NEW_DIRECTORY` writes a separate verified project tree without changing your current work. Append `--host` for a point that captured a host component. Use an absolute new path under a private directory outside the registry and original workspace. Never execute extracted code without review. This is not an export of the private home or conversation history.

**If the original Live folder disappears**, keep the registry intact. From another folder use `bay checkpoint list --id UUID`, `bay checkpoint verify --all --id UUID`, then `bay checkpoint extract POINT --id UUID --out /absolute/private/new-copy`. These file operations can use settled history without the original. A moved Live directory is not a valid extraction destination, even under its new name. Use the registry's mount or a separate filesystem, not a second mount of the same filesystem. Keep the destination parent stable while extracting. Recovery does not rebind a replacement, grant access to it or enable in-place Restore. Pending recovery still requires the approved original.

For a managed conversation, `bay checkpoint verify POINT --include-session --id UUID` can authenticate the saved package with its local key even if the original folder and working journal are gone. This does not import or select a conversation. `--key` still needs all registered Live roots present to establish that the external file is outside them. Restore, including `--session-only`, still needs the approved Live directory.

**Retire a local workspace without losing it.** Stop the Bay, withdraw broker grants, remove peer channels, resolve dependent Trials and back up anything irreplaceable first. Quarantine moves the private registration to `$BAY_HOME/trash/UUID` on the same filesystem. It does not delete or modify the original folder, free space, apply a Draft, revoke external grants or transfer ownership. History and tool pins remain. Never edit the trash directory directly.

```sh
bay trash put demo -n
bay trash put demo --confirm PUT_PLAN
bay trash list
bay trash restore UUID -n
bay trash restore UUID --confirm RESTORE_PLAN
```

Use the full UUID from the list. Resolve name collisions by renaming the active Bay first. Each review lists affected groups and their revisions. A membership change requires fresh approval. Quarantine blocks those group backups until restoration or a membership update. Purge leaves the missing UUID in the selection; a new workspace with the same name cannot replace it automatically. Live restoration rechecks original folder identity and ownership. To **destroy the quarantined copy including protected checkpoints and pins**, review `bay trash purge UUID -n` separately, then `bay trash purge UUID --confirm PURGE_PLAN`. Never automatic. Byte counts sum entry lengths and allocated blocks, not guaranteed reclaimable space. Shared executable objects are collected separately. If cleanup was interrupted after the purge decision, `bay trash list` shows `purging` and the confirmation for retry; that decision cannot be undone.

In `bay -i`, select a Bay and press **h** for History. Press **f** to see only the selected event type, such as `manual`, `stop` or `apply-matched`. **R** refreshes the filtered list; **f** again shows all points. If the last matching point expires, History shows all points and explains why. The selected stop shows its reason, including whether the operator explicitly requested a checkpoint. The CLI `--cause` filter matches the exact cause, not a label, and returns an empty array when none match.

| History key | Retained points | `bay checkpoint list` option |
|---|---|---|
| **P** | Current protected point | `--protected` |
| **B** | Beginning of the current history, if retained | `--cause beginning` |
| **m** | Manual saves, regardless of label | `--cause manual` |
| **g** | Automatic events, including Stop (even explicitly requested) and matched Apply | `--automatic` |
| **I** | Pinned points, whether protected or not | `--pinned` |

Repeat a key to show all. Filters replace each other. Protection can move after a matching Apply; Beginning never redirects to the new point. If Beginning expired, the CLI returns an empty list and the full-screen view explains why it returned to all points. **P** filters; lowercase **p** reviews changing a pin.

**What was saved most recently?** Next open reports conversation coverage from the newest retained index entry, not the protected checkpoint or the journal that will resume. Older indexes can say unknown. On a stopped Bay, `bay checkpoint list --latest` reads only that entry's manifest and returns one list row with its event, label and coverage. A newer files-only save does not inherit an older conversation. A missing newest manifest or pending cleanup is an error, not a reason to substitute an older save. This shortcut does not check other manifests or file data; use `bay checkpoint verify --all` before relying on the history.

**Long histories.** `bay checkpoint list --limit 10` returns `{retained, points, next}` newest first. Pass the exact non-null `next` token to `bay checkpoint list --limit 10 --cursor "$token"` until `next` is null. Choose 1–100 points per page. Each call reads the index and only the page’s manifests. It holds no lock between pages. If a save, pin or reset changes the index, discard the partial list and restart without a cursor. No filters in this form. Plain `list` still returns an array.

Use **Home** or **End** to select the newest or oldest matching checkpoint. Click a row to select it, or use the wheel over the list to move one point at a time. Moving the pointer alone never changes the recovery target. **?** lists History keys for the selected point. **Enter** opens details including exact Unix seconds; the list uses UTC. A saved conversation is evidence of storage, not a successful agent turn. Check the actual file changes and journal before repeating a request. After a file Restore, keep the printed receipt and use its `bay restore --undo RECEIPT -n` command, not the exchange Undo command. Reopen a replaced Live directory before continuing.


In History, **S** shows points with encrypted conversations; **!** shows recorded conversation capture failures. Repeat the same key to show all, or press **R** to refresh the active filter. An empty result returns to all points with a notice. The CLI equivalents are `bay checkpoint list --sessions` and `bay checkpoint list --session-issues`; each returns `[]` if empty. These read metadata, not message text. Files-only saves with no attempted capture aren't failures. A saved conversation still needs its key for recovery.

In History, press **p** on a stopped Bay to review Pin or Unpin. Space advances through the expiring IDs, causes, coverage and labels. A `|` continues a label, not a new loss. Only lowercase **y** on the last page confirms. The review ID matches `bay checkpoint pin POINT -n` or `bay checkpoint unpin POINT -n`. Pinning keeps the point outside rolling retention; it still counts toward storage. Unpinning a protected checkpoint does not remove its protection. CLI previews include `expiring_details` keyed by checkpoint ID when a point would expire.

For a checkpoint with an encrypted conversation, History shows whether it is **rolling**, **pinned** or **protected**. Unpinning puts an unprotected point back in the queue. That can immediately expire a *different* conversation. Look for `+ encrypted session` beside each affected checkpoint ID. Cancel with **Esc** to pin the other point first.

Save and Stop reviews in `bay -i` warn how many encrypted sessions would expire by count. In JSON, `expiring_sessions` is the subset of **checkpoint IDs** containing conversations, not conversation UUIDs or message text. Look beside `expire` in Pin/Unpin previews and `expiring` in next-save estimates. An absent field means none identified by count, not a guarantee against additional byte-budget expiry. Automatic saves do not pause for this review.

To stop adding pins, set `allow_pinning = false` under `[checkpoints]` in the host defaults or workspace preferences, or `[settings.checkpoints]` in a profile. Review and adopt the change. Existing pins remain protected from rolling expiry and can still be released. By default pinning is allowed. Neither a label nor a pin is an independent backup.

Press **s** for Storage, or run `bay checkpoint usage`. `session_points` counts checkpoints with encrypted conversations, not distinct conversations or verified backups. Logical bytes include both components of paired saves and any saved conversation. Charged bytes count retained manifests and unique encoded objects. Undo-only bytes count extra recovery manifests and objects outside that budget. Allocated bytes use filesystem blocks for the history directory, index, manifests and objects, not the working copies, runtime disks or external backups. Shared filesystem blocks may not be reclaimed on deletion. Available bytes and inodes describe the filesystem, not a reservation.

In **History → Storage** on a stopped Bay, press **L** to review a budget or **Z** to review replacing the entire history. Neither key alone deletes anything. Both open the same reviews as the History shortcuts, including any losses outside the current filter. **Esc** returns. If a writer holds History, wait for it to finish and retry **s**.

**Protected + pinned minimum** (`protected_and_pinned_bytes`) is the smallest retention budget that fits the current protected point and all pins. Shared chunks count once. A budget that tight may expire every rolling point and leave no room for another save. Preview it first. Undo does not count against this budget, but it can keep objects on disk after the last checkpoint referencing them expires.

**Rolling only** (`rolling_only_bytes`) estimates the encoded data held exclusively by all rolling checkpoints together. A shared chunk counts once, and never if protected, pinned or needed by Undo. This is not a promise of free space or the result of deleting one point. Viewing it changes nothing.

**Reuse by file or by chunk.** Set `deduplication = "file"` in `[checkpoints]` or a profile's `[settings.checkpoints]` to store each large file in one object. Unchanged copies share that object. Editing one byte can cost another entire file. The default `"chunked"` reuses unchanged portions across different files and versions. Files up to 1 MiB already fit in one object. Both settings keep bounded verification and use the same logical tree identity. Check `bay config explain checkpoints.deduplication` before adopting a change. It affects new captures, including Undo, not old data or encrypted conversations. Allow space for both layouts while old points or receipts survive. Upgrade every reader before switching: a file-mode capture or Undo advances the history reader requirement to version 6. Switching back does not downgrade it.

**Trade disk space for less compression work.** Set `compression = "off"` in `[checkpoints]` of the workspace or host defaults, or `[settings.checkpoints]` of a profile. Check `bay config explain checkpoints.compression`, then review and adopt the change. The default `"auto"` uses Zstandard only when it saves space and skips common precompressed formats. `"off"` stores **new** file chunks raw, including host captures and Restore Undo. Existing chunks keep their encoding and are still shared. Changing back does not repack them. A raw save can hit the storage budget sooner. Neither choice disables conversation encryption or compresses ciphertext.

On a stopped workspace, use `bay checkpoint budget 10GiB -n`. Review `previous_limit` and `usage.max_storage` in bytes (`null` means unlimited), projected `usage.charged_bytes` and every ID in `usage.expiring`. Confirm with `bay checkpoint budget 10GiB --confirm PLAN_ID`. A changed budget or history invalidates the approval even when the expiry list stays empty. Set a positive whole number of bytes, `MiB`, `GiB`, `TiB` or `unlimited`. This does not change the rolling count, reserve free space or cap the working tree. Protected and pinned points count toward the budget but never expire to fit it.

In this budget preview, `usage.expiring_sessions` lists the checkpoint IDs with conversations that would be removed to fit the proposed byte limit. It is omitted if empty. `usage.session_points` is the number **left after** that change. If it drops to zero, cancel and pin the conversation you need, then preview the budget again. This affects saved recovery copies, not the live journal.

In stopped History press **L** to enter a checkpoint limit or `unlimited`. Enter previews; Space pages through every loss. Only uppercase **Y** on the final page applies the limit. Review the checkpoint ID, cause, label, coverage and encrypted session warning. The CLI exposes the same details in `usage.expiring_details`, keyed by each ID in `usage.expiring` (oldest rolling admission first). Neither the active project nor Undo receipts are deleted to meet this limit. Raising it later cannot bring an expired checkpoint back.

For `bay checkpoint` and `bay checkpoint --label TEXT`, below 256 MiB free or 256 available inodes Bay asks **Save anyway?** (default No). Without a terminal use `bay checkpoint --save-anyway --label TEXT` only after reviewing available space. This accepts the warning, not a storage guarantee. Bay rechecks each history write against a 1 MiB reserve and requires at least four available inodes where reported. If a save fails, free space locally and retry. These warnings concern the host history store, not free space inside a guest.

Press **r** to preview restoring the selected point, or **u** to review reversing the latest restore receipt, independent of the selected row. Both require a stopped workspace. Read the target: Live replaces the original host folder; Draft replaces only its private project. Stop external writers before a Live restore and reopen the folder afterward. For a paired point, Restore uses the workspace component. Space advances through changed paths. A `|` in the left margin continues a long name from the previous line or page. Only uppercase **Y** on the final page confirms. Resize or another key cancels. Use the CLI for older receipts. Changes after review can invalidate the operation.

**Recover a file or directory.** Run `bay restore POINT --path src/parser.rs -n`, review `added`, `removed` and `modified`, then repeat with `--confirm PLAN_ID` instead of `-n`. Use a project-relative path, not a glob. The selected subtree becomes an exact copy: later additions inside it disappear, including a selected file absent from the checkpoint. A missing parent, a hard link crossing the selection or included Git administration data blocks the operation. Select a wider safe parent or extract elsewhere. Other entries, including the current Git index, retain their contents. Bay still stages and exchanges the entire directory, so allow space for a full copy, stop external writers and reopen Live folders afterward. Changes anywhere in the project invalidate review. Undo uses the same restore receipt as whole-project recovery.

In `bay -i` open History with **h**, highlight a checkpoint, press **t**, and type a project-relative path. Empty input or Escape cancels. Enter previews the same plan as `restore --path`; check the destination and removals before confirming with uppercase **Y** on the final page. If the path or review does not fit, use the CLI. **r** still restores the entire project.

To reverse a restore, find its ID with `bay checkpoint receipts`. Run `bay restore --undo RECEIPT -n` to see the original operation, destination and exact path changes. Replace `-n` with `--confirm PLAN_ID` only after checking those changes. Undo refuses to overwrite newer edits anywhere in the tree. `bay undo` is separate: it reverses Apply or Absorb.

When the approved policy saves before Restore, Bay stages the current tree before changing files. The new `restore` checkpoint and its Undo receipt appear together after the exchange is verified. With `retain = 1`, this keeps the work just replaced, not an older rolling point you restored from. Pin the older point first if you need both. This also applies to path restore and Undo. If the new save cannot fit, the restore stops without expiring the selected point. No temporary user pin is needed.

Check `before_save` in the `-n` output. `null` means no automatic save, including when the trees already match. Otherwise `expiring` lists checkpoint IDs that would leave the rolling history by count. A `byte_budget` can expire additional points once the actual size is known. History shows these IDs before the file changes. A change to the rolling order, pins, protected point or budget invalidates an outstanding save review. Preview again before confirming.

**Browse without restoring.** Stop the Bay first. In History press **w** for saved workspace files or **W** for the saved host side. The first 256 entries include the root, modes, file lengths and escaped names, never link targets or contents.

**Read one file in a private terminal.** Press **x** for workspace text or **X** for host text. Type its original relative path and press Enter to reveal the saved version, or Esc to cancel. Each numbered line escapes control characters, including a trailing `\n` if present. Contents may be recorded by your terminal. Outside the console:

```sh
bay checkpoint browse POINT
bay checkpoint browse POINT --host
bay checkpoint browse POINT --text src/main.rs
```

Bay verifies the checkpoint before displaying it. No fallback to current files. `--text` can reveal private data in scrollback; it prints one escaped line for an independent UTF-8 file up to 64 KiB without NUL. Use the original project-relative path, not the escaped display spelling. Links and Git administration files are excluded from text inspection. Add `--host` to read only the saved host side. Neither view decrypts conversations or extracts files.

**Did the last reply finish?** On a stopped Bay, `bay checkpoint browse POINT --conversation` or History → **J** explicitly authenticates one saved managed OMP or Pi conversation without starting Restore. It shows package sizes, versions and the recorded stop reason on the journal's last branch, not prompts, replies or error text. Even `stop` is a journal claim, not proof of completion. No current transcript is needed, nothing is imported and no request is retried. Use **D** separately to check file changes.

If the Bay now opens a shell or uses a different adapter or folder, supply the original context: `bay checkpoint browse origin --conversation --adapter pi --cwd project:/ --id UUID`. Both flags are required together and must authenticate against the saved package. For an external key use `bay restore POINT --session-only -n --key FILE` with the original context instead.

**Compare before recovering.** In History press **d** on a paired point to compare its saved host with its saved Draft. This is read-only, including when you press **Y**. A changed `.` denotes root metadata. Paths include Git administrative files, unlike an Apply review.

```sh
bay checkpoint diff POINT           # current workspace -> saved workspace
bay checkpoint diff POINT --parent  # previous saved workspace -> selected saved workspace
bay checkpoint diff POINT --paired  # saved host -> saved Draft
bay checkpoint diff A B             # saved workspace A -> saved workspace B
bay checkpoint diff A B --host      # saved host A -> saved host B
```

Only the first form compares current content. The saved-only comparisons require a stopped Bay but not its current original folder; pass `--id UUID` from elsewhere. An interrupted capture blocks inspection without running cleanup. A missing host component is an error, never a request to read the current host instead.

**What changed between saves?** In History press **D** (uppercase) for the same comparison as `--parent`. Bay verifies both saved points, even when a filter hides the parent. Additions and removals run from the immediate parent to the selected checkpoint, including ignored files and Git metadata. This does not identify the writer or prove what a particular agent turn did. Beginning has no parent. If the parent expired or either point is host-only, choose two retained workspace IDs explicitly. Bay never silently skips a missing save.

### Encrypted conversation checkpoints

**What does a normal save include?** `bay checkpoint`, normal Stop and enabled automatic saves now look for the current saved conversation when the approved entry is host-managed OMP or Pi. The project includes Git metadata and ignored files. The private component includes one native journal with its branches, supported attachments, OMP change history and the optional private file `/home/dev/private-note` in the Bay. It never scans arbitrary notes, account stores, the rest of the private home or your host home. Text and files can themselves contain secrets. Only the conversation component is encrypted.

A new Bay, an empty session without a saved turn, a host-only capture or a shell entry has no selected conversation to save. Starting OMP manually inside a shell does not turn on the OMP adapter. Emergency Stop skips new checkpoints.

**Portable microVM Drafts (experimental).** Stop first. Once the guest’s cold project and home are back, a normal checkpoint uses the guest’s verified OMP or Pi ID, never an old host selection. An idle reservation without a saved turn is not a conversation. An unsupported or incomplete record can leave a files-only save. Check `bay checkpoint list` and `bay checkpoint verify POINT --include-session`. Use `bay restore POINT --session-only -n` to preview a separate import without switching what reopens. A new-Bay conversation fork requires a host-managed barrier. Keep a complete cold backup for the rest of the guest home.

```toml
[checkpoints]
include_session = true       # false: ordinary checkpoints save project files only
include_attachments = true   # false: replace supported media blocks with text
include_private_notes = true # false: omit private-note
encrypt_session = true       # no plaintext session mode
```

Set these in the host-owned workspace preferences or defaults, or under `[settings.checkpoints]` in a profile. Review and adopt settings before use. An unsupported media layout, incomplete journal, oversized snapshot, inaccessible key or insufficient checkpoint budget can leave a **files-only** save. Check `session_issue` in `bay checkpoint list` or the warning in History. `session: true` means an encrypted component exists, not that you still have its key. A failed explicit session request or destructive reset does not silently downgrade.

**Space as you keep talking.** The timer detects conversation changes without project edits. Identical consecutive managed snapshots reuse the same ciphertext. For packages of at least 128 KiB, Bay groups short native records and separates large notes, attachments and journal entries. It can reuse unchanged encrypted blocks from the previous compatible snapshot, not across Bays. Each point authenticates its entire sequence and holds its own references: expiring the prior point does not break recovery. This reveals repeated blocks and approximate sizes within the same history. There is no shared plaintext index. Older readers may not understand the new format; keep a verified backup and a compatible reader.

**Back up the key separately.** Bay creates a private key on first managed capture at `$BAY_HOME/session-keys/UUID/key`, outside the project and portable archive. Stop the Bay. Choose a new absolute path in a private directory outside Bay storage and all project trees. Keep it separate from the archive and archive key. Losing both the local key and its recovery copy makes these encrypted conversations unrecoverable. An exported copy can read any matching point, including older ones.

The registry filesystem must have a single mount view and support Linux read leases. If custody is unavailable, a normal save can report `session_issue: "key"` even when there is plenty of space. Check the registry mount, ownership and permissions. Do not delete or recreate a damaged key directory to clear the warning. Test a separately saved key against the point before making further changes.

Use a fresh preview for every export or recovery. A change to the destination directory can invalidate the review. Bay retires the confirmation before publishing the key, so even an interrupted attempt may need a new preview. Moving away an export or losing the recovered key again does not make the old confirmation usable.

Bay records a private key identity outside the workspace. A different key of the right size is not a replacement: automatic capture reports `key` and keeps the file checkpoint. The identity is not a backup.

**Upgrading an older registry?** Pin the last managed checkpoint first. Save a conversation with its adapter and working directory or export the key to authenticate it. Even on a shell-only branch you can add `--adapter pi --cwd project:/` (substitute the original tool and directory) to both export commands. The preview names the authenticated session context. Only confirmation records the key identity. Without a local identity or retained conversation, Bay cannot authenticate an old key and will not silently adopt it.

**If the local key is missing**, stop the Bay and pin a surviving managed checkpoint before more saves can expire it. Restore local custody from the separately exported key:

```sh
bay checkpoint key recover --from "$keys/recovery" -n
bay checkpoint key recover --from "$keys/recovery" --confirm PLAN_ID
bay checkpoint verify POINT --include-session
```

Before the first rotation, recovery authenticates the newest retained managed conversation with the configured adapter and directory, skipping externally keyed points. It needs neither the live transcript nor its attachments. If **no managed point remains**, a matching local key identity is sufficient: omit adapter flags and look for `proof: local-key-identity`. After rotation, omit adapter flags to use `proof: committed-rotation` even if all retained conversations still use earlier keys. This restores future capture, not expired conversations. If neither proof survives, Bay refuses recovery. A wrong key, changed input, unreadable history or existing local key also blocks installation. No files or selections are restored, and prior files-only saves stay files-only. For a one-time restore, use `--key` instead of installing a local copy.

If you changed entry tools or opened a checkpoint as a new shell Bay, add the original `--adapter pi --cwd project:/` (or `omp` and the original project subdirectory) to both recovery commands and to verification. The preview names the authenticated tool and directory. These options do not change what starts when you enter the Bay. A new Bay has its **own** key: export it separately. Its parent’s key cannot recover it.

```sh
bay checkpoint key --out "$keys/recovery" -n
bay checkpoint key --out "$keys/recovery" --confirm PLAN_ID
bay checkpoint verify POINT --key "$keys/recovery"
bay checkpoint verify POINT --include-session   # use the local managed key
bay restore POINT --session-only -n
bay restore POINT --include-session -n
bay restore POINT --new-bay experiment -n
```

In `bay -i`, press **h**, select a conversation point and press **r**. **Workspace only** is selected first, matching plain `bay restore`. Hover or move with the arrows or `j`/`k` to compare **Everything**, **Conversation only** and **Open as a new Bay**. Click or press Enter to start review. Only uppercase **Y** on the last page confirms. On the CLI substitute `--confirm PLAN_ID` for `-n`.

A new Bay gets a private Draft, the source barrier, shell startup, network off, a fresh UUID and a new protected Beginning. Only the project and imported conversation travel, not home settings, installed agent tools or access grants. The new ID is selected only there. Review and configure the native entry before launching it. Use the original adapter and directory hints below to verify the new Beginning while its entry is a shell.

Private notes are restored as `/home/dev/.bay/recovered-notes/NEW_ID`; the current `private-note` is never overwritten. `private_note_bytes` in the inventory marks a note-bearing snapshot (adapter version 5). Use `--key` on the CLI for separately keyed points. For a mixed history, `bay checkpoint verify --all --include-session --key "$keys/session"` uses the local managed key for automatic points and the supplied key for explicit ones. Without `--include-session`, `--key` tests only the supplied key, even if a local copy exists.

**Rotate the key for future conversations.** Stop the Bay. Export the current managed key to a private absolute path as shown above. Keep that recovery copy. Generate a **fresh** key, not an archive key or a password. Never place either file inside a project, tracked profile or Bay storage.

```sh
bay checkpoint verify OLD_POINT --key "$keys/recovery"
bay keygen "$keys/next"
bay checkpoint key rotate --previous "$keys/recovery" --next "$keys/next" -n
bay checkpoint key rotate --previous "$keys/recovery" --next "$keys/next" --confirm PLAN_ID
bay checkpoint
bay checkpoint verify NEW_POINT --key "$keys/next"
```

Use the new point ID only if that checkpoint includes a conversation. **Rotation does not rewrite or revoke older copies.** Verify or restore earlier points with their original `--key`. Keep each generation separately labeled for the points, forks and archives it protects. A fork's `checkpoint key --ancestry` export must authenticate against its archived managed conversation; it cannot simply export a parent's replacement key. Changing a conversation key does not rotate a backup archive key (`bay rekey`).

If interrupted, run the same rotation with `-n` again, not a saved approval. `resume: true` requires both original backups in the same order. `already_installed` means only finalization remains; `recover_missing` means Bay will reinstall the replacement from its backup. Until completion, implicit key use is blocked. Explicit recovery copies remain usable. If the change already committed, check the current key before attempting another rotation.

**Parallel checks and imports.** On a stopped Bay, file and managed conversation checks can share the same settled workspace. They need no Live source lock. Pending recovery requires exclusive workspace access. Separate stopped Bays can import their own managed conversations (`restore POINT --session-only`) concurrently. Each import or external-key check locks its workspace and any Live source exclusively. File restoration, forks, ancestor imports and imports using `--key` need exclusive registry access.

A refusal tagged `[registry_busy]`, `[workspace_busy]`, `[history_busy]`, `[source_busy]` or `[profiles_busy]` is not an integrity verdict. `[retry=read]` means wait for the other operation, then verify again. `[retry=review]` means check that Bay's actual journals, selection and import result before previewing again. Never replay a batch blindly.

The same contention tags apply to `checkpoint verify POINT` and `checkpoint verify --all` without conversation flags. Neither requires a conversation key. `--all` also checks undo receipts; success for a single point does not cover the rest of history.

**Test the recovery key before relying on it.** On a stopped Bay, add `--key` to verify the saved conversation, not just its encrypted bytes. Bay authenticates the original workspace, adapter and working directory, then checks the transcript and attachments in memory. It reports only the current and source workspace UUIDs and the counts of verified points and sessions. It does not import, select or launch anything.

```sh
bay checkpoint verify POINT --key "$keys/session"
bay checkpoint verify --all --key "$keys/session"
bay checkpoint verify --all --key "$keys/session" --ancestry --id recovered
```

`--all` checks the entire chosen history, including Restore Undo data. At least one session must exist, and **every** saved session must open with its assigned key and adapter context. A failed check gives no partial success report. If you changed adapters or working directories, run the ordinary keyless `verify --all` for file integrity, then check each session point individually with its original key. Add `--adapter pi --cwd project:/` or `--adapter omp --cwd project:/backend` if the original entry has since changed. `--ancestry` checks the fork’s source history instead of its current saves. None of these checks verifies an independent backup.

**Several generations, same adapter and directory?** Use the exact checkpoint IDs from the chosen history. Assign each older conversation its own key, repeating the file if necessary:

```sh
bay checkpoint verify --all --key "$keys/current" \
  --point-key "$first=$keys/old" --point-key "$second=$keys/old"
```

Add `--ancestry --id recovered` to check an offline fork's source. Bay uses the default file only for unassigned points. It never tries another key after a failure. Each assignment must match one retained conversation; duplicate IDs, unused assignments and an unused default fail the entire check. Do not combine this form with `--include-session` or `--managed-key`. No key is installed and the report contains counts, not file paths.

**Check mixed custody away from the original host.** If some sessions used automatic capture and others used one explicit key, check both separately backed-up keys in one pass without installing either:

```sh
bay checkpoint verify --all --include-session --key "$keys/explicit" --managed-key "$keys/exported"
```

Use the recovery copy from `bay checkpoint key --out` for `--managed-key`. An explicit managed copy never falls back to the local key. Both kinds of session must be present and authenticate; no partial report is printed. Omit `--managed-key` to use local managed custody instead. For a single kind use `--key` alone with the matching recovery copy. Verification does not restore any conversations.

New session saves use a separate object namespace: identical project bytes cannot substitute for a missing encrypted component. Older session points remain readable at their original addresses. Once a new session point is saved, earlier builds cannot manage that history. Keep a verified pre-upgrade export and the matching installation; never downgrade in place.

**Require a specific external key instead.** Stop the Bay. Use `bay entry status` to check which native OMP or Pi conversation is selected. Use `bay entry select UUID` first if necessary. The following strict request refuses a shell entry, VM guest, missing transcript or unsupported format rather than saving a partial result.

```sh
bay keygen "$keys/session"   # once, in a private directory outside Bay and all projects
bay checkpoint create --include-session --key "$keys/session" --name before-edit -n
bay checkpoint create --include-session --key "$keys/session" --name before-edit --confirm PLAN_ID
bay checkpoint list
```

Review the adapter, conversation ID, working directory, sizes, retention and available space. The native transcript can contain sensitive text, including inactive branches. Bay saves the selected conversation and supported attachments, not unrelated conversations, account databases, private settings, other home files or process memory. The native package limit is 16 MiB. Use a separate 32-byte recovery key at an absolute path. Keep a second secure copy. Rotating an archive key does not rotate this key.

**OMP image copies.** Bay includes the referenced attachment once. It skips a PNG, JPEG, GIF or WebP display copy only when its native filename is recognized and its contents match a referenced blob. A changed or unrelated copy blocks capture. Restoring the image does not give a text-only model vision capabilities.

**OMP write history.** If the preview reports `change_journal_bytes`, the encrypted session also contains OMP’s `changes.jsonl` (adapter version 2). It can contain deleted or private file contents. Restore keeps those records beside the **new** conversation, without applying the edits to the project. Keep a matching Bay installation: older readers cannot import version 2. Plain version 1 conversations remain readable.

Bay accepts `Main` records from `write`, `edit` and `ast_edit` under `/work/repo`. Each file needs an initial null base (new file) or a verified copy of the previous text (existing file). Later changes can refer to that file’s previous record, including inline changes made between tool calls, deletion and recreation. Bay checks line ranges separately per file, not the resulting text against OMP’s checksum. Restoring history does **not** restore project files.

**Existing-file history (adapter version 3).** `change_base_count` and `change_base_bytes` show how many unique prior file contents are included and their combined uncompressed size. These can include content that is no longer in your project.

**Large edits (adapter version 4).** OMP can store a large edit or an intervening change separately from the journal. `change_delta_count` and `change_delta_bytes` show the distinct payload count and expanded size. Bay checks every referenced base and delta for native size, checksum, UTF-8 and gzip integrity. It checks each change against the line count at that point in the file’s history, even on a repeated reference. It stores each payload once and restores the original compressed bytes. Use a reader supporting the indicated version. Combined limits: 4,096 distinct payloads, 16 MiB expanded across them, 1 MiB per journal record and 16 MiB for the complete package.

A missing predecessor, invalid range, indirect delta, conflicting use of one key as both base and delta, missing or unrelated change blob, nested agent artifact or unrecognized format blocks the session save. Preserve the complete private home in an encrypted workspace backup instead. An interrupted import can leave a sidecar without a transcript; Bay refuses collisions rather than reusing unknown files. Recover separately in a fresh fork.

Add `--scope paired --quiesced` on both commands to include the authorized original alongside a Draft. Stop external writers first, including for a Live capture (`--quiesced`). A host-only point cannot include a conversation. History marks the resulting point **+ encrypted session**. Normal rolling expiry applies; pin it if needed. Only this component is encrypted: the project history and active application files are not. Extraction, Apply and Git do not include the private component.

```sh
bay restore POINT --session-only --key "$keys/session" -n
bay restore POINT --session-only --key "$keys/session" --confirm PLAN_ID
bay entry select NEW_ID   # optional, after inspecting the recovered conversation
```

Use the same workspace, native adapter and working directory. Restore writes a new plaintext conversation into the private home. It does not overwrite, select or start it. The preview names the new ID. After a lost response check that ID rather than assuming the import failed. The key is not installed in the workspace.

**Occupied or reserved ID.** Repeating the same review can produce the same destination ID. Both preview and confirmation refuse if it is in use. History shows the conflict instead of offering confirmation. Keep the existing journal, recovered note and sidecars. Check `bay entry status --id UUID` for the current selection; it is not a list of imports. Compare the ID with the previous import result and inspect the native journal before selecting it. Occupancy alone proves neither a complete import nor a file restore. For a combined restore, inspect `bay checkpoint receipts --id UUID` and the current files before deciding whether to restore files separately. Use an independent offline fork if the original recovery is incomplete.

For a stopped guest, the refusal shows the guest selection separately from the occupied ID. Inspect its native journal before retrying. Host `entry status` reports guest management, not the guest's selection.

After `bay fork`, use `bay ancestry --id recovered` to find the source point. Preview `bay restore POINT --id recovered --session-only --ancestry --key "$keys/session" -n` and confirm with its own `--confirm PLAN_ID`. This copies only a new conversation into the fork's private home; the offline shell remains the default. Reinstall and approve the harness separately. There is no combined file restore from ancestry.

**Changed the default to a shell or moved to another subfolder?** Save the original adapter and project-relative directory alongside the checkpoint ID. Normally Bay uses the current entry or the fork's archived entry. If that changed, provide both original values on preview and confirmation. For example, for Pi started at the project root:

```sh
bay restore POINT --session-only --adapter pi --cwd project:/ --key "$keys/session" -n
```

Use `--adapter omp --cwd project:/backend` for OMP started under `backend`. Add `--ancestry` for a source checkpoint in a fork. The values must match the encrypted checkpoint exactly; they cannot move the conversation to a new directory, launch a harness or change the entry. These options apply only to session-only recovery.

**Files only** is the default, even for a point with a conversation. For **files and conversation**, replace `--session-only` with `--include-session` on both restore commands. Review all file changes. For Live this replaces the original folder; stop external writers first. For a paired point it restores the Draft, not the host. This is ordered recovery, not an atomic transaction across both directories: the new conversation is imported first and remains available if file restore fails. Re-preview files alone to finish. File Undo does not erase the recovered conversation. An encrypted checkpoint is not a full backup.

### Host and paired checkpoints

`checkpoint create` and `checkpoint reset` bind the selected directories by device and inode as well as content. Swapping in an identical copy with a different identity invalidates approval even when all file hashes, permissions and modification times match. Check your bindings, stop external writers and preview again. These checks do not freeze external editors.

After verifying a new checkpoint, Bay rechecks captured file, link and directory metadata on each selected side before publishing it. A detected change refuses the save without expiring older points. Stop writers, inspect the current files and repeat the preview before retrying. This is a last consistency check, **not** a snapshot: a writer can still race the final pass. Keep both trees quiet until the command returns.

On Linux a temporary inotify queue also watches up to 4,096 directories across the selected trees while capturing. This can catch edits to one side while Bay finishes checking the other. A queued change, watch loss or overflow cancels publication. If watches are unavailable or the tree is larger, Bay still hashes the files and checks metadata before publishing. No watcher persists after the operation, and silence never means the files are unchanged.

In History, **C** names a scoped save. The review shows the selected adapter, conversation ID and inventory, never transcript text. A different selection, journal or included note invalidates that review. When the optional conversation alone would exceed the budget, Bay saves the reviewed files with a `budget` warning if they fit.

**Choose coverage in History.** Stop the Bay, open `bay -i`, press **h**, then **c**. Hover or use **j/k** to compare Workspace, Host and Paired. Workspace saves the current project (the original in Live Mode). Only an exchange-enabled Draft offers separate Host and Paired saves. For original files, stop outside writers and confirm the path first. For a managed OMP or Pi entry choose whether to include the selected session if available, or choose **Files only** for this point. Host-only never includes a conversation. Review expiry and space, then press **Y** on the final page. Esc cancels. Check the new row for conversation coverage or a warning.

For the same reviewed workspace capture without a conversation, use `bay checkpoint create --scope workspace --files-only -n`, then repeat with `--confirm PLAN_ID` instead of `-n`. Live also requires `--quiesced`. `--files-only` works on paired saves too. It does not remove project files that contain sensitive data or change automatic capture preferences. For strict conversation capture use `--include-session --key KEY`.

**Before saving Host or Paired**, read `storage` and `retention` in the preview. `expiring` lists the rolling IDs the count limit would remove. A byte budget can remove more once the new data is known. Free bytes and inodes describe the host history store, not a guarantee that the capture fits. Confirming a low-space preview means **Save anyway**. Crossing the warning threshold invalidates the preview. A confirmation never overrides the hard reserve. Bay repeats the warning on stderr if space is still low after saving.

**Save only the original.** Stop the exchange-enabled Draft and external writers. To preserve the authorized host project without capturing the private copy, review the path and use the plan ID from the first command:

```sh
bay checkpoint create --scope host --quiesced --name before-import -n
bay checkpoint create --scope host --quiesced --name before-import --confirm PLAN_ID
bay checkpoint diff origin POINT --host
bay checkpoint extract POINT --out NEW_DIRECTORY --host
```

This is one rolling manual point, including ignored files and Git metadata. It never changes protection, transfers files or captures the private home. `coverage: "host"` has a host digest and a null workspace digest. Workspace Restore, Apply from this point, file sharing, paired comparison and extraction without `--host` refuse rather than substitute one side for the other. Use an earlier paired or host point for comparison when Beginning lacks a host component. Host-only points require the newer history reader; keep a verified independent backup before upgrading.

**Save both sides without merging.** Stop the exchange-enabled Draft and all external writers. `--quiesced` confirms they are stopped; Bay cannot pause unrelated host editors. Review the host path before confirming. Both complete project trees include Git data, ignored files and any secrets in them. Neither includes the private home.

```sh
bay checkpoint create --scope paired --quiesced --name before-review -n
bay checkpoint create --scope paired --quiesced --name before-review --confirm PLAN_ID
```

One rolling checkpoint records both trees and the comparison baseline's generation and digest. The trees may differ. Nothing is copied between them and protection does not move. Extract the Draft with `bay checkpoint extract POINT --out NEW_DIRECTORY` and the original with `--host` into another directory. The baseline digest identifies the comparison state; extraction does not roll back the exchange journal. If files or history change, preview again.

**Start a new history** only if you want to discard all retained checkpoints, including the protected one. Stop the Bay and external writers first. `bay checkpoint reset -n` lists the retiring timeline, changes since the newest retained **workspace** component and any separate host capture. A newer host-only save is not a Draft baseline. The byte estimate excludes objects reused by the new Beginning and Undo receipts; it is not a prediction of free disk space. Pinned saves block reset.

Use `bay export` first to keep a backup. `bay checkpoint reset` in a terminal asks you to type `reset`; Enter cancels. Without a terminal it only previews. `bay checkpoint reset --confirm REVIEW_ID` executes the reviewed replacement. Bay protects current files, not the last checkpoint. Host and Draft may differ: neither overwrites the other. Changed history or changed contents on either side invalidate approval.

**Reset from History.** In `bay -i`, stop the Bay and press **h → Z**. This covers **all** checkpoints, not just the highlighted point or visible filter. For an original folder, confirm external writers have stopped before reading it. Page through the retiring timeline, current changes, receipt limitations and replacement conversation coverage. **Y** on the last page opens a separate prompt. Only typing `reset` and pressing Enter replaces history. Esc cancels. If another terminal saved work or edited a reviewed file, reopen the review. After an interrupted response, reload History and verify the protected Beginning before taking further action.

**Keep a conversation through reset.** Check `bay entry status`, then review the retiring checkpoints and selected conversation. The encrypted variant always requires a separate confirmation.

```sh
bay checkpoint reset --include-session --key "$keys/session" --quiesced -n
bay checkpoint reset --include-session --key "$keys/session" --quiesced --confirm PLAN_ID
bay restore origin --session-only --key "$keys/session" -n
```

The protected Beginning contains current files and the selected OMP or Pi conversation. A bound Draft needs authorized paired capture. Ordinary reset follows the current conversation settings and uses the managed key. Both variants retire historical copies but leave active transcripts in place. A changed conversation or private note invalidates an earlier managed reset approval.

**Recover files from a retired history.** Reset preserves restore receipts, not every old checkpoint. `bay checkpoint receipts` lists their IDs. `bay checkpoint extract RECEIPT_ID --out NEW_DIRECTORY --receipt` extracts the complete workspace as it was immediately before that restore, including Git metadata. Use an absolute new path under a private directory outside Bay and the original. Review the files separately: the old receipt cannot authorize in-place Undo in the new history.

Reset checks the extraction data before retiring history. Missing or damaged receipt data blocks replacement. **New Beginning protected. Cleanup pending** means the replacement already committed. Don’t reset again. Fix the storage problem, then run `bay checkpoint list` and `bay checkpoint verify --all` while stopped.

After Reset, read the new history ID alongside `origin`. The receipt shows the number of retained restore receipts and the change in **history allocation** measured under the history lock. A negative number means fewer allocated bytes; a positive number means the new history took more. This counts shared filesystem blocks as reported for these files, not the change in free space. `bay -i` shows the signed change in History. With `--include-session`, the receipt goes to stderr so stdout remains `origin`. An unknown measurement does not undo Reset. Check `bay checkpoint usage` for the current allocation.

The host-owned `$BAY_HOME/workspaces/UUID/bay.toml` is the candidate, not the approved lock. Edit existing sections rather than duplicating tables. Review with `bay config refresh -n`, then use `bay config refresh --confirm REVIEW_ID`. Changing the candidate invalidates an earlier review.

**Why did this setting win?** On a stopped Bay, `bay config explain` prints approved TOML. `bay config explain --sources` compares active and candidate policy in JSON. Read `candidate_sources` for the winning input: built-in, registry `defaults.toml`, an exact profile revision, or the host-owned workspace `bay.toml`. Later profiles override earlier ones. Entry replaces the entire previous entry, so an omitted command does not leak through. A trigger attributed to `checkpoints.frequency` follows that preset unless explicitly overridden.

**Approved versus proposed.** `active_sources` records the winning policy sources at enrollment or the last approved refresh. `candidate_sources` reports today’s inputs. For one field, compare `active_source` with `source`. A change of winner can mark settings pending even if the value is unchanged. Changes to a hidden default are not a change of winner. This is a record of effective values and sources, not a copy of every defaults file. `pending` compares the full configuration, not just the displayed sections. Reading it never approves, installs or launches anything.

An older lock without provenance reports `active_sources: null`. Bay does not guess the original sources or rewrite the lock on discovery. Use individual `config refresh -n` and confirm after review to begin recording them. If an input is malformed or missing, plain `bay config explain` still prints the approved lock. `[origins]` is reserved for the lock; a project file named `bay.toml` is never a policy source. A migration records its forced offline setting as a workspace override. A recovery fork records the new offline preferences, not the source computer’s authority. Older previews can reject new locks; keep registries separate and use the [rollback procedure](#rehearse-an-upgrade-and-rollback).

For one field, run `bay config explain checkpoints.retain`. Compare `active` with `candidate`; `layers` lists explicit values from lowest to highest precedence, discarding replaced sections. If a workspace override hides an earlier value, `without_override` shows that source and value. For a checkpoint trigger without an earlier override, it shows the selected frequency’s behavior. `null` means no individual fallback is shown, not permission to remove a required field. Entry and barrier selections must be reviewed as a unit. Use `bay config refresh -n` after editing to see the full adoption impact.

For example, `bay config explain lifecycle.empty_grace_seconds` shows the delay in seconds, including a preset-derived value. Removing a local zero exposes a lower explicit duration first; only when no duration remains does the preset supply the delay. `without_override` also reports built-in fallbacks for the preset, detach behavior, idle timeout, checkpoint timer and pinning. This explains one field, not whether shutdown is active: check `candidate_shutdown` in `--sources` for that.

**What would start if I removed this whole section?** In a private host terminal, run `bay config explain entry` or `bay config explain barrier`. Compare `active` and `candidate` with `without_override.value`, the lower layers without the workspace section. `without_override` is `null` when there's no local section to remove. Check `sources` inside it for each field. Entry shows configured `argv` and `cwd` plus the base command and directory inside the Bay, before any resume arguments. A local shell can hide a profile command; a Process choice can hide an image. This output may reveal command arguments. It's an inheritance preview only: no tools launch, no images are opened, and compatibility with other settings is not established. Use a reviewed migration for barrier changes.

`migration_required` compares the **current proposal** to the approved barrier and image, not the hypothetical fallback. If true, the proposal is shown without validating it for launch. A shell at the project root uses `/bin/sh` on either VM and `/bin/bash -i` on Process, Container or gVisor. In a microVM, manual entry (`none`) and a shell configured with a subdirectory use `/bin/sh -i`. Removing only `[entry]` keeps the proposed barrier.

`bay status` and `bay plan` compare the approved settings with the current defaults, profile revisions and workspace overrides. `settings_review` is `current`, `pending`, `unavailable` if Bay cannot evaluate the candidate, or `interrupted` during an incomplete adoption. Only `current` clears `settings_pending`. Entry and network still describe the approved lock. Run `bay config refresh -n` to inspect changes or diagnose an invalid candidate; checking status never installs profile files.

**Which global file did I approve?** Enrollment and `bay -i` → Settings show its SHA-256. Compare `active.defaults_sha256` with `candidate.defaults_sha256` in `bay config explain --sources`. The lock keeps the resolved settings and a fingerprint of the exact global file, not its comments or overridden commands. A comment-only edit changes that fingerprint and expires a pending refresh approval. Use `bay config refresh -n` to compare, then confirm separately in each Bay that should adopt the revision. A null active fingerprint means no recorded file (including older locks); a null candidate means the file is absent. Keep the file separately to reuse the original defaults on another machine.

An absent `$BAY_HOME/defaults.toml` means no global overrides. A symbolic link, even one whose target is missing, is **not** an absent file. Enrollment and refresh refuse it. Restore a private regular file or remove the link deliberately, then review again. Existing Bays retain their approved settings.

**After an interrupted settings update**, keep the workspace stopped. Run `bay config recover --id UUID -n`. Check which generation will remain, then use `bay config recover --id UUID --confirm PLAN_ID`. If the previous profile set is still installed, Bay rolls back unfinished managed writes and keeps the current approved settings. If the new profile set committed first, Bay finishes the previously approved generation. If both locks already committed, recovery verifies them and clears the interruption. It never starts a terminal or silently follows today's profile channel. Newer edits still need review. For an old preview with only a review hash, Bay may require the exact original inputs. Never delete the recovery files. Preserve conflicting private edits separately before retrying.

If `lower_retention_next_save` is present, review `expiring`, the encrypted session subset and the byte budget. No checkpoint expires during recovery. Changes to the rolling queue, pins or budget invalidate confirmation of a lower limit. Recovery refuses an unknown home ledger, conflicting managed edits or changed rollback decisions. A missing ledger is not proof that the last profile was removed.

`bay -i` shows preference status for the selected workspace. When opening a stopped Process or container workspace interactively, `bay` offers **review** if settings changed. Enter keeps the old approved settings for now. Type `review` to see both versions and profile file changes, then `adopt` to approve that exact version. `cancel` exits without opening. Reattaching does not prompt or replace running settings. `bay shell` bypasses the offer, not the approved policy.

Missed a change while Bay was stopped? The next check compares current revisions, without replaying intermediate ones. If the profile catalog is unavailable, a cold Process launch can still use intact approved local copies. A missing or edited managed file **inside** the Bay is different: preserve the private changes separately and repair the approved copy before opening. A conflicting preview gives no review ID. A conflict discovered at confirmation leaves the prior lock and private edits intact without starting an update.

### Repair a managed file without adopting a newer profile

On a stopped, host-managed workspace, use the **destination relative to the private home**, not a host source path. This command is newer than the frozen D6 kit.

To see **all** managed destinations in one pass, run `bay profile status --files --id "$id"` in a private host terminal. Read `managed` in the JSON result: `verified`, `missing`, `content`, `permissions` or `content_and_permissions` compare each private copy with the installed revision. `unavailable` means Bay could not safely check that path (for example a link); investigate before repairing. A successful report does not mean every row verified. No seed files, file contents or private hashes are reported. This check neither follows channel updates nor repairs anything.

`bay status` shows the first managed-file conflict and a preview command. In `bay -i`, **p** (Next open) and **i** (Settings) direct you to that private host command without displaying filenames. `bay plan` distinguishes `managed_files: verified`, `conflict` (with `managed_conflict`), `unavailable` and `not_checked` (including running or guest-owned workspaces). This check is independent of `settings_review`: preferences can be current while an edited file blocks opening. Resolve an interrupted exchange first. A pending settings change is not a repair. Use `./` before names that resemble options, such as `./--id`.

```sh
bay profile repair .vimrc --id "$id" -n
bay profile repair .vimrc --id "$id" --confirm "$plan_id"
bay config refresh --id "$id" -n  # separate review of newer settings, if wanted
```

Check `profile`, `target` and `preserved` before confirming. Bay uses the installed, approved revision even if the catalog or original source is unavailable. A missing file has `preserved: null`. For a changed file, Bay saves its bytes first at `$BAY_HOME/workspaces/<UUID>/profile-recovery/<number>` (the `preserved` path relative to the workspace record). This is a **plaintext**, owner-only host file outside the agent home, checkpoints and workspace exports. Treat it as potentially sensitive. Keep a separate secure copy before retiring the workspace if you need those edits.

Only the listed file is restored, with mode `0400`. Seed files, links, unsafe files, unknown targets and mismatched locks are refused. No change to the host source, profile channel, settings or history. Repeat for each conflict. If interrupted, preview again: existing recovery copies are never overwritten, and a fresh review may save another copy. If the target already matches, there is nothing to repair. For interrupted **settings adoption**, use `bay config recover -n` instead.

### Import a curated directory

Prepare a standalone directory containing only reviewed, nonsecret files. Never point this at your home or a login directory. Use `--to` for a destination prefix under the private home, or omit it to preserve paths. Overrides are exact source-relative files.

```sh
bay profile diff-tree --channel daily --mode managed --seed .vimrc "$lab/curated"
bay profile publish --channel daily --approve-scope "$scope"
bay config refresh --id demo -n
```

Review the diff before using its scope digest. Managed files follow approved updates; seeds initialize private files without replacing later user edits. Importing is a snapshot, not a watcher. Repeat the review after edits; removing a file from the input does not remove a previous mapping. Review adoption separately for an existing follower.

**Follow several files as one update.** After publishing the curated directory, list only the managed files you want Bay to check. Repeat `--to PREFIX` if the import used a destination prefix. Each `--file` is relative to the curated directory, not to your home.

```sh
bay profile track-tree --channel daily --file editor/init.vim --file skills/review.md "$lab/curated" -n
bay profile track-tree --channel daily --file editor/init.vim --file skills/review.md "$lab/curated" --confirm "$tracking_review"
bay profile update --channel daily -n
bay profile update --channel daily --confirm "$publication_review"
bay config refresh --id demo -n
```

Only track a dedicated nonsecret directory. Keep sealed inputs and keys outside the **entire** directory. Bay checks the named files, not their siblings. Adding a new file does not expand the selection. Seeds cannot be tracked. A missing, linked or unsafe file blocks the whole update; no other file advances on its own. Review publication after an edit, then approve adoption in each Bay or an opted-in follower group. `watch` and `untrack` below apply to the selection as a unit. To change the selection, untrack first.

### Follow a host file without mounting it

Use one local channel per tracked file. Start with a reviewed, ordinary UTF-8 configuration file, not an account file. The following example assumes `$lab/editor` already exists. Inspect the diff and use its last digest for `published`. Never use a project-controlled source for startup files.

```sh
bay profile diff-file --channel editor --mode managed --to .vimrc "$lab/editor"
bay profile publish --channel editor --approve-scope "$published"
bay profile track --channel editor --to .vimrc "$lab/editor" -n
bay profile track --channel editor --to .vimrc "$lab/editor" --confirm "$tracking_review"
bay enroll demo --empty --profile editor --network off
```

Tracking authorizes **reading only that absolute path** for comparison. The filename, contents and destination must match an existing managed mapping. Signed channels, seeds, symlinks and multiply linked files aren't eligible. The binding stays in the host catalog, not in a workspace backup. A missing source never removes the installed copy.

`bay status demo`, `bay plan demo` (`source_notices`) and a cold interactive open check for drift. Pinned revisions don't follow changes. For continuous notifications run `bay profile watch --channel editor` in a host terminal. It checks every five seconds, prints only channel and state transitions, and exits on Ctrl-C or when untracked. It doesn't wake a Bay. No watcher is needed to catch changes at next open.

In `bay -i`, press **i** or enter `settings` in plain mode. **Approved profiles** shows each revision in application order. **Following** checks a channel for updates; **pinned** stays on the selected revision. A **Host check** notice can appear before publication, even with no pending settings. After publication, compare the approved and proposed revision digests before reviewing adoption. Opening Settings does not publish or install anything.

For one redacted report, use `bay profile watch --channel editor --channel daily --once`. Bay prints each selected channel in order, even if another is unavailable. Unavailable sources give a nonzero exit after the report. Changed files or untracked channels are not errors. Omit `--once` for continuous monitoring. When a poll finds a channel untracked, the watcher drops just that channel and exits when none remain. Restart it to monitor a dropped channel again. If you untrack and rebind between polls, the watcher can see the new binding without noticing the gap. Choose `--once` or `--desktop`, not both.

**Which files changed?** In a private host terminal, add `--files` to `--once`. For example, `bay profile watch --channel daily --once --files` shows the published and candidate revision hashes, changed destinations relative to the private home, and old and new byte counts. Equal sizes can still mean changed content. No host source paths or file contents are printed. An unavailable selection shows no partial file list. This compares sources to the published channel, not a Bay's installed revision. Use `bay profile update --channel daily -n` for the full private review before publishing.

For an optional desktop alert use `bay profile watch --channel editor --desktop`. On Linux this needs `/usr/bin/gdbus`, an explicit local Unix session bus and a desktop notification service. Alerts may appear on a lock screen. They distinguish a change from an unavailable source but omit channel, workspace, paths, content and errors. Repeated edits while already changed do not repeat the alert. If delivery fails the terminal watcher continues. There is no background service or automatic approval.

After editing the source, review and publish the exact new bytes, then review adoption in each stopped Bay. The two approvals are independent. Publication alone changes neither a running session nor its next approved entry. A later edit requires another publication review.

```sh
bay profile update --channel editor -n
bay profile update --channel editor --confirm "$publication_review"
bay config refresh --id demo -n
bay config refresh --id demo --confirm "$adoption_review"
```

To stop monitoring, run `bay profile untrack --channel editor -n` and repeat with `--confirm REVIEW_ID` instead of `-n`. This works even after the source disappears. It preserves published revisions and private copies. To move the source, untrack first, then review the new binding.

**One approval for selected followers.** Individual review is the default. To participate, add `[updates]` with `approval = "followers"` to each host-managed `bay.toml` or its reviewed profile settings and approve that change individually. Override with `approval = "individual"`. Participation never installs future updates automatically.

Use `bay config explain updates.approval` to check the approved rule, proposed rule and what removing a local override would restore. If Bay cannot read the proposal, **i** in the library or `settings` in plain mode still shows verified approved values. **Approved only** means comparison failed, not that the files agree. Run the displayed `bay config explain --id UUID --sources` in a private host shell for diagnostics, repair the inputs, then review again.

```sh
bay profile refresh --followers team --dry-run
bay profile refresh --followers team --confirm REVIEW_ID
```

Use the channel name, not a digest. Review the printed UUIDs, destinations, text and exclusions. This operation only updates existing managed `.txt` data mappings in stopped non-VM Drafts. Never use those files as programs. Startup files, changed settings, new destinations, seed files, diverged copies, pinned revisions and unrelated changes need separate review. A changed eligible set or revision invalidates confirmation. Each installation rechecks its own lock and managed files; a late failure is reported separately and does not roll back other completed recipients. Preview again before retrying.

```toml
[checkpoints]
frequency = "minimal"
retain = 3
interval_minutes = 0

[lifecycle]
on_detach = "keep"
on_empty = "stop"
idle_shutdown_minutes = 0
```

Minimal saves before normal stop. Manual disables that automatic trigger. Balanced adds pre-write captures; frequent also captures opening, reattachment and handoff. Optional overrides include `on_open`, `on_stop` and `on_handoff`. Use `retain = "all"` for unlimited history. Protected and pinned points are separate. Idle shutdown concerns empty runtimes, not a quiet detached build. Process Drafts share host memory and filesystem capacity; checkpoint retention is not a RAM limit.

For a microVM or full VM, `on_open` captures the cold files after the guest accepts its seed and before it receives write authority. A missing image or failed seed does not consume a rolling checkpoint slot. Reattaching to an already active disk is not another cold open.

**Verified-empty grace.** In `[lifecycle]`, set `empty_grace_seconds = 30` to wait 30 continuously observed empty seconds before automatic Stop. The standalone default is zero. The optional `empty_preset = "gentrix"` selects 600 seconds when no explicit duration was approved. It is a host setting, not a client override. Explicit seconds (including zero) take precedence. Only whole seconds from 0 to 31,536,000 are accepted. `on_empty = "keep"` disables this rule. A separate idle rule may still apply. VM providers reject nonzero grace.

Press **i** in the library or type `settings` in the plain console to compare approved and proposed behavior after verified empty. `bay config explain --sources` reports `active_shutdown` and `candidate_shutdown`. A null `effective_seconds` means the empty rule is inactive, not immediate Stop. Check `inactive_reason`: `on_empty=keep` still allows a separate idle timeout; `guest_managed` means the host does not monitor the VM for empty workloads. A change to the preset alone cannot override an explicit duration. Review pending changes before adopting them; inspecting them never starts a countdown.

`bay plan` shows `lifecycle` with preset, source and effective delay. `bay terminals` includes `shutdown` with the run epoch, reason, remaining seconds or null, and interruption status. An empty `bay start` does not arm the empty rule. Closing a tab or detaching does not stop a quiet program. Only the last workload exiting and a verified empty workload cgroup start the countdown. New work cancels it. A long monitoring gap, detected suspend or unavailable occupancy evidence cancels automatic shutdown until fresh work. A failed pre-stop save leaves the supervisor available for repair and explicit Stop.

`bay -i` refreshes the local inventory on focus and every five seconds. It keeps your search and selection by ID, freezes confirmation details during review and blocks actions on stale or missing selections. Use **R** to refresh manually.

In the dashboard and History, a reported focus loss, resize or bracketed paste cancels a pending confirmation. Return to the terminal and review again. Bay also rechecks the terminal size when you press the confirmation key. Terminals that don't report focus changes or mark pasted text cannot distinguish those events from ordinary typing.

Before deleting a local retention override, run `bay config explain checkpoints.retain`. Under `lower_retention_next_save`, compare the current proposal (`candidate`) with removing the setting (`without_override`). Each reduction from the approved limit lists the expiring checkpoints, the subset with encrypted conversations and the byte budget. `null` means no reduction to preview, not that future saves can never expire points. Fix an invalid inherited value before removing the override. Explanation does not adopt settings or expire checkpoints.

In **Settings** (`i` in the library or `settings` in plain mode), a proposed reduction of the rolling count shows how many checkpoints would expire on the next ordinary save, including how many contain encrypted conversations. No labels, checkpoint IDs or transcripts appear in this warning. A busy or unsettled history means **Expiry not checked**, not zero. Reopen Settings to refresh the estimate.

Before lowering `retain`, run `bay config refresh -n` in a private terminal or choose **review** on cold open. For each checkpoint at risk, Bay shows the ID, cause, workspace/host/paired coverage, encrypted conversation marker and any label. Labels are escaped, including `:` as `\x3a`. These points expire on the next ordinary save, not on adoption. Cancel and pin any you need. If the list or byte budget changes, review again. A byte budget may remove additional rolling points once the size of the new save is known.

From the host, use `bay stop --checkpoint` or **C** in `bay -i` to request one stop checkpoint even under Manual. A successful explicit save appears as `cause: stop`, `reason: operator`, `explicit_stop: true`. It never adds a second manual point. A failed capture does not silently become a successful Stop. Repair unsupported files and retry. For a stopped Bay use `bay checkpoint` instead. Independent legacy VM registrations do not support this flag.

**Did Stop finish?** For Process, Container and gVisor, Bay sends Stop once to the selected run. If the connection breaks, Bay checks for that request’s completion receipt, a retired workload and the matching latest checkpoint when required. It never replays the save. **Already stopped by empty** means the last shell exited first: the ID shown belongs to automatic Stop, not your explicit request. **Stop unconfirmed** means Bay lacks proof. Check `bay status` and `bay checkpoint list --latest` before doing anything else. A checkpoint error with a still-running workspace is different: fix the cause and review a fresh Stop. A receipt describes a past operation, not edits made afterward.

In `bay -i`, **S** previews the configured Stop behavior, **C** requests one Stop checkpoint and **c** saves without stopping. The confirmation estimates which rolling checkpoint would expire by count, or shows the number and oldest ID when several would expire. Protected and pinned points do not count. A byte budget may expire more points. If a timer or another terminal changes the rolling history while you review it, Bay refuses the stale save or checkpointed Stop. Review again, or pin important points in History first.

### Actions and Resources

In scrollable read-only panels such as **?** (Keys) and **p** (Next open), wheel over the text or use **j/k**, arrows, Page Up/Down and Home/End. Clicking does not activate anything. **Esc** returns. Below 40×7, enlarge the pane to continue.

If your multiplexer hides window titles, use `bay status --id UUID --compact` in a trusted host pane for a one-line indicator such as `amber / Draft | process | detached`. `LIVE` means edits reach the original immediately. Add `--git` for a local observation, not a fetch. Bind the command to the UUID, not the mutable name, and treat the output as text, never a shell command. It doesn't attach a client, prove pane ownership or approve an operation.

For a trusted status integration, `bay status --id UUID --compact --json` returns a schema-1 snapshot: `workspace_id`, generation, name, mode (`original` or `copy`), barrier, phase, settings review and attention. Unlike full status it excludes launch arguments, host paths, account references and the owner record. The name is still visible. `attention` flags unknown state, pending or unavailable settings, or an exchange blocking a stopped workspace. It is not proof that Open will succeed.

Git is opt-in. With `--git`, check `git_state` before using `git`: only `observed` carries a report. `not_requested`, `guest_custody` and `unavailable` mean no observation, not a clean tree. Check `kind` before interpreting `dirty`, and use `ahead` and `behind` only for `tracking: "tracked"`. `source: "local"` uses local references. If guest custody changes during inspection, discard the failed snapshot and refresh. Recheck identity and freshness before acting; this snapshot does not authorize input or focus.

A trusted launcher with a dedicated terminal can pass `bay open --id UUID --expect OWNER GENERATION` as separate arguments. Use the owner from the original registry binding and the generation from the selected status observation. Do not rediscover them from the destination at launch. Review the name, full UUID, mode, barrier, network and entry in the terminal. Type `open` to resume or start with the already approved settings, or press Enter to cancel. This form does not offer to adopt pending preferences. Use ordinary `bay open` to review those. Renames, changed settings and a replaced workspace during review require a new selection. A label is never a launch instruction or proof that an existing pane belongs to you.

**Herdr 0.9.5 on Linux.** Start in the [trusted operator's own terminal and Herdr session](../operator-boundaries.md#before-opening-a-rust-bay-from-herdr). The socket check verifies the host UID, not the person at the keyboard. A separate tab cannot isolate an unrestricted agent under that same account. Supply the private socket and Herdr workspace ID (such as `w1`, **not** a Bay UUID). To choose Bays without typing their IDs:

```sh
bay -i --herdr-socket "$HERDR_SOCKET_PATH" --herdr-workspace "$HERDR_WORKSPACE_ID"
```

Select a Bay, press **:** and search `herdr`. Check the displayed name, mode and target.

- **H · Open in Herdr** creates and focuses a new tab after review. The new tab still requires `open` to enter. Press Enter there to cancel without starting a workspace.
- **F · Focus existing pane** selects the last matching registered pane. It sends no keys and never creates a replacement. A registration is not proof the pane is still usable; Bay checks the pane on confirmation.
- Review the destination socket, Herdr workspace and, for Focus, tab and pane. Page Down through short reviews; **y** confirms only on the final page. Esc, resizing or losing focus cancels. After a server restart, reopen the dashboard with a newly trusted target.

**Alternative targets.** Choose exactly one private server at dashboard startup. For example, use the session ID `'$0'` literally, not the shell's `$0` or the tmux session name:

```sh
bay -i --tmux-socket "$private_tmux_socket" --tmux-session '$0'
bay -i --zellij-socket "$private_zellij_socket"
```

Search `tmux` or `Zellij` instead of `herdr`. **H** creates a tmux window or Zellij tab for separate `open` approval. **F** focuses the reviewed registration without entering text. The review shows the client executable and socket. Use `--mux-bin /absolute/trusted/client` for a client outside `/usr/bin`. This runs host code even to inspect the target; never select a project-provided binary. Use one attached client, an ungrouped tmux session or a dedicated Zellij server, and avoid simultaneous layout edits. Restart the dashboard if the socket or client changes.

Without a target the actions are disabled. A missing server doesn't prevent ordinary dashboard use. Plain mode remains read-only. The dashboard never chooses a server from ambient settings.

For a standalone launcher, take the UUID and generation from `bay status --compact --json --id NAME`, and the owner from `bay owner`. Review these values before passing them to an integration.

```sh
bay herdr new --socket "$HERDR_SOCKET_PATH" --workspace "$HERDR_WORKSPACE_ID" \
  --id "$id" --expect "$owner" "$generation"
bay herdr focus --socket "$HERDR_SOCKET_PATH" --workspace "$HERDR_WORKSPACE_ID" \
  --id "$id" --expect "$owner" "$generation"
```

`new` creates a fresh **tab** with a mode label. Inside it, check the Bay, mode, network and entry, then type `open` or press Enter to cancel. This is the same review as pinned `bay open`. No existing tab is replaced. `focus` selects the last registered **pane** for this workspace and Bay, even after a manual tab rename. Bay checks the server, launch arguments, tab, pane and terminal. A closed, moved, split or stale view can require another `new`; focus does not create a replacement. The [socket API](https://herdr.dev/tui/docs/socket-api/) does not offer an atomic compare-and-focus. Avoid rearranging tabs during focus; if the result is ambiguous, check the visible selection before typing.

Only opt in on a trusted local server with a private socket directory. No ambient session lookup, pane output inspection or command typing. No automatic server startup. Herdr controls the terminal and may persist its layout; a launch request or a focused tab does not prove that the user accepted or started a Bay. The [isolated rehearsal](../../scripts/rust-herdr.py) uses `pyte`, a disposable registry and a private Herdr server.

**Label-only alternative.** For a new Herdr tab, supply a name once at creation. This opens a labeled host tab, **not** a confined shell. Run `bay open --id UUID` there before starting an agent.

```sh
label=$(bay status --id "$id" --tab-label) &&
  herdr --session "$session" tab create --workspace "$workspace" --label "$label" --focus
```

`--tab-label` prints only the name and mode, for example `amber / Draft`. It does not contact Herdr or change an existing label. Manual renames stay yours. Treat this as a snapshot: after a Bay rename or mode change recheck `--compact`. In an existing pane use that indicator rather than replacing a borrowed label.

**tmux on Linux.** Opt in with an existing, trusted, ungrouped server session with one attached client. Use the absolute socket path in its private directory and numeric session ID (quote the `$`). In your intended tmux client, `tmux display-message -p '#{socket_path} #{session_id}'` shows both. Use a reviewed workspace UUID, registry owner and generation, not a window label.

```sh
bay tmux new --socket "$socket" --session '$0' --id "$id" --expect "$owner" "$generation"
bay tmux focus --socket "$socket" --session '$0' --id "$id" --expect "$owner" "$generation"
```

`new` adds a dedicated window. Its pane runs `bay open` directly and still requires you to type `open` there. Enter alone cancels. Focus is not launch approval. A failed request can leave a review window: inspect the session before creating another. No shell fallback or keystrokes from Bay. Manual label changes are preserved.

`focus` selects only the latest registered window for that socket, session and workspace. It cannot reattach a closed pane. Splitting, linking, replacing the pane, restarting tmux or changing the approved generation invalidates focus. After **Ctrl-]**, use `new` to review another attachment; closing a window is not Stop. Requires `/usr/bin/timeout` and `/usr/bin/tmux` or an explicit `--bin /trusted/path/to/tmux`. Only use a server and configuration you trust. The server controls the child environment and window hooks. The optional [private PTY drill](../../scripts/rust-tmux.py) uses a disposable socket, not your active server.

**Zellij 0.46.1 on Linux.** Use a dedicated local session with one interactive client. Zellij routes actions to the last person who typed. Use your intended client first, then pass the absolute path of that server's socket, **not** its display name. If you don't know the socket, use `bay open` in your existing pane instead of guessing.

```sh
bay zellij new --socket "$socket" --id "$id" --expect "$owner" "$generation"
bay zellij focus --socket "$socket" --id "$id" --expect "$owner" "$generation"
```

`new` opens a fresh single-pane tab for the same `open` review. `focus` requires the registered Bay process to still be alive. It checks tab metadata for other interactive clients, split or floating companions and synchronized input. Keep the session private: passive viewers can still see the screen. Zellij cannot lock the layout across these checks. Don't move panes or change clients during selection. Inspect the selected tab before typing, especially after an error. A restored layout cannot authorize a new entry. After closing, detaching or restarting, use `new`.

The adapter runs `/usr/bin/zellij` (or `--bin /trusted/path/to/zellij`) with `/usr/bin/timeout` and a temporary private directory containing a hard link to just the selected socket. This avoids normal CLI discovery of unrelated sessions. The socket directory must be private, writable and support hard links and file creation timestamps. Long Unix socket paths can prevent launch. No fallback to an ambient server. The [private PTY rehearsal](../../scripts/rust-zellij.py) covers two clients on the same and different tabs, input synchronization, duplicate labels, cancellation, detach and restart.

In `bay -i`, press **:** to search actions instead of memorizing shortcuts. Focus an action to see its effect. **Enter** uses the same permission checks and reviews as its shortcut; **Esc** cancels. On a short terminal, enlarge the pane before attempting a write.

Press **z** to inspect the selected workspace. `bay resources NAME` prints one observation; `bay resources NAME --json` is the versioned read-only form. Neither starts the workspace. A stopped Bay has no live scope. Unavailable or missing readings are not zero. A private-kernel guest isn't a Process scope.

- **Run** covers the supervised Linux cgroup, not a guessed sum of processes. CPU 100% means one core. **Host** CPU 100% means the whole machine. The first sample has no rates. Counter resets, long gaps and new runs require a fresh baseline.
- While a `bay exec` or execution-adapter batch is running, `bay resources NAME` and a pinned `resources_v1` reader can observe its scope without opening a terminal. Look for a new run epoch, not an attachable primary. A batch can finish between requests. Counts are processes and threads, not a count of agents. The separate broker traffic panel covers terminal-supervised runs only.
- Charged RAM includes more than anonymous memory. File cache and swap are separate readings, not allocations to add to the charge. Local caps are not reservations. Parent scopes and host pressure can constrain an unlimited child. PSI shows the percentage of time at least one task stalled over the 10-second averaging window.
- Each active supervisor samples on request at most once per second across viewers. There is no background metrics task. The viewer keeps up to one minute of observations. **Left/Right** browse them, **j/k** scroll, **Space** freezes or resumes this view without pausing work. **R** asks for the latest reading. **Esc** returns. Suspended or unfocused views don't poll. A previous reading more than two seconds old is stale, not a live estimate.
- **t** toggles trends and values. Each column is one second, newest at the right of the full minute. Narrow panes follow the **^** cursor. `_` is measured zero; `?` means no reading. Levels 1–9 are relative to each row's own one-minute peak. Compare the numeric values, not levels across rows. **Left/Right** freeze and move through actual readings, skipping gaps. In `bay -i --plain`, type `resources` to request a single text reading without a timer.
- **p** compares CPU, RAM and I/O pressure for the run and host at the same cursor. Each sample is a 10-second moving average of time with at least one task stalled, not utilization. For example, high host CPU usage with little run CPU pressure means little observed waiting for CPU in this run. Compare percentages, not plot heights. **p** again returns to values; **t** goes directly to usage trends. Both keep the selected time.
- Below 50×8 the inspector stops sampling until it can display the readings again. Enlarge the pane to resume or press **Esc** to return. Freezing the view never suspends the workload.
- The stream excludes commands, file paths, transcripts and destinations. It doesn't estimate reclaimable space or count total network traffic. Check storage separately on demand.

**Broker traffic:** press **b** in Resources, type `traffic` in the plain console or run `bay resources NAME --traffic [--json]`. This separate snapshot counts bytes the current broker read from and wrote to workspace sockets, including HTTP headers, incomplete requests and refusals. It does not measure Internet traffic, upstream delivery, model tokens or costs. No addresses, request text or account labels appear. Compare readings only within the same `run_epoch`. Two reads within a second may share a sample. Closing the panel does not reset the counters; a new run does. The panel takes a new reading even when the main chart is frozen.

A stopped workspace, network-off run, unsupported VM or unavailable supervisor has no observed totals. Only an `observed` result can report zero bytes. The regular `resources_v1` adapter remains unchanged.

**Work and recovery:** press **w** in Resources, type `recovery` in the plain console or run `bay resources NAME --recovery [--json]`. This is a fresh inspection, not a replay of the frozen chart. It shows primary control, viewers and attached vs total extra shells separately from the latest retained and protected checkpoint IDs. A detached primary can still be working. Checkpoint IDs come from the index, not a verification of every saved byte. Refresh the selection after moving or renaming a workspace.

To record a full backup of a stopped Process workspace (Draft or Live), use a new output path:

```sh
bay export --id demo --key "$lab/key" --out "$lab/verified.bay" --verify
bay resources demo --recovery
bay verify --key "$lab/key" --sha256 "$backup_sha256" "$lab/verified.bay"
```

For the last command set `backup_sha256` to the digest saved independently from the first command. `--verify` reads back the published archive and authenticates the workspace ID before saving a local receipt. The receipt contains the UUID, configuration generation, verification time and ciphertext digest, not the path or key. Only another successfully recorded `--verify` replaces it. No receipt does not mean no backup. Plain exports, deltas, group archives, migrations and standalone verification do not update it. A fork starts without it.

**A receipt is historical.** It does not prove a copy still exists, includes subsequent edits, is stored independently or has passed a restore drill. If recording fails after publication, keep the archive and run `bay verify --receipt` before relying on it.

**Has checkpoint history changed?** In `bay -i` press **z**, then **w**. `bay resources demo --recovery --json` reports `index_matches_export`. `false` means the committed index differs from the one verified at export. Even changing a pin, budget or Undo receipt can change the index. `true` compares the index only: unsaved work, private home edits, configuration changes and a missing backup file can all go unnoticed. `null` means no comparison, including older receipts, an interrupted capture, a busy history or a receipt replaced during inspection. New local receipts use schema 2 with `index_sha256`; the archive format has not changed.

Press **s** inside Resources, type `storage` in the line console or run `bay resources NAME --storage [--json]` for a separate, on-demand metadata walk. Compare the project (original in Live, private copy in Draft), private home, history directory and **whole registry's** shared tool store. `retained_trials` lists this parent's retained Trial directories by UUID, including expired attempts, with their own apparent and allocated sizes. These include generated work, home, history and metadata, not the promoted Draft or retired cleanup. An empty list means none retained; `null` means the inventory could not be confirmed. No names or contents in the report. Apparent bytes count lengths including directories and links; allocated bytes use filesystem blocks. Hard links count once within a row. Reflinks and other shared blocks can appear in several places, so don't add rows or treat them as reclaimable. `bay checkpoint usage` answers the different question of how much counts against retention.

These are estimates, not snapshots. Active writes can race the walk. Missing metadata, inaccessible folders, nested mounts, a changing directory, depth 256 or more than a million entries can make a row unavailable (`null`). Bay does not follow symlinks or start a guest. While a VM holds the workspace, host project and home estimates are withheld. Registry free space and inode warnings refer to the host filesystem, not the guest. Nothing is deleted.

**Why didn't deleting a file free space?** `Project available` (`project_filesystem` in JSON) reads the filesystem through the approved project directory. Live requires the registry mount; these readings normally measure the same shared space at different instants. Never add them. An inaccessible descendant can hide the size of a tree without hiding its filesystem capacity. An unavailable root reports unknown, not a registry estimate. When a file disappears from the next walk, an open handle can still keep its blocks allocated until closed. Snapshots and shared blocks can also keep space in use.

**Esc** cancels the console scan between metadata batches; changing focus or resizing also cancels. For a checkpoint write Bay needs the rounded allocation **plus** a 1 MiB reserve and at least four free inodes where inode counts are available. The low-space warning comes earlier, below 256 MiB or 256 free inodes.

**Why is charged memory `?` on Linux?** A regular delegated shell often has no memory controller enabled for its children. From a trusted, unprivileged interactive login, run `scripts/bay-delegate "$SHELL"` to start a new accounting-enabled host shell, then launch Bay there. Or run `scripts/bay-delegate "$cli" open NAME`. This requires systemd user scopes, writable cgroup v2 delegation and the memory controller. It does not give the agent your host shell or credentials.

The launcher creates a **new sibling user scope**, not a child of your old shell's scope. Limits on the old scope do not follow it. Do not use it from a restricted service, inside a benchmark or around a guarded qualification script. Apply any shared budget at the common parent of `bay-control` and `bay-work`, never just the controller leaf. The launcher moves only its own process into the control leaf. Workspaces started there use separate child cgroups under `bay-work` without setting fixed per-workspace limits. Detached supervisors can outlive the shell. Reattaching doesn't move an existing run. Stop it explicitly before changing its accounting environment.

## Live Mode — Original Workspace

Choose this only when edits **and deletions** should immediately reach the host folder. Use a separate project, not a source already enrolled as a Draft.

```sh
mkdir -m 700 "$lab/direct"
bay enroll direct --from "$lab/direct" --live --quiesced -n
bay enroll direct --from "$lab/direct" --live --quiesced --yes
bay open direct
```

Linux Process only, offline. Use an ordinary operator-owned `0700` directory on the registry mount with a trusted parent. The original cannot overlap another enrolled source. Keep external writers stopped; Bay's advisory lock cannot stop an editor. The private home, controller and history stay separate. Beginning must be durable before entry. There is no Apply or Absorb: writes are already on the host.

Stop from another host terminal with `bay stop direct`. Preview `bay restore --id direct origin -n` before confirming. Restore exchanges the entire original directory, not just tracked files. Reopen your editor and `cd` into the path again. A manually substituted folder is not an approved target even if the contents match.

### Switch where edits land

`bay mode` changes a stopped Process workspace, not its barrier or UUID. The approved source and folder binding must be the same private directory. Stop all other writers, withdraw grants, remove peer channels and finish pending transfers first. Supply a separate recovery key and new archive path outside the project and registry. Each switch verifies a full encrypted backup **before** any configured migration checkpoint can expire older saves.

For both `mode` and `migrate`, use a standalone private key and a new file in an operator-controlled backup directory. Keep both outside the source, bound folder and Bay registry. Replacing the directory or rewriting the key, even at the same path, requires a fresh preview. If a backup was already written before a change was detected, keep it for inspection and choose a different output for the retry.

```sh
bay mode draft --id direct --quiesced --allow-exchange --key "$keys/key" --out "$disk/live.bay" -n
bay mode draft --id direct --quiesced --allow-exchange --key "$keys/key" --out "$disk/live.bay" --confirm PLAN
```

**Live Mode — Original Workspace → Draft Mode — Copy Workspace** copies the original once, including ignored files and Git administration. Allow space for a complete independent copy. Omit `--allow-exchange` to keep the new Draft private. Including it establishes a fresh comparison base; Apply and Absorb still require their own reviews.

```sh
bay mode live --id direct --quiesced --key "$keys/key" --out "$disk/draft.bay" -n
bay mode live --id direct --quiesced --key "$keys/key" --out "$disk/draft.bay" --confirm PLAN --approve-live LIVE_ID
```

**Draft Mode — Copy Workspace → Live Mode — Original Workspace** requires matching content, links, permissions and Git metadata. Resolve differences first. The original keeps its own timestamps. Read the absolute path and `approve_live` ID: on the next open, the configured entry and its descendants can change the host folder immediately. The switch itself does not Apply. It retires the matching private project and archives prior exchange receipts. Subsequent in-place Restore affects the original. Both switches leave the Bay stopped, network off, with its private home and history. To reverse direction, repeat the other review with a fresh backup.

## Recover without handing over permissions

For an encrypted archive, keep the key **away from** the archive and project. Test recovery outside the registry:

```sh
bay keygen "$lab/key"
bay export --key "$lab/key" --out "$lab/demo.bay"
bay verify --key "$lab/key" "$lab/demo.bay"
bay import --key "$lab/key" --out "$lab/recovered" "$lab/demo.bay"
```

Import produces inert files, not a running clone or fresh authorization. Review those files before using them. Do not expect credentials or active grants to transfer.

**Lost the backup receipt?** `bay verify --receipt --key "$lab/key" "$lab/demo.bay"` returns `verified` and `backup_sha256` after authenticating the complete archive. Save the digest separately. This identifies the bytes you have now, not whether they are the latest or the ones you originally approved. Supply `--sha256` from an independent record if available. Without `--receipt`, Verify prints the inventory alone.

**Encrypted registry on Linux (opt-in).** For a new registry, use a private forward-mode [gocryptfs](https://github.com/rfjakob/gocryptfs) v2 filesystem with its default encrypted names. Install `gocryptfs` and FUSE 3 from your distribution. Keep the unlock passphrase in a separate password manager. The following paths are dedicated siblings in a trusted host directory, outside every project. Use a fresh location and absolute paths.

```sh
umask 077
export BAY_HOME="$HOME/work.bay-vault"
mkdir -m 700 "$BAY_HOME" "$BAY_HOME.cipher"
gocryptfs -q -init "$BAY_HOME.cipher"       # once; keep recovery material separate
gocryptfs -q "$BAY_HOME.cipher" "$BAY_HOME"
bay init --encrypted
bay registry storage
```

The reserved `.bay-vault` suffix makes even plain `bay init` refuse an unmounted directory. Set the same `BAY_HOME` in every host terminal. Do not use the backing directory as a project, change the mount name, use `-allow_other`, plaintext filenames, a different config path, mount aliases or nested mounts. `bay registry storage` reports the required provider (`null` means Bay does not require one). This checks mount identity and the default config, not the integrity of a malicious provider or privileged host.

Stop all work and exit Bay clients before locking. Never force or lazily detach the mount. Repeat only the mount command to unlock. Change the password while unmounted:

```sh
fusermount3 -u "$BAY_HOME"
gocryptfs -q -passwd "$BAY_HOME.cipher"
```

Password changes rewrap the filesystem key; they do not revoke old configuration copies or replace the data key. For an independent data key, create a fresh vault and use verified encrypted exports and reviewed forks. Never move a live registry or delete an old copy to test recovery. Copy the **entire unmounted** `.cipher` directory, including hidden files and configuration, for offline recovery. Test only in isolation with the source unavailable: a copy duplicates authority, not a second authorized writer.

The filesystem protects files, names, history, undo data and indexes under the registry while locked. It does not hide sizes or timing, prevent rollback, protect an unlocked registry from the host user, encrypt external Live folders or cover external logs, temporary files or backups. Session encryption remains separate. This is not an in-place converter. Evaluate the provider on the intended host before use.

**Rotate a recovery key without restoring the project.** Work offline with a full workspace or group backup. Generate a separate recovery key, then write a new archive:

```sh
bay keygen "$keys/next"
bay rekey --key "$keys/old" --new-key "$keys/next" --sha256 "$backup_sha256" --out "$disk/rotated.bay" "$disk/original.bay"
bay verify --receipt --key "$keys/next" "$disk/rotated.bay"
# Use the new receipt's backup_sha256, not the old ciphertext digest.
bay import --key "$keys/next" --sha256 "$rotated_sha256" --out "$disk/recovery-test" "$disk/rotated.bay"
```

Bay authenticates the input and checks the new encrypted inventory before publishing. Rekey does not extract a plaintext directory, touch a registry, replace the old archive or delete either key. Old copies still open with the old key. Check a separate recovery before retiring them. Combine any deltas with the original base and key first. Transfer receipts, VM handoffs and loose sealed inputs are not converted. This does not encrypt the working directory or local checkpoint store.

**Resume a local copy of a full encrypted backup.** Use an absolute, new output path in a private directory. Each invocation verifies the source; only missing ciphertext is copied. Use the returned `transfer_id` to resume with the same source, key and destination.

```sh
bay transfer --key "$lab/key" --out "$lab/second.bay" --max-chunks 5 "$lab/demo.bay"
bay transfer --key "$lab/key" --out "$lab/second.bay" --resume TRANSFER_ID --inspect "$lab/demo.bay"
bay transfer --key "$lab/key" --out "$lab/second.bay" --resume TRANSFER_ID "$lab/demo.bay"
bay verify --key "$lab/key" "$lab/second.bay"
```

`--max-chunks` counts additional 1 MiB chunks. `--bytes-per-second 4194304` limits new ciphertext writes to 4 MiB/s for this invocation, not reads, verification, metadata or other transfers. Repeat the flag to keep the limit on resume. Omit it for unrestricted copying.

**Retry without extending the copy.** Use `--through-chunk 5` instead of `--max-chunks 5` for an absolute ceiling. Repeating Resume with the same ceiling rechecks the first five chunks without copying a sixth. Raise the ceiling to continue, or omit it to finish. A lower ceiling never removes earlier progress. A partially written chunk counts only after verification, and a fully staged file needs a ceiling covering its final chunk to publish. Repeat the ceiling on every invocation; it is not a persistent quota. You can combine it with the rate limit, not with Inspect, Repair or Cancel.

If a launcher might lose the **first** response, generate and persist a fresh UUID before starting and pass `--begin UUID`. Retry with the same UUID, key, archive and output. Once the journal exists, repeating Begin only inspects it, even if the first call paused. IDs are scoped to the destination directory, not a global registry. Use `--resume UUID` to continue copying.

When you have a separately retained backup receipt, include `--sha256` **from the first call**. Repeat the same pin on Begin, Resume, Inspect, Repair, Cancel and the adapter launcher. A missing or different pin cannot resume a pinned journal. A journal started without one cannot be upgraded in place.

```sh
bay transfer --key "$lab/key" --out "$lab/copy.bay" --sha256 "$backup_sha256" --max-chunks 1 "$lab/demo.bay"
bay transfer --key "$lab/key" --out "$lab/copy.bay" --sha256 "$backup_sha256" --resume TRANSFER_ID --cancel "$lab/demo.bay"
```

**Cancel** retires an unpublished copy and frees its staged ciphertext. Wait for an active invocation to pause or exit first. The source and published backups stay intact. Keep the small private journal: a repeated Begin or Resume reports `cancelled` rather than restarting. Use a new ID to start over. If interrupted after retirement but before space is released, `cancelling` means repeat `--cancel` with the same inputs. Neither state counts retired bytes as verified progress. After publication, Cancel verifies and reports `complete` instead. Cancellation does not revoke ownership or stop a workspace.

Ordinary Resume refuses corrupt chunks. To explicitly replace bad **staging** bytes, repeat Resume with `--repair` instead of `--max-chunks` or `--inspect`. Bay authenticates the pinned manifest, verifies replacement chunks against it and completes the copy. It never repairs a published destination. `repaired_bytes` counts rewritten bytes within `copied_bytes`; `reused_tail_bytes` counts a matching torn prefix within `reused_bytes` only after the whole chunk verifies. Both fields are omitted when zero. A changed source or damaged manifest requires independent recovery.

`--inspect` requires an existing transfer ID and no copy limits. Use it between invocations, not while another process holds the transfer lock. It authenticates the manifest and rechecks completed chunks without appending, repairing or publishing. `paused` excludes any incomplete tail from verified bytes. `staged` means all bytes verified but the destination has not been published; resume without `--inspect` to finish. `complete` means the published file verified, not that ownership moved.

After a disconnect, even an inspection can wait for disk writes from the previous process to finish. Bay syncs staging data or the publication directories before acknowledging progress. A sync failure returns no progress report. Keep the original archive and journal and inspect again after resolving the storage problem.

For a trusted host UI, launch `bay adapter transfer --resume TRANSFER_ID --key KEY --out DEST ARCHIVE` over private framed stdio. Require `transfer_inspect_v1` and call `Client::inspect_transfer` with the trusted registry owner and transfer UUID. Only the launcher chooses paths; the client cannot supply new paths, resume the copy or run workspace actions on this pipe. The regular `bay adapter` does not offer this capability. A failed observation is not evidence of zero progress or permission to start over.

**Delegate bounded progress.** Only for a copy started with the same archive pin, the operator can instead launch `bay adapter advance --resume TRANSFER_ID --sha256 SHA --key KEY --out DEST ARCHIVE`. Require `transfer_advance_v1` explicitly at connection time. Inspect first, then pass the trusted owner and that observation to `Client::advance_transfer`. Each request can write at most one additional 1 MiB chunk and the final request publishes the verified copy. A fully staged copy needs just publication. The client can repeat requests to finish the entire copy, but cannot start another, change paths, repair or cancel. Close the pipe to stop delegating; an in-flight step may finish.

To limit that authority, set an **absolute** last chunk and a write rate on the host launcher:

```sh
bay adapter advance --resume "$transfer_id" --sha256 "$backup_sha256" \
  --key "$lab/key" --out "$lab/copy.bay" --through-chunk 8 \
  --bytes-per-second 4194304 "$lab/demo.bay"
```

This allows chunks 1–8, not eight more chunks per connection. If six are verified, only two remain authorized. The client can still inspect progress at the ceiling; advancing past it returns `policy_denied`. A ceiling covering the last chunk permits publication, even if the copy was already staged. Choose a lower ceiling to prevent publication through this pipe. The rate paces newly written ciphertext only; a very low rate can hold the journal lock for a long time. Both limits must be positive. They apply only to this launcher, not to other operators. Repeat both flags on reconnect. The observation-only pipe accepts neither flag.

On a lost reply reconnect with identical arguments and inspect again. Bay compares the expected verified offset under the journal lock. An old offset, cancelled journal or already published copy refuses advancement. A torn chunk resumes only after checking its existing bytes. For large sequential copies prefer `bay transfer --resume`: every independent step rechecks the earlier prefix.

Keep paths and keys stable for the entire copy. Before reporting `paused`, Bay checks the staged prefix again, including previously verified chunks. A conflicting destination, redirected output directory, replaced journal, changed key or damaged prefix can leave bytes on disk **without a progress acknowledgment**. Inspect the original transfer before retrying. Do not discard either source or journal on a failed response.

If `phase` is `paused` **or the final reply was lost**, retry with `--resume` and the same inputs. Keep the private `.bay-transfer-ID` directory beside the archive. Its sealed manifest lets Bay verify the completed destination and return `complete` with zero additional bytes copied. Removing the receipt after completion disables replay but not standalone Verify or Import. Changing the original, substituting another destination or losing the receipt requires independent inspection. A committed destination is never overwritten.

`bay transfer` copies a full archive, not a standalone delta or an owner-bound move. It does not move a writer or copy the key. Use `export --base` and `combine` below for incremental backups. A second file on the same disk is **not** an independent backup.

Stop OMP before export. Its leftover Unix sockets `~/.omp/run/daemon/{daemon,touch}.sock` are runtime endpoints, not recoverable conversations. Bay omits those two sockets, keeps regular files even at the same names and refuses unexpected sockets. Conversation files can contain sensitive text; protect the archive and key separately.

For a stopped UUID Draft with a verified full backup, transfer only the changes to a destination that already has that base. Keep the original base and the same private key. A delta is not a standalone recovery archive.

```sh
bay export --id demo --key "$lab/key" --base "$lab/demo.bay" --out "$lab/changes.delta"
bay combine --key "$lab/key" --base "$lab/demo.bay" --delta "$lab/changes.delta" --out "$lab/new.bay"
bay verify --key "$lab/key" "$lab/new.bay"
```

`combine` produces a new encrypted archive, not another writer. Never discard the base until the new archive has passed recovery. A migration still requires its own full rollback backup.

To continue work from a workspace backup, choose a fresh name. Preview and confirmation decrypt into private scratch space inside the registry. With a mounted encrypted registry this keeps staging on the encrypted volume. An interrupted fork can leave private scratch files there; do not mistake them for a published workspace. Keep enough free space for the restored tree and history.

**One publication per review.** From `7464a8d7b4`, a single-workspace fork (including a selected group member) retires the review for that destination name immediately before publication. A competing publication invalidates a preview in progress, even if the other workspace is already renamed. Renaming the recovered Bay does not make the old confirmation usable. Other names have separate reviews. Preserve the complete registry, including its private review markers; deleting those records or restoring an earlier registry loses this protection.

**Lost reply?** Check `bay list --json` and `bay registry backfill -n` before doing anything else. A listed new UUID may already be committed even if registration was interrupted. Verify its ancestry and local history as below. Review **every** missing registration against your inventory before `bay registry backfill --confirm PLAN_ID`; this operation records all listed missing markers together. If the registry is intact and no workspace was published, obtain a new fork preview. Never infer success from a private staging directory or review marker, and do not retry a confirmation blindly.

```sh
bay fork recovered --key "$lab/key" "$lab/demo.bay" -n
bay fork recovered --key "$lab/key" "$lab/demo.bay" --confirm "$plan_id"
bay ancestry --id recovered
bay ancestry --id recovered --verify
bay checkpoint verify --all --id recovered
mkdir -m 700 "$lab/earlier"
bay ancestry --id recovered origin --out "$lab/earlier"
# For a paired point, use a separate empty private directory for the host half.
mkdir -m 700 "$lab/earlier-host"
bay ancestry --id recovered POINT --out "$lab/earlier-host" --host
# Recover the files that existed just before a restore on the source.
bay ancestry --id recovered --receipts
mkdir -m 700 "$lab/before-restore"
bay ancestry --id recovered RECEIPT_ID --out "$lab/before-restore" --receipt
```

A fork has its own UUID, Beginning and offline shell. Even a Live backup opens as a private Draft. It restores project and private home, not permission to use a host directory, account, channel or startup command. Review private files for embedded secrets and executable startup hooks. By default, reinstall the exact pinned image first. For file recovery without it, add `--defer-images` to both preview and confirmation. `image_verification_deferred: true` means the image pin was retained but local availability was not checked. You can verify history before reinstalling. Execution still needs the approved image; Bay never substitutes host tools. Source checkpoints are separately browsable, not part of the fork's rolling retention. Keep the original archive: exporting a fork does not recursively archive its ancestors.

**Verify both histories after recovery.** In `bay -i`, press **h** on the stopped fork, then **A** for a read-only list of inherited points. Press **Esc** to return to the fork's own History. **V** verifies the complete inherited history; lowercase **v** verifies only the selected local checkpoint. No inherited point can be applied, unpinned or restored over the fork from this view. On the stopped fork, `bay ancestry --id recovered --verify` reads the source checkpoints, including host components, sealed session bytes and Restore Undo data. It returns the source UUID and verified point count only after all checks pass. Plain `ancestry` lists metadata and can still succeed with a missing data file. `checkpoint verify --all` checks the fork’s own history instead. Neither check decrypts conversations or compares the current project. If inherited data fails, keep the fork and its latest edits intact and recover a separate copy from the original backup.

Fork writes the source’s effective checkpoint triggers and lifecycle settings as explicit workspace overrides. This preserves a preset even when the destination has different defaults. To follow a different preset later, remove the corresponding trigger overrides and review `bay config refresh -n`. The preview shows `source_max_storage` and `max_storage` in bytes (`null` means unlimited). The source checkpoint budget applies to the fork’s **new** history, not its separately retained ancestry. If the current project has outgrown that budget, confirmation refuses publication. Review again with `--budget 2GiB` or `--budget unlimited` and use the same option at confirmation. This does not change the archive. A changed destination store also requires fresh review.

For a Go v1 **VM backup**, use `bay import --vm --key KEY --out NEW_DIR ARCHIVE`. The private directory contains `manifest.json` and `object-000`, `object-001`, … in manifest order (I: image, S: snapshot, P: profile). Treat these as sensitive plaintext. Bay checks the authenticated end and every object before publishing the directory. It refuses owner-bound moves. Extraction neither boots nor registers the VM.

## Clone without a host checkout

In a disposable registry, start with an empty **Process Draft** and a trusted Git smart-HTTP service. This example assumes a test service on the host at `127.0.0.1:8080` serving `/team/project.git`. It does not use host Git credentials. Run these commands on the host:

```sh
bay enroll project --empty --barrier process --network balanced --entry shell
bay policy grant-git readgit --id project --operation fetch --ttl 5m \
  --url http://127.0.0.1:8080/team/project.git
bay exec project -- git clone --template= http://127.0.0.1:48891/readgit/team/project.git .
bay policy revoke readgit --id project
bay status project --git
point=$(bay checkpoint --id project --label cloned)
bay checkpoint pin "$point" --id project -n
# Review the point, then enter the displayed plan_id:
read -r pin_review
bay checkpoint pin "$point" --id project --confirm "$pin_review"
bay open project
```

The final `.` puts `.git` at the private project root, where `bay -i` can observe changes. **Beginning is empty** in this flow. Pin the clone before working; an ordinary rolling save can expire. If cloning fails, revoke the grant and inspect the private tree before retrying. A fetch grant permits reading that repository, not publishing. While active it is available to every process in this Bay.

After Stop, use `bay restore "$point" --id project -n` to review returning to the clone. Restoring local Git state neither rewinds a remote branch nor revives a revoked grant. To publish deliberately, separately grant `--operation push` under another route name and use its broker URL explicitly. A push grant is not branch-scoped. Local ahead/behind counts cannot prove remote publication. Keep a verified independent backup for private files and conversations.

### Recover work in progress as Git

A Git bundle is for recovering the working tree **and its reachable Git history** on another machine. It is not a workspace checkpoint or a copy of the private home. In a Process Bay with a committed repository at the root, pause writers, then use:

```sh
bay wip save --id project
bay wip status --id project
bay wip save --id project --if-changed
```

`save` captures current working files, deletions, executable bits, symlink targets and nonignored untracked files into a synthetic child of HEAD. The current index determines **membership** (including force-added files), not bytes. It leaves the branch, real index, checkpoint list and remote alone. An ignored file may still be tracked or present in earlier commits. Do not share a bundle on the assumption that `.gitignore` removes history.

The offline observer has read-only project access and a private scratch index. It reimports the bundle without the source objects and runs strict Git verification. Capture compares the parent and tree again and rejects a changed run. This is a sampled view, not a freeze of external editors. Stop first for otherwise busy projects. The command also works stopped without starting a run. Unsupported repositories (including shallow clones, linked worktrees, configured filters, hidden index entries and submodules) or bundles over 512 MiB can fail; keep normal checkpoints for complete recovery.

The JSON result identifies the latest local sequence, commit and digest. `status` checks the local receipt and bundle; it does not contact a remote. `--if-changed` skips rebuilding for the same parent and working tree. Use it for a tick from a trusted host timer. Nothing is scheduled by default. Older bundles stay under `$BAY_HOME/wip/UUID/` independently of rolling checkpoints. They are **not encrypted by this command**. Keep a separate protected copy and its expected SHA-256. To recover, verify the digest, clone the reported absolute bundle path into a fresh folder and compare HEAD with `latest.git_commit`:

```sh
sha256sum -- "$bundle"
git clone --no-local --template= -- "$bundle" recovered
git -C recovered rev-parse HEAD
git -C recovered fsck --strict
```

The [disposable recovery drill](../../scripts/rust-wip.py) checks Git SHA-1 and SHA-256 repositories, Draft and Live, ignored and staged changes, and damaged receipts and bundles. With `--cuts` and a debug build it also changes supervisor epochs during capture and limits the test process's observed space without filling a host disk.

### Send one saved tree to a private Git repository

For a **Balanced Process** Bay, use a private host account with `operation = "git.push"`, the exact HTTPS `.git` repository URL and a `max_ttl_seconds` of at least 120. The credential reference supplies the complete Authorization value. Verify repository access controls and CI triggers first: **a ref name is not a privacy boundary**. No run-wide push grant is needed. Off does not queue work for later.

```sh
bay wip publish --id project --account backup --label friday -n
bay wip publish --id project --account backup --label friday --confirm "$plan_id"
bay wip status --id project
```

Check the reviewed account, URL, sequence, commit, digest and `refs/heads/bay-wip/UUID/friday`. Labels take 1–48 ASCII letters, digits, hyphens or underscores. Preview makes no requests. Confirmation sends the reviewed bundle’s **entire reachable history**, not newer edits, using Git smart HTTP. Changing the local save, account, credential reference or workspace revision requires review again. A two-minute host operation can only request creation of this one ref. It cannot advance even a fast-forwardable branch. The receiving server must support Git status reporting and the same object format; redirects are refused.

`confirmed` means the server acknowledged unpacking and that exact ref. It does not recheck what exists today. `attempted-unconfirmed` includes disconnects **after** creation. Inspect the remote before deciding to send again. Each attempt reserves its label locally, even after failures; preserve the `ref-*.json` records with the shelf. A new save starts at `not-attempted`; `last_attempt` and `last_confirmed` identify their own saves. If publication status is `unavailable`, local saves still work. Reconcile the shelf and remote before publishing again. No automated retry, remote cleanup or remote deletion on Restore.

### Authorize recurring uploads separately

Use `save --if-changed` alone for local recovery. For recurring disclosure, save a baseline first, then review a **different** policy. No timer is installed. Neither a one-shot confirmation nor an existing push grant can authorize recurring uploads.

```sh
bay wip schedule --id project --account backup --prefix daily- --interval-seconds 300 -n
bay wip schedule --id project --account backup --prefix daily- --interval-seconds 300 --confirm "$plan_id"
bay wip tick --id project --policy "$policy_uuid"
bay wip unschedule --id project
```

Schedule **only the third command** on the trusted host. Use the workspace UUID instead of `project` and the returned policy UUID. The minimum interval between uploads is configurable from 60 to 86400 seconds. Consent includes **future** Git content and reachable history until disabled or superseded. Each changed tick saves locally first. A successful upload creates a fresh ref under the reviewed prefix with a padded sequence and random suffix. An unchanged tick doesn't need the credential. Early ticks save locally without queuing a push. Neither manual saves nor a later authorization upload an unchanged baseline.

A changed destination, credential rotation, migration or missing acknowledgement can leave the schedule `paused`. Check `bay wip status` and inspect the remote before reviewing a replacement. A replacement gives you a new policy UUID, so update the host timer. Remove that timer and run `unschedule` to disable future ticks. This doesn't cancel an upload already sent, delete local or remote data, or change checkpoint defaults.

Confirmation reads the credential once to pin its contents in the private policy. Keep that policy private. The cooldown starts at acknowledgement, using host time. If `status` shows `missing-baseline`, restore the complete verified shelf before resuming. An absent `latest.json` is **not** consent to re-upload an old tree.

## OMP and network access

**Choose the smallest useful network policy.** `off` has no broker, including for inference. `restricted` permits individual reviewed endpoints without a broker credential. `balanced` adds separately granted account use and Git publication. None of these grants general Internet access. The default is unchanged. Restricted is for Process Drafts, not Live or guests.

```sh
bay enroll limited --empty --network restricted -n
bay enroll limited --empty --network restricted --confirm "$enrollment_review"
bay policy grant-model chat --id limited --model demo --url "$chat_url" --ttl 10m -n
bay policy grant-model chat --id limited --model demo --url "$chat_url" --ttl 10m --confirm "$plan_id"
bay policy list --id limited
```

Review the exact destination, operation, data disclosed and duration **on the host**. Start a new run after granting. All processes inside can use the named route at `http://127.0.0.1:48891/chat/v1/chat/completions`. The upstream can receive code and prompts even without a login. A Git fetch route can send negotiation and request data; a pinned package request reveals its timing. These are service permissions, not content filters. Restricted requires `-n` and `--confirm` for each grant. It refuses broker credentials and accounts, Git push, WIP uploads and model delegation to Trials. It cannot make a token you put in the project private. Use `bay policy revoke --all --id limited` to withdraw routes. No redirect grants access to another destination.

**Block launch without a required route.** In the host-owned workspace preferences or defaults, or under `[settings.network]` in a reusable profile:

```toml
[network]
mode = "restricted"
required = ["chat:model.chat", "read:git.fetch"]
```

The list names dependencies, **not permissions**. Approve each endpoint separately. Each name must match the operation (`model.chat`, `git.fetch`, `package.download` or, on Balanced, `git.push`). Use up to 32 different names. An explicit `required = []` replaces an inherited list. Off cannot require a route. Settings kits inventory these dependencies; restored copies start offline without them.

`bay group check` reports `required_route_unavailable` when a stopped member lacks eligible saved routes. The group client only sees the reason, not the route or credential. Explicit offline enrollment and offline migrations pin an empty list even if your defaults require a service.

`bay plan` and full `bay status --json` show `required_routes`: `not_required`, `eligible`, `blocked`, `unavailable` or `not_checked`. The last means the workspace isn't known to be stopped. Saved routes can't tell you what an existing supervisor admitted. **Next open** (`p`) points to **Service routes** (`r`) when a cold launch is blocked. Resolve interrupted exchanges and managed file conflicts first.

Before a fresh launch or new terminal, Bay checks the run's actual broker policy and credential pins. A missing, expired, revoked or wrong-operation route blocks launch even for shell and batch commands. Press **r** in `bay -i` to check saved eligibility without reading credential contents. This does not test the provider. Revocation cuts off requests, not an existing process; reattaching does not reissue a grant. For offline recovery, stop first, explicitly clear the requirements and set `mode = "off"` in private preferences, then review and confirm `bay config refresh` from the host.

The default shell lets you start tools yourself. To stage an approved OMP executable and have Bay select a conversation, enroll a **new** project:

```sh
mkdir "$lab/agent" && cd "$lab/agent"
bay enroll assistant --from . --quiesced --yes --omp-binary "$(command -v omp)" --entry omp -- omp --auto-approve
set -- policy grant-model local --url http://127.0.0.1:8080/v1/chat/completions --model demo --ttl 15m
bay "$@" -n
# After reviewing the destination, scope and duration, enter the plan_id:
read -r plan_id
bay "$@" --confirm "$plan_id"
bay policy list
```

**Fetch one pinned package, not a whole registry.** For a Restricted or Balanced Process workspace, obtain the lowercase SHA-256 from a trusted lockfile or checked release. Use an exact HTTPS artifact URL, not a registry search or redirect. On the host:

```sh
bay policy grant-package tool --url "$url" --sha256 "$digest" --ttl 10m -n
bay policy grant-package tool --url "$url" --sha256 "$digest" --ttl 10m --confirm "$plan_id"
```

In a new run, `curl --fail http://127.0.0.1:48891/tool/package -o tool.tgz` fetches only the approved bytes. Any process in the run may repeat that GET before expiry. The provider sees each request. Bay verifies the complete nonempty response (up to 16 MiB) before releasing bytes. No uploads, credentials, account slots, range requests, redirects, registry discovery, installation or execution. A digest match is not a safety review. Use `bay policy revoke tool` on the host to withdraw the route.

**Reuse a host account without copying a login.** Create `$BAY_HOME/accounts` as a private `0700` directory and a standalone operator-owned `0600` file `work.toml` there. Point it at a synthetic header for testing. The credential file is separate: one `0600` header value, in a private `0700` directory on tmpfs outside Bay, host projects and profile inputs. Do not put the actual value in TOML. Those permissions exclude other accounts, not unrestricted programs under the operator's UID.

```toml
version = 1
operation = "model.chat"
url = "https://api.example.org/v1/chat/completions"
model = "demo"
header = "Authorization"
credential_ref = "/dev/shm/private-bay-example/header"
max_ttl_seconds = 900
```

```sh
bay policy grant-model chat --account work --model demo --ttl 10m -n
bay policy grant-model chat --account work --model demo --ttl 10m --confirm "$plan_id"
```

Repeat the review in each Balanced Process Bay. A slot fixes the URL, header, operation, model and maximum lifetime, not who may use it inside an approved run. Every process in that run can use the route. For Git use `operation = "git.fetch"` or `"git.push"` with an exact `.git` URL, omit `model`, and request `grant-git NAME --operation fetch` or `push` with the corresponding `--account`, lifetime and review. The global 24-hour maximum still applies. Do not combine an account with direct URL or credential flags.

Changing or removing the binding or header file withholds existing routes; revoke them and review new grants. Bay checks the account file contents as well as its metadata. Older account approvals without a content pin are withheld until revoked and reviewed again. No automatic subscription discovery, login, token renewal or permission transfer. Revoke account-backed routes before reverting to an older controller.

**Which Bays still reference this account?** Run `bay policy inventory --account work` from anywhere. It checks registered workspaces, not backups, trash or independent registries. `matches` lists UUIDs with one operation and Unix expiry per saved grant, even if expired or withheld. It matches the exact alias, not a route name. It doesn’t open the account binding or credential, print destinations, test access or revoke anything. Look for `unavailable` UUIDs and check the exit status: a partial report exits nonzero. This is a series of observations, not an atomic snapshot. Prevent new grants during a rotation and repeat afterward.

`bay policy revoke --account work --id UUID` immediately removes all routes saved under that exact account name in **one Bay**, even after the binding disappears. It does not revoke at the provider, affect another Bay, or remove a direct route merely named `work`. A missing match is an error. Check `bay policy list --id UUID` after an interrupted response. As with any policy edit, running routes are interrupted; reopen to use surviving approvals.

**Review a route without activating it.** Both `grant-model` and `grant-git` accept `--dry-run` (`-n`). Check the workspace ID, model or repository operation, upstream URL, header type and lifetime. Every process in a run can use its routes. A model can receive project data; a push grant is not branch-limited. Policy changes interrupt existing routes. Stop and reopen to use the new policy. A preview does not contact the upstream or publish an approval. If supplied, the private header file is checked locally; neither its path nor value is printed. The review binds the file reference and metadata, not the secret bytes. Confirmation pins the then-current value for runtime checks.

Repeat the arguments with `--confirm PLAN_ID` instead of `-n`. Lifetime starts at approval, not preview. If the workspace revision, prior policy, reference or route changes, review again. Without either flag the grant is immediate. Inspect `bay policy list` before repeating a command after a lost response. `bay policy revoke --all` remains immediate, including during a running session.

**Inspect broker decisions.** `bay policy audit --id UUID` groups local records by correlation ID in start order. `slot` is the route name, not an account or credential. `approved` records a policy change. `accepted` means the broker accepted an upstream response for processing, not that the client finished reading it or a remote operation succeeded. `denied`, `rejected` and `revoked` are separate decisions. A Trial using delegated access records use on its parent.

`bay policy audit --unknown --id UUID` shows intents with no matching completion, including requests still in flight. Check current grants and the provider before retrying: an interruption may have happened after delivery. An absent log gives an empty list, not proof there was no activity. A damaged, foreign or changing log fails inspection rather than returning a partial report. This local journal is not an independently authenticated record.

`bay policy audit --capacity --id UUID` checks the same records without printing routes. JSON reports decision and unresolved counts and bytes used and remaining under the journal's 16 MiB limit. `absent` means no journal, `normal` means more than 2 MiB remain, `low` means 1 KiB to 2 MiB remain, and `exhausted` means less than one maximum-size entry (1 KiB) remains. Smaller entries may still fit. This is not free disk space or a guarantee another request will fit: one operation may need multiple entries. If the broker cannot record intent it refuses the operation. If it cannot record completion, check the provider before retrying. Inspection never rotates, deletes or repairs records.

**Stop and withdraw access.** Plain `bay emergency-stop NAME` ends the run without a checkpoint but leaves saved approvals available until revoked or expired. Use `bay emergency-stop NAME --revoke` to also withdraw every saved model and Git route for that Process workspace, even when stopped. `bay emergency-stop --all --revoke` sweeps the selected registry, including inactive Process workspaces. Trials are stopped, not separate grant owners. Neither command stops unrelated host agents, sweeps other registries or revokes credentials at their provider.

In the `bay -i` library, press **A** or search **Broker audit** (`audit` in plain mode). This checks the selected Bay's journal on demand without showing route names. Unknown outcomes include interrupted approvals and in-flight requests. Check current grants before repeating an approval and the provider before repeating a request; inspect `bay policy audit --unknown --id UUID` in a private terminal for individual decisions. Missing or unreadable history is not proof that nothing ran.

Press **r** in `bay -i` to review the selected workspace's saved service routes. Check the operation and expiry before opening. This read-only snapshot hides upstream addresses, model identifiers and credential references. A saved grant does not prove the current run can use it. Press **Esc**, then **r** again to refresh.

The broker refuses redirects instead of sending credentials to a new destination. Withdrawal interrupts active streams, but cannot recall bytes already sent or undo an upstream operation. Use trusted endpoints only; filtering a literal credential cannot prevent a service from returning a transformed copy.

A grant preview checks the credential reference's location, permissions and file identity **without reading its value**. Only a current confirmation or direct grant reads and validates the header. An invalid header can therefore pass preview but will never activate. Replacing the reference requires another review.

Prevent new launches and grants while handling an incident. Shutdown and withdrawal are separate: Bay still attempts withdrawal if shutdown fails, and a failed withdrawal does not undo shutdown. The sweep refuses to modify unverified workspace policies and continues with other entries. On nonzero exit check both the workload and `bay policy list --id UUID`, resolve any missing or invalid registrations and repeat. This is not a persistent lockout.

Configure the private OMP provider with the sandbox base URL `http://127.0.0.1:48891/local/v1` and model `demo` before opening. The example assumes a trusted compatible host service on port 8080. Your host subscriptions, login databases and home are **not inherited**. `bay entry status` inspects the selection. Bay supplies the session ID or exact resume path; don't add `--continue` to that preset. `bay entry select UUID` chooses existing history; `bay entry reset` forgets the selection, not the transcript.

**Process OMP and Pi:** cold open and **r** in `bay -i` distinguish installed tools from network access. **Staged** means the selected executable is present. **Eligible on next run** describes a host grant, not a tested provider, a matching model, an inherited login or current connectivity. Check the private provider configuration separately. On a stopped Bay, `bay shell --id NAME` skips the configured agent but keeps the approved network policy. If the route is revoked, review it on the host and restart only after approval.

`bay entry status` on a stopped native workspace distinguishes `conversation.last_selection` (the last launch or explicit selection) from `conversation.will_resume` (the result of a cold-open inspection). A native session switch can make them different. A null resume target with `state: "unverified"` is not permission to replace a missing or damaged conversation.

If the selection records load but the resume check fails, `conversation.reason` identifies `missing`, `unfinished`, `ambiguous`, `header`, `directory_changed`, `pointer` or `unavailable`. Read `conversation.guidance` or press **p** in the console. Neither action changes your selection or repairs a journal. If Bay cannot read the selection records themselves, the command fails instead of reporting a resume target.

**Closed Pi before sending a message?** Pi may not have written a journal yet. Bay cannot tell this apart from a lost journal, so it won't create a replacement. Check `bay checkpoint list --sessions --id NAME` and any independent backup. Restore or select an existing conversation if you need it. Only if you want a new conversation, use `bay entry reset --id NAME` on the stopped Pi workspace. That forgets the selection, not the files. It does not reset checkpoint history.

For a small model, an operator can narrow the native OMP preset while leaving Bay in charge of resume. For example, use this entry in the workspace preferences, review `bay config refresh -n` and confirm before the next cold open:

```toml
[entry]
kind = "omp"
argv = ["omp", "--model", "inference/qwen", "--thinking", "off", "--no-tools", "--tools", "write", "--no-extensions", "--no-context-files", "--no-skills", "--no-rules", "--system-prompt-template", "/home/dev/.omp/agent/coding.md"]
```

Supply the reviewed Markdown template in the private OMP home first. This option accepts a single simple `.md` filename there, not a project path. The `--no-*` switches deliberately omit context, including project rules; do not use them if that context matters. A writable private template is not a trusted policy.

For Process OMP, `--no-tools` alone requests no tools. Combine it with `--tools write` to request just the named built-in. Use one comma-separated list from `read,write,edit,bash,grep,find,ls`, without duplicates. The tested OMP build still invoked `report_issue` on a resumed conversation with both flags. Disable its separate AutoQA feature in the Bay’s private `.omp/agent/config.yml` if you want to omit that tool:

```yaml
dev:
  autoqa: false
  autoqaConsent: denied
```

These are harness preferences, **not** security boundaries. They do not grant network access or change the sandbox.

For Process Pi, use `bay enroll assistant --empty --bind . --network off --pi-binary /path/to/pi --entry pi --yes`. Supply a trusted standalone Linux x86-64 executable, not a Node launcher. Bay stages the executable and mounts the Pi session extension read-only. The private Pi home and selection are separate from OMP. The offline terminal drill uses Pi 1.9.1 with synthetic histories; this does not qualify a subscription.

Balanced is a broker, not open Internet. Every process in a run can use that run's routes. Grant Git fetch and push separately; push can affect any ref the upstream accepts. For an authenticated route, `--header Authorization --credential-ref ABS_PATH` references a private operator-owned tmpfs file containing the complete header value. Never put credentials in argv, the project or an export. The approved service must not echo credentials. New grants require a new run. `bay policy revoke local` interrupts outstanding access; it can't undo an operation already sent. Use `--network off` at enrollment for no broker.

### What to keep for an independent OMP recovery

- **Work:** make a stopped, encrypted full export. Verify it with the original unavailable, in a private test registry. A checkpoint alone, Git remote or settings file does not contain a restorable Bay. A full export can include sensitive native plaintext inside the encrypted archive.
- **Keys:** keep the archive key under independent control, separate from the archive and the workload. If you also need a historical encrypted conversation, preserve that point and its **separate session key**. The archive key cannot open the inner component.
- **Tools:** save `bay recipe --id NAME` outside the workspace, the exact approved standalone OMP artifact named by digest, and the trusted Bay installation with its prerequisites. Verify against an independently trusted pin. A recipe identifies bytes, it does not fetch or include them. See [Rebuild a toolchain](#rebuild-a-toolchain).
- **Settings:** preserve the approved nonsecret profile sources, revisions and template files separately. Inspect private startup files before opening the fork. A recovered provider definition is not a grant. Re-establish any approved model endpoint and credential reference on the new host; never copy account databases.
- **Resume:** the [fork](#recover-just-one-group-member) is a new offline identity with a shell. Reinstall tools, review the new entry and network settings, approve the minimum route, and select an existing native ID or [import a fresh one](#encrypted-conversation-checkpoints). Test it before retiring the source. A fork is not ownership transfer.

### Reproduce the private OMP pilot

Use a dedicated unprivileged test login and independently reviewed executables from paths controlled by the operator or a trusted administrator. The runner creates isolated files and a private Herdr session, **not** a separate OS identity. Do not use real keys or accounts.

Use the **host** build of OMP. The runner uses `readelf` (binutils) to check for a missing program loader before opening Herdr or starting a model. A musl build intended for an Alpine guest won't run in a glibc-only Process environment. This check does not verify the binary's origin or its other library dependencies.

Use the [extracted host](#build-a-private-preview-kit), a trusted standalone OMP executable and a private copy of the [lab fixtures](../../tests/e2e/lab.py). The fixture root must contain `bin/herdr`; `--qwen` also needs `llama/llama-server`, its libraries and the pinned `cache/qwen-verified.gguf`. Use Linux x86-64 with `libseccomp.so.2`, Git, Python and the Process prerequisites above. Do **not** substitute your normal Herdr socket or agent home. The scope caps the entire experiment, not each Bay.

```sh
export BAY_E2E_FIXTURES=/absolute/path/to/fixtures
systemd-run --user --quiet --scope -p MemoryMax=5G -p MemorySwapMax=0 -p TasksMax=512 -p CPUQuota=400% \
  python3 -IB scripts/rust-daily.py --bay "$preview/bay" --omp /absolute/path/to/omp --qwen
```

[The runner](../../scripts/rust-daily.py) creates disposable data, denies selected prerequisites in child processes, kills its own verified controller and removes its synthetic source and registry before testing recovery. It never needs a personal repository or credentials. Without `--qwen` it exercises real terminals, tools and history with a scripted model endpoint only.

The pilot needs writable `/dev/shm` (tmpfs) for temporary synthetic header values and `curl` in the Process toolchain. It rotates one input and revokes another while OMP is attached, checking both the visible response and the private upstream request count. Editing broker policy invalidates the running broker's pinned revision. Start a new run to use the new policy.

`--qwen` adds arithmetic and a coding task. A private lab adapter translates the pinned model's fenced JSON into an OMP function call only for `write` targeting `triple.py`. It does not supply the implementation. The runner compares the model source with the resulting file, checks for unrelated changes and revokes both routes before testing the function **inside Bay**. This adapter is not a general-purpose way to run model output. See [evidence and exclusions](../acceptance.md#private-process-draft-pilot).

The pilot also runs a private smart-HTTP Git server. It needs Git's `http-backend` and a disposable bare repository, which the runner creates. No remote account or real token is used. On a Balanced Draft, fetch and push are different permissions. Granting one does not authorize the other. A push grant authorizes the repository operation, **not** just a branch or a reviewed diff; keep push disabled unless all processes in that run should have it.

**Native tool calls.** Replace `--qwen` in the command above with one of:

- `--native-tools`: the 0.5B fixture with required tool choice and a tool-call prefix. The model supplies the arguments; the server response goes to OMP unchanged.
- `--auto-tools`: the same small fixture with automatic choice. Text that merely describes a call fails the drill.
- `--qwen3 /absolute/path/to/Qwen3-1.7B-Q8_0.gguf`: use the [official pinned weights](https://huggingface.co/Qwen/Qwen3-1.7B-GGUF/tree/90862c4b9d2787eaed51d12237eafdfe7c5f6077) instead, with automatic choice, an 8,192-token context and reasoning off. The lab verifies SHA-256 before serving the model.

Both automatic modes use a short OMP prompt template and disable project context, skills and rules discovery. The task explicitly requests a file and exposes only `write`; the proxy neither forces a call nor translates the response. This checks whether a native call actually runs, not selection among several tools. The separate conversation test uses scripted replies, synthetic sibling turns and OMP 19.7.1's interactive `/tree` picker. It verifies which turns OMP sends after controller loss and after Stop followed by `bay open --id` outside the binding.

**Daily qualification.** Add `--daily-v3` to the `--qwen3 MODEL` invocation. This keeps the original parent arithmetic prompt, captures both parent and nested upstream streams, and prints one JSON score per arithmetic turn. `model_correct: false` records a model error even if the run exits successfully. A score is not a whole-run verdict. Both agents must produce one complete numeric response matching the native journal and displayed result. Strict coding, independent execution and cold recovery remain required. Without a scenario flag the historical exact-answer control still fails on wrong arithmetic; `--daily-v2` retains the shared calculator template and exact-answer checks.

For the [six-control card](../planning/daily-agent.md#d6-daily-use-decision-and-staged-adoption), use fresh `bay-daily-2` receipts throughout. The runner compares kernel, architecture, Python version, local inference libraries and the build tools used for the C tasks. The continuation header records six random branch multipliers, not the conversation. Old receipts cannot be mixed in. An unsuccessful helper shutdown, a surviving monitor or a late scope OOM prevents a pass. Cleanup status is separate from admission.

**Independent terminal drills.** Run one flag per fresh scope, never in a personal Herdr session. For three workspaces use the same lab command with `-p Delegate=yes -p MemoryMax=10G -p MemorySwapMax=0 -p TasksMax=2048` instead of the single-Bay scope settings. Stop on a reserve or pressure refusal. Do not wrap the lab in `bay-delegate`. Replace `--qwen` with one of:

- `--reattach-only`: real OMP with a scripted stream. Drop an active client, rejoin without resizing, check the composer and title, switch journals, Stop and reopen cold.
- `--tabs-only`: three independent OMP terminals, two originals, separately authorized requests. Cold reopen all three; revoke one route mid-reply, require the interrupted record to survive Stop and encrypted import, and let the other two finish.
- `--tabs-stop-only`: instead of revoking, stop a Bay while its request is still authorized. Require the upstream to disconnect without a false success. Unjournaled output need not survive. All three PTY drills require `pyte` (tested with 0.8.2) in the Python environment.
- `--tabs-model-only --qwen3 "$gguf"`: three tabs in a private Herdr client (requires `pyte`), one local inference slot. Hold the first request from each harness until all three have arrived. Forward the primary turns to llama.cpp; answer only ancillary title and composer requests with fixtures. Check default and explicitly renamed tabs separately. Compare provider output, native journals and rendered answers. After Stop, replay the same payloads directly and report arithmetic accuracy separately. This does not measure parallel token generation or validate how the prompts were constructed.
- Add `--created-tabs` to `--tabs-model-only` for a separate check: preserve the first pre-named tab, label two tabs at creation, rename one during its response and verify all three labels after completion. The lab uses only its own private session.
- `--write-only --qwen3 "$gguf"`: one confined edit. Require a matching tool receipt, independent file inspection and held-out execution. Verify the original and external canaries separately.

### Gents as a private node

Use a separately approved standalone Linux executable. `bay enroll assistant --empty --network off --gents-binary /absolute/path/to/gents --yes` stages it without starting a node, installing services or copying an existing identity. In `bay open --id assistant`, run `gents init` once, then `gents server --p2p-transport none --store-memory desktop`. Keep clients in the same network namespace. Restart the server with that same private home, not another project's node keys. The offline node cannot contact a model outside the sandbox. Gents owns its managed JavaScript engine; no standalone Burn runtime is installed or granted extra authority.

To reproduce the offline node lifecycle and independent grader check, use the approved [Gents v1.0.0-rc8 Linux CLI](https://github.com/gents-ai/gents/releases/tag/v1.0.0-rc8) and [Engineer archive](https://codeload.github.com/gents-ai/engineer/tar.gz/14c54723a2b162c77ccaca9398efc5115c65b340). The archive is pinned; pass it without unpacking.

```sh
systemd-run --user --quiet --scope -p MemoryMax=3G -p MemorySwapMax=0 -p TasksMax=512 \
  python3 -I scripts/rust-gents.py --bay target/release/bay \
  --gents /absolute/path/to/gents --engineer /absolute/path/to/engineer.tar.gz
```

This checks unique node identities, crash recovery and refreshed private GraphQL endpoints. A separate Draft validates 10 delegation cases (no vectors supplied) and 12 workflow recovery cases with 152 grader vectors. These are **not** model scores. The command does not replace the native Gents evaluation launcher, give a host grader access to the Trial network or copy the grader suite into either subject.

## Try changes without sharing a home

To run a staged harness in a Trial, add `--tool gents` (or `omp` or `pi`) to **both** creation commands. Review the exact SHA-256 in the preview. Bay copies a pin, not the executable or the parent identity. A parent update does not change an existing Trial. Omit `--tool` to grant no staged binaries. Promotions copy project data only; install any required tools separately.

For a stopped **Process** parent, select the checkpoint inputs explicitly. Each Trial receives a different UUID, a private copy of the selected project data, an empty home and, by default, no grants or network. It never runs the parent's entry command. Review the selected manifests, including ignored files, before confirmation.

Preview verifies the whole checkpoint and reports `input_files` and `input_bytes` from its manifest without extracting files. These count regular files and their logical bytes, not allocated disk space or the Trial's own Beginning checkpoint. Only after confirmation does Bay extract the selected non-hidden top-level files and directories into private staging and compare them with the review. The total file payload is limited to 8 MiB. Hidden descendants and symbolic or hard links are refused, even if a hard link's other name is outside the selection.

```sh
bay trial create --from latest --path src --path Cargo.toml -n
attempt=$(bay trial create --from latest --path src --path Cargo.toml --confirm "$plan_id")
bay trial list
bay trial inspect "$attempt"
bay trial exec "$attempt" -- bash -ec 'printf "%s\n" reviewed > result.txt'
bay trial compare "$attempt" --path result.txt
bay trial import "$attempt" --path result.txt -n
bay trial import "$attempt" --path result.txt --confirm "$import_id"
```

**Compare before importing.** With the Trial and its original Draft stopped, `bay trial compare UUID --path src/lib.rs` shows size, mode and digest at creation (`base`), in the parent now (`draft`) and in the Trial (`result`). A missing file is `null`; a missing containing directory or an unsafe path stops the comparison. Select a shared file or an actual Trial result. A new top-level result that collides with an unshared Draft file is refused without reading that file. `unchanged` means all three agree. `matched` means both sides made the same change. `parent_changed` and `trial_changed` identify a one-sided edit; `conflict` means the two edits differ. This inspection grants no approval. A deleted file cannot be imported as a deletion.

Add `--text` **only in a private terminal** to include all three escaped contents, including any private changes made in the parent. Each file must be UTF-8 without NUL and at most 64 KiB. Compare before lease expiry or promotion. This uses the Trial's own Beginning, not a rolling parent checkpoint.

Use the `plan_id` from each separate preview. A new latest point invalidates an earlier approval. Once created, a Trial has an independent Beginning; rotating the parent history does not invalidate it. `import` accepts one regular file into a stopped Draft. For example, after selecting `src`, use `bay trial import "$attempt" --path src/lib.rs -n` to review just that file. An existing file must still match the shared input, including its permissions. A new file must be absent from the parent and either at the project root or in a directory shared at creation and still present. Hidden components, links and newly created directory trees are not imported. Promote instead to keep a larger result. Review changes to the parent or result again. Import preserves the reviewed file permissions, including executable bits. Bay stages the result under the parent's recovery journal and checks expiry immediately before replacing the Draft. If interrupted, run `bay checkpoint receipts` on the stopped parent before retrying. A committed import has a `trial:UUID` source and an Undo ID. Nothing reaches the original without Apply. For a Live parent or divergent work, keep an independent alternative instead:

```sh
bay trial promote "$attempt" --name alternative -n
bay trial promote "$attempt" --name alternative --confirm "$promotion_id"
bay trial discard "$attempt" -n
bay trial discard "$attempt" --confirm "$discard_id"
```

Promotion preserves the whole current project in a new offline Draft, not the Trial home or running processes. It blocks further execution in that Trial. Retrying the same promotion or discard confirmation does not duplicate the action. Discard removes only that attempt. If cleanup is interrupted after retirement, repeat the original discard confirmation. A missing entry in `bay trial list` alone does not prove cleanup finished. Each registry admits at most 16 retained Trials. `--ttl` is seconds (default 3600, maximum 86400); expiry cuts off execution, not storage. Inspect and explicitly discard expired or failed attempts. This is not a disk quota or automated cleanup service. The host adapter accepts the Trial UUID for bounded tasks, transfer, receipts and cancellation; it is not a delegated controller for an untrusted agent.

**Lost the discard confirmation?** Run `bay trial cleanup` on the host. It lists only UUIDs with private files still awaiting deletion after retirement. It does not list expired active Trials, completed discards or approval tokens. Review one with `bay trial cleanup UUID -n`, then run `bay trial cleanup UUID --confirm PLAN`. This authorizes removing **everything left under that retired root**, not a snapshot of individual files. It requires a valid local receipt and no active registration. If interrupted again, list and preview again; the original discard confirmation still works after completion.

**Find a parent's Trials.** Select the parent in `bay -i` and press **t** (lowercase), search `:trials`, or enter `trials` in `--plain`. The snapshot lists retained attempts by lease deadline, with their UUID, base checkpoint, input and tool counts, requested network and any promotion ID. It hides input names and model addresses. A lease deadline is not permission to run. Expired and promoted attempts still occupy space until discarded. Use `bay trial inspect UUID` in a private terminal to review the full metadata.

**Interrupted while creating or promoting?** First check `bay trial list` and `bay list --json` for a published result. Then use `bay trial cleanup --staged` to list inactive staging attempts. The staging UUID is **not** the destination UUID. Review `bay trial cleanup --staged UUID -n` and confirm with `bay trial cleanup --staged UUID --confirm PLAN` to remove that attempt’s remaining private copy, not a published result. If interrupted again, preview again. Active copies are locked. Unmarked, replaced or otherwise unverified directories are preserved; this command never sweeps old `.attempt-*` paths. Staging is temporary storage, not a checkpoint or a resume mechanism.

### Give one Trial a local model

Use a balanced Process parent with a trusted Chat Completions server on `127.0.0.1` and no credentials. Approve a short-lived route in the parent, then review the exact model, URL, discovery scope and expiry with the selected inputs and tools:

```sh
bay policy grant-model local --model qwen --url http://127.0.0.1:8080/v1/chat/completions --ttl 15m
bay trial create --path src --tool gents --model local -n
attempt=$(bay trial create --path src --tool gents --model local --confirm "$plan_id")
bay trial exec "$attempt" -- gents init --node-name test --model-name qwen \
  --tool-package minimal --backend-preset llama-cpp --openai-wire-api chat-completions \
  --inference-url http://127.0.0.1:48891/local/v1
bay policy revoke local
```

`--model` names the **parent route**, not the model ID. Every process in this Trial can send project data to that service. The broker also checks the local server's `/v1/models` endpoint for Gents readiness, returning only the approved model ID, not the rest of the catalog. Keep the loopback port under your control. Other grants, credentials and direct Internet access stay unavailable. Replacing the parent policy or changing its approved configuration invalidates the selection, even if you later restore the original text. Revoke before shutting down the service. After revocation, create a newly reviewed Trial to run again; you can still inspect and discard the old one. Promotion never carries the route into the new Draft. Trusted adapter clients must negotiate `trial_model` and pass `model: "local"` alongside the reviewed `provision` fields.

## Inspect a frozen desktop view

`bay desktop snapshot` reads the Rust registry once. Add `--git` for a local Git check, not a fetch. Pipe the result directly to **one** inspector. These experimental clients are separate from the CLI and the preview kit. Neither is required for `bay -i`.

```sh
# From the checkout. Build only the client you want.
cargo +1.100.0 build --locked --manifest-path tools/inspector/Cargo.toml -p bay-inspector-iced
bay desktop snapshot --git | tools/inspector/target/debug/bay-inspector-iced

# Alternative: the same snapshot format, rendered with the system webview.
cargo +1.100.0 build --locked --manifest-path tools/inspector/Cargo.toml -p bay-inspector-tauri
bay desktop snapshot | tools/inspector/target/debug/bay-inspector-tauri
```

Linux tests use X11 and software rendering. Iced needs the X11 and font libraries; Tauri also needs GTK 3 and WebKitGTK 4.1 with development files and `pkg-config` at build time. Neither needs a web server. **Ctrl+F** searches by name or UUID. Use **↑/↓** or click to select; **Esc** clears the filter. **Page Up/Down** scroll through the selected workspace. Read the capture time before acting. Close and run the pipe again to refresh.

In the Linux WebKit view, **Enter** moves from search to the selected row. Orca can announce selection changes and empty results; the native notification path needs ATK 2.50 or later. Identical labels include the UUID. GTK 3 `HighContrast` and `HighContrastInverse` are read at launch. The filled row stays selected while the double outline follows keyboard focus. Reopen after changing the GTK theme. These accessibility checks do not extend to the Iced prototype.

**Commands** or **Ctrl+K** opens a searchable host reference for the selected UUID in WebKit. Try `history retained` or `memory`. **Esc** returns to the library. These are examples, not buttons to run a command. Check the registry and UUID before using them in a trusted host terminal. `plan` and `config explain` can disclose host paths or arguments. `checkpoint list` and `config explain` require a stopped workspace and may finish pending recovery.

- Each row shows the workspace identity, Live or Draft, barrier, phase, settings warnings, available memory and process observations, and up to five recent checkpoint events. **VM custody** is not a guest health check. **Unavailable** is not zero. A checkpoint count is not proof of recoverability. Use `bay status` and `bay terminals` on the host to investigate warnings.
- This is a sequence of observations, not an atomic freeze. Contradictory workspace state can leave one UUID without details. A registry change can invalidate the entire export. No selection authorizes an operation or attaches a terminal.
- Keep snapshots private. They include names, UUIDs and work activity, not paths, command lines, checkpoint notes, conversations, credentials or terminal output. Both clients accept only schema 1 on standard input, up to 512 rows and 2 MiB. A valid file is not proof of origin. Run trusted binaries only: read-only describes the interface, not OS isolation of a desktop program running as you.

See the [Linux comparison](../acceptance.md#desktop-inspectors) for measured limits.

## Private host adapter

`bay adapter` reads framed requests on stdin and writes replies on stdout. **Only a trusted host client** should launch it. Do not give the pipe, registry or host binary to a workload. The v1 batch capability is for a **stopped Process Draft with network off**. It refuses Live, other barriers and other network modes rather than converting them. Use `bay` for interactive sessions. This adapter does not attach to a terminal, run a daemon or authorize a new agent.

Use `bay_execution::Client::connect` with the child's stdout, stdin and required feature names. Call `inspect` with the workspace UUID to obtain the exact owner, generation and policy binding for `run` or `download`. Give each mutation a new operation UUID. A retry with the same binding, operation, task and input returns the receipt **without** replaying the program or storing its output. Different inputs are stale. After a disconnect use `receipt`, not a new operation. `lost` means the effects are uncertain. Review the files before doing more work.

Each pipe checks the registry directory identity and owner before dispatching each request. If the directory is missing, replaced (even by a copy with the same owner), or its owner can no longer be confirmed, the pipe stays `stale` even after the original returns. Close it, independently check the binding and reconnect. Stop clients before moving a registry; this check does not make registry replacement during an active request safe.

`inspect`, `download` and `run` do not settle an interrupted Restore or take over a previous supervisor. A busy workspace returns `capacity`. If stopped custody, history or an exchange cannot be verified, `cleanup_pending` returns no data or new execution receipt. Preserve both project versions and review recovery on the host before inspecting again. Use `receipt` to check an earlier request; a blocked inspection says nothing about its outcome.

- `exec` takes literal argv, the configured project working directory, binary stdin, a deadline of 1–300000 ms and a per-stream output limit. It drains additional bytes, marks truncation and reports exit, signal where available, wall time and available cgroup measurements. Normal stop checkpoints still apply. A second pipe can request `cancel` and query the receipt until cleanup completes. `cancel_requested` alone is not proof of shutdown.
- `provision` creates a Trial from a reviewed template. Require `trial_lifecycle` and, for named binaries, `trial_tools`. For example, preview `bay trial create --id PARENT --path input --tool gents -n` and send `parent` (UUID), `point: "latest"`, `paths: ["input"]`, `tools: ["gents"]`, `ttl: 3600`, the preview's `plan_id` as `approval` and a fresh `operation` UUID. Omit `tools` for no binaries. Changing the selection requires a new review and operation. Use `dispose` with the original operation and approval to retire that attempt.
- `checkpoint` records a manual point. `upload` creates a new file or tree, never overwrites an existing destination. `download` returns a manifest and bytes. Select project-relative paths only. A bundle starts with its root at `""`; subsequent entries are relative to it. Concatenate file contents in manifest order. Validate the returned sizes and SHA-256 digests.
- Each frame starts with a kind byte and a big-endian 32-bit payload length. Begin with JSON (kind 1) `{"major":1,"required":["batch"]}` and read a JSON welcome. For each request send JSON then input (2); read JSON then stdout or download bytes (3), then stderr (4). Send even empty frames. JSON is limited to 64 KiB, binary frames to 8 MiB each. Unknown versions, required features and unexpected fields close the pipe. [Rust types](../../crates/bay-execution/src/lib.rs) and [client examples](../../crates/bay-cli/tests/adapter.rs) define the messages.

### Read-only workspace status

A trusted host display can launch `bay adapter status UUID` and require `workspace_status_v1`. Use `client.status(&owner, uuid, generation, false)` for a fresh compact observation. To permit local Git checks instead, launch `bay adapter status UUID --git`, require `workspace_status_git_v1` and pass `true`. These are separate permissions, not a runtime switch. Neither pipe accepts terminal, resource, transfer or execution requests.

A `status` request takes `owner`, `workspace`, `generation` and `git`, with empty binary input. The output wraps the [compact JSON](#actions-and-resources) in `status` alongside a host boot-clock `monotonic_ms` sampled before inspection. At two seconds the adapter returns `timed_out` without data; the same pipe can serve another request. The Rust client also rejects delayed or future readings. Refresh only while visible. A stale connection must be closed and the binding reviewed again, including after a rename. Do not infer pane ownership or grant control from a label.

### Recent checkpoint events

For a trusted host display launch `bay adapter history UUID`, require `checkpoint_history_v1` and call `client.history(&owner, uuid, generation)`. The `history` action carries `owner`, `workspace` and `generation` with empty input. It returns the retained count and up to five newest retained events: sequence, cause, protected and pinned flags, and saved or incomplete conversation coverage. No labels, paths, conversation IDs or contents. Protection can be outside this window. Sequence numbers restart after Reset; replace the display on refresh, never use them as restore IDs.

A sample expires after two seconds on the host boot clock. `capacity` means the history lock was busy; retry later. `setup_failed` means the timeline could not be read safely, including when recovery is pending. Neither means empty history. The reader never repairs history or verifies file payloads. Reconnect after `stale`. No start, file inspection or restore authority travels over this pipe.

### Read-only Trial inventory

Launch `bay adapter trials UUID` for one parent. Require `trial_inventory_v1` and call `client.trials(&owner, uuid, generation)` with the approved parent identity. The `trials` request carries `owner`, `workspace` and `generation`, with empty input. An empty list means no registered children, not that cleanup has finished. A failed inspection is **not** an empty list. Retry `capacity` on the same pipe when the registry writer finishes. Reconnect after a stale binding.

Each child includes its UUID, base point, expiry (Unix milliseconds), expired flag, promotion reference if present, input and tool counts and whether model access was configured. No file names, content, tool names or provider addresses are returned. Expiry is evaluated at `observed_unix_ms`; the host and client reject samples aged two seconds on the boot clock. This is a snapshot, not permission to run a Trial, import results or dispose of it.

### Read-only Resources pipe

For a local status display, launch `bay adapter resources UUID` with the **workspace UUID**, not its name. Require `bay_execution::resources::FEATURE` (`resources_v1`) at connection time. Use the trusted owner from `bay owner`, the UUID and the `generation` from `bay status UUID --json` to call `client.resources(&owner, uuid, generation)`. Send `{"op":"resources","owner":"…","workspace":"…","generation":1}` as the request's `action` with empty input. A `ready` reply carries the same typed JSON sample as `bay resources UUID --json` in its output frame. `ready` means the observation was delivered, **not** that a workload is running.

The pipe accepts no execution, start, transfer or other workspace requests. Replacing the registered directory or changing its configuration retires the connection on observation. Recheck the UUID and generation and reconnect, never follow a changed name. Sample only when visible; use the host boot clock and run epoch, not a wall-clock timestamp. `stopped` and `unavailable` have no run counters. A stalled reader cannot keep a workload alive or force a backlog of measurements.

### Read-only broker traffic pipe

Use `bay adapter traffic UUID` with `broker_traffic_v1` and `client.traffic(&owner, uuid, generation)`. This permission is separate from `resources_v1`. Only the `traffic` request with that owner, workspace UUID, generation and empty input is accepted. There is no permission to send requests, grant a route, start a terminal or execute a task.

`traffic.state` is `observed`, `stopped`, `disabled`, `unsupported` or `unavailable`. Only `observed` carries `run_epoch`, `from_workspace_bytes` and `to_workspace_bytes`. These are cumulative **broker socket** bytes including refusals, not external traffic or billing. Ignore repeated samples with the same `monotonic_ms`; never subtract totals across epochs. Read only while visible. The terminal supervisor shares its one-second sample across clients. A sample aged two seconds is no longer usable. Reconnect after `stale`.

### Read-only terminal occupancy

Launch `bay adapter terminals UUID` separately and require `bay_execution::terminals::FEATURE` (`terminal_occupancy_v1`). Call `client.terminals(&owner, uuid, generation)` using the same trusted inputs. The `terminals` action has no binary input. Neither observation pipe can request the other's data.

A supervisor reading already two seconds old arrives as `unavailable`. If a valid sample ages out while the adapter prepares its response, the host returns `timed_out` without a payload. Retry on the same pipe. `stopped`, `unsupported` and `unavailable` carry only `state`, never a run ID or viewer counts. The Rust client rejects contradictory fields. Rust callers match these as `Occupancy::Stopped {}`, `Occupancy::Unsupported {}` and `Occupancy::Unavailable {}`; the JSON format is unchanged.

`observed` identifies the run epoch, primary terminal (`controlled`, `detached` or `absent`), number of viewers and extra shells, how many extra shells are attached, and whether a control request or supervisor problem needs attention. No shell IDs, leases, error text, terminal contents or process IDs. A missing primary does **not** prove an empty run. `stopped`, `unavailable` and `unsupported` carry no occupancy counts. The client rejects observations two seconds old or older. Refresh before showing a live state. This is not authority to attach, focus, stop or transfer a session.

### Harbor offline fixture

The [Harbor provider](../../tools/harbor/bay_harbor.py) uses `import_path = "bay_harbor:BayEnvironment"` with `tools/harbor` on the trusted Python import path. Use Harbor 0.28.0, an empty environment definition, Linux and explicit `no-network`. Supply trusted host options `bay` (absolute executable), `registry` (private registry), `parent` (UUID), `point`, `paths`, `ttl` and `approval` (the exact Trial creation preview ID). Never accept these options from task content. A fresh instance provisions a separate Trial with the approved inputs. `stop(delete=False)` keeps the files until explicitly discarded, subject to expiry. `delete=True` authorizes disposal of that automated attempt, not the template.

Run `python -I tools/harbor/qualify.py --bay target/debug/bay` from a Python environment with Harbor installed. The adapted arithmetic fixture compares a no-op leaving an incorrect initial answer untouched and a reference solution with native controls. It uses separate verifier Trials and checks missing evidence and deadlines. This does not qualify an unmodified benchmark, arbitrary Docker builds, a model or a privileged installer. Provide commands as Bash text, use `/work/repo`, and transfer to new paths only. Downloads are private, non-executable data. Unsupported users, resource settings, mounts and Internet access are refused.

### Compare signed model requests

Only one lab may claim the same model file at a time. A busy fixture, memory pressure or a low disk reserve aborts the run; resolve contention before starting a new comparison.

Use the [pinned model fixture](../acceptance.md) (`llama/llama-server`, runtime libraries and `cache/qwen-verified.gguf` under `BAY_E2E_FIXTURES`), a trusted Gents rc8 executable and a delegated user scope. The stock Gents print command may try to manage a user service. This lab starts a private node explicitly and submits a signed request to its GraphQL endpoint instead.

```sh
systemd-run --user --quiet --scope -p MemoryMax=5G -p MemorySwapMax=0 \
  -p TasksMax=512 -p CPUQuota=400% python3 -IB scripts/rust-inference.py \
  --bay target/release/bay --gents /absolute/path/to/gents
```

Both runs use new homes, the same model and prompt, minimal tools, no host bash, and separate cold llama.cpp processes. The native control runs Gents without Bay inside a disposable bubblewrap namespace with a private relay to the test server. It is **not** an unrestricted host baseline. Compare `wall_s` (launch, init, request, shutdown), `max_child_rss_kib` (largest child, not total RAM) and `private_kib` (allocated files, excluding shared binaries and model weights). A wrong answer is a model result. Missing terminal output or no token generation is a failed infrastructure check.

With Harbor 0.28.0 installed, append `--harbor` to run the [adapted model case](../../tools/harbor/local_grade.py). The host supplies reviewed `tools` and `model` options. Only `allowlist` with `allowed_hosts = ["127.0.0.1"]` in both policies permits the model, and only through the selected broker route. The agent can't select the provider or use the provider's host network. A fresh `no-network` verifier receives only the answer and ordinary checkpoint input, not the agent's home, tools or model. This uses Harbor's agent and environment factories, not the upstream Gents root installer or an unchanged benchmark suite.

Harbor starts a third cold model process, so neither prior prompt caches nor generation counters carry over. If the host pressure gate interrupts a comparison, report it as incomplete, not a zero grade.

<details>
<summary>What did the local check actually demonstrate?</summary>

One signed arithmetic request asking for `21 × 2` on Linux with Gents rc8 and the pinned Qwen model. Each arm logged two token generations and returned the required terminal answer, `42`.

| Run | Wall | Turn | Largest child RSS | Private allocation |
| --- | ---: | ---: | ---: | ---: |
| Process Trial | 8.283 s | 6.628 s | 549,556 KiB | 792 KiB |
| Native control | 8.805 s | 6.725 s | 587,968 KiB | 740 KiB |

The Harbor agent ran separately against a third cold server (two generations, 6.588 s turn). Its isolated verifier returned `1`; the no-op and reference controls returned `0` and `1`. These observations are not throughput, general coding quality or a performance guarantee. They exclude enrollment, model loading and the shared executable. A cold model process does not clear the host filesystem cache.

</details>

### Qualify the Gents evaluation node

This is a [separate provider patch](../../tools/gents/rc8.patch), **not** a flag in the published Gents binary. Use the [rc8 source archive](https://github.com/gents-ai/gents/archive/refs/tags/v1.0.0-rc8.tar.gz) and the matching Linux x86-64 release binary. Both are checked by digest. Supply a **new** checkout directory. The smoke test uses Cargo offline for the controller; cache its dependencies first.

```sh
python3 -IB tools/gents/prepare.py "$archive" .build/gents-private
systemd-run --user --quiet --scope -p MemoryMax=5G -p MemorySwapMax=0 \
  -p TasksMax=512 -p CPUQuota=300% python3 -IB tools/gents/qualify.py \
  --checkout .build/gents-private/gents-1.0.0-rc8 \
  --bay target/release/bay --gents "$gents" --model
```

Without `--model`, the lifecycle drill stays offline. The [qualification driver](../../tools/gents/qualify.py) compiles the actual rc8 `NodeControl` interface with Bay's implementation. It uses a new synthetic node store, signed GraphQL requests, abrupt termination, same-identity restart, graceful stop and controller loss. The optional turn uses the same local Qwen fixture as above. This checks the controller with a real node, **not** Gents's full suite runner, scoring or optimizer.

For the [linked host runner](../../tools/gents/README.md#exercise-gents-own-grader), add `--runner /path/to/patched/gents` with `--model`. This separate check uses Gents' own suite execution and scoring. The read-only rc8 canary passed one synthetic arithmetic case. No change to an installed Gents CLI is required.

Restrict use to a trusted single-user lab. The helper exposes an ephemeral host loopback listener for the evaluator, not a remote service. It must be able to rename the two dedicated private directories into the Trial on the **same filesystem**. Keep the signing client separate. A missing cleanup receipt or unsafe output can leave data inside the private Trial. Stop work, inspect the reported Trial and both directory locations, and recover the store and project before confirming discard. Never point this at a personal home or an existing Gents account.

## Keep an encrypted input outside the workspace

Stop the Bay. Choose an independent, trusted native `age` executable, its verified SHA-256 and a recipient you control. Use a public X25519 or hybrid recipient, not an identity, plugin or SSH key. Capture a **new** private input, never a secret already exposed to a project. Choose a lowercase slot, not a sensitive filename.

```sh
bay sealed capture schema --id api --from /private/input --recipient "$public" --age /usr/bin/age --age-sha256 "$pin" -n
bay sealed capture schema --id api --from /private/input --recipient "$public" --age /usr/bin/age --age-sha256 "$pin" --confirm PLAN
bay sealed list --id api
```

Preview checks metadata without reading the input. The path and public recipient appear in the operator's command line, not the receipt. Use one operator-owned regular file (0400 or 0600, at most 1 MiB), no links, outside Bay storage, registered sources, bindings, tracked profile inputs and runtime trees. Linux must grant a read lease and Bay must be able to rule out alternate mounts. Concurrent writers, changed approvals and helper mismatches abort capture.

Every capture creates a separate revision in `$BAY_HOME/sealed/UUID`. No reader or guest grant is created. Neither a checkpoint nor a workspace or group backup includes these records. `bay manifest`, migration previews and group backup reviews show how many revisions are `local_only`, `withdrawn` or `eligible_for_separate_export`. The last category still needs separate approval. Withdrawal changes `policy_sha256` and invalidates the review even though the encrypted bytes and `inventory_sha256` stay the same. Group inventory uses opaque dependency IDs. Trash and purge retain the separate records; export what you need **before** retiring the workspace. Keep recovery identities separately.

**Prove you still have the right key.** Stop the workspace. Use one native, unencrypted `age-keygen` identity (at most 16 KiB, same location and permission rules as capture) and a trusted, independently pinned `age` executable. No plugins, SSH keys or key bundles.

```sh
bay sealed verify REVISION --id api --identity /private/recovery.key --age /usr/bin/age --age-sha256 "$pin" -n
bay sealed verify REVISION --id api --identity /private/recovery.key --age /usr/bin/age --age-sha256 "$pin" --confirm PLAN
```

Preview checks identity metadata, not key bytes. Compare the recipient and ciphertext digests with your trusted records. Confirmation consumes one attempt, even on a wrong key. Bay authenticates the complete local envelope and checks the workspace, revision, slot, portability, length and padding. Success returns just the revision and `verified: true`. No plaintext file, reader permission or export is created. The trusted host and helper process plaintext in memory; this is not protection from the host, memory inspection or swap. Verification also works on local-only and export-withdrawn revisions. It says nothing about an external backup. If verification fails after access begins, `sealed audit` shows an incomplete attempt (`unknown`); inspect privately, then use a new preview.

**Use a private rule without giving it to the project.** A host operator can validate one flat JSON record against a local sealed `record-v1` rule. This is not general JSON Schema. For example, capture the following private file as above:

```json
{"type":"object","properties":{"title":{"type":"string"},"count":{"type":"integer"}},"required":["title"],"additionalProperties":false}
```

Review the exact input yourself before approving. In a trusted host terminal, redirect the same record twice:

```sh
bay sealed validate REVISION --id api --identity /private/recovery.key --age /usr/bin/age --age-sha256 "$pin" -n < record.json
bay sealed validate REVISION --id api --identity /private/recovery.key --age /usr/bin/age --age-sha256 "$pin" --confirm PLAN < record.json
```

A successful operation prints only `true` or `false`; an error is **not** a negative verdict. Each confirmation covers the exact bytes, even whitespace. Rules and records are each limited to 64 KiB and 128 distinct nonempty field names (128 UTF-8 bytes each). Use exactly the object form shown, with optional `required` naming distinct declared properties. Each property has only `type`: `string`, `integer` (signed 64-bit JSON integer), `boolean` or `null`. Nested records, arrays, floating-point literals, duplicate keys, references, plugins and unknown rule keywords are unsupported. Extra record fields produce `false`.

This is a stopped, host-only operation. No guest route, network request, persistent grant, or use of inert kit records. Even one answer can reveal private information. Bay permits at most **eight** validation attempts per local revision, counting incomplete attempts after durable intent. Rejection before intent does not spend a use. The count lives in the host audit history; it cannot survive rollback of that history. A recovery proof is separate and cannot authorize validation.

**Before spending an attempt**, check `review.validation_budget` in the validation preview. `remaining` includes the attempt being reviewed. Use `bay sealed audit --budget REVISION --id api` to check the same counts without a record or key, even after exhaustion. `unknown` attempts count against the limit; denied requests do not. `bay sealed audit --unknown --id api` lists incomplete decisions for all sealed operations. Neither command retries anything.

For an independently recoverable copy, add `--portable` to **both** capture commands. Then approve the exact revision and a new file in a private folder outside Bay and its projects:

```sh
bay sealed export REVISION --id api --out "$disk/input.age" -n
bay sealed export REVISION --id api --out "$disk/input.age" --confirm PLAN
```

Only the ciphertext is copied. No private key or host binding travels. Holders of the recipient identity can decrypt it without Bay; this access cannot be revoked remotely. Save a trusted copy of the expected ciphertext digest separately. Listing verifies local hashes, not publisher identity or decryption. For independent recovery authenticate the entire age stream first. Check the first JSON line (`version: 1`, `workspace`, `slot`, `revision`, `portable`, `length`) against the expected record. Take exactly `length` binary bytes after the newline and check zero padding to a total of 1 MiB + 256 bytes. Never feed partially verified output to a tool.

To stop **future Bay exports here**, withdraw a portable revision. Use its revision UUID, not a slot name. Review the effect before confirming:

```sh
bay sealed withdraw REVISION --id api -n
bay sealed withdraw REVISION --id api --confirm PLAN
bay sealed list --id api
```

`portable` records the original choice. `export_withdrawn_unix` means export is now blocked, including previously previewed exports. Repeating the same confirmation after a lost reply returns the recorded withdrawal if the approved configuration still matches. The ciphertext stays in the local inventory. No undo: capture a new revision for future exports. This is local policy, not cryptographic erasure. It cannot recall an earlier export, invalidate a recipient key or prevent an operator from restoring a pre-withdrawal registry. Older controllers may refuse to inspect withdrawn revisions.

**Interrupted withdrawal.** Once Bay records a withdrawal intent, both direct and kit exports stop, even if the directory change has not landed. `sealed list` shows `withdrawal_pending: true` in this case, and backup reviews exclude the revision from export eligibility. Finish the withdrawal with the original confirmation or request a new review if settings changed. This does not clear an earlier `unknown` audit record. A denied request alone does not withdraw anything.

**Check disclosure history.** `bay sealed audit --id api` reads local decisions, separately from `sealed list` (retained revisions). Preview does not create an event. Bay records a durable intent before reading an approved input or staging an export. `completed` means the local operation finished, `denied` records a stale confirmation, and `unknown` means Bay has no completion record. Inspect the inventory and destination before requesting a fresh preview. Export approval is single-use once an attempt begins, even if someone later removes the output. A failed prerequisite or malformed command may be refused before the decision stage.

**Check custody from the library.** Press **K** in `bay -i`, search **Sealed inputs**, or type `sealed` in plain mode. This checks the selected Bay's local ciphertext and capture log on demand. It shows counts, not revision IDs, slot names, paths or data. A pending withdrawal blocks export of that revision. An unknown capture is neither success nor failure, even when its ciphertext is present. This does not decrypt inputs, test your identity or check backup coverage.

**Is a captured input missing?** `bay sealed audit --inventory --id api` compares the local capture log with verified ciphertext receipts without opening an identity. If `completed_missing` lists a revision, `sealed list` and portable coverage reviews refuse to report a complete inventory. Preserve the registry and recover the original sealed directory with its receipt from a trusted host backup. An exported `.age` file alone is not that directory. `unknown_retained` and `unknown_absent` distinguish interrupted captures without changing the original decision. `unattributed` means no corresponding capture decision was found, for example on an older registry. `pending_withdrawals` lists blocked revisions awaiting withdrawal. The check cannot detect loss of both the receipt and audit trail, or prove that a key can decrypt the data.

The private `$BAY_HOME/sealed-audit/UUID` records identify operator UID, workspace, generation, policy digest, time, operation, revision and correlation ID. They exclude filenames, keys, approval tokens and content. They stay on the host; they are not an external tamper-proof log. An administrator rolling back or deleting registry state can also roll back this protection.

## Inspect a workspace group

A group names a selection, not a shared filesystem. Stop the proposed members before confirming membership. `update` replaces the **whole** selection. Names resolve to UUIDs, so renaming a member does not change the selection. Restoring a quarantined member makes that same ID visible again. Adding a new Bay with its old name does not.

```sh
bay group create backend api database -n
bay group create backend api database --confirm PLAN
bay group list
bay group show backend
bay group memberships "$workspace_uuid"
bay group check backend
bay group writers backend
bay group update backend database worker -n
bay group update backend database worker --confirm NEW_PLAN
```

To forget just the selection, use `bay group remove backend -n` and then `bay group remove backend --confirm PLAN`. Review the group UUID, revision and member IDs. Removal works even if a member is quarantined or missing. It does not stop sessions, purge files or revoke grants. It also does not erase encrypted backups, but `group receipt` can no longer verify that original selection. Recreating the name gives it a new ID.

Review `previous`, `proposed` and `plan_id` before confirming. `show` reports a membership revision, unavailable UUIDs, approved barriers and dependency IDs without exposing raw host paths. A declared dependency is not proof that its bytes are available. External writers and mount aliases are unknown; group Move is unsupported.

**Which groups depend on this Bay?** Press **G** in the library, search `:groups` or type `groups` in plain mode. `bay group memberships UUID` lists only matching group names, IDs and revisions, even if the workspace has since been quarantined or purged. An empty array means no selection references that ID. It says nothing about workspace existence or backup health.

Use `bay group check backend` after recovery or before a backup. It reads each stopped Draft separately, without starting a provider or repairing files. **Read the JSON `ok` field**; command success means the report was produced, not that every member passed. A blocked member reports a reason without hiding the other results. `verified_points` and `verified_ancestry` count checked saves; null means verification failed. `image_verified` is null for Process and false for a missing or mismatched image. Check again after installing images. Current tree readability is not equality with a checkpoint. This is not a consistent group snapshot, an application health check or permission to start a writer.

`tool_unavailable` means Bay could not resolve a staged tool or the configured managed entry. Check the host installation against an independently saved [tool recipe](#rebuild-a-toolchain). The check uses the launcher's file and pin validation without running executables. It does not test shared libraries, arbitrary commands or shell startup. VM entries use their guest image, not dormant host tools.

`cwd_unavailable` means the Process, Container or gVisor launcher cannot resolve the approved working directory under the private project. Check for a moved directory, symlink or mount change. Restore the directory or review a different `entry.cwd` before reopening.

`conversation_unavailable` means Bay could not verify native launch metadata, including a pending OMP or Pi switch that must be saved before opening a different entry. Inspect `bay entry status --id ID` before selecting another conversation or recovering a checkpoint. A new entry needs no prior selection, but its discovery and marker directories must be usable if present. The group report omits conversation IDs, paths and text. It never starts a harness, selects a replacement, repairs a torn record or authenticates encrypted checkpoint contents.

`writers` checks the approved Live and exchange-enabled original folders against the registered Bays. It detects identical or nested paths and matching directory identities. It lists only selected UUIDs; an overlapping Bay outside the selection contributes a count, not its name or path. A private Draft without exchange is not a writer of its seed directory. `root_observed` means the configured directory was found, not that it is still the one mounted. Missing roots, aliases and external programs prevent a claim of exclusive access. A zero outside count is **not** a clearance to move; the report never stops a writer or expands the group.

Host clients can require `group_inventory_v1` during `bay adapter` negotiation and call `Client::group_inventory` with a trusted registry owner, group UUID and exact membership revision. A stale selection returns no graph. The response is a read-only observation like `group show`, never permission to open a terminal, grant access or copy data.

For the deeper check negotiate `group_check_v1` as well. Pass the trusted owner and that inventory to `Client::group_check`. The client compares the exact ordered IDs, approved generations and barriers of inspected members. A changed generation requires refreshing the inventory. A blocked member can still be reported without opening it. A report with missing members, inconsistent totals, a claimed runtime probe or a writer transfer is rejected.

For overlap review, negotiate `group_writers_v1` and call `Client::group_writers` with the trusted owner and inventory. Review `outside_selection` counts and the selected UUIDs in `shared_with`. The client checks membership, access types and reciprocal overlaps. An unavailable member requires a fresh review. Membership revision does not freeze the filesystem or workspace settings. Even a complete scan with zero overlaps leaves external writers unknown; it never authorizes a move.

**Back up the entire selection.** Stop every member, finish pending updates and keep outside writers stopped. One Live, unavailable, busy or inconsistent member blocks the group. If a default, followed profile or workspace setting changes after preview, Bay refuses the backup without adopting the change. Inspect `bay config refresh --id ID -n`, resolve the pending input and preview the group again. Use private, absolute paths outside the registry and original folders. Keep the key separately from the backup.

```sh
bay group backup backend --key "$keys/recovery" --out "$disk/backend.bay" -n
bay group backup backend --key "$keys/recovery" --out "$disk/backend.bay" --confirm PLAN
# Use backup_sha256 from the successful backup receipt, kept separately.
bay verify --key "$keys/recovery" --sha256 "$backup_sha256" "$disk/backend.bay"
bay import --key "$keys/recovery" --sha256 "$backup_sha256" --out "$disk/inspect" "$disk/backend.bay"
```

One authenticated archive contains the reviewed membership and revision, portable settings, each project, private home with the usual exclusions and retained local history. Bay holds all member locks and verifies the encrypted kit before publishing. It adds no checkpoint and does not prune history. Import publishes `group.json` and one inert directory per UUID together, never a partial group or active registry. A group kit is not a single-Bay fork. It does not include host originals, shared tool binaries, image layers, external volumes, live memory, credentials from the broker or access grants. Keep the toolchain and independent recovery material separately. A different filesystem alone does not prove a different failure domain.

Keep both key and output outside every member's original and shortcut folders. Before publishing, Bay checks the reviewed members, key revision and output directory again. A changed review cancels publication. Store `backup_sha256` separately to distinguish this exact kit from a different valid backup of the same group. Use `--sha256` with `bay fork` as well when recovering a single member.

### Recover the entire group as offline Drafts

Recover the group into a **new, nonexistent registry**. The output's parent must already be private (0700). Use absolute paths and the digest from the trusted backup receipt. The original registry need not exist.

```sh
bay group fork --key "$keys/recovery" --sha256 "$backup_sha256" --out "$disk/new-registry" "$disk/backend.bay" -n
bay group fork --key "$keys/recovery" --sha256 "$backup_sha256" --out "$disk/new-registry" "$disk/backend.bay" --confirm PLAN
BAY_HOME="$disk/new-registry" bay group show backend
BAY_HOME="$disk/new-registry" bay ancestry --id api
```

A whole-group fork creates a **new directory**, not a mounted vault. Use trusted encrypted storage for its destination and staging parent. A reserved vault name, backing directory or path beneath either is refused. To restore into an already mounted Bay vault, use a separate `bay fork --member` for each selected workspace; this does not rebuild group membership.

The preview authenticates and privately extracts the whole kit. Confirmation prepares all members before publishing the registry in one no-replace rename. Budget failures, unsupported barriers and collisions cannot publish a subset. Allow room for extracted files and each new Beginning. The group keeps its name and membership under new UUIDs. Each Bay starts offline with a shell, private files and separate ancestry. Reinstall tools and approve settings before use. If the reply is lost, inspect `group-fork.json` in the new registry for the old-to-new ID mapping. Never assume a failed reply means the output is absent.

**Mixed barriers:** the new registry has no runtime images. By default missing images block recovery. Add `--defer-images` to both preview and confirmation to keep each original barrier and exact image pin without installing it. Review `members[].barrier` and `requires_image_install`. This is offline file recovery, not a boot test. Install the matching image in the **new** registry before opening an image-backed Bay. The flag never substitutes Process, imports a VM disk or grants access to an old registry. A changed flag requires a new approval.

This is a fork, **not a move**. It does not revoke the old registry, authorize shared writers or transfer live terminals. Keep the old archive independently.

If confirmation was interrupted, check the destination **before retrying**. Supply the plan ID you approved and the separately saved digest, not values copied from the destination:

```sh
BAY_HOME="$disk/new-registry" bay group receipt --plan-id PLAN --sha256 "$backup_sha256"
```

This read-only check compares the saved mapping with the initial group revision, current UUIDs, owner, per-member receipts and protected ancestral checkpoints. It returns the original mapping, not current names or a guarantee that today's working files still match. A changed selection or missing member fails the check. Inspect the registry and independent archive instead of overwriting it. This is local consistency evidence, not a signature or a transfer of authority.

### Recover just one group member

Use `bay verify` to find its UUID, even for a one-member kit. Pick a new name on the recovery host.

```sh
bay fork api-recovered --key "$keys/recovery" --member "$uuid" "$disk/backend.bay" -n
bay fork api-recovered --key "$keys/recovery" --member "$uuid" "$disk/backend.bay" --confirm PLAN
bay ancestry --id api-recovered
```

Bay checks **the entire encrypted kit**, including members you did not select, but extracts only the selected member. A different kit invalidates approval. As with a single-project fork, install the exact image first or use `--defer-images` on both calls for offline file recovery. Bay preserves the barrier and refuses to run with a missing or different image. You get a fresh offline identity and shell, independent Beginning and retained ancestry. The original group, bindings, peer channels and grants do not follow. This is a fork, not a handoff.

## Recreate settings without copying a project

Use **`bay kit`** to start a *new, empty* Bay with the same approved profile files, barrier and local checkpoint and shutdown rules. Use `bay export` instead to keep your project, private home and history. A settings kit cannot recover unfinished work. This feature is newer than the frozen D6 evaluation kit.

**On the source host.** Stop the Bay. Prepare independent private directories (`0700`, absolute paths, no aliases) for keys and archives, outside the registry, project trees, bindings and tracked profile sources. Generate new keys once, not on each backup. Keep the signing key on the source. Give the receiving operator the printed public key over a trusted channel and the recovery key separately from the archive.

```sh
umask 077
bay keygen "$keys/settings.key"
bay profile keygen --out "$keys/settings.pem"  # prints the public signer
bay kit export --id demo --key "$keys/settings.key" --sign-key "$keys/settings.pem" \
  --out "$disk/demo.kit" -n
bay kit export --id demo --key "$keys/settings.key" --sign-key "$keys/settings.pem" \
  --out "$disk/demo.kit" --confirm "$export_plan"
```

Read `review.inventory` before confirming. `source` and `generation` identify the approved lock, not pending changes. `pins` are fixed snapshots, even for followed profiles. The kit includes the originally approved text of managed and seed files, **not** local edits. Profiles can contain startup scripts and arguments. Treat the kit as sensitive. It contains the reconciled broker decision history, not usable routes, authentication headers or a record of every historical settings revision.

- `dependencies` lists the Linux host requirements, pinned provider image and standalone executable hashes. Save [a separate tool bundle](#rebuild-a-toolchain) if any tools are listed. The image, host `/usr`, Bay installation and tools are **not embedded**.
- No sealed records by default. Repeat `--sealed UUID` on both commands to include specific portable, unwithdrawn age ciphertexts. This is an audited export. The original recipient can still decrypt each copy independently of Bay. Revoking future exports cannot recall copies already sent. The total signed payload is limited to 32 MiB.
- The output must be new. A failed or interrupted confirmation can consume the approval. If a file exists, verify it before deciding whether to export again. Never delete the previous known-good copy to make room for a retry.

**On the destination.** Use an initialized registry. Check the signer against your independent copy. A valid signature identifies the signer, not the latest version or the safety of a shell startup file. Compare `inventory_and_policy_sha256` with the saved review. In a private terminal use `--show-profiles` to inspect the approved text, including scripts, before authorizing installation.

```sh
bay kit verify "$disk/demo.kit" --key "$keys/settings.key" --signer "$public"
bay kit verify "$disk/demo.kit" --key "$keys/settings.key" --signer "$public" --show-profiles
bay kit restore fresh "$disk/demo.kit" --key "$keys/settings.key" --signer "$public" -n
bay kit restore fresh "$disk/demo.kit" --key "$keys/settings.key" --signer "$public" \
  --confirm "$restore_plan"
bay plan fresh
bay open fresh
```

Install the exact approved image first when one is named. For staged tools, add `--artifacts "$disk/toolkit"` to both restore commands. Verification alone does not test local provider availability. Restore refuses missing or changed dependencies. Review the new name, proposed UUID, storage warning and changes. Do not reuse the export approval.

**What changes:** a new UUID, Draft, empty Beginning, shell in the project root, network off, per-Bay settings approval, no binding, no exchange, no automatic agent, no inherited grants or peers. The old entry kind and network mode are inventory, not launch instructions. Imported immutable profile revisions never advance local channels. Review profile updates and change entry settings separately. Startup files may execute on first open.

**After an interruption:** check `bay status --id UUID` for the reviewed UUID before retrying. A published workspace missing its registration needs `bay registry backfill -n` and separate approval. A pre-publication failure can leave unused immutable objects and private staging data, not a second running Bay. Recovered `kit-records/` under the host workspace record holds the inventory, `policy.json` and any `<revision>.age` files. These are inert, not agent files, reissued grants or newly exportable sealed revisions. Keep the original kit; later workspace exports do not carry this directory.

**Check one recovered input** while the new Draft is stopped. Use `inventory.source` and the matching `inventory.sealed[]` revision and `ciphertext_sha256` from the independently signature-verified `bay kit verify` result, not from a local directory listing. Get the original slot from your trusted source records.

```sh
bay sealed verify "$revision" --id fresh --kit-source "$source_uuid" --slot schema \
  --ciphertext-sha256 "$ciphertext_digest" --identity /private/recovery.key \
  --age /usr/bin/age --age-sha256 "$pin" -n
bay sealed verify "$revision" --id fresh --kit-source "$source_uuid" --slot schema \
  --ciphertext-sha256 "$ciphertext_digest" --identity /private/recovery.key \
  --age /usr/bin/age --age-sha256 "$pin" --confirm "$plan"
```

The [same native identity rules](#keep-an-encrypted-input-outside-the-workspace) apply. Bay checks the exact encrypted copy and the **original** UUID inside it. The **new** UUID owns the audit record, not the input or an export permission. `sealed list` does not acquire an entry. This command checks the supplied pin, not the kit signature; always verify the signed kit separately.

## Rebuild a toolchain

`bay recipe --id demo` prints a versioned Linux TOML recipe for the current provider, pinned image and staged OMP, Pi and Gents binaries. Save it **outside** the project. The recipe contains no installer, account or executable bytes. On another computer, prepare the same provider and place independently approved standalone binaries in a private directory named by their SHA-256 digests.

```sh
umask 077
bay recipe --id demo > "$lab/tools.toml"
bay recipe --id recovered --install "$lab/tools.toml" --artifacts "$lab/binaries" -n
bay recipe --id recovered --install "$lab/tools.toml" --artifacts "$lab/binaries" --confirm "$plan_id"
```

Installation replaces the staged set atomically. It refuses implicit omissions, changed pins and provider mismatches. It does not change the selected entry. MicroVM tools come from the image, not injected host binaries. The recipe is not a snapshot of host `/usr`.

**Take the binaries with you.** On the stopped source, use a new destination under a private directory outside Bay and every project. Review the distinct artifact bytes and SHA-256 pins. The bundle is **not encrypted**. It contains `tools.toml` and one copy per executable digest, not your project, profiles, login state, VM image or startup policy. Transfer it through trusted storage and compare pins with your independent source review before approving installation.

```sh
bay recipe --id demo --bundle "$disk/toolkit" -n
bay recipe --id demo --bundle "$disk/toolkit" --confirm "$bundle_plan"
bay recipe --id recovered --install "$disk/toolkit/tools.toml" --artifacts "$disk/toolkit" -n
bay recipe --id recovered --install "$disk/toolkit/tools.toml" --artifacts "$disk/toolkit" --confirm "$install_plan"
```

**Upgrade a tool.** Save the old recipe and its exact binaries outside the registry. In a separate recipe change just the selected tool's digest. Preview and install from a private directory containing every proposed executable named by its digest. Test the new version in the stopped-and-reopened Bay before wider use. To undo the upgrade, preview the saved recipe again and confirm its new review ID. Other Bays and retained Trials keep their original versions.

**Remove or roll back a shared tool.** Stop the Bay, save its recipe as a private file (0600), and edit a separate copy to omit one tool. Change the startup entry first if it uses that executable. Check scripts yourself: Bay cannot infer indirect dependencies. Use the absolute registry path below. Each preview needs its own confirmation; repeat the same command with `--confirm PLAN_ID` instead of `-n`.

```sh
bay recipe --id demo --install "$lab/without-omp.toml" --artifacts "$BAY_HOME/tool-store" --remove omp -n
bay recipe --id demo --install "$lab/tools.toml" --artifacts "$BAY_HOME/tool-store" -n
```

The second command previews rollback after removal or an upgrade. This requires the previous objects to still exist; back up independently approved binaries, especially for old standalone installations. Removing a workspace pin does not delete shared bytes or another Bay’s pins.

New OMP, Pi and Gents installations share one executable per SHA-256 in `$BAY_HOME/tool-store`. Each workspace gets a private pin, not a writable link. Process, Container and gVisor open the approved object read-only. The host account and registry are trusted: Bay compares device, inode, size and change time at launch and rehashes changed objects. Missing or corrupt objects block launch. Stop affected workspaces and restore the exact verified bytes under the original digest with mode `0500`; never edit a running object. Recipe inspection rehashes the bytes. Old standalone installations remain private until replaced. No automatic object deletion or cross-account sharing.

**Check shared executables offline.** After stopping all runs, `bay tool verify` rehashes each referenced shared executable once, not once per Bay. The JSON groups pins by digest. `verified` means the object passed the local content, ownership and mode checks, not that the publisher is trustworthy. `missing` means no file was found. `unverified` means Bay could not verify the existing path. Either problem returns a nonzero exit status after reporting all digests. An unreadable pin or busy workspace prevents a complete inventory. This check excludes unreferenced objects, private standalone executables and tools inside VM images.

**Check rollback copies too.** `bay tool verify --all` also verifies unpinned objects still in the shared store. An empty `pins` array means no registered workspace, quarantined Bay or retained Trial currently pins those bytes. Compare the returned digests with your saved recipes: Bay cannot detect an absent object that nobody pins. Unexpected filenames make the command fail without printing those names. No executable is launched, repaired or deleted.

**Recover a missing executable.** Stop all Bays and Trials in the registry. Use a digest from an independently verified recipe and a matching binary from your offline bundle. Review every listed workspace, Trial and trashed Bay: restoring the object makes it available to all those pins. This does not launch anything or change permissions granted to the tools.

```sh
bay tool restore "$sha256" --from "$disk/toolkit/$sha256" -n
bay tool restore "$sha256" --from "$disk/toolkit/$sha256" --confirm "$plan_id"
bay tool list
```

Repeat for each missing digest. Restore checks the staged copy again before publishing it. It never replaces an existing file or link, repairs a damaged pin, or changes the selected version. If the destination is occupied, preserve and investigate it separately. A complete `tool list` requires every referenced executable to be available.

**Free a shared executable.** Stop all workspaces and Trials in this registry first. Make sure all storage is present. `bay tool list` reports logical bytes and the workspace/Trial IDs and command names pinning each digest. Pick one object with an empty `pins` list. Keep an independently verified copy for rollback: external recipes, backups and offline registries do not count as pins.

```sh
bay tool list
bay tool prune "$sha256" -n
bay tool prune "$sha256" --confirm "$plan_id"
```

Confirmation rechecks the registry and locks every workspace and Trial. Even expired Trials retain pins until discarded. A busy workspace, missing registered workspace, unreadable pin, altered object or stale review blocks deletion. Pruning permanently unlinks **one** unused binary, not a recipe, project or checkpoint. Filesystem snapshots may retain its blocks. Reinstall from the independent copy if needed.

Files you put in the project or private home remain ordinary mutable data. Bay never drops them from history because they look like tools. Compare a synthetic project executable with the same bytes staged outside history using `python3 -I scripts/rust-tool-cost.py --bay target/release/bay`. This measures a complete batch including its normal stop and a separate manual checkpoint, not an interactive shell command.

## Change the runtime

`bay manifest --id demo` describes the stopped Draft as `bay.workspace.v1`. It identifies the generation, provider, fixed roots, tree fingerprints, history and profile-set digests. This is a comparison record, **not a backup**. It does not transfer authority. See the [portable workspace contract](../design/portable-workspaces.md).

`history.policy` shows effective triggers and retention. `history.retention` includes the byte budget and a fingerprint of the actual rolling order. A budget change or a pin and release that changes eviction order invalidates an earlier migration preview even when the project bytes and displayed timeline are unchanged.

**Keep manual startup.** A Draft with `entry.kind = "none"` can move between Process, Container, gVisor and microVM without selecting an agent. Check `transition.entry` for the working directory, `transition.previous_access` for permissions being turned off and `transition.open_command` for the configured commands before and after the move. An empty array means `bay open` starts the runtime without a terminal; use `bay shell` when ready. In a microVM, manual Open instead enters `/bin/sh -i` or reattaches. No live shell crosses the boundary.

Migration needs an existing project working directory without symlinks. A returning microVM can remember a different directory from its last terminal. If `transition.guest_resume_directory` is set, check that path too. A missing remembered directory blocks the move: restore it or review a different entry directory first. Keep the private home’s `.bay` directory owner-writable and inaccessible to other writers, even before the first manual guest terminal. Full VM requires the default shell at project root. Switch custom commands and harnesses to the default shell before migration and verify the destination toolchain before re-enabling them.

A previously selected guest OMP or Pi conversation can still affect a switch to manual entry: the guest reads its old selection before changing it. Resolve ambiguous copies or a damaged header first. The check does not require a launchable transcript, replay messages or select a new conversation.

Use `bay remap --id demo /new/shortcut -n` then repeat with `--confirm PLAN_ID` to change where bare `bay` finds that Draft. This changes neither its data nor its Apply destination. The target directory must already exist. Live originals cannot be rebound this way.

Check both ends before confirming. `transition.opening` shows what remains at the old folder **after** moving, including a new parent shortcut if you move up a level. `transition.destination` shows which ancestor bindings the new shortcut would hide **before** moving. Bindings are ordered outermost first. Changed choices invalidate the review. A destination already bound to another Bay or inside a non-retired legacy VM binding is refused. Folder defaults stay put. If a previous default remains at an otherwise unbound destination, review `bay default --clear -n` there, confirm it separately, then preview the move again.

`fallback_default_valid` is `null` without a nearest default, `true` for a matching registered Draft and folder identity, or `false` when Bay cannot verify that choice. Replacing the parent directory can invalidate a choice without changing the saved UUID. Preview again; you can still remove a shortcut to a missing directory. A valid choice does not override an overlapping legacy VM.

To use a stopped Draft without a folder shortcut, preview `bay remap --id demo --clear -n`. Check the old folder, remaining bindings, non-retired VM bindings and `fallback_default` for the nearest surviving folder. Then run `bay remap --id demo --clear --confirm PLAN_ID`. Use `bay open --id demo` or the library from anywhere. The UUID, project, private home, history, source and exchange permissions remain. **This does not disable Apply.** Bare `bay` in the old folder may find another Bay or offer setup. If a stale opening default blocks it, review `bay default --clear -n` in that folder separately. To add a shortcut later, remap to an unbound directory.

**Inspect `transition.startup_review` in every migration preview.** If non-null, review the indicated files and both private trees. Until approved the entire tree stays behind the old barrier. Known names are hints, not an exhaustive list of executable inputs. `inspect` includes up to eight matching nested project paths in addition to root hints. Nested names use escaped display text, not shell arguments. If `omitted_nested_inputs` is nonzero, inspect the rest of the tree too. Even an unlisted file change invalidates approval. Only after trusting that exact state, add `--approve-startup REVIEW_ID` alongside `--confirm PLAN_ID`. If unsure, leave the original in place. Removing a guest kernel or gVisor requires this additional review even when no hints were found.

Process uses host system tools. Container uses a verified private `/usr` with the same host kernel. This is **not** a general Docker image importer. Supply a Linux amd64 OCI layout with one uncompressed regular-file/directory layer under `usr`, including Bash, `true` and their runtime libraries. No whiteouts, device files or links. Use the manifest digest from a trusted source.

```sh
bay image add --oci "$layout" --digest "$digest"
bay migrate --id demo --barrier container --oci "$digest" --key "$lab/key" --out "$lab/before-container.bay" -n
```

Use a stopped Draft with the default shell or manual startup, no grants and no peer channels. Repeat with `--confirm PLAN_ID` instead of `-n` after review. The destination runs offline. The UUID, files and history stay together; live memory does not migrate. Return with `--barrier process`, omitting `--oci` and choosing a new backup path. A changed image or stale review is not approval.

To rebuild a Container or gVisor Draft, use its current barrier and a different imported image digest. Review the new toolchain and startup files; changing the image requires a new review. Returning to the previous image is another migration with a separate backup. An identical provider and image is not a rebuild. Process uses host tools, so use a [reviewed tool recipe](#rebuild-a-toolchain) and cold relaunch instead. Export a separate backup before changing a recipe; recipe changes do not advance the provider generation.

The archive captures the reviewed history **before** a migration checkpoint can expire older points. If the backup fails, retention is unchanged. After interruption the approved lock determines which runtime resumes. Bay preserves conflicting manual edits and refuses to guess which preferences should win.

Keep the successful `bay migrate` or `bay mode` receipt separately. Its `backup_sha256` identifies the exact encrypted rollback file, not just the workspace UUID. The preview has no digest because no backup exists yet. Bay checks the published file again before starting cutover. Do not move, modify or link it during the operation. A refusal at this final check leaves the old runtime active; a configured pre-switch checkpoint may already have been saved.

**Which changes have receipts?** Select a stopped workspace in `bay -i` and press **T** or search `:transitions`. In `--plain`, enter `transitions`. The view shows generations, operations and whether a backup digest was recorded. It omits private paths, does not check the backup and does not complete interrupted changes.

**Lost the terminal after confirmation?** With the Bay stopped, run `bay migrate receipts --id demo`. This lists committed barrier, mode, exchange and shortcut changes newest first. Run `bay migrate receipts 3 --id demo` for the original JSON receipt for generation 3. Generation numbers can have gaps because other settings also advance the generation. A null digest means the record has no archive pin; older receipts are not retroactively verified. The list does not access keys, verify backup availability or restore anything. Full receipts can include private host paths.

Use the **64 lowercase hex characters from the trusted receipt**, not a digest computed from the file you just received. Repeat the check on recovery: a prior verification cannot prevent a later file swap.

```sh
bay verify --key "$key" --sha256 "$backup_sha256" "$archive"
# Recover as inert files, or preview a new private Bay:
bay import --key "$key" --sha256 "$backup_sha256" --out "$new_dir" "$archive"
bay fork recovered --key "$key" --sha256 "$backup_sha256" "$archive" -n
```

Repeat the fork with the same digest and `--confirm PLAN_ID` instead of `-n`. A mismatched digest prevents publication even for another valid backup encrypted with the same key. Re-encrypting a backup changes its digest.

**gVisor** uses the same image contract, but interposes a userspace kernel on the `ptrace` platform. It is not a VM. Use `--barrier gvisor --oci "$digest"` on enrollment or migration; `--barrier process` removes that layer and no longer takes an image. No direct host network, sockets or FIFOs. There is no retry with a different platform or provider.

`bay enroll demo --empty --barrier process` explicitly selects Process for a new Draft even when global defaults specify an image. A workspace `[barrier]` with an explicit `kind` replaces the entire default provider selection, including its image. Container and gVisor enrollment require `--oci`; Process rejects it. Omitting the selection still uses defaults, and a missing default image does not trigger fallback. Use migration, not enrollment, for an existing Bay.

Use the [Linux x86-64 release 20261207.4](https://storage.googleapis.com/gvisor/releases/release/20261207.4/x86_64/gvisor.tar.zstd) with `runsc` and its sibling `gvisor-bin/` directory intact. Set `BAY_RUNSC` to the absolute executable path (default `/usr/local/bin/runsc`). Bay verifies [the five file digests and permissions](../../crates/bay-sandbox/src/gvisor/release.rs) before binding file descriptors. From the checkout, `scripts/rust-workspaces.py --runsc "$BAY_RUNSC"` exercises the dashboard, a real terminal, detached checkpoint, host restore, abrupt Draft controller loss and three-way provider round trip on synthetic files.

### Move a Draft into a microVM

With KVM, a pinned MSB runtime, Python 3.11+, curl and the musl Rust target, build and register the paired shell image from the checkout:

```sh
rustup target add x86_64-unknown-linux-musl
scripts/rust-guest-image.py --fetch
scripts/rust-guest-image.py
image=$(bay image add .build/rust-guest-image/shell.tar)
bay migrate --id demo --barrier microvm --image "$image" --key "$lab/key" --out "$lab/before-vm.bay" -n
```

Repeat with `--confirm PLAN_ID` to test the image and switch. Bay boots a disposable guest, copies both trees, shuts down, boots again and verifies the returned files before committing. Allow room for the encrypted backup, working disk and cold staging. Migrate with the default shell or manual entry, offline networking, keep on detach, no timer, handoff checkpoint or network grants. Approve [host-mediated notes](#exchange-a-note) separately after migration. The guest gets one CPU, 768 MiB and a 2 GiB disk. Only `/work/repo` and `/home/dev` return. Don't put durable data elsewhere.

```sh
bay open demo             # F6 detaches; reopen to return to the same shell
bay shell demo            # independent shell, shared writable files
bay stop demo             # cold capture, verify, checkpoint per policy
bay migrate --id demo --barrier process --key "$lab/key" --out "$lab/return.bay" -n
```

While **VM custody** is shown, the disk owns the latest files. Host Git counts and checkpoint operations must wait for Stop. Exiting a shell doesn't stop the VM. `bay emergency-stop demo` retains the disk without claiming a checkpoint. Reopen to recover saved files, not live processes or unflushed buffers. If Stop refuses a FIFO, escaping link, extended attributes or other unsupported metadata, reopen and repair it; don't delete the disk. If installation was interrupted, repeat Stop to finish both roots before opening.

Migration disables host exchange. After returning to a host Draft originally enrolled with `--allow-exchange`, review `bay exchange enable --id demo -n` and repeat with `--confirm PLAN_ID`. This checks the original folder identity without resetting the comparison base. Review Apply separately. `bay exchange disable` uses the same confirmation process.

To have `bay` enter OMP or Pi inside a **microVM Draft**, migrate with the matching paired agent image below and the default shell. Once stopped, edit the Draft’s `bay.toml` and review `bay config refresh`. For example:

```toml
[entry]
kind = "omp"
argv = ["omp", "--auto-approve"]
cwd = "project:/"
```

For Pi use `kind = "pi"` and `argv = ["pi"]`. The guest owns the conversation record in its private home. Stop quiesces the terminal before capturing that home. Detach with F6; `bay shell` opens a separate shell. Select the default shell again before migrating away. The Process entry selector and reset command do not edit guest history.

For a manual terminal use `kind = "none"` and omit `argv`. To run a command and then get a shell, use `kind = "exec"` and e.g. `argv = ["echo", "hello world"]`. On a normal cold reopen the guest remembers that it started this command, not whether it finished. Changing the entry may run it again. A guest can modify its own records: do not rely on this for exactly-once external effects.

### Full VM · Q35 on Linux

This experimental provider runs the paired Alpine system under QEMU/KVM with a private 2 GiB ext4 data disk, SeaBIOS, one CPU and 768 MiB of RAM. There is no virtual NIC, shared host directory, disk mount on the host or switch to software emulation. Only the project and private home survive cold capture. The system image is rebuilt, not a persistent package installation.

Use a trusted `qemu-system-x86_64` with Q35, seccomp and virtio support, `mkfs.ext4`, a compatible Linux kernel **with built-in** ext4, virtio PCI, block and console, and the matching `bios-256k.bin` and `linuxboot_dma.bin` together. `BAY_QEMU` overrides `/usr/bin/qemu-system-x86_64`. Set `BAY_QEMU_LIB` only for a trusted private library directory (0700). Host libraries remain part of the trusted runtime. Do not take launcher settings from project files.

```sh
python3 -I scripts/rust-guest-image.py
python3 -I scripts/rust-qemu-image.py --image .build/rust-guest-image/shell.tar \
  --kernel "$kernel" --bios "$firmware/bios-256k.bin" --out "$lab/boot"
boot_id=$(bay image add --qemu "$lab/boot")
bay migrate --id demo --barrier fullvm --image "$boot_id" \
  --key "$lab/key" --out "$lab/before-q35.bay" -n
```

Review the inventory and any startup review as above. Repeat with the required confirmations. Registration hashes the launcher, firmware, kernel and initramfs; it does not establish their provenance. Use `bay open demo` for the single shell and F6 to detach. `bay exec demo -- /bin/sh -c 'pwd; id'` runs a bounded noninteractive command (no stdin, stdout only). Use `bay stop demo` to power down, cold-read the disk, verify both trees and retire the disk. `emergency-stop` cuts power without claiming a checkpoint. Keep the boot files and matching launcher for recovery. No arbitrary OS images, passthrough devices, second shell, automatic harness or live memory transfer.

The guarded drill is `BAY_QEMU_BOOT="$lab/boot" python3 -I scripts/rust-vm.py --case qemu --bay target/release/bay`. It uses its own disposable registry and never opens `demo`.

### Independent offline VMs

For a separate VM registration rather than a UUID Draft:

```sh
bay enroll --image "$image" --network off vm-demo
```

Use a trusted runtime path without writable ancestors. `--repo ABSOLUTE_BUNDLE --commit OID` seeds an offline checkout. Default sizing is 768 MiB, one CPU and 2 GiB disk; supported disk sizes are 2, 4 and 8 GiB. This is not elastic host memory. The shell image overlays verified packages, not a general package-managed installation.

#### Start an optional native harness

For a new independent VM, `--entry shell` is the default. `none` leaves startup manual; `exec` takes an explicit argument vector and claims the command once. Use `omp` or `pi` with the matching image to let Bay select the exact native session. Do not pass `--continue` or a session selector. An idle terminal without messages is not a saved conversation.

```sh
agent=omp  # or pi
python3 -I scripts/rust-guest-image.py --agent "$agent" --fetch
python3 -I scripts/rust-guest-image.py --agent "$agent"
archive=".build/rust-guest-image/$agent.tar"
image=$(bay image add --sha256 "$(sha256sum "$archive" | cut -d' ' -f1)" "$archive")
bay enroll --image "$image" --entry "$agent" assistant
bay open assistant
# Ctrl-b then d detaches; stop from the host.
bay stop assistant
bay enroll --image "$image" --entry exec greeting -- echo 'hello world'
```

The optional builds verify [pinned downloads](../../images/rust-harness.sha256) separately from the default shell. Pi also requires `ar` at build time for its GNU runtime libraries. These guests are offline. They do not inherit host logins or authorize inference. For unrestricted manual arguments, open the shell instead.

For a stopped independent VM, `bay entry --preset shell assistant` changes the next open without booting it. Switch back with `bay entry --preset omp assistant -- --auto-approve` or `bay entry --preset pi assistant` on the matching image. The two harnesses remember their own selected UUID and last directory. Add `--resume-id UUID` before the VM name to select a particular transcript already inside the guest. An absent or ambiguous transcript blocks launch. `--cwd /work/repo/subdir` selects an existing checkout directory; the guest verifies it on open.

New guest images enforce the same version 3 session header and final newline as host-managed launches. If the guest reports **unfinished native journal record** or an unsupported version, stop the VM and preserve its disk. For example, use `bay entry --preset omp --resume-id UUID assistant` with a known complete conversation in that guest, then `bay open assistant`. Selecting the other conversation leaves the damaged file untouched. The check runs before a cold native launch, not during an active append. Updating the host CLI alone does not update an older guest.

Pass `--profile @daily` or `--profile SHA256` at enrollment to copy a [reviewed file-only profile](profiles.md) into the guest home. This resolves a channel once and records its digest. Publishing later changes does not grant them to a newly pinned VM.

For a **stopped offline VM**, export an encrypted backup, then restore as a **different** VM on a prepared host. Unlike `--out` extraction, `--as` provisions a private disk, boots to verify the paired guest, then leaves it stopped. Allow enough space for staged objects and an expanded disk. This is a fork, not a transfer of ownership.

```sh
bay export vm-demo --key "$lab/key" --out "$lab/cold.bay"
bay verify --key "$lab/key" "$lab/cold.bay"
bay import --vm --as vm-recovered --key "$lab/key" "$lab/cold.bay"
bay status vm-recovered --json
```

Use only a trusted backup and guest image. The new VM has no folder binding or inherited network grants. Dirty, staged and untracked work and private-home data can be present. An interrupted import reserves the new ID for that archive. Retry the same command, not a different archive under that ID. A completed import cannot be replayed to overwrite later work. Do not use a move archive. Run the [guarded recovery drill](../../scripts/rust-vm.py) with a paired shell image and a disposable local runtime, not a personal registry.

### Preserve a historical guest

If a stopped v1 VM predates the Rust guest protocol, use its original client to stop it. Keep that client and the matching runtime available for restore. The Rust command below backs up the **existing guest unchanged**. It does not boot it, convert it, move ownership or certify that the Rust client can run it.

```sh
bay export vm-old --preserve-guest --key "$lab/key" --out "$lab/historical.bay"
bay verify --key "$lab/key" "$lab/historical.bay"
# Restore a separate fork with the compatible reference CLI.
"$reference_bay" import --fork recovered-old --key "$lab/key" "$lab/historical.bay"
```

This single-VM operation checks the registered image digest and native cold snapshot, but treats guest contents as opaque. Restore only a trusted archive with a compatible client. Verify the recovered work before retiring anything. Never use this flag to authorize an image for execution.

### Back up a VM library

```sh
bay export --all --key "$lab/key" --out "$lab/library.bay"
bay verify --key "$lab/key" "$lab/library.bay"
bay import --vm --fork-prefix recovered- --key "$lab/key" "$lab/library.bay"
```

`--all` covers independent VM registrations, **not UUID Drafts or Live folders**. Stop the VMs first. Retired registrations are excluded. Shared images need only one archive object. Review the inventory before restoring. Every resulting name must be valid and available. Restore checks the targets before provisioning, then verifies each guest separately. On interruption, retry with the same prefix, key and archive. Do not assume that failure rolled back already verified guests.

For cross-client qualification only, add `--legacy /absolute/path/to/reference/bay --case backup` to `scripts/rust-vm.py`. The guarded drill uses a third disposable registry. It compares both clients' authenticated inventories, round-trips a two-VM library through the Go CLI, then transfers one retired Go registration back to Rust. This tests the paired Rust guest, not every historical guest image. The reference CLI is not a runtime dependency.

### Upgrade a v1 registration to a Draft

Use **only** an independent, stopped, network-off 2 GiB shell VM. No pending network replacement, workers, broker authority, profiles or selected agent conversation. An upgrade keeps the private kernel; a later `migrate` can change that choice.

```sh
bay upgrade vm-demo --as demo-draft --key "$lab/key" --out "$lab/before-upgrade.bay" -n
# Review the mapping, image, effective settings and losses before confirming.
bay upgrade vm-demo --as demo-draft --key "$lab/key" --out "$lab/before-upgrade.bay" --confirm "$plan_id"
bay plan demo-draft
```

The review maps the old name to a stable UUID and a new name. Bay verifies an independent encrypted disk backup, extracts the checkout and home by booting a disposable snapshot, tests a fresh destination guest and saves Beginning. It seals the retained image read-only, retires the old registration, then publishes the Draft. The old disk stays stopped. The new shell starts at the project root with no folder binding or inherited grants. OS changes outside the two trees remain in the backup only.

**Historical shell guests:** add `--image "$image"` to both upgrade commands to select a registered Rust shell image instead of the old system. Review both image digests. This boots a disposable copy of the old guest and runs the new image’s portable reader there as the guest developer. Only use a trusted source and destination. The source must support `bay-guest exec` and the two fixed data roots. The old system tools (including any bundled agent) are not installed in the new shell. Keep the original client for full-disk recovery.

If publication fails **after retirement**, fix the reported problem, repeat the same preview and confirm the recovery ID. Do not remove the retirement record or staging area. Before retirement the old VM remains authoritative; choose a new backup path if the previous one was already published.

### Move one offline VM instead of forking

Initialize an independent registry on the destination. Get its public ID with `bay owner` there. Verify that ID and that the original project name is free **before** retiring the source. Keep an independent backup. This requires an offline, stopped, independent VM without legacy broker authority.

```sh
# Source: permanently retire the source registration
bay move vm-demo --to "$dest_owner" --key "$key" --out "$archive"
# Destination: after transferring the archive and independently supplying the key
bay verify --key "$key" "$archive"
bay import --vm --handoff --key "$key" "$archive"
bay status vm-demo --json
```

Bay writes the source retirement record before the ownership manifest can be recovered. The source disk remains stopped. If publication fails after retirement, reissue only to the **same owner** at a new output path. Never remove the retirement record. Retry an interrupted import with the **exact** archive. The destination keeps the project ID and successor generation, not its old VM name or local binding. Bay rejects the wrong owner, a fork request, reuse of an occupied ID and replay after completion. Do not clone registry owner markers or start retained VMs directly. This coordinates two trusted operators; it is not a distributed lock.

## Run a data-only task

Use the optional [Wasmtime worker](../../tools/bay-wasm/) with a stopped workspace. Install the trusted helper at `$BAY_HOME/helpers/bay-wasm` (directory 0700, executable 0500). Compare the engine and module hashes against independently approved pins before running.

```sh
printf '%s' 'explicit input' | bay task --id demo task-v1 count.wasm \
  --module-sha256 "$module_pin" --engine-sha256 "$engine_pin"
```

`task-v1` returns a signed integer; `transform-v1` returns UTF-8 text. Both use at most 64 KiB of input or output. Only one helper call runs per registry. The request digest covers the workspace, approved revision, operator, operation, pins and input. The result is untrusted JSON data, never an instruction. This operator invocation does not give an agent a controller socket, service grant or workspace mount.

## Exchange a note

Two stopped local Drafts can opt into reciprocal channels in their approved configs, even across barriers. For example, send a build result from a stopped microVM Draft to a Process Draft. Both commands run on the host. No guest network access, shared folder or agent permission is added. A VM awaiting cold recovery is not stopped for this purpose. Remove the channels and approve that change before switching barriers.

Use the other UUID on each side. Set both directions below to `out` on the sender and `in` on the receiver. `none` denies and `both` permits either direction subject to the other endpoint.

**Check the agreement without opening messages.** Run `bay peer channels --id "$sender"` for JSON. In `bay -i` press **o** or search **Peer channels**. In plain mode enter `channels`. The direction is relative to the selected Bay. `declared` is the channel rule; `local` also applies the local ceiling. For matching stopped local endpoints, `direction` includes the other side's restrictions and the smaller byte and lifetime limits apply. Limits count the encoded payload, not the decoded file size. `no_match` means incompatible rules; `unavailable` means Bay cannot check the other registration. Check both approvals and stopped states. `remote_unchecked` shows only the local rule for signed device status. This snapshot never opens the inbox, contacts a device, runs helpers or grants access. Release and receipt still check current consent separately.

```toml
[peers]
direction = "out"
[[peers.channels]]
peer = "7fe52cde-0919-45e6-9220-3c1c38a7d122"
channel = "build"
direction = "out"
type = "note.v1"
max_bytes = 1024
ttl_seconds = 600
review = "each"
```

```sh
printf 'Build passed' | bay peer --id "$sender" note "$receiver" build
bay peer --id "$sender" release "$receiver" "$exchange" --confirm "$sender_plan"
bay peer --id "$receiver" receive "$sender" "$exchange" -n
bay peer --id "$receiver" receive "$sender" "$exchange" --confirm "$receiver_plan"
```

The first review produces an exchange ID and release plan. The receiver independently reviews the staged note. Receipt does not write a project file or execute text. The default is local custody with no external service.

```sh
bay peer --id "$receiver" pending
bay peer --id "$sender" list "$receiver"
bay peer --id "$receiver" list "$sender"
bay peer --id "$receiver" list "$sender" --pending
bay peer --id "$sender" cancel "$receiver" "$exchange"
```

A sender sees `staged` as a historical receipt, not a live inbox status. Check `expires_at` separately. Neither expiry nor a policy change reveals whether the receiver acted. Cancel closes any remaining local offer. For a staged exchange, `cancelled` acknowledges the sender's request even if the recipient already acted. It cannot recall bytes, reverse an import or overwrite the recipient's decision.

**What needs my review?** `list OTHER_UUID --pending` shows your unreleased offers and the other Bay's staged offers awaiting your decision, earliest deadline first. An unreleased offer stays invisible to its recipient. Once released it leaves the sender's queue regardless of the receiver's decision. Like `list`, this can retire expired or revoked offers. It does not open payloads, display file paths or grant approval. Use `release`, `receive` or `accept-file` with `-n` to review one exchange. After an interrupted file import, check checkpoint receipts first: pending journal settlement does not mean the file is absent.

**Across local peers:** `bay peer pending --id UUID` orders incoming and outgoing reviews together by expiry. Check `unavailable` first: a listed UUID means the queue is incomplete. Stop busy peers, review approvals and retry. Bay doesn’t scan unrelated Bays, contact devices, show unreleased incoming offers or open note and file contents.

Unlike `peer channels`, this settles custody. Lock contention alone skips a peer. Once Bay holds the lock, an invalid approval or outstanding guest custody revokes that endpoint’s pending offers, **including offers with other Bays**, just like pairwise review. Expiry applies even when every peer is busy. A changed or invalid endpoint can also invalidate its device status requests and erase cached answers and receipts, including those with other devices. If a deadline passes during review, refresh before acting.

In `bay -i`, **o** inspects policies only. For a stopped Bay, use **O** or **:peer queue** and read the consequences before pressing **Y**. Only then does Bay run the local pending check. The screen lists unavailable peers first, then directions, exchange IDs and UTC deadlines. An incomplete queue is not an all-clear. Review the named operation separately from the host; checking the queue never releases or accepts an offer. The plain console remains read-only: use the explicit CLI command for this check.

### Offer a saved file to another Draft

A stopped Process **Live** Bay can also receive a file. In that case the recipient's `share` directory is on the host. Use `direction = "in"` on the receiver's `[peers]` and on **every** channel. Use only `files.v1` with `review = "each"` there. A Live Bay cannot send, receive notes or use device status. Ordinary Draft channels remain separate.

Both stopped local Bays must approve the **same** exact `share/NAME` path on a `files.v1` channel. Use the other UUID on each side, `out` on the Draft sender and `in` on the recipient. Create the real `share` directory in each project first. Only the sender should have the named file. Save a checkpoint there before preparing the offer.

```toml
[peers]
direction = "out"
[[peers.channels]]
peer = "7fe52cde-0919-45e6-9220-3c1c38a7d122"
channel = "report"
direction = "out"
type = "files.v1"
path = "share/result.txt"
max_bytes = 16384
ttl_seconds = 600
review = "each"
```

```sh
bay peer --id "$sender" file "$receiver" report "$checkpoint"
bay peer --id "$sender" release "$receiver" "$exchange" --confirm "$release_plan"
bay peer --id "$receiver" accept-file "$sender" "$exchange" -n
bay peer --id "$receiver" accept-file "$sender" "$exchange" --confirm "$accept_plan"
```

Review the exact hex bytes and path before release. The encoded payload, including two hex characters per byte, must fit both channel ceilings. The selected file comes from the saved project, **not** later edits, the paired host tree or the private home. Bay rejects links, directories and hidden names. A permitted file can still contain secrets. Release stages one sealed offer; it never edits the other project.

The receiving operator reviews the current tree, content hash, exact bytes and checkpoint impact. A channel approval or release is **not** consent to write. To decline, run `bay peer --id "$receiver" reject "$sender" "$exchange"` instead of confirming. Acceptance adds a new `0600` file only. A case collision, changed tree, expired offer or stale policy stops the transfer. No automatic execution, reply or PINC forwarding.

- **Draft:** the addition stays private until a separate Apply.
- **Live:** stop external writers first. Check `review.host.root`, `destination`, the tree identity and the empty removal and modification lists. Confirmation replaces the whole original directory immediately, as with Restore. Reopen it afterwards. There is no separate Apply. A directory lock coordinates Bay operations, not editors that ignore locks.

The `peer-accept` checkpoint trigger applies if enabled. Acceptance never advances protection. Keep the returned `undo_receipt` and preview `bay restore --id "$receiver" --undo "$undo_receipt" -n`. If interrupted, keep both trees intact, finish stopped-workspace recovery and inspect `bay checkpoint receipts --id "$receiver"` before retrying. A committed receipt prevents a second import even after Undo. Later edits block Undo rather than being overwritten.

After an interruption, run `bay checkpoint receipts --id "$receiver"` on the stopped receiver, then preview `accept-file` again while the offer is still valid. If `already_committed` is true, compare `undo_receipt` with the recovered receipt. Confirmation acknowledges the existing import; it does not write the file again. Without a committed receipt, review the new preview as a **new write**. Do not delete the recovery directory or run an old confirmation blindly. Sealing protects the offer in transit between local Bays, **not** the imported file, workspace history or recovery stage.

### Transform a note before review

To share just a projection, install the [data-only worker](#run-a-data-only-task). Append the following subtable to **both** matching `note.v1` channel definitions. Replace the example values with independently verified SHA-256 pins. Review and approve both configs.

```toml
[peers.channels.transform]
module_sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
engine_sha256 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
```

```sh
bay peer --id "$sender" transform "$receiver" build ./summary.wasm < report.txt
```

Only the host operator selects the module file. Bay checks both pins before running `transform-v1` on up to 64 KiB of explicit UTF-8. It checks both approvals again, applies the tighter channel limit to the encoded note and shows the escaped result before release. The worker does not get the workspace. The raw `note` command is disabled for this channel. A missing helper, failed transform, empty result or mismatched pin never sends the original as a fallback.

Inspect the entire result: a module can echo its input. Use the same **release** and **receive** reviews as above. Neither review reruns the worker. Cancelling a pending projection affects only the note, not the input file.

Instead of receiving, the recipient can run `bay peer --id "$receiver" reject "$sender" "$exchange"` without opening the note. Rejection discards the sealed note and invalidates pending Receive approvals. Only the recipient sees `rejected`; the sender's list still shows `staged`, just as after acceptance. Neither Reject nor Cancel recalls a previously displayed preview. Upgrade every controller before using these operations. Earlier readers that do not recognize `rejected` or `cancellation_requested` cannot read a journal containing those records.

## Pair two stopped Drafts for Git status

A `status.v1` channel shares exactly **clean**, **dirty** or **unknown** about the current Git worktree. Clean does not mean pushed. Missing Git metadata or an unavailable probe means unknown. The signed messages include routing, timestamps and public identities, not paths, remotes, filenames or note text. They are **not encrypted**. Carry them over a private, authenticated channel. Nothing listens on a network port.

1. Run `bay peer identity --id NAME` separately on each host. This creates or reopens a workspace signing key in the private peer journal. Compare the two UUIDs and full public keys over a trusted independent channel. A restored fork gets a new identity; never copy a registry to keep a pairing.
2. On the sender, use the recipient's UUID and `peer_key` in the local `bay.toml` below. On the recipient, use the sender's values and change **both** directions to `in`. Merge into existing `[peers]` settings. `automatic` allows only this closed status type, never notes or files. The local operator still invokes each step.
3. On each host, inspect `bay config refresh --id NAME -n` and approve the correct review ID with `bay config refresh --id NAME --confirm REVIEW_ID`. Keep both clocks synchronized.

```toml
[peers]
direction = "out"
[[peers.channels]]
peer = "7fe52cde-0919-45e6-9220-3c1c38a7d122"
peer_key = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
channel = "work"
direction = "out"
type = "status.v1"
review = "automatic"
max_bytes = 1024
ttl_seconds = 60
```

Replace **both example values**. Use a fresh private directory outside all workspaces for each exchange. `$source` and `$target` are the verified UUIDs. Transfer only the indicated JSON files.

```sh
# Recipient: send the signed question to the source.
umask 077
bay peer request "$source" work --id "$target" > request.json
# Source: return this signed answer to the recipient.
bay peer answer "$target" work --id "$source" < request.json > answer.json
# Recipient: accept once. A retry of accept is rejected.
bay peer accept "$source" work --id "$target" < answer.json
# If terminal output was lost, recover the same receipt, not a new acceptance.
bay peer receipt "$source" work --id "$target" < answer.json
```

A retry of `answer` returns identical signed bytes, even after the worktree changes. Ask a new question for a fresh observation. Different signed answers to the same question conflict: the second never replaces the first. The shorter TTL runs from question creation. Receipt lookup requires the original signed answer, current approval and unexpired request. Maximum eight new exchanges per workspace per minute, 512 retained requests per registry. A stale candidate, changed approval, expired request or backward journal clock blocks reuse.

Remove the channel and approve the change on **both** ends to disconnect. Neither side can recall bytes already delivered to the other host. An offline recipient cannot learn of sender revocation immediately: an already issued answer can remain valid until its signed deadline unless locally revoked. Do not use a status receipt as a grant, an ownership transfer or proof of backup. Signed status is separate from the experimental PINC and database drills below.

### Optional private PINC and Vera exercise

Use synthetic notes only. This exercises a **pair on one host**, not remote discovery, persistent identities or database replication. The controller evaluates the current reciprocal approvals with [Vera](../../tools/bay-vera/src/policy.rs) before release and receiver review. A separate [PINC helper](../../tools/bay-pinc/src/transport.rs) carries only sealed bytes between two mutually pinned ephemeral peers on isolated loopback. The controller requires identical ciphertext back before marking the note staged. Neither helper can approve a filesystem write or expand a channel.

Build separately from the checkout. Review the optional dependencies and licenses before distribution. Place the binaries outside every workspace in the private host registry.

```sh
mkdir -m 700 "$BAY_HOME/helpers"
for tool in bay-vera bay-pinc; do
    cargo build --locked --manifest-path "tools/$tool/Cargo.toml" --target-dir target/helpers
    install -m 500 "target/helpers/debug/$tool" "$BAY_HOME/helpers/$tool"
    sha256sum "$BAY_HOME/helpers/$tool"
done
```

On **both** channel entries, below `review = "each"`, add `[peers.channels.bridge]` with `pinc_sha256` and `vera_sha256` set to the respective quoted lowercase digests. Approve both revisions independently. A missing binary, digest disagreement, timeout or denial blocks delivery; there is no downgrade to the ordinary local channel. Use `bay peer ... list` to check custody before retrying. Approval, expiry and cancellation still apply.

### One status exchange over PINC

For two directly reachable Linux hosts, first compare the UUID, `peer_key` **and** `pinc_key` shown by `bay peer identity` on each. Use the `status.v1` channel above. Install both helpers on each host as for the local note exercise. Instead of a note bridge, append this table to the status channel. These are documentation addresses, not reachable endpoints. Substitute your own dedicated local and remote IPv4 sockets, the **other** workspace’s `pinc_key`, and the checksums of **your own** installed helpers.

```toml
[peers.channels.direct]
local = "192.0.2.1:44888"
remote = "192.0.2.2:44888"
peer_node = "OTHER_WORKSPACE_PINC_KEY"
pinc_sha256 = "LOCAL_PINC_SHA256"
vera_sha256 = "LOCAL_VERA_SHA256"
```

Reverse the addresses on the other side. Use distinct unicast sockets with ports above 1023. Approve each new config separately. Do not open an internet-facing port for this test. The host operator needs a route between hosts; the agent's own network can remain off.

```sh
# Source operator: accept one authenticated request, then exit.
bay peer serve-status "$target" work --id "$source"
# Recipient operator, in parallel: request and verify one observation.
bay peer poll "$source" work --id "$target"
```

`serve-status` reports transport delivery, not the recipient's decision. Only `poll` prints the verified observation. The signed question and answer travel on a single PINC connection. Each controller independently requires its pinned Vera evaluator to allow the exact audience and signed answer digest. A missing helper, stale approval, bad pin or timeout fails the exchange. The manual commands cannot bypass a direct channel's helper requirements. Retry both commands after a connection failure; an unexpired pending poll uses the same question. No automatic listener, discovery, relay, database grant or workspace replication is enabled.

### Two-guest network drill

`python3 -I scripts/rust-pair.py` runs **two disposable Linux kernels on one host**, outside the Bay launcher. Each guest starts with an empty Bay registry, a local in-memory DefraDB.rs fixture and fresh identities. Only the two virtio NICs share the emulated Ethernet cable. There is no host network adapter, internet route, shared folder or host account in either guest. The operator test driver conveys public peer pins, the approved digest and length over the serial consoles; the synthetic record itself travels over PINC.

The driver disconnects the sender's NIC before dialing. The guest checks link loss, an incomplete handshake and unchanged local data. After reconnection it completes that same handshake, checks Vera permission, sends one record and waits for verified read-back. The recipient checks the peer, digest and audience before writing. Both guests check unrelated-reader denial, refused writes by the read-only principal, duplicate rejection and Vera denial without a grant. The sender revokes the transport peer and verifies that another dial is refused. Neither revocation nor a network outage deletes an already delivered record.

Use the paired shell [Q35 boot directory](#full-vm--q35-on-linux), the [private DefraDB fixture](../../crates/bay-catalog/fixtures/build-private-defra.sh), `bay-vera` and a matching kernel module tree. This lab uses the Arch Linux x86-64 library layout, including `libcrypto-awslc.so.1`, and `modinfo`, `zstd`, `jq` and user systemd. It needs KVM, two 1536 MiB guests, two vCPUs each and more than 8 GiB available before boot. Run as an unprivileged operator. Use only trusted local executables.

```sh
probe=$(cargo +nightly-2026-08-20 test --locked --manifest-path tools/bay-pinc/Cargo.toml \
  --features vm-lab --bin bay-pinc --no-run --message-format=json |
  jq -r 'select(.executable != null) | .executable')
python3 -I scripts/rust-pair.py --bay target/release/bay --probe "$probe" \
  --node "$BAY_DEFRA_NODE_BIN" --vera "$BAY_VERA_BIN" \
  --boot "$BAY_QEMU_BOOT" --modules "$kernel_release"
```

The base drill qualifies a **test-only, Bay-mediated projection**, not automatic DefraDB replication or independent hardware failure. The `vm-lab` probe is not compiled into the regular bridge. The saved private receipt contains input hashes, link transitions and guard observations, not token files or guest disks.

Add `--pinc "$BAY_PINC_BIN"` to run the actual `serve-status` and `poll` commands between fresh workspaces on the two guests. This stage also needs `/usr/bin/ldconfig`, Bubblewrap 0.13.1, Bash and the Process runtime libraries. The recipient checks five distinct replies: no repository, clean commit, untracked file, cleaned tree and unobservable filter configuration. Only the second and fourth observations may report `clean`. Only public identities, clock alignment and readiness are coordinated through the consoles. The challenge and answer travel over the private virtual cable. The driver requires a recipient receipt and checks refusal on both ends after changing a helper or removing the grant.

The guest briefly holds both the boot archive and its expanded files in memory. The driver rejects combined fixture inputs above 560 MiB before starting either guest. Use stripped **copies** for large debug builds; never change an installed, pinned binary in place. For example, use `strip -o "$private/probe" "$probe"` and `strip -o "$private/bay-pinc" "$BAY_PINC_BIN"` and supply the copies to the driver. The drill records the digests of the binaries actually used.

#### Experimental placement across the virtual cable

Build `cargo +nightly-2026-08-20 build --locked --manifest-path tools/placement/Cargo.toml --features vm-lab` and add `--placement tools/placement/target/debug/bay-placement` to the pair command (adjust the target path if using `CARGO_TARGET_DIR`). Only the lab kernels run the scheduler. The normal Bay binary neither listens nor schedules work.

One guest offers a fixed arithmetic grade to the other over mutually pinned PINC. The test kills the worker after it journals its first result, cuts the NIC until the two-second lease expires, and rejects that late result. A new epoch requires explicit retirement. Repeated requests return cached results. The coordinator kills its decision writer after publication, reads back the exact committed grade before checking a duplicate, and verifies refusal after revocation. This is **not exactly-once execution**: the fixture runs twice, once per epoch. Neither side can supply a command, arbitrary payload or model.

The one worker slot requires a reservation for the exact pinned job and epoch. Reserving and starting both check guest `MemAvailable` (minimum 32 MiB for this fixed task). A duplicate reservation cannot extend the two-second start window. An expired reservation cannot start work, and a lost reply does not free a running slot. This checks guest headroom, not a physical RAM allocation guarantee; host admission remains separate.

Both journals are on disposable guest filesystems. The supervisors, PINC sessions and running kernels survive. Before enabling placement on real machines, use two independently administered devices with separate disks and verified identities. Test simultaneous disconnection, cold restart on both sides, late and conflicting receipts, lost acknowledgements, withdrawal and retirement of the original writer. Require recovery of one authorized decision without making two writable copies. A copy of a VM on the same host cannot demonstrate independent power loss or device custody.

#### Native DefraDB replication trial

Pass `--replica` to run a **separate** native P2P check in those same two guests after the scoped copy. Build this fixture against the trusted, disposable directory printed by `build-private-defra.sh`, not a production node directory.

```sh
bash crates/bay-catalog/fixtures/build-replica.sh "$fixture_dir"
python3 -I scripts/rust-pair.py --bay target/release/bay --probe "$probe" \
  --node "$BAY_DEFRA_NODE_BIN" --vera "$BAY_VERA_BIN" \
  --boot "$BAY_QEMU_BOOT" --modules "$kernel_release" \
  --replica "$fixture_dir/target/debug/bay-native-replica"
```

The second trial uses a new pair of native DefraDB nodes, a synthetic `BayOffer` collection and new peer keys. Each guest admits only the other's public peer ID. An explicit direct dial names the private address and expected ID. The test driver compares document IDs and version CIDs returned by independent queries. It never copies the document. A successful push alone does not count as a merge. Removing the replicator and dropping the peer must leave the subsequent write local during the observation window.

The native fixture separates document and transport principals. Anonymous subscription and reading as the network operator must fail. The sender's network operator can connect, disconnect, add and remove a replicator. The receiver's operator can subscribe and unsubscribe. The receiver's document reader has no write grant. The independent local owners configure the schema and grants only.

The native trial does not put Vera in front of every database protocol message. The first trial tests Vera at the application boundary. Keep private journals, conversation content, grants and policy out of native replication. Neither trial enables a production network service.

## Inspect the observation catalog

`bay observe` and `bay catalog query --json` use the local observation journal. Do not grant administrative privileges to get a remote projection working.

`bay catalog query --id UUID --max-age-ms 60000 --json` requires an observation no more than one minute old. Missing, expired or future observations fail the query, even behind `--after` or `--unapplied`. Without `--id` the limit covers each workspace in the journal, not unobserved registrations. `--defra` also requires the private projection to match that journal prefix. Neither a matching replica nor a recent observation proves the files are still unchanged. A recent unknown remains unknown. This command never refreshes workspaces or grants access.

For a synthetic private catalog, follow the [pinned DefraDB.rs fixture](../../crates/bay-catalog/src/lib.rs). Scoped replay and independent verification use separate non-admin identities on isolated loopback. `bay catalog rebuild --defra` repairs gaps; `bay catalog query --defra` refuses a stale projection. The v0.20.0 release does not honor the required direct grants. Do not grant admin as a workaround.

**Not a release replacement:** arbitrary OCI images, unpaired legacy guests, continuous remote synchronization and complete backup compatibility remain outside this preview. See [the release gates](../../PLAN.md).
