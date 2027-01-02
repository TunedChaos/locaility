# Supported Agent Platform Rule-Installer Matrix

This table lists every agent platform registered in `rules/platforms.json` along with its global rule file path, project-level path, format, detection paths, catalog `harness_id` mapping, hygiene metadata, and automated verification status.

All 33 platforms are verified automatically on every CI run by [`crates/locaility-cli/tests/platform_installer.rs`](../crates/locaility-cli/tests/platform_installer.rs), which reads `rules/platforms.json` directly and checks all six guarantees for every platform in an isolated temporary home/project directory:

1. `--dry-run` creates no files, modifies nothing, and creates no backups.
2. Fresh install creates the exact target path with `BEGIN` / `END` markers (plus `.mdc` front matter for Cursor and the `~/.aider.conf.yml` hint for Aider).
3. Double-install is idempotent (`unchanged`, byte-for-byte identical, no extra backup).
4. `locaility rules check --json` reports `"ok": true`.
5. Modifying a pre-existing file writes a `.locaility-bak-<stamp>` backup containing the exact original bytes before modifying the target, preserving existing user content above and below the managed block.
6. `locaility rules remove` removes only the managed block, preserving all user content (or cleanly deleting managed-only files, including `.mdc` front matter).

## Platform Matrix

| ID | Platform | Global Rule File Location | Project Target | Format | Detection Paths | Harness ID | Auto-Load Dir | Worker-Capable | Truncation Budget | Automated Test |
|---|---|---|---|---|---|---|---|---|---|---|
| `agents-md` | AGENTS.md standard (generic) | `~/.config/locaility/AGENTS.md` | `<project>/AGENTS.md` | `md` | always detected | - | no | no | - | Pass |
| `grok` | Grok Build | `~/.grok/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.grok` | - | no | no | - | Pass |
| `codex` | Codex CLI | `~/.codex/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.codex` | `codex` | no | yes | 32,768 B | Pass |
| `claude` | Claude Code | `~/.claude/CLAUDE.md` | `<project>/CLAUDE.md` | `md` | `~/.claude` | `claude-code` | no | yes | 40,000 B | Pass |
| `antigravity` | Antigravity (IDE, App & CLI) | `~/.gemini/config/rules/local-first.md` | `<project>/.agents/rules/local-first.md` | `agy-md` | `~/.gemini/config`, `~/.gemini/antigravity` | - | yes | no | 24,000 B (20k tok shared) | Pass |
| `gemini` | Gemini CLI | `~/.gemini/GEMINI.md` | `<project>/GEMINI.md` | `md` | `~/.gemini` | - | no | no | 40,000 B | Pass |
| `qwen` | Qwen Code | `~/.qwen/QWEN.md` | `<project>/AGENTS.md` | `md` | `~/.qwen` | `qwen-code` | no | no | - | Pass |
| `opencode` | opencode | `~/.config/opencode/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.config/opencode` | `opencode` | no | yes | - | Pass |
| `kilo` | Kilo Code | `~/.config/kilo/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.config/kilo`, `~/.kilocode` | `kilocode` | no | yes | - | Pass |
| `zed` | Zed | `~/.config/zed/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.config/zed` | - | no | no | - | Pass |
| `goose` | Goose | `~/.config/goose/.goosehints` | `<project>/AGENTS.md` | `md` | `~/.config/goose` | `goose` | no | yes | - | Pass |
| `copilot` | GitHub Copilot CLI | `~/.copilot/copilot-instructions.md` | `<project>/.github/copilot-instructions.md` | `md` | `~/.copilot` | - | no | no | - | Pass |
| `windsurf` | Windsurf | `~/.codeium/windsurf/memories/global_rules.md` | `<project>/AGENTS.md` | `md` | `~/.codeium/windsurf` | - | no | no | 12,000 B | Pass |
| `cline` | Cline | `~/Documents/Cline/Rules/local-first.md` | `<project>/AGENTS.md` | `md` | `~/Documents/Cline`, `~/.clinerules` | `cline` | yes | yes | - | Pass |
| `roo` | Roo Code (archived upstream; prefer `kilo`) | `~/.roo/rules/local-first.md` | `<project>/AGENTS.md` | `md` | `~/.roo` | - | yes | yes | - | Pass |
| `continue` | Continue | `~/.continue/rules/local-first.md` | `<project>/AGENTS.md` | `md` | `~/.continue` | `continue` | yes | no | - | Pass |
| `kiro` | Kiro | `~/.kiro/steering/local-first.md` | `<project>/AGENTS.md` | `md` | `~/.kiro` | - | yes | no | - | Pass |
| `junie` | Junie | `~/.junie/guidelines.md` | `<project>/AGENTS.md` | `md` | `~/.junie` | - | no | no | - | Pass |
| `factory` | Factory Droid | `~/.factory/rules/local-first.md` | `<project>/AGENTS.md` | `md` | `~/.factory` | - | yes | no | - | Pass |
| `trae` | Trae | `~/.config/Trae/User/user_rules.md` | `<project>/AGENTS.md` | `md` | `~/.config/Trae` | - | no | no | - | Pass |
| `deepagents` | Deep Agents | `~/.deepagents/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.deepagents` | `deepagents` | no | no | - | Pass |
| `crush` | Crush | `~/.config/crush/CRUSH.md` | `<project>/AGENTS.md` | `md` | `~/.config/crush` | `crush` | no | yes | - | Pass |
| `aider` | Aider | `~/.config/locaility/local-first.md` | `<project>/AGENTS.md` | `md` | `~/.aider.conf.yml` | `aider` | no | yes | - | Pass |
| `cecli` | cecli | `~/.cecli/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.cecli.conf.yml`, `~/.cecli` | `cecli` | no | yes | - | Pass |
| `kimi-code` | Kimi Code | `~/.kimi-code/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.kimi-code` | `kimi-code` | no | yes | - | Pass |
| `mistral-vibe` | Mistral Vibe | `~/.vibe/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.vibe` | `mistral-vibe` | no | yes | - | Pass |
| `hermes` | Hermes Agent | `~/.hermes/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.hermes` | `hermes` | no | yes | - | Pass |
| `oh-my-pi` | Oh My Pi | `~/.omp/agent/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.omp` | `oh-my-pi` | no | yes | - | Pass |
| `pi` | Pi Agent | `~/.pi/agent/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.pi` | `pi` | no | yes | - | Pass |
| `codewhale` | Codewhale | `~/.config/codewhale/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.config/codewhale`, `~/.codewhale` | `codewhale` | no | yes | - | Pass |
| `letta-code` | Letta Code | `~/.letta/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.letta` | `letta-code` | no | yes | - | Pass |
| `gptme` | gptme | `~/.config/gptme/AGENTS.md` | `<project>/AGENTS.md` | `md` | `~/.config/gptme` | `gptme` | no | yes | - | Pass |
| `cursor` | Cursor | none (app settings; project-only) | `<project>/.cursor/rules/local-first.mdc` | `mdc` | `~/.cursor` | - | yes | no | 16,000 B | Pass (`--project`) |

## Notes & Issues Found and Fixed During Verification

1. **CRLF line-ending cleanup on uninstall (`crates/locaility-domain/src/rules/rules.rs`):** `remove_block` originally trimmed only LF (`\n\n`) separators before `BEGIN`, leaving an extra blank line on CRLF (`\r\n\r\n`) files. Fixed to strip `\r\n` cleanly when the separator uses CRLF.
2. **Backup clutter detection for installer backups (`crates/locaility-domain/src/rules/rules_audit.rs`):** `kit::backup_file` creates `<target>.locaility-bak-<stamp>` files, while `scan_backup_files` originally matched only `.bak*` / `~` / `.orig`. Fixed to also flag `.locaility-bak-*` files in `locaility rules audit` (especially inside `auto_load_dir` platforms such as Cline, Roo Code, Continue, Kiro, Factory Droid, and Cursor).
3. **Role-profile preservation across updates (`crates/locaility-cli/src/cli/cli_install.rs`):** `locaility update` previously rebuilt the `rules` JSON object from scratch. Fixed to preserve existing `platform_roles`, `worker_mode`, `worker_platforms`, and `exclude_platforms` keys across updates.

## Running the Suite Locally

```sh
cargo test --package locaility-gateway --locked --test platform_installer
```
