# INSTALL.md (for any agent)

This guide is for any agent, coding or not.

- If you can run shell commands, follow the steps directly.
- If you cannot run commands, walk the user through the same steps and questions: ask the user to run each command, have them paste or describe the output, and continue from there.
- Either way, never skip a step marked ASK.

## 0. Install or update

If the repository is a git clone on a clean default branch, refresh it first so `VERSION` and `rules/local-first.md` reflect the latest release:

```sh
git fetch origin
git pull --ff-only        # only if clean and tracking the default branch
bin/locaility --version   # prints: locaility <repository version> (installed: <installed version>)
cat VERSION               # the repository version
```

- If it says `installed: not installed`, do a fresh install with the steps below.
- If the installed version is older than the repository version, update: run `bin/locaility update`. The update backs up the config and every rule file it changes, keeps the saved layout and iteration level unless the user asks to change them, and updates all detected rule files. Skip the layout and iteration level questions unless the user wants to change them.
- After a fresh install or an update, close any setup gaps: run `locaility setup --json` (if `locaility` is not on PATH yet, run the built binary instead: `gateway/target/release/locaility-gateway setup --json`). It reports every feature that is not `configured` yet: the idle auto-unload timeout, the request secret guard, the cloud-to-local send-back cap, the background service, the agent harness, and harness migration. For each `unconfigured` item, tell the user what it does, ASK whether to configure it, and if they agree run the item's `command` (for the idle timeout, ask for the number of seconds, set `gateway.idle_timeout_s` in the config, and record it with `locaility setup --mark idle_timeout=configured`). Record every decline with `locaility setup --mark ID=skipped` so it stops being reported.
- If the versions are the same, check whether any rule files are missing or stale before saying it is current:

```sh
bin/locaility rules check
```

  - If `rules check` exits non-zero, tell the user which rule files need updating, ASK before modifying any existing file, and run `bin/locaility rules install` (or `--platform ID` / `--project DIR`).
  - Also check `bin/locaility rules list` to confirm **your own agent platform** is covered. If your platform uses app settings instead of a global file (such as Cursor), write a project rule with `bin/locaility rules install --project DIR --platform ID` or give the user `rules/local-first.md` to paste into settings.
  - Whenever rules are installed or updated, read and apply the updated `rules/local-first.md` immediately in this session instead of waiting for the next session reload.
  - Otherwise, tell the user LocAIlity and its rule files are already current and only re-run steps the user asks for.

Daily check: the rules ask every agent to run `bin/locaility update-check` before the first prompt of each day. It compares the versions, records the date in the state directory, and skips itself if it already ran that day. It never downloads models. If it reports an update, tell the user and ask before updating.

Follow these steps in order. Run every command from the repository root. Ask the user before any step marked ASK. Never download a model without asking. Never paste secrets into any model.

## 1. Install or build the standalone binary

LocAIlity is a single standalone Rust multi-call binary (`locaility-gateway`, linked as `locaility`, `locaility-node`, `locaility-mcp`, `llm-use`, `llm-ask`, and `llm-find`). Python is not required.

Choose one of two paths:

- **Prebuilt signed release binary (recommended, zero toolchain required):**
  - Linux / macOS: `./scripts/install.sh` (verifies `SHA256SUMS` before installing; fail-closed).
  - Windows PowerShell: `.\scripts\install.ps1`.
  - Verify SLSA provenance with `gh attestation verify <archive> --repo flyingmongoose/locaility`.
- **Build from source:** pass `--from-source` to `scripts/install.sh` (`-FromSource` on Windows) or run `cargo build --release --locked --manifest-path gateway/Cargo.toml` (requires Rust 1.89+).

## 2. Detect hardware

```sh
bin/locaility detect
```

Note the profile it picks: llamacpp-single, multi-gpu, mlx-apple, or cpu. On machines with 2+ GPUs, `multi-gpu` supports power-of-2, odd (such as 3x H100), and heterogeneous GPU layouts; for networked multi-machine pooling with `locaility-node`, see `profiles/distributed.md` and `docs/distributed.md`. If the user disagrees, pass `--profile NAME` in later steps.

## 3. Show the layouts and let the user choose (ASK)

```sh
bin/locaility plan
```

Show the options to the user in a short list: number of model slots, memory per slot, and the example largest model and quantization for each. Ask which layout they want. If they have no preference, use the one marked recommended.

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

## 5. Ask whether to install the prebuilt binary or build from source (ASK)

The standalone Rust multi-call binary (`locaility-gateway`, linked as `locaility`, `locaility-node`, `locaility-mcp`, `llm-use`, `llm-ask`, and `llm-find`) is the only gateway implementation (the legacy Python backup was removed in `0.7.2`, last shipped in `v0.7.0`). Ask the user which install method they prefer:

