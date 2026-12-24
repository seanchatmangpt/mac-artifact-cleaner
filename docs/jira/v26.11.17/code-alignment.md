# code-alignment — osx-clnr v26.11.17

Standing: PASS

## Identity
- Path: `/Users/example/osx-clnr`
- Branch at generation: main
- HEAD: 91c62b23980979681ed022d296faa1748085e664
- Tracked files: 268
- Tracked docs markdown: 73

## Build manifests (tracked at the commit above)
- `Cargo.toml`
- `Justfile`
- `CLAUDE.md`
- `AGENTS.md`
- `README.md`

## Top-level layout (tracked file counts)
- `.`: 23
- `.cargo`: 1
- `.chatmangpt`: 1
- `.github`: 2
- `cfab-surface`: 4
- `docs`: 79
- `examples`: 3
- `scripts`: 2
- `src`: 89
- `tests`: 26
- `ui`: 37
- `vendor`: 1

## Prior doc waves
- `docs/jira/v26.9.11`
- `docs/jira/v26.9.19`
- `docs/jira/v26.11.16`

## Falsifiers
- Any tracked path above absent at HEAD, or a count differing from `git ls-files`.
- HEAD sha not equal to or an ancestor of the live HEAD.

## Acceptance
```bash
python3 ~/zcode-cli/scripts/docs_v261117.py validate /Users/example/osx-clnr
```
Expected: exit 0 and `PASS`.

## See Also
- `~/zcode-cli/scripts/docs_v261117.py`
