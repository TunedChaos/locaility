# Coding Harnesses, Dynamic Auto-Pool Routing, Two-Stage Prerequisites & Weekly Remote Intelligence

LocAIlity pairs local and distributed LAN worker models with **44 vetted local-model-capable coding CLIs** across four tiers (`recommended`, `verified`, `community`, and `utility`), plus custom user drop-ins (`~/.config/locaility/harnesses.d/*.json`) and a 15-entry `graveyard` integrity guard.

Just as `"model": "auto"` frees you from choosing model weights manually per prompt, **`"harness": {"id": "auto"}`** makes coding harness selection empirical, intent-aware, and hands-off once you approve initial runtime prerequisites and installations.

## 1. Two-Stage Prerequisite & Harness Installation Consent

LocAIlity never silently downloads runtimes or runs third-party installers without explicit approval:

1. **Stage 1 (Runtime Prerequisites):** `gateway/src/harness/prereqs.rs` checks `curl`, `git`, `uv`, `node`/`npm`, `python3`, `pipx`, `go`, `cargo`, and `docker` across `PATH` and user-space directories (`~/.local/bin`, `~/.cargo/bin`, `~/.local/share/fnm`, `~/.local/share/nvm`, `~/go/bin`). Missing prerequisites prefer zero-sudo user-space bootstrappers first (`uv`, `rustup-init -y --no-modify-path`, `fnm` / `brew` / `winget` / `scoop`, `uv python install 3.12`) and fall back to OS package managers flagged `requires_sudo: true`.
2. **Stage 2 (Harness Binary & Safe Config Wiring):** Only after Stage 1 is satisfied or confirmed (`--install-prereqs` or interactive `[y/N]`) does `locaility harness select <id> --install` run the harness install command and atomically wire its config file (backing up pre-existing files as `.locaility-bak-<stamp>`).
   - **Aider (`uv tool install` upgrade-safe wiring):** Aider is promoted to `verified` (`prereqs: ["uv", "git"]`) using `uv tool install --force --python python3.12 --with pip aider-chat@latest` instead of `aider.chat/install.sh` (whose bundled `uv 0.5.9` would otherwise overwrite newer `~/.local/bin/uv` installations).
   - **Cloud session isolation (`env_profile`):** Single-endpoint CLIs (`claude-code`, `qwen-code`, `cline`, `gptme`, etc.) write isolated `~/.config/locaility/harnesses/<id>.env` files loaded only during `locaility harness run`, leaving personal cloud logins untouched.
   - **Zero-sudo headless daemon guard & managed interactive PTY drawer:** `POST /admin/control/system` (`action: "harness_install"`) refuses any `sudo`-requiring headless batch plan cleanly with `requires_sudo: true`, while `action: "harness_pty_start"` (Web UI inline PTY drawer and MCP `locaility_harness`) runs interactive installers inside a managed pseudo-terminal where routine safe prompts (telemetry opt-out, user-space PATH setup, and declining post-install interactive CLI launches such as `Start pi now? [Y/n]`) can be auto-answered, stored credentials inject blindly via `secret_ref` with rolling transcript redaction, and OS `sudo` prompts remain strictly human-only ephemeral inputs.
   - **Bounded installer hang watchdog (`LOCAILITY_INSTALL_TIMEOUT_SECS`):** Both non-interactive CLI/prerequisite installs (`prereqs.rs`) and managed interactive PTY sessions (`pty_session.rs`) enforce a `900s` default execution/inactivity timeout (configurable via `LOCAILITY_INSTALL_TIMEOUT_SECS`, clamped to `5..=3600` seconds, with a `3x` hard wall-clock ceiling on active PTY sessions) and terminate the entire child process group (`setsid` on Unix, `taskkill /F /T` on Windows) on timeout or stdio MCP client disconnect.
   - **OS-Keyring-first Blind Secrets Store (`locaility secret`):** Optional feed tokens (`HF_TOKEN`, `ARTIFICIAL_ANALYSIS_API_KEY`) and installer credentials live in the OS Keyring (`secret-tool` on Linux, Keychain `security` on macOS) with a `0600` `<state_dir>/secrets.vault.json` fallback outside `config.json`. Agents and Web UI listings see only `secret_ref` names, never secret bytes, and OS `sudo`/root passwords are rejected from persistence.

