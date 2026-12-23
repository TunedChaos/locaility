# Agent Platforms and Rules

One ruleset, many rule files. LocAIlity keeps the source of truth in
[`rules/local-first.md`](https://github.com/flyingmongoose/locaility/blob/main/rules/local-first.md)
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

## Supported platforms (22 plus generic AGENTS.md)

Paths come from [`rules/platforms.json`](https://github.com/flyingmongoose/locaility/blob/main/rules/platforms.json).

| Platform | Default target | Notes |
| --- | --- | --- |
| AGENTS.md standard (generic) | `~/.config/locaility/AGENTS.md` | always available; point any AGENTS.md-aware tool here or copy the block into a project file |
| Grok Build | `~/.grok/AGENTS.md` | detects `~/.grok` |
| Codex CLI | `~/.codex/AGENTS.md` | detects `~/.codex` |
| Claude Code | `~/.claude/CLAUDE.md` | detects `~/.claude` |
| Gemini CLI | `~/.gemini/GEMINI.md` | detects `~/.gemini` |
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
| Aider | `~/.config/locaility/local-first.md` | installer writes the file and prints the `read:` line to add; it never edits `~/.aider.conf.yml` |
| Cursor | none, global rules live in app settings | use a project install, or paste the rules into Settings > Rules |

Cursor is the only entry with a null target and the `mdc` format. Project
targets are `md` -> `AGENTS.md` and `cursor` -> `.cursor/rules/local-first.mdc`.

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
| `locaility rules install` | write or refresh the managed block; accepts `--project DIR`, `--platform ID`, `--all`, plus the three render flags |
| `locaility rules remove` | take the managed block back out of the target files |
| `locaility install` / `locaility update` | full setup path, and both accept `--iteration-level`, `--max-rounds`, `--max-send-backs` |

Cursor project install, the one case with no global file:

```
locaility rules install --project DIR --platform cursor
```

That writes `DIR/.cursor/rules/local-first.mdc`. Always ask before editing a
client rules or MCP configuration file you do not own; otherwise print the
exact snippet and let the user paste it.

## Hard enforcement via lifecycle hooks

Rules alone are advisory. Harnesses with session hooks can wire the same
ruleset in at four points, and `locaility harness` is the command that
sets this up for the active harness:

- `SessionStart`: run the daily `locaility update-check` before the first
  prompt of the day. It is cheap, never downloads models, and runs at most
  once per day. If a newer version exists, ask before updating.
- `PreInvocation`: run `llm-use pick <task> --json` for the incoming prompt
  so the agent sees the right model tier and slot state before starting.
- `PreToolUse`: block calls that violate the rules until a local pass has
  run, namely starting `llama-server` or model servers directly, CI polling
  loops, and large direct edits that should have gone local first.
- `Stop`: remind the agent to run `llm-use down` before reporting back,
  unless another queued task needs a model right away.

Enforcement is backed by observability. Gateway telemetry at `/dashboard`
plus `llm-ask usage --days N` show whether the local versus non-local ratio
is actually moving. If it is not, adjust the rules or the hooks.

## See also

- [`docs/rules-guide.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/rules-guide.md): the full on-demand reference for the send-back loop, routing steps, review packets, task holds, and the stdio MCP server.
- [[CLI and MCP Reference|CLI-and-MCP-Reference]] for every flag and tool name in one place.
- [[Getting Started|Getting-Started]] for first install and detection.
- [[Dashboard, ROI and Energy|Dashboard-ROI-and-Energy]] for proving the ratio moved.
