This page walks from an empty machine to a working local model setup.

## Requirements

- Linux, macOS, or Windows (native). No Python or Rust runtime required when using prebuilt signed release binaries.
- A model runtime for your profile: llama.cpp, vLLM, SGLang, or MLX (see [`docs/profiles/`](https://github.com/TunedChaos/locaility/tree/main/docs/profiles)).
- Optional: Rust toolchain (`rustup` / `cargo`) if you prefer building from source via `scripts/install.sh --from-source` or `locaility install --from-source`.
- **Hardware verification status:** `llamacpp-single` (Linux `x86_64` AMD/NVIDIA), `distributed` (`locaility-node` LAN pooling), and `cpu` / `1-hybrid` are verified on real hardware. Prebuilt binaries for Linux, macOS (`arm64`), and Windows are verified in CI. `mlx-apple` ([#7](https://github.com/TunedChaos/locaility/issues/7)) and `multi-gpu` vLLM/SGLang ([#8](https://github.com/TunedChaos/locaility/issues/8)) are **experimental / community-verified**; see [[Hardware Profiles and Resources|Hardware-Profiles-and-Resources]].

## Install with an agent

Copy this into any agent, coding or not:

```text
Install or update LocAIlity by following INSTALL.md in this repository
(https://github.com/TunedChaos/locaility). Refresh the clone if applicable, compare the
installed version (locaility --version) with the repository version (the VERSION file), and
verify rule files are current (locaility rules check): install if LocAIlity is not installed,
update if the installed version is older, sync any missing or stale rules (including your own
platform) and apply them in this session, or tell me if both version and rules are already
current. The steps work for any agent, coding or not. If you can run shell commands, follow
them directly. If you cannot run commands, walk me through the same steps and questions, ask me
to run each command, and continue from the output I give you. Never skip a step marked ASK.
```

The full agent-led flow, including the `doctor` checks and the `setup --json` output, is in [`INSTALL.md`](https://github.com/TunedChaos/locaility/blob/main/INSTALL.md).

## Install by hand

Install the signed prebuilt binary on Linux/macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/TunedChaos/locaility/main/scripts/install.sh | bash
```

Or with Homebrew (macOS Apple Silicon and Linux, using the verified release formula):

```sh
curl -fsSLO https://github.com/TunedChaos/locaility/releases/latest/download/locaility.rb && brew install --formula ./locaility.rb
```

Or on Windows PowerShell:

```powershell
irm https://raw.githubusercontent.com/TunedChaos/locaility/main/scripts/install.ps1 | iex
```

Then configure slots and rules:

```sh
locaility detect                     # hardware detection: VRAM, GPUs, RAM, disk
locaility plan                       # slot layouts that fit, with example model sizes
locaility install --dry-run          # preview every change
locaility install                    # pick a layout, write config, link commands, write rules
```

Running directly from a source checkout before `locaility` is on `PATH`? Build and link first with `./scripts/install.sh --from-source` (or run `cargo build --release --locked` and invoke `./target/release/locaility-gateway kit ...`).

`locaility install` does four things:

1. Runs the capacity planner and writes your chosen `slots` list into the config.
2. Links all command names (`locaility`, `locaility-node`, `locaility-mcp`, `llm-use`, `llm-ask`, `llm-find`, `locaility-gateway`) into your bin directory.
3. Writes `rules/local-first.md` into each detected agent platform's global rule file, rendered for the chosen iteration level.
4. Runs health checks (`locaility doctor`) so you know the install is sound.

## Add a model

Add models to the config (the profile files in [`docs/profiles/`](https://github.com/TunedChaos/locaility/tree/main/docs/profiles) show example entries), or let the model finder do it:

```sh
llm-find need "code assistant"      # rank candidates by memory fit against your slots
llm-find get <repo> --capability code --download
```

See [[Model Finder and Benchmarks|Model-Finder-and-Benchmarks]] for details.

## First use

```sh
llm-use up                          # start the backend (and gateway); prints the URL
llm-ask my-model "Summarize this file" -f notes.md
llm-ask auto --task coding "Refactor this function"
llm-ask usage --days 7              # local versus non-local ratio
llm-use down                        # release holds, unload everything, stop backends
```

Agents point at one local URL. The gateway speaks OpenAI (`/v1/chat/completions`), Anthropic (`/v1/messages`, usable via `ANTHROPIC_BASE_URL`), and OpenAI Responses (`/v1/responses`) APIs. See [[CLI and MCP Reference|CLI-and-MCP-Reference]] for the endpoint list.

## Verify the install

```sh
locaility doctor                    # install health checks
locaility rules check               # rule files current for every platform?
locaility --version                 # installed version
llm-use status                      # runtime, gateway, slots, queue
```

`locaility update-check` compares the installed version with the repository once per day and never downloads models by itself.

## What to read next

- [[Architecture and Hybrid Workflow|Architecture-and-Hybrid-Workflow]]: how the pieces fit together.
- [[Hardware Profiles and Resources|Hardware-Profiles-and-Resources]]: pick the right slot layout.
- [[Agent Platforms and Rules|Agent-Platforms-and-Rules]]: which platforms get rule files.
- [[Troubleshooting and FAQ|Troubleshooting-and-FAQ]]: when something does not work.