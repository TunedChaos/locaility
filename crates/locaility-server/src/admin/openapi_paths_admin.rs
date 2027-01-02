// crates/locaility-server/src/admin/openapi_paths_admin.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenAPI 3.1.0 path specifications for all 55 frozen `/admin/*` endpoints in
//! `docs/interface-contract.json`.

use serde_json::{json, Map, Value};

struct AdminOpSpec {
    path: &'static str,
    method: &'static str,
    tag: &'static str,
    summary: &'static str,
    description: &'static str,
    has_body: bool,
}

const ADMIN_OPS: &[AdminOpSpec] = &[
    // Slots & Nodes
    AdminOpSpec {
        path: "/admin/slots",
        method: "get",
        tag: "Slots & Nodes",
        summary: "List configured slots with UUIDs, loaded models, and EWMA telemetry",
        description: "Returns all local and remote worker slots ordered with `local-*` then `worker-*` first, including `uuid`, `node_uuid`, `memory_gib`, `state`, `in_flight`, and rolling EWMA throughput.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/load",
        method: "post",
        tag: "Slots & Nodes",
        summary: "Load a model into an auto-selected or targeted slot",
        description: "Loads `model` into `slot` (accepting either slot name or slot UUID, or automatic placement when `slot` is omitted) once idle.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/unload",
        method: "post",
        tag: "Slots & Nodes",
        summary: "Unload a slot, model, or all idle slots",
        description: "Unloads by `slot` (name or UUID), `model`, or `all: true`. Pass `cooperative: true` to skip slots held or actively used by other tasks.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/reload",
        method: "post",
        tag: "Slots & Nodes",
        summary: "Hot-reload config.json from disk",
        description: "Re-reads the on-disk configuration, syncs models, pools, router, load-balancer, discovery, and node health state, and reports any fields requiring restart.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/nodes",
        method: "get",
        tag: "Slots & Nodes",
        summary: "Inspect local host and remote worker fleet topology",
        description: "Returns the `host` coordinator summary (`uuid`, hardware, slots, energy, scorecards) plus all remote `nodes` ordered with `worker-*` first.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/nodes/discover",
        method: "post",
        tag: "Slots & Nodes",
        summary: "Trigger an immediate node discovery and seed health pass",
        description: "Merges nodes from the configured `discovery` source and probes configured seed URLs.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/nodes/events",
        method: "post",
        tag: "Slots & Nodes",
        summary: "Worker-to-coordinator signed lifecycle event intake",
        description: "Receives HMAC-signed lifecycle event batches pushed by `locaility-node` workers.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/nodes/{name}/models",
        method: "get",
        tag: "Slots & Nodes",
        summary: "List models cached on a remote worker node",
        description: "Queries a remote worker node for its local GGUF/HF model inventory and disk availability.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/nodes/{name}/download/plan",
        method: "post",
        tag: "Slots & Nodes",
        summary: "Dry-run a model download plan for a remote worker",
        description: "Computes quantization fit, required bytes, and free disk checks on worker `{name}` without downloading.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/nodes/{name}/download",
        method: "post",
        tag: "Slots & Nodes",
        summary: "Trigger an opt-in model download on a remote worker",
        description: "Starts or tracks a model download on worker `{name}` (requires `--allow-downloads` on the worker).",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/nodes/{name}/stage",
        method: "post",
        tag: "Slots & Nodes",
        summary: "Stream-stage a local model over LAN to a remote worker",
        description: "Transfers a verified local model artifact from the coordinator to worker `{name}` over signed HTTP.",
        has_body: true,
    },
    // Queue, Tasks & Placement
    AdminOpSpec {
        path: "/admin/live",
        method: "get",
        tag: "Queue, Tasks & Placement",
        summary: "Live active prompt/output streams and upcoming queued prompts",
        description: "Returns live per-slot generation telemetry and queued items (prompt text follows `dashboard.live_content` privacy settings).",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/live/{target}/cancel",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Abort an active in-flight generation by request_id or slot",
        description: "Drops the upstream backend connection for active `request_id` or `slot` (optional `{\"reason\", \"expected_request_id\"}`), emits `task.cancelled` (`do_not_resubmit: true`) without marking the worker node down or penalizing model scorecards.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/queue",
        method: "get",
        tag: "Queue, Tasks & Placement",
        summary: "Per-model FIFO queue depths, task holds, pools, and LB counters",
        description: "Returns waiting/in-flight counts per model, reserve waiters, virtual pools, active task holds, and adaptive load-balancer statistics.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/queue/dismiss",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Batch-dismiss selected or all crash-recovered interrupted prompts",
        description: "Atomically deletes selected (`{\"request_ids\": [...]}`) or all (`{\"all\": true}`) non-retrying crash-recovered entries and reports `skipped_retrying`.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/queue/retry",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Batch-retry selected or all incomplete crash-recovered prompts",
        description: "Claims eligible incomplete entries into `retrying` and replays them asynchronously (`{\"request_ids\": [...]}` or `{\"all_incomplete\": true}`, optional `\"model\"` override).",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/queue/{request_id}/cancel",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Cancel a queued request before dispatch",
        description: "Atomically cancels queued `request_id` (returning 410 to the caller with `X-LOCAILITY-Do-Not-Retry: true`, or 409 if already running).",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/queue/{request_id}/dismiss",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Dismiss one crash-recovered interrupted prompt",
        description: "Removes a crash-recovered entry from the queue store (`409 prompt_retrying` if currently retrying).",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/queue/{request_id}/retry",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Force-retry one incomplete crash-recovered prompt",
        description: "Claims an incomplete crash-recovered prompt into `retrying`, optionally overrides `\"model\"` (such as `\"auto\"`), replays it asynchronously through the gateway, and stores bounded `retry_output` on completion.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/tasks/{id}/hold",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Claim or extend a persistent task slot hold",
        description: "Reserves a slot for task `{id}` across multi-step agent turns.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/tasks/{id}/heartbeat",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Refresh heartbeat timestamp on an active task hold",
        description: "Keeps a remote or long-running task hold `{id}` alive past `task_heartbeat_expiry_s`.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/tasks/{id}/release",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Release a specific task's slot hold",
        description: "Frees the slot claimed by task `{id}` so other tasks can place into it.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/tasks/release-all",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Release all active task holds",
        description: "Clears every persistent task hold across the scheduler.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/plan",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Compute or apply multi-subtask fleet placement",
        description: "Computes parallel slot/node placement across subtasks and optionally acquires lease holds (`apply: true`).",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/plan/{task_id}/release",
        method: "post",
        tag: "Queue, Tasks & Placement",
        summary: "Release a placement lease by batch task ID",
        description: "Releases all slot leases acquired by `POST /admin/plan` for `{task_id}`.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/resources",
        method: "get",
        tag: "Queue, Tasks & Placement",
        summary: "Live RAM, VRAM, reserve preset, and desktop app-guard state",
        description: "Reports host memory headroom, active reserve preset (`dedicated`, `shared`, `light`), and detected heavy foreground applications.",
        has_body: false,
    },
    // Router, Models & Benchmarks
    AdminOpSpec {
        path: "/admin/version",
        method: "get",
        tag: "Router, Models & Benchmarks",
        summary: "Gateway and frozen v1 interface contract versions",
        description: "Returns kit version and all frozen contract version numbers (`config`, `usage_db`, `queue_db`, `admin_api`, `cli`, `mcp`).",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/router/decide",
        method: "post",
        tag: "Router, Models & Benchmarks",
        summary: "Explain a bandit right-sizing routing decision",
        description: "Evaluates candidate local/worker arms and cloud fallback expected cost for a prompt/task/urgency without executing inference.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/router/radar",
        method: "get",
        tag: "Router, Models & Benchmarks",
        summary: "Inspect automated challenger radar and pain signals",
        description: "Returns idle micro-calibration status, escalation pain signals, and top Hugging Face / registry challenger recommendations.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/router/radar/probe",
        method: "post",
        tag: "Router, Models & Benchmarks",
        summary: "Trigger an immediate micro-calibration probe",
        description: "Runs a bounded non-disruptive calibration probe to seed or refine bandit posteriors.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/find/challengers",
        method: "get",
        tag: "Router, Models & Benchmarks",
        summary: "Rank Pareto-optimal model challengers for fleet hardware",
        description: "Scores candidate open-weight models against current incumbents, slot budgets, and empirical benchmarks.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/find/fit",
        method: "get",
        tag: "Router, Models & Benchmarks",
        summary: "Get 4-tier fleet fit matrix (GPU, Hybrid, CPU, NVMe)",
        description: "Evaluates installed and candidate models across GPU, Hybrid GPU+RAM, pure CPU, and NVMe streaming tiers.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/find/fit",
        method: "post",
        tag: "Router, Models & Benchmarks",
        summary: "Evaluate custom model specs against 4-tier fleet fit",
        description: "Computes 4-tier memory, bandwidth, and tok/s estimates for caller-supplied model parameters or HF repos.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/profiles",
        method: "get",
        tag: "Router, Models & Benchmarks",
        summary: "List resolved per-model parameter profiles and active posture",
        description: "Returns active `profile_posture` (`eco`, `balanced`, `quality`), resolved local model profiles, and registry metadata.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/profiles",
        method: "post",
        tag: "Router, Models & Benchmarks",
        summary: "Update profile posture, model profile overrides, or registry sync",
        description: "Applies posture changes, per-model sampling/token overrides, or community profile bundle refreshes.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/bench/speed",
        method: "get",
        tag: "Router, Models & Benchmarks",
        summary: "List recorded prefill and decode throughput benchmarks",
        description: "Returns `speed_benchmarks` rows (`pp_tok_s`, `tg_tok_s`, `ttft_ms`) across models, devices, and backends.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/bench/calibrate",
        method: "get",
        tag: "Router, Models & Benchmarks",
        summary: "Inspect empirical bandit scorecards and calibration status",
        description: "Returns per-node, per-tier Beta posteriors (`alpha`, `beta`), EWMA tok/s, Wh, and calibration history.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/bench/calibrate",
        method: "post",
        tag: "Router, Models & Benchmarks",
        summary: "Run fleet scorecard calibration suite",
        description: "Executes deterministic verification tasks to update empirical model/tier scorecards.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/bench/challenge",
        method: "post",
        tag: "Router, Models & Benchmarks",
        summary: "Run head-to-head A/B quick-bench between incumbent and challenger",
        description: "Benchmarks challenger vs incumbent on role verification tasks and optionally promotes the winner.",
        has_body: true,
    },
    // Telemetry & Energy
    AdminOpSpec {
        path: "/admin/usage",
        method: "get",
        tag: "Telemetry & Energy",
        summary: "Aggregate local vs cloud usage, warm-hit rate, and ROI savings",
        description: "Summarizes local completions, cloud escalations, skips, token totals, power cost, and estimated net USD saved.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/usage/skip",
        method: "post",
        tag: "Telemetry & Energy",
        summary: "Record an intentional local-model skip event",
        description: "Logs why an agent bypassed local inference (`trivial`, `live-call`, `voice`, `current-facts`, `model-unavailable`, `other`).",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/usage/cloud",
        method: "post",
        tag: "Telemetry & Energy",
        summary: "Record external cloud model token usage for ROI accounting",
        description: "Appends cloud prompt/completion/cached token usage and escalation reason to `cloud_usage`.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/history",
        method: "get",
        tag: "Telemetry & Energy",
        summary: "Time-series analytics buckets across 1m..30d ranges",
        description: "Returns bucketed local/cloud share, net savings, queue load, effort/retries, routing sources, and per-model tok/s.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/monitor",
        method: "get",
        tag: "Telemetry & Energy",
        summary: "System RAM, VRAM, swap, and top-process forensics timeline",
        description: "Queries `monitor_samples` and OOM/pressure `monitor_events` for host resource forensics.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/energy",
        method: "get",
        tag: "Telemetry & Energy",
        summary: "Fleet GPU, CPU, wall-power, generation, and UPS energy report",
        description: "Returns live power draw, cumulative Wh/kWh, utility cost, solar/generation offset, and USB HID / NUT / UPower UPS status.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/energy",
        method: "post",
        tag: "Telemetry & Energy",
        summary: "Update energy utility rates or UPS protection thresholds",
        description: "Updates hot-reloadable `energy` configuration (`cost_per_kwh`, `currency`, `tare_w`, battery policy).",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/energy/sample",
        method: "get",
        tag: "Telemetry & Energy",
        summary: "Read an immediate live power and UPS sensor sample",
        description: "Polls local GPU, CPU RAPL, and UPS sensors for an instantaneous watt reading.",
        has_body: false,
    },
    // Control Plane & Webhooks
    AdminOpSpec {
        path: "/admin/control/state",
        method: "get",
        tag: "Control Plane & Webhooks",
        summary: "Read scrubbed config, field mutability tiers, locks, and backups",
        description: "Returns secret-scrubbed `config.json`, progressive setup options, preferences, active execution locks, staged actions, and config backups.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/control/config",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Validate, dry-run, apply, or stage a typed config patch",
        description: "Applies dotted-path patches, setup options, and preferences with schema validation, automatic backup, and `stage_when_idle` support.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/control/staged/{id}/cancel",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Cancel a pending staged idle mutation",
        description: "Cancels staged control action `{id}` before an idle window executes it.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/control/backups/restore",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Restore a timestamped config.json backup",
        description: "Validates and restores a named backup snapshot from the state directory.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/control/db",
        method: "get",
        tag: "Control Plane & Webhooks",
        summary: "Inspect SQLite telemetry and queue database sizes and retention",
        description: "Reports `locaility.db` and `queue.db` page stats, row counts, and active retention tiers.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/control/db",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Run non-destructive SQLite compaction, rollup, or integrity check",
        description: "Executes database maintenance (`compact`, `prune_retention`, `integrity_check`).",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/control/models",
        method: "get",
        tag: "Control Plane & Webhooks",
        summary: "Inspect installed models, prune candidates, and active downloads",
        description: "Returns detailed model inventory, scorecard-aware prune recommendations, and download jobs.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/control/models",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Download, register, remove, or prune models via Control Plane",
        description: "Executes model lifecycle actions (`download`, `remove`, `prune`) with dry-run support.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/control/nodes",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Provision, edit, drain, rotate token, update, or remove worker nodes",
        description: "Executes coordinator worker lifecycle operations (including BatchMode SSH provisioning and 3-step zero-downtime token rotation).",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/control/system",
        method: "get",
        tag: "Control Plane & Webhooks",
        summary: "Inspect doctor checks, rules/hooks audit, harnesses, and services",
        description: "Returns `locaility doctor`, agent rules & lifecycle hooks audit, coding harnesses, and OS service unit status.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/control/system",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Manage rules, lifecycle hooks, MCP wiring, harnesses, and services",
        description: "Runs sanctioned system control actions (`rules_install`, `hooks_install`, `mcp_install`, `service_restart`, `harness_test_drive`).",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/nodes/{name}/control/state",
        method: "get",
        tag: "Control Plane & Webhooks",
        summary: "Read scrubbed config, locks, and backups from remote worker `{name}`",
        description: "Proxies a signed `/control/state` inspection to worker `{name}` with worker identity verification.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/nodes/{name}/control/config",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Validate, apply, or stage config changes on remote worker `{name}`",
        description: "Proxies a signed `/control/config` patch to worker `{name}` (host-privilege paths gated by `--allow-remote-host-priv`).",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/nodes/{name}/control/backups/restore",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Restore a config backup on remote worker `{name}`",
        description: "Proxies a signed backup restore request to worker `{name}`.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/nodes/{name}/control/models",
        method: "get",
        tag: "Control Plane & Webhooks",
        summary: "Inspect model inventory and prune candidates on worker `{name}`",
        description: "Proxies a signed `/control/models` query to remote worker `{name}`.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/nodes/{name}/control/models",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Manage or prune models on remote worker `{name}`",
        description: "Proxies a signed model management operation to remote worker `{name}`.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/nodes/{name}/control/system",
        method: "get",
        tag: "Control Plane & Webhooks",
        summary: "Inspect system health, runtime, and service state on worker `{name}`",
        description: "Proxies a signed `/control/system` inspection to remote worker `{name}`.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/nodes/{name}/control/service/restart",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Restart `locaility-node` service on remote worker `{name}`",
        description: "Triggers a safe worker service restart over SSH or signed control channel when idle.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/coordinators",
        method: "get",
        tag: "Slots & Nodes",
        summary: "Inspect coordinator LAN advertisement, discovered coordinators, and client selection",
        description: "Returns local coordinator identity/advertising state, discovered LAN/DNS/IT coordinators with RTT and trust status, active client coordinator selection, and trusted fallback order.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/coordinators",
        method: "post",
        tag: "Slots & Nodes",
        summary: "Select, pin, reorder fallbacks, forget, reconnect, or advertise coordinator",
        description: "Executes coordinator discovery and client selection actions (`select`, `set_fallbacks`, `forget`, `reconnect`, `advertise`) with Ed25519 fingerprint pin verification.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/webhooks",
        method: "get",
        tag: "Control Plane & Webhooks",
        summary: "List configured and runtime outbound event webhooks",
        description: "Returns active webhook subscriptions (secret env values are never echoed).",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/webhooks",
        method: "post",
        tag: "Control Plane & Webhooks",
        summary: "Register a runtime outbound event webhook",
        description: "Adds an outbound webhook receiver validated against `gateway.webhook_allowed_hosts`.",
        has_body: true,
    },
    AdminOpSpec {
        path: "/admin/webhooks/{id}",
        method: "delete",
        tag: "Control Plane & Webhooks",
        summary: "Remove a runtime outbound webhook by ID",
        description: "Deletes runtime webhook subscription `{id}`.",
        has_body: false,
    },
    AdminOpSpec {
        path: "/admin/licenses",
        method: "get",
        tag: "Control Plane & Webhooks",
        summary: "Inspect LocAIlity license notices, model attributions, and harness terms",
        description: "Returns LocAIlity dual-license metadata, active model required attributions (such as Built with Llama), installed harness terms, upstream dataset credits, liability disclaimers, and compiled third-party notices.",
        has_body: false,
    },
];

