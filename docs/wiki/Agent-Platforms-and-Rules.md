One ruleset, many rule files. LocAIlity keeps the source of truth in
[`rules/local-first.md`](https://github.com/TunedChaos/locaility/blob/main/rules/local-first.md)
and renders a copy into the global rules file that each agent platform
actually reads. You never hand-maintain those files.

## Mental model: a managed block, not a rewrite

- The installer owns exactly one region of the target file: the managed
  block delimited by BEGIN/END markers.
- Everything outside the block is left untouched, so you can keep personal
  notes and platform-specific instructions next to the managed rules.
- The target file is backed up before the managed block is written.
- Re-runs are idempotent: the block is replaced in place, never appended,
  so refreshing rules after `locaility update-check` cannot grow the file.
- Detection is optional and per platform: `rules/platforms.json` lists a
  `detect` path for each entry, and `agents-md` is always available.

## Supported platforms (32 plus generic AGENTS.md)

Paths come from [`rules/platforms.json`](https://github.com/TunedChaos/locaility/blob/main/rules/platforms.json) and link directly via `harness_id` to [`rules/harnesses.json`](https://github.com/TunedChaos/locaility/blob/main/rules/harnesses.json) (44 vetted local-capable coding harnesses across 4 tiers; see [`docs/harnesses.md`](https://github.com/TunedChaos/locaility/blob/main/docs/harnesses.md)).

| Platform | Default target | Notes |
| --- | --- | --- |
| AGENTS.md standard (generic) | `~/.config/locaility/AGENTS.md` | always available; point any AGENTS.md-aware tool here or copy the block into a project file |
| Grok Build | `~/.grok/AGENTS.md` | detects `~/.grok` |
| Codex CLI | `~/.codex/AGENTS.md` | detects `~/.codex` |
| Claude Code | `~/.claude/CLAUDE.md` | detects `~/.claude`; project target `CLAUDE.md` |
| Antigravity (IDE, App & CLI) | `~/.gemini/config/rules/local-first.md` | detects `~/.gemini/config` or `~/.gemini/antigravity`; `agy-md` YAML frontmatter (`trigger: always_on` + `description`); project target `.agents/rules/local-first.md` |
| Gemini CLI | `~/.gemini/GEMINI.md` | detects `~/.gemini`; project target `GEMINI.md` |
| Qwen Code | `~/.qwen/QWEN.md` | detects `~/.qwen` |
| opencode | `~/.config/opencode/AGENTS.md` | detects `~/.config/opencode` |
| Kilo Code | `~/.config/kilo/AGENTS.md` | also detects `~/.kilocode` |
| Zed | `~/.config/zed/AGENTS.md` | verify your Zed version loads a global AGENTS.md |
| Goose | `~/.config/goose/.goosehints` | detects `~/.config/goose` |
| GitHub Copilot CLI | `~/.copilot/copilot-instructions.md` | detects `~/.copilot` |
| Windsurf | `~/.codeium/windsurf/memories/global_rules.md` | detects `~/.codeium/windsurf` |
| Cline | `~/Documents/Cline/Rules/local-first.md` | also detects `~/.clinerules` |
| Roo Code | `~/.roo/rules/local-first.md` | detects `~/.roo` |
| Continue | `~/.continue/rules/local-first.md` | detects `~/.continue` |
| Kiro | `~/.kiro/steering/local-first.md` | detects `~/.kiro` |
| Junie | `~/.junie/guidelines.md` | verify the global guidelines path for your version |
| Factory Droid | `~/.factory/rules/local-first.md` | detects `~/.factory` |
| Trae | `~/.config/Trae/User/user_rules.md` | Linux path; verify on macOS and Windows |
| Deep Agents | `~/.deepagents/AGENTS.md` | verify the global path for your version |
| Crush | `~/.config/crush/CRUSH.md` | verify global rules support for your version |
| cecli | `~/.cecli/AGENTS.md` | detects `~/.cecli` or `~/.cecli.conf.yml` |
| Kimi Code CLI | `~/.kimi/AGENTS.md` | detects `~/.kimi` |
| Mistral Vibe | `~/.vibe/AGENTS.md` | detects `~/.vibe` |
| Oh My Pi (`omp`) | `~/.omp/agent/AGENTS.md` | detects `~/.omp` |
| Pi Coding Agent | `~/.pi/agent/AGENTS.md` | detects `~/.pi` |
| Plandex | `~/.plandex/AGENTS.md` | detects `~/.plandex` |
| ForgeCode | `~/forge/AGENTS.md` | detects `~/forge` |
| Nanocoder | `~/.config/nanocoder/AGENTS.md` | detects `~/.config/nanocoder` |
| Code Puppy | `~/.code_puppy/AGENTS.md` | detects `~/.code_puppy` |
| Aider | `~/.config/locaility/local-first.md` | installer writes the file and prints the `read:` line to add; it never edits `~/.aider.conf.yml` |
| Cursor | none, global rules live in app settings | use a project install, or paste the rules into Settings > Rules |

Cursor is the only entry with a null global target and the `mdc` format. Project
targets include `antigravity` -> `.agents/rules/local-first.md` (`agy-md` with
`trigger: always_on`), `cursor` -> `.cursor/rules/local-first.mdc`, `claude` ->
`CLAUDE.md`, `gemini` -> `GEMINI.md`, `copilot` -> `.github/copilot-instructions.md`,
and `md` -> `AGENTS.md`. All 24 platforms (dry-run, backup-first, double-install
idempotency, user-content preservation, and uninstall) are verified automatically
on every CI run; see
[`docs/platform-install-matrix.md`](https://github.com/TunedChaos/locaility/blob/main/docs/platform-install-matrix.md).

## Persistent individual agents, multi-bot gateways, and hybrid orchestrators

Not every AI system maps 1:1 to a local repository folder. `locaility configure`
models two complementary install scopes (rendered into `## Saved preferences`
and editable in `/dashboard/control` with plain-English explanations):

- **`scope_agents` (`all` | `this-agent` | `ask-new`; legacy alias `scope_grokbot` / `this-bot`)**:
  governs platforms that spin up named, persistent, scheduled, or orchestrated
  individual agents or bots with per-agent identity, memory, or workspaces
  alongside an account-level or gateway-level shared layer (such as Grok Bot,
  OpenClaw, Letta, Hermes Agent, Docker Agent `cagent`, Lindy, Dust, AnythingLLM,
  LibreChat, and Open WebUI).
- **`scope_projects` (`global` | `project` | `ask-new`)**: governs workspace
  coding tools working inside project folders and repositories on disk.
- **Hybrid orchestrators (`--platform antigravity`, `factory`, `goose`, `deepagents`, `hybrid`)**:
  systems such as Google Antigravity (with Gemini 4 Orchestrator and scheduled
  automations) and Factory Droids expose both scopes, applying `scope_projects`
  inside repository folders and `scope_agents` when launching standalone,
  scheduled, or orchestrated individual agents, while short-lived helper
  subagents spawned mid-task inherit the active session's scope and must also
  route delegatable work through LocAIlity (`preferences.subagent_policy`).

## Rendered variants per iteration level

The rules file holds one shared body plus three variants marked with HTML
comment blocks (`level:single`, `level:iterate`, `level:local-only`). At
render time the renderer keeps the selected block, drops the other two and
the markers, substitutes `{level}`, `{max_rounds}` and `{max_send_backs}`,
and collapses blank-line runs.

| Flag | Default | Meaning |
| --- | --- | --- |
| `--iteration-level <level>` | `iterate` | which variant block is rendered: `single`, `iterate`, or `local-only` |
| `--max-rounds N` | `5` | local fix rounds per loop, where one round is fix, build, lint, test |
| `--max-send-backs N` | `3` | how many times one prompt may bounce from cloud back to local; `0` disables send-backs |

`local-only` has no cloud send-backs, and `locaility setup` reports that
state instead of asking for the per-prompt cap. The same two knobs are
stored as `rules.max_rounds` and `rules.max_send_backs` in `config.json`.

## Commands

| Command | What it does |
| --- | --- |
| `locaility rules check` | report which platforms were detected and whether the managed block is current |
| `locaility rules audit` | read-only hygiene check for oversized/near-truncation files, duplicate local-first sections, and stale backup clutter (also surfaced in `locaility doctor`) |
| `locaility rules install` | write or refresh the managed block; accepts `--project DIR`, `--platform ID`, `--worker-platform ID`, `--exclude-platform ID`, `--all`, plus the three render flags |
| `locaility rules remove` | take the managed block back out of the target files |
| `locaility install` / `locaility update` | full setup path, preserving saved `rules.platform_roles` and render flags (`--iteration-level`, `--max-rounds`, `--max-send-backs`, `--prune-unused`, `--worker-platform`, `--exclude-platform`); updates surface newly introduced unseen config options (`locaility setup --pending-options` / `--set` / `--ack-options`) |

Worker-harness role profiles (`--worker-platform`, `--exclude-platform`, or `rules.platform_roles` / `rules.worker_mode` in `config.json`) install a compact worker-only rules block (or skip the file) for harnesses invoked as local coding workers so they do not waste context on orchestrator delegation rules.

Cursor project install, the one case with no global file:

```
locaility rules install --project DIR --platform cursor
```

That writes `DIR/.cursor/rules/local-first.mdc`. Always ask before editing a
client rules or MCP configuration file you do not own; otherwise print the
exact snippet and let the user paste it.

## Hard enforcement via native Rust lifecycle hooks and eager MCP visibility

Rules alone are advisory. LocAIlity ships client MCP visibility wiring (`locaility harness mcp check | install | remove` across `antigravity`, `claude`, `cursor`, `gemini`, `codex`, `opencode`, and `copilot`), a deterministic sub-millisecond Rust hook handler (`locaility hook [<event>] --format default|antigravity|claude|cursor|gemini`), and a platform adapter installer (`locaility hooks install | check | remove` for `antigravity`, `claude`, `cursor`, `gemini`, and `generic`) inside the standalone `locaility-gateway` binary:

- **Zero-friction MCP visibility:** configures `"eager": true` for Antigravity (`~/.gemini/config/mcp_config.json`), `"alwaysLoad": true` plus dynamic `_meta["anthropic/alwaysLoad"]: true` negotiation for Claude Code (`.mcp.json` / `~/.claude.json`), and exact schema targets for Cursor, Gemini CLI, Codex TOML (`[mcp_servers.locaility]`), OpenCode (`mcp`), and Copilot (`servers` / `mcpServers`).
- `locaility hook session-start`: run the daily `locaility update-check` and inject one-time session context on Antigravity (avoiding repetitive `PreInvocation` `injectSteps` bloat).
- `locaility hook pre-tool-use`: under `hooks.enforcement` (`enforce` default, `warn`, or `off`), block direct model-server launches, CI polling loops, `locaility update --help`, zero-Python violations, unapproved model downloads, raw verbose build/test/lint commands (redirecting to `llm-use run --errors-only -- <cmd>`), unconsulted delegatable test/module writes, and large direct code edits (>25 lines). Automatically fails open when the local gateway is stopped and honors `cloud_bypass: true`, max local retries, allowlisted contract/config paths, and `LOCAILITY_BYPASS_HOOKS=1`.
- `locaility hook subagent-start` and `locaility hook subagent-stop`: isolate spawned subagent sessions from parent `locaility_pick` state, inject `[LocAIlity Subagent Mandate]` with multi-node or `hooks.subagent_overrides`-pinned placement targets, and block a subagent at most once (`subagent_unused_locaility`) if it attempts to finish without using LocAIlity or logging a valid skip.
- `locaility hook post-tool-use`: track per-session routing consultations, local passes, `cloud_bypass`, retry counts, and active model state in `<state-dir>/hook-state.json`.
- `locaility hook stop`: probe `/admin/slots` and `/admin/queue` and remind the agent to run `llm-use down` when idle loaded models remain with an empty queue.
- After updating hooks or MCP configs, verify Antigravity Workspace Trust and reload the active window or session so updated hooks and eager MCP tools take effect.

- Enforcement is backed by observability. Gateway telemetry at `/dashboard`
  (including the Upcoming queued prompts panel and inline non-retryable cancel)
  plus `llm-ask usage --days N` show whether the local versus non-local ratio
  is actually moving. If it is not, adjust the rules or the hooks.
- When a user cancels a queued prompt (`410 prompt_cancelled_by_user`,
  `X-LOCAILITY-Do-Not-Retry: true`, `llm-ask` exit code `6`, or `task.cancelled`),
  the canonical rules instruct agents never to retry, resubmit, or escalate to cloud.

## See also

- [`docs/rules-guide.md`](https://github.com/TunedChaos/locaility/blob/main/docs/rules-guide.md): the full on-demand reference for the send-back loop, routing steps, review packets, task holds, and the stdio MCP server.
- [[CLI and MCP Reference|CLI-and-MCP-Reference]] for every flag and tool name in one place.
- [[Getting Started|Getting-Started]] for first install and detection.
- [[Dashboard, ROI, and Energy|Dashboard-ROI-and-Energy]] for proving the ratio moved.
