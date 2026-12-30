# Changelog

## 26.12.29

### Changed
- Fail-closed hardening across planning, receipt sealing, and verification:
  - `DeletionPlan::content_hash` and `sign_approval` now return `Result<_, String>` rather than falling back to empty hashes on serialization errors, and `verify_approval` propagates `content_hash()?`.
  - `affidavit_integration::build_deletion_affidavit` validates every `Some(hex)` entry in `results[i].sha512_hash` via `Sha512Hash::try_from_hex`; `verify_chain_hash` fails closed when `stored` is `None`; `content_address` and `serialize_receipt` propagate errors via `anyhow::Result`.
  - `mcp::tools::ApprovalMetadata::verify` uses constant-time `mac.verify_slice(&sig_bytes)` with explicit malformed-hex rejection.
  - `integration::fs::find_large_files` uses `is_same_device_entry(meta_dev, root_dev)` to fail closed (`false`) on stat errors instead of assuming the same device.
  - `nouns::wizard` and `nouns::dev` interactive `Confirm` prompts default to `false` and fail closed on prompt/EOF errors via `resolve_confirm_outcome`.
  - `nouns::receipt` enforces a readable, valid `.affidavit.json` sidecar with a string `chain_hash` on `verify`, restricts missing-sidecar bootstrap minting on `certify` to explicit `--out` targets, and writes `--out` only when `verdict.accepted`.
- Workspace crate versions bumped to `26.12.29` (`osx-clnr` and `cfab-surface`) and MSRV raised to Rust `1.88` to match sibling `affidavit` (`26.12.8`).
- Relocated `fabric` adapter to `src/integration/fabric.rs` with `cfab-surface` wired.
- Moved exact per-path multiset parity into `DeletionReceipt::verify_with_context`.
- Aligned CI (`../affidavit`), `typos.toml`, `deny.toml`, `scripts/sanity.sh`, and documentation with `v26.12.29` and SHA-512 PQC law.

### Fixed
- MCP server hardening in `src/mcp/server.rs`: fixed `receipt(action: "verify", seal: true, confirm: true)` bootstrap ordering when an `.affidavit.json` sidecar does not yet exist, and replaced `.get(...).and_then(Value::as_*)` parameter extraction with strict typed JSON validation distinguishing absent/null values from type mismatches.
- Resolved `tests/receipt_reconcile_tests.rs` `serialize_receipt(&sealed)` signature alignment and removed stray 0-byte tracked files (`src/integration/agent_res`, `tests/agents`).
- Added `oclnr --version` CLI flag support on `Cli` and enforced duplicate-item count-mismatch checks even when informational receipt issues (`PathRecreated`, `SnapshotPinned`) are present.
- Fixed `github` delete confirmation test/executor boundary.
- Gate 2 hardening fixes: validated `monitor` `threshold_gb`/`margin_gb` bounds, hardened `integration::fabric` GitHub/root/duplicate handling and `Relation::try_new`, propagated `dev`/`wizard`/`daemon`/`github` confirmation and `list_repositories` errors, enforced MCP negative `top_n`/`max_reclaim_gb` checks, strict OCEL validation, and `doctor(ocel)`, sanitized `sj_projection` IRIs, and added CI checkouts for transitive sibling repos (`wasm4pm-contracts`, `smalt`).

## 26.12.22

