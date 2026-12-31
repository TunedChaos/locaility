# AGENTS.md

Repository invariants for every coding agent working in the LocAIlity gateway
repository. These rules are enforced by scripts in `scripts/` and by CI. Read
them before editing anything.

## Zero-Python policy (strict)

- Zero tracked `*.py` files, zero `#!...python` shebangs, zero Python scripts,
  hooks, or build steps anywhere in this repository.
- All tooling is native Rust, POSIX shell, or Node.js.
- Verify with `./scripts/check-no-python.sh` (exits non-zero on any violation).

## File size hard cap

- Every code file stays at or under 750 lines.
- Split along domain and responsibility boundaries (tests, templates, handlers,
  core logic), never by arbitrary line-count slicing.
- Verify with `./scripts/check-file-size.sh --strict-baseline`.

## Frozen v1 interface contract

- Public interfaces are frozen in `docs/interface-contract.json`.
- Additive changes within a major interface version must update the manifest.
- Breaking removals or renames require bumping the contract version and
  documenting the upgrade path in `docs/migrations.md`.
- Verify with `./scripts/check-interface-freeze.sh`.

## Versioning

- Bump `VERSION` on every commit that lands on `main`.
- Use semantic versioning for releases and semantic commit messages.

## Source file header

- Every code file starts on line 1 with a comment containing its complete
  relative path from the repository root, for example:
  `// gateway/src/hooks/guards.rs`.

## Code style and architecture

- Prefer return-early guard clauses for flat control flow.
- Reuse existing helpers before writing new ones (pragmatic DRY, rule of three).
- Avoid redundant work, unnecessary allocations, N+1 queries, and avoidable
  O(n^2) loops.
- Eliminate compiler warnings and linter findings; in Rust, resolve
  `cargo clippy` findings or document unavoidable ones with `//TODO`.

## Privacy and safety

- Zero telemetry: never collect, log, or transmit usage data. Disable any
  telemetry that is configurable.
- Zero stored cloud API keys: never store credentials, API keys, or tokens in
  the repository or gateway config.
- Scrub personal and machine-specific data: no home paths, private IPs, or
  key-like tokens. Verify with `./scripts/scrub-check.sh`.

## Prose and punctuation

- ASCII punctuation only. Never use em-dashes or en-dashes in code, docs, UI
  strings, or commit messages. Use hyphens only for hyphenated words.

## Local compile and test verification (after major changes and before PRs)

- Wrap all local compiles, linters, and test executions in `llm-use run --errors-only -- <cmd>` (or MCP `locaility_run`). `llm-use run` drains active local inference and cleanly unloads idle local-host model servers first so RAM, VRAM, and CPU are available for builds and tests.
- **After each major code change** (completing a module, multi-file refactor, schema/config change, or plan step): run incremental compile and unit/integration tests for the touched stack via `llm-use run --errors-only -- <cmd>` (for example `cargo clippy --manifest-path gateway/Cargo.toml --locked --all-targets -- -D warnings && cargo test --manifest-path gateway/Cargo.toml --locked` for Rust, or `node --test dashboard/tests/*.test.mjs && npm --prefix dashboard run check` for the dashboard).
- **Before `git push` or opening/updating a pull request:** run full CI-parity preflight on the final code tree via `llm-use run --errors-only -- ./scripts/release-preflight.sh --base origin/main` and make every gate pass (Playwright runs automatically when `dashboard/` changed against `--base`, or pass `--with-playwright` explicitly).