## 2. Hands-Off Dynamic Auto-Harness Routing (`harness.id = "auto"`)

Once one or more harnesses are installed and wired to LocAIlity, enable hands-off routing:

```sh
locaility harness select auto
```

- **Strict installed + wired safety boundary:** `harness/auto_select.rs` builds the live `auto` pool strictly from harnesses that are **both installed and wired to this LocAIlity gateway**, minus any IDs in `harness.exclude` and minus any static or weekly-flagged `graveyard` entries. Unwired personal binaries on `PATH` are never spawned automatically.
- **Intent selectors:** Supports `auto` (inferred from prompt, task role, or `--read-only`), `auto:edit` (surgical diff/patch favoring edit-diff harnesses such as `cecli`, `aider`, and `oh-my-pi`), `auto:build` (multi-file build/test/MCP favoring tool-loop harnesses such as `opencode`, `codex`, and `codewhale`), `auto:review` (`read_only_template` / review mode), `auto:unattended` (`autonomy >= bounded` and `recovery >= resumable`), and `auto:triage`.
- **3-layer joint `(model, harness, task_tier)` Thompson Sampling (`bandit_joint.rs`):** Evaluates feasible models across both local slots and remote LAN worker nodes (`/admin/nodes`) paired with every eligible pool harness. Cold-start Beta priors combine remote model ratings (`<state_dir>/model_intel.json`), remote harness scores (`<state_dir>/harness_intel.json`), and hardware/edit-format pairing physics under a strict pseudo-count cap (`4.0 * exp(-runs / 5.0)`), smoothly yielding to empirical SQLite v4 `harness_scorecards` and `model_scorecards` as live runs accumulate.
- **Automatic multi-harness model sync & cross-harness failover:** Whenever gateway models change, `wire::sync_installed_harnesses` refreshes every wired pool member automatically. During `locaility harness run`, prompts pass as discrete argv tokens (zero `sh -c` interpolation), and non-zero exits automatically fail over to the next-ranked `(model, harness)` arm when `router.auto_step_up_on_retry` is enabled.

## 3. Non-Blocking Weekly Remote Intelligence (`harness_intel.json` & `model_intel.json`)

When `preferences.intel_sync` is `"on"` (default; disable via `"off"` or `--offline`), gateway idle maintenance, `SessionStart` hooks, and `locaility update-check` run a detached, lockfile-deduplicated (`intel_sync.lock`) background check whenever cached metadata is older than 7 days (`604800` seconds), never blocking `/v1/*` inference:

- **Harness intelligence (`locaility harness intel <sync|whats-new|status>`):** Syncs `RyanAlberts/best-of-Agent-Harnesses` metadata (`harnesses.json`, `changes.json`, `curation-queue.json`) into `<state_dir>/harness_intel.json` (with `curation-queue.json` isolated as `unvetted: true` and `harness_intel.meta.json` SHA-256 verification). Built-in allowlisted HTTPS metadata endpoints (`EXTERNAL_INTEL_HOSTS`) sync out-of-the-box even when `preferences.require_attestation` is `"on"`, whereas custom third-party mirror overrides (`router.discovery.allowed_mirror_hosts` or `LOCAILITY_OPENROUTER_API`) require `--allow-unattested` or `router.discovery.allow_unattested_intel_feeds = true`. If an installed harness is newly flagged for star manipulation or archival, it is immediately sidelined from the `auto` pool.
- **Model intelligence (`locaility profile sync`):** Syncs OpenRouter `/api/v1/models` (enforcing `*v > 0.0` on paid ROI baselines so `"-1"` dynamic routers and `"0"` `:free` variants never corrupt cloud-savings math), `yyh-001/llm-value-rankings` (`data/models.json`), optional env-only `ARTIFICIAL_ANALYSIS_API_KEY`, Hugging Face GGUF/MoE sizing, and opt-in compacted `< 2 MiB` `ai-model-directory` / `free-ai-models` feeds into SHA-256-verified `<state_dir>/model_intel.json`.
- **Symmetric opt-in upgrade radar & on-demand prompts:** Whenever third-party intelligence (`harness_intel.json` + `model_intel.json`) and hardware/rubric fit indicate an uninstalled vetted harness outperforms your installed pool by `>= 8.0` points or fills a capability gap (such as an `edit_diff` harness on a 7B/CPU model), `PreInvocation` hooks, `locaility_pick`, `locaility_plan`, `/admin/router/decide`, and `/dashboard/control` emit a `recommended_harness_install` prompt so the Agent or UI can ask whether to install it (with per-harness `"Don't Ask Again"` memory via `locaility harness dismiss <id> [--reset]`).

