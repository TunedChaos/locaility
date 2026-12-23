# Getting Started

This page walks from an empty machine to a working local model setup.

## Requirements

- Python 3.9 or newer (standard library only).
- Linux, macOS, or Windows (native).
- A model runtime for your profile: llama.cpp, vLLM, SGLang, or MLX (see [`profiles/`](https://github.com/flyingmongoose/locaility/tree/main/profiles)).
- Rust for the gateway and CLI hot path. `locaility install` builds the unified Rust binary from source with cargo and asks before installing Rust with rustup. A Python backup gateway can be selected instead (`--gateway python`).

## Install with an agent

Copy this into any agent, coding or not:

```text
Install or update LocAIlity by following INSTALL.md in this repository
(https://github.com/flyingmongoose/locaility). Refresh the clone if applicable, compare the
installed version (locaility --version) with the repository version (the VERSION file), and
verify rule files are current (locaility rules check): install if LocAIlity is not installed,
update if the installed version is older, sync any missing or stale rules (including your own
platform) and apply them in this session, or tell me if both version and rules are already
current. The steps work for any agent, coding or not. If you can run shell commands, follow
them directly. If you cannot run commands, walk me through the same steps and questions, ask me
to run each command, and continue from the output I give you. Never skip a step marked ASK.
```

The full agent-led flow, including the `doctor` checks and the `setup --json` output, is in [`INSTALL.md`](https://github.com/flyingmongoose/locaility/blob/main/INSTALL.md).

## Install by hand

```sh
bin/locaility detect                 # hardware detection: VRAM, GPUs, RAM, disk
bin/locaility plan                   # slot layouts that fit, with example model sizes
bin/locaility install --dry-run      # preview every change
bin/locaility install                # pick a layout, write config, link commands, write rules
```

`locaility install` does four things:

1. Runs the capacity planner and writes your chosen `slots` list into the config.
2. Links all command names (`locaility`, `locaility-node`, `locaility-mcp`, `llm-use`, `llm-ask`, `llm-find`, `locaility-gateway`) into your bin directory.
3. Writes `rules/local-first.md` into each detected agent platform's global rule file, rendered for the chosen iteration level.
4. Runs health checks (`locaility doctor`) so you know the install is sound.

## Add a model

Add models to the config (the profile files in [`profiles/`](https://github.com/flyingmongoose/locaility/tree/main/profiles) show example entries), or let the model finder do it:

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