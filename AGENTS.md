# AGENTS.md — Developer Agent Playbook

This document is the operating contract for AI developer agents and human pair-programmers working on or with `osx-clnr`.

`osx-clnr` is not a raw cleanup script. It is a **plan-bound macOS developer disk auditor and cleanup utility** that observes first, emits evidence, manufactures reviewable plans, executes only from those plans, and records receipts.

---

## 0. Non-Negotiable Operating Law

> **Never increase destructive power without simultaneously increasing receipts.**

Every destructive capability must be preceded by:

1. A read-only observation phase.
2. A typed domain decision.
3. A reviewable plan artifact.
4. A delete phase that cannot scan.
5. A receipt that records every attempted consequence.

The scanner may propose. The plan may authorize. The delete executor may only act on the plan.

```text
observation → classification → evidence → plan → plan-bound actuation → receipt → verification
```

No agent may add a path from a live scan directly into deletion behavior.

---

## 1. System Philosophy & Architecture

`osx-clnr` follows **Gall Checkpoint development**: complex behavior is admitted only after a simpler working layer has produced operational evidence.

The execution-trust pipeline is:

```text
filesystem observation
  → artifact classification
  → traversal barriers
  → root-tool inventory
  → age/size/update evidence
  → OCEL v2 report
  → reviewable cleanup plan
  → deletion from plan only
  → deletion receipt
  → Time Machine / APFS snapshot verification
```

### Core Architectural Rule

```text
CLI validates.
Domain computes.
Integration connects.
Receipts prove.
```

The CLI layer must be thin. The domain layer must be pure, typed, testable Rust. Boundary formats such as JSON and OCEL v2 JSON are emitted only at the external interface.

---

## 2. Prompt & Agent Instruction Innovations

This repository is designed for AI developer agents. Agents must reason through the following operating frame before making changes.

### 2.1 Yes-And Operational Alignment

When given a new requirement, first preserve the current lawful pipeline, then extend it.

Bad pattern:

```text
User asks for more cleanup → add more rm -rf paths.
```

Correct pattern:

```text
User asks for more cleanup
  → add observation
  → add classification
  → add report evidence
  → add plan support
  → add receipt support
  → only then admit deletion behavior
```

### 2.2 No Improvisational Destruction

Agents must never implement destructive behavior that depends on a fresh scan at delete time.

Allowed:

```text
osx-clnr --write-plan cleanup-plan.jsonocel
osx-clnr --delete-plan cleanup-plan.jsonocel --receipt deletion-receipt.jsonocel
```

Forbidden:

```text
osx-clnr --scan-and-delete
osx-clnr --delete --root ~
osx-clnr --delete-matching target
```

### 2.3 Receipt-Before-Confidence

A console message is not proof. A passing scan is not proof. A receipt is proof.

Every high-impact operation should emit or update an artifact that can be reviewed after the process completes.

### 2.4 Bounded Promotion

Agents must not jump directly from user intention to broad capability. Each new power needs a Gall Checkpoint.

Use this format when introducing major behavior:

```text
Checkpoint:
Capability:
Evidence:
Constraint:
Receipt:
Promotion Rule:
```

### 2.5 Boundary Evidence, Not Internal Drift

Internal state should remain typed Rust structs and enums. JSON/OCEL are boundary projections for review, interchange, and audit. Do not let loosely typed external documents become the internal control plane.

---

## 3. Gall Checkpoints

