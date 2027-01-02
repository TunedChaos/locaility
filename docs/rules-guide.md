# LocAIlity Rules Guide

This is the detailed, on-demand reference for the rules in `rules/local-first.md`. The rules file stays compact so every agent session pays a small token cost; this guide holds the full workflows, flags, and enforcement details. Read the relevant section when you need it, not the whole file.

## Rendered rule variants

`rules/local-first.md` contains one shared body plus three iteration-level variants delimited by HTML comment markers:

```
<!-- level:single -->     ... lines for the single level ...  <!-- /level -->
<!-- level:iterate -->    ... lines for the iterate level ...  <!-- /level -->
<!-- level:local-only --> ... lines for the local-only level ... <!-- /level -->
```

At render time the renderer:

1. Keeps only the selected variant's inner lines and drops the other two blocks and the markers.
2. Substitutes `{level}` (the selected level name), `{max_rounds}`, and `{max_send_backs}`.
3. Collapses runs of blank lines so the output stays tight.

The renderer lives in `crates/locaility-domain/src/rules/rules.rs` (the rules file is embedded via `include_str!` in `crates/locaility-core/src/kit.rs`). Pick the level with `--iteration-level` on `locaility install`, `locaility update`, or `locaility rules install`. Defaults: level `iterate`, `max_rounds` 5, `max_send_backs` 3. See `docs/platform-install-matrix.md` for the full 24-platform target path and automated install/uninstall verification matrix.

### Delegation boundary and platform frontmatter

Every rendered orchestrator rule file codifies one explicit delegation boundary:

- **Must delegate locally first:** standalone modules, helpers, parsers, data structs with clear specs, unit and integration test suites, boilerplate refactors, documentation updates, and build/lint/test commands (`llm-use run --errors-only -- <cmd>` or MCP `locaility_run`). Consult `locaility_pick` / `locaility_plan` (or `llm-use pick <task>`) before editing delegatable code or tests.
- **Keep in cloud:** multi-module architecture planning, database or schema migrations, frozen contract edits (`docs/interface-contract.json`), reviewing local worker output (`locaility review-packet`), tiny surgical edits (`<= 20` lines in one file), and fallback after local retries reach `{max_rounds}` or LocAIlity returns `cloud_bypass: true`.

Per-platform formatting stays within harness budgets without contradiction:

