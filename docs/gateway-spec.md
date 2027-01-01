# Gateway specification

Status: version 0.9 (frozen v1 public interface contract in `docs/interface-contract.json`; upgrade paths in `docs/migrations.md`). The gateway is the standalone Rust single binary (`locaility-gateway`, tokio and axum, rusqlite with bundled SQLite in WAL mode) in `gateway/`, which implements this spec in full and is verified by the Rust black-box integration suite in `gateway/tests/`.

### Distribution

LocAIlity ships signed prebuilt release binaries (Linux `x86_64`/`aarch64`, macOS `arm64`, Windows `x86_64`) with `SHA256SUMS`, SLSA build-provenance attestations, and a release-rendered Homebrew formula (`locaility.rb` generated from `packaging/homebrew/locaility.rb` and `SHA256SUMS`), installed via `scripts/install.sh`, `scripts/install.ps1`, or Homebrew (zero Rust, Node.js, or Python toolchain needed for binary installs). Building from source remains a first-class option via `scripts/install.sh --from-source` or `locaility install --from-source` (`cargo build --release --locked` under nice with capped jobs; minimum Rust version comes from `rust-version` in `gateway/Cargo.toml`, and `gateway/build.rs` uses Node.js 20+ / `npm` at compile time to bundle the embedded SvelteKit `dashboard/`). The binary manages supported local runtimes directly (`gateway/src/runtime/`), with `LOCAILITY_RUNTIME_HOOK` available as an optional override hook. (The legacy Python backup gateway was removed in 0.7.2; `v0.7.0` is the final release that included it.)

## 1. Why this exists

Agents on one machine all want "the local model". Without coordination, two agents can load two large models at once and exhaust VRAM, or one agent can swap out the model another agent is in the middle of using. The gateway is the one local endpoint every agent points at. It:

- exposes a single OpenAI-compatible base URL for all configured models,
- keeps loaded models within the configured slot budget (see section 5),
- queues requests per model in FIFO order and caps concurrency per slot,
- swaps models only when a slot is idle, so in-flight work is never cut off,
- logs every local request (and agent-reported non-local work) for the local versus non-local usage report.

### Prior art

- llama-swap (Go, MIT): a proxy that hot-swaps llama.cpp and other OpenAI-compatible servers on demand. It supports groups of models that run together, a TTL for unloading, queues requests that conflict with an in-progress swap, has per-model and global concurrency caps (requests over a cap are rejected at admission), and records request metrics in its web UI. It is the closest prior art and a good choice if you only need swapping.
- LiteLLM proxy (Python): an API gateway in front of many providers. For local backends it forwards to an already running server; it offers per-deployment max_parallel_requests (full slots return 429 rather than waiting) and keeps spend logs in a database, PostgreSQL in the standard persistent setup. It does not start, stop, or swap local model processes.

What this gateway adds for the kit: slot budgets that come from the install-time capacity planner, a true wait queue (FIFO per model, with a timeout) instead of rejecting at the cap, swap decisions that never evict a model that still has queued or in-flight work, local versus non-local usage accounting that matches the kit's rules (including "skip" records for work the agent chose to send to a cloud model), and a single local file database with no server to run. If you already use llama-swap or LiteLLM, you can point the kit's agents at them instead; the gateway is optional.

## 2. Terms

- Model: an entry in config "models", addressed by its name in the request "model" field.
- Slot: a unit of capacity from config "slots" (memory budget, concurrency cap, tensor parallel size). A slot holds at most one model at a time.
- Backend: the runtime process that actually serves a model (llama-server router, vLLM, SGLang, MLX, or a static URL).
- Controller: the part of the gateway that loads and unloads models on backends.
- Task: a unit of agent work the client identifies with the X-LOCAILITY-Task header. A task can claim a slot for its whole run (see Task holds in section 5).
- Task hold: the persistent claim a task has on a slot, stored in the task_holds table so it survives requests, restarts, and crashes (see Task holds in section 5).

## 3. HTTP API

All bodies are JSON unless noted. The gateway binds to 127.0.0.1 by default. Errors use the OpenAI shape: {"error": {"message": str, "type": str, "code": str}}.

### 3.1 OpenAI-compatible (proxied)

| Method | Path | Notes |
|---|---|---|
| POST | /v1/chat/completions | Queued and proxied. "stream": true is passed through as server-sent events without buffering. |
| POST | /v1/completions | Same as above. |
| POST | /v1/embeddings | Same as above. |
| POST | /v1/images/generations | OpenAI-compatible image generation (`Modality::ImageOut`, strict Tier-1 modality gate). Routes `auto` or named models to managed `sdcpp` (`stable-diffusion.cpp`) slots or per-model OpenAI-compatible HTTP endpoints (ComfyUI/Forge/Ollama shims). |
| POST | /v1/3d/generations | Additive 3D mesh generation (`Modality::Mesh3dOut`, strict Tier-1 modality gate). Accepts `application/json` text-to-3D prompts or binary-preserving `multipart/form-data` image-to-3D uploads (Stable Fast 3D, TripoSR, Trellis, Hunyuan3D) and returns `model/gltf-binary` (`.glb`), `.obj`, `.ply`, or JSON `b64_json`. |
| POST | /v1/videos/generations | Additive video clip synthesis (`Modality::VideoOut`, strict Tier-1 modality gate). Accepts `application/json` text-to-video prompts or `multipart/form-data` image-to-video uploads (LTX-Video, Wan2.1, HunyuanVideo). |
| POST | /v1/audio/transcriptions | OpenAI-compatible speech-to-text (`Modality::AudioIn`, strict Tier-1 modality gate). Accepts binary `multipart/form-data` uploads (rewriting `model=auto` without altering audio bytes) and JSON bodies; routes to managed `whispercpp` (`whisper.cpp`) slots or external STT servers. |
| POST | /v1/audio/translations | Same queue, `multipart/form-data`, and `Modality::AudioIn` gate as `/v1/audio/transcriptions`. |
| POST | /v1/audio/speech | OpenAI-compatible text-to-speech (`Modality::AudioOut`, strict Tier-1 modality gate); routes `auto` or named models to managed `piper` C++/ONNX slots (`__tts-serve` returning `audio/wav` or `audio/pcm`) or external TTS servers with exact backend `Content-Type` preserved. |
| GET | /v1/models | Lists configured models (not only loaded ones): {"object": "list", "data": [{"id", "object": "model", "owned_by": "local", "loaded": bool, "slot": str or null}]}. |

### 3.1b Anthropic and Responses APIs

| Method | Path | Notes |
|---|---|---|
| POST | /v1/messages | Anthropic Messages API shape, translated to the same queued backend call. Harnesses can point ANTHROPIC_BASE_URL at the gateway base URL. Streaming and non-streaming; usage is recorded like any other proxied request. |
| POST | /v1/responses | OpenAI Responses API shape, same queue and usage path. |

Protocol translation feature matrix (both adapters translate onto OpenAI-compatible `/v1/chat/completions` backends):

| Feature | `/v1/messages` (Anthropic) | `/v1/responses` (OpenAI Responses) |
|---|---|---|
| Text messages & system / developer prompts | Supported (string or text-block arrays; `system` prepended as system role) | Supported (`instructions` and `developer` role mapped to system; string or `input_text` arrays) |
| Streaming SSE | Supported (`message_start`, `content_block_start/delta/stop`, `message_delta`, `message_stop`) | Supported (`response.created`, `output_item.added/done`, `output_text.delta/done`, `function_call_arguments.delta/done`, `reasoning_summary_text.delta/done`, `response.completed` / `response.incomplete`) |
| Single & parallel tool calls | Supported (buffered and streaming, including interleaved parallel `tool_calls` deltas, empty/partial argument chunks, and `disable_parallel_tool_use`) | Supported (buffered and streaming, including consecutive `function_call` replay merging and `parallel_tool_calls`) |
| Multi-turn tool results | Supported (`assistant` text + `tool_use` merged into one message; `tool_result` emitted as `tool` messages before follow-up `user` text) | Supported (`function_call_output` accepts strings, part arrays, or JSON objects) |
| Malformed / empty tool arguments | Empty args become `{}`; malformed JSON preserved in `{"_raw": ..., "_parse_error": true}` instead of crashing | Empty args normalized to `"{}"`; non-empty strings (including malformed JSON) passed verbatim for client inspection |
| Structured outputs | Supported (`response_format`, `output_config.format`, `output_format` for `json_schema` and `json_object`) | Supported (`text.format` and `response_format` for `json_schema` and `json_object`) |
| Extended thinking / reasoning blocks | Supported outbound (`reasoning_content` / `reasoning` -> `thinking` blocks buffered and streaming); inbound `thinking` / `redacted_thinking` blocks and foreign signatures stripped safely | Supported outbound (`reasoning_content` / `reasoning` -> `reasoning` output items buffered and streaming); inbound `reasoning.effort` forwarded as `reasoning_effort`, opaque encrypted items stripped safely |
| Stop reasons & incomplete status | Mapped (`end_turn`, `max_tokens`, `tool_use` forced when tool calls emitted, `refusal`, `stop_sequence`) | Mapped (`completed`, `incomplete` with `max_output_tokens` or `content_filter`) |
| Usage & prompt cache accounting | Supported (`input_tokens`, `output_tokens`, `cache_read_input_tokens` from `prompt_tokens_details.cached_tokens`, `cached_tokens`, or llama.cpp `timings.cache_n`) | Supported (`input_tokens`, `output_tokens`, `total_tokens`, `input_tokens_details.cached_tokens`) |
| Upstream non-2xx errors & client disconnects | Propagated in Anthropic `{"type":"error","error":{...}}` envelope; disconnects abort upstream, release slot concurrency, and release active task holds | Propagated in OpenAI `{"error":{...}}` envelope; disconnects abort upstream, release slot concurrency, and release active task holds |
| Unsupported (pass-through or rejected cleanly) | Binary image/PDF document blocks, prompt-cache write creation (`cache_control` metadata tolerated but ignored), Anthropic server-side built-in tools (web search, code execution, computer use), `/v1/messages/count_tokens`, Message Batches API | Binary image/file input parts, server-side stateful `previous_response_id` / `store` persistence, built-in hosted tools (`web_search_preview`, `file_search`, `computer_use`, `code_interpreter`), background polling (`GET /v1/responses/{id}`) |

Secret guard: before a request is queued or proxied, the gateway scans the body for secret-looking material (API keys, tokens, private key blocks). gateway.secret_guard controls the mode: "redact" (default, replaces detections and records the count), "block" (400 secret_detected, naming the detected kinds only, never the secret bytes), or "off".