| ID | Name | Capability | Hard Constraint | Receipt |
|---|---|---|---|---|
| G0 | Simple Artifact Cleaner | Finds rebuildable artifacts | No deletion without dry run | Console dry-run summary |
| G1 | Language & Project Detection | Node, Python, Rust, Java, Go, Elixir, Erlang, Next, Nuxt, etc. | Project-tree candidates must be rooted in detected project context; temp-root build outputs follow G11 | Candidate summary |
| G2 | Traversal Barriers | Treats heavy artifact dirs as leaf buckets | Do not traverse `node_modules`, `target`, `.next`, `_build`, `.venv`, etc. during artifact scans | Barrier counters / audit events |
| G3 | Dry-Run Plan File | Writes exact deletion plan | Delete mode consumes only a saved plan | `cleanup-plan.json` / `cleanup-plan.jsonocel` |
| G4 | Disk Inventory & UX Visibility | Byte attribution, spinners, rates, phase markers | Inventory is read-only | `disk-audit.jsonocel` |
| G5 | Time Machine & APFS Snapshot Awareness | Detects/thins local snapshot pinning | Snapshot thinning is explicit and receipted | Snapshot before/after receipt |
| G6 | Root-Tool Aging Analysis | Sizes `.gemini`, `.cargo`, `.cache`, Docker, model stores, toolchains, etc. | Recommendations only; no direct deletion | Tool-root OCEL report |
| G7 | OCEL v2 Reporting | Object-centric event evidence | Major operations must relate events to objects | OCEL v2 JSON report |
| G8 | Privacy / Redaction Gate | Redacts local machine evidence for examples | Real local reports must not be committed | Privacy scan receipt |
| G9 | Noun-Verb CLI Contract | Durable command surface via `clap-noun-verb` | CLI remains thin; domain logic stays pure | CLI doctor / doctests |
| G11 | Content-Recognised Temp-Root Build Reclaim | Nominates cargo target dirs under recognised temp roots by content, when idle and unused | Idle ≥ `--tmp-min-idle-hours` (default 4), no live process, plan-bound, re-checked at delete time | sealed DeletionReceipt |

Promotion requires:

```text
capability exists
AND domain doctests pass
AND destructive power is not increased without a new receipt
AND outputs are reviewable
AND privacy gate passes
```

---

## 4. CLI Architecture Using `clap-noun-verb`

This project should use `clap-noun-verb` because the domain naturally decomposes into governed nouns and allowed verbs.

### 4.1 Nouns

```text
audit
artifact
tool-roots
plan
delete
receipt
snapshot
exclusion
ocel
privacy
doctor
daemon
autoclean
```

### 4.2 Verbs

```text
audit run
audit summarize

artifact scan
artifact summarize

tool-roots audit
tool-roots summarize

plan build
plan inspect
plan validate
plan approve
plan redact

delete execute
delete dry-run

receipt verify
receipt summarize

snapshot audit
snapshot thin

exclusion plan
exclusion apply

ocel validate
ocel summarize

privacy scan
privacy redact

doctor architecture
doctor substrate
doctor doctests
doctor privacy

daemon install
daemon install-autoclean
daemon uninstall
daemon uninstall-autoclean
daemon status

autoclean run
```

`plan build` defaults to scanning `$HOME` plus recognised temp directories
(`/private/tmp`, `/private/var/tmp`, `$TMPDIR`, `~/tmp`, `~/.tmp`; replaced by
`OCLNR_TMP_ROOTS` when set) when `--root` is omitted, nominating content-verified
cargo target directories that are idle for at least `--tmp-min-idle-hours`
(default 4) and unused by any live process. Pass `--no-tmp-dirs` to opt out, or
`--include-tmp-dirs` to scan recognised temp directories alongside an explicit
`--root`. Temp-root items stay plan-bound, are subject to autoclean's
`--max-reclaim-gb` cap, and are re-checked for liveness and post-plan writes at
`delete execute`.

`plan approve` HMAC-signs a plan for deletion (secret sourced via
`integration::config::approval_secret()`); it requires `--yes`, and requires
`--acknowledge-unknown-reversibility` to approve a plan containing any item
whose reversibility classification is `Unknown` or `Irreversible`. This is the
CLI-only path to sign a plan — previously only the MCP `plan(action:
"approve")` tool could do this, so no unattended/non-MCP caller could
complete audit -> plan -> delete.

