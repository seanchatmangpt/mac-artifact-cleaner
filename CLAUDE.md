# CLAUDE.md

## Identity

**Package:** `osx-clnr` | **Binary:** `oclnr` and `oclnr-mcp`  
**Codename:** Pentecost | **First praxis project** (house standard: CalVer, MIT OR Apache-2.0, workspace lints, justfile canonical, star-toml admitted config)  
**Purpose:** macOS developer disk auditor and cleanup utility.  
**Core invariant:** Never increase destructive power without increasing receipts. The scanner cannot delete; the deleter cannot scan.

## Build

```bash
cargo build
cargo test                        # unit + integration
cargo test <name> -- --nocapture
cargo clippy --all-targets -- -D warnings
cargo fmt -- --check
cargo run --bin oclnr -- <noun> <verb>
cargo run --bin oclnr-mcp         # MCP server (11 resource-grouped tools)

# Aliases (.cargo/config.toml)
cargo dx        # all tests
cargo sanity    # fmt → clippy → test → 7 doctor checks
cargo doctor-arch / doctor-sub / doctor-doc / doctor-priv
```

`scripts/sanity.sh` runs the full 10-step pipeline.

**Tests:** unit/doctests inline in `src/**/*.rs`; integration in `tests/`.

## Architecture

```
src/
  domain/      — Pure Rust. Zero std::fs, std::process, or OS calls. Business logic only.
  integration/ — All filesystem, OS, tmutil, Docker, GitHub I/O lives here.
  nouns/       — CLI subcommand handlers. Bridges integration ↔ domain.
  mcp/         — MCP server (oclnr-mcp): 11 resource-grouped tools exposing the full workflow over JSON-RPC.
```

**Workspace members:** `osx-clnr` (root), `cfab-surface` (visualization)  
**Path deps:** `affidavit` (`../affidavit`, sibling workspace) — receipt sealing under PQC-512

### Domain purity (hard constraint)

`src/domain/**` must have **zero** `std::fs`, `std::process`, or OS calls. Domain receives inert DTOs (`EntrySnapshot`, `DirSnapshot`) built by the integration layer. Violations are architectural defects.

### Domain modules

| Module | Role |
|---|---|
| `artifact` | Project-type detection (Rust, Node, Docker, …) |
| `audit` | Core scanning logic |
| `plan` | Plan generation from audit results |
| `delete` | Deletion logic (reads plan, produces results) |
| `receipt` | Receipt validation and proof generation |
| `ocel` | OCEL v2 builders and validators |
| `affidavit_integration` | Receipt sealing via `affidavit` crate |
| `tool_roots` | Tool root detection |
| `doctor` | Self-verification and diagnostics |
| `dcm` | Destructive Cleanup Model — `Reversibility` classification (`Reversible`/`Compensatable`/`Unknown`/`Irreversible`) threaded through `PlanItem`/`DeletionResult`/receipts |
| `docker_receipt` | Plain JSON receipt for `docker prune` (not affidavit-sealed) |
| `policy`, `time`, `redaction`, `crypto`, `github`, `ocl`, `tmp_roots` | Supporting domains |

### Integration modules

`fs`, `tmutil`, `doctor`, `github`, `docker`, `monitor`, `progress`, `backup`, `brew`,
`config` (approval secret sourcing), `fabric` (SurfaceGraph fabric), `git_health`, `notify`,
`ocl_store`, `scan_cache`, `tmp_roots`, `toolchain`, `xcode`

### MCP server (`src/mcp/`)

`oclnr-mcp` exposes 11 resource-grouped tools over JSON-RPC, each dispatched by an `action`
parameter, for Claude to drive the full workflow:

| Tool | Actions |
|---|---|
| `workflow` | `query` \| `clear` \| `rollback` |
| `audit` | `scan` \| `parse` \| `breakdown` |
| `plan` | `build` \| `inspect` \| `validate` \| `approve` |
| `delete` | `dry_run` \| `execute` |
| `receipt` | `parse` \| `verify` (pass `seal: true` to also seal with an affidavit proof chain) |
| `snapshot` | `audit` \| `thin` \| `delete` |
| `docker` | `scan` \| `plan` \| `prune` (requires `confirm: true`; writes a plain JSON receipt, not affidavit-sealed — Docker/Colima cleanup has no plan/approval concept to bind a seal to) |
| `emergency_reclaim` | *(no actions — standalone; scans and deletes in one call, kept separate from `delete` deliberately)* |
| `doctor` | `architecture` \| `substrate` \| `doctests` \| `privacy` \| `domain-purity` \| `scan-delete-separation` (dispatched by a `check` parameter; read-only, non-destructive) |
| `drift` | `record` \| `check` \| `history` — the disk tick's observe step. `record` appends a free-space sample to the append-only series (`~/.oclnr/drift/samples.jsonl`); `check` returns the I-MR + Western Electric verdict as DATA (`verdict: in_control \| insufficient_series \| signal` + signals array), never as an error; `history` prints the series with computed limits |
| `agents` | `report` \| `scan` — agent session-residue observation (antigravity brain/conversations, Claude chat transcripts, ocel-hot). Stale-regenerable classes surface as tick candidates; chat trees are report-only and transcripts are protected-never. Scan appends a baseline record so growth rates surface on the next scan. Observation only: never deletes |