1. Prebuilt signed release binary (recommended): installed via `scripts/install.sh` (or `scripts/install.ps1` on Windows) with fail-closed `SHA256SUMS` verification and SLSA build provenance, then `locaility install` configures slots and rules without needing `cargo`.
2. Build from source (`--from-source`): `locaility install --from-source` runs `cargo build --release --locked` under `nice` inside `gateway/` (checks `cargo` and `rustc` against `rust-version` in `gateway/Cargo.toml`). If no Rust toolchain is present, ask before installing Rust via rustup.

Passing `--gateway python` is retired and exits with an error pointing to `v0.7.0`.

## 6. Preview the install

```sh
bin/locaility install --layout ID --iteration-level LEVEL --dry-run
```

Use the level chosen in step 4 (LEVEL is 1, 2, 3 or the level name; add `--max-rounds N` or `--max-send-backs N` if relevant). Tell the user which rule files will be created or updated (each existing file is backed up first, and only the marked block changes), which launchers (`locaility`, `llm-use`, `llm-ask`, `llm-find`, `locaility-gateway`, `locaility-node`, `locaility-mcp`) will be linked into `~/.local/bin`, and what the "== Gateway" step will do (install the standalone Rust binary or build it from source with `--from-source`). Use `--platform ID` (repeatable) to limit the rule files, `--no-rules` or `--no-link` to skip parts.

On Windows, the multi-call links (`llm-use`, `llm-ask`, `llm-find`, `locaility-mcp`) use a fallback chain: a symlink (needs Developer Mode or admin rights), an NTFS hardlink (same volume), or a `.cmd` shim next to the gateway binary (works across volumes).

## 7. Install (ASK if any existing rule file will be updated)

```sh
bin/locaility install --layout ID --iteration-level LEVEL --yes
```

Add `--max-rounds N` when the user chose a cap other than 5 for the iterate level, and `--max-send-backs N` when the user chose a send-back cap other than the default 3 (0 disables send-backs), plus `--from-source` if the user wants to compile from source. The choice is saved in the config and reused by later `locaility rules install` and `locaility rules check` runs. Read and apply the updated rules right away in the current session.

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

`locaility-gateway mcp` is an on-demand stdio MCP server spawned by the client (never start it as a detached background daemon; only the HTTP gateway stays running in the background while needed). It exposes 12 tools: `locaility_status`, `locaility_list`, `locaility_pick`, `locaility_run`, `locaility_ask`, `locaility_unload`, `locaility_skip`, `locaility_usage`, `locaility_log_errors`, `locaility_wait`, `locaility_need`, and `locaility_find_get`. MCP is provided by the Rust binary only:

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

Open `profiles/<profile>.md` and follow "Install the runtime". Prefer the user's package manager or an official release. ASK before installing system packages.

## 9. Add models (ASK before every download)

1. For each slot role, find candidates that fit: `llm-find need ROLE --explain` (for example `llm-find need code`, `llm-find need writing`).
2. Propose one model per slot role to the user. State its download size, the memory estimate, and the free disk space (all shown by `llm-find get REPO --capability CAP`, which is a dry run).
3. After the user agrees, download and register it: `llm-find get REPO --capability CAP --download --agent NAME`. Large downloads wait for quiet hours unless the user says to go now (`--now`); `--schedule` queues them instead.
4. One download at a time. You can also add models by hand under `models` in the config (format in the profile file), optionally setting `"tier": "small" | "medium" | "large"` and `"params_b"` (otherwise inferred automatically). Keeping at least one small fast model (4B-12B) alongside a larger model unlocks fast cold-start triage and multi-slot routing via `llm-use pick <task>` and `llm-ask auto --task <task>`.

## 10. Start and verify

```sh
llm-use up              # starts the backend and the gateway
llm-use status          # slots, loaded models, gateway URL
llm-use top             # live slot, queue, and load view
llm-ask NAME "Reply with the word ready."
llm-use down            # unload models and stop backends when finished
```

Point agent harnesses at the gateway URL that `llm-use status` prints (OpenAI-compatible, `/v1`; Anthropic-style harnesses can point `ANTHROPIC_BASE_URL` at the same URL for `/v1/messages`). Set the header `X-LOCAILITY-Agent` if the harness allows it, so usage is attributed. The gateway also serves a self-contained `/dashboard` page (open it in a browser) showing health, slots, queue, and usage ROI. If anything looks off, run `locaility doctor` for eight deterministic health checks (version sync, runtime binary, GPUs, PATH links, download lock, SQLite WAL, rule drift, gateway health).

## 11. Report to the user

Tell the user: the profile and layout, the iteration level, how the standalone Rust binary was installed (prebuilt release binary or `--from-source`), the rule files written (with backup paths), the models configured, and that the server is down. Remind them: `llm-ask usage --days 7` shows how much work stayed local.

## Undo

```sh
bin/locaility rules remove --all      # removes only the marked block from each rule file
```

The config and usage database live in the state directory (`$XDG_STATE_HOME/locaility` or `~/.local/state/locaility`; on macOS `~/Library/Application Support/locaility`). Delete it to start over.
