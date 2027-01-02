<p align="center">
  <img src="docs/images/logo.png" alt="LocAIlity" width="128" />
</p>

<h1 align="center">LocAIlity</h1>

<p align="center">
  <strong>Local-first AI gateway, multi-node LAN GPU router, and rules engine for 22+ coding agents.</strong><br />
  Built by <a href="https://tunedchaos.com">Tuned Chaos</a> · <a href="https://tunedchaos.com/software/locaility/">Product Page</a> · <a href="https://tunedchaos.dev/locaility-pareto-profiles-4tier/">Dev Blog</a> · <a href="https://tunedchaos.dev/locaility-1-0-rc/">1.0 RC Notes</a>
</p>

[![Release](https://img.shields.io/github/v/release/TunedChaos/locaility?include_prereleases&sort=semver&label=release)](https://github.com/TunedChaos/locaility/releases)
[![CI (main)](https://github.com/TunedChaos/locaility/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/TunedChaos/locaility/actions/workflows/ci.yml?query=branch%3Amain)
[![Release workflow](https://github.com/TunedChaos/locaility/actions/workflows/release.yml/badge.svg)](https://github.com/TunedChaos/locaility/actions/workflows/release.yml)
[![Last Commit](https://img.shields.io/github/last-commit/TunedChaos/locaility/main)](https://github.com/TunedChaos/locaility/commits/main)
[![Open Issues](https://img.shields.io/github/issues/TunedChaos/locaility)](https://github.com/TunedChaos/locaility/issues)
[![GitHub Stars](https://img.shields.io/github/stars/TunedChaos/locaility?style=flat)](https://github.com/TunedChaos/locaility/stargazers)

[![Rust 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange?logo=rust)](Cargo.toml)
[![Platforms: Linux | macOS | Windows](https://img.shields.io/badge/platforms-Linux%20%7C%20macOS%20%7C%20Windows-lightgrey)](INSTALL.md)
[![Code License: AGPL-3.0-or-later](https://img.shields.io/badge/code%20license-AGPL--3.0--or--later-blue)](LICENSE)
[![Rules & Docs License: Apache-2.0](https://img.shields.io/badge/rules%20%26%20docs-Apache--2.0-blue)](LICENSE-APACHE)

LocAIlity is pronounced like "locality".
A toolkit for people who run AI models on their own hardware, from a single home GPU to multi-GPU servers, Apple Silicon Macs, and CPU-only machines. It helps any agent you use, coding or not, do the bulk of its work on local models and reach for cloud models only where local models cannot do the job reliably.

The goal: minimize total cloud model usage without lowering the quality of the final result.

## Why

Local hardware can handle most of the work in a typical agent session: drafting, summarizing, refactoring, triage, and routine questions. Cloud models are still worth it for the hard parts, but every call adds cost, latency, and data leaving your machine. This kit gives you:

- one canonical rules file (`rules/local-first.md`) plus optional native Rust lifecycle hooks that steer 22+ agent platforms to work local first,
- an installer that detects hardware, sizes model slots to your VRAM/RAM reserves, and syncs those rules cleanly across platforms,
- one standalone zero-Python Rust binary (`locaility-gateway`) powering 7 CLI/node/MCP entry points and 24 MCP tools,
- a coordinated local gateway with crash-durable queues, secret guarding, adaptive load balancing, LAN GPU pooling, and transparent usage ROI tracking.

## Dashboard & Architecture

Built-in self-contained 7-view SvelteKit + Tailwind v4 + DaisyUI v5 `/dashboard` embedded directly in the single Rust binary (zero external assets, zero CDN, zero runtime Node.js requirement) covering **Overview** (`/dashboard`), **Live & Queue** (`/dashboard/live`), **Nodes & Slots** (`/dashboard/nodes`, with descriptive `local-*` / `worker-*` priority ordering and one-click copyable worker & slot UUIDs), **Models & Profiles** (`/dashboard/models`), **Energy & UPS** (`/dashboard/energy`, including USB HID UPS telemetry and `$/kWh` electricity-adjusted net ROI), the **Web Control Panel** (`/dashboard/control`, with multi-node **Target Device** switching across `local` and HMAC-signed remote `locaility-node` workers, per-device draft buckets, dry-run JSON diffs, live WebSocket execution-phase locks, `409` conflict guards, `Stage for Idle` auto-apply, and 1-click `config.json` backup rollback), and the built-in **API Reference** (`/dashboard/api`, `/docs`, `GET /openapi.json`, and unified `GET /llms.txt` / `/LLM.txt`; see [docs/dashboard.md](docs/dashboard.md) and [docs/bench-speed.md](docs/bench-speed.md)). `dashboard/scripts/capture-readme-screenshots.mjs` uses real measured results (`--bench-results PATH` or `--state-dir PATH`) when available, and falls back to synthetic RFC 5737 fixtures with a visible **"Sample data"** label inside the image (`--sample`):

![LocAIlity Dashboard Overview: Health, Usage ROI, and Live Streaming](docs/images/dashboard-overview.png)

![LocAIlity Multi-Node Control Plane: Slots, Adaptive Queue, and Worker Cards](docs/images/dashboard-multinode.png)

```mermaid
flowchart LR
    Agent["AI Agents (22+ Platforms / MCP / CLI)"] --> GW["locaility-gateway (Single Rust Binary)"]
    GW --> Guard["Secret Guard + Bandit Router (Optimization Profiles + Hybrid Task Anchor + Idle Radar) + QueueStore"]
    Guard --> Native["Tier 1 GPU & Tier 3 CPU Slots (llama.cpp, ik_llamacpp, bitnet, vLLM, SGLang, MLX)"]
    Guard --> Hybrid["Tier 2 Hybrid VRAM+RAM Slots (MoE CPU Expert Offload / KTransformers)"]
    Guard --> Mmap["Tier 4 NVMe Streaming Slots (storage_pools + llama.cpp mmap / AirLLM + Thrash Guard)"]
    Guard --> Ext["External URL & LAN Workers (Ollama, LM Studio, locaility-node HTTPS/HMAC)"]
```

## What's inside

| Path | What it does |
|---|---|
| `rules/local-first.md` | The canonical rules. |
| `rules/platforms.json` | Where 32 agent platforms (plus a generic AGENTS.md) keep their global rules, linked to `rules/harnesses.json` rubric metadata. |
| `rules/harnesses.json` | Catalog of 44 vetted local-capable coding CLIs across 4 tiers (`recommended`, `verified`, `community`, `utility`), multi-axis rubrics, prerequisite runtimes, 16-format wiring strategies, and the 15-entry `graveyard` guard (see [docs/harnesses.md](docs/harnesses.md)). |
| `rules/facets.json` | Declarative universal computing ontology of 294 canonical capability facets across 18 macro-domains (3D/DCC Blender, Maya, 3ds Max, Houdini, Cinema 4D, ZBrush, Substance, OpenUSD, shaders/renderers, CAD/BIM/CAE/EDA, game engines, VFX, audio DSP, GIS, quantum, bio/chem, binary RE, data/OOXML office, and every major programming language), extensible via `~/.config/locaility/facets.d/*.json`. |
| `rules/mcp_bridges.json` | Vetted Companion MCP & CLI Tool-Bridge catalog (14 bridges across Blender, Maya, 3ds Max, Houdini, FreeCAD, OpenSCAD, KiCad, Godot, Unity, Unreal, Ghidra, QGIS, KWin, and Playwright) implementing the 4-mode adaptive execution ladder (`Wired MCP -> Headless Batch CLI + VLM Render Critic -> VLM GUI Computer-Use -> Offline Script Authoring`). |
| `rules/model_profiles.json` | Curated per-model parameter profiles (token ceilings, reasoning effort, task overrides, postures, and cloud reference pricing) for local and cloud models. |
| `locaility` | Rust installer and kit CLI (`locaility-gateway kit`): hardware detection, capacity planner, config, rule files (`rules check`/`audit`), native hooks (`hook`/`hooks`), per-model parameter profiles (`profile`), `update --self`, `completions`, `review-packet` (with `--audit auto|always|off` adaptive author-distinct cross-model diff auditing), `harness` (including `harness verify`), `secret` (OS-keyring-first blind secrets store), `coordinator` (Ed25519 coordinator identity, opt-in `_locaility._tcp.local.` LAN mDNS advertisement, DNS SRV/TXT & IT JSON discovery, client coordinator selection/pinning/failover, `print-dns`, and `print-it-config`), `tui`/`top` (interactive terminal UI; see [docs/tui.md](docs/tui.md)), `service`, `setup`, `configure`, `doctor`, `db` (`status`/`backup`/`compact`/`reset`), `bench` (including `bench ab`, `bench cloud`, `bench charts`, `bench calibrate` scorecard bootstrap, `bench challenge` ascending quick-bench tournament, `bench radar` idle micro-calibration and challenger radar, `bench trial` Pareto challenger load-smoke and micro-benchmark trials, and `bench sync-priors` community prior sync), `monitor`, `energy`, and `release-notes`. |
| `llm-use` | Load, unload, and inspect models within the slot budget (`llm-use pick --plan` for multi-step strategy selection including adaptive `draft -> critique -> revise` cross-model chaining via `router.auto_audit_enabled`, `router.audit_confidence_threshold`, and `router.critic_diversity_bonus`, `llm-use pick --explain` for per-arm bandit cost, quality-floor, and recommended-critic breakdown, `llm-use plan-task` for GPU/CPU and multi-node task placement, `llm-use top` / `llm-use tui` for the interactive terminal UI, `llm-use wait` to block until a slot opens or a task finishes, `llm-use cancel REQUEST_ID` to cancel a queued prompt, `llm-use abort TARGET` to stop an actively generating slot or request), or wrap heavy tasks with `llm-use run -- <cmd>` (unloads models and captures logs; `--errors-only` prints just the sliced failure tail); `llm-use down` when done. |
| `llm-ask` | Local text passes that print only the answer, with `--plan` / `--allow-chain` automatic strategy planning, `batch` and `chain` (`depends_on` DAG) concurrent multi-node fan-out, `--then`, `skip`, and `usage`. |
| `locaility-gateway` | Unified gateway and multi-call entrypoint: one local endpoint with OpenAI, Anthropic (`/v1/messages`, usable via `ANTHROPIC_BASE_URL`), and OpenAI Responses (`/v1/responses`) APIs, per-model parameter profile resolution (`fill_missing`/`clamp`/`enforce`), mid-stream reasoning/output loop watchdog (`gateway.loop_guard`) and in-flight abort (`POST /admin/live/{target}/cancel`), prompt/context/history-aware `auto` routing, LLM-aware adaptive load balancing with privacy-safe KV-prefix affinity and heterogeneous virtual model pools (`pools`), dynamic per-task placement and authenticated LAN model staging, per-model FIFO queues with crash-durable `queue.db` (or optional Valkey) queued-prompt inspection and non-retryable cancellation, safe swaps, a secret guard on request bodies, idle auto-unload, a live `/dashboard` with usage ROI, and a usage log. One standalone Rust multi-call binary (`locaility-gateway`) powers all 7 entry points (`locaility-gateway`, `locaility`, `locaility-node`, `locaility-mcp`, `llm-use`, `llm-ask`, `llm-find`) plus `locaility-gateway mcp`. |
| `locaility-node` | Worker node agent for networked multi-machine GPU pooling (`docs/distributed.md`). |
| `llm-find` | Workload-based model finder (Rust): resolves workloads to capabilities, lists fitting Hugging Face candidates, downloads plus registers models and tools (dry run by default, quiet-hours aware), and repairs hardware-matched PyTorch tool virtual environments (`llm-find repair-tools`) without re-downloading cached weights. |
| `crates/xtask` | Pure-Rust maintainer and CI runner (`cargo xtask`): `preflight`, `bump-version`, `check-version`, `check-file-size`, `check-repo`, `scrub`, `check-interface-freeze`, `check-docs-sync`, `notices`, `render-homebrew-formula`, `sync-wiki`, and `playwright`. |
| `docs/profiles/` | llama.cpp single GPU, vLLM or SGLang multi-GPU, MLX on Apple Silicon, CPU-only, and distributed multi-node (`docs/profiles/distributed.md`). |
| `docs/dashboard.md` | Embedded 7-view SvelteKit + DaisyUI v5 `/dashboard`, Web Control Panel (`/dashboard/control`), built-in Cloudflare-style API Reference (`/dashboard/api`, `/docs`, `GET /openapi.json`, `GET /llms.txt` / `/LLM.txt`), execution-phase locks, `Stage for Idle`, dry-run diffs, backup rollback, `$/kWh` pricing, and admin auth defaults. |
| `docs/bench-speed.md` | Unified raw and served throughput benchmark (`locaility bench speed`), safety holds, and fail-closed scrubbed exports. |
| `docs/benchmark-ab.md` | Transparent ROI accounting (separating first-pass work from retry churn and cloud escalations) and the reproducible 12-task routine plus 8-task Tier 2 Hard benchmark suites (`locaility bench ab`, `locaility bench cloud`, `locaility bench charts`). |
| `docs/benchmarks/cloud-comparison-v0.11.md` | Sanitized `v0.11` (measured on `v0.11.3` and `v0.11.5`, current on `v0.11.6+`) 39-run profile-tuned multi-variant benchmark and model buyer's guide across 6 local and LAN worker GPU runs (5 open-weight models across 24 GiB `slot1` and 8 GiB signed LAN `worker-gpu`), 30 cloud variants (Gemini 3 & 4, OpenAI GPT-5, Anthropic Claude 4 & 5, OpenRouter DeepSeek), and 3 live LocAIlity Hybrid arms (`cloud-comparison-v0.11.json`, `docs/images/bench-*.png`; compiled SLSA-attested community leaderboard at [`TunedChaos/locaility-benchmarks`](https://github.com/TunedChaos/locaility-benchmarks); archived `4K` baseline in `docs/benchmarks/cloud-comparison-v0.10.md`). |
| `docs/benchmarks/results-v0.10.md` | Sanitized real-hardware `v0.10.8` throughput (`speed-v0.10.8.json`) and 12-task A/B benchmark results across 5 local models. |
| `docs/distributed.md` | Same-machine multi-GPU isolation, opt-in coordinator Ed25519 identity and `_locaility._tcp.local.` LAN mDNS advertisement, client coordinator discovery/selection/pinning/failover (mDNS, DNS SRV/TXT, IT config), networked `locaility-node` pooling, transport security, load balancing, node health checks and mid-request failover, and hardware test playbook. |
| `docs/events.md` | Event-driven announcements: `llm-use wait` and `locaility_wait` blocking waits, SSE/WebSocket/Unix socket streams, webhooks, and per-request completion callbacks. |
| `docs/energy.md` | Energy tracking, CPU watt estimates, loopback NUT/`upower` UPS wall-power telemetry (`locaility energy ups`), distributed worker (`locaility-node`) signed `/energy` + on-battery model auto-unload, user `$/kWh` utility tariff ROI, `1 Hz` auto-tared benchmark power capture, and surplus-window scheduling. |
| `docs/model-finder.md` | How llm-find estimates memory, ranks candidates, auto-selects AMD ROCm / NVIDIA CUDA / CPU PyTorch wheel indexes (`repair-tools`), discovers external challengers (`challengers`), prunes unused models (`prune`), and schedules downloads. |
| `docs/gateway-spec.md` | Gateway HTTP API, queue and swap rules, config, storage, and SQLite schema. |
| `docs/interface-contract.json` | Machine-readable frozen v1 interface contract (config keys, SQLite tables, `/admin/*` endpoints, CLI subcommands, MCP tools) enforced in CI by `cargo xtask check-interface-freeze`. |
| `docs/migrations.md` | Upgrade, compatibility, and rollback guide across config `schema_version`, `locaility.db`, `queue.db`, `/admin` API versions, CLIs, and multi-node clusters. |
| `docs/release-checklist.md` | Repeatable pre-release, publication, and post-release operator verification checklist (automated via `cargo xtask preflight`). |
| `STABILITY.md` | 1.x Semantic Versioning stability promise, frozen public contracts, deprecation policy, security defaults promise, and hardware verification tiers. |
| `docs/resources.md` | RAM, VRAM, CPU thread, and disk reserve presets and app-guard behavior. |
| `docs/rules-guide.md` | Detailed on-demand reference for the rules: rendered variants, the send-back loop, routing steps, review packets, heavy-job task holds, the optional MCP server, resource reserves, usage logging, benchmark promotion, rule hygiene auditing, and native Rust hook enforcement. |
| `docs/platform-install-matrix.md` | Full 33-platform rule installer and uninstaller matrix (`rules/platforms.json` paths, formats, worker capability, truncation limits, and automated test coverage). |
| `docs/harnesses.md` | Hands-off dynamic auto-harness routing (`harness.id = "auto"`), closed-loop headless companion bridge + local VLM `render_critic` verification (`--verify-bridge`), 4-level Empirical-Bayes `joint_arm_scorecards`, interactive PTY installer (`locaility_harness`) with bounded hang timeouts (`LOCAILITY_INSTALL_TIMEOUT_SECS`), weekly installer & CLI-flag verification (`locaility harness verify`, `weekly_verify.json`), OS-keyring-first blind secrets store (`locaility secret`), third-party upgrade prompts (`locaility harness dismiss`), 44-harness catalog & graveyard guard, non-blocking weekly remote model/harness intelligence caches, worktree `test-drive`, and `AGENTS.md` walk-away `audit`. |
| `docs/tui.md` | Interactive keyboard-driven terminal UI (`locaility tui`, `locaility top`, `llm-use tui`, `llm-use top`) across Slots & Queue, Models & ROI, and Harnesses & Secrets, plus `--once` script-safe snapshots. |
| `docs/wiki/` | Source pages for the [GitHub Wiki](https://github.com/TunedChaos/locaility/wiki) handbook (Apache-2.0), validated in CI and auto-synced on pushes to `main` via `cargo xtask sync-wiki`. |
| `crates/` | Cargo workspace packages for the single standalone Rust multi-call binary (`locaility-gateway` in `crates/locaility-cli`, layered over `locaility-server`, `locaility-dashboard`, `locaility-domain`, and `locaility-core`, plus unshipped `crates/xtask` CI/release gates), linked as `locaility`, `locaility-node`, `locaility-mcp`, `llm-use`, `llm-ask`, and `llm-find` on install. Signed prebuilt release binaries are published on GitHub Releases (`SHA256SUMS`, SLSA build provenance, and a release-rendered Homebrew `locaility.rb` via `cargo xtask render-homebrew-formula`), and `--from-source` builds locally from the Cargo workspace. |
| `scripts/install.sh` | Deterministic Linux/macOS installer: downloads the matching release archive, verifies `SHA256SUMS` (fail-closed), installs `locaility-gateway`, and creates the 6 multi-call symlinks (`--from-source` builds locally). |
| `scripts/install.ps1` | Deterministic Windows PowerShell installer with `SHA256SUMS` verification and multi-call symlink/hardlink/`.cmd` shims (`-FromSource` builds locally). |
| `INSTALL.md` | Step-by-step install written so any agent can follow it, with or without shell access. |
| `COMMERCIAL-LICENSE.md` | Dual-licensing overview: what a commercial license from Tuned Chaos LLC covers (and third-party exclusions), link to the standard commercial agreement template (`docs/commercial-license-template.md`), and how to request one. |
| `ATTRIBUTIONS.md` | Third-party dataset TASL notices (`RyanAlberts/best-of-Agent-Harnesses`), intelligence feeds, 44 external coding harnesses, inference runtimes, and open-weight model family notices. |
| `DISCLAIMER.md` | Non-distributor boundary, user model/harness license and ToS compliance responsibilities, autonomous execution risk allocation, and warranty disclaimers. |
| `THIRD_PARTY_NOTICES.md` | Deterministic inventory of compiled Rust crates, bundled SQLite C library, and embedded Dashboard frontend dependencies (`cargo xtask notices --check`). |
| `CONTRIBUTING.md` | How to contribute, quality standards, tests, and the Contributor License Agreement. |
| `TRADEMARK.md` | Trademark policy for the "LocAIlity" name, logos, and branding, including fork rules. |

## Requirements

- Linux (x86_64 or arm64), macOS (Apple Silicon prebuilt; Intel via `--from-source`), or Windows (x86_64 native; multi-call launchers link via symlink, NTFS hardlink, or `.cmd` shim)
- Zero Python required to install or run LocAIlity (the legacy Python backup was removed in `0.7.2`, last shipped in `v0.7.0`)
- A model runtime for your profile (llama.cpp, vLLM, SGLang, or MLX); see `docs/profiles/`
- Optional Rust 1.89+ and Node.js 20+ (`npm`) toolchains only if building from source (`--from-source` or `cargo build --release --locked`; prebuilt release binaries embed the compiled dashboard and need neither Rust nor Node.js)

### Hardware verification status

| Tier | Platforms, profiles, and features | Verification notes |
|---|---|---|
| **Verified on real hardware** | `llamacpp-single` on Linux `x86_64` (AMD ROCm/Vulkan and NVIDIA CUDA GPUs), `distributed` networked GPU pooling (`locaility-node` coordinator + LAN worker with signed/pinned transport, health/failover, and LAN staging), and `cpu` / `1-hybrid` CPU slots | Exercised end-to-end on live hardware across releases; see [`STABILITY.md`](STABILITY.md), [`docs/benchmarks/results-v0.10.md`](docs/benchmarks/results-v0.10.md), and [`docs/benchmarks/results-v0.9.md`](docs/benchmarks/results-v0.9.md). |
| **Verified in CI** | Signed prebuilt release binaries and installers for Linux (`x86_64`, `aarch64`), macOS (`arm64`), and Windows (`x86_64`); Mode B cross-node `llama.cpp` RPC model sharding (`slots[].shard_nodes`, loopback `rpc-server` over ChaCha20-Poly1305 AEAD tunnel on port `18770`, coordinator allowlist, link-speed planner, and `< 1s` shard-drop teardown); `energy.ups` NUT/`upower` telemetry and on-battery model auto-unload | Covered by automated unit, black-box HTTP/CLI/MCP, fake-`rpc-server` multi-worker sharding, chaos/soak, Playwright dashboard, and offline mock tests on GitHub runners (live USB HID UPS check tracked in [#75](https://github.com/TunedChaos/locaility/issues/75)). |
| **Experimental / community-verified** | `mlx-apple` (Apple Silicon unified memory with `mlx_lm.server`, [#7](https://github.com/TunedChaos/locaility/issues/7)), `multi-gpu` (single-host multi-GPU vLLM and SGLang tensor/pipeline parallel, [#8](https://github.com/TunedChaos/locaility/issues/8)), and Mode B multi-node `vLLM` + Ray / `SGLang` distributed orchestration (`--allow-experimental-distributed`) | Hardware detection, sizing, GPU pinning, weight preflight, and multi-node lifecycle orchestration are unit-tested and mock-tested in CI; real-hardware test reports and PRs are welcome on `#7` and `#8`. |

### Measured local performance (`v0.10.8`, 5-model throughput and 12-task A/B sweep)

Reproducible, anonymized real-hardware runs of `locaility bench speed --mode both` (`llama.cpp` Vulkan build `13732`) and `locaility bench ab --mode local --max-rounds 5 --max-tokens 2400` on a two-node Linux workstation (24 GiB RDNA3 local GPU `slot1` plus 8 GiB LAN worker GPU `worker-gpu`). Full per-task matrices, build deltas, and scrubbed JSON data live in [`docs/benchmarks/results-v0.10.md`](docs/benchmarks/results-v0.10.md), [`docs/benchmarks/speed-v0.10.8.json`](docs/benchmarks/speed-v0.10.8.json), [`docs/bench-speed.md`](docs/bench-speed.md), and [`docs/benchmark-ab.md`](docs/benchmark-ab.md) (for earlier `v0.9.x` multi-node load balancing, KV-affinity, and virtual pool measurements, see [`docs/benchmarks/results-v0.9.md`](docs/benchmarks/results-v0.9.md)):

| Model | Served TG / TTFT | 12-Task Pass Rate | First-Pass | Retry Share | Total Wall Time | Gross Cloud-Equiv | Excluded Retry Churn |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `qwen4` (35B-A3B MoE, local) | 164.4 tok/s / 164.9 ms | **12 / 12 (100%)** | 12 / 12 (100%) | 0.0% (0 retries) | 56.95 s | `$0.1699` | `$0.0000` |
| `swift-qwen4` (35B-A3B MoE, local) | 162.3 tok/s / 168.4 ms | **12 / 12 (100%)** | 11 / 12 (91.7%) | 22.9% (2 retries) | 57.84 s | `$0.1464` | `$0.0280` |
| `qwen` (27B dense, local) | 42.5 tok/s / 232.2 ms | **12 / 12 (100%)** | 12 / 12 (100%) | 0.0% (0 retries) | 241.70 s | `$0.1645` | `$0.0000` |
| `qwen3-coder` (30B-A3B MoE, local) | 198.2 tok/s / 58.0 ms | 11 / 12 (91.7%) | 11 / 12 (91.7%) | 55.9% (4 retries) | **15.46 s** | `$0.0331` | `$0.0138` |
| `qwen3-0.6b` (0.6B dense, LAN worker) | 226.7 tok/s / 46.6 ms | 3 / 12 (25.0%) | 1 / 12 (8.3%) | 84.0% (38 retries) | 416.07 s | `$0.2661` | `$0.9629` |

### Local vs. Direct Cloud vs. LocAIlity Hybrid (`v0.11`, 39-run Pareto study)

Extending the 12-task routine suite with 8 deterministic **Tier 2 Hard** tasks (`docs/benchmarks/ab-tasks-hard.json`) across 6 local and LAN worker GPU runs on 5 installed open-weight models (`$0` API across 24 GiB local `slot1` and 8 GiB signed LAN `worker-gpu`), 30 profile-tuned cloud variants (Google Gemini 3 & 4, OpenAI GPT-5, Anthropic Claude 4 & 5, and OpenRouter DeepSeek), and 3 live **LocAIlity Hybrid** escalation arms (`--use-profile --posture balanced`, measured on `v0.11.3` and `v0.11.5` with the identical inference engine and 62-pattern profile catalog in `v0.11.6+`) quantifies the exact quality, cost, speed, and thinking-token trade-offs. **LocAIlity Hybrid (`qwen4` + `claude-haiku-5-5`)** reaches **`20 / 20` (100%)** for **`$0.0019`** (solving 19 of 20 tasks locally; 95x cheaper than cloud-only `claude-sonnet-5-6` at `$0.1817` and 372x cheaper than `gpt-5.6-sol` at `$0.7066`). Profile-tuned local 27B **`qwen`** jumps from `15 / 20` (`4K` unprofiled) to **`19 / 20` (95%)** offline at `$0` API spend (`2.16x` faster wall time), tying `claude-opus-4-8` (`$0.6023`) and `gemini-3.1-pro-preview` (`$0.4807`), while dedicated 8 GiB LAN worker offload (`worker-gpu`) delivers `2,734.3 tok/s` PP, `220.6 tok/s` TG (`43.24 ms` client TG TTFT, `8.89 ms` `queue_wait_ms`), and zero-eviction parallel triage alongside `qwen4` on `slot1`; on cloud-only arms, `deepseek/deepseek-v4.1-flash-1214` hits **`19 / 20`** for **`$0.0057`** (`247.5 tok/s`), `claude-haiku-5-5` hits **`19 / 20`** for **`$0.0194`** (`238.5 tok/s`), and `gemini-3.7-flash` is the lowest-cost solo cloud `20 / 20` at **`$0.0501`**. Full leaderboards, all 4 retina charts, per-task matrices, and model buyer's guide live in [`docs/benchmarks/cloud-comparison-v0.11.md`](docs/benchmarks/cloud-comparison-v0.11.md) (compiled SLSA-attested 44-run community leaderboard in [`TunedChaos/locaility-benchmarks`](https://github.com/TunedChaos/locaility-benchmarks); archived `v0.10` `4K` flat-cap baseline in [`docs/benchmarks/cloud-comparison-v0.10.md`](docs/benchmarks/cloud-comparison-v0.10.md)):

![Quality vs. API Cost Pareto Frontier (20 Deterministic Tasks, v0.11 Profiles)](docs/images/bench-pareto-cost-quality.png)

## 1.0 Release Candidate: Help Test

LocAIlity `v0.9.6` is the `1.0` Release Candidate. The core contracts (`config` v1, `locaility.db` v3, `queue.db` v1, `/admin` v1, 7 CLI entry points, 22 MCP tools) are frozen under [`STABILITY.md`](STABILITY.md). Before tagging `v1.0.0`, real-world community verification is open on three hardware and install gates:

- **Fresh clean-machine `INSTALL.md` walkthroughs (Linux, macOS, Windows):** try installing strictly from [`INSTALL.md`](INSTALL.md) and report any friction on [#14](https://github.com/TunedChaos/locaility/issues/14).
- **Apple Silicon (`mlx-apple`):** verify `mlx_lm.server` unified-memory detection, slot budgeting, and hot-swap behavior on M1/M2/M3/M4 Macs on [#7](https://github.com/TunedChaos/locaility/issues/7).
- **Single-host multi-GPU (`vllm` / `sglang`):** verify multi-GPU isolation, tensor/pipeline parallel layouts, and concurrent replica routing on [#8](https://github.com/TunedChaos/locaility/issues/8).

## Get started

Copy this into any agent:

```text
Install or update LocAIlity by following INSTALL.md in this repository (https://github.com/TunedChaos/locaility). Refresh the clone if applicable, compare the installed version (locaility --version) with the repository version (the VERSION file), and verify rule files are current (locaility rules check): install if LocAIlity is not installed, update if the installed version is older, sync any missing or stale rules (including your own platform) and apply them in this session, or tell me if both version and rules are already current. The steps work for any agent, coding or not. If you can run shell commands, follow them directly. If you cannot run commands, walk me through the same steps and questions, ask me to run each command, and continue from the output I give you. Never skip a step marked ASK.
```

## Quick start

Install the signed standalone binary (Linux/macOS):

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

To build from source instead, pass `--from-source` (`-FromSource` on Windows) or run `locaility install --from-source` inside a clone. Then configure slots and rules:

```sh
locaility detect                # what hardware you have and which profile fits
locaility plan                  # model slot layouts that fit, with example model sizes
locaility install --dry-run     # see every change first
locaility install               # choose a layout, write config, link binaries, write rule files
# add models to the config (see docs/profiles/), then:
llm-use up                      # backend plus gateway; agents use the printed URL
locaility tui                   # interactive terminal UI (slots, models, harnesses; q to quit)
llm-ask my-model "Summarize this file" -f notes.md
llm-ask usage --days 7          # local versus non-local ratio
llm-use down                    # free the GPU when done
```

If you are an agent, follow `INSTALL.md`.

## Iteration levels

The iteration level decides how far local models go before a cloud model is used. Pick one at install time with `--iteration-level` (accepts 1, 2, 3, or the level names); the default is 2:

- `single` (1): one local first draft, then the cloud model reviews and fixes. For major rework beyond a tiny surgical edit, the cloud model can send a concise fix plan back to the local model instead of fixing directly, up to `--max-send-backs` send-backs per prompt (default `3`; `0` disables send-backs).
- `iterate` (2, default): the local model keeps fixing its own output until it compiles or builds, linters and type checkers report no errors or warnings, and tests pass (for non-code work: the draft meets the stated requirements and passes a local self-critique). Only then does the cloud model do the final review. Capped at `--max-rounds` local fix rounds (default 5); when the cap is hit, the cloud model gets a short summary of what still fails, not the whole context. The cloud model can also send failures back to the local model as a concise fix plan instead of fixing directly, up to `--max-send-backs` per prompt (default `3`; `0` disables send-backs).
- `local-only` (3): local models do all of the work; use a cloud model only when the user explicitly asks for it in that task.

`locaility install`, `locaility update`, and `locaility rules install` all accept `--iteration-level`, `--max-rounds`, and `--max-send-backs`. The install saves the choice in the config under `rules`, and later `locaility rules install` runs reuse it unless you pass the flags. The rule files are rendered for the chosen level, so each agent only sees the variant it should follow. See `docs/rules-guide.md` for the full send-back loop, including when the cloud model fixes directly instead of sending back.

## How it works

**Capacity planner.** `locaility install` detects VRAM, GPU count, RAM, and disk, then offers layouts that fit with headroom: one large model, two medium models, three or four small ones (or, on multi-GPU servers, splits of the GPUs). Each option shows the largest model size and quantization a slot can hold. Your choice becomes the `slots` list in the config. `--layout ID` picks one without prompting.

**Gateway & standalone Rust binary.** Agents point at one local URL: OpenAI-compatible (`/v1/chat/completions`, `/v1/completions`, `/v1/embeddings`, `/v1/images/generations`, `/v1/3d/generations`, `/v1/videos/generations`, `/v1/audio/transcriptions`, `/v1/audio/translations`, `/v1/audio/speech`, `/v1/models`), Anthropic-compatible (`/v1/messages`, so harnesses can use `ANTHROPIC_BASE_URL`), and OpenAI Responses (`/v1/responses`), with hot LoRA adapter mounting (`adapter_of` + optional `lora_scale`) on `llamacpp`/`vllm` and managed `sdcpp` (`stable-diffusion.cpp`) / `whispercpp` (`whisper.cpp`) / `piper` (zero-Python C++/ONNX TTS) media slots. All public interfaces (config `schema_version: 1`, `locaility.db` v4, `queue.db` v1, `/admin/*` with `X-LOCAILITY-API-Version: 1` and `GET /admin/version`, 7 CLI entry points, and 24 MCP tools) are frozen under `docs/interface-contract.json`, verified in CI (`cargo xtask check-interface-freeze`), and covered by documented migrations in `docs/migrations.md`. The gateway queues requests per model in arrival order (in memory only), caps concurrency per slot, manages local runtime processes natively in Rust, scans request bodies with a configurable secret guard (redact, block, or off), unloads idle slots after `gateway.idle_timeout_s`, and records every finished local request in a small SQLite database for the usage report and the ROI estimate on the self-contained `/dashboard` page. One standalone Rust multi-call binary (`locaility-gateway`, linked as `locaility`, `locaility-node`, `locaility-mcp`, `llm-use`, `llm-ask`, and `llm-find`) powers every command with zero Python dependency. Releases publish prebuilt archives for Linux (`x86_64`, `aarch64`), macOS (`arm64`), and Windows (`x86_64`) with `SHA256SUMS` and GitHub SLSA build provenance attestations (`gh attestation verify`), while `--from-source` builds the Cargo workspace with `cargo build --release --locked`.

**Per-model parameter profiles.** `rules/model_profiles.json` ships the core built-in inference profiles (Anthropic, OpenAI, Google, DeepSeek, and starter local families: `max_tokens`, `temperature`, `reasoning_effort`, `max_rounds`, numeric guardrail bounds, per-model cloud pricing, and `avoid_tasks` hints), overlaid by a verified Layer 1 cache (`<state_dir>/model_profiles.cache.json`, bounded to `<= 2 MiB` and `<= 4,096` patterns) synced over TLS 1.2+ with `SHA256SUMS` verification, automatic GitHub OIDC SLSA v1 build-provenance attestation verification via `gh attestation verify` when `gh` is authenticated (enforce strictly with `--require-attestation` or `preferences.require_attestation=true`), and fail-closed anti-poisoning checks from the immutable community registry [`TunedChaos/locaility-profiles`](https://github.com/TunedChaos/locaility-profiles) during `locaility install`, `locaility update`, `llm-find get --download`, or `locaility profile sync` (never during inference; disable via `--offline` or `preferences.profile_sync=off`). Profiles merge with user posture (`eco`, `balanced`, `quality`) and per-user overrides (`config.json` `model_profiles` and `models.<name>.profile`; zero cloud API keys stored). The gateway applies profiles across `/v1/chat/completions`, `/v1/completions`, `/v1/messages`, and `/v1/responses` (never `/v1/embeddings`) under `fill_missing` (default), opt-in `clamp` (raising thinking-model caps while preserving tiny probes `<= 256` tokens), or `enforce`, with `X-LOCAILITY-Profile: off` bypass and response observability headers. Inspect, tune, sync, calibrate, or submit an opt-in zero-telemetry scrubbed family profile PR for an uncovered local model with `locaility profile list|show|set|unset|posture|calibrate|sync|contribute`, `GET/POST /admin/profiles`, MCP `locaility_profile`, and the `/dashboard` **Model profiles** card; `usage` ROI reports use exact per-model cloud rates for actual cloud spend while keeping local savings anchored to the reference baseline.

**4-tier execution, specialized engines & thrash-guarded NVMe streaming.** LocAIlity schedules and simultaneously executes models across four hardware tiers on a single machine or across a LAN fleet: **Tier 1 (`gpu`)** full VRAM-resident (`llamacpp`, `vllm`, `sglang`, `mlx`), **Tier 2 (`hybrid`)** split GPU VRAM + system RAM (automatic sparse MoE CPU expert offload via `n-cpu-moe` and `override-tensor`, `ik_llamacpp`, or managed `ktransformers`), **Tier 3 (`cpu`)** pure RAM-resident CPU-bound (`llamacpp` isolated CPU slots, SIMD-tuned `ik_llamacpp` `IQ4_NL`, or 1.58-bit ternary `bitnet`), and **Tier 4 (`nvme`)** fast-SSD weight streaming (`llama.cpp` `mmap` or managed `airllm` shard streaming). Split `ResourceNeed` accounting tracks VRAM, RAM, and per-drive I/O lanes (`storage_pools`, 1 active streamer per physical disk, rotational-HDD refusal, opportunistic Linux user cgroups v2 `MemoryHigh` + `MemorySwapMax=0` + `ionice`, and live monitor swap-spike eviction) so GPU, CPU, and NVMe workloads run concurrently without thrashing the host. The probabilistic Thompson Sampling router enforces Tier 1 modality and protocol gates (`image_in`, `image_out`, `audio_in`, `audio_out`, `video_in`, `video_out`, `tool_calling`, `gui_grounding`, `structured_json`, `mesh_3d_in`, `mesh_3d_out`, `action_out`, `embeddings`, `rerank`) before scoring, resolves an open **Hierarchical Capability Facet** (`domain/subdomain/specialty` across 295+ computing facets in `rules/facets.json` and 14 companion tool bridges in `rules/mcp_bridges.json`: programming languages, shaders/HDL/formal proofs, writing styles, 2D vector/pixel/PBR art, 3D OpenUSD/Blender/Maya/3dsMax/Houdini/ZBrush/CAD/animation, game engines, music/audio, video, desktop/browser GUI control, scientific/GIS/quantum/security research, accounting/finance/legal, or any custom `X-LOCAILITY-Facet` slash path) with ancestor-to-leaf Empirical-Bayes shrinkage in `facet_scorecards`, and incorporates physics-based cold-start `tok/s` priors (`CpuCaps` SIMD/DDR bandwidth + storage `MB/s`), mode-isolated `hardware_fingerprint` scorecards, and per-request urgency (`interactive`, `normal`, `background` via `X-LOCAILITY-Urgency`, `--urgency`, and `router.default_urgency`). Plan fits and bootstrap scorecards across all nodes, tiers, and 24 deterministic verification suites (`triage`, `writing`, `code`, `reasoning`, `openusd-3d`, `gui-control`, `vector-2d`, `analytics`, `accounting`, `code-rust`, `code-typescript`, `research-synthesis`, `vision-vqa`, `audio-speech`, `audio-stt`, `audio-tts`, `image-gen`, `dcc-3d`, `shaders-render`, `cad-eda`, `game-engines`, `science-gis-quantum`, `systems-security-re`, `office-data`) with `llm-find fit`, `locaility bench calibrate --nodes ... [--modes ...]`, `locaility bench challenge`, and `/dashboard/models` (or still attach external servers via `models.*.url`). See `docs/gateway-spec.md`, `docs/resources.md`, `docs/profiles/cpu.md`, and `docs/profiles/hybrid-gpu-cpu.md`.

**Node health, adaptive load balancing, and failover.** Across multi-slot and networked `nodes`, the gateway tracks per-(slot, model) EWMA throughput, TTFT, load latency, and error backoff (`gateway.load_balancing`, default `"adaptive"` with deterministic cold-start fallback to capacity-normalized weighted least-load and a zero-overhead single-slot fast path). Privacy-safe KV-prefix affinity hashes only a normalized prompt prefix (or explicit `X-LOCAILITY-Session`) to a 64-bit integer with zero raw prompt retention and spills cleanly on saturation. Heterogeneous virtual model pools (`pools.<name>`, advertised in `GET /v1/models`) support `quality_first` overflow, `fastest`, and `weighted` routing plus single-retry cross-node failover to healthy secondary members. For networked `nodes` (registered statically, via `discovery` file/env, over SSH `locaility node add --ssh`, or through 6-digit SAS LAN worker pairing `locaility node join` -> `locaility node approve` / `/dashboard/nodes` over `locaility-lan-v1` AEAD, with immediate revocation and persistent `0600` tombstones via `locaility node revoke` and worker-side `locaility node leave`), the gateway probes each remote node's `/health` on an interval (`gateway.node_health_interval_s`, `0` disables) and marks a node down after `gateway.node_failure_threshold` consecutive failures; its slots stop receiving new work and requests that only fit there fail fast with `503 node_unavailable`. A mid-request transport failure marks the node down immediately and retries once on a healthy sibling or pool fallback (streamed replies emit an SSE error event). The implicit `local` node never fails over, so single-machine setups are unchanged. See `docs/distributed.md`.

**Event-driven announcements.** Agents can block on state changes instead of polling: `llm-use wait` and the `locaility_wait` MCP tool wait until a matching slot, queue, task, or node event arrives (exit 124 on timeout), and the gateway also emits events over SSE (`/events`), WebSocket (`/events/ws`), a same-host Unix socket, signed webhooks, and per-request completion callbacks (`llm-ask --notify-url`). See `docs/events.md`.

**Model finder.** `llm-find need <workload>` maps a workload or hierarchical specialty (code languages, writing styles, vision, 2D SVG/pixel art, 3D OpenUSD/Blender, GUI control, speech, music, analytics, accounting, deep research, embeddings, and arbitrary `domain/subdomain/specialty` facets) to capabilities, checks what you already have, and ranks Hugging Face candidates by estimated memory fit against your slots (parameters, quant, KV cache, and mixture-of-experts offload), model-card facet affinity, recency, and popularity. On download and registration, `llm-find get --capability <facet>` automatically harvests Hugging Face tags, LoRA/PEFT `base_model` provenance, and streaming O(1)-memory GGUF KV metadata (`general.architecture`, `general.tags`, `general.finetune`) into `models.<name>.facets`, `modalities`, `base_model`, and `adapter_of`, while `llm-find harvest [--apply] [--remote]` backfills already-installed local GGUF headers and allowlisted model cards without re-downloading weights (also accessible from `/dashboard/models` and `locaility tui`). `llm-find challengers` checks Hugging Face, Ollama, and public benchmarks against installed incumbents and `locaility.db` bench scores, `llm-find prune` flags unused or empirically dominated models across both tier `model_scorecards` and leaf specialty/media `facet_scorecards` while keeping active, default, tier/specialty leader, and sole-provider models intact, and `llm-find get` is a dry run until you pass `--download`; large downloads wait for configurable quiet hours or can be queued. `llm-find` is implemented in Rust (the `find` mode of `locaility-gateway`). See `docs/model-finder.md`.

**Rules and native hooks.** `locaility install` writes `rules/local-first.md` into each detected platform's global rule file as a block between BEGIN and END markers, rendered for the chosen iteration level (see above), with worker-harness role profiles (`--worker-platform`, `--exclude-platform`) so local coding workers do not receive orchestrator delegation rules, and self-classifying scope preferences (`locaility configure`: `scope_agents` for persistent/scheduled/orchestrated individual agents and bots such as Grok Bot, OpenClaw, Letta, Hermes Agent, or Google Antigravity Orchestrator, alongside `scope_projects` for repository workspaces; legacy `scope_grokbot` migrates transparently). It backs up each existing file into `<state_dir>/backups/rules/` first (keeping the 5 most recent backups per target so active rule directories stay clean), leaves everything outside the block alone, and does nothing on a re-run when nothing changed. `locaility rules audit` checks rule files for bloat, truncation risks, frontmatter/token budgets, duplicates, and backup clutter (`--prune-backups [--dry-run]` removes legacy inline `*.locaility-bak-*` files), and `locaility rules remove` takes the block out again. For zero-friction MCP visibility and hard enforcement beyond advisory markdown, `locaility harness mcp install` wires eager/`alwaysLoad` MCP server entries across Antigravity, Claude Code, Cursor, Gemini CLI, Codex, OpenCode, and Copilot, while `locaility hook <event>` and `locaility hooks install` wire deterministic sub-millisecond Rust lifecycle hooks (including subagent local-first enforcement via `preferences.subagent_policy`, `hooks.subagent_overrides`, `subagent-start`, and `subagent-stop`) into Antigravity, Claude Code, Cursor, Gemini CLI, generic harnesses, and Git `pre-push` (`--platform git`) with local verification receipts and automatic gateway-offline fail-open (see `docs/rules-guide.md`). Shell completions are available via `locaility completions <bash|zsh|fish|powershell>`, and standalone binary installs can upgrade in place with `locaility update --self`.

**Usage log.** Counts only (model, tokens, timing, agent, tag), never prompt or response text. `llm-ask skip` records work an agent sent to a cloud model on purpose, so `llm-ask usage` can show the local share.

**Resource reserves.** The `resources` config section keeps RAM, VRAM, CPU threads and disk free for the rest of the machine. Presets are `dedicated` (minimal reserve), `shared` (default) and `light`, and each value can be overridden in GiB or as a percentage. Set a preset with `locaility install --resources PRESET`. See `docs/resources.md`.

**Dashboard & Web Control Panel.** `GET /` redirects (`307 Temporary Redirect`) to `/dashboard`, an embedded 7-view SvelteKit + DaisyUI v5 app (`Overview`, `Live & Queue`, `Nodes & Slots`, `Models & Profiles`, `Energy & UPS`, `Control Panel`, and `API Reference`) updating live over `/dashboard/ws` (with 2s polling fallback). Operators can inspect alias + sanitized artifact details, history graphs (1m to 30d), USB HID UPS battery/wall-wattage state, Mode B sharded layer splits, and `$/kWh` electricity-adjusted net ROI (`locaility setup` and benchmark harnesses default to the `$0.16/kWh` USD reference rate unless overridden), or edit settings safely in `/dashboard/control` (including visual Mode B cross-node sharded slot authoring via `+ Add Pooled Sharded Slot`, worker `rpc-server` and `allowed_coordinators` security pills, BatchMode SSH `Authorize Sharding`, probabilistic bandit `router.*` policy, `router.discovery.*` supply-chain trust and GGUF hygiene, 5-platform lifecycle hooks, and 7-platform MCP client configs) with dry-run JSON diffs, live execution-phase locking, `Stage for Idle` auto-apply, and 1-click `config.json.locaility-bak-*` rollback. See `docs/dashboard.md` and `docs/energy.md`. Community benchmark submissions (`locaility bench submit <REPORT_JSON>`) scrub free-text, PII, and personal tariffs before opening an opt-in, add-only PR to [`TunedChaos/locaility-benchmarks`](https://github.com/TunedChaos/locaility-benchmarks) (where `leaderboard-v1.json` prices measured wall energy at the shared `$0.16/kWh` USD reference baseline).

## Tests

```sh
llm-use run --errors-only -- cargo xtask preflight --base origin/main  # full release preflight
cargo test --workspace --locked                                        # Rust unit and integration tests
cargo xtask check-interface-freeze                                     # verifies public config, DB, API, CLI, and MCP contracts
cargo xtask check-docs-sync                                            # verifies doc links, contract parity, and policy rules
cargo xtask check-file-size --strict-baseline                          # verifies 750-line file-size cap
cargo xtask check-repo                                                 # verifies zero Python and path headers
```

No GPU, model, or Python runtime is needed. The black-box HTTP, security, events, WebSocket, and CLI suites run directly against the compiled `locaility-gateway` binary with an in-process fake backend.

## Status

Usable for hardware detection, capacity planning, rule installation, model management, local text passes, model finding (`llm-find`), install health checks (`locaility doctor`), challenger benchmarks (`locaility bench`), and the single standalone Rust multi-call binary (`locaility-gateway`, linked as `locaility`, `locaility-node`, `locaility-mcp`, `llm-use`, `llm-ask`, and `llm-find`), available as signed release binaries or built from source.

## Branches

- `main`: stable releases (CI-verified). Passing pushes automatically build release archives for Linux (`x86_64`, `aarch64`), macOS (`arm64`), and Windows (`x86_64`), generate `SHA256SUMS`, render a verified Homebrew `locaility.rb` formula, attach SLSA build provenance attestations, and publish a GitHub Release (`v<VERSION>`) with grouped release notes generated by `locaility-gateway release-notes`.
- `feat/*`, `fix/*`, and other semantic branches: work in progress published during development and merged via CI-verified pull requests to `main`.

## License

LocAIlity uses two licenses. See `NOTICE` for details.

- **Code: AGPL-3.0-or-later.** The Rust gateway, CLIs, and workspace tooling, the SvelteKit dashboard frontend and tests, the bootstrap installer scripts, and CI (`crates/`, `dashboard/`, `scripts/`, `.github/`). Full text in `LICENSE`.
- **Rules and docs: Apache-2.0.** The canonical rules and the documentation (`rules/`, `docs/`, `README.md`, `INSTALL.md`, `STABILITY.md`, `COMMERCIAL-LICENSE.md`, `CONTRIBUTING.md`, `TRADEMARK.md`, `ATTRIBUTIONS.md`, `DISCLAIMER.md`, `THIRD_PARTY_NOTICES.md`), so the rules can be embedded freely in other tools and configs. Full text in `LICENSE-APACHE`. See `ATTRIBUTIONS.md`, `THIRD_PARTY_NOTICES.md`, and `DISCLAIMER.md` (or run `locaility credits` / open the Dashboard **Licenses, Attributions & Disclaimers** modal) for third-party attributions and liability boundaries.

## Commercial Licensing and Contributions

LocAIlity is dual-licensed by Tuned Chaos LLC. If your organization cannot meet the AGPL's copyleft or network-use source-disclosure terms, or needs proprietary modifications, OEM embedding, or enterprise support, commercial licenses are available: see `COMMERCIAL-LICENSE.md` (and `docs/commercial-license-template.md`) and contact support@tunedchaos.com.

External code contributions require a Contributor License Agreement so Tuned Chaos LLC can keep offering both license tracks: see `CONTRIBUTING.md`. The "LocAIlity" name, logos, and branding are governed by the trademark policy in `TRADEMARK.md`.
