# osx-clnr (CLI `oclnr`, codename Pentecost)

**A plan-bound macOS developer disk auditor and cleanup utility. It observes first, emits reviewable
OCEL evidence, deletes only from approved plans, and records receipts.** The crate is `osx-clnr`
at version `26.10.22` (`Cargo.toml` `[package]`), dual-licensed `MIT OR Apache-2.0`, and builds two
binaries: `oclnr` (`src/main.rs`) and the stdio JSON-RPC server `oclnr-mcp` (`src/mcp_main.rs`).
Its one-line operating law (`AGENTS.md`, section 0) is: never increase destructive power without
simultaneously increasing receipts.

Unlike cleaners that run `rm -rf` straight from a live scan, `osx-clnr` enforces a multi-phase
pipeline in which the scanner may propose, the plan may authorize, and the delete executor may act
only on the plan. The code is split into three layers (`PROJECT.md`): a side-effect-free
`src/domain/`, the CLI handlers in `src/nouns/`, and all filesystem, `tmutil`, Docker and launchd
I/O in `src/integration/`. The MCP server lives in `src/mcp/`.

**First praxis project.** osx-clnr is the reference implementation of the
[praxis](https://github.com/seanchatmangpt/praxis) house standard: CalVer, dual `MIT OR Apache-2.0`
license, workspace lints, rustfmt/deny/typos, a pinned toolchain (`rust-toolchain.toml`,
`nightly-2026-04-15`), a canonical `Justfile` (no Makefile), macOS CI (`.github/workflows/ci.yml`),
and an `osxclnr.toml` policy admitted through the [star-toml](https://crates.io/crates/star-toml)
`TrustedLoader` (`src/integration/config.rs`). Override it with the root-level `--policy <path>`
flag, declared on `Cli` in `src/nouns/mod.rs`, so it goes before the noun.

## Build and install

Toolchain: Rust `1.83` minimum (`Cargo.toml` `rust-version`), pinned nightly in `rust-toolchain.toml`.
The `Justfile` is canonical; `just --list` shows every recipe.

| Recipe (`Justfile`) | What it runs |
|---|---|
| `just build` | `cargo build` |
| `just release` | `cargo build --release` |
| `just install` | `cargo install --path .` (after `release`) |
| `just test` | `cargo test` |
| `just ci` (the default recipe) | `fmt-check`, `clippy`, `test` |
| `just sanity` | `./scripts/sanity.sh`: fmt, clippy, test, then the `doctor` checks |
| `just fmt`, `just clippy`, `just deny`, `just typos`, `just doc`, `just clean` | see `Justfile` |

Developer-experience aliases live in `.cargo/config.toml` (`cargo dx`, `cargo doctor-arch`,
`cargo doctor-ocel`, `cargo sanity`). CI runs `cargo fmt --all --check`,
`cargo clippy --all-targets -- -D warnings` and `cargo test --workspace` on `macos-latest`
(`.github/workflows/ci.yml`).

## Workflow

Deletion is plan-bound by design:

1. **Audit observes.** The filesystem is scanned with traversal barriers that avoid crawling
   `node_modules` or `target` while inventorying hidden tool caches (`.cargo`, `.cache`, `.npm`).
2. **Plan proposes.** A dry run writes a reviewable JSON plan of cleanup candidates ranked by age,
   size and tool-specific heuristics. Add `--include-global-caches` to nominate regenerable global
   caches (`.cargo/registry`, `Library/Caches`). Safety filters: any candidate containing
   git-tracked files is dropped, and installed extensions, plugins and tool caches are fenced off
   as package stores and never nominated (`CHANGELOG.md`, 26.10.22 "Changed").
3. **Human reviews.** The user inspects the plan or the emitted Object-Centric Event Log (OCEL v2).
4. **Delete executes only from a saved plan.** The scanner is disabled during deletion; the
   executor deletes exactly the paths listed in the reviewed plan.
5. **Receipt records the result.** `oclnr receipt verify` checks integrity and that the measured
   volume delta matches the claimed reclaim; a shortfall attributable to APFS snapshot pinning is
   reported as an informational `SnapshotPinned` issue, not a `BytesFreedMismatch` failure.

Typical commands (`src/nouns/mod.rs` registers the nouns):

```bash
oclnr wizard                       # interactive Audit -> Plan -> Delete -> Thin (alias: clean)
oclnr audit run                    # disk inventory with OCEL v2 evidence
oclnr plan build                   # write a reviewable cleanup plan
oclnr plan approve --plan cleanup-plan.json --yes
oclnr delete execute --plan cleanup-plan.json --yes
oclnr receipt verify --receipt <receipt.json>
```

When `--root` is omitted, `plan build` also scans recognised temp directories (`/private/tmp`,
`/private/var/tmp`, `$TMPDIR`, `~/tmp`, `~/.tmp`; replaceable via `OCLNR_TMP_ROOTS`) and nominates
idle, content-verified cargo target directories at least `--tmp-min-idle-hours` old (default 4,
`src/domain/tmp_roots.rs` `DEFAULT_TMP_MIN_IDLE_HOURS`) with no live process using them. Opt out
with `--no-tmp-dirs`; an explicit `--root` stays scoped unless `--include-tmp-dirs` is passed.
Temp-root items are re-checked for liveness and post-plan writes at `delete execute`.

A plan containing any Unknown or Irreversible-reversibility item cannot be approved without an
explicit acknowledgement (`src/nouns/plan.rs`, `PlanAction::Approve`):

```bash
oclnr plan approve --plan cleanup-plan.json --yes
oclnr plan approve --plan cleanup-plan.json --yes --acknowledge-unknown-reversibility
```

## Snapshot management

APFS local snapshots can pin deleted blocks so freed space never appears in `df`:

```bash
oclnr snapshot audit          # list all local snapshots
oclnr snapshot thin --bytes 20GB
oclnr snapshot delete --which oldest
oclnr snapshot delete --which all
```

`snapshot thin` iterates `tmutil thinlocalsnapshots` until the target is met, nothing is left, no
pass makes progress, or the pass cap is hit; receipts record one `ThinIteration` per pass and a
final `stop_reason` (`CHANGELOG.md`, 26.10.22).

## Emergency reclaim

When the disk is critically full (ENOSPC), `oclnr emergency` works on a mounted volume:

```bash
oclnr emergency        # dry run: show what would be reclaimed
oclnr emergency --yes  # execute: delete all local snapshots + sweep regenerable caches
```

`--mount` defaults to `/`; `--receipt <path>` writes a receipt only if space allows afterward
(`src/nouns/mod.rs`, `Command::Emergency`).

## Measurement and guest reclaim (non-destructive)

```bash
oclnr dedupe scan            # read-only: bytes reclaimable by replacing duplicate regular
                             # files with APFS clones (clonefile); measures, never rewrites
oclnr docker scan            # Colima VM disk usage + Docker.raw host-side footprint
oclnr docker trim --confirm  # run fstrim inside the Colima VM so freed guest blocks return
                             # to the host — data-preserving; refuses without --confirm
```

## Read-only fleet standing

```bash
oclnr tools git-worktrees    # read-only standing report over git worktrees (git-health)
```

## Unattended autoclean

`oclnr autoclean run` chains plan build -> plan approve -> delete execute -> receipt verify as
subprocesses of the running binary, for scheduled or unattended use:

```bash
oclnr autoclean run --yes
```

Safety posture (`src/nouns/autoclean.rs`): a hard `--max-reclaim-gb` cap (default 50) refuses, logs
and does not delete a plan claiming more; any plan containing an Unknown or Irreversible-reversibility
item is skipped rather than overridden; `--ignore-recent-hours` defaults to 24; it never touches
Docker/Colima or wholesale `~/Library/Caches`. Every run's plan and receipt files and a one-line
summary are logged to `~/Library/Logs/oclnr/autoclean.log`.

Unscoped `autoclean run` inherits the recognised temp-root cargo target scan (`--no-tmp-dirs` opts
out; `--tmp-min-idle-hours` defaults to 4), retains those items under `--builds-only`, and subjects
them to `--max-reclaim-gb`.

The chained `delete execute` runs with `--release-snapshots` (`src/nouns/delete.rs`): every dated
local Time Machine snapshot is removed before free space is sampled, so the newest snapshot cannot
keep pinning the extents just unlinked. OS-update snapshots are not dated and are never touched.
`delete execute` also accepts an opt-in `--thin-after` that thins after deleting and before sampling
and writes a sealed `<stem>.thin.json` beside the receipt (`src/nouns/delete.rs`,
`with_extension("thin.json")`; `CHANGELOG.md`, 26.10.22).

## Daemons and the pressure monitor

To run autoclean daily and unattended via `launchd` (`src/nouns/daemon.rs`, `DaemonAction`):

```bash
oclnr daemon install-autoclean    # com.oclnr.autoclean, daily at 04:15 local (--hour/--minute)
oclnr daemon install-pressure-monitor --threshold-gb 50
                                   # com.oclnr.pressure (KeepAlive): oclnr monitor --watch
                                   # --reclaim snapshots,builds (install default) — reclaims when
                                   # free space drops below --threshold-gb (required, no default),
                                   # polling --interval-secs (default 60 on install-pressure-monitor)
oclnr daemon status               # reports com.oclnr.monitor (alert-only), com.oclnr.autoclean,
                                   # and com.oclnr.pressure (reclaiming) when installed
oclnr daemon uninstall-autoclean
```

`daemon install*` refuses to install a plist the current binary cannot run (no crash-looping agents),
and reinstalling replaces the running agent and verifies its program before reporting success
(`CHANGELOG.md`, 26.10.22 "Changed").

Besides `--threshold-gb` and `--interval-secs`, `oclnr monitor` accepts (`src/nouns/mod.rs`,
`Command::Monitor`, where the clap defaults live; only `--receipt-dir` resolves its default in
`src/nouns/monitor.rs`, `default_pressure_receipt_dir`):

- `--margin-gb` (default 5) - hysteresis headroom above `--threshold-gb` to reclaim toward
- `--urgency` (1-4, default 4) - `tmutil thinlocalsnapshots` urgency for pressure thins
- `--snapshot-cooldown-secs` (default 600) / `--builds-cooldown-secs` (default 3600) - minimum seconds
  between pressure-triggered snapshot thins / build reclaims; per-strategy cooldown stamps live
  under `~/.oclnr/`
- `--builds-max-reclaim-gb` (default 50) - per-run cap for the builds reclaim
- `--builds-ignore-recent-hours` (default 2) - skip build directories modified within this many hours
- `--receipt-dir` (default `~/Library/Logs/oclnr/pressure`) - directory for pressure-reclaim receipts
- `--trigger-autoclean` (with `--autoclean-cooldown-hours`, default 6) - run `autoclean run --yes`
  on demand instead; mutually exclusive with `--reclaim`
- `--max-iterations` - stop after a bounded number of samples (for testing)

A standalone `monitor --watch` has no default `--reclaim`; pass `snapshots`, `builds` or both.

## MCP server

`oclnr-mcp` (`src/mcp_main.rs`, `src/mcp/`) is a stdio JSON-RPC Model Context Protocol server
that spawns `oclnr` as a subprocess and exposes resource-grouped tools for the audit, plan, delete
and receipt workflow, with a state machine (UNSTARTED -> AUDIT_COMPLETE -> PLAN_READY -> ...),
HMAC-SHA256 plan-approval signatures and the `acknowledge_unknown_reversibility` approve field
(`src/mcp/mod.rs`; `CHANGELOG.md`, 26.10.22). The workspace root comes from `OCLNR_WORKSPACE`
(default the home directory). Contract tests live in `tests/mcp_contract.rs`.

## Workspace extras

- `cfab-surface/` - workspace member crate, "SurfaceGraph fabric visualization for osx-clnr"
  (`cfab-surface/Cargo.toml`).
- `ui/` - a private Next.js 16 dashboard (`ui/package.json`; scripts `dev`, `build`, `start`, `lint`)
  with API routes under `ui/src/app/api/` for plan, receipt, doctor, snapshots and privacy panels.
  `ui/README.md` is the unmodified create-next-app template.
- `vendor/autofde-lab` - git submodule pointing at `seanchatmangpt/autofde-lab` (`.gitmodules`).
- `examples/` - `reclaim_check.rs`, `size_units.rs`, `snapshot_pipeline.rs`.

## Privacy and safety

The tool is safe to publish as source code, but its generated reports are machine-local evidence
files. Do not commit real output files such as `disk-audit.json`, `disk-audit.jsonocel`,
`cleanup-plan.json`, `cleanup-plan.jsonocel`, `deletion-receipt.jsonocel`, or `*.r.json` (the
`R = receipt(A)` projection written beside every native receipt). They can contain absolute paths,
project names, hidden tool directories, timestamps, file sizes and local development patterns.
The tracked `.gitignore` lists these patterns (for example the blanket `*.jsonocel`,
`disk-audit*.jsonocel`, `cleanup-plan*.json`, `delete-receipt*.jsonocel`, `*.r.json`).
`oclnr privacy` and `oclnr doctor privacy` cover the redaction side; `--redact` is available on
`audit run`, `plan build` and the snapshot OCEL outputs.

## Documentation

- [Gall Checkpoints: The Evolution of Pentecost](docs/GALL_CHECKPOINTS.md)
- [Privacy Model and Redaction Guidelines](docs/PRIVACY_MODEL.md)
- [Time Machine & APFS Snapshot Model](docs/TIME_MACHINE_MODEL.md)
- [OCEL v2 Reporting Model](docs/OCEL_MODEL.md)
- [C4 Architecture](docs/diagrams/C4_ARCHITECTURE.md), with sequence, state and class diagrams in
  `docs/diagrams/`
- [Gall Roadmap](docs/GALL_ROADMAP.md), [Performance notes](docs/PERFORMANCE.md),
  [Future Capabilities](docs/FUTURE_CAPABILITIES.md), [Fabric alignment](docs/CFAB_ALIGNMENT.md)
- `PROJECT.md`, `AGENTS.md`, `CLAUDE.md`, `CHANGELOG.md` at the repository root
- `docs/archive/` holds superseded plans (see its `README.md`); `docs/thesis/` holds the paper
  sources; `docs/jira/` holds per-release lane notes

## Repository status

| Item | Value (re-derived from HEAD on 2026-12-08) |
|---|---|
| As-of commit | `67cdab2` (`git rev-parse HEAD` -> `67cdab2e34296838e34c0c33cdf0322ab6b35561`) |
| Branch | `main` (`git branch --show-current`) |
| Primary language | Rust: 124 `.rs` files, 44025 lines; next is TypeScript, 1340 lines across `.ts`/`.tsx` |
| Rust line count command | `git ls-files '*.rs' \| xargs wc -l` (HEAD-blob equivalent: `git ls-tree -r --name-only HEAD \| grep '\.rs$' \| xargs -I{} git show HEAD:{} \| wc -l`) |
| TypeScript line count command | `git ls-files '*.ts' '*.tsx' \| xargs wc -l` |
| Last commit date | 2026-12-05 (`git log -1 --format=%cI` -> `2026-12-05T22:27:09-08:00`, "chore: preserve in-flight work (sweep 2026-12-05)") |
| README last changed | 2026-12-05 (`git log -1 --format=%cI -- README.md`) |
| Status word | active |
| Status evidence | The last commit is 3 days before the as-of date, inside the 30-day window; the two commits before it are dated 2026-11-16 and 2026-10-22 (`git log -3 --format='%h %cI'`) |