Thought signature sanitization: before a request is queued or proxied, the gateway strips foreign provider reasoning and thought signature material (opaque blobs such as thought_signature, encrypted_content, and encrypted_reasoning fields, plus Anthropic thinking/redacted_thinking blocks and Responses reasoning items in native protocol bodies) so local backends never receive provider blobs they cannot verify or replay. Plain text, thinking and summary text, and tool call structures are preserved. gateway.sanitize_thought_signatures (default true) disables this when set to false. Client guidance: when switching providers, API keys, or orchestrators mid-conversation, keep gateway.sanitize_thought_signatures enabled when routing through LocAIlity, or strip provider-bound reasoning signatures in the client before replaying conversation history to a different provider.

Request headers the gateway reads (all optional):

- X-LOCAILITY-Agent: agent name for usage logging. Falls back to the body "user" field, then "unknown".
- X-LOCAILITY-Tag: free-form task tag for usage logging (for example "draft" or "review").
- X-LOCAILITY-Task: task id that claims a slot for the whole task (section 5, Task holds). Trimmed and capped at 128 characters; absent or empty means the request is not tied to a task hold.
- X-LOCAILITY-Task-Pid: the owning client's process id, used for local crash detection. A request with a task id but no pid is treated as remote and relies on heartbeats.
- X-LOCAILITY-Task-Steps: the task's declared number of steps; the hold auto-releases once that many steps are done (section 5, Task holds).
- X-LOCAILITY-Task-Step: the current step, 1-based. The gateway records max(steps_done, step) so an out-of-order or retried step does not lose progress.
- X-LOCAILITY-Session: optional caller-supplied session id used as the KV-prefix affinity key (hashed to 64-bit, never logged) instead of hashing the request prompt prefix.
- X-LOCAILITY-Urgency: optional 4-tier latency posture (`interactive`, `normal`, or `background`; overrides `router.default_urgency` for probabilistic bandit arm selection across `gpu`, `hybrid`, `cpu`, and `nvme` tiers).
- X-LOCAILITY-Facet: optional hierarchical capability facet override (`domain/subdomain/specialty`, up to 4 normalized slug segments backed by the 294-facet `rules/facets.json` ontology and optional `~/.config/locaility/facets.d/*.json` user drop-ins, such as `spatial-3d/dcc/maya`, `spatial-3d/dcc/houdini`, `engineering/cad/parametric`, `code/systems/rust`, `spatial-3d/scene/openusd`, `control/desktop/wayland-kwin`, `business/accounting/reconciliation`, or any open-ended custom specialty path) used for Tier 1 modality gating across 15 modalities (`text`, `image_in`, `image_out`, `audio_in`, `audio_out`, `video_in`, `video_out`, `mesh_3d_in`, `mesh_3d_out`, `action_out`, `embedding`, `rerank`, `fim`, `tool_calling`, `structured_json`), Empirical-Bayes `facet_scorecards` shrinkage, companion MCP/CLI bridge pairing, and passive outcome attribution when `"model": "auto"` routes a request.
- X-LOCAILITY-Max-Latency-Ms: optional per-request completion latency SLA ceiling in milliseconds (arms whose estimated cold-load plus decode time exceeds this ceiling are filtered out when faster feasible arms exist).
- X-LOCAILITY-Slot / X-LOCAILITY-Node / X-LOCAILITY-Pin-Mode: optional target slot name or slot UUID (full 36-char UUID or unambiguous 8+ hex prefix) and/or target node name or worker UUID. `X-LOCAILITY-Pin-Mode: preferred` (default) fails over when unavailable; `strict` fails fast with HTTP 503.
- Authorization: ignored by default and never forwarded unless config gateway.forward_auth is true.

Response headers the gateway adds: X-LOCAILITY-Model (resolved model alias), X-LOCAILITY-Slot and X-LOCAILITY-Slot-UUID (name and RFC 4122 UUID of the serving slot), X-LOCAILITY-Node and X-LOCAILITY-Node-UUID (name and RFC 4122 UUID of the serving node), X-LOCAILITY-Queue-Ms (time spent queued), X-LOCAILITY-Route (`single-slot`, `weighted`, `adaptive`, `affinity`, or `pool-overflow`), optional X-LOCAILITY-Pool and X-LOCAILITY-Resolved-Model when a virtual pool was resolved, and X-LOCAILITY-Failover (old->new slot pair) when the request was failed over to a healthy sibling or pool fallback after its node dropped (node health and failover, docs/distributed.md). Built-in interactive API documentation is served at `/dashboard/api` (`GET /docs` and `GET /api-docs` redirect there inside the persistent Gateway navigation shell) alongside the machine-readable OpenAPI 3.1.0 specification at `GET /openapi.json` and the unified single-file LLM Markdown reference at `GET /llms.txt` (aliased at `/LLM.txt`, `/llm.txt`, and `/llms-full.txt`).

Status codes the gateway itself produces:

| Code | code field | When |
|---|---|---|
| 400 | invalid_request | Body is not JSON or has no "model". |
| 400 | secret_detected | `gateway.secret_guard` is `"block"` and the request body matched a secret pattern (names detected kinds only, never the secret bytes). |
| 403 | control_host_forbidden | Host-privileged `/admin/control/*` actions (`/admin/control/system`, SSH worker actions on `/admin/control/nodes`, or local/remote downloads on `/admin/control/models`) were called without a valid admin token from a non-loopback peer (such as an unauthenticated LAN peer on `--allow-insecure-lan`). |
| 404 | model_not_found | "model" is not in config. |
| 409 | execution_in_progress | An immediate `/admin/control/*` mutation touched an `execution_locked` or `restart_required` scope currently held by active requests, queued prompts, or task holds; the response includes `blocking_locks` so callers can retry once idle or pass `mode: "stage_when_idle"`. |
| 410 | prompt_cancelled_by_user | The queued prompt was cancelled before dispatch via `POST /admin/queue/{request_id}/cancel` or `llm-use cancel` (non-retryable; sets `X-LOCAILITY-Cancelled: true`, `X-LOCAILITY-Do-Not-Retry: true`, and `do_not_resubmit: true`, with no `Retry-After`). |
| 413 | model_too_large | The model's memory_gib does not fit any slot (under configured or verified live hardware capacity). |
| 413 | hardware_capacity_exceeded | The model exceeds live physical memory minus reserve on the target node (`need > live_total - reserve`). Fails fast without waiting `queue_timeout_s` and triggers coordinator failover when another healthy fitting node is available; the error object carries a structured `capacity` payload. |
| 429 | queue_full | The model's queue already holds gateway.max_queue requests. Includes Retry-After. |
| 502 | backend_error | The backend failed to load or could not be reached. |
| 503 | queue_timeout | The request waited longer than gateway.queue_timeout_s. Includes Retry-After. |
| 503 | node_unavailable | The model fits only on slots of nodes already marked down; the gateway fails fast instead of queueing behind dead nodes (node health and failover, docs/distributed.md). |

Backend status codes and bodies are otherwise passed through unchanged.

### 3.2 Health

GET /health returns 200 {"status": "ok", "version": str, "api_version": int, "slots": int, "queued": int, "running": int, "idle_timeout_s": int, "nodes": int}. api_version is the frozen integer admin API contract version (currently 1). queued counts waiting requests only (never dispatched ones); running counts in-flight requests across all slots; idle_timeout_s is the gateway-level idle auto-unload timeout; nodes is the number of configured remote nodes. The /dashboard/ws snapshot carries the same health fields (section 3.4).

### 3.3 Admin

