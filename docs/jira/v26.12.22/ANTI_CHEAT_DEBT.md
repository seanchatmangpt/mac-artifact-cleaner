# Anti-Cheat Debt Journal — v26.12.22 (disk-tick wave)

Standing: PARTIAL

Scanned 2026-12-22 (anti-cheat 26.12.18, repo-rooted stop-gate batch, 50-file cap).
The stop gate flags blocking-class findings across touched files. Per-file solo scans
undercount vs the repo-rooted batch (some findings are cross-file/root-context
sensitive), so the stop-gate counts are the ledger of record.

## Fixed this turn (fix-forward, verified)

- `src/nouns/autoclean.rs` AC-TEST-019 (:664) — `OCLNR_AUTOCLEAN_TRIGGER` env var
  swallowed `VarError::NotUnicode` into the "scheduled" default, silently mislabeling
  the OCEL evidence trail. Fixed: explicit match — NotPresent → "scheduled";
  NotUnicode → `format!("not-unicode ({e})")` — the evidence trail never claims a
  mangled trigger was "scheduled". Re-scan: **0 findings, 10/10**.
- `src/nouns/autoclean.rs` AC-CLAIM-005/011 ×5 (gate mode `--include-claims`:
  :30 "fully", :253/:320 bare `done.` markers in docs, :722 "always", :1128 bare
  "ALIVE" standing word) — all prose-claim defects rewritten: superlatives
  qualified, quoted log markers renamed to "terminal summary marker", the Fork A
  "always" now cites its mechanism, the standing word references the enum variant.
  Gate-mode re-scan: **0 findings, 0 blocking, 10/10**. fmt/clippy clean.

## Journaled (pre-existing, unscanned-by-solo or refactor-scoped)

| File | Stop-gate count | Observed classes | Disposition |
|---|---|---|---|
| `src/mcp/server.rs` | 54 | AC-OPT-011 + AC-CPLX-008 (`.get().and_then(as_*)` JSON idiom, lines 420–943, 1445–1730, 2212–2308 = pre-existing audit/plan/receipt handlers + OCEL-join helper) | Journal. The NEW drift/agents handler code (2064–2186) carries **0** findings. Fixing 54 sites = file-wide JSON-extraction refactor across pre-existing paths; deferred to a dedicated wave with its own gates. |
| `src/domain/r_projection.rs` | 9 | (solo scan clean — root-context-sensitive) | Journal. Pre-existing. |
| `src/domain/receipt.rs` | 5 | AC-CPLX-003 ×2 observed solo (:418, :474) | Journal. Pre-existing. |
| `src/domain/sj_projection.rs` | 3 | (solo scan clean) | Journal. Pre-existing. |
| `src/integration/fs.rs` | 7 | AC-CPLX-003 ×2 observed solo (:2569, :2586) | Journal. Pre-existing. |
| `src/integration/monitor.rs` | 1 | AC-CPLX-003 (:141) | Journal. Pre-existing. |
| `tests/github_tests.rs` | 19 | AC-TEST-024 (Medium) — pre-existing advisories (AC-TEST-020/024 were journaled in prior sessions) | Journal. |
| `tests/integration_tests.rs` | 13 | AC-TEST-024-class (Medium) | Journal. |
| `Cargo.lock` | 3 | (solo scan clean; lockfile-context findings) | Journal. Lockfile-only; no action. |

## Fix-forward plan

1. server.rs JSON-idiom refactor (AC-OPT-011/AC-CPLX-008, 54 sites): one dedicated
   wave — replace `.get().and_then(Value::as_str())` with a typed `param_str()`/
   `param_opt_str()` helper that distinguishes absent/null/wrong-type and errors on
   type confusion. Owned: next MCP wave. Gate: full sanity + MCP tests.
2. AC-CPLX-003 sites (receipt/fs/monitor + projection modules): one ERRC lane —
   each site gets absent/null/wrong-type discrimination. Owned: next ERRC cycle.
3. Test advisories (AC-TEST-024-class, 32 sites): review under the next
   test-integrity sweep; they are Medium (non-blocking standalone) and pre-date
   this wave.
4. Re-scan whole-repo batch at the top of the next wave with `--include-claims`
   to re-derive counts (the 50-file cap hid 25 files this scan).

## 2026-12-29 Update (v26.12.29 wave — verified foreground `anti-cheat scan`)

- **Blocking findings across all 42 modified, added, and previously journaled files:** **0 blocking** (exit 0 on every file under `anti-cheat scan`).
- **Clean 10/10 (0 findings):**
  - `src/domain/{affidavit_integration,delete,plan,r_projection,receipt,sj_projection}.rs`
  - `src/integration/{docker,fabric,mod,monitor}.rs`
  - `src/mcp/server.rs`
  - `src/nouns/{daemon,delete,drift,mod,plan,receipt,snapshot}.rs`
  - `tests/{delete_thin_after_tests,gate2_challenger_regression_tests,github_tests,mcp_v26_12_29_hardening_tests,receipt_chain_integrity,receipt_reconcile_tests,tick_gate_tests}.rs`
  - `docs/{sjira-mapping.md}`, `README.md`, `CLAUDE.md`
- **Non-blocking Medium findings (`0` blocking):** `src/integration/fs.rs` (6), `src/integration/github.rs` (1), `src/integration/tmp_roots.rs` (2), `src/mcp/tools.rs` (6), `src/nouns/dev.rs` (1), `src/nouns/github.rs` (9/10; 2 pre-existing Medium `AC-CPLX-013` lint-allow attributes, 0 blocking), `src/nouns/wizard.rs` (1), `tests/delete_nested_ordering_tests.rs` (1), `tests/integration_tests.rs` (10), `tests/plan_approval_tests.rs` (2).
- **Gate mode (`--include-claims`):** **0 blocking** across all modified, added, and previously journaled deliverables (including the 3 `AC-CLAIM-005` hits in `src/domain/sj_projection.rs`, cleared by Lane R1).
- **Resolved debt closures:** `src/domain/receipt.rs` (`AC-CPLX-003` ×2), `src/domain/sj_projection.rs` (`AC-CLAIM-005` ×3 under `--include-claims`), `src/integration/monitor.rs` (`AC-CPLX-003` ×1), `src/nouns/monitor.rs` (`check_once` `AC-CPLX-003` remediated -> `0` blocking), `tests/github_tests.rs` (`AC-TEST-020` ×1, `AC-TEST-024` ×7), `tests/integration_tests.rs` (`AC-TEST-023` ×2), `src/mcp/server.rs` (54 `AC-OPT-011`/`AC-CPLX-008` sites via strict typed JSON parameter validation distinguishing absent/null values from type mismatches), and `src/integration/fs.rs` (`AC-CPLX-003` at `verify_receipt_on_disk` and `verify_receipt_on_disk_snapshot_aware`).
- **Note on `cargo-deny check`:** `advisories ok, licenses ok, sources ok`; remaining `bans` error is strictly external (`affidavit-core` in sibling `../affidavit` missing `publish = false` for `aoq-wire` path dep), while `osx-clnr` (`publish = false`) and `cfab-surface` (`publish = false`) carry 0 wildcard errors.