`autoclean run` orchestrates `plan build` -> `plan approve` -> `delete
execute` -> `receipt verify` as subprocesses of the running binary, bounded
by a hard `--max-reclaim-gb` cap (default 50; a plan claiming more is
trimmed largest-first to fit the cap — the remainder defers to the next
scheduled run — and a plan whose single largest item alone exceeds the cap
is refused and logged, never deleted). Rust `target` directories are
outside that cap and are always deleted: a build can be rerun. Other
`Unknown`/`Irreversible` items are deferred and left on disk; they do not
cancel the run. `--ignore-recent-hours` defaults to 24, and the job never
touches Docker/Colima or wholesale `~/Library/Caches`. Each
run logs its plan/receipt files and a one-line summary to
`~/Library/Logs/oclnr/autoclean.log`.

`docker scan`/`docker summary` report both views: VM-internal usage (from
`docker system df`) and the host-side `Docker.raw` sparse-image footprint
(physical allocation vs. logical size, plus bytes pinned beyond what the VM
accounts for). `docker prune` samples `Docker.raw` physical allocation
before/after, records both samples in its receipt, and states plainly when
the host volume got nothing back (freeing host blocks requires Docker
Desktop to compact the image — restart it or lower its disk-image size
limit).

`daemon install-autoclean` / `daemon uninstall-autoclean` write and load a
`com.oclnr.autoclean` launchd LaunchAgent running `autoclean run --yes`
daily (default 04:15 local) — separate from the existing alert-only
`com.oclnr.monitor` job (`daemon install`/`uninstall`), which only notifies
and never deletes. `daemon status` reports both jobs, verifies each plist's
configured binary still exists (a moved/deleted binary otherwise leaves a
silently-dead job), and shows the autoclean standing from the run log.

Autoclean autonomy surface: every run appends a structured line to
`~/Library/Logs/oclnr/autoclean.log` (including a `freed:` figure parsed
from the measured delete output). No desktop banner is shown. `autoclean status` renders the run history (last outcome,
last reclaim, consecutive-failure streak, 7-day count) without reading
raw logs. All autoclean subprocesses are anchored to `$HOME`, so the
workspace-relative `.oclnr-cache` scan cache works under launchd (whose
jobs run with cwd=/).

Pressure-triggered cleanup is opt-in: `daemon install --trigger-autoclean`
(or `monitor --trigger-autoclean`) makes the monitor fire the same capped,
receipted `autoclean run --yes` pipeline when the disk is under pressure,
bounded by `--autoclean-cooldown-hours` (default 6). The trigger stamp
(`~/.oclnr/last-autoclean-trigger`) is written *before* the run starts, so
a crashed or hung run still holds the cooldown open; the plain monitor job
remains notify-only unless the flag is given.

`doctor daemon` is the verifier for the whole stack: it checks each launchd
job (plist present, the binary baked into its `ProgramArguments` still
exists, job loaded with launchd), the autoclean failure streak (≥2
consecutive failures block), and surfaces refused/skipped last-run
advisories. LaunchAgent job output goes to the durable
`~/Library/Logs/oclnr/*-launchd.{log,err}` — never `/tmp`, which is wiped
on reboot.

Every autoclean run emits OCEL v2 evidence of the *orchestration*:
`{ts}-autoclean-run.jsonocel` next to the plan and receipt files, with an
`autoclean_run` object related to the `deletion_plan`/`delete_receipt`/
`snapshot_state` objects the run produced (or refused to produce), and
events for the start, each stage's outcome, and the terminal outcome.
Pressure-triggered runs carry `trigger: pressure` via the
`OCLNR_AUTOCLEAN_TRIGGER` environment variable. A refused or failed run is
exactly when this evidence matters most, so it is written at every
terminal outcome and validated with `oclnr ocel validate --log <file>`.

### 4.3 CLI Layer Rule

