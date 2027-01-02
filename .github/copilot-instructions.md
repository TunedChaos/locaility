# Copilot Security & Review Instructions (`locaility`)

When reviewing pull requests or generating CodeQL Copilot Autofix patches in `TunedChaos/locaility`, enforce every invariant below:

1. **Repository & code invariants:**
   - Zero tracked Python files or Python shebangs (`cargo xtask check-repo`).
   - Hard 750-line cap per code file (`cargo xtask check-file-size --strict-baseline`); split along domain boundaries rather than arbitrary line slicing.
   - Preserve the frozen v1 interface contract in `docs/interface-contract.json` (`cargo xtask check-interface-freeze`) and bump `VERSION` on changes landing on `main`.
   - Start every code file with a comment containing its relative path and resolve all `cargo clippy --workspace --locked --all-targets -- -D warnings` diagnostics.
   - Run incremental local compile + tests via `llm-use run --errors-only -- <cmd>` (draining/unloading idle local models first) after each major code change, and run full CI-parity `cargo xtask preflight --base origin/main` via `llm-use run` on the final code tree before `git push` or opening/updating a pull request.
2. **Security & privacy invariants:**
   - Zero telemetry during inference or normal CLI/MCP execution.
   - Never store cloud API keys in the repository or in gateway `config.json`.
   - Preserve DNS-rebinding (`Host` allowlist), CSRF (`Origin` / `Sec-Fetch-Site` / JSON `Content-Type`), and node bearer + HMAC-SHA256 replay-protected auth checks before touching filesystem or process state.
   - Keep remote profile validation (`crates/locaility-domain/src/profiles/{sync,sanitize,sanitize_schema,attestation}.rs`) fail-closed and synchronized with `TunedChaos/locaility-profiles` (forbid `extra_body`, raw `notes`, and `policy: "enforce"`; enforce size/count bounds and TLS 1.2+).
3. **GitHub Actions supply-chain rules:**
   - Pin every `uses:` reference in `.github/workflows/*.yml` to a full 40-character commit SHA with a version comment.
   - Never interpolate untrusted `${{ github.event... }}` expressions directly inside `run:` shell scripts; pass values via `env:`.
4. **Prose & documentation hygiene:**
   - Keep `README.md` and `docs/` updated in the same commit whenever CLI flags, config fields, or security behavior change.
   - Never use em-dashes or en-dashes in dialogue, UI strings, comments, or docs.
