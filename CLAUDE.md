# CLAUDE.md

Follow `AGENTS.md` in the repository root. It is the single source of truth for
LocAIlity repository invariants.

Two invariants are non-negotiable and enforced by CI:

1. Zero Python: no `*.py` files, no `#!...python` shebangs, no Python scripts
   or hooks. Check with `./scripts/check-no-python.sh`.
2. 750-line hard cap per code file. Check with
   `./scripts/check-file-size.sh --strict-baseline`.

Also required: line-1 relative-path header comment on every code file, return
early guard clauses, zero telemetry, zero stored cloud API keys, ASCII
punctuation only (no em-dashes or en-dashes), and
`./scripts/release-preflight.sh --base origin/main` before pushing.