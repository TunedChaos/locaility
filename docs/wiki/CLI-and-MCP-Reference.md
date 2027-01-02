One standalone Rust binary, seven command names. Install a signed prebuilt release via `scripts/install.sh`, `scripts/install.ps1`, or Homebrew, or build from source with `locaility install --from-source` (which compiles the workspace with cargo, health-checks `/health`, then links every name below into your bin directory; Windows uses a symlink, NTFS hardlink, or `.cmd` shim depending on privileges). Multi-call `argv[0]` routing lives in [crates/locaility-cli/src/cli/cli_entry.rs](https://github.com/TunedChaos/locaility/blob/main/crates/locaility-cli/src/cli/cli_entry.rs). Run any command with `--help` for its authoritative flag list.

## The seven entry points

| Command | Role |
|---|---|
| `locaility-gateway` | The gateway: one endpoint for all agents, plus the MCP host via `locaility-gateway mcp`. |
| `locaility` | Installer and kit CLI: detect, plan, install, config, rule files, `doctor`, `bench`. |
| `locaility-node` | Worker node agent for networked GPU pooling and Mode B loopback `rpc-server` sharding (`--allow-coordinator`). See [docs/distributed.md](https://github.com/TunedChaos/locaility/blob/main/docs/distributed.md). |
| `locaility-mcp` | The same MCP server as `locaility-gateway mcp`. |
| `llm-use` | Load, unload, queue, hold, and watch models inside the slot budget. |
| `llm-ask` | Local text passes that print only the answer. |
| `llm-find` | Workload to capability to fitting candidate, then download and register. |

**Standalone Rust only.** Since `0.7.2`, LocAIlity ships as a single standalone Rust binary with zero Python dependency on `PATH`. The legacy `--gateway python` backup was removed (release tag `v0.7.0` is the final release that included it).

## locaility

```sh
locaility --version          # installed version and embedded repository VERSION
locaility version --json     # binary version plus frozen interface contract versions
locaility version --licenses # project dual license, active model attributions, and disclaimers
locaility credits [--json|--active|--disclaimer|--third-party]  # attributions, active model/harness licenses, and compiled third-party notices
locaility detect             # hardware detected and which profile fits
locaility plan               # slot layouts that fit, with example model sizes
locaility install --dry-run  # show every change, write nothing
locaility install            # layout, config, multi-call links, rule files
locaility install --bin-only [--bin-dir DIR] [--stage-licenses-from DIR]  # install binary, multi-call links, and license notices only
locaility install --layout ID --resources shared --iteration-level 2 [--offline]
locaility update [--offline]  # refresh; reuses the saved rules choices and syncs verified profiles
locaility update --self [--version X.Y.Z]  # download verified release binary, swap atomically, and refresh links
locaility update-check       # check whether a newer release or checkout version is available
locaility completions bash|zsh|fish|powershell  # emit shell completion script for all 7 entry points
locaility rules check        # are the managed rule blocks current?
locaility rules audit [--prune-backups [--dry-run]]  # rule hygiene check and legacy inline backup cleanup
locaility rules install      # render and write rules into each platform file (--worker-platform, --exclude-platform)
locaility rules remove       # strip the managed blocks back out
locaility hook <event>       # native Rust lifecycle hook handler (--format default|antigravity|claude|cursor|gemini)
locaility hooks install|check|remove --platform claude|antigravity|cursor|gemini|generic|git [--project DIR]
locaility doctor             # install health check
locaility db                 # SQLite footprint status, 0600 online backup, incremental compact, and cluster reset (status|backup|compact|reset)
locaility setup              # guided setup (--pending-options, --set ID=VALUE, --ack-options)
locaility configure          # scope and preference prompts (--show, --json, --set KEY=VALUE, --keep-defaults)
locaility bench              # challenger benchmarks for one role
locaility bench ab [--mode local|cloud --model M --max-rounds N] # 12-task deterministic iterate A/B benchmark
locaility bench cloud [--arm local|cloud|hybrid --provider P --model M --use-profile | --self-test] # multi-provider SSE benchmark & budget guard
locaility bench charts [--in PATH --out-dir DIR --svg-only] # collision-aware SVG/PNG Pareto and throughput chart renderer
locaility bench calibrate [--nodes all|N1,N2 --modes gpu,hybrid,cpu,nvme --seed-priors] # bootstrap 4-tier fleet scorecards
locaility bench challenge [--role all|ROLE --cases N --promote] # smallest-to-largest quick-bench verification ladder
locaility bench radar [--probe] [--json] # active optimization profile, calibration coverage, pain signals, and Pareto recommendations
locaility bench trial [--role ROLE --apply --yes --promote] # Pareto challenger load-smoke & micro-bench trial with auto-loser cleanup
locaility bench sync-priors  # sync SHA256-verified community benchmark priors from TunedChaos/locaility-benchmarks
locaility bench submit       # opt-in scrubbed community benchmark PR to TunedChaos/locaility-benchmarks
locaility harness            # 44-harness catalog, auto-pool router, companion 3D/DCC/CAD/game bridges, advisor, verify, test-drive, audit, dismiss & MCP (list|recommend|compare|prereqs|select|sync-models|run|test-drive|audit|verify|skills|intel|dismiss|bridge|mcp|migrate)
locaility secret             # OS-keyring-first write-only blind secrets store (list|set|delete|backends)
locaility tui                # interactive 3-tab terminal UI across slots, models, harnesses & secrets (--once --interval --tab)
locaility top                # alias for locaility tui
locaility coordinator        # coordinator identity, LAN mDNS advertisement, DNS/IT discovery, and client selection (status|identity|advertise|list|select|forget|print-dns|print-it-config)
locaility node               # distributed worker lifecycle & LAN SAS pairing (list|status|add|edit|remove|rotate-token|update|join|pending|approve|reject|revoke|leave|service)
locaility service            # run gateway or node as a service (install|remove|restart|status --gateway|--node|--all --user|--system)
locaility review-packet      # assemble a review packet for cloud review
locaility monitor            # crash forensics: samples and OOM events (around|events|status)
locaility energy             # power draw, UPS setup, kWh tariff, and surplus hints (status|history|set|ups)
locaility profile            # per-model parameter profiles (list|show|set|unset|posture|calibrate|sync|contribute)
locaility release-notes      # generate release changelog markdown
```

`--resources` takes the presets `dedicated`, `shared` (default), or `light`; `--iteration-level` takes `1`, `2`, `3` or `single`, `iterate`, `local-only`. `--max-rounds` and `--max-send-backs` apply to install, update, and rules install. Details: [[Agent Platforms and Rules|Agent-Platforms-and-Rules]] and [docs/rules-guide.md](https://github.com/TunedChaos/locaility/blob/main/docs/rules-guide.md).

## llm-use

```sh
llm-use up                       # backends plus gateway; prints the URL agents use
llm-use status                   # slot and gateway snapshot
llm-use list                     # configured models and their slots
llm-use pick [TASK] [--optimize accuracy|speed|cost|balanced|eco] [--plan --explain --prompt --ctx --subtasks --allow-chain]  # pick model or multi-step strategy across healthy nodes/slots
llm-use plan-task [--task T --subtasks SPEC --allow-lan-stage --apply --release ID]  # dynamic GPU/CPU and multi-node placement
llm-use load MODEL               # load now, waits for an idle slot
llm-use unload MODEL             # unload once the slot is idle
llm-use top                      # interactive terminal UI across slots, models, and harnesses (--once for snapshot)
llm-use tui                      # alias for llm-use top
llm-use wait                     # block until a slot, queue, task, or node event
llm-use cancel REQUEST_ID [--reason R]  # cancel a queued prompt before dispatch (non-retryable 410)
llm-use abort TARGET [--reason R]       # stop an active generation by slot name or request_id
llm-use release TASK             # end one task's slot hold
llm-use run -- <cmd>             # heavy job wrapper: unloads models, captures logs
llm-use run --errors-only -- <cmd>   # print just the sliced failure tail
llm-use run --keep-loaded --notify-url URL --on-done CMD -- <cmd>
llm-use down                     # release every hold, unload, stop backends
llm-use gateway start            # gateway only
llm-use gateway stop             # gateway only
```

`llm-use wait` exits with code `124` on timeout. Task identity is carried with the `X-LOCAILITY-Task`, `X-LOCAILITY-Task-Pid`, `X-LOCAILITY-Task-Steps`, and `X-LOCAILITY-Task-Step` headers. See [[Events and Automation|Events-and-Automation]] and [docs/events.md](https://github.com/TunedChaos/locaility/blob/main/docs/events.md).

## llm-ask

```sh
llm-ask my-model "Summarize this file" -f notes.md   # answer only, no preamble
llm-ask --coordinator <URL|ID|auto|local> [--coordinator-fingerprint sha256:<64-hex>] my-model "Summarize this"
llm-ask auto --task TASK [--optimize accuracy|speed|cost|balanced|eco] [--urgency interactive|normal|background] [--node NODE] [--slot SLOT] [--strict-pin] [--plan --allow-chain] "draft the changelog"
llm-ask batch --subtask "code=coding:Implement parser" --subtask "docs=triage:Check README"   # concurrent multi-node fan-out
llm-ask chain ...                # sequential chained passes or concurrent topological DAG (id + depends_on)
llm-ask skip                     # record a deliberate cloud call (agent, tag, reason)
llm-ask cloud                    # record cloud token spend and escalations for net ROI
llm-ask usage --days 7           # local versus non-local ratio
llm-ask my-model --notify-url URL "Summarize this"   # per-request completion callback
```

Passes chain: each stage prints only the answer, so the next stage consumes it directly. `skip` is what makes the local share honest in `usage`.

## llm-find

```sh
llm-find status        # downloader state and quiet hours
llm-find installed     # registered models with capabilities and memory fit
llm-find caps          # capabilities the kit knows how to resolve
llm-find need CODE [--node NAME] # map a workload to capabilities and fitting candidates (local or remote worker)
llm-find challengers [--role R]  # external challengers (HF, Ollama, benchmarks) vs incumbents and local bench history
llm-find fit [MODEL_OR_REPO] [--weight-gib X] [--moe E:K] [--json] # 4-tier (gpu, hybrid, cpu, nvme) fleet fit matrix & curated catalog
llm-find harvest [MODEL] [--apply] [--remote] [--json] # dry-run or apply O(1)-memory local GGUF + registry facet/modality backfill
llm-find get ORG/REPO --capability vision [--node NAME]         # dry run: what would be downloaded and registered
llm-find get ORG/REPO --capability vision --download --now      # fetch now (after explicit user approval)
llm-find get ORG/REPO --capability vision --download --schedule # wait for quiet hours
llm-find repair-tools [--tool NAME] [--force] [--dry-run] [--yes] # rebuild 3d/video/tool venvs onto matched ROCm/CUDA/CPU PyTorch wheels without re-downloading HF snapshots
llm-find prune [--apply --yes]   # recommend or remove unused redundant model entries (keeps active/sole providers)
llm-find remove NAME   # drop a registered model
llm-find pending       # queued downloads
llm-find run-pending   # run the queue
```

Registration is followed by a gateway config reload, so new models are usable at once. Ranking and quiet-hour rules: [[Model Finder and Benchmarks|Model-Finder-and-Benchmarks]] and [docs/model-finder.md](https://github.com/TunedChaos/locaility/blob/main/docs/model-finder.md).

## The 24 MCP tools

`locaility-gateway mcp` (also reachable as `locaility-mcp`, with optional `--read-only`) exposes:

| Tool | Wraps |
|---|---|
| `locaility_status` | Gateway health: slots, queued, running, idle timeout, nodes. |
| `locaility_list` | Configured models with loaded state and slot. |
| `locaility_pick` | Best model and dynamic `auto` harness (`harness`, `harness_mode`, `harness_cmd_hint`) or multi-step strategy (`plan`, `prompt`, `min_context`, `allow_chain`, `subtasks`) across healthy nodes/slots. |
| `locaility_plan` | Dynamic per-subtask GPU/CPU and multi-node placement (`POST /admin/plan`, per-step `harness` + `harness_cmd_hint`, optional `apply` + `release`, LAN staging plans, and download-approval guardrails). |
| `locaility_profile` | Resolve or list per-model parameter profiles, bounds, per-model pricing, and `avoid_tasks` hints (`action`: `list` or `show`). |
| `locaility_run` | Heavy task wrapper, equivalent to `llm-use run`. |
| `locaility_ask` | One local pass or a concurrent multi-node `subtasks` DAG/batch (`node`, `slot`, `strict_pin`, `fail_fast`), equivalent to `llm-ask` and `llm-ask batch`. |
| `locaility_unload` | Unload a model or slot once idle, or immediately abort an active in-flight stream (`abort` slot name/UUID or `request_id` via `POST /admin/live/{target}/cancel`). |
| `locaility_skip` | Record deliberate cloud work. |
| `locaility_usage` | Local versus non-local usage report. |
| `locaility_log_errors` | Failure tail from a captured heavy-job log. |
| `locaility_wait` | Blocking wait (returns a structured timeout notice on expiry). |
| `locaility_need` | Workload to capabilities and fitting candidates (optional `node` for remote workers). |
| `locaility_find_get` | Dry-run plan or approved download and registration (optional `node`, pinned `revision`, and `allow_unverified_org`). |
| `locaility_challengers` | External challenger discovery vs installed incumbents and local bench scores. |
| `locaility_find_manage` | Finder status, installed inventory, capability catalog, pending downloads, local GGUF/registry facet harvesting (`harvest`), hardware-matched PyTorch tool venv repair (`repair_tools`), unused-model prune, and model removal (`apply` dry-run default). |
| `locaility_doctor` | Install health checks (`doctor`), live hardware `detect`, `version`, and `update_check`. |
| `locaility_config` | Progressive setup (`router_enabled`, `router_cost_profile`, `inspect_gguf_templates`, etc.), user preferences, profile overrides/sync, bandit router policy (`router_show` / `router_set`), and `/admin/reload` (`apply` dry-run default). |
| `locaility_service` | Background `locaility-gateway` and `locaility-node` user/system service units and `loginctl` linger inspection (`apply` dry-run default). |
| `locaility_harness` | Local coding harness catalog, hardware/third-party recommendations, companion 3D/DCC/CAD/game MCP tool bridges (`bridge_list`, `bridge_detect`, `bridge_wire`, `bridge_install`, `bridge_remove`, `bridge_dismiss`), dismissal memory (`dismiss_recommendation`), write-only `secret_ref` names, and interactive PTY installation (`install_start` gated by `PreToolUse` approval, `install_status`, `install_input` with blind `secret_ref`, `install_cancel`). |
| `locaility_node` | Secret-free distributed worker node CRUD, OpenSSH BatchMode provisioning, zero-downtime token rotation, and busy-safe updates (`apply` dry-run default). |
| `locaility_coordinator` | Read-only client coordinator status and discovered LAN/DNS/IT coordinator inventory (`action`: `status` or `list`; mutating trust actions fail closed). |
| `locaility_rules` | Agent platform rules, 5-platform native lifecycle hooks (`hooks_audit`), 7-platform MCP client visibility (`--acp`), and local harness selection/sync (`apply` dry-run default). |
| `locaility_telemetry` | Energy status/history, crash/OOM monitor forensics, git `review_packet`, `bench_history`, and empirical bandit `scorecards`. |

## Gateway HTTP API

Agents point at one base URL (bound to `127.0.0.1` by default). Errors use the OpenAI shape.

| Endpoint | Purpose |
|---|---|
| `POST /v1/chat/completions`, `/v1/completions`, `/v1/embeddings` | Queued, proxied, streaming passed through. |
| `POST /v1/images/generations`, `/v1/3d/generations`, `/v1/videos/generations`, `/v1/audio/transcriptions`, `/v1/audio/translations`, `/v1/audio/speech` | Strict Tier-1 modality-gated media generation and speech endpoints (JSON and binary-preserving `multipart/form-data` uploads, `.glb`/`.obj`/`.ply`/audio/video binary or `b64_json` replies). |
| `GET /v1/models` | All configured models, with loaded flag and slot. |
| `POST /v1/messages` | Anthropic shape; point `ANTHROPIC_BASE_URL` at the gateway. |
| `POST /v1/responses` | OpenAI Responses shape, same queue and usage path. |
| `GET /health` | Status, version, `api_version`, slots, queued, running, idle timeout, nodes. |
| `GET /admin/version` | Frozen contract versions (`api_version`, `config_schema_version`, `usage_db_schema_version`, `queue_db_schema_version`, `cli_contract_version`, `mcp_contract_version`). |
| `GET /admin/licenses` | Embedded project dual-license terms, active model required attributions (for example `"Built with Llama"`), configured model/harness licenses, upstream dataset/feed credits, and `ATTRIBUTIONS.md` / `DISCLAIMER.md` / `THIRD_PARTY_NOTICES.md`. |
| `GET /` | `307 Temporary Redirect` to `/dashboard`. |
| `GET /dashboard`, `/dashboard/{*path}`, `/dashboard/ws` | Embedded 6-view SvelteKit + DaisyUI v5 dashboard & Web Control Panel SPA and live WebSocket snapshot (including `control` execution locks and staged queue). |
| `GET /events`, `/events/ws` | Event stream for slots, queues, tasks, nodes. |
| `GET /admin/slots`, `/admin/nodes`, `/admin/queue`, `/admin/live`, `/admin/history` | State views (`GET /admin/live` includes `upcoming` queued prompts and crash-recovered `interrupted` prompts). |
| `GET /admin/resources`, `/admin/monitor`, `GET/POST /admin/energy`, `GET /admin/energy/sample` | Host reserve headroom and app-guard status, crash/OOM forensics samples and events, fleet + per-node power/UPS/surplus telemetry, user `$/kWh` tariff persistence, and `1 Hz` live benchmark power samples. |
| `POST /admin/nodes/discover`, `/admin/nodes/events` | Trigger node discovery (`static`/`file`/`env` + approved LAN paired workers) and ingest HMAC-signed worker lifecycle events. |
| `GET /admin/nodes/pairing`, `POST /admin/nodes/pairing/{id}/approve`, `POST /admin/nodes/pairing/{id}/reject`, `POST /admin/nodes/pairing/{id}/revoke` | List pending LAN worker join requests (`name_conflict`, `previously_revoked`, omitting SAS codes), paired workers, `revoked.json` tombstones, and `audit.jsonl` entries; verify 6-digit SAS code / Ed25519 fingerprint to seal `0600` credentials over ChaCha20-Poly1305; reject a pending request; or revoke a paired worker (`cancel` vs `drain` in-flight policy, Mode B session teardown, signed `/pair/revoke` notice, and persistent tombstone). |
| `GET /admin/coordinators`, `POST /admin/coordinators` | Inspect or update coordinator LAN advertising, discovered mDNS / unicast DNS SRV / IT JSON coordinator candidates, `0600` `client_coordinator.json` selection, TOFU and changed-key safety gates, editable trusted fallback order, forget, and reconnect. |
| `POST /admin/live/{target}/cancel` | Abort an actively generating request by `request_id` or `slot` name/UUID (`prompt_cancelled_by_user`, `do_not_resubmit: true`, `task.cancelled`, zero scorecard penalty; `409 request_superseded` if `expected_request_id` moved on). |
| `POST /admin/queue/{request_id}/cancel`, `POST /admin/queue/{request_id}/dismiss`, `POST /admin/queue/dismiss`, `POST /admin/queue/{request_id}/retry`, `POST /admin/queue/retry` | Cancel a queued prompt (`410` to client, `409` if already running), dismiss one or batch non-retrying crash-recovered interrupted entries (`409` while retrying), or force-retry single/batch incomplete crash-recovered prompts asynchronously. |
| `POST /admin/plan`, `POST /admin/plan/{task_id}/release` | Fleet-scale per-subtask GPU/CPU and `1..N` multi-node water-filling placement enforcing per-subtask tier floors, `<task_id>:<subtask_id>` hold pre-binding (`apply: true`), and temporary TTL leases. |
| `GET /admin/profiles`, `POST /admin/profiles` | Inspect resolved local and cloud per-model parameter profiles, or persist user `model_profiles` overrides to `config.json` with hot reload. |
| `POST /admin/nodes/{name}/stage` | Authenticated + HMAC-signed LAN model staging with streaming SHA-256 verification (never internet downloads). |
| `POST /admin/load`, `POST /admin/unload`, `POST /admin/reload` | Slot control and config reload. |
| `GET /admin/nodes/{name}/models`, `POST /admin/nodes/{name}/download/plan`, `POST /admin/nodes/{name}/download` | Remote worker inventory, dry-run download plan, and opt-in approved remote download. |
| `GET /admin/bench/speed`, `GET/POST /admin/bench/calibrate`, `POST /admin/bench/challenge`, `GET /admin/find/challengers`, `GET/POST /admin/find/fit`, `POST /admin/router/decide`, `GET /admin/router/radar`, `POST /admin/router/radar/probe` | Latest stored `speed_benchmarks` rows, multi-node x 4-tier (`gpu`, `hybrid`, `cpu`, `nvme`) calibration matrix and physics prior seeding, ascending smallest-to-largest quick-bench tournament, Pareto/tier-gap challenger discovery, dry-run 4-tier fleet fit evaluation, dry-run prompt routing decision explanation, and automated challenger radar plus cooperative idle micro-calibration probes. |
| `GET /admin/usage`, `POST /admin/usage/skip`, `POST /admin/usage/cloud` | Usage report (transparent ROI breakdown: first-pass vs retry churn vs escalations), skip records, and cloud spend records. |
| `GET /admin/webhooks`, `POST /admin/webhooks`, `DELETE /admin/webhooks/{id}` | List, register, and remove runtime event webhooks (subject to `gateway.webhook_allowed_hosts`). |
| `POST /admin/tasks/{id}/hold`, `POST /admin/tasks/{id}/release`, `POST /admin/tasks/{id}/heartbeat`, `POST /admin/tasks/release-all` | Task hold control (explicit idle-slot hold, release, heartbeat, release-all). |
| `GET /admin/control/state`, `POST /admin/control/config`, `GET /admin/control/db`, `POST /admin/control/db`, `POST /admin/control/staged/{id}/cancel`, `POST /admin/control/backups/restore` | Dashboard control-plane state, dry-run leaf diff & `409 execution_in_progress` / `stage_when_idle` config updates, host-privileged SQLite status/backup/compact/reset (with optional signed worker `/control/db` fan-out), staged mutation cancel, and backup restore. |
| `POST /admin/control/nodes`, `GET /admin/control/models`, `POST /admin/control/models`, `GET /admin/control/system`, `POST /admin/control/system` | Secret-free node & SSH lifecycle, model inventory/finder/confirmed downloads/lock-guarded prune, and host-privileged (`403 control_host_forbidden`) rules, 5-platform lifecycle hooks, 7-platform MCP client configs, harnesses, services, and doctor checks. |
| `GET /admin/nodes/{name}/control/state`, `POST /admin/nodes/{name}/control/config`, `POST /admin/nodes/{name}/control/backups/restore`, `GET /admin/nodes/{name}/control/models`, `POST /admin/nodes/{name}/control/models`, `GET /admin/nodes/{name}/control/system`, `POST /admin/nodes/{name}/control/service/restart` | HMAC-signed remote worker control proxy (scrubbed worker config state, leaf diff, per-node `409` / `stage_when_idle` apply & backup restore, worker model prune/remove, worker doctor/service diagnostics, and 1-click BatchMode SSH `locaility-node` service restart). |

Optional headers: `X-LOCAILITY-Agent`, `X-LOCAILITY-Bridge`, `X-LOCAILITY-Prompt-Id` (zero-token prompt UUID for crash-recovery retry deduplication; also accepts `Idempotency-Key`), `X-LOCAILITY-Tag`, `X-LOCAILITY-Session` (explicit KV-prefix affinity key), `X-LOCAILITY-Urgency` (`interactive`, `normal`, or `background`), `X-LOCAILITY-Optimize` (`accuracy`, `speed`, `cost`, `balanced`, or `eco`), `X-LOCAILITY-Retry` (`1` or `true` for 1-tier step-up on retry), `X-LOCAILITY-Max-Latency-Ms`, `X-LOCAILITY-Profile` (`off` or `<posture>[:<policy>]`), `X-LOCAILITY-Loop-Guard` (`off` to bypass `gateway.loop_guard` for a single request), `X-LOCAILITY-Task-Kind`, `X-LOCAILITY-Task`, `X-LOCAILITY-Task-Pid`, `X-LOCAILITY-Task-Steps`, `X-LOCAILITY-Task-Step`, and `X-LOCAILITY-API-Version: 1` (optional `/admin/*` contract pin; unsupported values return `400 unsupported_api_version`). Response headers add `X-LOCAILITY-Slot`, `X-LOCAILITY-Queue-Ms`, `X-LOCAILITY-Profile` (applied pattern, posture, policy, and injected fields), `X-LOCAILITY-Route` (`single-slot`, `weighted`, `adaptive`, `affinity`, or `pool-overflow`), optional `X-LOCAILITY-Pool` and `X-LOCAILITY-Resolved-Model`, `X-LOCAILITY-Failover`, and `X-LOCAILITY-API-Version: 1` on `/admin/*`. `llm-use list`, `llm-use status`, and `llm-use top` also display configured virtual pools, slot EWMA `tok/s` and predicted wait times, and load-balancing counters. Admin routes require `Authorization: Bearer <token>` when the env var named by `gateway.admin_token_env` (default `LOCAILITY_ADMIN_TOKEN`) is set.

Full contract, status codes, queue and swap rules, and SQLite schema: [docs/gateway-spec.md](https://github.com/TunedChaos/locaility/blob/main/docs/gateway-spec.md), [docs/interface-contract.json](https://github.com/TunedChaos/locaility/blob/main/docs/interface-contract.json), and [docs/migrations.md](https://github.com/TunedChaos/locaility/blob/main/docs/migrations.md). Live content, charts, and ROI: [docs/dashboard.md](https://github.com/TunedChaos/locaility/blob/main/docs/dashboard.md) and [[Dashboard, ROI, and Energy|Dashboard-ROI-and-Energy]]. Node health and failover: [[Multi-Node and Distributed|Multi-Node-and-Distributed]].