A CLI command may parse, validate, route, and format. It must not own policy.

Thin wrapper pattern:

```rust
use clap_noun_verb_macros::verb;
use clap_noun_verb::Result;

/// # Arguments
/// * `from` - Input audit report [value_hint: FilePath]
/// * `output` - Output cleanup plan [value_hint: FilePath]
#[verb("build")]
fn cmd_build_plan(from: String, output: String) -> Result<PlanBuildOutput> {
    let request = BuildPlanRequest::new(from, output)?;
    let result = mac_artifact_cleaner::domain::plan::build_plan(request)?;
    Ok(result)
}
```

The command delegates immediately to a domain function.

---

## 5. Doctest Discipline

Doctests are mandatory for public domain functions. They are Gall locks: tiny executable claims that prevent agent drift.

### 5.1 Doctest Rule

Every public function in `src/domain/**` must have:

1. Module-level documentation.
2. At least one doctest.
3. A positive case.
4. A negative or refusal case when relevant.

### 5.2 Example: Artifact Leaf Classification

```rust
//! Artifact classification for rebuildable developer outputs.
//!
//! This module performs no filesystem mutation.
//!
//! # Examples
//!
//! ```
//! use mac_artifact_cleaner::domain::artifact::is_artifact_leaf_name;
//!
//! assert!(is_artifact_leaf_name("node_modules"));
//! assert!(is_artifact_leaf_name("target"));
//! assert!(is_artifact_leaf_name(".next"));
//! assert!(!is_artifact_leaf_name("src"));
//! ```

/// Returns true when a directory name should be treated as a rebuildable
/// artifact/dependency leaf during scanning.
///
/// # Examples
///
/// ```
/// use mac_artifact_cleaner::domain::artifact::is_artifact_leaf_name;
///
/// assert!(is_artifact_leaf_name("node_modules"));
/// assert!(is_artifact_leaf_name("_build"));
/// assert!(is_artifact_leaf_name(".venv"));
/// assert!(!is_artifact_leaf_name("Documents"));
/// ```
pub fn is_artifact_leaf_name(name: &str) -> bool {
    matches!(
        name,
        "node_modules"
            | "target"
            | ".next"
            | ".nuxt"
            | ".output"
            | ".vercel"
            | ".turbo"
            | ".vite"
            | ".parcel-cache"
            | ".venv"
            | "venv"
            | "env"
            | "_build"
            | "deps"
            | ".elixir_ls"
            | ".gradle"
            | "vendor"
            | ".bundle"
            | "build"
            | "dist"
            | "coverage"
            | "htmlcov"
            | "CMakeFiles"
            | "bin"
            | "obj"
    )
}
```

### 5.3 Required Test Commands

Agents must run:

```bash
cargo check --all-targets
cargo test
cargo test --doc
```

If behavior affects privacy or emitted reports, also run:

```bash
cargo test privacy
cargo test ocel
```

---

## 6. OCEL v2 Reporting Model

OCEL v2 JSON is the external evidence format for audit, plan, delete, receipt, and review operations.

### 6.1 Object Types

| Object Type | Meaning |
|---|---|
| `disk_audit` | One audit run |
| `scan_root` | A requested root path |
| `filesystem_object` | File or directory observed during audit |
| `artifact_candidate` | Rebuildable cleanup candidate |
| `tool_root` | Root-level tool/cache/model/worktree storage location |
| `deletion_plan` | Reviewable plan artifact |
| `delete_attempt` | One attempted deletion consequence |
| `delete_receipt` | Terminal receipt for delete execution |
| `snapshot_state` | Time Machine/APFS snapshot state |
| `tm_exclusion_plan` | Time Machine exclusion script or plan |
| `autoclean_run` | One unattended autoclean orchestration run |

### 6.2 Event Types

| Event Type | Meaning |
|---|---|
| `disk_audit_started` | Audit began |
| `scan_root_started` | Root traversal began |
| `filesystem_object_observed` | File/dir observed |
| `traversal_barrier_applied` | Heavy subtree treated as leaf bucket |
| `bytes_attributed` | Bytes attributed to root/tool/artifact bucket |
| `tool_root_observed` | Root tool/cache store measured |
| `tool_root_review_proposed` | Human review recommended |
| `artifact_candidate_proposed` | Cleanup candidate emitted |
| `deletion_plan_written` | Plan artifact emitted |
| `deletion_from_plan_started` | Plan-bound deletion began |
| `artifact_deleted` | Delete succeeded |
| `artifact_delete_skipped` | Path missing or already gone |
| `artifact_delete_refused` | Guard blocked deletion |
| `artifact_delete_failed` | Delete attempted but failed |
| `deletion_completed` | Delete run ended |
| `snapshot_state_observed` | APFS/Time Machine state observed |
| `snapshot_thin_requested` | Explicit thinning requested |
| `tm_exclusion_plan_written` | Time Machine exclusions emitted |
| `autoclean_run_started` | Unattended run began (trigger, safety cap) |
| `autoclean_stage_outcome` | One pipeline stage finished (build/approve/execute/thin) |
| `autoclean_run_completed` | Terminal outcome with approved/deferred counts |

### 6.3 Required OCEL Relationships

Every delete event must relate to:

```text
delete_receipt
  deletion_plan
  artifact_candidate
  filesystem_object
