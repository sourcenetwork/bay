# Work on the host or in a private copy, and get back to a known state

**Design, not shipped commands.** Part of the [workspace contract](workspace-contract.md). A Bay is a named, durable workspace. Its **mode** decides whose files change; its **barrier** decides what processes can reach. Neither implies the other. A barrier that cannot enforce a mode must say so before launch, not silently copy, mount or weaken protection.

**Go release:** a [folder binding](../getting-started.md) is a shortcut into a private microVM, not a writable mount. [`bay checkpoint --id app`](../reference/workflows.md#checkpoint) takes a verified Git bundle from a running guest under `$BAY_HOME/workflows/checkpoints/app/`. It captures the working tree and nonignored untracked files on top of HEAD, not the staging split, ignored files, other branch tips, private home or sessions. Do not relabel old bundles as complete restore points. The [Rust preview](../reference/rust.md#save-and-bring-back-work) has a separate timeline; check the [recovery gate](../planning/daily-agent.md#d2-durable-work-and-recovery-before-valuable-edits) before relying on it.

**Migration invariant:** [portable history](portable-workspaces.md#portable-inventory) includes the current dirty tree, protected point, retained manifests, pins, receipts and sequence. The independently verified encrypted migration backup covers the reviewed history **before** optional pre-migration retention runs. A Git bundle, a rollback snapshot or a successful file copy alone is not that backup.

## Choose where edits land

**Where should Bay edit files?** Use the same nouns in setup, the [console](console.md), plans and receipts. Put the consequence next to the choice, not behind a help key:

- **Live Mode — Original Workspace** — “Edit `/projects/atlas` directly. Changes and deletions are immediate.” Require an existing, verified writable directory. This is **not** an unconfined launch.
- **Draft Mode — Copy Workspace** — “Edit a separate workspace. Your folder stays unchanged unless you Apply.” One persistent tree per Bay, not a new copy on each open. It may start from a local directory, empty folder or Git revision. No host folder required. This is **not** an assertion of encryption or stronger isolation.

Recommend Draft Mode on first use; require explicit confirmation of the mode and destination. With no eligible folder, show why Live Mode is unavailable. For a folderless clone show **No host destination** rather than inventing one. Reopening reuses the decision. Changing it is a migration, not a toggle. `original` is a writable location; `origin` is the immutable **Beginning** point in **both** modes. Use **Beginning**, not “Original”, as its UI label.

**Always pair the terms.** Live and Draft name the editing behavior; Original Workspace and Copy Workspace name the files affected. Use both halves on creation, overview, mode changes, restore and Apply reviews. On narrow screens wrap the pair; never shrink it to a bare “Live” status. A Live workspace can be **Stopped**. A Draft can be **Running** and is not temporary: detach, stop and Apply all preserve it. Show runtime status and barrier separately. In configuration `workspace.mode` stays `original` or `copy`, not four choices or aliases; `workspace.seed` describes how to populate a Draft once. Profile-file `managed` and `seed` remain unrelated settings.

| | A · Live Mode — Original Workspace (`original`) | B · Draft Mode — Copy Workspace (`copy`) |
|---|---|---|
| What opens | The approved existing host directory, writable in place. | A persistent private working tree seeded once by copying a directory or cloning a pinned revision. Never refresh it implicitly on open. |
| Why choose it | Host editor, build and agent see the same files immediately. No second working tree or reconciliation step. | Try a risky rewrite, compare alternatives, or keep private notes. Host files stay unchanged until a reviewed **Apply**. The source need not remain online. |
| What it costs | A bad edit, deletion or change to a build script is immediately real. Host tools can react before rollback. Concurrent edits complicate recovery. | More storage and initial I/O. Host edits can diverge. A copy can disclose more than a clone; a clone can omit local work. |
| What Restore changes | **The host directory.** Preview this warning and the absolute destination on every in-place restore. | Only the private working tree. Even restoring `origin` does not undo an earlier Apply. |

Ask for a name on creation. Show **name · short UUID · mode · actual writable root · barrier · last verified point** on open. Under the full mode label in A say **Edits change this folder immediately**; in B say **Edits stay in this copy until Apply**, show the optional host destination and the last Apply receipt, and offer **Review changes**. Show “not compared” rather than “up to date” without a fresh comparison. A rename changes display text only. Bind commands, plans, storage and receipts to the full immutable random UUID, never a label or current directory alone. Reject ambiguous selections.

### Host configuration (proposed)

These are alternative excerpts from `$BAY_HOME/workspaces/<uuid>/bay.toml`, not files in the project. Resolve reusable profile references in the adjacent `bay.lock`. Host policy can narrow these choices. Editing the file is not permission to remap a live root or to run a command. Validate the effective configuration before granting access; changes to mode, seed or destination require a reviewed migration or rebind.

```toml
# A: work in the directory I already use.
[workspace]
mode = "original"
source = "/projects/atlas"

[checkpoints]
frequency = "minimal"
retain = 3
```

```toml
# B: start with my actual files, including local edits.
[workspace]
mode = "copy"
seed = "copy"
source = "/projects/atlas"
apply_target = "/projects/atlas"
apply_paths = ["src/", "tests/", "README.md"]

[checkpoints]
frequency = "minimal"
retain = 3
```

- `source` is the only writable Original root. Reject seed and Apply keys in A. For B, `copy` takes an independent copy of the approved tree, including dirty, staged, untracked and ignored data. Show the inventory and estimated bytes **before** approval. Do not assume `.gitignore` means safe to share. Move private inputs outside the root or choose a different seed before enrollment.
- For `seed = "clone"`, use a credential-free approved repository source and a required `revision` resolved to a pinned commit before materialization. Preview selected history, submodules, large-file objects and missing local-only files. Require explicit approval for additional fetches; never follow repository-provided setup instructions on the host. Do not borrow mutable objects, hard links or alternates from the host. [Git documents both local clone races and shared-store dependencies](https://git-scm.com/docs/git-clone#Documentation/git-clone.txt---local). An empty directory and a non-Git project are valid copy inputs.
- No `apply_target` or no allowed paths disables Apply. A trailing slash selects a subtree; other paths are literal root-relative files. No interpolation, traversal or implicit parent access. The list is a ceiling, not standing consent to write. It **never** narrows checkpoint coverage.
- Defaults without `[checkpoints]`: local storage, Minimal, `retain = 3` and no timer. Low space never authorizes moving or deleting history. Operator-initiated backups are separate.

### Checkpoint frequency

**Frequency decides when to save. [Retention](#limit-checkpoint-history) decides how many saves survive.** Choose per Bay or reusable profile. Every preset protects the current recovery point, permits manual saves and preserves mandatory destination undo records and cold migration backups. Automatic saves use the same encrypted conversation policy as manual saves. A trigger never authorizes a second workspace. Verified Apply protection is separate.

| `frequency` | Automatic workspace checkpoints |
|---|---|
| `manual` | No routine saves after Beginning. **Checkpoint & Stop** remains available explicitly. |
| `minimal` (default) | Before a graceful stop, including verified empty or enabled idle shutdown. No saves merely for opening, reattaching or detaching. |
| `balanced` | Minimal plus before Restore, project Absorb, peer acceptance, Apply and migration or mode change. |
| `frequent` | Balanced plus before every writable open, reattach and approved control handoff. |

```toml
[checkpoints]
frequency = "frequent"
retain = 10
# Optional independent overrides:
# on_stop = true
# on_open = false
# on_handoff = false
# before_write = ["restore", "apply"]
# interval_minutes = 30
```

Resolve the preset first, then explicit overrides. `before_write` replaces the five-operation selection; `[]` disables it. `on_open` covers both open and reattach. Show the effective triggers before approval; reject unknown presets or events. Timers are opt-in even for Frequent. A positive `interval_minutes` adds saves while running; skip identical timer captures, coalesce missed ticks, report failures and never wake a stopped Bay. A timer due during shutdown yields to Stop. To disable all automatic saves choose Manual without overrides or timer.

**Example:** With Minimal and `retain = 3`, a manual save, two reattaches and three successful stops across successive runs produce four later saves, not six. The third stop expires the manual point. Beginning and its protected host state remain. Show the next expiring point in the stop review; a label does not pin a save.

## What is saved, and when

**`origin` is Beginning, initially protected.** [Last matched Apply](#last-matched-apply) can transfer protection without rewriting this point. Only [Start new history](#start-new-history) replaces the entire timeline. It is the actual starting workspace, not a Git ref, an upstream URL or the last clean commit. Live captures the existing folder. Draft captures the verified private seed *as materialized*, not a later reread of the source. For a copy, verify it against a stable source snapshot. For a clone, `origin` is the chosen checkout, not an unrelated dirty host destination. If an Apply destination exists, record its initial approved path inventory separately before work starts. This comparison inventory is not a restorable host copy. A later binding has no assumed common base.

1. Reserve the UUID and take the lifecycle and root locks. Check ownership, physical root identity, overlap with other writable bindings, storage reserve and snapshot capabilities. Keep the controller, policy, history and transaction store outside every agent-writable root. Do not create even a marker file in A.
2. Obtain a consistent view: a native point-in-time snapshot, or a cold copy with writers excluded throughout. Stop or quiesce processes for application consistency; explicitly label filesystem-only consistency. A controller lock does not stop editors, background jobs or a second checkout sharing Git metadata. If no safe view is possible, require the operator to quiesce or choose a supported source. Never accept a racing recursive copy as a snapshot.
3. Capture, verify and durably commit `origin` **before** exposing writable access, boot-time setup, profile installation into the tree, hooks, shell, agent, worker or direct `exec`. If creation and first open are separate, show any intervening host changes and preserve Beginning separately from the opening checkpoint. No space, unreadable files or a failed commit means no launch. Resume an interrupted enrollment from a verified committed origin; never replace it. A missing or corrupt protected point means recovery, not reenrollment. A recorded expiry of an unprotected Beginning is not corruption.
4. **For each enabled trigger**, capture a verified local project checkpoint after authorization and revalidation, before the action proceeds. Identify it by operation ID so a retry cannot duplicate it. Independent events get distinct IDs even for identical trees; reuse immutable content, not event IDs. An opening checkpoint does not replace Beginning.
5. **Save checkpoint** appends even for identical content or a reused label. Serialize saves, verify the new point, then enforce the approved retention policy. Show the committed ID only after verification. No automatic agent-initiated saves by default.

| Trigger | State preserved before the action |
|---|---|
| `restore` | Current workspace before an in-place restore, including a single file. Inspection or extraction elsewhere does not count. |
| `absorb` | Draft before bringing host project edits in. Updates confined to private profile settings do not change the project. |
| `peer-accept` | Receiving workspace before accepting peer edits, not on receipt or inspection. |
| `apply` | Outgoing Draft before a host write. For a historical selection record the selected source ID separately; save the current Draft without rewinding it. Keep the host undo record too. |
| `migrate` | Quiesced source before barrier or workspace-mode conversion. Include the point in the separate verified cold backup. A combined conversion is one operation. |
| `on_open` | Each writable open or reattach before entry or input. Reusing a live terminal does not start another agent. |
| `on_handoff` | Once after the controller approves, before input transfers. Do not also count it as a reattach. |
| `on_stop` | Once after quiescing and flushing writers, before terminating a running Bay. Record operator, empty or idle as the reason. |

**Stop ordering.** Use the same rule for CLI, console and policy stops. Recheck occupancy and authority, fence new writes, flush application state where supported, capture and verify the workspace, then shut down and verify termination. If capture fails, cancel shutdown, release the pause and surface the error. Never silently bypass the save or keep retrying an idle stop under storage pressure. A verified point survives shutdown failure. Retry only shutdown while the same state remains fenced; after writers resume, a new stop must capture again. An already stopped Bay, cancelled stop, crash, power loss or forced termination creates no synthetic point. Recovery after a crash depends on durable writes, not a promised final checkpoint.

**Stop never moves protection.** In Live, the stop point records the current original folder. In Draft it records only the current private tree, even after Apply. Stop does not read the host destination for comparison or create another host snapshot. Only Apply with verified project-wide equality can advance protection within this history. A manual paired save does not.

**History labels.** Store a stable cause separately from the optional user name, event ID, coverage, timestamp and operation outcome. Show it in `bay checkpoint list`, JSON, `bay -i` History and the latest-point summary. Filter by cause. Use `beginning`, `manual`, `stop`, `restore`, `absorb`, `peer-accept`, `apply`, `apply-matched`, `migrate`, `open`, `reattach`, `handoff` or `timer`. Distinguish new history from initial enrollment in Beginning's reason. Explicit **Checkpoint & Stop** records one `stop` with reason `operator` and an explicit-request marker, not a second manual point. Operation outcomes belong in linked receipts, not edits to a sealed manifest.

```text
cp-023   Before stop · idle       Workspace          Verified
cp-022   Before Apply             Workspace          Verified
cp-021   Manual · parser rewrite  Paired + session   Verified
origin   Beginning                Workspace          Protected
```

No event save for `--dry-run`, a cancelled review, a rejected or expired request, an empty transfer, Watch, detach or ordinary editor writes. A failed capture blocks the protected action; never bypass a missing consistent snapshot. On a failed attach or handoff leave the current controller and agent intact. If the action itself fails after capture, keep the verified point and mark the operation outcome.

### Last matched Apply

**One protected recovery point per Bay.** Beginning (`origin`) holds protection initially. After a successful Apply, if the host and the **current** Draft provably match, protect that new paired point immediately. Label it **Last matched Apply · Protected**. This is a historical fact, not a claim that the trees still match. A later bad edit, Stop, Absorb, Restore, Undo Apply or manual save cannot move the marker. Live has no Apply, so its Beginning stays protected until an explicit history reset.

1. **Preview the consequence.** In the Apply review show the existing protected ID, proposed paired capture, authority required for both complete trees, extra storage and which rolling point could expire. Include this in the approved plan. A narrow write grant never grants whole-folder reads. Do not broaden the transfer or copy private data to make the sides agree.
2. **Verify the actual result.** After writing and verifying the selected changes, hold both trees stable through comparison and capture. Compare every project path on both sides, including additions, deletions, ignored and untracked files, file bytes, types, link targets and relevant permissions. A selected-path match, clean Git status or common commit alone proves nothing about the remaining files. Compare against today's Draft even when applying an older checkpoint. A partial selection qualifies only if the *whole* result matches. Git administrative data (`.git`) is captured separately for each side, never copied by Apply or required to match; show **Project files match**, not identical Git histories. Private home, agent sessions and runtime state are outside this comparison.
3. **Protect only verified data.** Follow the paired capture and recovery rules below. Seal both complete manifests, preserve each side's own metadata and link the new point to the Apply receipt. Never substitute a pre-Apply event, a comparison digest or the host undo record. This post-Apply protection is independent of frequency, including Manual. An enabled **Before Apply** save remains a separate rolling point.
4. **Switch once.** Publish the verified pair, new protected ID, prior ID's release into rolling retention and operation receipt as one recoverable decision. Keep the old point protected until durable commit. If also pinned it stays pinned instead of entering rolling retention. Reconcile interrupted writes before deciding; replay by operation ID never releases two points or duplicates the pair. Never delete old objects to make room for a candidate. If required capture fails after a verified transfer, report **Applied · recovery point unchanged** with the reason and preserve undo. If the transfer itself is uncertain, enter transaction recovery instead.
5. **Explain non-promotion.** If the trees differ, a root cannot be inspected, writers cannot be excluded or permission is missing, retain the existing protection. Report **Different**, **Not compared** or **Capture unavailable**, not a successful match. Preview, cancellation, no-op, conflict and failed Apply never promote. Per-path agreements still advance only where the transfer rules allow. No background promotion merely because a later comparison finds equality.

**Example with three slots:** Beginning A is protected; B, C and D are rolling saves, oldest first. Apply produces verified matching files E. Protect E and put A at the newest end of the rolling queue: C, D, A remain. B expires. A keeps its original timestamp, ID and **Beginning** label. Three further rolling saves can expire A, but not E. With `retain = "all"`, A never expires from retention. To recover the last matched files after breaking the Draft, select **Protected → Restore Draft only**; no host write or automatic rollback on reopen.

### Choose checkpoint coverage

**Host controls, not the Go Git bundle command.** History → Save shows the actual roots, consistency requirements, session selection and estimated additional disk space. Ordinary saves capture **Workspace** plus the [configured conversation](../reference/rust.md#encrypted-conversation-checkpoints) by default. Additional project roots still require explicit approval.

```sh
bay checkpoint create --name before-refactor
bay checkpoint create --scope host --name host-before-upgrade
bay checkpoint create --scope paired --name before-rewrite
bay checkpoint create --include-session --name before-agent-change
bay checkpoint create --scope paired --include-session --name before-handoff
```

| Scope | What one history entry can restore |
|---|---|
| `workspace` (default) | Live: original project. Draft: private project. Never a second copy of the same Live root. |
| `host` | Draft only: the explicitly authorized original project, without the Draft or agent session. Not the host home or the whole machine. |
| `paired` | Draft only: both trees, independently addressable under one ID, and their agreed comparison base or explicit **No common base**. Not an Apply, Absorb or assertion of equality. |

**Protected host starting state.** For a Draft seeded from a full authorized folder copy, reference the same verified starting objects from both sides of Beginning. An independent host destination (for example, a dirty folder paired with a clone) needs separate approval to capture its full starting tree. Offer that at setup; otherwise show **Host baseline: comparison only** or **No host destination**. Never infer full read permission from an Apply grant. For a later binding offer a protected, dated **Host at binding** snapshot, not a claim about earlier contents. These components follow Beginning as one unit, outside the rolling count until protection moves. A later ordinary `host` or `paired` save is not a new protected baseline.

**Paired capture.** Revalidate both physical roots and full-tree read authority, including ignored data. Exclude writers across both roots for the capture window or use a coordinated point-in-time snapshot. A stopped VM does not freeze the host editor. If consistency, permissions or space are insufficient, fail the whole request without publishing a half-pair. Verify both manifests and the comparison metadata before committing one event. Share identical immutable objects within the same protection boundary. Record side, capture time, root identity and consistency per component. Saving never advances the base.

**Paired recovery.** History → Inspect offers **Draft**, **Host**, **Compare**, **Extract elsewhere** and **Restore both**. Choose a side explicitly, even for a single file. Show exact paths, deletions and host-write warnings. Restore only under current write authority; a read grant is insufficient. Do not rewind agreement metadata blindly. Restoring both requires a joint preview, writer exclusion, undo records for both sides and one recovery journal. If interrupted, block further writes to both until reconciled; never promise atomic visibility across filesystems. Refuse combined restore if the provider cannot meet these conditions. A one-sided restore leaves the other side untouched.

**Include session** adds selected durable application state to a Workspace or Paired save, not to Host alone. Show the harness, native conversation ID, approved history, notes, attachments and private settings with sizes. Only include explicitly selected, separable application data; exclude credentials, unrelated conversations, the rest of home, installed tools, RAM, terminal processes and unsaved buffers. Warn that transcripts can contain sensitive text. Require encrypted storage for this component and a recoverable key. Never expose transcript previews in the library or transfer this component through Apply, Absorb or Git.

Freeze or stop writers. If the adapter cannot verify a complete conversation, preserve the project and visibly mark incomplete coverage; refuse an explicit session request or destructive reset instead. Restore defaults to **Workspace only**; offer **Conversation only**, **Everything**, or **Open as a new Bay** for a managed session point. Always import under a fresh identity. Never reactivate credentials, permissions or old commands. A session checkpoint is not a full cold backup.

### Low space and undo storage

Before any checkpoint, check actual available bytes, quota, inodes, incremental data, metadata, staging overhead and the storage reserve. Recheck while writing and at commit. Use conservative estimates when deduplication savings are uncertain. Show required and available space, store path and last verified save. Never confuse free space in the guest with the host checkpoint store.

- **Low space — checkpoint still fits.** Warn before proceeding if the projected free space falls below the host warning threshold but still covers the hard reserve. For manual saves offer **Save anyway** and **Cancel**. For event saves surface the warning with the operation. Repeat the warning on success if space remains low.
- **Critical — checkpoint not saved.** If the operation cannot fit safely, the store is unavailable or a write fails, show a persistent error and return failure. No override past the hard reserve. Preserve previous history and current work; suggest freeing space locally and retrying. Do not claim rollback protection for unsaved edits. A failed Beginning blocks first launch. A timer failure does not stop an existing run.

**Undo is not automatic checkpointing.** For a confirmed write, store only the affected destination preimages and necessary metadata in the operation journal. Display required space and undo data separately from checkpoint usage. Preserve these records for recovery and receipt-based undo; no automatic cleanup under pressure. A whole-tree restore can still require substantial space. Refuse a write if its rollback record cannot be secured. A temporary preview source, transaction record or cold migration backup is not a new timeline point.

### Coverage and storage

A workspace point contains the entire declared durable project tree: file bytes, paths, empty directories, executable and permission bits, modification times, link text and internal hard-link relationships. Preserve applicable ownership mappings, ACLs and extended attributes or report unsupported metadata **before** accepting the root. Record the format and fidelity, not a promise of identical inode numbers. Include self-contained `.git` metadata (index, refs and objects), nested project data, ignored and untracked files. Never run hooks, filters or repository commands to inspect an untrusted tree. Reject external hard links, unaccounted mounts, external Git directories/alternates and unsupported special files rather than following them or silently omitting data. Handle a multi-root project only if the backend can capture a consistent declared set. Do not expose an escaping link to host tools on restore.

A project point is **not** RAM, unsaved editor buffers, a running terminal, an external database, the private home or a rollback of network actions. Record the barrier, image, profile and configuration digests as provenance, not instructions to reactivate old permissions. Use a paired **cold state** capture for home, native conversations, attachments, tools and other durable volumes. Keep managed secret mounts and transient decrypted material outside captured roots. A secret typed into a normal project file can remain in history forever. Protect the store accordingly; never promise redaction.

```text
$BAY_HOME/workspaces/<uuid>/bay.toml
$BAY_HOME/workspaces/<uuid>/bay.lock
$BAY_HOME/checkpoints/<uuid>/histories/<history-id>/<checkpoint-id>/manifest.json
$BAY_HOME/checkpoints/<uuid>/objects/sha256/<digest>
$BAY_HOME/checkpoints/<uuid>/transactions/<operation-id>/
```

Store the protected ID and rolling admission order in durable history records, separate from immutable events. Reserve `origin` as the first ID; use opaque unique IDs thereafter. Keep a monotonic sequence, UTC time, kind, optional escaped label, workspace UUID, previous event, source point if restored, coverage, consistency, byte counts and a digest of the complete tree in each immutable manifest. Distinguish host pre-apply images from private workspace points. Store them under the same UUID with explicit target identity and scope. Names, dates and content hashes alone are not event identities. A local index is rebuildable from committed manifests. A manifest plus **all** its referenced objects is needed to recover it.

Stage privately, verify lengths and digests, durably write objects before publishing a manifest without replacement, and sync affected directories as well as files ([`fsync(2)`](https://man7.org/linux/man-pages/man2/fsync.2.html)). Reconcile interrupted operations before collecting unreachable staging data. Use immutable content sharing or copy-on-write where supported; never hard-link to a writable tree. Show logical size, uniquely retained bytes and available reserve separately. Close, rename, retirement, storage pressure and migration never authorize deletion. Warn early; if full, refuse new protected operations and offer verified storage relocation, not eviction. This protects against Bay operations, **not** disk loss or an [unconfined operator identity](../operator-boundaries.md).

### Checkpoint storage settings

Defaults for new Bays. A reusable profile can supply these under `[settings.checkpoints]`. Show the effective settings and the impact of any tighter limit before host approval. These are checkpoint-store settings, not VM disk sizing, memory limits or backup options. The byte limit is a separately reviewed history policy (`bay checkpoint budget`), unlimited by default.

```toml
[checkpoints]
frequency = "minimal"
retain = 3
compression = "auto"
deduplication = "chunked"
allow_pinning = true
```

#### Compression and large files

- **Compression:** `auto` tries lossless Zstandard on new, compressible objects. Store raw bytes if the encoded object including framing would not be smaller. Skip redundant work for already compressed content. `off` writes new objects raw. Compress before encryption, never by mixing data across protection boundaries. Record format version, codec and encoded and decoded lengths per object. Limit decoding to the declared, validated size and verify the original digest before use. An unknown codec, corrupted stream or missing object blocks the affected restore before destination changes.
- **Deduplication:** `chunked` stores small files as whole objects. For large files, stream bounded, content-defined chunks so an insertion near the start need not duplicate the rest. Store an ordered list of chunk digests and lengths, total file length and whole-file digest; preserve file metadata separately. `file` reuses identical whole files only. Neither setting needs every prior checkpoint to restore a file. Never infer equality from a filename, timestamp or size.
- **Identity and privacy:** identify content by SHA-256 of the original bytes, not compressed output. Reuse verified immutable objects only within one Bay and protection domain. Keep encrypted session objects and their identifiers in a separate protected namespace; no plaintext equality index shared across keys, users or Bays. No hard links into working trees. Changing settings affects new content only; old points remain readable without a bulk rewrite. Backups must carry the referenced objects, format metadata and required decoder information.

#### Optional byte budget

`bay checkpoint budget 10GiB -n` previews a per-Bay ceiling for retained checkpoint data. Confirm with `bay checkpoint budget 10GiB --confirm PLAN_ID`. Accept `unlimited` (default), a positive whole number of bytes or a whole number with `MiB`, `GiB` or `TiB`. Reject zero, unknown units and overflow. The count and byte limits work independently: `retain = "all"` disables only the count limit. To keep everything, leave both unlimited.

1. Charge each distinct referenced stored object once at its encoded size, including encryption overhead, plus retained manifests. Count protected, pinned, paired and session data. Show logical size, charged bytes, physical disk usage, estimated reclaimable bytes and pending cleanup separately. Show staging, recovery journals, other retained dependencies and backups outside this budget. A 10 GiB budget is not a guarantee that the disk store will fit in 10 GiB.
2. Under the history lock, stage and verify the candidate with sufficient real disk reserve. Simulate the final protected and pinned set, enforce the count, then expire the oldest eligible rolling entries until both limits hold. Recompute shared references, not the sum of individual file sizes. Never expire a new save to make itself fit. Preview threatened IDs when enabling or lowering either limit. Expiration is authorized by the reviewed policy, never by low free space alone.
3. If no eligible set fits, reject the policy change or save without expiring anything. Report the minimum required space, protected and pinned usage, and options to raise the budget or review pins. A required pre-stop save that cannot fit blocks graceful stop. A failed post-Apply capture leaves the previous protected point intact and reports the transfer outcome separately. Commit the verified save and expiration decisions together before collecting unreachable chunks. A crash during cleanup must not break any retained point.

#### Pin a checkpoint

**History → Pin** keeps a selected verified checkpoint until explicitly unpinned. Only the host operator may pin or unpin; an agent cannot pin every automatic save. `allow_pinning = false` disables new pins, not existing pins or the ability to release them. A name alone is not a pin.

```sh
bay checkpoint pin cp-021
bay checkpoint unpin cp-021 --dry-run
bay checkpoint unpin cp-021
```

- Pin the entire event, including both sides of a pair and any included session. Store pin changes as durable history records, not edits to sealed manifests. Repeating the same request is idempotent. Reject expired IDs. Preserve pins through rename, restart, backup, restore of the Bay and migration.
- A pin is independent of **Protected**. Both labels may apply to one point without duplicating data. Pin Beginning to keep it even after a matched Apply moves protection. With three rolling slots, one protected point and two separate pins, up to six points remain. Pinned data still counts toward `max_storage`.
- Releasing protection on a pinned point leaves it pinned. Unpinning a protected point leaves it protected. Once neither flag applies, admit the point as newest in rolling order without changing its original timestamp or cause. Preview any resulting expirations and require confirmation before unpinning. Block **Start new history** while pins exist; list the pins and require separate explicit unpin decisions. No blanket reset or profile change silently drops pins.

### Limit checkpoint history

**History → Storage → Keep newest 3** is the default for new Bays. Without additional pins that means up to four timeline entries: one protected point plus the three most recent rolling entries. Both sides of a protected pair occupy that one point. Choose **Keep all** (`retain = "all"`) for unlimited history or change the count. This count excludes [manual pins](#pin-a-checkpoint). The [optional byte budget](#optional-byte-budget) can further reduce rolling history, not RAM. For example:

```toml
[checkpoints]
retain = 10 # Positive integer, or "all" for unlimited history.
```

- Keep the current protected point **plus** the newest ten rolling entries by admission sequence, not clock. Releasing an unpinned previous protected point admits it as the newest rolling entry without changing its capture sequence. If over capacity, retire the oldest rolling entry. Count manual, named, automatic, timer, host-only and paired events together. A pair with session data costs one slot; its components expire together. Reattaching often can therefore displace manual saves. Show this before approval. Reject zero, negative, fractional or ambiguous values.
- Show the default and expiry consequences when enrolling a new Bay. Never retroactively trim an existing history on upgrade: preserve its previous effective policy until reviewed. Enabling or lowering a limit on an existing Bay requires explicit host-operator approval. Show the exact IDs, labels, coverage, lost restore options and estimated reclaimable bytes, even for a profile change. Until confirmed, keep the previous policy. Apply the approved reduction to existing history; thereafter enforce it after each verified save, never before. Raising the count or returning to `retain = "all"` relaxes only count-based expiry; it cannot resurrect expired saves.
- A failed save never costs an older point. Record expiry durably before reclaiming data. Preserve small audit records so expired IDs say **Expired**, never resolve to a different save. A shared file may free zero bytes. Reclaim only objects unreachable from every retained manifest, protected point, pin, active reader, comparison base, fork, backup in progress and undo transaction. Defer collection on uncertainty, interruption or pending recovery. Report pending and actually freed bytes separately; never delete independent backups or undo receipts to meet a count.
- Keep enough free space to stage the next save. If it cannot fit, offer a reviewed limit reduction or freeing space elsewhere. Never discard the only verified copy in anticipation of a successful replacement.

### Start new history

[Unpin](#pin-a-checkpoint) any pinned points first. **History → Storage → Start new history from current files** is the exceptional, irreversible way to keep just one checkpoint. It is not a normal prune, Git reset, fresh clone or deletion of the Bay. Run from the host in the bound folder or specify `--id`. These commands are proposed:

```sh
bay checkpoint reset --dry-run
bay stop
bay checkpoint reset
# Alternatively, instead of interactive reset, review a stopped-state plan:
# bay checkpoint reset --dry-run
# bay checkpoint reset --confirm "$plan"
```

1. Preview the active Bay, mode, roots, unsaved-to-history changes, current protected point, every point and session component to be lost, independent backup status and estimated reclaimable space. Offer **Back up first** and default to **Cancel**. A running preview is advisory only. Never invoke this from inside an agent, by timer, profile update, low-space handler or ordinary stop.
2. In Draft, offer **Keep Draft private** (default) or **Review Apply first**. Apply is a separate authorized operation, never a prerequisite. A stopped Draft can become Beginning even with uncommitted files, no remote or no host folder. If the two trees differ, show both and preserve the real comparison base. Never mark them equal, overwrite the host or silently drop Draft-only files.
3. Stop the Bay cleanly, exclude external writers, resolve incomplete transactions and verify current roots. Capture **current disk contents**, not merely the newest checkpoint. Live uses the original; Draft uses the private tree. If a protected host component exists, require a fresh authorized, consistent paired capture to replace it; otherwise block reset. Apply the current conversation policy to the new Beginning. Reset retires historical session copies, not active transcripts.
4. Stage and verify the new Beginning before removing anything. Show the final stopped-state preview. Require explicit destructive confirmation bound to the exact plan, Bay UUID, old history, new tree digests and retention setting. Interactive `reset` asks once; `--confirm` executes a previously reviewed stopped-state plan from `--dry-run`. No generic force option. A changed tree, failed validation, insufficient space or cancellation leaves the original history intact.
5. Keep the Bay UUID, name, bindings, configuration and running-state policy. Assign a fresh history ID; qualify `origin` and all point references by history, never reuse IDs or redirect old receipts to new bytes. Atomically switch the active history only after durable verification. On interruption recover either the intact old history or the verified new one, never neither. Retire the old local timeline, including its protected point, and reclaim only unreferenced content under the rules above. Show the new Beginning, actual reclaimed bytes and any retained dependencies. This is not secure erasure.
6. Leave the Bay stopped with **one** checkpoint. The next open uses the same latest files. Normal triggers still apply, so `on_open = true` may immediately add a second event sharing identical content. To stay at one until a manual save, select `frequency = "manual"` without overrides or a timer. Reset does not change the rolling limit.


## Find a mistake and undo it

The following CLI sketches use a synthetic UUID. The picker offers the same timeline without booting the Bay: **Protected**, **Beginning** (if retained), **Manual**, **Automatic** and **All**. Resolve Protected to a concrete ID before review; invalidate the plan if it moves. An expired `origin` must say **Expired**, never redirect to the new protected point. Show coverage, verification status and location, including for a retired Bay. List undo receipts separately. Sort by sequence, not clock. Display duplicate labels with IDs.

```sh
id=7fe52cde-0919-45e6-9220-3c1c38a7d122
bay open --id "$id"                                      # opening save only when enabled
bay checkpoint create --id "$id" --name before-rewrite
bay checkpoint list --id "$id"
bay checkpoint diff --id "$id" origin cp-018
bay checkpoint diff --id "$id" cp-018 current --path src/
bay checkpoint restore --id "$id" cp-018 --to /recovery/atlas-review --dry-run
bay checkpoint restore --id "$id" cp-018 --path src/parser.rs --dry-run
bay checkpoint restore --id "$id" --apply "$plan"       # exact reviewed plan ID
```

`current` means a stable view, not an alias for the last save. Show additions, replacements, deletes, metadata changes and binary sizes first; reveal file contents only on explicit local inspection. Escape filenames and control characters. Provide read-only browsing and extraction into a **new**, private, non-executing review directory without changing the live Bay. Never invoke a project-specified viewer. If the original root is gone, this remains available; do not recreate or rebind it by guessing.

For in-place recovery, choose one file, a subtree or the whole tree. Preview removals too: exact restore removes later additions **only inside the selected scope**. No implicit Git reset or attempt to merge a historical index with current metadata. A file restore leaves the index alone. Restoring Git administrative state requires a separately highlighted full-tree decision and host trust review; do not install untrusted hooks/config on the host. Offer quarantine instead when unsafe. Stop writers, secure a verified `pre-restore` undo record, apply the approved plan, verify the result, and append a `restored` event referencing the source. **Undo restore** uses that receipt to review reversal of only the affected paths. Later saved work is still in the list. A failed safety capture blocks mutation.

## Apply: Copy → host folder

**Apply writes selected changes from Draft Mode — Copy Workspace to an approved local folder, once.** You can choose the current Draft or a saved checkpoint. You do not switch modes, replace the whole destination, pull host edits into the Draft, or send anything to a remote. In Live Mode — Original Workspace the host files already reflect your edits; use History → Restore to undo a mistake.

**Example:** You fixed `src/parser.rs` in the Draft at `cp-018`, then continued experimenting. Meanwhile your host editor changed `README.md`. Pick `cp-018` → **Apply**, select only `src/parser.rs` and review the absolute destination and diff. If the host parser still matches the agreed base, confirmation saves its previous state, writes the reviewed version and returns a receipt. Your host README, newer Draft experiments and checkpoint history stay untouched. If both sides edited the parser, resolve the conflict before anything is written. **Undo Apply** uses the receipt to propose reversing only that host change; it never silently overwrites newer edits.

**Why Apply?** Show the direction alongside it: `Atlas · cp-018 → /projects/atlas`. Like [git apply](https://git-scm.com/docs/git-apply), the familiar mental model is a local change without a commit. Bay does not invoke Git to perform the transfer. “Sync” implies ongoing or two-way transfer, “Publish” suggests remote visibility, “Merge” suggests automatic conflict resolution, “Export” already means a backup and “Promote” implies changing environments. Keep **Checkpoint** (save a point), **Restore** (change the workspace), **Apply** (change the host destination), **Push** (send to Git) and **Export** (write a recovery archive) distinct.

In the console choose **Changes → Apply**, or select a historical point and choose **Apply**. Show the immutable source, destination, comparison base, destination-only edits, excluded files, conflicts, selected counts and space for undo. Begin with prospective ordinary adds/edits selected; keep deletions, local-only paths and executable or automation changes unchecked. Never split paired changes silently. Offer **Inspect**, **Keep host**, **Use saved** or **Cancel** where applicable. A selection change invalidates review. Require a fresh summary and explicit **Apply N changes**; default focus stays on Cancel. Show **Nothing to apply** without a write when empty. Receipt actions: **Inspect**, **Undo Apply**, **Done**. Undo has its own plan and safety image.

`bay apply` in a bound folder previews current work and asks for confirmation interactively. `--dry-run` (short form `-n`) shows the preview and exits without prompting or executing the change. The same flag applies to Absorb, Restore and Migrate. Never combine it with execution flags. `--path` is repeatable and narrows the allowed set. `--undo` takes a receipt and excludes `--from` and `--path`. `--confirm` takes only the reviewed plan ID alongside `--id`; changing inputs requires replanning. A plan can stage immutable source bytes without adding a checkpoint but cannot write the host destination. Missing target or eligible paths? Offer **Configure destination** separately without granting anything. In Live Mode show **Already editing this folder** and offer **History**, not a second write path. No aliases for earlier design names; these were never shipped settings.

```sh
bay apply --id "$id" --from current --dry-run
bay apply --id "$id" --from cp-018 --path src/ --dry-run
bay apply --id "$id" --confirm "$plan"
bay apply --id "$id" --undo "$receipt" --dry-run
```

**Apply** is a one-way local filesystem change, never continuous mirroring. Choose current work (stage a stable view for that plan) or **any** retained workspace point, including `origin` if available, without rewinding B. No Git credentials, commit, push, host staging or edits to host `.git`. No private home, policy, secret mounts or automatic export of ignored/untracked files. Show excluded paths and require separate per-path review of eligible local-only files. Always flag executable changes, editor automation and build scripts; stop host watchers before applying. Live Mode has no Apply action. **Git push** is a separate disclosure with its own destination, history review, network policy and authorization; see the [existing Git flow](../reference/workflows.md#one-explicitly-approved-publication-optional). Neither action implies the other, a peer transfer or a backup.

### Compare three versions, not timestamps

Compare each eligible path in the selected immutable source **S**, the last agreed base **B** and the actual host **H**. Equality includes type, bytes/link, relevant metadata and absence. At copy time, establish a base only where the host and seed agree. A clone or newly chosen destination needs an explicit first comparison: unequal paths without a known base require review, not an assumption that the host is clean. A confirmed empty destination can use an empty base.

| Condition, in order | Plan |
|---|---|
| `S = H` | Nothing to write. Record agreement only for approved scope. |
| No common base | Show both sides; require explicit initial resolution. |
| `S = B` | Host-only change. Leave it alone and report divergence. |
| `H = B` | Propose the private change. List deletions separately; require explicit approval. |
| Otherwise | Conflict, including edit/delete, competing additions and incompatible type changes. No writes. |

For example, a host-only README edit survives a private parser fix. If both changed the parser, show both copies and the base. Use **Resolve** to skip, select a version, keep both files or review a staged merge. Never auto-resolve binary changes, rename collisions or directory replacements. Treat renames as linked add/delete decisions; check all descendants before removing a directory. To intentionally undo a host-only change, explicitly select that difference for replacement in a new plan. An unresolved conflict blocks the entire selected plan; a smaller selection needs a new plan. Advance the base **only** for paths verified equal after a successful approved operation. A skipped host edit is not the new base. Applying an older point records that point's bytes, not B's current tip.

## Resolve conflicting edits

**`bay resolve` decides what a transfer should do. Apply or Absorb performs it.** Merge is one choice inside Resolve, not another transfer command or a Git merge. Resolve never silently updates both working trees. It concerns Draft project transfers, not Git index conflicts, profile permissions or a disputed owner.

```sh
# From the bound folder, inspect the direction you intend to use.
bay apply --dry-run
bay resolve --direction apply --path src/parser.rs
# Alternatively, resolve an inbound change instead:
bay resolve --direction absorb --path src/parser.rs
```

Bare `bay resolve` offers **Apply · Draft → host** or **Absorb · host → Draft**; a conflict opened from an existing review inherits its direction, selected source point and scope. `--direction` selects the review only; it never authorizes execution. `--path` narrows, never broadens, the selection. With no binding use `--id`. No approved pair of roots, no conflicts or a Live workspace? Explain why there is nothing to resolve. No implicit enrollment, network, Git invocation or new permissions.

Show the last agreed base (or **No common base**), the exact source and destination paths and both versions. Name the physical side explicitly: **Host**, **Draft** or **Draft · cp-018**, never “ours” and “theirs”. Preview these consequences on focus or hover:

| Choice | Result after the separate transfer confirmation |
|---|---|
| **Keep destination** | Skip this path. Neither copy changes; the difference remains visible. |
| **Use source** | Replace only the destination with the reviewed source. If source is absent, show **Delete destination** and require a separate deletion decision. |
| **Keep both** | Leave the destination file intact. Write the incoming regular file beside it under a new reviewed name. For Apply suggest `parser.draft.rs`; for Absorb suggest `parser.host.rs`. Neither original is overwritten. |
| **Merge** | For text with a known base, show a three-way candidate in private staging. Review non-overlapping edits and choose or edit overlapping hunks. Only the destination receives the approved result. |
| **Decide later** | Leave the conflict unresolved and block the selected transfer. Cancel discards the staged decisions. A smaller transfer requires a new preview. |

**Keep both** means two files, not concatenating text. Require the proposed new path to be independently allowed, inside the approved destination and absent at review and commit. A single-file grant does not allow a sibling. Check case and Unicode collisions, links and file types. If unavailable, explain why; never overwrite an existing sibling or silently widen permissions. Warn that extra source files may affect builds. For edit/delete show **Keep file** or **Accept deletion** with the affected side labeled; there is no second file to copy. No automatic merge for binaries, missing bases, ambiguous renames, links, directories or type changes. Reject incomplete hunk decisions; never write conflict markers into either tree as a side effect of review.

**Example:** Both changed `src/parser.rs`. With Apply → Keep both, the reviewed host `src/parser.rs` stays put and the selected Draft bytes go to `src/parser.draft.rs`. The Draft remains unchanged. Undo Apply proposes removing only that new file, and refuses to erase subsequent host edits. To converge on one merged file, Absorb a reviewed merge into the Draft and explicitly Apply that result back; show any remaining difference and require fresh review. Do not claim agreement for unlike bytes.

**Commit boundary:** Resolve returns a revised preview, never a write. Show the final diff, copies, skipped paths, removals and destination before the normal Apply or Absorb confirmation. Bind choices to both roots, source, base, destination preimages and proposed output digests. Changed inputs or policy invalidate the review. Use the same checkpoint, undo and interruption rules as the parent operation; no extra checkpoint on Resolve. A skipped path, renamed copy or merge that differs from the source does not advance the original path’s common base. No writes for dry runs or cancellation.

### Shared Restore and Apply transaction

1. **Plan without destination writes.** Bind a short-lived, single-use plan to UUID, operator, operation, source manifest, policy generation, destination identity, selected paths, expected preimages (including absences), exact proposed results and destructive decisions. Show the absolute root, byte/space estimate, conflicts and excluded paths. A plan ID is not authorization. Recheck authority at apply; reject expired, changed or replayed plans.
2. **Prepare.** Serialize by UUID and physical destination, exclude writers, revalidate the tree and reserve space for recovery. Use root-relative, no-follow operations; reject traversal, mount changes, symlink-parent substitution, aliases and case/normalization collisions. Never restore privileged bits or ownership blindly. For Apply, seal a `pre-apply` host image including absent entries and affected directory metadata before mutation. Keep this separate from workspace restore. Stage verified results on the destination filesystem. Refuse if safe staging or writer exclusion is unavailable.
3. **Apply and verify.** Persist intent and before/after digests before each replacement. Use safe same-filesystem renames, sync files and directories, and verify the resulting scope before committing a receipt and new base. [Atomic rename](https://man7.org/linux/man-pages/man2/rename.2.html) does not give a multi-file transaction or retarget open file descriptors. Report partial visibility honestly. Record operation ID, preimage record, source ID, actual changes and outcome without logging file contents.
4. **Recover.** On interruption mark the destination `recovery-required`; block new writes and base advancement. Compare live entries with the journal: an exact preimage needs no rollback; an exact postimage can be rolled back from the undo record; a third value is a conflict, never overwritten. Offer a reviewed resume or rollback by operation ID, verify again and make retries idempotent. If the commit was durable but the reply lost, return the existing receipt. After success, **Undo Apply** compares the receipt's postimages with the host before proposing the preimages, protecting later host edits. It does not change B.

## Absorb: host folder → Draft

**Apply** sends selected Draft edits out to the host. **Absorb** brings selected host edits into a Draft. Both are one-time, reviewed changes, not background mirroring. “Pull” suggests a Git remote, “Import” already restores an archive, and “Refresh” hides which files change. Always show the direction and actual endpoints: `/projects/atlas → Atlas · Draft Mode — Copy Workspace`.

```sh
bay absorb --id "$id" --path src/parser.rs --dry-run
bay absorb --id "$id" --confirm "$plan"
bay absorb --id "$id" --undo "$receipt" --dry-run
```

In **Changes → Absorb**, require separately approved `workspace.absorb_source` and `workspace.absorb_paths` (both absent by default). Neither the original seed nor permission to Apply authorizes host reads. Use the same literal path rules as Apply. Never read the host home, private inputs, `.git`, ignored or untracked data implicitly. Live Mode already uses the original folder, so disable project Absorb there. A folderless Draft must bind a source first. [Tracked profile and configuration updates](workspace-contract.md#absorbing-profile-and-file-updates) have separate approval scopes in either mode.

Use the same three-way comparison with **S = approved host source** and **H = Draft destination**. Share an agreed base with Apply only for the same verified pair of physical roots and paths. Never advance the base for skipped paths. Preserve Draft-only edits, block unresolved conflicts and review deletions explicitly. Stage the exact source, recheck both ends and exclude Draft writers before confirmation takes effect. Use the [transaction rules](#shared-restore-and-apply-transaction) with a Draft undo record; never modify the host source. **Undo Absorb** protects later edits. No implicit Git operation, script execution, profile approval or reverse Apply.

## Backup, fork, move and change of barrier

- **Backup:** the TOML and lock describe intent, not the data. Capture a consistent cold workspace, private durable volumes, native state, configuration, locked profile and image artifacts, retained timeline including the protected point, pins, storage settings, rolling admission order and expiry records, Apply receipts and integrity inventory. Resolve pending transactions first. Include an actual copy of Original files, not just a path. Encrypt and authenticate on independent storage with a separately recoverable key. Exclude live grants, controller credentials, lease material and plaintext secret projections. Report missing dependencies, last verified backup and last independent restore drill separately. Today's [cold transfer](../reference/transfer.md) is not a promise to include this proposed store.
- **Fork:** give the recovered Bay a fresh UUID and its own immutable `origin` equal to its starting state. Preserve the source timeline, including its protected point and any retained `origin`, as read-only ancestry addressed by source UUID and checkpoint ID, not as the new Bay's open history. Never attach a fork to the source's writable host folder or reuse its approvals. Restore Original backups into private staging first; require a fresh binding and explicit comparison before touching any original path.
- **Move or change barrier:** `bay migrate --id "$id" --dry-run` must show mode, root mapping, captured volumes, metadata compatibility, tool/profile dependencies, permissions gained or lost and required host rebindings. Keep the UUID, sequence, retained history, rolling order and protected ID. Quiesce, take the configured migration checkpoint, make a verified cold migration backup, verify staged data and destination enforcement, fence the old writer, then activate exactly one writer. Never silently downgrade protection or convert A to B. Missing native disk support or an incompatible architecture requires an explicit portable conversion with disclosed losses, or refusal. No claim of restoring live processes. A failed cutover requires reconciliation of ownership before either side restarts; rollback after new writes must preserve those writes first.
- **Change mode:** A → B seeds from a verified view of today's folder and leaves the host intact. B → A requires reviewed reconciliation with the destination first, including excluded/private-only files; retain private state separately rather than spill it. Preserve the protected point and all retained history in both directions and record the transition in the operation log. A moved, replaced or missing folder is never inferred from its name. Invalidate stale plans and Apply authority after migration; require a new host comparison. Restoring old project bytes never reverts the mode, barrier, peer permissions or host policy.

## Acceptance gates (proposed, not results)

- Restore compressible and incompressible fixtures byte-for-byte across codec changes. Corrupt a length, codec, chunk and reconstructed digest separately; require refusal before writes. Insert bytes near the front of a large file, verify unchanged downstream chunks are reused, then expire the original and restore the edited file. Confirm identical content across different protection domains never shares objects.
- Exercise exact-fit and one-byte-over budgets, shared objects, pinned and protected usage, unlimited count with finite bytes, finite count with unlimited bytes, insufficient staging space and interrupted collection. Verify denied policy reductions leave history intact, a failed stop save never expires an older point, and cleanup reports actual reclaimed space.
- Pin a paired session save and Beginning, promote a matched Apply, then restart and migrate. Confirm both pins survive, duplicate requests do not change ordering, disabling pins preserves existing ones, and reset refuses outstanding pins. Preview and cancel unpin at capacity, then confirm and verify the exact eviction. Test unpinning while still protected.

- Capture divergent host and Draft files plus one selected conversation. Restore each component alone, both trees together, and files plus session. Verify unrelated conversations and managed credentials are absent. Reject unauthorized host reads, incompatible session formats and a failed second capture without a partial point.
- With no settings, save four times and verify that only Beginning and saves 2–4 remain. Stop with divergent host edits, then stop after a fully matching Apply. Verify only the matching Apply moves protection and neither stop samples the host. With three full slots confirm the former Beginning survives promotion, then expires in order. Repeat with unlimited retention, a second promotion, a historical source differing from the current Draft, an ignored-file mismatch, denied reads and capture failure. Interrupt on either side of promotion commit and retry. Require one protected pair and no duplicate admission. Restore the protected Draft without modifying the host. Upgrade an unlimited history without losing points.
- Set `retain = 2`, mix named, automatic and paired saves, then lower, raise and disable the cap. Check protected starting components, exact expiry order, confirmation cancellation, shared-object survival and actual disk reclamation. Interrupt collection and resume. An unsuccessful save must not expire its predecessor.
- Reset with newer uncheckpointed work in Live and in private, divergent and folderless Drafts. Exercise optional Apply separately. Interrupt before and after history cutover, revoke host access and exhaust staging space. Verify the surviving Beginning, unchanged host on private reset, old-ID invalidation, undo dependencies and first reopen with opening saves both on and off.

Exercise low-but-sufficient space, insufficient reserve, zero free inodes and a mid-save full disk. Require distinct warnings and no false success or lost prior points. Exercise every preset with unlimited and bounded retention. Verify distinct cause labels, stop reasons and IDs, no duplicate on retry and no action on required capture failure. Check a timer alone, a timer colliding with stop, an individual write trigger and explicit overrides. Check cancelled previews, failed captures, repeated requests and identical timer ticks. Reverse the Apply conflict and interruption drills for Absorb, including a changed host source and an unapproved inbound path. In both directions exercise each Resolve choice, a historical source where supported, identical sibling names, an out-of-scope sibling, a binary, edit/delete, incomplete merge, stale review and undo after a later edit. Verify that review alone changes neither tree and that only verified equal paths advance the base.

Run with isolated synthetic folders and disposable registries for every advertised mode/barrier pair. Unsupported pairs must fail before exposing a writer.

| Exercise | Required observation |
|---|---|
| Start from a dirty Git tree with staged-only bytes, ignored notes, an empty directory and a symlink; repeat without Git and with a pinned clone. Make the first startup action destructive. | `origin` reconstructs the exact approved starting tree. A edits are visible immediately; B has no writable alias to the host. Failed capture or an unsupported external dependency blocks startup. |
| Reattach twice, manually save twice with the same label, rename, retire, exhaust storage, try to remove `origin`. | No reattach saves under Minimal; two reattach IDs under Frequent. Two manual IDs even for identical bytes. The same UUID and earliest bytes remain browsable; no silent expiry, replacement or launch past a failed gate. |
| Restore one deleted file, then the entire beginning, then undo; lose the original folder. | Unselected bytes and index survive selective restore. Full restore previews removals. Undo returns later edits. Independent extraction still works without the folder. |
| Apply an older Copy checkpoint with simultaneous host-only edits, a conflicting deletion and a substituted parent link. Retry after changing the target or policy. | Conflicting, unsafe and stale plans write nothing. Approved scoped Apply preserves host-only edits, B's live tip and host index. No remote traffic. Undo detects subsequent edits. |
| Interrupt before manifest publication, between file replacements and after receipt commit. Introduce a third version during recovery. | No false success, mixed base or duplicate apply. Recovery distinguishes untouched, applied and externally changed entries and preserves the third version. |
| Restore an encrypted backup without the source disk, fork it, switch mode and migrate across barriers; interrupt cutover. | Verify the protected point, a rolling point, private state and ancestry independently, including after `origin` expires. New UUID only for a fork; no inherited host write grants, lost timeline, resurrected permissions or simultaneous writers. |