Admin endpoints live under /admin. If the environment variable named by gateway.admin_token_env is set, admin requests must send Authorization: Bearer <token>; otherwise they are open on localhost only. Every request additionally passes the strict Host allowlist and CSRF/Content-Type gauntlet (gateway.allowed_hosts, issue #53); GET /admin/live enforces admin auth first (401) and then the live-content rules (403 live_forbidden). Every /admin/* response includes the header `X-LOCAILITY-API-Version: 1`; clients may send `X-LOCAILITY-API-Version: 1` (or `v1`) to pin the contract version, and unsupported values return `400` with `code: "unsupported_api_version"` (see `docs/migrations.md` and `docs/interface-contract.json`).

| Method | Path | Body or query | Result |
|---|---|---|---|
| GET | /admin/version | | `{"version", "api_version": 1, "supported_api_versions": [1], "config_schema_version": 1, "usage_db_schema_version": 4, "queue_db_schema_version": 1, "cli_contract_version": 1, "mcp_contract_version": 1}`. Machine-readable contract discovery for clients and scripts. |
| GET | /admin/licenses | `full`? (`true` default) | `{"version", "project", "active_required_notices", "configured_models", "installed_harnesses", "catalog_harness_count", "catalog_harness_licenses", "datasets_and_feeds", "supported_external_runtimes", "third_party_summary", "recorded_consents", "documents"?}`. Embedded dual-license split, active model required attributions (such as `"Built with Llama"`), configured model and installed harness licenses, upstream dataset/feed credits (`RyanAlberts/best-of-Agent-Harnesses`), permissive supply-chain summary, and `NOTICE` / `ATTRIBUTIONS.md` / `DISCLAIMER.md` / `THIRD_PARTY_NOTICES.md` texts. |
| GET | /admin/slots | | {"slots": [{"name", "role", "memory_gib", "max_concurrency", "model", "state", "device", "execution_mode", "runtime", "in_flight", "last_used", "ewma_tok_s"?, "ewma_ttft_ms"?, "ewma_load_ms"?, "est_wait_ms"?, "samples"?, "consecutive_errors"?}]}. state is one of empty, loading, ready, unloading, error; `execution_mode` reports the effective 4-tier mode (`gpu`, `hybrid`, `cpu`, `nvme`) and `runtime` reports the effective engine (`llamacpp`, `ik_llamacpp`, `bitnet`, `ktransformers`, `airllm`, `vllm`, `sglang`, `mlx`, `static`). Optional EWMA load-balancing fields appear once a slot records completions or loads. |
| GET | /admin/nodes | | {"host": {"name", "role", "state", "version", "url", "slots", "memory_gib", "max_concurrency", "in_flight", "load_ratio", "models", "admin_auth", "discovery_mode", "hardware"?}, "nodes": [{"name", "url", "version", "state", "consecutive_failures", "last_error", "last_ok_at", "last_checked_at", "down_since", "slots", "source", "tags", "weight", "priority", "enabled", "memory_gib", "max_concurrency", "in_flight", "load_ratio", "models", "transport", "signed", "identity_pinned", "ca_verified", "hardware"?}]}. The local host summary plus the health state of every configured remote node (state is healthy or down; version is the live installed LocAIlity version from the coordinator or worker `/health`, or null when unprobed/legacy), enriched with routing metadata, capacity-normalized `load_ratio`, non-secret security indicators, and (when probed) an additive live `hardware` capability/drift summary (docs/distributed.md). |
| POST | /admin/nodes/discover | | Runs a discovery pass (`discovery.mode` of `static`, `file`, or `env`), merges discovered workers without overriding static `nodes`, and returns added, overridden, and failed probe counts. |
| POST | /admin/nodes/events | HMAC-signed worker event payload | Receives forwarded worker lifecycle events (`slot.*`, `task.*`, `node.ready`, `node.draining`) signed with the node signing key and re-emits them on the coordinator event bus. |
| GET | /admin/nodes/{name}/models | | Proxies worker `GET /models`: returns free disk space, configured/downloaded models and tools, per-slot memory budgets, `allow_downloads` opt-in status, and `download_running` lock status for the named worker. |
| POST | /admin/nodes/{name}/download/plan | {"repo", "capability", "quant"?, "name"?, "ctx"?, "slot"?, "max_gb"?, "include"?} | Strictly dry-run remote evaluation (proxies worker `POST /models/plan`, strips any download/confirmed flags, writes zero files): returns `download_size_gib`, `memory_estimate_gib`, `slot_budget_gib`, `disk_free_before_gib`, `disk_free_after_gib`, `quiet_hours`, `inside_quiet`, `fits`, `blocked`, and `allow_downloads`. |
| POST | /admin/nodes/{name}/download | {"repo", "capability", "confirmed": true, "now"?, "schedule"?, ...} | Proxies worker `POST /models/download` after verifying `"confirmed": true` (`400 confirmation_required` otherwise). Returns `403 downloads_disabled` unless the worker opted in (`--allow-downloads` / `allow_downloads: true`), `409 download_in_progress` if another download holds the worker lock, and emits `download.*` lifecycle events on the event bus. |
| GET | /admin/queue | | {"models": {name: {"waiting": int, "in_flight": int, "oldest_wait_ms": int, "nodes": [str], "eligible_nodes": [str], "execution_modes": [str], "eligible_modes": [str], "runtime": str}}, "holds": [{"task", "slot", "node", "model", "execution_mode", "runtime", "owner_pid", "steps_declared", "steps_done", "rounds", "age_s", "idle_s"}], "task_queue": [{"task", "model", "execution_mode", "runtime", "queued_at", "wait_s"}], "reserve_waiting": [{"model", "device", "execution_mode", "runtime", "waited_s", "reason"}], "load_balancing": {"mode", "default_urgency", "cost_profile", "router_enabled", "interactive_max_latency_s", "affinity_hits", "affinity_misses", "affinity_spills", "pool_overflows", "scale_out_skips"}, "pools": {name: {"strategy", "overflow_wait_ms", "advertise_in_models", "members": [{"model", "healthy", "ready", "est_wait_ms", "execution_mode", "runtime"}]}}}. Each model lists active `nodes` / `execution_modes` currently serving it and `eligible_nodes` / `eligible_modes` that fit it; holds, queued tasks, reserve waiters, and pool members carry resolved `execution_mode` and `runtime`; `load_balancing` includes active router `default_urgency` and `cost_profile`. |
| GET | /admin/live | | {"enabled": bool, "slots": [{"slot", "model", "task", "step", "steps_declared", "round", "node", "device", "execution_mode", "runtime"?, "urgency"?, "started_at", "elapsed_ms", "tokens", "tok_per_s", "prompt_preview", "prompt", "output", "active"}], "upcoming": [{"request_id", "position", "model", "execution_mode", "runtime", "urgency", "endpoint", "agent", "task", "step", "steps_declared", "prompt_preview", "prompt", "status", "wait_ms"}], "interrupted": [...]}. The live view of running slots, ordered queued prompts (`upcoming`), and crash-recovered prompts (`interrupted`) (section 3.5). 403 with code `live_forbidden` when live content is disabled or the caller is neither loopback nor an admin-token holder. |
| POST | /admin/queue/{request_id}/cancel | {"reason"?} | Atomically cancels a queued prompt before dispatch (`200 {"cancelled": true, "request_id", "reason"?}`). Wakes the waiting client immediately with HTTP `410 Gone` (`prompt_cancelled_by_user`, `X-LOCAILITY-Cancelled: true`, `X-LOCAILITY-Do-Not-Retry: true`, `do_not_resubmit: true`, no `Retry-After`) across OpenAI, Anthropic, and Responses paths, emits `task.cancelled`, and fires `X-LOCAILITY-Callback-Url`. Returns `409 Conflict` (`prompt_already_running`) if the request already started executing, or `404` if unknown. |
| POST | /admin/queue/{request_id}/dismiss | {} | Dismisses one crash-recovered `interrupted` record from the queue store (`200 {"dismissed": true, "request_id"}`, `409 prompt_retrying` while actively retrying, or `404` if not found). |
| POST | /admin/queue/dismiss | {"all": true} or {"request_ids": [...]} | Atomically dismisses selected or all non-retrying crash-recovered `interrupted` records (`200 {"dismissed": count, "request_ids": [...], "skipped_retrying": count}`). |
| POST | /admin/queue/{request_id}/retry | `{"model"?}` | Claims one `incomplete` crash-recovered prompt into `retrying` (`202 {"retrying": true, "request_id", "prompt_uuid", "model"}`), optionally overrides its target `model` (such as `"auto"` or another configured model), replays it asynchronously through the gateway pipeline, and stores bounded `retry_output` (including formatted `tool_calls` when `content` is empty) once `complete` (`409` if already retrying or complete, `422` if non-replayable binary upload, `404` if unknown). |
| POST | /admin/queue/retry | `{"all_incomplete": true, "model"?}` or `{"request_ids": [...], "model"?}` | Claims selected or all `incomplete` replayable crash-recovered prompts into `retrying` (with optional `"model"` override) and replays them asynchronously (`202 {"retrying": count, "request_ids": [...], "skipped": count}`). |
| POST | /admin/plan | {"task"?, "task_id"?, "subtasks": [...], "allow_swap"?, "allow_lan_stage"?, "allow_tier_downgrade"?, "apply"?, "ttl_s"?, "overrides"?, "node_profiles"?} | Computes a fleet-scale per-subtask water-filling placement plan across local GPU/CPU slots and `1..N` healthy remote nodes enforcing per-subtask tier floors (single-device GPU/CPU split, multi-node split, LAN staging plans, download-approval guardrails, and override validation). When `apply: true`, loads idle/empty slots without interrupting `in_flight > 0`, pre-binds `<task_id>:<subtask_id>` task holds across local and remote slots, and records temporary TTL leases (`placement.applied`). Inference endpoints also accept `X-LOCAILITY-Node`, `X-LOCAILITY-Slot`, and `X-LOCAILITY-Pin-Mode` (`preferred` tier-safe failover default or `strict` `503` fast-fail) and return `X-LOCAILITY-Node`. |
| POST | /admin/plan/{task_id}/release | {} | Releases temporary placement leases and any `<task_id>` / `<task_id>:*` task holds recorded for `task_id`, restoring previous models or unloading idle leased slots (`placement.released`). |
| GET | /admin/profiles | model?, task?, posture? | Returns the active `profile_posture`, resolved local model profiles, and built-in cloud catalog profiles (parameters, bounds, per-model pricing, `avoid_tasks`, and notes), or one resolved profile with provenance when `model` is passed. |
| POST | /admin/profiles | {"model", "task"?, "policy"?, "max_tokens"?, "temperature"?, "top_p"?, "reasoning_effort"?, "max_rounds"?, "reset"?} | Writes a per-model override under `model_profiles` in `config.json` (never modifying repo files or storing cloud keys) and hot-reloads the gateway config. |
| POST | /admin/nodes/{name}/stage | `{"model", "source_node"?, "same_entity_cluster"?}` | Copies a locally installed or peer-installed model file over authenticated + HMAC-signed LAN to worker `{name}` (`POST /models/stage` with streaming SHA-256 verification, atomic rename, and `<filename>.license.json` sidecar propagation; never downloads from the internet). Rejects `prohibited` redistribution (`403 redistribution_prohibited`) and gates `restricted` / `non_commercial` models on one-time `same_entity_cluster: true` confirmation (`428 cluster_attestation_required`). Emits `model.staged`. |
| POST | /admin/load | {"model", "slot"?} | Loads now (waits for the slot to be idle, does not cut in-flight work). 200 with the slot entry. |
| POST | /admin/unload | {"model"} or {"slot"} or {"all": true} | Unloads once idle. Queued requests for that model stay queued and will trigger a reload. |
| GET | /admin/bench/speed | none | Latest stored `speed_benchmarks` rows per `(model, mode)` (`{"source": "measured" \| "empty", "results": [...]}`). |
| GET / POST | /admin/bench/calibrate | `{"nodes"?, "models"?, "modes"?, "seed_priors"?}` on POST | Previews the multi-node x 4-tier (`gpu`, `hybrid`, `cpu`, `nvme`) calibration matrix (`GET` or `seed_priors: false`) or seeds cold-start physics `tok/s` priors into mode-stamped `model_scorecards` (`seed_priors: true`). |
| POST | /admin/bench/challenge | `{"role"?, "cases"?, "dry_run"?, "promote"?, "full"?, "quality_floor"?}` | Runs or dry-runs the ascending smallest-to-largest verification ladder across installed feasible models per role, recording empirical pass/fail, `tok/s`, and `Wh` into `model_scorecards` and optionally promoting the minimal-sufficient winner. |
| GET | /admin/find/challengers | `role?`, `source?`, `node?`, `limit?` | Queries allowlisted repositories and community leaderboards for Pareto efficiency (`efficiency_pareto`), missing-tier (`tier_gap_fill`), and quality (`quality_upgrade`) challengers without downloading weights. |
| GET / POST | /admin/find/fit | `{"target"?, "weight_gib"?, "expert_count"?, "expert_used_count"?}` on POST | Evaluates 4-tier (`gpu`, `hybrid`, `cpu`, `nvme`) memory splits, recommended engines, auto-generated MoE/layer presets, physics `tok/s` estimates, and curated non-GPU catalog entries across the fleet without downloading weights. |
| POST | /admin/router/decide | `{"prompt", "task"?, "tier"?, "urgency"?, "optimize"?, "allow_swap"?}` | Dry-run prompt/task routing simulator returning `effective_profile`, signal analysis, quality floor, chosen arm, and per-arm posterior mean/LCB, active compute GiB, swap cost, and expected USD cost. |
| GET | /admin/router/radar | none | Returns active unified optimization profile (`effective_profile`, `auto_eco_active`, `quiet_hours_active`, `auto_probe_idle`), installed arm calibration coverage (`calibrated_arms`, `total_installed_arms`, `uncalibrated_arms`), `last_auto_probe`, fleet routing `pain_signals` (`missing_tier`, `high_escalation`, `facet_high_escalation`, `worker_slot_underutilized`), and dry-run Pareto challenger `recommendations`. |
| POST | /admin/router/radar/probe | `{}` | Runs one cooperative micro-calibration probe on the next uncalibrated installed arm when slots are idle (returning `400` if traffic is active, never downloading weights) and returns `{"probed", "radar"}`. |
| GET | /admin/usage | since (ISO 8601 or epoch seconds), group_by (model, agent, tag, day) | {"local_requests", "skipped", "local_ratio", "groups": [{"key", "requests", "prompt_tokens", "completion_tokens", "avg_queue_ms", "avg_latency_ms"}], plus transparent ROI breakdown fields} |
| POST | /admin/usage/skip | {"agent", "tag", "reason", "model"?} | Records a non-local "skip" (work sent to a cloud model on purpose). 201. |
| POST | /admin/usage/cloud | {"agent", "task_id", "model"?, "tag"?, "tokens_in", "tokens_out", "cached_tokens"?, "reason"?, "escalation"?} | Records cloud token usage and escalations into `cloud_usage` for honest net ROI accounting (`llm-ask cloud`). 201. |
| GET | /admin/history | range (`1m`, `5m`, `15m`, `30m`, `1h`, `24h`, `7d`, `30d`) | Downsampled time series (at most 240 points per series) for local vs cloud share, task effort, model performance, queue and load, and savings (docs/dashboard.md). |
| GET | /admin/resources | | Live host RAM, VRAM, disk, CPU reserve budgets, app-guard active process assessment, and reserve headroom status (docs/resources.md). |
| GET | /admin/monitor | around? (epoch seconds), window_s?, limit? | Host hardware telemetry samples (`monitor_samples`) and OOM/crash forensics events (`monitor_events`) for `/dashboard` and `locaility monitor`. |
| GET | /admin/energy | range (`today`, `24h`, `7d`, `30d`) | GPU, CPU (RAPL or estimated), optional UPS wall-plug wattage/battery state (`wall_w`, tared `host_wall_w`), remote worker `nodes` + `fleet` wall-draw rollup, local generation, net draw, kWh/cost totals, and surplus-window status (docs/energy.md). |
| POST | /admin/energy | {"cost_per_kwh"?, "clear_cost"?, "currency"?, "tare_w"?, "nominal_watts"?, "ups_enabled"?} | Validates and atomically persists utility electricity pricing and UPS tare/nominal watt overrides into `<state-dir>/config.json` (`energy` block). |
| GET | /admin/energy/sample | node? (`local` or worker name) | Instant `1 Hz` live power sample (`gpu_w`, `cpu_w`, `wall_w`, `host_wall_w`, `tare_w`, `ups_state`, `cost_per_kwh`, `currency`) used by benchmark idle tares and active `1 Hz` power windows. |
| GET | /admin/webhooks | | Lists configured static and runtime-registered outgoing event webhooks (secrets redacted to env-var names only; docs/events.md). |
| POST | /admin/webhooks | {"id"?, "url", "events", "token_env"?, "signing_key_env"?, "timeout_s"?} | Registers a runtime webhook subject to `gateway.webhook_allowed_hosts`, `LOCAILITY_WEBHOOK_*` env-var prefix, and no `ca_cert` override. 201. |
| DELETE | /admin/webhooks/{id} | | Removes a runtime-registered webhook by id (`404` if not found; static config webhooks cannot be deleted at runtime). |
| POST | /admin/reload | | Re-reads the config file and applies model changes without a restart: {"added", "removed", "changed", "restart_needed"}. New models are usable at once; a removed model stops accepting requests and stays loaded until evicted or unloaded. Slot and port changes are reported in restart_needed, not applied. llm-find calls this after it registers a model. |
| POST | /admin/tasks/{id}/hold | {"slots"?: [...], "local_only"?: true, "pid"?: int, "steps"?: int} | Atomically claims idle slots for a task without loading a model (used by exclusive local GPU jobs such as `locaility bench speed` so incoming inference requests queue safely instead of competing for VRAM): {"task", "held"}. Returns 409 Conflict if any target slot is busy or held by another task. |
| POST | /admin/tasks/{id}/release | | Ends one task's hold and clears the scheduler's claim on its slot(s): {"released": [[task, slot], ...], "task"}. Returns 200 with an empty released list when the task holds nothing. llm-use release TASK calls this. |
| POST | /admin/tasks/{id}/heartbeat | | Refreshes a remote task's hold so it does not expire: {"task", "heartbeated"}. 404 when the task holds nothing. |
| POST | /admin/tasks/release-all | | Ends every task hold: {"released": int, "claims_cleared": int}. Bare llm-use down calls this before unloading, so no slot is left claimed. |
| GET | /admin/control/state | | Returns scrubbed `config.json` (literal tokens removed), `setup_options`, `setup_features`, `preferences`, canonical `field_tiers` (`hot_reload`, `execution_locked`, `restart_required`), live execution `locks`, pending `staged` mutations, `recent` apply outcomes, `restart_required`, and up to 20 newest `config.json.locaility-bak-*` `backups` (filenames only). |
| POST | /admin/control/config | {"patch"?, "setup_set"?, "preferences_set"?, "ack_options"?, "keep_defaults"?, "dry_run"?: true, "mode"?: "immediate" \| "stage_when_idle"} | Validates candidate `config.json` before touching disk, computes leaf-level `changes`, `reload_diff`, `blocking_locks`, and `restart_needed` (`dry_run` defaults to `true`). With `dry_run: false`, returns `409 execution_in_progress` if locked in `immediate` mode, `202 Accepted` when enqueued in `stage_when_idle` mode, or atomically backs up, writes, and reloads `config.json` (`200 OK`) when unlocked. |
| GET | /admin/control/db | include_nodes? | Host-privileged SQLite/WAL footprint, `auto_vacuum` mode, schema version, and per-table row count report for `<state_dir>/locaility.db` and `queue.db`, optionally fanning out signed `GET /control/db` probes to configured remote workers (`include_nodes=true`). |
| POST | /admin/control/db | {"action": "backup" \| "compact" \| "reset", "backup"?: true, "seed_priors"?: true, "include_queue"?: true, "include_nodes"?: false, "dry_run"?: true} | Host-privileged online `0600` `VACUUM INTO` snapshot backup, multi-tier rollup + incremental `auto_vacuum` compaction, or idle-gated (`409 execution_in_progress`) live-handle-safe reset-to-zero across `local` and optional remote workers (`POST /control/db`). |
| POST | /admin/control/staged/{id}/cancel | {} | Cancels a pending staged-for-idle control mutation (`200 {"cancelled": true, "id"}`, or `404` if not found). |
| POST | /admin/control/backups/restore | {"name", "dry_run"?: true, "mode"?: "immediate" \| "stage_when_idle"} | Validates backup basename (`config.json.locaility-bak-*`, no path traversal), previews or restores a previous backup with the same `409 execution_in_progress` lock guard, `202` `stage_when_idle` queueing, and atomic write + hot reload. |
| POST | /admin/control/nodes | {"action": "list" \| "status" \| "add" \| "edit" \| "remove" \| "rotate_token" \| "update", "dry_run"?: true, "mode"?: "immediate" \| "stage_when_idle", ...} | Secret-free coordinator node CRUD and BatchMode SSH worker lifecycle (raw `token` rejected; SSH operations require `is_host_privilege_allowed` or return `403 control_host_forbidden`; mutating edits/removals/updates enforce `LockScope::Node` `409` / `202` staging and reload on apply). |
| GET | /admin/control/models | view? (`inventory` \| `prune`), window_days?, min_requests? | Model inventory (`downloaded`, `capabilities`, `memory_gib`, `model_detail`, `loaded`, `slot`, `pending` downloads, and `caps` catalog) or unused-model `prune` plan report. |
| POST | /admin/control/models | {"action": "need" \| "challengers" \| "download_plan" \| "download" \| "harvest" \| "remove" \| "prune" \| "profile_sync" \| "profile_unset", ...} | Workload candidate search, external challenger discovery, strictly dry-run download plan, host-privileged + `confirmed: true` model download (`400 confirmation_required` otherwise), O(1)-memory local GGUF + optional `--remote` model-card facet backfill (`harvest`, dry-run by default), `LockScope::Model`-guarded `remove`/`prune` (`409` or `202` `stage_when_idle`), and profile registry sync/override removal. |
| GET | /admin/control/system | | Host-privileged snapshot (`403 control_host_forbidden` for unauthenticated non-loopback peers) of platform `rules` + drift, lifecycle `hooks`, `harnesses`, background `services`, and deterministic `doctor` checks (home directory prefixes scrubbed to `~`). |
| POST | /admin/control/system | {"action": "rules_install" \| "rules_remove" \| "rules_audit" \| "hooks_install" \| "hooks_remove" \| "harness_select" \| "harness_sync_models" \| "service", "dry_run"?: true, ...} | Host-privileged rules, hooks, harness, and service unit lifecycle mutations (`dry_run` defaults to `true`; `service` `restart`/`remove` on `gateway` or `all` enforces `LockScope::Global` and refuses with `409 execution_in_progress` while work or task holds are active). |
| GET | /admin/nodes/{name}/control/state | | Proxies HMAC-signed `GET /control/state` from remote worker `{name}`, verifies `X-Locaility-Node-Id`, merges coordinator `LockScope::Node` locks and staged/recent mutations targeting `{name}`, and attaches `node_meta` (`404 worker_control_unsupported` on legacy workers without `/control/*`). |
| POST | /admin/nodes/{name}/control/config | {"patch", "dry_run"?: true, "mode"?: "immediate" \| "stage_when_idle"} | Previews or applies config mutations on remote worker `{name}` over HMAC-signed HTTP, enforcing both coordinator `LockScope::Node` and worker execution locks (`409 execution_in_progress` in `immediate` mode or `202` `RemoteNodeConfig` in `stage_when_idle` mode) and failing closed (`403 node_host_priv_disabled`) on executable host paths unless the worker runs with `--allow-remote-host-priv`. |
| POST | /admin/nodes/{name}/control/backups/restore | {"name", "dry_run"?: true, "mode"?: "immediate" \| "stage_when_idle"} | Previews or restores a `config.json.locaility-bak-*` backup on remote worker `{name}` with dual coordinator+worker lock gating and `stage_when_idle` support. |
| GET | /admin/nodes/{name}/control/models | view? (`inventory` \| `prune`), window_days?, min_requests? | Proxies HMAC-signed remote worker model inventory and unused-model prune plan. |
| POST | /admin/nodes/{name}/control/models | {"action": "remove" \| "prune", "dry_run"?: true, ...} | Host-privileged, lock-guarded remote worker model removal or prune over HMAC-signed HTTP. |
| GET | /admin/nodes/{name}/control/system | | Host-privileged snapshot of remote worker `locaility-node` service status and deterministic `doctor` checks (`~` home-scrubbed). |
| POST | /admin/nodes/{name}/control/service/restart | {"dry_run"?: true, "mode"?: "immediate" \| "stage_when_idle"} | Host-privileged BatchMode SSH restart of `locaility-node` on worker `{name}` when `ssh_target` is configured (`400 ssh_target_required` otherwise), enforcing `LockScope::Node` and probing `/health` after restart. |

llm-use and llm-ask talk to these endpoints when the gateway is running, so they see the same state agents see.

### 3.4 Dashboard

`GET /dashboard` and `GET /dashboard/{*path}` serve the embedded SvelteKit 2 + Svelte 5 + Tailwind v4 + DaisyUI v5 single-page application (compiled by `gateway/build.rs`, served by `gateway/src/dashboard.rs` with zero CDN or external assets; immutable hashed `_app/immutable/*` bundles carry long-lived cache headers while unknown `_app/*` or dotted asset paths fail closed with `404` instead of HTML) across six routes: `/dashboard` (Overview), `/dashboard/live` (Live & Queue), `/dashboard/nodes` (Nodes & Slots), `/dashboard/models` (Models & Profiles), `/dashboard/energy` (Energy, USB HID UPS, and `$/kWh` Utility Rate), and `/dashboard/control` (six-domain Web Control Panel). The Health card shows `slots`, `queued` (waiting requests only), `running` (in-flight requests), and `idle timeout`, plus an online nodes rollup (`<healthy>/<total>`, highlighted when degraded) only when at least one remote node is configured. Consistent per-node badges (`local` host vs worker) appear across Overview, Live & Queue, Nodes & Slots, and Models & Profiles, while host-scoped telemetry cards (Usage Monitor, Queue and load, and single-host Energy) display a compact `local` scope badge when remote workers exist. The app receives live updates over `/dashboard/ws` (whose snapshot carries `health`, `slots`, `queue`, `host`, `nodes`, `holds`, `task_queue`, `usage`, `resources`, `live`, and `control` with live execution `locks`, pending `staged` mutations, `recent` outcomes, and `restart_required`) and falls back to polling `/health`, `/admin/slots`, `/admin/nodes`, `/admin/queue`, `/admin/usage`, `/admin/live`, `/admin/resources`, and `/admin/control/state` every 2 seconds. History graphs read `GET /admin/history` (see `docs/dashboard.md`). Collapsible card states and curated DaisyUI themes persist per browser in `localStorage` (`locaility.dashboard.collapsed` and `locaility.dashboard.theme`).

### 3.5 Live view

The live view shows what each running model is doing right now: its current prompt and its streamed (or final) output, one column per active slot. Tracking starts immediately once the scheduler dispatches a slot (before awaiting upstream HTTP response headers) across `/v1/chat/completions`, `/v1/completions`, `/v1/embeddings`, `/v1/messages`, `/v1/responses`, and generative media/audio routes (`/v1/images/generations`, `/v1/audio/*`), clearing the entry on transport failure or client disconnect and re-registering on the target sibling slot on failover. First-party `llm-ask`, `locaility_ask`, and `llm-ask batch`/`chain` stream SSE tokens so live output and `tok/s` update continuously during generation. For streamed requests the gateway taps the same SSE lines it reads for usage and TTFT and folds the deltas in as they arrive; for non-streamed or media requests the assistant text, transcript, or media summary is recorded when the reply completes. Completed entries remain visible (marked `done` with frozen elapsed time and rate) for a 60-second grace period so back-to-back turns update in place without flashing. Each slot entry carries the `node` that owns it, taken from the scheduler at tracking start: "local" for the host, a worker name when the request was dispatched to a remote node (empty falls back to "local"). The dashboard groups columns by node, offers per-node filter tabs, and links the Nodes card's "Live feed" jump links to them (docs/dashboard.md).

Each slot keeps only a bounded buffer in memory: the last 16 KiB of prompt and output (UTF-8 safe truncation), plus a 400-character prompt preview that shows the start and the end with the middle trimmed. Nothing from the live view is ever written to the usage database or to logs. The prompt preview and the full prompt and output are served only to clients that pass the live-content rules (issue #53: when an admin token is configured it must be presented even from loopback; otherwise only loopback clients), and the dashboard.live_content setting (section 4) turns the content off entirely. On /dashboard/ws, live updates are pushed as {"type": "live", "enabled": true, "slots": [...]} messages, coalesced to at most one per 100 ms so a busy stream cannot flood the socket; when live content is disabled, snapshots carry {"enabled": false, "slots": []} and no live pushes are sent.

## 4. Config

Static, user-edited settings live in a config file (`config.json` in the state directory, written by `locaility install`; the gateway accepts both JSON and TOML by file extension). Dynamic state (usage history, download state, task holds, benchmarks, and monitor/energy telemetry) never goes in the config file; it goes in the database (section 7). The keys, shown as JSON:

```json
{
  "schema_version": 1,
  "runtime": "llamacpp",
  "host": "127.0.0.1",
  "backend_port": 18766,
  "gateway": {
    "host": "127.0.0.1",
    "port": 18765,
    "queue_timeout_s": 600,
    "max_queue": 64,
    "load_timeout_s": 600,
    "admin_token_env": "LOCAILITY_ADMIN_TOKEN",
    "forward_auth": false,
    "idle_timeout_s": 900,
    "idle_check_interval_s": 30,
    "node_health_interval_s": 5.0,
    "node_health_timeout_s": 3.0,
    "node_failure_threshold": 2,
    "secret_guard": "redact",
    "sanitize_thought_signatures": true,
    "allowed_hosts": [],
    "webhook_allowed_hosts": [],
    "cloud_input_usd_per_1m": 3.0,
    "cloud_output_usd_per_1m": 15.0,
    "task_hold_expiry_s": 7200,
    "task_crash_grace_s": 300,
    "task_heartbeat_expiry_s": 600,
    "task_queue_grace_s": 300,
    "task_fix_round_cap": 5
  },
  "dashboard": {
    "live_content": true
  },
  "queue_store": {
    "persist_queued_prompts": true,
    "backend": "sqlite",
    "url": null,
    "auth_token_env": null,
    "key_prefix": "locaility:queue:",
    "interrupted_ttl_s": 86400,
    "completed_ttl_hours": 24,
    "max_entries": 256,
    "max_prompt_bytes": 65536
  },
  "slots": [
    {"name": "local-gpu", "role": "general", "memory_gib": 20.0, "max_concurrency": 1, "tensor_parallel_size": 1}
  ],
  "models": {
    "example-general": {"source": "org/repo-GGUF:Q4_K_M", "memory_gib": 18.0, "context": 32768, "roles": ["general"]}
  }
}
```

- schema_version: integer config schema version (current frozen v1 value: `1`). Legacy `0.x` configs that omit `schema_version` or set `0` are accepted with a startup warning and treated as v1; values greater than `1` fail fast before binding so an older binary never corrupts a newer config (see `docs/migrations.md`). `locaility install` stamps `"schema_version": 1` automatically.
- runtime: llamacpp, ik_llamacpp, bitnet, ktransformers, airllm, vllm, sglang, mlx, or static. static means each model has a "url" and the controller does not start processes; it is used by the test suite and for servers you manage yourself. Individual `slots[]` and `models.*` entries may also set `runtime`, `server_bin`, `execution_mode` (`auto`, `gpu`, `hybrid`, `cpu`, `nvme`), `storage_pool`, and split memory fields (`vram_budget_gib` / `ram_budget_gib` on slots; `vram_need_gib` / `ram_need_gib` / `active_params_b` on models).
- storage_pools: optional top-level map `{pool_name: {"path": "/mnt/nvme0/models", "allow_rotational": false, "max_concurrent_streams": 1, "min_read_mb_s": 1500}}` binding Tier 4 (`nvme`) streaming slots or models to verified non-rotational SSDs with per-drive I/O lane serialization.
- slots: written by the capacity planner (`locaility install` or `locaility plan`) using descriptive device-aware default names (`local-gpu`, `local-cpu`, `local-gpu-1`/`local-gpu-2` when multiple slots share a device, and `worker-gpu` / `worker-<node>-gpu` for remote workers; legacy `slot1`..`slotN` names and matching `models.*.pin` references auto-migrate during `locaility update`). Slot names must be globally unique across `slots[]`, and each slot carries an optional persisted RFC 4122 `uuid` (auto-stamped on install/update/node-add, with a deterministic v5 fallback in memory when omitted). Listings, UI views, and equal-score placement tie-breakers order `local` / `local-*` first, `worker` / `worker-*` second, and custom names third (GPU ahead of Hybrid/CPU/NVMe, natural numeric sort). `memory_gib` is the budget for the model plus its KV cache. `max_concurrency` is the number of requests the gateway lets through to that slot at once. Optional distributed fields: `node` (node key from `nodes`, default `"local"`), `gpus` (explicit GPU indices or UUIDs pinned to that slot), and `pipeline_parallel_size` (default 1).
- nodes: optional map `{name: {"url": "http://host:18770", "uuid": "...", "token_env": "LOCAILITY_NODE_TOKEN", "timeout_s": 900}}` for remote `locaility-node` workers. Both `gateway.uuid` (local host) and `nodes.<name>.uuid` provide stable RFC 4122 UUIDs accepted alongside names in `X-LOCAILITY-Node` and `node:<uuid>` pins.
- gateway.node_health_interval_s / gateway.node_health_timeout_s / gateway.node_failure_threshold: node health polling for remote nodes (node health and failover, docs/distributed.md). The gateway probes GET <node url>/health every node_health_interval_s seconds (default 5.0; 0 or less disables polling) with a node_health_timeout_s second timeout (default 3.0), and marks a node down after node_failure_threshold consecutive probe failures (default 2). Slots on down nodes receive no new requests; a request whose node drops mid-request is failed over to a healthy sibling slot when one fits, and a model that fits only on down nodes fails fast with 503 node_unavailable.
- models.*.memory_gib: estimated total memory for the model at its context. A model only goes into a slot with memory_gib at least this large (unless `allow_disk_offload: true` or routed via external `url` under a native runtime).
- models.*.url / models.*.api_model / models.*.allow_plaintext: optional per-model external OpenAI-compatible server passthrough under native runtimes (`llamacpp`, `vllm`, `sglang`, `mlx`), letting you attach Ollama, LM Studio, KTransformers, an AirLLM HTTP wrapper, or remote OpenAI servers alongside native managed slots. Requests append `/v1/...` to the base origin and rewrite `"model"` to `api_model` when set. Transport validation allows `https://` and loopback `http://` by default; off-host plaintext `http://` requires `allow_plaintext: true`. External URL models are omitted from `models.ini`, bypass local download checks, and treat slot unloads as clean no-ops so LocAIlity never disturbs the external server.
- models.*.allow_disk_offload: optional boolean (default `false`). Explicitly opts a local model into disk-backed streaming (`llama.cpp` `mmap` from NVMe SSD), bypassing strict slot `memory_gib` and `413 hardware_capacity_exceeded` gates while keeping the live RAM reserve floor active, forcing `mmap = true` (and stripping `no-mmap` / `mlock`) in generated `models.ini` presets, and excluding the model from automatic `llm-use pick` selection whenever a RAM/VRAM-resident candidate qualifies.
- models.*.pin: optional slot name or slot UUID string, or list of slot names/UUIDs (plus `"node:<name>"`, `"node:<uuid>"`, `"device:<tier>"`, or `"tag:<tag>"` entries); the model only ever loads in matching slots.
- models.*.facets / models.*.modalities / models.*.base_model / models.*.adapter_of: optional additive capability metadata harvested automatically from Hugging Face model cards, LoRA/PEFT provenance, and GGUF KV headers on `llm-find get --download` (or declared manually). `facets` lists canonical or custom hierarchical `domain/subdomain/specialty` paths (for example `["code/systems/rust", "spatial-3d/scene/openusd"]`); `modalities` lists supported modality and protocol contracts (`text`, `image_in`, `audio_in`, `video_in`, `image_out`, `audio_out`, `video_out`, `mesh_3d_out`, `tool_calling`, `gui_grounding`, `structured_json`, `embeddings`, `rerank`, honoring `preset["no-mmproj"]` so text-only GGUF deployments never claim `image_in`); `base_model` and `adapter_of` record upstream base weights or LoRA parent lineage.
- models.*.max_replicas: optional integer (default 1). When > 1 and all ready slots for the model are saturated (`in_flight >= max_concurrency`), the scheduler may load an extra replica into an empty fitting slot (without evicting other warm models).
- gateway.load_balancing: LLM-aware load-balancing configuration (`mode`: `"adaptive"` default or `"weighted"`, `ewma_alpha`, `min_samples`, `prefix_affinity`, `prefix_bytes`, `affinity_ttl_s`, `affinity_max_entries`, `affinity_max_wait_ms`, `scale_out_min_wait_ms`, `scale_out_load_factor`, `scale_out_queue_depth`). Hot-reloads on `POST /admin/reload`. See `docs/distributed.md`.
- pools: optional top-level map of heterogeneous virtual model pools `{pool_name: {"strategy": "quality_first"|"fastest"|"weighted", "models": [...], "overflow_wait_ms": 4000, "weights": {...}, "advertise_in_models": true}}`. Validated at startup and on `POST /admin/reload` (pool names must not collide with `models` keys or `"auto"`, and every member must exist in `models`). Advertised pools appear in `GET /v1/models` with `owned_by: "local-pool"`. See `docs/distributed.md`.
- gateway.idle_timeout_s: idle auto-unload timeout in seconds (default 900; 0 disables). idle_check_interval_s: how often the reaper checks slots (default 30).
- gateway.secret_guard: "redact" (default), "block", or "off" (see section 3.1b).
- gateway.sanitize_thought_signatures: true (default) strips foreign provider reasoning/thought signature fields from proxied request bodies (see section 3.1b); false forwards bodies unchanged.
- gateway.allowed_hosts: strict Host header allowlist for the gateway HTTP surface (issue #53). Loopback names and addresses and the configured bind host always pass; entries must be exact hostnames or IP literals (matched case-insensitively; wildcards are not accepted because they would reintroduce DNS rebinding through subdomains). When bound to a wildcard address with an empty allowlist, only loopback and IP-literal Hosts pass. Requests with a missing, malformed, duplicated, or unlisted Host are rejected with 403 host_forbidden. This blocks DNS rebinding: a rebinding hostname that resolves to 127.0.0.1 is never on the allowlist. Mutating methods (POST/PUT/PATCH/DELETE) and dashboard WebSocket upgrades additionally run CSRF checks (Sec-Fetch-Site, Origin) and a JSON Content-Type rule; violations are rejected with 403 csrf_forbidden or 415 unsupported_media_type.
- gateway.webhook_allowed_hosts: hosts, besides loopback, that runtime-registered webhooks (POST /admin/webhooks) and one-shot X-LOCAILITY-Callback-Url targets may point at (issue #53). Entries are exact hostnames or IP literals, or *.example.com wildcards that match subdomains only. Runtime webhook secret env var names must start with LOCAILITY_WEBHOOK_, and runtime hooks cannot set ca_cert (custom CA bundles belong in config.json); static config-file webhooks are not affected.
- gateway.cloud_input_usd_per_1m / gateway.cloud_output_usd_per_1m: reference cloud prices used for the first-pass gross savings baseline on /dashboard (defaults 3.0 / 15.0 USD per 1M tokens) and as the fallback rate when a `cloud_usage` row names an unrecognized model. When a logged cloud model matches `rules/model_profiles.json` or `model_profiles`, actual cloud spend uses that model's exact per-model `(input, output, cached)` rates.
- model_profiles / profile_posture / models.*.profile: optional per-model inference parameter profiles (`defaults`, `bounds`, `by_task`, `by_posture`, `pricing`, `avoid_tasks`, `notes`) merged across six layers: Layer 0 built-in `rules/model_profiles.json` core catalog, Layer 1 verified remote bundle cache (`<state_dir>/model_profiles.cache.json`, bounded to `<= 2 MiB` and `<= 4,096` patterns, synced over TLS 1.2+ with `SHA256SUMS` verification, GitHub OIDC SLSA v1 build-provenance attestation verification via `gh attestation verify` when `gh` is authenticated or enforced via `--require-attestation` / `preferences.require_attestation: true`, and fail-closed anti-poisoning validation from `TunedChaos/locaility-profiles` only during `locaility install`, `locaility update`, `llm-find get --download`, or `locaility profile sync`, never during inference; disable with `--offline` or `preferences.profile_sync: "off"`), user `preferences.profile_posture` / top-level `profile_posture` (`eco`/`balanced`/`quality`), user `model_profiles`, inline `models.<name>.profile`, and `by_task.<task>`. Applied at request time across `/v1/chat/completions`, `/v1/completions`, `/v1/messages`, and `/v1/responses` (never `/v1/embeddings`) under policy `fill_missing` (default), `clamp` (raising `max_tokens` only above `max_tokens_floor_above`, default 256, so tiny probes stay untouched), or `enforce` (local user config only; remote bundles cannot set `enforce`, `extra_body`, or raw `notes`). Clients control or bypass per-request behavior with `X-LOCAILITY-Profile: off | <posture>[:<policy>]` and `X-LOCAILITY-Task-Kind`; responses echo the applied summary in `X-LOCAILITY-Profile`. Per-model `max_rounds` overrides `gateway.task_fix_round_cap` for that model's task holds. Opt-in scrubbed local family benchmark contributions run only when the user invokes `locaility profile contribute <MODEL>`. Zero cloud API keys are ever stored in gateway config.
- gateway.task_hold_expiry_s: safety expiry for a task hold with no activity, in seconds (default 7200). Applies to local and remote holds alike.
- gateway.task_crash_grace_s: grace period after a local task's owner process exits before its hold is released, in seconds (default 300).
- gateway.task_heartbeat_expiry_s: a remote task (no local pid) must heartbeat within this many seconds or its hold expires (default 600).
- gateway.task_queue_grace_s: a queued task keeps its place in the FIFO task queue for this many seconds after its last request, in seconds (default 300).
- gateway.task_fix_round_cap: a task auto-releases its hold after this many completed rounds and is handed to cloud review (default 5).
- dashboard.live_content: whether the dashboard's live view (section 3.5) serves prompt and output content. Defaults to on when gateway.host is loopback-only (127.0.0.1, ::1, localhost, or unset) and off otherwise; an explicit value overrides either way. Content is only ever held in memory, never in the database or logs, and is served only per the live-content rules (issue #53: a configured admin token must be presented even from loopback, otherwise only loopback clients) even when on.
- queue_store: durable inspection store for queued prompts (issues #45 and #46). Defaults to `persist_queued_prompts: true` and `backend: "sqlite"` (`<state-dir>/queue.db` in WAL mode with `0600` permissions, separate from `locaility.db`). Set `persist_queued_prompts: false` or `backend: "memory"` to keep queued prompts strictly in memory without creating `queue.db`. For multi-instance or external storage, set `backend: "valkey"` with `url` (`valkey://` or `valkeys://` TLS; embedded URL credentials are rejected; pass `auth_token_env` referencing an environment variable and optional `ca_cert`). Prompts pass through `secret_guard` before storage, are removed immediately via RAII guards on completion/disconnect/cancel/timeout, and any rows left behind by a crash are marked `interrupted` on restart (never auto-replayed). Incomplete rows expire after `interrupted_ttl_s` (default 86400s; `0` disables), while completed rows expire independently after `completed_ttl_hours` (or `completed_ttl_s`, inheriting `interrupted_ttl_s` when omitted; `0` disables) so resolved entries can auto-prune earlier while unresolved items remain visible.
- bench: optional throughput benchmark settings under `bench.speed` (issue #85): `window_start` (default `"02:00"`), `window_end` (default `"08:00"`), `modes` (default `"both"`), `repeats` (default `5`), `pp` (default `512`), `tg` (default `128`), `nice` (default `19`), and `busy_timeout_s` (default `1800`). Requests tagged `X-LOCAILITY-Agent: locaility-bench` are excluded from usage, ROI, history, and strategy aggregates.
- router: optional closed-loop probabilistic bandit router settings (`enabled`: default `true`; `cost_profile`: `"cheapest"`, `"balanced"` default, or `"fastest"`; `default_urgency`: `"interactive"`, `"normal"` default, or `"background"`; `interactive_max_latency_s`: default `45.0`; `prior_strength`: default `5.0`; `max_effective_samples`: default `100.0`; `ewma_alpha`: default `0.20`; `min_mature_samples`: default `10.0`; `min_bypass_samples`: default `5`; `cloud_bypass_enabled`: default `true`; `proxy_cloud_bypass_action`: `"headers_only"` default or `"reject"`; `exploration_max_tier`: `"medium"` default; `exploration_budget_ratio`: default `0.10`; `discovery` trust allowlist block). Setting `"router": {"enabled": false}` switches immediately back to legacy deterministic selection.

## 5. Queue and swap semantics

These rules are normative.

1. Admission. Unknown model: 404. Model fits no slot: 413. Queue for that model at max_queue: 429. Otherwise the request joins the tail of that model's FIFO queue with its arrival time.
2. Dispatch. A model is dispatchable when it is ready in a slot and the slot has in_flight below max_concurrency. When only one ready replica exists, dispatch takes a zero-overhead `single-slot` fast path. When multiple ready slots have free capacity, dispatch ranks them by predicted completion ETA in `"adaptive"` mode (once all competing candidates have at least `min_samples` observations) or by capacity-normalized `in_flight / (max_concurrency * node_weight)` during cold start or in `"weighted"` mode, with optional soft KV-prefix affinity (always subordinate to explicit `X-LOCAILITY-Task` holds). Requests leave a model's queue strictly in arrival order.
3. Placement. When the head of a model's queue cannot dispatch because the model is not loaded (or because `max_replicas > 1`, all ready replicas are saturated, an empty fitting slot exists, and the scale-out ETA gate confirms waiting on warm replicas beats cold-loading), the scheduler picks a slot: first an empty slot that fits (smallest that fits), else (only when no replica is loaded yet) an evictable slot that fits. A slot is evictable when it has in_flight 0 and its model has no waiting requests. Among evictable slots, the least recently used goes first.
3b. Busy-slot, prompt/context/history-aware, hierarchical facet, and multi-node selection (`model: "auto"`, `llm-use pick --plan`, `llm-use plan-task`, `locaility_pick`, `locaility_plan`). Selection inspects prompt complexity signals, code/DSL fences (`rust`, `sql`, `svelte`, `gdscript`, `glsl`, `verilog`, `lean4`, `#usda`, `openscad`, `svg`, etc.), MCP tool schemas (`blender_*`, `openusd_*`, `kwin_*`, `browser_*`, `cad_*`, `rdkit`, `ledger`), and multimodal request blocks (`image_url`, `input_image`, `input_audio`, `video_url`) to infer a hierarchical capability facet (`domain/subdomain/specialty`, overridable via `X-LOCAILITY-Facet` or `facet`) and required modalities (`strict_modality_gate: true` when binary media blocks or explicit GUI/multimodal contracts are present so text-only models are hard-filtered at Tier 1). The probabilistic bandit fuses per-node `model_scorecards` with ancestor-to-leaf Empirical-Bayes shrinkage across `facet_scorecards` (`root -> subdomain -> leaf`, shrinkage constant `tau = 5.0` plus decaying model-card specialty affinity priors) so niche fine-tunes outrank larger generalists on their specialty while zero-run sibling specialties inherit empirical parent priors. Deterministic failover precedence remains intact: (1) warm idle healthy ideal-tier slot that satisfies required modalities and context, (2) idle dedicated CPU slot for `small` tier or idle empty/warm compatible slot on another healthy node when the primary warm slot is saturated, (3) warm busy reuse when no idle compatible alternative exists (respecting `--allow-swap`). Multi-step strategy selection (`--plan` / `--allow-chain`) chooses `single-small`, `single-large`, swap-cost-gated `chain` (`draft -> critique -> revise`), or `parallel` fan-out across idle slots. Unhealthy nodes are excluded whenever healthy candidates exist. JSON output preserves `model`, `tier`, `loaded_slot`, `would_swap`, `reason` and adds `node`, `slot`, `in_flight`, `max_concurrency`, `busy`, `parallel_ready`, and `facet` (when resolved).
4. Fairness across models. When several models are waiting for slots, the one whose head request arrived first is placed first. A model is never evicted while it has waiting or in-flight requests, so a swap only happens when the current model has gone idle. This prevents thrashing between two busy models: each drains its queue before giving up the slot.
5. Swap. Swap means unload the old model (state unloading), then load the new one (state loading). Only one load runs per slot at a time; requests for a model that is already loading wait for that load rather than starting another. With the llamacpp runtime, slots share one router process and load or unload through its API; with vllm, sglang, and mlx, each slot runs its own server process on its own port (backend_port plus slot index).
6. Load failure. The slot goes to state error and then empty. For transient backend failures, every request waiting for that model gets 502 and the next request tries again. For permanent physical capacity failures (HTTP 413 `hardware_capacity_exceeded`), the coordinator records a per-node capacity block (cleared on the next verified `/hardware` probe): if another healthy fitting slot exists, queued waiters stay queued and fail over to it; otherwise waiting requests fail immediately with 413 `hardware_capacity_exceeded`.
7. Timeouts. A request still queued after queue_timeout_s gets 503 and is removed. Time spent proxying is not limited by the gateway; clients set their own timeouts.
8. Client disconnect. A queued request whose client disconnects is removed from the queue. A disconnect during proxying closes the backend connection and frees the concurrency slot.
9. Active queue vs durable prompt store. Scheduler dispatch state (waiting tickets, in-flight counts, slot assignments) lives only in memory: VecDeque per model behind the scheduler lock, tokio channels to wake waiters, and queued jobs are never auto-replayed after a crash. For dashboard inspection and crash visibility, queued prompt metadata and redacted prompt text are mirrored into the separate `QueueStore` (`queue.db` WAL `0600` by default, optional Valkey, or memory-only when `queue_store.persist_queued_prompts: false`), cleaned up via RAII guards on completion/cancel/disconnect/timeout, and converted to `interrupted` rows on startup after a crash so users can copy or dismiss them. On start the gateway assumes every slot is empty, asks each backend what it has loaded, and adopts what it finds. Task holds are persistent (see Task holds below), because a task must keep its slot across restarts.
9b. Queued prompt cancellation (`POST /admin/queue/{request_id}/cancel`, `llm-use cancel`). Cancelling a queued request checks and marks cancellation atomically under the scheduler lock before dispatch: if the request is still waiting, it is removed from the queue and its waiter wakes immediately with HTTP `410 Gone` (`code: "prompt_cancelled_by_user"`, `retryable: false`, `do_not_resubmit: true`, `X-LOCAILITY-Cancelled: true`, `X-LOCAILITY-Do-Not-Retry: true`, optional `X-LOCAILITY-Cancel-Reason`, no `Retry-After`), emits `task.cancelled`, and fires any `X-LOCAILITY-Callback-Url`. If the request has already been dispatched and is running, cancellation is refused with `409 Conflict` (`prompt_already_running`) and execution continues undisturbed.
10. Idle unload. Optional gateway.idle_timeout_s (default 900 seconds; 0 disables): a ready slot with no traffic for that long is unloaded, checked every gateway.idle_check_interval_s. The evictable rule above protects in-flight work and queued requests, so the reaper only frees slots nothing is using. Unloading never releases a task hold (rule 13). llm-use down releases every task hold (rule 15), unloads everything, and stops backends.

### Task holds

A task is a unit of agent work the client labels with the X-LOCAILITY-Task header. When a request carries a task id, the gateway binds the task to the slot that serves it and writes a persistent task hold, so the same slot serves the whole task across its requests, fix rounds, and gateway restarts. Unlike the per-model request queue in rule 9, which lives only in memory, holds and the blocked-task list are stored in the task_holds and task_queue tables (section 7.3) and reloaded on startup. Holds are per slot: with several slots, one task can hold a slot while other slots serve other tasks.

11. Claim. A request whose task has no hold yet claims a free, fitting slot at dispatch: the scheduler marks the slot held by that task and writes the task_holds row. A task never displaces a slot claimed by another task.
12. Task queue. A task with no hold is mirrored into the FIFO task_queue (ordered by queued_at) while any slot that fits its model is claimed by another task. The gateway removes the ticket when the task dispatches to an unclaimed or own-claimed fitting slot, or fails, so the queue lists only tasks actually waiting. A task that reconnects within gateway.task_queue_grace_s keeps its place.
13. Heavy-job unload. The idle reaper and explicit unloads may unload the model from a held slot (state empty) but never release the claim. The owning task's next request reloads into the same slot. This is how a task that runs a heavy build, test, or media job between model calls keeps its place while the machine frees memory.
14. Rounds and auto-release. Each completed request counts one round (rounds += 1); X-LOCAILITY-Task-Step sets steps_done to max(steps_done, step). The hold auto-releases once steps_done reaches X-LOCAILITY-Task-Steps, or once rounds reaches gateway.task_fix_round_cap, after which the task is handed to cloud review.
15. Explicit release. A client ends a hold with POST /admin/tasks/{id}/release (llm-use release TASK); bare llm-use down calls POST /admin/tasks/release-all first, so an unload never leaves a slot claimed.
16. Crash and heartbeat. A local hold (X-LOCAILITY-Task-Pid present) is released once the owner process is gone and the hold has been idle past gateway.task_crash_grace_s. A remote hold (no pid) expires if it goes idle past gateway.task_heartbeat_expiry_s without a POST /admin/tasks/{id}/heartbeat. Any hold idle past gateway.task_hold_expiry_s expires regardless.
17. Restart. On startup the gateway reloads every task_holds row and re-applies the slot claims, so a restart does not hand a claimed slot to another task. A hold whose owner crashed stays claimed until the sweep in rule 16 expires it.

## 6. Usage logging

Every proxied request writes one usage row when it finishes (not when it is queued): ts (UTC ISO 8601), kind ("local"), agent, tag, model, slot, endpoint, status, outcome, prompt_tokens, completion_tokens (from the backend's "usage" object, or the final stream chunk when present, else null), queue_ms, latency_ms, stream. Requests that end without reaching a backend (queue_full, queue_timeout, backend_error, disconnected) are recorded too, with their outcome, so queue history is visible. POST /admin/usage/skip writes a row with kind "skip" and a reason. The local ratio is local requests that reached a backend divided by those plus skips.

Prompt and response text is never stored.

## 7. Storage

### 7.1 What is persisted and what is not

| Data | Where | Why |
|---|---|---|
| Static settings (ports, slots, models, capabilities, timeouts, nodes) | Config file (`config.json` or `config.toml`), user-edited | Rarely changes, human-owned. |
| Active dispatch queue, in-flight counts, slot assignments | Memory only | See section 5, rule 9. |
| Queued prompt inspection and crash recovery | Separate `queue.db` table `queue_entries` (mode `0600`, or optional Valkey, or memory-only when `queue_store.persist_queued_prompts: false`) | Dashboard Upcoming view and post-crash copy/dismiss without auto-replay (rule 9). |
| Task holds and blocked-task queue | `locaility.db` tables `task_holds` and `task_queue` | A task keeps its slot claim across requests, restarts, and crashes (section 5, Task holds). |
| Finished request records, cloud spend, effort, and queue/resource history | `locaility.db` tables `usage`, `cloud_usage`, `effort_events`, `resource_samples` | Counts-only ROI reports and `/dashboard` history charts. |
| Host telemetry, OOM forensics, energy, benchmarks, throughput speed runs, scorecards, and downloads | `locaility.db` tables `monitor_samples`, `monitor_events`, `energy_samples`, `node_energy_samples`, `benchmarks`, `speed_benchmarks`, `model_scorecards`, `facet_scorecards`, `harness_scorecards`, `downloads` | Survives restarts for forensics, coordinator and remote worker energy integration, challenger history, throughput history, per-node empirical model, hierarchical facet, and joint `(model, harness)` bandit posteriors, and download tracking. |

### 7.2 Engine and settings

The gateway uses rusqlite with the bundled SQLite build (no system library needed). Every connection runs:

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA cache_size = -2000;   -- about 2 MB page cache, hard cap
PRAGMA mmap_size = 0;        -- plain read and write calls, no memory-mapped database pages
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
```

mmap stays off on purpose: llama.cpp memory-maps GGUF weight files, and a database that also maps its pages into the page cache competes with them. Writes are batched or done off the request path so a slow disk never delays proxying.

Considered alternative: redb (pure Rust key-value store) with postcard serialization, which has a similarly small footprint and no C dependency. SQL won because the two main readers are filters and aggregates: the model finder filters by capability, memory fit, and installed state, and the usage report groups by model, agent, tag, and day. Both are one SQL query each and would be hand-written scans over a key-value store.

### 7.3 Frozen schema (v4 `locaility.db`, v1 `queue.db`)

The authoritative column-level schema manifest for both `locaility.db` (schema version `4`, containing `schema_version`, `schema_migrations`, `usage`, `cloud_usage`, `effort_events`, `resource_samples`, `energy_samples`, `node_energy_samples`, `downloads`, `task_holds`, `task_queue`, `benchmarks`, `speed_benchmarks`, `model_scorecards`, `facet_scorecards`, `harness_scorecards`, `monitor_samples`, and `monitor_events`) and `queue.db` (schema version `1`, containing `schema_version`, `schema_migrations`, and `queue_entries`) is frozen in `docs/interface-contract.json` and enforced by `gateway/tests/interface_freeze.rs` and `scripts/check-interface-freeze.sh`. Startup migrations run forward automatically and reject newer-than-supported database versions fail-closed; see `docs/migrations.md`. Core tables:

```sql
-- locaility.db (schema_version 4, counts and telemetry only; zero prompt text)
CREATE TABLE schema_version (version INTEGER NOT NULL);
CREATE TABLE schema_migrations (
  version     INTEGER PRIMARY KEY,
  applied_at  TEXT NOT NULL,
  description TEXT NOT NULL
);

CREATE TABLE usage (                -- one row per finished request or skip
  id                   INTEGER PRIMARY KEY,
  ts                   TEXT    NOT NULL,              -- UTC ISO 8601, when it finished
  kind                 TEXT    NOT NULL CHECK (kind IN ('local', 'skip')),
  agent                TEXT    NOT NULL DEFAULT 'unknown',
  tag                  TEXT,
  model                TEXT,
  slot                 TEXT,
  endpoint             TEXT,
  status               INTEGER,                       -- HTTP status returned to the client
  outcome              TEXT,                          -- ok, backend_error, queue_timeout, queue_full, disconnected
  prompt_tokens        INTEGER,
  completion_tokens    INTEGER,
  queue_ms             INTEGER,
  latency_ms           INTEGER,
  stream               INTEGER NOT NULL DEFAULT 0,
  reason               TEXT,                          -- skip rows only
  ttft_ms              INTEGER,
  rounds               INTEGER,
  task_id              TEXT,
  clean_first_pass     INTEGER,
  cached_prompt_tokens INTEGER,
  is_retry             INTEGER
);
CREATE INDEX usage_ts    ON usage (ts);
CREATE INDEX usage_model ON usage (model, ts);
CREATE INDEX usage_agent ON usage (agent, ts);
CREATE INDEX usage_task  ON usage (task_id);

CREATE TABLE cloud_usage (          -- cloud spend and escalation tracking per task
  id            INTEGER PRIMARY KEY,
  ts            TEXT    NOT NULL,
  agent         TEXT    NOT NULL DEFAULT 'unknown',
  task_id       TEXT    NOT NULL,
  model         TEXT,
  tag           TEXT,
  tokens_in     INTEGER NOT NULL DEFAULT 0,
  tokens_out    INTEGER NOT NULL DEFAULT 0,
  cached_tokens INTEGER NOT NULL DEFAULT 0,
  reason        TEXT,
  escalation    INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE downloads (
  id           INTEGER PRIMARY KEY,
  model        TEXT NOT NULL,
  source       TEXT NOT NULL,
  state        TEXT NOT NULL CHECK (state IN ('pending', 'running', 'done', 'failed', 'cancelled')),
  bytes_total  INTEGER,
  bytes_done   INTEGER,
  started_at   TEXT,
  finished_at  TEXT,
  error        TEXT
);

CREATE TABLE task_holds (             -- one row per (task, slot) claim; section 5
  task_id        TEXT NOT NULL,
  slot_name      TEXT NOT NULL,
  model          TEXT,
  owner_pid      INTEGER,                    -- local owner; NULL means remote (heartbeat)
  owner_host     TEXT NOT NULL DEFAULT '',
  steps_declared INTEGER,
  steps_done     INTEGER NOT NULL DEFAULT 0,
  rounds         INTEGER NOT NULL DEFAULT 0,
  created_at     REAL NOT NULL,
  last_seen      REAL NOT NULL,
  PRIMARY KEY (task_id, slot_name)
);
CREATE INDEX task_holds_last_seen ON task_holds (last_seen);

CREATE TABLE task_queue (             -- blocked tasks in FIFO order; section 5
  task_id   TEXT NOT NULL PRIMARY KEY,
  model     TEXT NOT NULL,
  queued_at REAL NOT NULL,
  last_seen REAL NOT NULL
);

-- queue.db (schema_version 1, private mode 0600, opt-out via queue_store.persist_queued_prompts: false)
CREATE TABLE queue_entries (
  request_id     TEXT PRIMARY KEY,
  model          TEXT NOT NULL,
  endpoint       TEXT NOT NULL DEFAULT '',
  agent          TEXT NOT NULL DEFAULT '',
  task_id        TEXT,
  step           INTEGER,
  steps_declared INTEGER,
  prompt_preview TEXT NOT NULL DEFAULT '',
  prompt_full    TEXT NOT NULL DEFAULT '',
  status         TEXT NOT NULL,
  enqueued_at_ms INTEGER NOT NULL,
  updated_at_ms  INTEGER NOT NULL,
  slot           TEXT,
  node           TEXT,
  prompt_uuid    TEXT,
  retry_count    INTEGER NOT NULL DEFAULT 0,
  replay_body    TEXT,
  retry_output   TEXT
);
```

See `docs/interface-contract.json` for the complete column definitions of `effort_events`, `resource_samples`, `energy_samples`, `node_energy_samples`, `benchmarks`, `speed_benchmarks`, `model_scorecards`, `facet_scorecards`, `harness_scorecards`, `monitor_samples`, and `monitor_events`.

Retention: usage rows are kept; a user command can prune by age. The database stays small (a usage row is well under 200 bytes, so a million requests is roughly 150 MB at most, and typical home use is a few MB per year).

The gateway imports an existing usage.jsonl (written by older llm-ask versions) once on first start.

### 7.4 Memory footprint

- Target: under about 10 MB resident memory at idle and under light load, including the 2 MB SQLite cache.
- The gateway never opens, reads, or maps model weight files; only the backends touch them.
- Request and response bodies are streamed through, not buffered, except for scanning the final usage chunk.
- The queue holds only small ticket structs; bodies of waiting requests stay in the client connection until dispatch where the framework allows it.
- The database stays small (see 7.3), and with mmap off it adds nothing to the page cache beyond normal file reads.

## 8. Conformance tests

`gateway/tests/` is black-box (`gateway_http.rs`, `http_security.rs`, `events_and_history.rs`, `cli_and_version.rs`, `interface_freeze.rs`, `protocol_conformance.rs`, `queue_cancel.rs`, `strategy_placement.rs`, `platform_installer.rs`, `self_update_completions.rs`, `chaos_soak.rs`). Each integration test starts an in-process fake OpenAI-compatible backend (`gateway/tests/common/mod.rs`), writes a config using runtime `"static"` pointing at it, and launches the compiled `locaility-gateway` binary via `cargo test --manifest-path gateway/Cargo.toml --locked`.

Storage is not part of the HTTP contract; the suite verifies health, config reload, `/v1/models`, 404 and 400 errors, proxying with usage passthrough, streaming passthrough, FIFO order under a concurrency cap of one, swap only after the slot is idle, 429 on a full queue, 503 on queue timeout, usage records and skip records, admin slots/queue/load/unload, localhost Host/CSRF/Content-Type/SSRF hardening, events SSE/wait/webhooks, TTFT/rounds/history, dashboard WebSocket snapshots and live feeds, and standalone zero-Python CLI execution.

## 9. Open questions

- Whether priority lanes (for example interactive before batch) are worth adding on top of FIFO.
- Whether to manage a separate embeddings server outside the slot budget.