**When using Claude to clean disk: use MCP tools — not raw `cargo run` or shell commands.**
This is enforced, not just advisory: `.claude/settings.json` has a `PreToolUse` hook on `Bash`
that inspects every shell command for two categories:
- **Destructive cleanup-shaped commands** (`rm -rf .../target`, `find ... -delete`,
  `docker system/container/image prune`, `colima delete`, `tmutil deletelocalsnapshots`,
  `cargo clean`) — blocked behind an explicit confirmation prompt naming the MCP tool that
  should have been used instead. Originally written to cover a failure mode from a prior
  session where Docker/Colima cleanup happened via raw `Bash` with no receipt, entirely
  outside this audit trail; the `docker` MCP tool above now closes that specific gap for
  `prune` (plain JSON receipt), but the hook still blocks raw `colima stop`/`colima delete`
  unconditionally — there is no MCP tool for Colima VM lifecycle (start/stop/resize) itself,
  only for what runs inside it (images/containers/build cache via `docker`).
- **Read-only disk-usage inspection commands** (`df`, `du`, `diskutil list`/`apfs list`/`info`,
  `tmutil listlocalsnapshots`) — allowed to run (no confirmation needed, nothing destructive),
  but the hook injects a note recommending `audit(action: "breakdown")` instead: it walks
  hidden dirs and non-artifact data (Library, caches, VM disk images) with physical block
  allocation and returns structured JSON, where `df`/`du`/`diskutil` return text that has to be
  parsed and — as happened in the same prior session — is easy to reach for reactively instead
  of reaching for the MCP tool built for exactly this. `tmutil listlocalsnapshots` gets pointed
  at `snapshot(action: "audit")` the same way.

### Disk cleanup protocol (mandatory)

Always drive cleanup through the MCP server. Never use `rm -rf`, `find -delete`, or raw `cargo run` for deletion — those bypass the audit trail and leave no receipt.

**Correct sequence:**
1. `workflow(action: "query")` — check if a prior scan/plan exists
2. `audit(action: "scan")` — scan filesystem, discover candidates (`tool_roots: true` for
   dev-tool caches); `audit(action: "breakdown")` for a full byte-accounted usage picture
   (includes hidden dirs and non-artifact data) when the question is "where did the space go"
   rather than "what's safe to delete"
3. `plan(action: "build")` — build deletion plan (supports `aggressive` and `deps` flags for
   `target/`, `node_modules`, caches)
4. `plan(action: "inspect")` / `plan(action: "validate")` — review what will be deleted
5. `delete(action: "dry_run")` — preview without deleting
6. `delete(action: "execute")` — execute with `confirm: true`
7. `receipt(action: "verify")` — verify claimed vs actual free-space delta; pass `seal: true`
   (with `confirm: true`) to also seal with a cryptographic proof chain

**Never do:**
- `rm -rf ~/*/target` or any direct shell deletion
- `find ~ -name target -exec rm -rf` 
- `cargo clean` as a substitute for the MCP workflow
- Skip straight to `delete(action: "execute")` without `plan(action: "inspect")` first

### CLI noun → domain mapping

