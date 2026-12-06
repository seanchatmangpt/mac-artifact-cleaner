# RESOLUTIONS — v26.12.2 tmp-root scan

Cross-lane seams decided by the coordinator after the 10-lane planning wave (2026-12-02).

| seam | decision | why |
|---|---|---|
| scope switch | default-on when `--root` is omitted; `--no-tmp-dirs` opts out; explicit `--root` stays scoped unless `--include-tmp-dirs` | autoclean runs `plan build` unscoped and picks it up with no plist change; scoped builds and existing tests stay reproducible |
| detection | by content: cargo `CACHEDIR.TAG` (signature line + "created by cargo") and (`.rustc_info.json` or `debug/`/`release/`) | fan-out lanes use arbitrary `CARGO_TARGET_DIR` names (`pl-b12`); name rules cannot see them; other tools' tags are refused |
| reason string | `tmp build dir (cargo target, content-verified)` | classifies `Reversible` via the existing signals, and does NOT start with `rust target`, so `reclaim_rust_targets`, the live-cwd cut and the GB-cap exemption for plain targets never apply to it |
| idle window | `--tmp-min-idle-hours`, default 4, keyed on the newest file inside the dir | above the pressure path's 2 h lease window; `newest_mtime_shallow(…, 2)` misses `debug/deps` writes |
| liveness | cwd inside dir (`lsof -a -d cwd -Fn`, 0.5 s) OR command line naming the dir OR cargo holding `<dir>/.cargo-lock`; never "unknown liveness → nominate" | `lsof -u <uid> -Ffn` measured 46–50 s at load 75; cargo holds the lock for the whole build |
| delete time | tmp items re-checked at `delete execute`; refuse when busy or written after `plan.created_unix` | nothing re-checks anything between plan build and execute today |
| plan admission | `admit` refuses non-absolute / `..` paths; a tmp item needs its temp root in `plan.roots` | closes `/private/tmp/../Users/…`; a blanket roots rule would refuse global caches in `--root <p> --include-global-caches` builds |
| roots recorded | canonical temp roots appended to `plan.roots`; alias `/tmp` dropped from base roots when the temp scan runs | OCEL `candidate_root_rel` prefix-matches roots; no double walk |
| Time Machine | tmp items excluded from `extract_exclusion_candidates` | macOS already excludes temp dirs |
| test isolation | `OCLNR_TMP_ROOTS` REPLACES the recognised list | a test must never nominate or delete the developer's real `/private/tmp` |
| not in this order | plain `target/` dirs have no recency or liveness gate (`fs.rs:687-707`, intentional and tested) | recorded as defect D1 for its own ticket; blast radius |
| not in this order | `cache-clean` `$HOME` allowlist, MCP `plan_build` input, redaction of `/private/var/folders` ids | the MCP path inherits the CLI default; follow-ups in the ledger |
