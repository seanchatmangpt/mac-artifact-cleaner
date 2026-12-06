# _LANES — v26.12.2 tmp-root scan

Order: "update the osx-clnr to search all tmp dirs". Contract:
`~/.zcode/workspace/default/disk-clean-2026-12-02/_CODE-CONTRACT-W2.md` (pinned API; lanes interlock on it).
Coordinator owns every git transition and the verify ladder. No lane runs `cargo test`.

| lane | owned files |
|---|---|
| W1 domain | `src/domain/tmp_roots.rs` (new), `src/domain/mod.rs`, `src/domain/artifact.rs` (`CLASSIFIER_REVISION` only), `src/domain/delete.rs`, `src/domain/plan.rs` (`extract_exclusion_candidates` only), `src/domain/pressure.rs` (retain fns only), `src/domain/dcm.rs` (doctest only) |
| W2 integration | `src/integration/tmp_roots.rs` (new), `src/integration/mod.rs` |
| W3 CLI | `src/nouns/plan.rs`, `src/nouns/delete.rs`, `src/nouns/autoclean.rs`, `src/nouns/dev.rs`, `src/nouns/wizard.rs` |
| W4 tests | `tests/plan_tmp_dirs_tests.rs` (new) — stopped after ~30 min silent with no file created; taken over and landed by coordinator (12/12 passing) |
| W5 docs | `AGENTS.md`, `docs/GALL_CHECKPOINTS.md`, `README.md`, `docs/OCEL_MODEL.md`, `docs/PRIVACY_MODEL.md`, `CLAUDE.md`, `docs/diagrams/SEQ_AUDIT_PLAN.md` |

Seams pinned in `RESOLUTIONS.md`: reason constant, idle default, liveness probes, env override.
Coordinator seam fixes applied on W3 (`src/nouns/delete.rs` post-plan mtime match; `range(1..)` on `--tmp-min-idle-hours` in `src/nouns/plan.rs` and `src/nouns/autoclean.rs`).
Ticket history: `docs/jira/v26.12.2/OCLNR-261202-01.md`.
Reserved, not owned by any lane: `src/integration/fs.rs`, `src/nouns/audit.rs` (another session's
uncommitted edits), `docs/jira/v26.11.17/`.
