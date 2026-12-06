# code-alignment — mac-artifact-cleaner v26.11.17

Standing: PASS

## Identity
- Path: `/Users/sac/mac-artifact-cleaner`
- Branch at generation: main
- HEAD: 97a77a76618070ad87aa4efe2d417c273d76ba26
- Tracked files: 238
- Tracked docs markdown: 71

## Build manifests (tracked at the commit above)
- `Cargo.toml`
- `Justfile`
- `CLAUDE.md`
- `AGENTS.md`
- `README.md`

## Top-level layout (tracked file counts)
- `.`: 19
- `.cargo`: 1
- `.chatmangpt`: 1
- `.github`: 2
- `cfab-surface`: 4
- `docs`: 77
- `examples`: 3
- `scripts`: 2
- `src`: 74
- `tests`: 17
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
python3 ~/zcode-cli/scripts/docs_v261117.py validate /Users/sac/mac-artifact-cleaner
```
Expected: exit 0 and `PASS`.

## See Also
- `~/zcode-cli/scripts/docs_v261117.py`
