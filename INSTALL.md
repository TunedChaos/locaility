# INSTALL.md (for any agent)

This guide is for any agent, coding or not.

- If you can run shell commands, follow the steps directly.
- If you cannot run commands, walk the user through the same steps and questions: ask the user to run each command, have them paste or describe the output, and continue from there.
- Either way, never skip a step marked ASK.

## 0. Check install status or update

First check whether `locaility` is already installed on `PATH`:

```sh
locaility --version          # prints: locaility <version> (installed: <installed version>)
```

If you are working inside a git clone on a clean default branch, refresh it first so `VERSION` and `rules/local-first.md` reflect the latest release:

```sh
git fetch origin
git pull --ff-only           # only if clean and tracking the default branch
cat VERSION                  # the repository version
```

- If `locaility` is not installed yet (or `--version` says `installed: not installed`), follow **Steps 1 through 11** below for a fresh install. No git clone is required when using the prebuilt standalone binary.
- If the installed version is older than the latest release (or repository `VERSION`), update:
  - Standalone prebuilt install: run `locaility update --self` (downloads the matching release archive, verifies `SHA256SUMS` fail-closed, atomically swaps `locaility-gateway`, refreshes all multi-call links, and runs `locaility update`; pass `--version X.Y.Z` to pin a release, or re-run the installer from Step 1 / Homebrew upgrade).
  - Git checkout install: run `locaility update --from-source` (or `./scripts/install.sh --from-source`) to recompile from the Cargo workspace.
  - `locaility update` backs up the config and every rule file it changes (rule backups are stored under `<state_dir>/backups/rules/`, keeping the 5 most recent backups per target), preserves your saved layout and iteration level unless you pass `--reconfigure`, and updates all detected rule files. Skip the layout and iteration level questions unless the user wants to change them.