- **Antigravity (`antigravity`, `.agents/rules/local-first.md` and `~/.gemini/config/rules/local-first.md`):** emits exact `snake_case` YAML frontmatter (`trigger: always_on` + `description`), keeping each file well below Antigravity's 24,000-byte per-file cap and preserving the shared 20,000-token global + `always_on` budget. Standalone `AGENTS.md` and `GEMINI.md` never carry rule-trigger YAML frontmatter.
- **Cursor (`cursor`, `.cursor/rules/local-first.mdc`):** emits `.mdc` frontmatter (`alwaysApply: true` + `description`).
- **Codex CLI, Claude Code, Gemini CLI, OpenCode, and GitHub Copilot:** emit clean Markdown managed blocks into `AGENTS.md` (< 4 KiB, well inside Codex's 32 KiB `project_doc_max_bytes`), `CLAUDE.md`, `GEMINI.md`, and `.github/copilot-instructions.md`.

## The cloud-to-local send-back loop

In the `iterate` level the cloud model does not jump straight to fixing failures. Instead it can send a concise fix plan back to the local model, which applies the fixes and re-verifies. The loop is bounded by two knobs:

- `max_rounds` (default 5): how many local fix rounds a loop gets. A round is one local attempt cycle (fix, build, lint, test).
- `max_send_backs` (default 3, `0` disables send-backs): how many times one prompt may be bounced from cloud back to local.

### Exit gates: when cloud fixes directly

Cloud returns a fix plan only when none of these gates apply. Cloud fixes directly instead when:

1. The fix is a tiny surgical edit (roughly 20 lines or fewer in one file).
2. A prior send-back made zero progress on the exact same failure.
3. Local is genuinely unavailable (a busy slot or active queue does not count).
4. The send-back cap is reached, or send-backs are disabled (`max_send_backs = 0`).

When the local fix-round cap is hit, escalation to cloud carries a short failure summary (commands run, remaining errors), not the whole context.

### Configuring the loop

- CLI: `locaility install`, `locaility update`, and `locaility rules install` all accept `--iteration-level <level>`, `--max-rounds N`, and `--max-send-backs N`.
- Setup: `locaility setup` includes a `cloud_send_backs` item that asks for the per-prompt cap (0 disables, skip to keep the default 3). It is not applicable in `local-only` mode and is skipped there.
- Config file: `rules.max_rounds` and `rules.max_send_backs` in `config.json`.
- Status: `locaility setup` reports the current state, for example "capped at N per prompt", "cloud-to-local send-backs disabled (rules.max_send_backs = 0)", or "not used in local-only mode".

## Routing: Steps 0 through 3

Examine every unique prompt before executing; do not carry over the previous prompt's model choice by inertia.

- **Step 0, deterministic tools first (0 tokens).** Before calling any LLM, use shell or code tools for mechanical checks: exit codes, `rg`/`grep`, `git diff`, linters, parsers. A log check that `rg` answers does not need a model.
- **Step 1, right-size the local model tier and strategy per step.** Match subtask complexity and context length to tier: `small` (~4B to 12B) for log triage, error extraction, classification, formatting, short summaries; `medium` (~13B to 24B) for general prose and medium edits; `large` (~27B to 35B+) for complex coding, debugging, reasoning, and critique. Pick with `llm-use pick <task>` (add `--plan`, `--prompt`, `--ctx`, `--subtasks`, or `--allow-chain` for automatic `single-small` / `single-large` / `chain` / `parallel` strategy selection backed by `locaility.db` history and scorecards), `llm-ask auto --task <task>` (or `--plan` / `--allow-chain`), or `llm-use plan-task` / `locaility_plan` for GPU/CPU and multi-node per-subtask placement; consult `llm-use list`, `llm-find installed`, and `llm-find need <workload>`. In default `balanced` mode (`router.auto_audit_enabled = true`), `select_plan` adaptively upgrades complex/`Large` coding tasks to a `draft -> critique -> revise` chain using a distinct, text-capable, tier-qualified critic model (preferring cross-family or distinct checkpoints over same-base LoRA adapters via `router.critic_diversity_bonus`) whenever a secondary critic slot is already warm without eviction, when the prompt carries high-risk signals (`unsafe`, auth/security, concurrency, architecture/migrations), or when the author model's empirical posterior confidence is below `router.audit_confidence_threshold` (`0.88`) and the critic beats direct cloud review ROI.
- **Step 2, respect slot topology and swap cost.** On multi-slot setups, route small steps to a warm or empty small slot without disturbing loaded larger models. On single-slot setups, reuse an already-loaded model rather than evicting it for one tiny check; prefer a small fast model when slots are empty. `llm-use pick --json` and `locaility_pick` report live `node`, `slot`, `in_flight`, `max_concurrency`, `busy`, and `parallel_ready` hints across healthy nodes while enforcing model `pin` rules; run subtasks concurrently across idle slots/nodes only when they are genuinely independent with settled interfaces and disjoint files (for example standalone docs, log triage, or diff review of finished code), and never split coupled code+docs work or overlapping files.
- **Step 3, remote cloud only when needed.** Hand text/code generation and heavy log reading to local models unless an exception applies or the step needs judgment local models cannot provide. Each local step returns only its result or a bounded diff/summary, never raw logs or the whole context.

The cloud model keeps the steps that need its own access: planning, tool calls, data fetching (connectors, email, web, tickets), and the final review. It receives fetched data as files or stdin for the local model to think over.

### Cloud effort fit and subagent local-first requirement

Verify the cloud model and effort level fit the step. Always prefer direct LocAIlity execution (`locaility_ask`, `llm-ask batch`/`chain`, `locaility harness run`) first; when spawning a host subagent is warranted, consult `locaility_pick` / `locaility_plan` first, use only LocAIlity-capable subagents (`self`, general `Task`/`Agent`, `swarm` workers; never tool-stripped/no-network `research`, `Explore`, or `Plan`), and require every subagent to route its own delegatable work through LocAIlity. Use lighter cloud effort for simple orchestration checks and reserve heavier reasoning models for complex multi-module architecture, deep debugging escalations, or high-stakes reviews. Switch models, or tell the user, when the active model is poorly matched to the prompt.

## Review packet workflow

For code review, run `locaility review-packet` in the repo first (or call MCP `locaility_telemetry` with `action: "review_packet"`). It prints one compact markdown packet:

- Changed files with diff stats (staged, unstaged, and untracked files).
- The last saved run's test/clippy results from `<state-dir>/logs/last-run.log`.
- TODO/FIXME/unsafe markers on added lines.
- An adaptive author-distinct cross-model diff audit (`--audit auto`, default, diff bounded to 400 lines) when code changes trigger high-risk signals (`unsafe`, security/auth, concurrency, `>= 4` changed code files, or `>= 180` added code lines), when the inferred author model's empirical posterior confidence is below `router.audit_confidence_threshold`, or when a qualified distinct critic is already warm on an idle slot.

Flags:

- `--base REF`: base ref to diff against (default: HEAD, i.e. uncommitted changes). Use it to review a branch against its base.
- `--out PATH`: write the packet to PATH instead of stdout, for handing off to another agent or session.
- `--audit auto|always|off`: cross-model audit policy (default: `auto`). In `auto` mode, empty diffs, docs-only diffs, low-risk diffs, `speed`/`cost`/`eco` profiles, and code trees already audited by a local critic finish in `0` LLM tokens; if a cold critic swap would exceed direct cloud review ROI, the packet skips the cold load and emits a deterministic `Cross-model audit (deferred to cloud reviewer)` focus block instead.
- `--no-audit`: shorthand for `--audit off` (pure deterministic packet).
- `--author-model MODEL`: explicit author model override to exclude from critic selection (otherwise inferred from recent non-critic `usage` history or `hook-state.json`).
- `--risk`: backward-compatible alias for `--audit always`.

The cloud reviewer reads the packet plus targeted hunks instead of whole files: use the packet to decide which files matter, then fetch only those diffs (`git diff <base> -- <path>`) or small line ranges. If the local audit is deferred or unavailable (no distinct qualified local model, cold swap exceeds cloud ROI, or gateway down), the packet notes why and everything else still works; read the targeted hunks directly.

## Heavy jobs and task holds

Compiles, builds, test suites, container builds, data processing, media pipelines, simulations, benchmarks, and GPU jobs can compete with loaded models for RAM, VRAM, CPU, and disk I/O.

- Wrap heavy jobs with `llm-use run -- <command>` (or MCP `locaility_run`). It waits cleanly via `/events/wait` if a local inference request is mid-flight (up to `LOCAILITY_RUN_DRAIN_TIMEOUT_S`, default 60s, never killing mid-stream output), unloads all idle local-host model servers regardless of the 15-minute `recently_used` window while keeping the gateway HTTP daemon, task holds, and remote worker nodes intact, sets `LOCAILITY_IN_RUN=1` on the child process, runs the command niced, saves combined output to `<state-dir>/logs/last-run.log`, and records a deterministic verification receipt in `<state-dir>/verify-receipts.json` keyed by the repository's effective code-tree fingerprint.
- **Two-tier local compile and test cadence:**
  1. **After each major code change** (completing a module, multi-file refactor, config/schema edit, or plan milestone): run incremental compile and tests for the touched stack via `llm-use run --errors-only -- <cmd>`.
  2. **Before `git push` or opening/updating a pull request:** run the full repo preflight/test suite via `llm-use run --errors-only -- <cmd>` on the exact final code tree (`cargo xtask preflight --base origin/main` in `locaility`, `npm test` in `locaility-profiles`, `npm run validate && npm test && npm run build:check` in `locaility-benchmarks`, or the project's test suite). Running `git commit` after a clean test pass without further code modifications preserves the exact code-tree fingerprint, while any post-test code edit invalidates the receipt and requires re-verification before pushing.
- Flags: `--errors-only` (slice error lines on failure; make it the default for builds and tests), `--keep-loaded` (small warm checks only), `--log PATH` (custom log file), `--json` (machine-readable), `--notify-url URL` (push completion), `--notify-token-env VAR`, `--notify-include-tail`, `--on-done CMD` (run a command when finished).
- Never store task logs in `locaility.db` (it stays counts-only).

### Task holds

`llm-ask` and the gateway tag each run with a task id via the `X-LOCAILITY-Task` request header (plus `X-LOCAILITY-Task-Pid`). The gateway holds that slot for the whole task and reloads the model into the same slot after the heavy job frees memory. The hold survives fix rounds, gateway restarts, and a crash of the owning process (released after the crash grace window). Release a hold you are done with using `llm-use release TASK`, or let it auto-release when the task finishes its steps or hits the fix-round cap.

You may keep a model warm for fast, lightweight checks (linters, quick type checks, small unit tests, quick scripts) only when the model fits entirely in dedicated VRAM with ample free system RAM, still running niced with capped threads.

### Reactive completion, never polling

Never use sleep loops, polling, or manual timers to check long-running tasks:

- Shell agents: run `llm-use run` in the foreground and wait for process exit so the harness wakes you automatically.
- Detached, remote, or bot workflows: pass `--notify-url` or `--on-done` to push completion results when finished.
- Waiting on a slot or event: `llm-use wait` blocks until a gateway event matches (`--for open|idle|ready|drained|done|...`, `--task`, `--timeout`, `--on-event CMD`); the equivalent MCP tool is `locaility_wait`.

When a task fails, spin the local model back up (calling `llm-ask` or the gateway reloads it automatically) and have it examine the saved log (bounded tail or error slice; MCP agents can call `locaility_log_errors`), then iterate through fixes under the configured iteration level before escalating to cloud.

## Optional stdio MCP server

`locaility-gateway mcp` is an on-demand stdio MCP server spawned by an MCP client, not a standalone background daemon. Never launch it detached in the background (only the HTTP gateway stays up while needed).

Decide whether MCP is worthwhile for your agent platform:

- Shell-capable agents (CLI/IDE coding agents) should prefer `llm-ask`, `llm-use`, and `llm-use run` directly (faster, no client MCP tool timeouts); MCP is optional.
- Non-shell or MCP-first agents benefit from registering the server with their client.

Twenty-four tools are exposed, in advertising order (mutating admin tools default to `apply: false` dry-run previews and can be disabled entirely via `locaility-mcp --read-only` or `gateway.mcp_read_only: true`):

| Tool | Purpose |
| --- | --- |
| `locaility_run` | Run a command with heavy-job handling (unload, nice, log, error slice). |
| `locaility_ask` | Text pass or concurrent multi-node `subtasks` DAG/batch through local models. |
| `locaility_status` | Gateway and slot status. |
| `locaility_list` | Configured models, load state, tiers, pick hints. |
| `locaility_pick` | Best model or multi-step strategy for a task description. |
| `locaility_plan` | Dynamic per-subtask GPU/CPU and multi-node placement (`POST /admin/plan`, optional apply/release and LAN staging). |
| `locaility_profile` | Resolve or list per-model parameter profiles, bounds, pricing, and quirk hints. |
| `locaility_unload` | Unload a model or the stack. |
| `locaility_skip` | Record a skipped local pass with a reason. |
| `locaility_usage` | Local vs non-local usage ratio. |
| `locaility_log_errors` | Error slice of the saved run log. |
| `locaility_wait` | Block until a gateway event matches. |
| `locaility_need` | Find a model for a capability no installed model covers. |
| `locaility_find_get` | Native download pipeline for a found model. |
| `locaility_challengers` | Discover external challenger models vs incumbents and bench history. |
| `locaility_find_manage` | Finder inventory and cleanup (`status`, `installed`, `caps`, `pending`, `prune`, `remove`). |
| `locaility_doctor` | Install health checks, live hardware detection, version sync, and update checks. |
| `locaility_config` | Setup options, preferences, profile overrides/sync, and gateway hot-reload. |
| `locaility_service` | Background `locaility-gateway` and `locaility-node` user/system services and `loginctl` linger checks. |
| `locaility_harness` | Local coding harness inventory, third-party-backed recommendations, dismissal memory, write-only `secret_ref` names, and interactive PTY installation (`install_start` prompts for user approval). |
| `locaility_node` | Secret-free distributed worker node CRUD, OpenSSH BatchMode provisioning, token rotation, and updates. |
| `locaility_coordinator` | Read-only client coordinator status and discovered LAN/DNS/IT coordinator inventory (`status` or `list`; mutating trust changes fail closed). |
| `locaility_rules` | Agent platform rules, native lifecycle hook wiring, and local harness selection/sync. |
| `locaility_telemetry` | Energy status/history, crash/OOM monitor forensics, git review packets, and benchmark history. |

Example client registration snippet:

```json
{
  "mcpServers": {
    "locaility": {
      "command": "locaility-gateway",
      "args": ["mcp"],
      "eager": true
    }
  }
}
```

### Zero-friction MCP tool visibility across client harnesses

Some agent clients hide MCP tools behind lazy discovery or deferred tool search unless eager loading is configured. Wire or audit client MCP configs with:

```sh
locaility harness mcp check [--platform ID] [--project DIR] [--json]
locaility harness mcp install --platform antigravity [--dry-run]
locaility harness mcp install --platform claude [--project DIR] [--dry-run]
```

Supported client targets and root keys:

- **Antigravity (`antigravity`):** `~/.gemini/config/mcp_config.json` (`mcpServers.locaility` with `"eager": true` so `mcp_locaility_*` tools appear directly in the agent's tool list; pass `--acp` for isolated ACP profiles that require lazy loading).
- **Claude Code (`claude`):** `.mcp.json` / `~/.claude.json` (`mcpServers.locaility` with `"alwaysLoad": true`). When a client connects with `clientInfo.name == "claude-code"`, `locaility-gateway mcp` also attaches `_meta["anthropic/alwaysLoad"]: true` to core routing and execution tools (`LOCAILITY_MCP_ALWAYS_LOAD=0` opts out).
- **Cursor (`cursor`):** `.cursor/mcp.json` / `~/.cursor/mcp.json` (`mcpServers`).
- **Gemini CLI (`gemini`):** `.gemini/settings.json` / `~/.gemini/settings.json` (`mcpServers`).
- **Codex CLI (`codex`):** `.codex/config.toml` / `~/.codex/config.toml` (`[mcp_servers.locaility]`).
- **OpenCode (`opencode`):** `opencode.jsonc` / `opencode.json` (`mcp`).
- **GitHub Copilot (`copilot`):** `.vscode/mcp.json` (`servers`) and `~/.copilot/mcp-config.json` (`mcpServers`).

Always ask the user before editing any client MCP configuration file, or provide the snippet when you do not have file access. Keep client tool timeouts in mind for very long jobs.

## Resource headroom and downloads

- Keep enough headroom for the machine to stay responsive. Respect the resource reserves in the config's `resources` section; the presets are `dedicated`, `shared` (default), and `light`. See `docs/resources.md` for the exact percentages and floors. The capacity planner already leaves room for reserves, and a model load is refused when free memory would drop below the reserve.
- Run heavy jobs niced, with capped threads. Do not flood the local models with parallel jobs beyond the slot concurrency caps; let the queue do its job.
- One model download at a time; check free disk first.
- Always ask the user before any model download, regardless of size. State the download size, memory estimate, and free disk space. Use `llm-find need <workload>` for capability gaps, then a dry run (`llm-find get REPO --capability CAP`), then the real fetch (`llm-find get REPO --capability CAP --download --agent NAME`).
- Large downloads (at or above `large_download_gib`, default 5 GiB) wait for quiet hours (about 2 to 8 AM ET) unless the current task needs it right now (`--now`) and the user approves.
- Text GGUF models register for llama-server; every other kind runs through its own tool in an isolated venv under `<state-dir>/tools/`, never inside llama-server.

## Usage logging and ROI audits

- **Usage logging and ROI audits**:
  - Local passes through `llm-ask` or any agent harness pointed at the gateway are logged automatically.
  - Spawned subagents automatically receive round-robin multi-node slot/model targets and `--agent <host>-subagent` (`antigravity-subagent`, `claude-subagent`, `cursor-subagent`, `gemini-subagent`, plus `locaility-worker` and `locaility-researcher`), and `GET /admin/usage` (`actor_breakdown`), `llm-ask usage`, and `/dashboard` break out **parent vs. subagent** local share separately from benchmark traffic.
  - Log every non-trivial unit of work that skips the local pass: `llm-ask skip --agent NAME --reason trivial|live-call|voice|current-facts|model-unavailable|other`.
- Check progress with `llm-ask usage --days N`, which shows the local vs non-local ratio. One-time model downloads and cold model-load or queue wait time (`queue_ms`) are recorded separately and excluded from inference execution time (`latency_ms`).
- `locaility.db` stays counts-only; run logs live in files under the state directory's `logs/`.
- For ROI audits, combine the usage numbers with the gateway's live telemetry at `/dashboard` (see `docs/dashboard.md`): token share, slot occupancy, queue waits, and model swap frequency show whether cloud usage is actually going down.

## Model replacement: llm-find challengers and locaility bench

Discover external challenger models claiming to beat installed role incumbents with `llm-find challengers --role ROLE` (or MCP `locaility_challengers`), which checks Hugging Face, Ollama, and public benchmark leaderboards against slot memory, free disk space, and recorded `locaility.db` benchmark scores. Present download size, memory estimate, and free disk space to the user before downloading any challenger.

Replace an installed model for a role only after a challenger wins a benchmark for that role on this hardware. Do not accept popularity or claimed scores as evidence.

## Workspace hygiene, unused-model pruning, and post-update prompts

- **Workspace cleanup**: after each task or step, delete temporary/scratch files, backup copies, one-off scripts, screenshots, and logs you created that are not needed to continue or finish the project.
- **Unused-model pruning**: `models_cleanup.prune_unused` (default `true`, configurable via `locaility install --prune-unused` or `locaility setup --set prune_unused=...`) lets `llm-find prune` suggest removing unused model entries while preserving active high-quality models regardless of size, default models, `keep_models`, and sole capability providers.
- **Post-update config prompts**: `locaility update` checks `<state-dir>/setup-state.json` for newly introduced config options. Interactive updates walk through them directly; non-interactive updates emit a `locaility.option_prompts.v1` JSON payload (also queryable via `locaility setup --pending-options`) so agents can present choices to the user and apply them via `locaility setup --set ID=VALUE` or dismiss them with `locaility setup --ack-options`.
- **Scope and preference prompts**: `locaility configure` manages install-scope and behavior preferences stored under `preferences` in config.json: `scope_agents` (`all`, `this-agent`, `ask-new`; default `ask-new`; legacy aliases `scope_grokbot` and `this-bot` migrate transparently without re-prompting), `scope_projects` (`global`, `project`, `ask-new`; default `ask-new`), `cloud_fallback` (`ask`, `auto`, `never`; default `ask`), `model_downloads` (`ask`, `auto`; default `ask`), `model_download_limit_gib` (default `0`), `heavy_gpu` (`anytime`, `quiet-hours`; default `quiet-hours`), `quiet_hours` (default `02:00-08:00`), `networked_nodes` (`off`, `on`; default `off`), `updates` (`manual`, `notify`, `auto`; default `notify`), `usage_log` (`on`, `off`; default `on`), `profile_posture` (`eco`, `balanced`, `quality`; default `balanced`), `profile_sync` (`on`, `off`; default `on`), plus optional advanced keys (`hook_enforcement`, `subagent_policy`, `require_attestation`, `auto_trial`). Answer status is tracked per key in `setup-state.json` as `answered` or `defaulted`. `locaility configure --json` lists keys never answered, `--set KEY=VALUE` records an answer, `--keep-defaults` accepts the defaults, `--show` prints values and status, and `--platform ID` tailors scope questions across three topologies: persistent individual-agent / multi-bot platforms (`agents`, `grokbot`, `openclaw`, `letta`, `hermes`, `cagent`, `lindy`, `dust`, `anythingllm`, `librechat`, `open-webui` -> `scope_agents`), hybrid orchestrators (`hybrid`, `antigravity`, `agy`, `orchestrator`, `factory`, `goose`, `deepagents` -> both `scope_agents` and `scope_projects`), and workspace coding CLIs (`codex`, `claude`, `grok`, `gemini`, `cursor`, `opencode`, etc. -> `scope_projects`). Short-lived helper subagents spawned mid-task inside a workspace session inherit the parent session's scope and must also route delegatable work through LocAIlity. Non-interactive installs apply defaults and mark them defaulted, so they are asked again on the next interactive run. See the ASK section of INSTALL.md.

`locaility bench` runs the same deterministic suite against both models through the gateway, scores them with a strict verifier, and promotes a challenger only when its pass rate is strictly higher, or its pass rate is equal with at least 10 percent higher throughput. With `--promote`, a winning challenger takes over the role. A newer model that only claims to beat an installed one for an existing role is not swapped in: note it for a scheduled or manual model review, which benchmarks one challenger at a time and keeps it only if it wins. Never remove a model without that review.

## CI failure handling

- When a CI response or webhook reports a failure, do not delete, archive, or clean up the conversation, and do not remove the failure record, logs, or artifacts.
- Use the CI failure response and logs to diagnose, fix, and verify the root cause.
- Keep the failure conversation and failure state intact until a subsequent passing CI run confirms the failure is resolved.
- Waiting on CI follows the no-polling rule: prefer webhooks or event triggers (push/workflow events, `gh run watch` or equivalent streaming waits); poll only when no event mechanism exists, and then at a sparse interval.

## Hard enforcement via native Rust lifecycle hooks

Rules alone are advisory; agent lifecycle hooks turn them into enforcement. LocAIlity ships a native Rust hook handler (`locaility hook <event>`) and platform adapter installer (`locaility hooks install | check | remove`) directly inside the standalone `locaility-gateway` binary, with zero Python or external runtime dependencies and sub-millisecond evaluation.

### Events, formats, enforcement levels, and escape hatches

Every `locaility hook [<event>] [--format default|antigravity|claude|cursor|gemini]` invocation reads an optional JSON payload on stdin (empty or TTY input defaults to `{}`) and writes strictly one JSON object to stdout (all diagnostics go to stderr), exiting `0`.

- `locaility hook session-start`: runs the daily `locaility update-check` (at most once per day, never downloads models or updates automatically) and injects one-time session context on Antigravity (avoiding repetitive `PreInvocation` `injectSteps` trajectory bloat).
- `locaility hook subagent-start`: marks the subagent session (`session_id` + `agent_id`) in `hook-state.json` so parent `locaility_pick` state never leaks across sessions, and injects `[LocAIlity Subagent Mandate]` as `additionalContext` on Claude Code and Cursor.
- `locaility hook pre-invocation`: deterministically classifies the prompt tier (`small`, `medium`, or `large`) and selects the best local model using `selector::select_model` against live `/admin/slots` (falling back to config slots offline) with zero cloud tokens.
- `locaility hook pre-tool-use`: enforces two categories of rules under `hooks.enforcement` (`"enforce"` default, `"warn"`, or `"off"`, also configurable via `locaility configure --set hook_enforcement=warn` or `LOCAILITY_HOOK_ENFORCEMENT=off|warn|enforce`):
  - **Hard safety and repo invariants** (active in `enforce` and `warn` even offline):
    - `direct_model_server`: blocks starting `llama-server`, `vllm serve`, `sglang.launch_server`, or `mlx_lm.server` directly instead of `llm-use` or the gateway.
    - `ci_polling_loop`: blocks shell `sleep`/`watch` polling loops against `gh run`, `gh pr checks`, or CI checks.
    - `update_help`: blocks `locaility update --help` and redirects to `locaility update-check`.
    - `protected_path` and `zero_python`: blocks mutations to protected paths and blocks `*.py` or Python shebang writes inside zero-Python repositories.
    - `unverified_code_before_pr`: blocks `git push`, `gh pr create`, and GitHub MCP PR/push tools (`create_pull_request`, `push_files`) when code-affecting files changed without a matching passing verification receipt in `<state-dir>/verify-receipts.json` for the current code-tree fingerprint (with a fast path for pure docs-only branches).
    - `unverified_major_change`: emits a non-blocking reminder on `git commit` or after `3+` code files / `100+` lines are edited without an incremental local compile and test run via `llm-use run`.
    - `unapproved_download` / `user_approval_required`: requires explicit user approval on `llm-find get ... --download`, `locaility_find_get(download=true)`, and mutating MCP admin calls with `apply=true` (while optional `hooks.auto_approve: true` auto-allows safe non-mutating `locaility_*` / `llm-use` / `llm-ask` calls).
  - **Local delegation gates** (enforced in `enforce` mode when the local gateway is online; emit non-blocking warnings in `warn` mode):
    - `unwrapped_heavy_cmd`: blocks raw verbose build/test/lint/preflight commands (`cargo test`, `cargo clippy`, `npm test`, `node --test`, `pytest`, `cargo xtask preflight`, `cargo xtask playwright`, etc.) and instructs the model to run `llm-use run --errors-only -- <cmd>` (or `locaility_run`).
    - `unconsulted_delegatable_edit`: blocks direct cloud writes to standalone test files or brand-new standalone code modules when the session has not yet consulted `locaility_pick` / `locaility_plan` / `llm-use pick` (routing consultations are isolated per session ID and never leak to spawned subagents).
    - `large_direct_edit`: blocks direct code edits whose single-call or cumulative session line count exceeds `hooks.max_direct_edit_lines` (default `25`) before a local pass (`llm-ask`, `locaility_ask`, local coding harness) or `llm-ask skip`.
    - `incapable_subagent`, `unconsulted_subagent_spawn`, and `unmandated_workflow_subagent` (controlled by `preferences.subagent_policy`: `deny-incapable` default, `rewrite`, `strict-ask`, or `off`, plus `LOCAILITY_SUBAGENT_POLICY`, `hooks.allowlist_subagents` extending `browser`, `image-generator`, `code-reviewer`, `autofix`, `flutter_a11y_agent`, and per-subagent `hooks.subagent_overrides` / `preferences.subagent_overrides` maps keyed by lowercase subagent name or `*` supporting `"allow"` | `"rewrite"` | `"strict-ask"` | `"deny-incapable"` | `"off"` or `{ "policy", "allow", "model", "node", "slot", "tier", "max_tokens" }`): denies (or auto-upgrades under `rewrite`) subagents without LocAIlity MCP/shell access (`research`, `Explore`, `Plan`, tool-stripped `define_subagent`), requires parent `locaility_pick` / `locaility_plan` before spawning non-UI subagents (`invoke_subagent`, `Task`, `Agent`, `swarm` `add`, `run_workflow` `agent()`), auto-injects `[LocAIlity Subagent Mandate]` (with round-robin multi-node or override-pinned `model`/`node`/`slot`/`tier`/`max_tokens` targets) into subagent prompts/briefs, and requires `run_workflow` `agent()` scripts to include `[LocAIlity Subagent Mandate]`.
  - **Mandatory fail-safe escape hatches (zero deadlocks):**
    - Fails open automatically (with one concise stderr notice per session) whenever the local `locaility` gateway is stopped or unreachable.
    - Unlocks delegation gates automatically when `locaility_pick` / `locaility_plan` returns `cloud_bypass: true`, when local retries reach `rules.max_rounds` (default `5`), on allowlisted architecture/contract/config/migration paths (`docs/interface-contract.json`, `Cargo.toml`, `AGENTS.md`, `.agents/**`, etc.), or when `LOCAILITY_BYPASS_HOOKS=1` is set.
- `locaility hook post-tool-use`: updates per-session state (`pick_consulted`, `local_pass_ran`, `local_run_ran`, `cloud_bypass`, `local_exec_attempts`, `active_model`) in `<state-dir>/hook-state.json` (unwrapping `call_mcp_tool`, `mcp_locaility_*`, and `mcp__locaility__*`).
- `locaility hook subagent-stop` and `locaility hook stop`: blocks a spawned subagent at most once (`subagent_unused_locaility`) if it attempts to finish without running LocAIlity (`locaility_ask`, `llm-ask`, local harness, `llm-use run`) or logging a valid `llm-ask skip` / `cloud_bypass`; also probes `/admin/slots` and `/admin/queue` on `stop` to remind the agent to run `llm-use down` when idle loaded models remain with an empty queue. Fails open when the gateway is stopped.

### Installing hook adapters

```sh
locaility hooks install --platform antigravity [--project DIR]  # .agents/hooks.json or ~/.gemini/config/hooks.json
locaility hooks install --platform claude [--project DIR]       # .claude/settings.json + .claude/agents/locaility-{worker,researcher}.md
locaility hooks install --platform cursor [--project DIR]       # .cursor/hooks.json + .cursor/agents/locaility-{worker,researcher}.md
locaility hooks install --platform gemini [--project DIR]       # .gemini/settings.json or ~/.gemini/settings.json
locaility hooks install --platform opencode [--project DIR]     # ~/.config/opencode/agents/locaility-{worker,researcher}.md (100% local subagents)
locaility hooks install --platform generic --out hooks.json
locaility hooks install --platform git [--project DIR]          # <git-common-dir>/hooks/pre-push receipt + auto-verify gate
locaility hooks check [--project DIR] [--all] [--json]          # verify adapters, subagent profiles, retired tool names, and MCP visibility
locaility hooks remove --platform claude [--project DIR]        # remove only LocAIlity-managed hook entries and subagent profiles
```

Installing `--platform git` writes an executable POSIX `/bin/sh` `pre-push` hook (`<git-common-dir>/hooks/pre-push`, backing up any existing user hook to `<state-dir>/backups/hooks/`) that checks `<state-dir>/verify-receipts.json` in `< 10ms` when a passing receipt already matches the current code tree, fast-paths pure docs-only branches, and automatically executes the repository's verification suite via `llm-use run --errors-only -- <cmd>` when missing or stale.

All adapters back up existing config files before writing, merge idempotently while preserving unrelated user hooks, and support `--dry-run`. After changing hooks or MCP configs, verify **Antigravity Workspace Trust** and reload the active window or session so changes take effect.

## Rule-file hygiene audit and worker-harness roles

Long-lived agent instruction files can accumulate stale backups, duplicate local-first sections, or grow past platform truncation budgets. Run the read-only hygiene auditor at any time:

```sh
locaility rules audit [--json] [--all] [--platform ID] [--project DIR] [--max-lines N] [--max-bytes N] [--prune-backups [--dry-run]]
```

By default, `locaility rules audit` is read-only and reports:

- `oversized` / `near_truncation`: rule files approaching or exceeding line/byte limits (including per-platform `truncation_bytes` from `rules/platforms.json`).
- `duplicate_local_first`: manual or older local-first sections outside the `<!-- BEGIN locaility rules -->` managed block.
- `backup_clutter`: stale `*.locaility-bak-*`, `.bak-*`, or `*.bak` files next to rule targets (flagged as warnings when the parent directory is auto-loaded by the agent harness).

New rule backups from `locaility install`, `locaility update`, and `locaility rules install` / `remove` are stored under `<state_dir>/backups/rules/` (pruned automatically to keep the 5 newest backups per target) so active platform rule directories stay clean. To remove legacy inline `*.locaility-bak-*` backups left by earlier versions, preview with `locaility rules audit --prune-backups --dry-run` and apply with `locaility rules audit --prune-backups` (only regular, non-symlink `*.locaility-bak-*` files are deleted; arbitrary user `*.bak` files are left untouched).

`locaility doctor` runs the same hygiene check automatically whenever `config.json` exists.

### Worker-harness role profiles

Harnesses invoked as local workers (for example `opencode`, `aider`, `goose`, or `codex` pointed at the local gateway) should not receive orchestrator-only delegation rules telling them to call `llm-ask` or manage cloud send-backs. Assign per-platform roles via CLI flags or `config.json`:

```sh
locaility rules install --worker-platform opencode --exclude-platform aider
locaility install --worker-platform opencode --exclude-platform aider
```

Or persist them under `rules` in `config.json`:

```json
{
  "rules": {
    "platform_roles": {
      "opencode": "worker",
      "aider": "skip"
    },
    "worker_mode": "minimal"
  }
}
```

- `orchestrator` (default): writes the full rendered `rules/local-first.md` block.
- `worker`: writes the compact worker-only rules block (`worker_mode: "minimal"`, default) or skips the platform entirely (`worker_mode: "skip"`).
- `skip` (or `exclude`): skips rule installation and drift checks for that platform.

`rules.worker_platforms` and `rules.exclude_platforms` string arrays are also accepted alongside `rules.platform_roles`, and `locaility update` preserves saved role profiles.

Enforcement is backed by observability: gateway telemetry plus `llm-ask usage` and the `/dashboard` ROI audits show whether the hooks are working. If the local vs non-local ratio is not moving, the rules or the hooks need adjusting, not more prompts.