### Added
- The autonomic disk tick is native oclnr capability (operator plan 2026-12-21; the tick's brains moved from an external Claude cron into the binary, run by launchd with the receipted pipeline as the only actuation path):
  - `drift {record,check,history}` — the observe step. `drift record` appends a free-space sample (`~/.oclnr/drift/samples.jsonl`, sealed affidavit + R-projection); `drift check` evaluates the series with I-MR limits and Western Electric run rules (min series 8; constant series is in-control by definition), **exit 2 = drift signal** (launchd-gateable; the repo's only `std::process::exit`), exit 0 = clean or insufficient; `drift history` prints the series with computed limits.
  - `plan build --verify-file-age` (opt-in; forced by the gated tick): file-level age gate — a candidate whose newest file mtime falls inside `--ignore-recent-hours` is dropped with a printed reason, closing the dir-level-age loophole where a 161 GB "stale" plan was all file-level fresh.
  - Retention taxonomy (`domain/retention.rs`): `RetentionClass` on every `PlanItem`/`DeletionResult` — ProtectedNever fences archives, chat-transcript trees, VM bundles, editor extensions, package stores, live-cwd trees, and `~/fmam` (N09); HumanDecision covers antigravity conversations/brain-fresh; StaleRegenerable reuses the reversibility classifier. CLI and MCP plan approve gain `--acknowledge-retention` / `acknowledge_retention` escape hatch; the tick filters to StaleRegenerable before planning, so it never signs a fenced plan.
  - `agents {report,scan}` — agent session-residue observation (antigravity brain/conversations, Claude `.claude/projects` transcripts, ocel-hot). Scan appends a growth baseline (`~/.oclnr/agents/scans.jsonl`); stale brain + stale ocel-hot surface as candidates; chat classes never do. Observation only: never deletes.
  - Gated tick: `autoclean run --gate drift --min-stale-gb N` — records its own baseline sample even on NOOP, escalates on lower-side SPC signals by tightening the cap (`min(cap, overshoot/GiB)`), filters retention-fenced items, no-ops below the min-stale floor (launchd-safe exit 0), and commits a JSONL ledger line + tick OCEL at every terminal outcome (`~/.oclnr/tick-ledger.jsonl`, standing noop/alive/partial/blocked + escalated flag).
  - `daemon install-disk-tick` — `com.oclnr.dtick` daily LaunchAgent (default 04:30) running the gated tick; argv preflight-verified against the installing binary (a stale build cannot register a crash-looping agent).
  - `receipt verify --reconcile-tolerance` (default 0.10): tolerant delta reconciliation — the measured df delta must witness the freed claim or the freed+snapshot-reclaimed claim (snapshot sidecar `<stem>-snapshot-receipt.jsonocel`) within tolerance; only Unexplained fails verify; no sidecars → byte-identical legacy behavior. MCP `receipt(action: verify)` forwards the optional tolerance.
  - MCP `drift` + `agents` tools (now 11 resource-grouped tools): drift signals surface as DATA (`verdict: in_control | insufficient_series | signal` + signals array), never as MCP errors — exit 2 is a CLI-only convention.
- Fork C: cancel Claude cron `b379594f` after 7 consecutive green launchd tick runs (operator plan; recorded here when done).

### Changed
- PQC-512 migration (operator law 2026-12-21: the superseded 256-bit digest is banned everywhere): `affidavit` switched to the sibling `../affidavit` workspace 26.12.8 as a **local path dependency** (not published — "we are not open sourcing our work anymore"), SHA2-512 domain hashing (`Sha512Hash`), SHA-512 chain law; `DeletionResult.blake3_hash` renamed to `DeletionResult.sha512_hash` — old signed plans must be re-approved (HMAC input changed), and licensor revocation seals use the new digest. `clap-noun-verb` pinned `=26.6.2` (the sibling workspace's diag.rs matches its non_exhaustive NounVerbError without a wildcard; 26.7 added enum variants).

### Fixed
- `plan build --ignore-recent-hours` now means what it says at file level; the age walk skips Github-kind items (they carry bytes: 0 and no on-disk tree).
- Nomination wall: every unattended `autoclean run` (builds-only, pressure, tick, plain daily) defers protected-never / human-decision items at nomination — named with their retention classes — instead of burning the whole run at the approve-time fence. Witnessed live 2026-12-22: a rust `target/` nested inside an archive tree was nominated by builds-only shape-matching and correctly refused at approve (fail-safe, nothing deleted); the wall now drops it before approval so the run completes, and gated runs credit the deferral to `deferred_items` in the tick ledger.

## 26.10.22

### Fixed
- Autoclean frees snapshot-pinned blocks. `delete execute --release-snapshots` removes every dated local Time Machine snapshot before free space is sampled, and `autoclean run` passes it. `keep-latest` left the newest snapshot, which still held the extents just unlinked, so the receipt recorded a `BytesFreedMismatch` and the volume gained almost nothing. OS-update snapshots are not dated and are not touched.

### Added
- `dedupe scan` (47291ce): read-only measurement of how many bytes could be reclaimed by replacing duplicate regular files with APFS clones (`clonefile`); measurement-only, never rewrites.
- `docker trim --confirm` (5add5ff): data-preserving guest `fstrim` inside the Colima VM so freed guest blocks return to the host; refuses to run without `--confirm`. `docker scan` also reports Colima VM disk images / Docker.raw host-side footprint.
- `tools git-worktrees` (7c70590): read-only git-worktree standing report (git-health).
- Pressure-triggered reclaim (6ed9727): `daemon install-pressure-monitor` installs a `com.oclnr.pressure` KeepAlive LaunchAgent running `monitor --watch --reclaim snapshots[,builds]`; new `monitor` flags `--threshold-gb` / `--interval-secs` / `--reclaim` (`--reclaim` and `--trigger-autoclean` are mutually exclusive).
- Fleet R-projection receipts (acdf150): every native receipt (delete execute, snapshot thin incl. the pressure path) now also emits an `R = receipt(A)` projection at `<stem>.r.json` beside it; `build.rs` stamps `OCLNR_BUILD_SHA` / `OCLNR_BUILD_DIRTY` at compile time. Schema v2 (010b81a): projections now require `work_order_id`, `origin_authority`, `provider`, and `provider_execution_id`; v1-only projections are refused by `validate_receipt.py`.
- `delete execute --thin-after` (f755a25): opt-in thinning of local APFS snapshots after deleting and before free space is sampled, so the receipt records released space instead of a snapshot-pinned shortfall; writes a sealed `<receipt>.thin.json`. Off by default, acts only with `--yes`, and a thin failure warns without aborting the receipt write; MCP `delete` gains the matching `thin_after` param.
- `snapshot thin` iteration (457db83, cee16ce): one `tmutil thinlocalsnapshots` pass can release only some snapshots, so thinning iterates until the target is met, nothing is left, no pass makes progress, or the pass cap is hit; receipts record one `ThinIteration` per pass plus a final `stop_reason` (`iteration_cap` / `nothing_left` / `no_progress` / `target_met`); legacy receipts still parse.
- Audit candidate sizing (f3d0ee4): `audit run` and the MCP scan summary record per-candidate `bytes` and rank the largest candidates (`largest_candidates`).

### Changed
- `daemon install*` hardening (3b3fae4, d5fb783): agents must run an oclnr-owned binary — install refuses a plist the current binary cannot run (no crash-looping cleanup agents); reinstall replaces the running agent, reloads it, and verifies the running program before reporting success.
- Plan safety filters (ec1f8c1, fbda47f, 079cee9): `plan build` drops any candidate containing git-tracked files and guards `uv-cache` as a package store; installed extensions/plugins/tool caches (`.vscode`/`.cursor` extensions, zcode plugin cache, bun, pre-commit, act caches) are fenced off from nomination (package-store classifier revision 3); the scan cache is namespaced by classifier revision so stale nominations cannot leak across revisions. `~/.npm/_npx` is now also treated as a package store and nominated whole instead of per-hash `node_modules` sub-paths (d7c421a).
- Scratch-workspace `.agents` classification (e7b120e): a `.agents` dir under a scratch segment of `~/.zcode/workspace` is classified Reversible by path instead of Unknown, with protected segments (e.g. rotated signing keys) still refused.
- MCP receipt surface (0bde148): `receipt(action: "verify")` verifies the receipt on disk (not just the in-memory copy); the approve schema adds `acknowledge_unknown_reversibility`; failed deletes are distinguished from live-build recreation.
- MCP `oclnr` resolution (44ffe7d): `oclnr-mcp` also resolves the `oclnr` binary from cargo's `target/<profile>/` when the running executable sits in a directory literally named `deps` (the test-harness layout), probed before `PATH`, so MCP server tests no longer require `oclnr` on PATH.

### Fixed
- `receipt verify` (CLI, MCP, GitHub) no longer fails on a snapshot-pinned reclaim shortfall (4fc7aa7): when local snapshots are present the shortfall is classified as an informational `SnapshotPinned` issue instead of a fatal `BytesFreedMismatch`; the MCP tool emits `RECEIPT_VERIFIED_SNAPSHOT_PINNED`.
- MCP `audit parse` accepts the single pretty-printed OCEL 2.0 document that `audit run --ocel-output` writes (c8f2eda); JSONL remains a fallback path.

### Security
- cargo-deny repair (44ffe7d): crossbeam-epoch bumped to 0.9.21 (RUSTSEC-2026-0204); `cargo deny check` is clean. Lockfile-only.

## 26.9.21

### Added
- `doctor ocel`: admits every workspace OCEL evidence log plus a generated one through the OCEL v2 adjudicator; recognizes deletion receipts (`execution_record`) and defers them to `receipt verify`. Step 8 of `scripts/sanity.sh`, alias `cargo doctor-ocel`.
- `--redact` on `snapshot audit/thin/delete` OCEL output (G8).
- `--redact` on `audit run` and `plan build` via the shared `write_output_file` writer (G8).
- Run-level OCEL v2 evidence for every autoclean run outcome.
- `doctor daemon` health check and durable launchd job logs.
- Unattended autoclean: budget cap, status, notifications, pressure trigger, daily launchd job, CLI `plan approve`.
- Docker.raw host-side footprint in scan/summary/prune; plain JSON receipt for docker/colima prune.
- DCM reversibility classification on plans and receipts; broader reversibility classifier.
- Global cache nomination in `plan build`; `--all-filesystems` on `audit scan`; `audit breakdown`.
- Fences for Photos libraries and Apple sandbox containers (TCC-protected).

### Changed
- `doctor privacy` honors `.gitignore` and skips `vendor/`; `.gitignore` covers `archive/`, `archive-*/`, `receipts/`.
- Hardlinked files are counted once; freed bytes are measured physically.
- MCP surface consolidated to resource-grouped tools.
- Version bump: `osx-clnr` 26.7.9 → 26.9.21, `cfab-surface` 26.7.0 → 26.9.21.

### Fixed
- OCEL validation defects: scan_root relationship, time-typed `created_at`, honest stage statuses.
- `delete_execute` MCP tool no longer times out mid-deletion at 30s.
- Volume probe no longer hardcodes `/`.
- Snapshot thinning hangs and delete-both bug.
- Clippy `-D warnings` errors; `test_github_discover_candidates` no longer depends on the calendar date.

### Not built
- `doctor diagnose`, `doctor plan-fix`, `doctor apply-fix` (UNSUPPORTED).