- After a fresh install or an update, close any setup gaps and surface new config options:
  - Run `locaility setup --json`. It reports every feature that is not `configured` yet (`idle_timeout`, `secret_guard`, `cloud_send_backs`, `service`, `harness`, `harness_migrate`, `models_cleanup`, `energy_ups`) plus `pending_options` for newly introduced config keys.
  - You can also inspect unseen config options directly with `locaility setup --pending-options`.
  - For each `unconfigured` feature or pending option, explain what it does, ASK the user whether to configure it, and apply their choice with `locaility setup --set ID=VALUE` (or the item's `command`). Record declined features with `locaility setup --mark ID=skipped` and dismiss unneeded pending options with `locaility setup --ack-options`.
  - Then run the **ASK. Scope and preferences** section below. It covers settings the user has never answered, and it always offers Keep defaults first.
- If the versions are the same, check whether any rule files are missing or stale before saying it is current:

```sh
locaility rules check
```

  - If `rules check` exits non-zero, tell the user which rule files need updating, ASK before modifying any existing file, and run `locaility rules install` (or `--platform ID` / `--project DIR`).
  - Also check `locaility rules list` to confirm **your own agent platform** is covered. If your platform uses app settings instead of a global file (such as Cursor), write a project rule with `locaility rules install --project DIR --platform ID` or give the user `rules/local-first.md` to paste into settings.
  - Whenever rules are installed or updated, read and apply the updated `rules/local-first.md` immediately in this session instead of waiting for the next session reload.
  - Otherwise, tell the user LocAIlity and its rule files are already current and only re-run steps the user asks for.

Daily check: the rules ask every agent to run `locaility update-check` before the first prompt of each day. It compares the versions, records the date in the state directory, and skips itself if it already ran that day. It never downloads models. If it reports an update, tell the user and ask before updating.

Follow these steps in order. Ask the user before any step marked ASK. Never download a model without asking. Never paste secrets into any model.

## ASK. Scope and preferences (ASK, never skip)

Run this section after Step 0 on every fresh install, update, or "already current" check, and again before Step 11. It covers settings the user has never answered, including settings added by a later version.

```sh
locaility configure --json                         # all unanswered settings, as a prompt payload
locaility configure --json --platform agents       # persistent individual-agent / multi-bot platforms (Grok Bot, OpenClaw, Letta, Hermes, etc.)
locaility configure --json --platform antigravity  # hybrid orchestrators that use both project and individual-agent scopes (Antigravity, Factory, Goose)
locaility configure --json --platform codex        # workspace coding tools that use project scope (Codex, Claude Code, Grok Build, Cursor, opencode, etc.)
```

The payload (`locaility.configure.v1`) lists every setting whose status is `pending` (never configured) or `defaulted` (a non-interactive install applied the default, but the user never answered). If `action_required` is false, continue.

Rules for asking:

- Ask the user about every listed setting. Always offer **Keep defaults** as the first option, before the individual choices.
- If the user picks Keep defaults, run `locaility configure --keep-defaults` (pass `--platform <id>` so only the settings that apply to your platform topology are marked answered).
- Otherwise record each answer with `locaility configure --set KEY=VALUE`.
- Ask only about the listed settings. Settings already answered are not asked again. After an update, only settings added since the last answers appear.
- If nobody is available to answer (an unattended install), run `locaility configure --non-interactive`. It applies the defaults, marks them `defaulted`, and they are asked again the next time the user is present. `locaility install` and `locaility update` do the same on their own when there is no terminal or `--yes` is passed, and ask directly when run in a terminal.
- `locaility configure --show` prints every setting with its value and status (`answered`, `defaulted`, or `pending`).

### If you spin up persistent, scheduled, or orchestrated individual agents or bots

This section applies whenever your platform creates **named, persistent, scheduled, or orchestrated individual agents or bots** with their own identity, memory, or isolated workspace alongside an account-level or gateway-level shared layer:

- **Multi-bot and stateful agent platforms (`--platform agents`, `grokbot`, `openclaw`, `letta`, `hermes`, `cagent`, `lindy`, `dust`, `anythingllm`, `librechat`, `open-webui`):** e.g., Grok Bot (persistent cloud-VM bots with shared account skills/profile memory; note that `--platform grok` is the local Grok Build CLI), OpenClaw (`openclaw agents add <name>` with per-agent `agentDir`, `SOUL.md`, `AGENTS.md`, `MEMORY.md` plus shared gateway skills), Letta (persistent `agent_id` instances with per-agent `MemFS` plus shared memory blocks), Hermes Agent, Docker Agent (`cagent`), and self-hosted multi-persona hubs.
- **Hybrid orchestrator platforms (`--platform hybrid`, `antigravity`, `agy`, `orchestrator`, `factory`, `goose`, `deepagents`):** platforms such as **Google Antigravity (with Gemini 4 Orchestrator, scheduled `/automation` jobs, or SDK-leased agents)** and **Factory Droids** that work inside project folders (`scope_projects`, below) **and** spin up standalone, scheduled, or multi-agent orchestrated runs (`scope_agents`). Note: short-lived helper subagents spawned mid-task inside an active workspace session inherit the parent session's scope rather than prompting separately, and are also required to route delegatable work through LocAIlity (`preferences.subagent_policy`).

If `scope_agents` is listed as unanswered (legacy alias `scope_grokbot` and value `this-bot` remain accepted for backward compatibility), ask:

**How should LocAIlity apply to your standalone, persistent, or orchestrated AI agents and bots?**

1. Keep defaults (ask each time a new agent or bot runs)
2. Have all standalone, persistent, or orchestrated AI agents and bots use LocAIlity from now on
3. Have only this individual AI agent or bot use LocAIlity from now on
4. Ask each time a new standalone, persistent, or orchestrated AI agent or bot runs

Then:

- **All individual agents / bots** (`locaility configure --set scope_agents=all`): persist this in your platform's shared account or gateway layer so every new agent or bot inherits it on first run (for example: on Grok Bot, save a shared skill named "LocAIlity install or update" plus a shared user-profile fact; on OpenClaw or Hermes Agent, enable the shared gateway skill; on Letta, record it in a shared memory block; on hybrid orchestrators like Antigravity, install global rules/hooks so standalone and scheduled orchestrator runs pick it up automatically). Each agent still follows Step 0 and asks before modifying any existing file.
- **Only this agent / bot** (`locaility configure --set scope_agents=this-agent`): record the choice in this specific agent's private memory or isolated workspace only (for example: this bot's own behavior memory on Grok Bot, this agent's `agentDir` `AGENTS.md`/`MEMORY.md` on OpenClaw, or this conversation/automation prompt). Do not write a shared account-wide skill or global rule; other agents and bots do not apply LocAIlity unless the user enables them.
- **Ask for each new agent / bot** (`locaility configure --set scope_agents=ask-new`): save a shared skill or rule named "LocAIlity install or update" whose first step asks the user whether that new persistent, scheduled, or orchestrated agent/bot should use LocAIlity, then records the answer in that agent's own private memory or workspace.

Do not store secrets in skills or memory. If the user later wants to change the scope, run `locaility configure --set scope_agents=VALUE` and update your shared skill, rule, or memory to match.

### If you work in project folders or code repositories

This section applies to workspace-oriented coding CLIs and IDEs (`codex`, `claude`, `grok` [Grok Build], `gemini` [Gemini CLI], `cursor`, `opencode`, `windsurf`, `cline`, `roo`, `zed`, `aider`, etc.) as well as **hybrid orchestrators** (`antigravity`, `factory`, `goose`, `deepagents`) when working inside a project directory.

If `scope_projects` is listed as unanswered, ask:

**Which project folders and code repositories should use LocAIlity?**

1. Keep defaults (ask in each new project or workspace)
2. Use LocAIlity in every project or workspace
3. Use LocAIlity only in this project
4. Ask in each new project or workspace

Record the answer with `locaility configure --set scope_projects=global|project|ask-new`. With `global`, install the rules for the platform globally (`locaility rules install --platform ID`). With `project`, install only a project rule (`locaility rules install --project DIR --platform ID`). With `ask-new`, ask the user when you first work in a project or workspace that has no LocAIlity rule yet.

### Other preferences

Ask about each remaining listed setting, with Keep defaults first:

| Key | Choices | Default |
| --- | --- | --- |
| `cloud_fallback` | `ask` each time, `auto` fall back to cloud, `never` use cloud | `ask` |
| `model_downloads` | `ask` before every download, `auto` up to the size limit | `ask` |
| `model_download_limit_gib` | size in GiB for `auto` (0 means every download still asks) | `0` |
| `heavy_gpu` | `anytime`, `quiet-hours` | `quiet-hours` |
| `quiet_hours` | local-time window `HH:MM-HH:MM` | `02:00-08:00` |
| `networked_nodes` | `off`, `on` | `off` |
| `updates` | `manual`, `notify`, `auto` (install after CI passes) | `notify` |
| `usage_log` | `on`, `off` | `on` |

Follow the answered values afterwards. For example, do not download a model without asking unless `model_downloads` is `auto` and the model is within `model_download_limit_gib`; do not use other machines on the network unless `networked_nodes` is `on`; and schedule heavy GPU work inside `quiet_hours` unless `heavy_gpu` is `anytime`. These preferences guide agents; they do not turn on network access or downloads by themselves.

## 0b. Choose machine role (ASK)

Before installing on a fresh machine, ask the user what role this machine will play:

1. **Primary device (`primary`, default):** the main machine where you run coding agents, the coordinator gateway (`locaility-gateway`), and local models.
2. **Dedicated remote worker node (`worker`):** a secondary GPU/CPU machine serving another coordinator over LAN or Tailscale (`locaility-node`). Pass `--role worker` to `locaility install` (skips global coding-agent rule files by default, writes a `0600` `~/.config/locaility/node.env` token, offers `locaility service install --node`, prints the recommended LAN SAS pairing command `locaility node join` alongside manual/SSH `locaility node add`, and interactively offers to submit a join request so an administrator can approve it with `locaility node approve <id> --code <DDD-DDD>` or in `/dashboard/nodes`; revoke anytime from the coordinator with `locaility node revoke <name>` or drop local worker credentials with `locaility node leave`). Note: you can also provision a remote worker directly from the primary coordinator over SSH with `locaility node add <name> --ssh <user@host>`.
3. **Both (`both`):** runs the primary coordinator gateway and rules plus a `locaility-node` worker service (`--role both`).

## 1. Install or build the standalone binary (ASK)

LocAIlity is a single standalone Rust multi-call binary (`locaility-gateway`, linked as `locaility`, `locaility-node`, `locaility-mcp`, `llm-use`, `llm-ask`, and `llm-find`). Python is not required, and no git clone is required for the prebuilt binary.

Ask the user which install method they prefer:

- **Prebuilt signed release binary (recommended, zero toolchain required):**
  - Linux / macOS (works with `bash` or POSIX `sh`; verifies `SHA256SUMS` fail-closed and installs all 7 multi-call links into `~/.local/bin`):
    ```sh
    curl -fsSL https://raw.githubusercontent.com/TunedChaos/locaility/main/scripts/install.sh | bash
    ```
    (From a local checkout, run `./scripts/install.sh`.)
  - Homebrew (macOS Apple Silicon and Linux, using the release formula generated with real `SHA256SUMS` digests):
    ```sh
    curl -fsSLO https://github.com/TunedChaos/locaility/releases/latest/download/locaility.rb && brew install --formula ./locaility.rb
    ```
  - Windows PowerShell:
    ```powershell
    irm https://raw.githubusercontent.com/TunedChaos/locaility/main/scripts/install.ps1 | iex
    ```
    (From a local checkout, run `.\scripts\install.ps1`.)
  - Verify SLSA build provenance with `gh attestation verify <archive> --repo TunedChaos/locaility`.
- **Build from source:** pass `--from-source` to `scripts/install.sh` (`-FromSource` on Windows) or run `cargo build --release --locked` inside a checkout (requires Rust 1.89+ and Node.js 20+ / `npm` so `crates/locaility-dashboard/build.rs` can compile and embed the SvelteKit `dashboard/` bundle; `node` and `npm` are never needed for prebuilt binary installs or at runtime). If Rust or Node.js is missing during a source build, ASK before installing them.

Make sure `~/.local/bin` (or the chosen `--bin-dir`) is on `PATH` so `locaility`, `llm-use`, `llm-ask`, and `llm-find` resolve directly. You can also generate shell completions with `locaility completions <bash|zsh|fish|powershell>`.

## 2. Detect hardware

```sh
locaility detect
```

Note the profile it picks: `llamacpp-single`, `multi-gpu`, `mlx-apple`, or `cpu`.

Hardware verification status:
- **Verified on real hardware:** `llamacpp-single` on Linux `x86_64` (AMD ROCm/Vulkan and NVIDIA CUDA GPUs), `distributed` networked GPU pooling (`locaility-node` coordinator + LAN worker; see `docs/profiles/distributed.md` and `docs/distributed.md`), and `cpu` / `1-hybrid` CPU slots.
- **Verified in CI:** signed prebuilt release binaries and installers on Linux (`x86_64`, `aarch64`), macOS (`arm64`), and Windows (`x86_64`), plus `energy.ups` NUT/`upower` telemetry via offline mocks (live USB HID UPS verification tracked in `#75`).
- **Experimental / community-verified:** `mlx-apple` (Apple Silicon MLX, `#7`) and `multi-gpu` (single-host multi-GPU vLLM/SGLang, `#8`). Hardware reports are welcome on those issues.

On machines with 2+ GPUs, `multi-gpu` supports power-of-2, odd (such as 3x H100), and heterogeneous GPU layouts. If the user disagrees with the detected profile, pass `--profile NAME` in later steps.

## 3. Show the layouts and let the user choose (ASK)

```sh
locaility plan
```

Show the options to the user in a short list: exact layout ID, number of model slots, memory per slot, and the example largest model and quantization for each. Ask which layout they want. If they have no preference, use the one marked recommended. Always pass the exact layout ID printed by `locaility plan` (for example `1`, `2`, `3`, `4`, or `1-hybrid`), never a guessed name.

## 4. Ask which iteration level (ASK)

Before running the installer, ask the user which iteration level they want. The iteration level decides how far local models go before a cloud model is used:

1. single: one local first draft, then the cloud model reviews and fixes.
2. iterate (default): the local model keeps fixing its own output until it compiles or builds, linters and type checkers report no errors or warnings, and tests pass (for non-code work: the draft meets the stated requirements and passes a local self-critique), capped at 5 local fix rounds, then the cloud model does the final review.
3. local-only: local models do all of the work; use a cloud model only when the user explicitly asks for it in that task.

State that the default is 2 (iterate until clean, max 5 rounds). Then pass `--iteration-level ID` (accepts 1, 2, 3 or the level names) to the install commands. If the level is iterate and the user wants a different cap, pass `--max-rounds N` (default 5), and also ask about the cloud-to-local send-back cap: pass `--max-send-backs N` when the user wants a value other than the default 3 (0 disables send-backs).

## 4b. Ask about resource reserves (ASK)

Ask how much of the machine should stay free for other work, and offer the presets:

1. dedicated: the machine mostly runs local models; minimal reserve (5% of RAM and VRAM, at least 0.5 GiB).
2. shared (default): 15% of RAM and VRAM, at least 2 GiB, and at least 20 GiB of disk.
3. light: the user works on the same machine at the same time; 30%, at least 4 GiB, and 2 CPU threads kept free.

Pass the choice as `--resources dedicated|shared|light` to the install or update command. Individual values can be changed later in the `resources` section of the config (see `docs/resources.md`).

## 5. Confirm gateway installation flags

If you installed the prebuilt binary in Step 1, `locaility install` configures slots, rules, and links without needing `cargo`, `node`, or `npm`. If building from source inside a checkout, pass `--from-source` so `locaility install --from-source` compiles `dashboard/` and the `crates/` workspace under `nice` with `cargo build --release --locked`. Passing `--gateway python` is retired (last shipped in `v0.7.0`) and exits with code 2.

## 6. Preview the install

```sh
locaility install --layout ID --iteration-level LEVEL --resources PRESET --dry-run
```

Use the exact layout ID from Step 3 (for example `1` or `1-hybrid`), the level from Step 4 (`1`, `2`, `3`, or the level name; add `--max-rounds N` or `--max-send-backs N` if changed), and the reserve preset from Step 4b (`dedicated`, `shared`, or `light`). `--dry-run` never prompts on stdin or writes files. Tell the user which rule files will be created or updated (each existing file is backed up first, and only the marked block changes), which launchers (`locaility`, `llm-use`, `llm-ask`, `llm-find`, `locaility-gateway`, `locaility-node`, `locaility-mcp`) will be linked into `~/.local/bin`, and what the "== Gateway" step will do. Use `--platform ID` (repeatable) to limit the rule files, `--worker-platform ID` / `--exclude-platform ID` for worker-harness roles, or `--no-rules` / `--no-link` to skip parts.

On Windows, the multi-call links (`llm-use`, `llm-ask`, `llm-find`, `locaility-mcp`) use a fallback chain: a symlink (needs Developer Mode or admin rights), an NTFS hardlink (same volume), or a `.cmd` shim next to the gateway binary (works across volumes).

## 7. Install (ASK if any existing rule file will be updated)

```sh
locaility install --layout ID --iteration-level LEVEL --resources PRESET --yes
```

Add `--max-rounds N` when the user chose a cap other than 5 for the iterate level, and `--max-send-backs N` when the user chose a send-back cap other than the default 3 (0 disables send-backs), plus `--from-source` if building from source. When `networked_nodes` is `on` on a coordinator (`primary` or `both` role) and the user explicitly wants LAN coordinator discovery, pass `--advertise-coordinator --enable-lan-listener` (or run `locaility coordinator advertise on` later; coordinator LAN mDNS advertisement is off by default, initializes a `0600` Ed25519 identity under `<state_dir>/identity/coordinator.{key,pub}`, and keeps `/admin/*` and `/dashboard` loopback-only). On a client machine that should connect to an existing LAN coordinator instead of running models locally, pass `--coordinator <URL|ID> --coordinator-fingerprint sha256:<64-hex>` (non-interactive remote installs require `--coordinator-fingerprint` and never trust an unverified remote peer silently; interactively, `locaility install` or `locaility coordinator list` / `locaility coordinator select` lets the user inspect and confirm a coordinator). The choice is saved in `<state_dir>/client_coordinator.json` (`0600`), while rule settings are saved in `config.json` and reused by later `locaility rules install` and `locaility rules check` runs. Read and apply the updated rules right away in the current session, then run `locaility setup --json` (Step 0) to review any remaining unconfigured features.

## 7b. Local agent harness (ASK)

`locaility install` already ran the harness step: it shows which harnesses are installed (opencode, goose, crush, cecli, aider, in priority order) and wires the chosen one to the gateway. You can also manage it directly:

```sh
locaility harness list [--json]              # catalog and detection
locaility harness select ID [--install]      # save the choice and wire the config
locaility harness sync-models [--dry-run]    # refresh the model list in the harness config
locaility harness migrate [--from PLATFORM] [--dry-run]   # bring rules/skills/MCP/agents over
```

Pass `--harness ID` to `locaility install` to pick a harness, and `--install-harness` to allow running that harness's install command (never run without consent). Under `--yes` nothing is installed; an already-installed harness is wired automatically. `llm-find get/remove` re-syncs the saved harness config so the model list stays current. Existing harness config files are backed up as `.locaility-bak-<stamp>` before every real write.

`locaility harness migrate` scans the source agent platforms (claude, codex, gemini, cursor, windsurf, cline, roo, zed, grok, shared-agents) and brings their rules, skills, MCP servers, and custom agents into the selected harness, filtered by what that harness can actually take (for example aider takes rules only). Use `--from PLATFORM` to limit the scan, `--only rules|skills|mcp|agents` to pick categories, and `--copy-skills` to copy skill directories instead of symlinking them. Secret-looking env values are never copied: only their variable names and warnings are recorded. Run with `--dry-run` first to see what would happen; without `--yes` and without a terminal it degrades to a dry run automatically.

## Optional: Configure the MCP server (ASK before editing client config)

`locaility-gateway mcp` is an on-demand stdio MCP server spawned by the client (never start it as a detached background daemon; only the HTTP gateway stays running in the background while needed; pass `--read-only` or set `gateway.mcp_read_only: true` to disable mutating admin/download actions). It exposes 24 tools: `locaility_status`, `locaility_list`, `locaility_pick`, `locaility_plan`, `locaility_profile`, `locaility_run`, `locaility_ask`, `locaility_unload`, `locaility_skip`, `locaility_usage`, `locaility_log_errors`, `locaility_wait`, `locaility_need`, `locaility_find_get`, `locaility_challengers`, `locaility_find_manage`, `locaility_doctor`, `locaility_config`, `locaility_service`, `locaility_harness`, `locaility_node`, `locaility_coordinator`, `locaility_rules`, and `locaility_telemetry`. MCP is provided by the Rust binary only:

- **Shell-capable agents** (CLI/IDE coding agents): prefer `llm-ask`, `llm-use`, and `llm-use run` directly (faster, avoids client MCP tool timeouts); MCP is optional.
- **Non-shell or MCP-first agents**: configure the MCP server in the client's MCP settings so tools can invoke LocAIlity cleanly. Always **ASK** the user before modifying any client config file (or print the snippet if you lack file access).

```json
{
  "mcpServers": {
    "locaility": {
      "command": "locaility-gateway",
      "args": ["mcp"]
    }
  }
}
```

## 8. Install the runtime

Open `docs/profiles/<profile>.md` and follow "Install the runtime". Prefer the user's package manager or an official release. ASK before installing system packages.

## 9. Add models (ASK before every download)

1. For each slot role, find candidates that fit: `llm-find need ROLE --explain` (for example `llm-find need code`, `llm-find need writing`).
2. Propose one model per slot role to the user. State its download size, the memory estimate, and the free disk space (all shown by `llm-find get REPO --capability CAP`, which is a dry run).
3. After the user agrees, download and register it: `llm-find get REPO --capability CAP --download --agent NAME`. Large downloads wait for quiet hours unless the user says to go now (`--now`); `--schedule` queues them instead.
4. One download at a time. You can also add models by hand under `models` in the config (format in the profile file), optionally setting `"tier": "small" | "medium" | "large"` and `"params_b"` (otherwise inferred automatically). Keeping at least one small fast model (4B-12B) alongside a larger model unlocks fast cold-start triage and multi-slot routing via `llm-use pick <task>` and `llm-ask auto --task <task>`.

## 10. Start and verify

```sh
llm-use up              # starts the backend and the gateway
llm-use status          # slots, loaded models, gateway URL
llm-use top             # interactive terminal UI (alias: locaility tui / llm-use tui; --once for snapshot)
llm-ask NAME "Reply with the word ready."
llm-use down            # unload models and stop backends when finished
```

Point agent harnesses at the gateway URL that `llm-use status` prints (OpenAI-compatible, `/v1`; Anthropic-style harnesses can point `ANTHROPIC_BASE_URL` at the same URL for `/v1/messages`). Set the header `X-LOCAILITY-Agent` if the harness allows it, so usage is attributed. The gateway also serves an embedded 6-view `/dashboard` web app (open `http://127.0.0.1:18765/dashboard` in a browser) covering Overview, Live & Queue, Nodes & Slots, Models & Profiles, Energy & UPS (`$/kWh` utility pricing), and the Web Control Panel (`/dashboard/control`). If anything looks off, run `locaility doctor` for eight baseline health checks (version sync, runtime binary, GPUs, PATH links, download lock, SQLite WAL, rule drift, gateway health) plus conditional `rules_audit` and `hardware_drift` checks.

## 11. Report to the user

Tell the user: the profile and layout, the iteration level, how the standalone Rust binary was installed (prebuilt release binary or `--from-source`), the rule files written (with backup paths), the models configured, and that the server is down. Remind them: `llm-ask usage --days 7` shows how much work stayed local.

## Undo

```sh
locaility rules remove --all          # removes only the marked block from each rule file
```

The config and usage database live in the state directory (`$LOCAILITY_STATE` if set, else `$XDG_STATE_HOME/locaility`, else `~/.local/state/locaility` on Linux and macOS, or `%USERPROFILE%\.local\state\locaility` on Windows). Delete it to start over.