```

Every candidate event must relate to:

```text
disk_audit
  scan_root
  filesystem_object
```

Every tool-root review event must relate to:

```text
disk_audit
  tool_root
```

---

## 7. Technical Reference & Command Line Guide

### 7.1 Safe / Read-Only Commands

```text
--root <PATH>                         Directory to scan; repeatable; defaults to $HOME plus recognised temp directories
--no-tmp-dirs                         Skip recognised temp directories (/private/tmp, /private/var/tmp, $TMPDIR, ~/tmp, ~/.tmp)
--include-tmp-dirs                    Also scan recognised temp directories when --root is given
--tmp-min-idle-hours <HOURS>          Minimum idle age in hours for temp-root build dirs (default: 4)
--write-plan <PATH>                   Write dry-run deletion plan
--ocel-output <PATH>                  Emit OCEL v2 JSON evidence
--tool-roots                          Include major tool-root analysis
--min-tool-root-mb <MB>               Minimum size for tool-root reporting
--write-tm-exclusions <PATH>          Write Time Machine exclusion plan/script
--progress-every <N>                  Print heartbeat every N files/dirs
--verbose                             Print project roots and candidates
```

### 7.2 Scope Configuration

```text
--deps                                Include dependency dirs: node_modules, .venv, deps, vendor, target
--aggressive                          Include broader build outputs: dist, build, out
--include-hidden                      Include hidden home subtrees when supported
--tool-caches                         Include package/tool cache analysis when supported
```

### 7.3 Modifying Commands

```text
--delete-plan <PLAN_PATH>             Execute deletion strictly from a saved plan
--receipt <RECEIPT_PATH>              Write deletion receipt
```

Deletion mode must not accept `--root` as an authority source.

---

## 8. Root Tool Classifications

The tool identifies and catalogs root-level infrastructure folders.

| Path Relative to `$HOME` | Category | Default Disposition |
|---|---|---|
| `.gemini`, `.claude`, `.codex`, `.cursor`, `.continue` | `ai_tool_state` | `review` |
| `.vscode`, `.idea` | `editor_state` | `review` |
| `.cargo` | `rust_package_cache` | `review` |
| `.rustup` | `rust_toolchains` | `review_with_tool` |
| `.npm`, `.pnpm-store`, `.yarn` | `node_package_cache` | `cleanup_candidate` |
| `.bun`, `.deno` | `js_runtime_cache` | `cleanup_candidate` |
| `.cache/uv`, `.cache/pip` | `python_package_cache` | `cleanup_candidate` |
| `.pyenv` | `python_toolchains` | `review_with_tool` |
| `.gradle` | `jvm_package_cache` | `cleanup_candidate` |
| `.m2` | `maven_package_cache` | `review` |
| `.mix`, `.hex` | `elixir_package_cache` | `cleanup_candidate` |
| `.docker` | `container_state` | `review_with_tool` |
| `.minikube` | `kubernetes_local_state` | `review_with_tool` |
| `.kube` | `kubernetes_config` | `keep` |
| `.ollama` | `local_model_store` | `review_with_tool` |
| `.cache/huggingface` | `model_cache` | `review_with_tool` |
| `.local` | `local_app_state` | `review` |
| `.config` | `config_state` | `keep` |
| `Library/Developer` | `apple_developer_state` | `review` |
| `Library/Caches` | `macos_user_caches` | `cleanup_candidate` |
| `Library/Application Support/MobileSync/Backup` | `ios_backup` | `review` |
| `Library/Messages/Attachments` | `messages_attachments` | `review` |

### Last-Used / Updated Signals

Root-tool reports should include:

```text
bytes
files
dirs
created_unix
last_accessed_unix
last_modified_unix
metadata_changed_unix
newest_descendant_modified_unix
newest_descendant_path
days_since_modified
days_since_accessed
days_since_newest_descendant_modified
recommendation
rationale
```

`last_accessed` is a weak signal on macOS. Prefer `newest_descendant_modified_unix` when determining whether a tool root appears stale.

---

## 9. Time Machine & APFS Snapshot Awareness

Deleting files may not immediately free disk blocks if APFS local snapshots retain references.

Correct lifecycle:

```text
exclude rebuildable junk
  → delete rebuildable junk from reviewed plan
  → observe local snapshots
  → thin snapshots explicitly if requested
  → verify free space
  → write receipt