| Noun | Domain |
|---|---|
| `audit run/summarize` | `artifact`, `audit` |
| `plan build/inspect/approve` | `plan` (`approve` HMAC-signs via `integration::config::approval_secret()` — CLI-only path, mirrors the MCP `plan(action: "approve")` tool) |
| `delete execute` | `delete` |
| `receipt verify` | `receipt`, `affidavit_integration` |
| `snapshot` | `integration::tmutil` |
| `docker scan/plan/prune/trim` | `docker_receipt`, `integration::docker` (`trim` runs guest `fstrim` in the Colima VM — destructive-adjacent, requires `--confirm`) |
| `dedupe scan` | read-only APFS `clonefile` reclaim measurement (never rewrites) |
| `tools git-worktrees` | read-only git-worktree standing report |
| `emergency` | `artifact`, `integration::fs` |
| `doctor` | `doctor` |
| `privacy` | `redaction` |
| `drift record/check/history` | `domain::spc` (I-MR + Western Electric run rules over the free-space series; `drift check` exits 2 on a signal — CLI-only convention, MCP returns the verdict as data), `integration::drift_store` (`~/.oclnr/drift/samples.jsonl`) |
| `agents report/scan` | `domain::agent_residue` + `integration::agent_residue` (`~/.oclnr/agents/scans.jsonl`); classification dispatch law — stale brain/ocel-hot are tick candidates, chat transcripts protected-never report-only |
| `autoclean run` | orchestrates `plan build` → `plan approve` → `delete execute` → `receipt verify` as subprocesses; hard `--max-reclaim-gb` cap (default 50) on non-target items, refuses a run whose only non-target item exceeds the cap; rust `target` dirs are always admitted (a rebuild restores them) and are outside that cap; Unknown/Irreversible items are deferred and do not cancel the run; `--ignore-recent-hours` defaults to 24h; never touches Docker/Colima or wholesale `~/Library/Caches`; `plan build` drops candidates containing git-tracked files and never nominates package stores (installed extensions/plugins/tool caches) |
| `monitor --watch --reclaim snapshots[,builds]` | `pressure` (`decide_reclaim`: Idle/Thin/Cooldown with margin + per-strategy cooldown stamps in `~/.oclnr/`); snapshots via `snapshot::thin_and_seal` (same sealed receipt as `snapshot thin`); builds via `autoclean run --builds-only --exclude-live-cwds` (regenerable build dirs only). Rust `target` dirs are deleted even when a live cwd or a fresh mtime would exclude another build dir. `daemon install-pressure-monitor` defaults to `snapshots,builds` |
| `daemon install-pressure-monitor/uninstall-pressure-monitor` | writes/loads a `com.oclnr.pressure` KeepAlive LaunchAgent running `monitor --watch --reclaim ...` |
| `daemon install-autoclean/uninstall-autoclean/status` | writes/loads a `com.oclnr.autoclean` launchd LaunchAgent running `autoclean run --yes` daily (default 04:15 local) — separate from the existing alert-only `com.oclnr.monitor` job. Install preflight refuses plists the current binary cannot run; reinstall replaces + reloads the running agent and verifies its program. Every native receipt also writes an `R = receipt(A)` projection at `<stem>.r.json` |

### Execution pipeline

```
oclnr audit run          →  disk-audit.json + disk-audit.jsonocel
oclnr plan build         →  cleanup-plan.json  (human reviews)
oclnr delete execute     →  reads plan only; no fresh scan
oclnr receipt verify     →  deletion-receipt.jsonocel
```

## Key Invariants

**Plan-bound deletion:** `delete execute` reads only from a saved `cleanup-plan.json`. No live filesystem scan during deletion.

**Dry run default:** Audit and plan phases produce JSON evidence only. `delete execute` requires `--receipt` path; destructive ops require explicit confirmation.

**Receipts seal everything:** After deletion, `affidavit_integration` wraps the receipt in a cryptographic chain (`affidavit` crate, `core` feature). `receipt verify` checks claimed vs actual free-space delta and validates OCEL referential integrity.

**OCEL delete event requirements:** Events must carry relationships to `deletion_plan`, `deletion_receipt`, `artifact_candidate`, and `filesystem_object`. Event type must be truthful: `snapshot_delete_requested` for deletes, `snapshot_thin_requested` for thins.

**Doctests are specification:** Domain functions carry doctests with positive + negative + refusal cases. Do not remove or weaken them.

## Dependencies

- **affidavit** (path `../affidavit`, 26.12.8) — Receipt sealing under PQC-512 (operator law 2026-12-21: the 256-bit digest is banned everywhere; SHA2-512 domain hashing is the replacement; `DeletionResult.sha512_hash`). Local sibling workspace, not published. Never enable `discovery`/`conformance` features — they pull `wasm4pm` which hard-pins `wasm-bindgen =0.2.100` and conflicts with chrono's transitive dep.
- **wasm4pm-compat** — OCEL v2 types and validation
- **ignore** — Filesystem traversal with barrier support
- **clap-noun-verb** (`=26.6.2` crates.io pin) — CLI framework
- **libc** — `statvfs` for free-space sampling
- **sled** — Persistent KV store

## Output Files (never commit)

`disk-audit.json`, `*.jsonocel`, `cleanup-plan.json`, `deletion-receipt.jsonocel` — contain absolute paths and local machine state. Covered by `.gitignore`.

`~/Library/Logs/oclnr/autoclean.log` — append-only log of every `autoclean run` invocation (plan/receipt file paths + a one-line summary), written outside the repo; not gitignored here since it lives outside the working tree.

## Gall Checkpoints

G0–G11 complete as of v26.12.29 (G9 promotion rule met; `doctor plan-fix`/`apply-fix` UNSUPPORTED).  
See `docs/GALL_CHECKPOINTS.md`. Do not add capabilities without corresponding receipts.