## 4. Advisor, Isolated-Worktree `test-drive`, Walk-Away `audit` & Optional MIT Tooling

```sh
locaility harness list [--tier recommended|verified|community|utility] [--installed] [--json]
locaility harness recommend --need "unattended terminal coding agent" --open-source-only
locaility harness compare opencode cecli aider codewhale
locaility harness select --guided
locaility harness run "Explain and fix the failing parser test"
locaility harness test-drive opencode,cecli --model qwen3-coder --mine-commits 1 --verify-cmd "cargo test" --record-priors
locaility harness audit [--project DIR] [--init-bridges] [--dry-run]
locaility harness skills <list|install|remove> [NAMES|--all] [--yes] [--dry-run]
locaility harness mcp <check|install|remove> --advisor [--all] [--yes] [--dry-run]
```

- **Worktree pairing benchmark (`test-drive`):** Holds the local model and `AGENTS.md` constant across 1 to 4 harnesses in temporary detached `git worktree` checkouts cleaned up automatically via an RAII `Drop` guard, measuring `--verify-cmd` pass rate, wall time, diff churn, and walk-away portability score, with optional `--record-priors` feedback into `harness_scorecards`.
- **Walk-away portability audit (`audit`):** Pure-Rust check of `AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `.aider.conf.yml`, `.goosehints`, and `.cursor/rules`, flagging `> 32768`-byte truncation hazards and generating atomic backup-first `@AGENTS.md` bridge files under `--init-bridges`.

## 5. Attribution, Licensing & Liability Boundaries

- **Harness intelligence & optional MIT skills/MCP:** Dataset metadata synced into `<state_dir>/harness_intel.json` originates from [`RyanAlberts/best-of-Agent-Harnesses`](https://github.com/RyanAlberts/best-of-Agent-Harnesses) under **CC-BY-SA-4.0** (ShareAlike isolated strictly to the local metadata cache; never bundled in binaries or `rules/harnesses.json`). Clean-room factual rubric classifications in [`rules/harnesses.json`](../rules/harnesses.json) are authored independently for LocAIlity (`Apache-2.0`). Optional user-space skills (`~/.agents/skills/<name>`) and `io.github.RyanAlberts/agent-harnesses` (`uvx agent-harnesses-mcp`) are licensed under **MIT** by RyanAlberts (`LICENSE.txt` preserved on install).
- **Per-harness SPDX metadata & tiered Terms-of-Service consent:** Every cataloged harness in `rules/harnesses.json` declares `licensing.{spdx_id, copyright_owner, redistribution_policy: "user_fetched_only", tos_notice?}` (verified in CI by `scripts/gen-third-party-notices.mjs --check`). Permissive open-source harnesses install without extra license friction, while source-available (`crush` `FSL-1.1-MIT`), copyleft (`pr-agent` `AGPL-3.0-only`), and proprietary (`claude-code`) CLIs require a one-time recorded acknowledgement (`--accept-license` or `accept_license: true` saved in `<state_dir>/license_consents.json`).
- **Model intelligence feeds & full notices:** OpenRouter (`/api/v1/models`), [`yyh-001/llm-value-rankings`](https://github.com/yyh-001/llm-value-rankings) (**MIT**), Artificial Analysis (optional env-only BYOK), Hugging Face Hub, [`The-Best-Codes/ai-model-directory`](https://github.com/The-Best-Codes/ai-model-directory) (**MIT**, opt-in), and [`ClawLabsAI/free-ai-models`](https://github.com/ClawLabsAI/free-ai-models) (**MIT**, opt-in). See [`NOTICE`](../NOTICE), [`ATTRIBUTIONS.md`](../ATTRIBUTIONS.md), [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md), and [`DISCLAIMER.md`](../DISCLAIMER.md) (or run `locaility credits`).