fn extract_path_params(path: &str) -> Vec<Value> {
    let mut params = vec![json!({ "$ref": "#/components/parameters/XLocailityApiVersion" })];
    for seg in path.split('/') {
        if let Some(inner) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            params.push(json!({
                "name": inner,
                "in": "path",
                "required": true,
                "schema": { "type": "string" },
                "description": format!("Target `{inner}` identifier.")
            }));
        }
    }
    params
}

pub(super) fn insert_admin_paths(paths: &mut Map<String, Value>) {
    for op in ADMIN_OPS {
        let entry = paths
            .entry(op.path.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(obj) = entry.as_object_mut() else {
            continue;
        };
        let mut method_obj = json!({
            "tags": [op.tag],
            "summary": op.summary,
            "description": op.description,
            "security": [{ "AdminBearerAuth": [] }],
            "parameters": extract_path_params(op.path),
            "responses": {
                "200": { "description": "JSON response payload." },
                "401": {
                    "description": "Missing or invalid admin bearer token.",
                    "content": { "application/json": { "schema": { "$ref": "#/components/schemas/GatewayError" } } }
                }
            }
        });
        if op.has_body {
            method_obj["requestBody"] = json!({
                "required": false,
                "content": {
                    "application/json": {
                        "schema": { "type": "object" }
                    }
                }
            });
        }
        obj.insert(op.method.to_string(), method_obj);
    }
}