```

Agents may add Time Machine support only through explicit commands or plan artifacts. Do not silently thin snapshots.

Suggested commands:

```text
snapshot audit
snapshot thin --bytes 300GB
exclusion plan --from cleanup-plan.jsonocel --output tm-exclusions.sh
exclusion apply --from tm-exclusions.sh
```

---

## 10. Progress & Liveness UX

Long scans must prove they are alive.

Use:

```text
spinner       → liveness
counters      → proof of movement
byte rate     → proof of useful work
phase marker  → where time is being spent
progress bar  → delete-plan execution
```

The scanner should use a dedicated reporter thread reading atomics. Worker threads should not spam per-path logs.

Example console shape:

```text
⠸ auditing disk | phase=walking filesystem | files=812440 dirs=59211 seen=241.83 GB rate=184.92 MB/s skipped=93 errors=0 elapsed=82s
⠧ auditing disk | phase=building report | files=1429011 dirs=88412 seen=512.09 GB rate=0 B/s skipped=104 errors=2 elapsed=181s
✅ audit complete
```

Delete mode should use item-count progress because the plan size is known.

---

## 11. Privacy & Repository Safety

Source code is publishable. Real local output is not.

Do not commit:

```text
cleanup-plan*.json
cleanup-plan*.jsonocel
deletion-plan*.json
deletion-plan*.jsonocel
delete-receipt*.json
delete-receipt*.jsonocel
disk-audit*.json
disk-audit*.jsonocel
tool-root-audit*.json
tool-root-audit*.jsonocel
*.log
*.trace
*.receipt
```

Real reports may contain:

```text
absolute paths
usernames
project names
hidden tool directories
agent worktree names
file sizes
timestamps
local development patterns
```

Examples must be redacted.

Use replacement patterns such as:

```text
/Users/<user>/dev/project-a/target
$HOME/workspace/project-a/target
```

CI must reject accidental local path leaks in docs/examples.

---

## 12. Development Workflow & Agent Rules

Agents must strictly follow these rules.

### 12.1 Exhaustive Completeness

Do not leave placeholders, stubs, mocks, or deferred implementation notes.

Forbidden:

```rust
// TODO: implement this
unimplemented!()
todo!()
panic!("not implemented")
```

Allowed only in tests when explicitly testing panic behavior.

### 12.2 No In-Place Stream Editing

Do not use `sed` or `awk` to modify repository files. Use direct file replacement or structured patch tooling.

### 12.3 Compilation & Tests

Before submitting changes, run:

```bash
cargo fmt
cargo check --all-targets
cargo test
cargo test --doc
```

### 12.4 Destructive Code Review Rule

Any change touching deletion, snapshot thinning, exclusion application, or plan execution must update at least one of:

```text
domain doctest
integration test
OCEL receipt test
privacy/refusal test
```

### 12.5 No Self-Marked Completion

Agents may not claim completion merely because code was edited. Completion requires observed evidence:

```text
build passed
tests passed
doctests passed
privacy scan passed
relevant receipts emitted or validated
```

### 12.6 Post-Session Self-Clean

The repo's own `target/` is a recurring disk whale (measured 2026-10-03: 16 GB,
regrowing ~12 GB in five days of builds). Disk-pressure reclaim deletes rust
`target/` directories even while a session is active; a rebuild restores them.
`oclnr dev` is the path that cleans only this checkout:

- After heavy builds, before leaving the repo, run `oclnr dev` (first-party,
  receipted cleanup for the current directory's `target/`).
- Multi-root variant: `oclnr audit cargo-clean --root <PATH>`.
- Raw `cargo clean` / `rm -rf` remain hook-blocked; `oclnr dev` is the
  lawful path (handles macOS immutable flags, reports what it removed).

---

## 13. Definition of Done

A change is done only when all applicable checks are satisfied.

| Area | Required Evidence |
|---|---|
| Rust compile | `cargo check --all-targets` passes |
| Formatting | `cargo fmt` applied |
| Unit tests | `cargo test` passes |
| Doctests | `cargo test --doc` passes |
| CLI behavior | noun-verb command remains thin |
| Privacy | no real local paths in examples/docs |
| OCEL | emitted report validates structurally |
| Deletion | delete only from plan; receipt emitted |
| Snapshot | explicit user action; before/after state recorded |

---

## 14. Recommended Repository Shape

```text
osx-clnr/
  Cargo.toml
  README.md
  AGENTS.md
  LICENSE
  .gitignore
  src/
    main.rs
    nouns/
      audit.rs
      artifact.rs
      tool_roots.rs
      plan.rs
      delete.rs
      receipt.rs
      snapshot.rs
      exclusion.rs
      ocel.rs
      privacy.rs
      doctor.rs
    domain/
      artifact.rs
      audit.rs
      tool_roots.rs
      policy.rs
      plan.rs
      delete.rs
      receipt.rs
      ocel.rs
      redaction.rs
      time.rs
      tmp_roots.rs
    integration/
      fs.rs
      tmutil.rs
      docker.rs
      progress.rs
      tmp_roots.rs
  docs/
    GALL_CHECKPOINTS.md
    PRIVACY_MODEL.md
    OCEL_MODEL.md
    TIME_MACHINE_MODEL.md
  examples/
    redacted-disk-audit.jsonocel
    redacted-cleanup-plan.jsonocel
    redacted-deletion-receipt.jsonocel
  tests/
    fixtures/
      fake-home/
```

---

## 15. Project Positioning

This project is not merely a disk cleaner.

It is:

> **A plan-bound macOS developer disk auditor that emits OCEL evidence, manufactures reviewable cleanup plans, executes only from approved plans, and records deletion receipts.**

The command surface should make that obvious:

```text
noun = governed object
verb = allowed transition
plan = reviewable authority
receipt = proof of consequence
doctest = local law
Gall checkpoint = promotion gate
```
