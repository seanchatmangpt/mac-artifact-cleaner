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
