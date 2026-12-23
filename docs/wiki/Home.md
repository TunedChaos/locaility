# LocAIlity Wiki

LocAIlity (pronounced "locality") is a toolkit for running AI models on your own hardware, from a single home GPU to multi-GPU servers, Apple Silicon Macs, and CPU-only machines. It helps any agent you use, coding or not, do the bulk of its work on local models and reach for cloud models only where local models cannot do the job reliably.

The goal: **minimize total cloud model usage without lowering the quality of the final result.**

## What you get

- One canonical rules file (`rules/local-first.md`) that tells every agent platform to work local first.
- An installer that sizes model slots to your hardware and writes those rules into each agent platform's rule file.
- Small CLIs to load, use, and track local models: `llm-use`, `llm-ask`, `llm-find`, `locaility`.
- A local gateway so several agents can share the local models without fighting over memory.

## Wiki guide

| Page | What it covers |
|---|---|
| [[Getting Started|Getting-Started]] | Requirements, install flow, first model, health checks. |
| [[Architecture and Hybrid Workflow|Architecture-and-Hybrid-Workflow]] | How the local-first loop, gateway, and iteration levels fit together. |
| [[Hardware Profiles and Resources|Hardware-Profiles-and-Resources]] | Slot layouts for your hardware, resource reserves, app-aware guard. |
| [[Multi-Node and Distributed|Multi-Node-and-Distributed]] | Pooling GPUs across machines with `locaility-node`. |
| [[CLI and MCP Reference|CLI-and-MCP-Reference]] | Command cheat sheets, 12 MCP tools, gateway endpoints. |
| [[Agent Platforms and Rules|Agent-Platforms-and-Rules]] | The 22 supported platforms plus generic `AGENTS.md` and how rules get installed. |
| [[Dashboard, ROI, and Energy|Dashboard-ROI-and-Energy]] | Live dashboard, usage ROI, energy tracking. |
| [[Model Finder and Benchmarks|Model-Finder-and-Benchmarks]] | Finding and downloading models with `llm-find`, challenger benchmarks. |
| [[Events and Automation|Events-and-Automation]] | Blocking waits, streams, webhooks, completion callbacks. |
| [[Security, Licensing, and Contributing|Security-Licensing-and-Contributing]] | Security model, dual licensing, trademark, contribution rules. |
| [[Troubleshooting and FAQ|Troubleshooting-and-FAQ]] | Common problems, exit codes, where logs live. |

## Quick start

```sh
bin/locaility detect                 # what hardware you have and which profile fits
bin/locaility plan                   # model slot layouts that fit, with example model sizes
bin/locaility install --dry-run      # see every change first
bin/locaility install                # choose a layout, write config, link scripts, write rule files
llm-use up                           # backend plus gateway; agents use the printed URL
llm-ask my-model "Summarize this file" -f notes.md
llm-use down                         # free the GPU when done
```

If you are an agent, follow [`INSTALL.md`](https://github.com/flyingmongoose/locaility/blob/main/INSTALL.md) in the repository instead.

## Where the real docs live

This wiki is a task-oriented handbook. The canonical, always-current specifications live in the repository and are linked from every page here:

- [`docs/gateway-spec.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/gateway-spec.md): HTTP API, config keys, queue and swap rules.
- [`docs/rules-guide.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/rules-guide.md): the full rules reference.
- [`docs/distributed.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/distributed.md): multi-node pooling and transport security.
- [`docs/events.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/events.md): event-driven announcements.
- [`docs/dashboard.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/dashboard.md), [`docs/energy.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/energy.md), [`docs/resources.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/resources.md), [`docs/model-finder.md`](https://github.com/flyingmongoose/locaility/blob/main/docs/model-finder.md).

## License

Code is AGPL-3.0-or-later. Rules and docs (including this wiki) are Apache-2.0. See [`NOTICE`](https://github.com/flyingmongoose/locaility/blob/main/NOTICE).