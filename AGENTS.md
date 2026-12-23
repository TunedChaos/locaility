# AGENTS.md

Project-level rules for agents and contributors working in the LocAIlity repository.
Follow these on every task. They override general habits from other projects.

## Documentation, README, and Wiki Sync with main

- All documentation is part of the deliverable. `docs/`, `profiles/`, `INSTALL.md`, and
  `CONTRIBUTING.md` must stay current with the project state on `main`.
- `README.md` and the GitHub Wiki source pages in `docs/wiki/` are also release artifacts.
  Treat them as in scope for every change, not as follow-up work.
- Any change affecting behavior, features, CLI commands or flags, config keys, HTTP endpoints,
  MCP tools, dashboard UI, hardware profiles, agent platforms, security or licensing, or CI
  workflows must update, in the same commit or PR:
  1. `README.md` (user-facing summary, commands, and defaults).
  2. The canonical `docs/` topic file or the matching `profiles/` file.
  3. Every affected `docs/wiki/` page that mirrors that content.
- New flags, keys, endpoints, or tools need doc coverage before merge. Do not merge code whose
  user-visible surface is undocumented.
- Before promoting `dev` to `main`, or before cutting a release, audit `README.md`, `docs/`,
  `profiles/`, and `docs/wiki/` against the full diff landing on `main`. Remove stale references,
  add missing features, and delete claims about work that did not ship.
- Never edit the GitHub Wiki in the web UI. Edit `docs/wiki/` (Apache-2.0), validate with
  `./scripts/sync-wiki.sh --dry-run`, then let `.github/workflows/wiki-sync.yml` sync on pushes
  to `main`. Direct web edits are overwritten and break provenance.
- Keep page titles and anchors stable when renaming wiki pages, and update cross links in the
  same commit.

## Repository Standards

Summary of `CONTRIBUTING.md`. Read that file for full detail.

- Branches: semantic names (`feat/*`, `fix/*`, `docs/*`, `refactor/*`, `test/*`). Open pull
  requests against `dev`; only release promotion goes to `main`.
- Commits: semantic messages (`feat: ...`, `fix: ...`, `docs: ...`, `refactor: ...`, `test: ...`).
- Hygiene: run `./scripts/scrub-check.sh` and expect `scrub: clean`. Committed content must be
  pure ASCII with no em dashes or en dashes, and must contain no personal names, no private
  RFC1918 addresses, and no internal hostnames.
- Versions: use `scripts/bump-version` so `VERSION`, `gateway/Cargo.toml`, `gateway/Cargo.lock`,
  and `src/locaility/gateway.py` stay in sync; verify with `scripts/bump-version --check` and
  `scripts/check-version`.
- Size and structure: cap code files at 750 lines. When a file grows past that, split it into
  short-named, descriptive subdirectories. Enforce DRY; refactor repeated logic into shared
  abstractions rather than copying it.
- Tests and lint: `cargo fmt`, `cargo clippy --all-targets -- -D warnings` (zero warnings),
  `cargo test --manifest-path gateway/Cargo.toml --locked`, and
  `python3 -m unittest discover -s tests -v`. All must pass before a pull request.
- Licensing: dual licensed per `NOTICE`. Code is AGPL-3.0-or-later; rules and documentation
  (including `AGENTS.md` and `docs/wiki/`) are Apache-2.0. Do not change license scope without
  explicit instruction.

## Agent Working Rules

- Prefer small, reviewable diffs. One logical change per commit.
- Read the existing implementation and surrounding docs before editing; match local style.
- Verify claims: run the commands above and report real output, never assumed results.
- Do not invent flags, config keys, endpoints, or profile names. If something is missing,
  implement it and document it, or ask.
- Do not commit secrets, tokens, hostnames, or machine-specific paths. Use examples and env vars.
- Update the pull request checklist items that your change actually affects.
