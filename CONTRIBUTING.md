# Contributing to LocAIlity

Thanks for your interest in improving LocAIlity!

## Ways to contribute

- Report bugs and request features through issues.
- Fix bugs, add features, and improve performance.
- Improve documentation, rules, and example configurations.
- Write or improve tests.
- Review pull requests and discuss designs.

## Branches, commits, and targets

- Use semantic branch names: `feat/*`, `fix/*`, `docs/*` (and similar prefixes such as `refactor/*`, `test/*`).
- Use semantic commit messages (`feat: ...`, `fix: ...`, `docs: ...`, ...).
- Target the `main` branch with pull requests.

## Quality standards

- Keep files ASCII-clean: no em-dashes or en-dashes anywhere (use colons, parens, semicolons, or hyphenated words).
- No personal names, private RFC1918 IP addresses, or hostnames in committed content. Verify with `./scripts/scrub-check.sh` (expect `scrub: clean`).
- Maximum 750 lines per code file, enforced automatically in CI by `./scripts/check-file-size.sh`. Split files along clean domain and responsibility boundaries (handlers, storage, formatting, static assets, `*_tests.rs`), never arbitrary line-count slices.
- Pragmatic DRY: check for an existing helper or utility before writing a new one, and wait for a genuine repeated pattern (Rule of Three: 3+ call sites, or a shared invariant such as security or protocol parity) before introducing a new shared abstraction. Prefer a small amount of clear local duplication over coupling unrelated responsibilities.
- Rust: `cargo fmt` and `cargo clippy --all-targets -- -D warnings` must pass with zero warnings.
- Update `README.md` and the relevant `docs/` files in the same PR as any behavior or flag change.
- GitHub Wiki pages live in `docs/wiki/` (Apache-2.0) and auto-sync to the Wiki on pushes to `main`; edit them there and verify with `./scripts/sync-wiki.sh --dry-run`.

## Local compiles and tests

Always wrap compiles, linters, and test runs in `llm-use run --errors-only -- <cmd>` when LocAIlity is installed so active local inference drains and idle local-host model servers unload cleanly before Cargo or Vite runs.

1. **After each major code change** (finishing a feature, module, or multi-file refactor), run incremental compile and tests for the touched stack:

```sh
# Rust gateway changes:
llm-use run --errors-only -- sh -c "cargo clippy --manifest-path gateway/Cargo.toml --locked --all-targets -- -D warnings && cargo test --manifest-path gateway/Cargo.toml --locked"

# Dashboard changes:
llm-use run --errors-only -- sh -c "node --test dashboard/tests/*.test.mjs && npm --prefix dashboard run check"
```

2. **Before pushing or opening/updating a pull request**, run the full CI-parity preflight suite on the final code tree (includes `cargo build --release --locked`, `cargo test --locked`, dashboard build/tests, and automatic Playwright verification when `dashboard/` changed):

```sh
llm-use run --errors-only -- ./scripts/release-preflight.sh --base origin/main
```

You can also install the native Git `pre-push` verification hook in your clone so pushes automatically verify a fresh preflight receipt (or run preflight via `llm-use run` if stale):

```sh
locaility hooks install --platform git --project .
```

## Contributor License Agreement (CLA)

LocAIlity is dual-licensed by Tuned Chaos LLC (open source plus commercial licensing, see `COMMERCIAL-LICENSE.md`). To keep that model legally sound, every external contribution must be submitted under a Contributor License Agreement. The CLA does not transfer copyright ownership; it grants Tuned Chaos LLC the rights it needs to distribute your contribution under both license tracks.

### Which CLA applies

- **Individual CLA (ICLA):** for contributions made on your own behalf.
- **Corporate CLA (CCLA):** for contributions made in the course of your work, where your employer holds rights in them. Email support@tunedchaos.com to request a Corporate CLA.

### Grant terms

By submitting a contribution under the CLA you agree:

1. **You retain copyright** in your contribution.
2. **You grant Tuned Chaos LLC a perpetual, worldwide, non-exclusive, no-charge, royalty-free, irrevocable copyright and patent license** to use, reproduce, prepare derivative works of, publicly display, publicly perform, sublicense, and distribute your contribution and such derivative works, under both the open-source licenses and any commercial license Tuned Chaos LLC offers.
3. **You represent that you have the legal authority** to submit the contribution, including (for a CCLA) that your employer has approved the submission.

### How to complete it

- Confirm the CLA in your pull request (the PR template includes the confirmation).
- For a Corporate CLA, email support@tunedchaos.com; Tuned Chaos LLC will return the agreement for signature.

Pull requests with contributions not covered by a signed or confirmed CLA cannot be merged.

---

Copyright 2026 Tuned Chaos LLC