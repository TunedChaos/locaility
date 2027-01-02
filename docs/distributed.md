# Distributed and Multi-GPU Inference in LocAIlity

LocAIlity supports two complementary ways to scale across multiple GPUs and networked machines:

- **Mode A (Scale-Out Multi-Slot / Multi-Node Pool)**: one coordinator gateway (the standalone Rust `locaility-gateway` multi-call binary driving backends and `locaility-node` directly) schedules slots across multiple GPUs on one host and/or multiple networked machines (`locaility-node`), routing requests to ready replicas with least-in-flight load balancing and optional replica scale-out (`max_replicas`).
- **Mode B (Scale-Up Cross-Node Sharding)**: automated cross-node sharding for splitting a single model that exceeds any single node's VRAM across multiple machines via authenticated loopback `llama.cpp` RPC over a ChaCha20-Poly1305 AEAD tunnel on port `18770`, plus opt-in experimental `vLLM` + Ray and `SGLang` multi-node hooks (`--allow-experimental-distributed`) and `MLX` distributed config flags.

## 1. Mode A vs Mode B: When to Use Which

| Goal | Mode | Interconnect needed | Status |
|---|---|---|---|
| Run 2-4+ models or 2-4 replicas concurrently across 2/3/4 GPUs on one box | Mode A (same-host slots) | PCIe / NVLink | Ready |
| Pool GPUs on a workstation, Mac Studio, and GPU server over LAN / Tailscale | Mode A (`locaility-node`) | Gigabit Ethernet, Wi-Fi, Tailscale, WireGuard | Ready |
| Serve one 70B-671B model larger than any single machine's VRAM | Mode B (cross-node sharding) | Low-latency LAN / 10GbE / RoCE / InfiniBand | Ready (CI-verified `llama.cpp` RPC; experimental `vLLM` + Ray / `SGLang`) |

Why Mode A works well over ordinary LAN or WireGuard/Tailscale: **weights never cross the network during inference**. Each node loads models onto its own GPUs; only HTTP prompts and streamed tokens travel between the coordinator gateway and the node's backend.

## 2. Same-Machine Multi-GPU Isolation and Targeting

When one machine has 2, 3, 4, or 8 GPUs (homogeneous or mixed):

1. **Vendor-neutral GPU isolation**: each slot sets explicit GPU visibility variables when its process spawns (`SingleModelServer.gpu_env()` and `LlamaCppRouter.gpu_env()`):
   - NVIDIA: `CUDA_VISIBLE_DEVICES` (integer indices like `0,1` or GPU UUIDs like `GPU-...`)
   - AMD ROCm: `HIP_VISIBLE_DEVICES` and `ROCR_VISIBLE_DEVICES`
   - `llama.cpp` Vulkan: `GGML_VK_VISIBLE_DEVICES`
   - Explicit `slots[].gpus` pins a slot even in 1-slot configurations (for example, keeping `slot1` on GPU `1` while leaving GPU `0` for display or another workload).
2. **Why odd GPU counts (like 3x H100) do not use TP=3**:
   - Tensor parallelism splits attention heads and KV heads across GPUs. Most popular models have 8, 16, 32, or 64 KV heads, which do not divide evenly by 3.
   - When `gpu_count` is not a power of two (for example 3 or 6 GPUs), `locaility plan` uses **pipeline parallelism** (`pipeline_parallel_size`, `--pipeline-parallel-size` in vLLM, `--pp-size` in SGLang) for the 1-slot layout, and for 3 GPUs also offers **`2-mixed`**: `slot1` on GPUs `[0, 1]` (`tensor_parallel_size: 2`) plus `slot2` on GPU `[2]` (`tensor_parallel_size: 1`).
3. **Heterogeneous GPUs** (for example an 80 GB H100 plus a 24 GB RTX 4090):
   - `locaility plan` offers a per-GPU isolated layout (`1` slot per GPU) where each slot gets its own `gpus: [index]` and its own per-GPU VRAM budget (after 15% / min 2 GiB headroom), so a 70B model will not try to fit on the 24 GB card.

## 3. Load Distribution Across GPUs and Nodes

The Rust gateway scheduler (`crates/locaility-server/src/scheduler/scheduler.rs`) applies these rules:

- **Pinning (`models.<name>.pin`)**: accepts either a single slot name or slot UUID (`"local-gpu"`, `"worker-gpu"`, or a 36-char UUID / 8+ hex prefix) or a list (`["local-gpu", "worker-gpu"]`). Entries prefixed with `node:` (for example `"node:workstation"` or `"node:<worker_uuid>"`) match any slot on that node, `device:` entries (`"device:gpu"`, `"device:cpu"`) match the slot's effective device tier, and `tag:` entries (for example `"tag:fast"`) match any slot whose node carries that tag in its `nodes.<name>.tags` list. List entries are OR-ed: a slot accepts the model when any pin matches. Coordinator slot names must be unique across `slots[]`, and default names (`local-gpu`, `local-cpu`, `worker-gpu`, `worker-<node>-gpu`) always sort `local-*` first and `worker-*` second across APIs, UI, and equal-score routing ties.
- **Capacity-normalized weighted least-load**: when `gateway.load_balancing.mode` is `"weighted"`, or during adaptive cold-start before every competing ready replica has at least `min_samples` completions (default `3`), the scheduler ranks free ready slots by `slot.in_flight / (slot.max_concurrency * node_weight)` (normalized by each slot's concurrency cap and node weight, with ties broken by node `priority`, raw `in_flight`, and slot order). Node-level placement (`replica_policy`) and `GET /admin/nodes` (`load_ratio`) use the same capacity-normalized ratio `sum(in_flight) / (sum(max_concurrency) * node_weight)`. Single-slot deployments take a zero-overhead `single-slot` fast path.
- **LLM-aware adaptive throughput scoring (`gateway.load_balancing.mode: "adaptive"`, default)**: tracks bounded in-memory per-(slot, model) EWMA throughput (`ewma_tok_s`), time to first token (`ewma_ttft_ms`), cold-load time (`ewma_load_ms`), and consecutive errors, seeded on startup from recent `usage` rows in `locaility.db`. Once competing ready replicas are warm (`samples >= min_samples`), dispatch picks the slot with the lowest predicted completion ETA (`est_wait_ms + est_request_ms`), scaled by an exponential error-backoff penalty on failing slots (`2^min(errors, 4)`). Config hot-reloads via `POST /admin/reload`.
- **Privacy-safe KV-prefix affinity (`prefix_affinity: true`, default)**: before dispatch (after `secret_guard` and thought-signature sanitization), the gateway hashes a bounded normalized prefix (system prompt + sorted tool names, falling back to the initial user message when system+tools are short) or an explicit `X-LOCAILITY-Session` header into a 64-bit integer and drops the raw text immediately. Follow-up turns stick to the affine replica when its predicted ETA stays within `best_other_score + prefill_saving_ms` (capped by `affinity_max_wait_ms`, default `1500` ms); otherwise the request spills cleanly to the best sibling. Unloads, swaps, node drops, and TTL expiry invalidate affected affinity entries, and explicit `X-LOCAILITY-Task` holds always take precedence.
- **Queue-ETA vs cold-load replica scale-out gate (`models.<name>.max_replicas`, default `1`)**:
  - Default `1` preserves single-instance behavior: a loaded model serves from one slot and does not consume additional slots.
  - When `max_replicas > 1`, if all currently ready slots for that model are saturated (`in_flight >= max_concurrency`) and an **empty** fitting slot is available, the scheduler checks whether waiting on warm replicas beats cold-loading a new replica (`best_ready_wait_ms > max(scale_out_min_wait_ms, cold_load_ms * scale_out_load_factor)` or `queued >= scale_out_queue_depth`). Short bursts stay on warm replicas (incrementing `scale_out_skips`), while sustained queues expand into idle/empty capacity up to `max_replicas` without evicting other warm models.
  - **Replica placement policy (`models.<name>.replica_policy`, default `"spread"`)** decides which node receives a new replica: `"spread"` prefers nodes without an existing replica of the model, then the least loaded node; `"pack"` prefers the node that already runs one (keeps replicas concentrated); `"prefer_local"` prefers the `local` node first, then the least loaded. Unknown policy strings fall back to `"spread"`.
- **Heterogeneous virtual model pools (`pools.<name>`)**: group different models across heterogeneous nodes under one virtual model ID (for example `"pool:code": { "strategy": "quality_first", "models": ["qwen-35b", "qwen-7b"], "overflow_wait_ms": 4000 }`). Strategies are `"quality_first"` (ordered preference with overflow when primary wait exceeds `overflow_wait_ms`), `"fastest"` (lowest predicted `est_wait_ms` across healthy ready members), and `"weighted"` (deterministic golden-ratio spread by `weights`). Advertised pools (`advertise_in_models: true`, default) appear in `GET /v1/models` with `owned_by: "local-pool"`. Responses carry `X-LOCAILITY-Pool`, `X-LOCAILITY-Resolved-Model`, and `X-LOCAILITY-Route` (`single-slot`, `weighted`, `adaptive`, `affinity`, or `pool-overflow`). If a primary pool member's node fails mid-request, failover retries once on the next healthy member model and rewrites the upstream `"model"` field cleanly.
- **Hybrid per-model external OpenAI passthrough (`models.<name>.url`)**: any model in a native runtime (`llamacpp`, `vllm`, `sglang`, `mlx`) can set `url` (with optional `api_model` and `allow_plaintext: true` for off-host HTTP) to proxy through the gateway's secret guard, usage ROI log, and pools to an externally managed server such as Ollama, LM Studio, KTransformers, or an AirLLM HTTP wrapper without spawning or stopping external processes (pin it to a dedicated low-memory slot so it never evicts warm native GPU slots). For oversized single-host GGUF/MoE models, `allow_disk_offload: true` opts into `llama.cpp` `mmap` disk streaming from NVMe SSD (see `docs/resources.md`).

### Load-balancing and pool configuration reference

```json
{
  "gateway": {
    "load_balancing": {
      "mode": "adaptive",
      "ewma_alpha": 0.25,
      "min_samples": 3,
      "prefix_affinity": true,
      "prefix_bytes": 2048,
      "affinity_ttl_s": 600,
      "affinity_max_entries": 4096,
      "affinity_max_wait_ms": 1500,
      "scale_out_min_wait_ms": 2000,
      "scale_out_load_factor": 1.5,
      "scale_out_queue_depth": 2
    }
  },
  "pools": {
    "pool:code": {
      "strategy": "quality_first",
      "models": ["qwen4", "qwen-small"],
      "overflow_wait_ms": 4000,
      "advertise_in_models": true
    }
  }
}
```

## 4. Networked Multi-Node Setup (Mode A)

### Step A: Start `locaility-node` on each worker machine

Set a shared bearer token in the environment (never commit or store it in `config.json`) and start the worker node agent:

```sh
export LOCAILITY_NODE_TOKEN="replace-with-random-secret"
locaility-node --host 0.0.0.0 --port 18770 --advertise-host 198.51.100.20
```

- `--advertise-host` is the IP or Tailscale/LAN hostname the coordinator gateway can reach. When omitted on a non-loopback `--host`, the agent uses `--host`.
- **Remote Web Control Panel & fail-closed RCE boundary (`--allow-remote-host-priv`):** `locaility-node` exposes bearer-authenticated and HMAC-signature-guarded `/control/{state,config,backups/restore,models,system}` endpoints proxied by the coordinator at `/admin/nodes/{name}/control/*` (and MCP `locaility_config` `node_show` / `node_set`) so operators can inspect, diff, hot-reload, stage-for-idle, roll back `config.json.locaility-bak-*` snapshots, prune models, run `doctor`, and trigger BatchMode SSH `locaility-node` service restarts directly from `/dashboard/control?node=<worker>`. By default, executable binary and script paths (`server_bin`, `server_args`, `python`, `tools`, `storage_pools`, `models.*.run`/`pip`) fail closed over HTTP with `403 node_host_priv_disabled` unless the worker was started with `--allow-remote-host-priv` (or local on-disk `node.allow_remote_host_priv: true`), and self-privilege flags (`allow_remote_host_priv`, `allow_downloads`) can never be enabled over HTTP.
- Security guard: `locaility-node` refuses to bind to a non-loopback address unless `LOCAILITY_NODE_TOKEN` (or `--token-env`) is set, or `--allow-insecure-lan` is explicitly passed.
- **First-class service installation, systemd hardening, and SSH provisioning:**
  - **One-command remote SSH setup (from the primary coordinator):** run `locaility node add worker-a --ssh ops@198.51.100.20` (interactive TTY wizard, `--dry-run --json`, or MCP `locaility_node`). It delivers a SHA-256-verified release or coordinator binary, generates a 32-byte CSPRNG token into `0600` `~/.config/locaility/node.env` on the worker and `~/.config/locaility/remote-node.env` on the coordinator, installs the worker service, registers `nodes.worker-a` and remote `slots[]`, and hot-reloads `/admin/reload` without restarting `locaility-gateway`. Manage nodes afterwards with `locaility node list|status|edit|rotate-token|update|remove`.
  - **Local worker install (on the worker machine itself):** run `locaility install --role worker` and `locaility service install --node --advertise-host 198.51.100.20` (pass `--system` under `sudo` for `/etc/systemd/system/locaility-node.service`, or keep the default `--user` unit and enable `loginctl enable-linger $USER` so the user unit survives SSH logout and reboots; `locaility doctor` checks `systemd_linger` automatically). Rendered systemd units always bind `--host 0.0.0.0` (so boot-time interface bring-up order never fails `bind()`) and set `StartLimitIntervalSec=0` in `[Unit]`. Running `locaility update` on a worker automatically restarts `locaility-node` once `busy_slots == 0`.

### Step B: Add `nodes` and slot `node` fields on the coordinator

In the coordinator's `config.json`:

```json
{
  "runtime": "vllm",
  "host": "127.0.0.1",
  "backend_port": 18766,
  "gateway": { "host": "127.0.0.1", "port": 18765 },
  "nodes": {
    "worker-a": {
      "url": "http://198.51.100.20:18770",
      "token_env": "LOCAILITY_NODE_TOKEN",
      "timeout_s": 900,
      "allow_plaintext": true,
      "models": ["llama-70b"]
    }
  },
  "slots": [
    { "name": "slot1", "node": "local", "gpus": [0, 1], "role": "general", "memory_gib": 136.0, "max_concurrency": 8, "tensor_parallel_size": 2 },
    { "name": "slot2", "node": "worker-a", "gpus": [0, 1], "role": "general", "memory_gib": 136.0, "max_concurrency": 8, "tensor_parallel_size": 2 }
  ],
  "models": {
    "llama-70b": {
      "source": "meta-llama/Llama-3.3-70B-Instruct",
      "memory_gib": 120.0,
      "max_replicas": 2
    }
  }
}
```

When the coordinator loads `slot2`, `runtime_hook` (and `RuntimeController`) forwards the load/unload command to `worker-a` over HTTP; once loaded, the gateway proxies `/v1/chat/completions` directly to the returned `http://198.51.100.20:<port>` endpoint.

Plain http on a non-loopback host requires `"allow_plaintext": true` (shown above) because the coordinator refuses unencrypted node URLs by default. See section 6 (Transport Security) for the hardened https + request-signing setup.

### Node authentication: add, rotate, and revoke credentials

Every worker authenticates coordinators with a bearer token, and the coordinator can additionally verify each worker's identity with an optional `node_id`.

**Where credentials live.** Tokens are environment variables only. Never put a token in the repository or in `config.json`; the gateway and node agent warn on stderr if a config file embeds a literal `token` field under `nodes`. On systemd hosts, store the token in an `EnvironmentFile=` with mode `0600` owned by the service user:

```ini
# /etc/locaility/node.env  (chmod 600, owned by the locaility user)
LOCAILITY_NODE_TOKEN=replace-with-random-secret
LOCAILITY_NODE_ID=worker-a
```

**Per-node configuration.** Each entry under `nodes` names the environment variable that holds its token and, optionally, a stable identity:

```json
{
  "nodes": {
    "worker-a": {
      "url": "http://198.51.100.20:18770",
      "token_env": "LOCAILITY_NODE_TOKEN",
      "node_id": "worker-a",
      "timeout_s": 900
    }
  }
}
```

- `token_env`: the worker reads its accepted token(s) from this variable on the worker machine; the coordinator reads the outgoing token from the same variable name on the coordinator machine. The worker accepts a comma-separated list, which enables rotation (below).
- `node_id`: optional. When set, the worker echoes the id back in every JSON response body (`"node_id"`) and in the `X-Locaility-Node-Id` response header. The coordinator compares it in constant time and rejects the worker on mismatch with a clear error on stderr, so a rogue machine cannot impersonate a configured worker. On the worker, set the id with `--node-id ID` or the `LOCAILITY_NODE_ID` environment variable.
- `allow_plaintext`, `ca_cert`, `signing_key_env`: transport-security opt-ins documented in section 6 (TLS CA bundle, plaintext http opt-in, and a dedicated HMAC signing-key variable).
- `models`: optional list of model aliases staged or installed on the worker. `POST /admin/plan` (`llm-use plan-task`) probes live worker `GET /models` first and merges `nodes.<name>.models` as an offline or LAN-staged inventory fallback when assigning unloaded remote slots.

Authentication failures return a clear JSON error (`{"error": {"message": "...", "code": "unauthorized"}}`) and are logged to stderr on both sides with the request path and reason only. Token values are never logged or shown on the dashboard.

**Add a worker:**

1. Generate a strong random token on the worker: `openssl rand -hex 32`.
2. Put it in the worker's environment file (`LOCAILITY_NODE_TOKEN=...`) and start or restart `locaility-node` (optionally with `--node-id worker-a`).
3. Put the same token in the coordinator's environment for the variable named by that node's `token_env`, add the `nodes` entry (and optional `node_id`), and point a slot at the node with `"node": "worker-a"`.
4. Restart or reload the coordinator. Load a model into the slot to confirm the handshake.

**Rotate a token with zero downtime:**

1. On the worker, set the variable to the new and old tokens together: `LOCAILITY_NODE_TOKEN="<new>,<old>"` and restart the worker. Both tokens are accepted during the rotation window.
2. On the coordinator, switch the variable to the new token only and reload. Requests keep flowing because the worker still accepts the old token until step 3.
3. On the worker, drop the old token: `LOCAILITY_NODE_TOKEN="<new>"` and restart. The old token is now rejected.

**Revoke a worker:**

1. Remove the node's entry from `nodes` on the coordinator (and any slot that references it), then reload.
2. On the worker, clear or rotate its token and restart, or simply stop `locaility-node`. Any coordinator still presenting the old token gets a `401` with `invalid bearer token` logged to the worker's stderr.

### Step C (optional): let discovery find the nodes for you

Hard-coding machine names in `config.json` works, but for larger pools it is easier to keep the node list in a separate source the coordinator reads at startup, on demand, or on a refresh interval (implemented in `crates/locaility-server/src/node/node_discovery.rs`).

Add a `discovery` block to the coordinator's `config.json`:

```json
{
  "discovery": {
    "mode": "file",
    "file": "/etc/locaility/nodes.json",
    "seeds": ["worker-a", "worker-b"],
    "refresh_s": 60
  }
}
```

| Key | Default | Meaning |
|---|---|---|
| `discovery.mode` | `"static"` | `"static"` (no discovery; the `nodes` map is used as-is), `"file"` (JSON file), or `"env"` (JSON in an environment variable) |
| `discovery.file` | unset | Path to the discovery JSON file (required when `mode` is `"file"`) |
| `discovery.env_var` | unset | Environment variable holding the discovery JSON (required when `mode` is `"env"`) |
| `discovery.seeds` | `[]` | Node names or URLs probed for liveness at startup and on every `POST /admin/nodes/discover` |
| `discovery.refresh_s` | `0` | Seconds between background re-merge passes; `0` disables the refresh loop (a 0.25s floor is applied when set) |

The file (or env var value) accepts either shape:

```json
{
  "nodes": {
    "worker-a": { "url": "http://198.51.100.20:18770", "tags": ["fast"], "weight": 3.0, "priority": 5 },
    "worker-b": { "url": "http://198.51.100.11:18770" }
  }
}
```

or a bare array of `{name, ...}` entries:

```json
[
  { "name": "worker-a", "url": "http://198.51.100.20:18770", "tags": ["fast"], "weight": 3.0 },
  { "name": "worker-b", "url": "http://198.51.100.11:18770" }
]
```

Merge rules:

- Discovered nodes merge into the live config's `nodes` map, so the scheduler, health monitor, and controller see them without further plumbing.
- **Static config wins on name collision**: a node already present under `nodes` keeps its entry (url, token, transport settings) and the discovered entry is dropped, reported as `overridden`. Only genuinely new names are reported as `added`.
- Malformed entries are rejected with a clear error naming the node; a broken source never takes the gateway down (startup and refresh log the error and keep serving the static config; `POST /admin/nodes/discover` answers `400`).
- `discovery.mode` left at `"static"` (the default) is a complete no-op, so single-machine installs are untouched.

### Opt-in Coordinator Identity and LAN mDNS Advertisement

Coordinator identity and LAN service advertisement are opt-in. A single-machine or worker-only install opens no LAN listener and sends zero multicast packets unless you explicitly enable it.

- **Coordinator identity (`0600` Ed25519 keypair):** On first initialization (`locaility coordinator identity` or when `gateway.lan.enabled` is turned on), LocAIlity generates an Ed25519 keypair under `<state_dir>/identity/coordinator.key` and `<state_dir>/identity/coordinator.pub` with mode `0600`. The coordinator fingerprint is the SHA-256 digest of the raw 32-byte public key formatted as `sha256:<64-hex>`, paired with a stable 32-hex public ID (`id=<32-hex>`). No secrets or bearer tokens are ever placed in DNS-SD records.
- **Authenticated encrypted LAN listener (`gateway.lan`):** When enabled, the gateway binds a dedicated LAN listener (`gateway.lan.host`, default `0.0.0.0:18769`) speaking `locaility-lan-v1` (ephemeral X25519 key agreement signed by the coordinator Ed25519 key and encrypted with ChaCha20-Poly1305 AEAD, plus challenge-signed `GET /lan/identity` proof-of-possession). Local `/admin/*` and `/dashboard` routes remain bound strictly to loopback (`gateway.host:gateway.port`, default `127.0.0.1:18765`); any `/admin/*` or `/dashboard` request arriving over the LAN listener is rejected with `403 lan_admin_forbidden`.
- **DNS-SD / mDNS record (`_locaility._tcp.local.`):** When `gateway.lan.advertise` is `true` (and `preferences.networked_nodes` is `on`), the coordinator announces `_locaility._tcp.local.` (`PTR`, `SRV`, `TXT`, `A`, `AAAA`) on active private/link-local LAN interfaces (`gateway.lan.interfaces`, excluding loopback and virtual bridge/tunnel interfaces such as `lo`, `docker*`, `veth*`, `br-*`, `virbr*`, `utun*`, and `tun*`). Advertised TXT metadata includes `v=1`, `id=<32-hex>`, `fp=sha256:<64-hex>`, `proto=lan-aead-v1`, `api=1`, `ver=<VERSION>`, `role=coordinator`, and `slots=<ready>/<total>`. On graceful shutdown or `node.draining`, the advertiser broadcasts a `TTL=0` goodbye packet so LAN caches evict the record immediately.

```json
{
  "gateway": {
    "host": "127.0.0.1",
    "port": 18765,
    "lan": {
      "enabled": true,
      "host": "0.0.0.0",
      "port": 18769,
      "advertise": true,
      "display_name": "studio-coordinator",
      "advertise_host": "coordinator.example.local",
      "interfaces": [],
      "allowed_cidrs": ["192.0.2.0/24", "2001:db8::/64"]
    }
  }
}
```

| CLI command | Purpose |
|---|---|
| `locaility coordinator status [--json]` | Show coordinator fingerprint, LAN listener bind state, mDNS advertisement status, and active LAN interfaces. |
| `locaility coordinator identity [--json]` | Display (or initialize) the `0600` Ed25519 coordinator public key ID and `sha256:<64-hex>` fingerprint. |
| `locaility coordinator advertise <on\|off\|status> [opts]` | Enable, disable, or inspect `_locaility._tcp.local.` mDNS advertisement (`--host`, `--port`, `--name`, `--advertise-host`, `--interface`, `--enable-lan-listener`, `--yes`, `--json`). |

When `gateway.host` is loopback (`127.0.0.1`, `localhost`, or `[::1]`) and `gateway.lan.enabled` is not yet enabled, `locaility coordinator advertise on` stops and asks for confirmation before opening the encrypted LAN listener (`--yes` or `--enable-lan-listener` confirms non-interactively while keeping `/admin/*` and `/dashboard` on loopback).

### Client Coordinator Discovery, Selection, Pinning, and Failover

Client workstations and laptops can discover, verify, pin, and route inference to a trusted LAN or cross-VLAN coordinator without running heavy model weights locally:

- **Discovery sources (`gateway/src/lan/{resolver,it_discovery}.rs`):**
  1. **Local mDNS (`_locaility._tcp.local.`):** passive/one-shot LAN query across active private/link-local interfaces.
  2. **Unicast DNS-SD (`_locaility._tcp.<domain>`):** queries `SRV`, `TXT`, `A`, and `AAAA` records over standard unicast DNS for cross-VLAN and enterprise networks where multicast mDNS is filtered, sorted by RFC 2782 priority and weight. Generate bind-ready DNS records on the coordinator with `locaility coordinator print-dns --domain example.com --host coordinator.example.com`.
  3. **IT-provided JSON configuration (`--config-file` or `--config-url`):** reads a local JSON file or fetches an `https://` URL (`<= 5s` timeout, `<= 64 KiB` cap, zero auth headers, HTTP `3xx` redirects refused fail-closed). Generate a pre-pinned template on the coordinator with `locaility coordinator print-it-config --url lan://coordinator.example.local:18769`.
  4. **Manual URL / ID:** direct `lan://192.0.2.10:18769` or `https://coordinator.example.com:18765` target.
- **Untrusted discovery, `0600` persistence, and Ed25519 trust pinning (`<state_dir>/client_coordinator.json`):**
  - Every discovered record is treated as untrusted until pinned. No prompt text, credentials, or admin headers are ever sent to an unverified peer.
  - Selections and pins are saved atomically (`0600`, with `<state_dir>/backups/client_coordinator.<stamp>.json.bak` backups) across two explicit trust postures: **Pre-pinned** (`--fingerprint sha256:<64-hex>` or IT policy `require_pinned: true`, which disables TOFU) and **Trust-on-first-use (TOFU)** (displays the `sha256:<64-hex>` Ed25519 fingerprint and requires explicit user confirmation). Plaintext `http://` beyond loopback is refused unless `--allow-plaintext` is explicitly confirmed for that coordinator.
  - **IP roaming vs changed-key blocking:** if a pinned coordinator's IP changes via DHCP or mDNS, the client sends a fresh 16-byte CSPRNG `X-Locaility-Challenge` to `GET /lan/identity`; if the coordinator proves possession of the **same** pinned Ed25519 private key, the stored endpoint updates seamlessly. If a peer presents a **different** Ed25519 public key for a pinned ID or URL, LocAIlity blocks immediately with `coordinator_key_changed` (`409 Conflict` in `/admin/coordinators`) until the user explicitly runs `locaility coordinator forget <ID>`.
- **Precedence, nearest-healthy ordering, and sticky failover:**
  - Effective coordinator resolution follows strict precedence: (1) explicit CLI `--coordinator` flag -> (2) `LOCAILITY_GATEWAY_URL` environment variable -> (3) saved `<state_dir>/client_coordinator.json` selection (`local`, `manual`, or `auto`) -> (4) `local` loopback gateway (`127.0.0.1:18765`).
  - In `auto` mode (`locaility coordinator select auto`), `pick_nearest_healthy` orders **trusted** compatible candidates by: `local` host -> same IPv4 `/24` or IPv6 `/64` subnet -> lowest measured probe RTT -> deterministic lexicographic `id` tie-break. Busy coordinators (`queued > 0` or `running > 0`) remain healthy so queue traffic never flaps; down, draining, incompatible (`v != 1`), and untrusted candidates are excluded.
  - **Ordered trusted-only failover (`60s` sticky cooldown):** when a primary coordinator fails before accepting a request (TCP connect error, timeout, or HTTP `502`/`503` pre-accept), `execute_encrypted_with_failover` tries the user's configured `fallback_order` (trusted pins and/or `local` only, never untrusted discovered peers) and sticks to the working fallback for `failback_cooldown_s` (default `60` seconds) before retrying the primary. User-initiated HTTP `410 Gone` (`prompt_cancelled_by_user`) and mid-stream drops after request acceptance never retry or fail over.
- **Unified client surfaces:**
  - **CLI:** `locaility coordinator list|select|forget|print-dns|print-it-config`, `locaility install --coordinator <URL|ID> --coordinator-fingerprint sha256:<64-hex>` (preserving `--gateway`), and `llm-ask --coordinator <URL|ID>` (plus an interactive TTY picker when no local gateway or saved config exists; non-interactive scripts are unaffected).
  - **Dashboard & Admin API:** `/dashboard/nodes` (`Coordinator Discovery & Client Selection`, `#card-coordinators`) and `/dashboard/control?tab=nodes` (`NodesDiscoveryCard`), powered by loopback `GET/POST /admin/coordinators`.
  - **Read-only MCP (`locaility_coordinator`):** agents can inspect `status` and `list` discovered/trusted coordinators, while mutating actions (`select`, `trust`, `forget`, `advertise`) fail closed so agents cannot alter trust decisions without user consent.
  - **Loopback harness forwarding:** when a local `locaility-gateway` has a remote coordinator selected in `client_coordinator.json`, loopback `/v1/*` requests from existing local coding harnesses (wired to `http://127.0.0.1:18765/v1`) run through the local secret guard first and forward transparently over encrypted `locaility-lan-v1` (with `X-Locaility-Lan-Hop: 1` loop prevention) without requiring external harnesses to speak custom crypto.

### Approved LAN Worker Pairing (SAS Handshake, `0600` Credential Delivery, and Admin Approval)

Workers on the LAN can request to join a coordinator without SSH access or manually copying tokens, while keeping unapproved workers 100% isolated from routing and credentials:

- **Worker join request (`locaility node join` / `locaility install --role worker`):**
  - Loads or generates the worker's `0600` Ed25519 identity (`<state_dir>/identity/worker.{key,pub}`), temporarily announces `_locaility-join._tcp.local.` (`role=worker-join`, `v=1`, `id`, `fp`, zero secrets) only while active, and always transmits a `TTL=0` goodbye packet when the request is approved, rejected, expired, or cancelled.
  - Connects over `locaility-lan-v1` to `POST /pair/request`, completing a mutual X25519 ephemeral Diffie-Hellman + Ed25519 signed transcript handshake that binds both long-term identities and derives a single-use 6-digit `DDD-DDD` Short Authentication String (SAS) pairing code displayed on the worker terminal.
- **Isolated pending queue & anti-abuse limits (`<state_dir>/pairing/pending.json`, mode `0600`):**
  - Pending requests never enter `Config.nodes` or `Scheduler` slots. Each request expires after `300s`, locks out and invalidates after `3` failed SAS/fingerprint verification attempts, and enforces per-IP (`5` requests/minute) and global (`32` active pending) rate limits.
  - Case-insensitive name collisions against `"local"`, static, discovered, or existing paired nodes set `name_conflict: true` and require `--as <distinct-name>` on approval.
- **Admin CLI & Dashboard approval (`locaility node pending|approve|reject`, `/dashboard/nodes`):**
  - Inspect pending requests via `locaility node pending [--json]` or `/dashboard/nodes` (`Pending Worker Pairing Requests`, `#card-worker-pairing`, backed by loopback `GET /admin/nodes/pairing`, which never echoes the SAS code).
  - Approve with `locaility node approve <request-id|name> --code <DDD-DDD> [--as <node-name>]` (or `--fingerprint sha256:<64-hex>`) or in `/dashboard/nodes` (`POST /admin/nodes/pairing/{id}/approve`); reject with `locaility node reject <request-id|name> [--reason <text>]` (`POST /admin/nodes/pairing/{id}/reject`).
  - On approval, the coordinator mints a unique per-worker 32-byte bearer token and distinct 32-byte HMAC signing key in `0600` `<state_dir>/pairing/credentials.json` (never raw secrets in `config.json`), seals the bundle with ChaCha20-Poly1305 AEAD derived from the mutual X25519+Ed25519 transcript for authenticated `POST /pair/poll` delivery to `0600` `<worker_state_dir>/pairing/worker_credentials.json` (`require_signed: true`, `allow_plaintext: false`, `allow_downloads: false`, `allow_remote_host_priv: false`, and Mode B `allowed_coordinators`), registers the worker under `lan://<host>:18770` (`source: "paired"`, static wins on collision), and probes `/health` plus live `/hardware` (#60) to derive reserve-honoring slots without unloading or interrupting busy workers.

### Worker Revocation, Tombstones, Structured Trust Audit, and Manual LAN Firewall Reference

- **Coordinator revocation (`locaility node revoke <name|id|fingerprint> [--in-flight cancel|drain] [--reason <text>]`, `POST /admin/nodes/pairing/{id}/revoke`, and Dashboard `Revoke` on paired `NodeCard`s):**
  - Immediately removes the paired worker from routable `Config.nodes` and `Scheduler` placement, deletes its `LOCAILITY_PAIRED_*` secrets from `0600` `<state_dir>/pairing/credentials.json` and in-memory registries, tears down active Mode B sharded RPC (`/rpc/stop`) and experimental distributed (`/distributed/stop`) sessions, and applies the chosen in-flight policy: `cancel` (default, immediately aborting active requests dispatched onto that worker with reason `node_revoked`) or `drain` (allowing already-running requests to finish with zero new placement).
  - Delivers a best-effort Bearer + HMAC-signed `POST /pair/revoke` notice over `locaility-lan-v1` so the live worker immediately drops `0600` `worker_credentials.json`, flips its atomic `revoked` guard to reject any replayed old tokens (`401`), and stops active RPC/distributed worker sessions.
  - Writes a persistent `0600` tombstone in `<state_dir>/pairing/revoked.json` keyed by the worker's Ed25519 fingerprint (`sha256:<64-hex>`). Tombstones survive coordinator restarts and discovery refreshes (`static`, `file`, `env`, and `paired` coexist cleanly without resurrecting a revoked key). A revoked worker can rejoin only by submitting a fresh SAS join request (surfaced with `previously_revoked: true` in CLI and `/dashboard/nodes`) and receiving explicit fresh admin approval, which clears the tombstone and issues brand-new credentials.
- **Worker-initiated leave (`locaility node leave [--yes] [--json]`):**
  - Immediately deletes `0600` `<worker_state_dir>/pairing/worker_credentials.json` on the worker host and records a local `node.revoked` (`actor: "worker_leave"`) audit entry.
- **Secret-free `0600` audit log & gateway events (`<state_dir>/pairing/audit.jsonl`):**
  - Every pairing and trust transition appends one control-character-sanitized JSONL line (ANSI CSI/OSC sequences, C0/C1 controls, newlines, and Unicode bidi overrides stripped; zero tokens, signing keys, or SAS codes) to `0600` `<state_dir>/pairing/audit.jsonl` (bounded to the most recent 2,000 entries) and emits the matching `EventBus` event: `pair.requested`, `pair.approved`, `pair.rejected`, `pair.expired`, `coordinator.key_changed`, `node.key_changed`, and `node.revoked`.
- **Manual LAN host firewall reference (operator-managed only; LocAIlity never edits firewall rules, router NAT, or UPnP):**
  - LAN discovery and pairing use link-local mDNS (`UDP 5353`), the opt-in encrypted coordinator LAN listener (`TCP 18769` by default), and the `locaility-node` worker port (`TCP 18770` by default). Keep all rules scoped to your trusted LAN subnet (example placeholder `192.0.2.0/24` / `2001:db8::/64`; never expose ports to the public internet):
    ```sh
    # Linux (ufw, manual operator reference on trusted LAN interface eth0):
    sudo ufw allow in on eth0 from 192.0.2.0/24 to any port 5353 proto udp
    sudo ufw allow in on eth0 from 192.0.2.0/24 to any port 18769 proto tcp   # coordinator LAN listener
    sudo ufw allow in on eth0 from 192.0.2.0/24 to any port 18770 proto tcp   # worker locaility-node

    # Linux (firewalld, manual operator reference):
    sudo firewall-cmd --zone=internal --add-service=mdns --add-port=18769/tcp --add-port=18770/tcp
    ```

### Step D (optional): tune routing with node fields

Every `nodes.<name>` entry (static or discovered) accepts these routing fields on top of the transport fields in the node authentication section:

| Field | Default | Meaning |
|---|---|---|
| `url` | required | Coordinator-reachable base URL of the worker (`http` on a non-loopback host needs `allow_plaintext: true`; see section 6) |
| `token_env` | `"LOCAILITY_NODE_TOKEN"` | Environment variable holding the bearer token (comma-separated list allowed for rotation) |
| `timeout_s` | `900` | Per-request timeout in seconds for load/unload and inference proxying |
| `tags` | `[]` | Tags used by `"tag:<tag>"` model pins |
| `weight` | `1.0` | Share of dispatch load; higher weight receives more concurrent requests (0 or negative falls back to 1.0) |
| `priority` | `0` | Tie-breaker: higher priority wins when weighted load ratios are equal |
| `enabled` | `true` | `false` removes the node from placement and dispatch entirely (existing warm slots keep serving until unloaded) |
| `node_id` | unset | Optional worker identity echoed back and verified (see node authentication) |
| `allow_plaintext` | `false` | Opt-in for plain http on a non-loopback URL |
| `ca_cert` | unset | Custom CA bundle path for self-signed or internal-CA https URLs |
| `signing_key_env` | unset | Environment variable holding the HMAC request-signing key(s) |

Weights and priorities take effect on `/admin/reload` and after discovery without a restart. `enabled: false` is the drain switch: the node stops receiving new placements, a model that fits only on disabled or down nodes fails fast with `503` / `node_unavailable`, and re-enabling the node restores placement after a reload.

### Admin endpoints for discovery and routing

- **`POST /admin/nodes/discover`** (same admin auth as `/admin/nodes`): runs one discovery pass now (merge the source, refresh routing metadata and the health monitor), then probes the configured `seeds` for liveness. Responds `200` with:

  ```json
  {
    "discovery": { "mode": "file", "added": ["worker-c"], "paired_added": ["worker-lan"], "overridden": [], "total_nodes": 4 },
    "seeds": [ { "seed": "worker-a", "node": "worker-a", "ok": true, "error": null } ],
    "pending_pairing_count": 0,
    "lan_candidates": []
  }
  ```

  A broken source answers `400` with the parse error; the gateway keeps serving. Seed results feed the same failure thresholds as the background health loop (`gateway.node_failure_threshold`), so a probed-dead node is marked down immediately.

- **`GET /admin/nodes`** (enriched): `{"host": ..., "nodes": [...]}`. The `host` summary describes the local gateway: name, role (`"host"`), state, installed LocAIlity `version`, URL, its own slots, the slot allowance (`memory_gib`, `max_concurrency`, `in_flight`, capacity-normalized `load_ratio`), loaded models, whether admin auth is on (`admin_auth`), and the `discovery_mode`. Each `nodes` entry is the remote worker's health snapshot (state, installed LocAIlity `version` reported by worker `GET /health` or `node.ready`, failure count, last error, timestamps, slots) enriched with `source` (`"static"` or `"discovered"`), the routing fields (`tags`, `weight`, `priority`, `enabled`) with config defaults for missing fields, the slot allowance (`memory_gib`, `max_concurrency`, `in_flight`, `load_ratio`), the loaded models (`models`), and the non-secret security indicators: `transport` (`"https"`, `"http-loopback"`, or `"http"`), `signed` (a signing key or the fallback token env is configured), `identity_pinned` (a `node_id` is configured), and `ca_verified` (the https certificate is verified). When live hardware capability has been probed (Rust gateway), `host` and each probed worker entry also include an additive `hardware` object (`verified`, `profile`, `ram_total_bytes`, `ram_available_bytes`, `disk_free_bytes`, `gpu_count`, `gpus`, `probed_at_ms`, `capacity_blocked`, `drift`). Token and signing-key values never appear in the payload. Worker `GET /health` also publishes additive `hardware_fingerprint`, `scorecard_summaries`, and `facet_scorecard_summaries` arrays (merged into the coordinator's `model_scorecards` and `facet_scorecards` while keeping the coordinator authoritative on cloud escalations), and `locaility bench calibrate --role <role> --nodes <worker>` runs live strictly-pinned calibration probes directly against remote workers. The same `host` and `nodes` payload travels in the /dashboard/ws snapshot and feeds the dashboard Nodes card (docs/dashboard.md).

### Remote worker model inspection and opt-in downloads

The coordinator can inspect remote worker storage/slot capacity and trigger explicitly approved model downloads without SSHing into worker hosts:

- **Worker opt-in guardrail:** `locaility-node` exposes `GET /models`, `POST /models/plan` (strictly dry-run, never writes files), and `POST /models/download`. Every endpoint enforces bearer token, optional HMAC request signing, and `node_id` identity verification **first** (`401` on auth failure). After authentication, `POST /models/download` returns `403 downloads_disabled` by default unless the worker explicitly opted in via `--allow-downloads` or `allow_downloads: true` (or `node.allow_downloads: true`) in worker `config.json`.
- **Confirmation, lock serialization, and events:** `POST /models/download` requires `"confirmed": true` in the request body (`400 confirmation_required` otherwise), holds a per-worker single-download lock (`409 download_in_progress` if another download is active), runs niced, honors `"now": true` vs quiet-hours `"schedule": true`, reloads worker config after registration, and emits `download.started`, `download.completed`, `download.scheduled`, and `download.failed` events.
- **Coordinator admin proxy endpoints** (protected by admin bearer auth and Host/Origin/Content-Type security guards):
  - `GET /admin/nodes/{name}/models`
  - `POST /admin/nodes/{name}/download/plan` (strictly dry-run)
  - `POST /admin/nodes/{name}/download` (requires `"confirmed": true`)
- **CLI and MCP surface:** `llm-find need <workload> --node <name>`, `llm-find get <repo> --capability <cap> --node <name>` (dry-run by default; `--download`, `--now`, `--schedule` after approval), and the optional `node` parameter on MCP `locaility_need` and `locaility_find_get`.
- **Strict user-approval contract:** Before invoking `--download` (or MCP `download: true`) for any remote node, agents must present the dry-run plan and obtain explicit user approval covering: (1) target remote node name, (2) download size, (3) memory estimate vs target worker slot budget, and (4) remote worker free disk space. Downloads never start silently.

### Worker event forwarding

Workers can push their lifecycle events to the coordinator so one place sees the whole pool: `slot.*` and `task.*` events, plus `node.ready` and `node.draining`. Enable it per worker with `locaility-node --coordinator-event-url <url>` (this overrides the config key `gateway.coordinator_event_url`, which also works for the gateway itself, with its push key read from `gateway.coordinator_signing_key_env`). The coordinator URL must use https, or plaintext http on a loopback host; pass `--allow-plaintext` to push plaintext http to a non-loopback coordinator (the worker refuses to start without it, exit code 2). Pushes are HMAC-signed with the worker's node signing key when one is configured (same mechanism as request signing in section 6), and the coordinator verifies them against the configured node keys. The coordinator receives events at `POST /admin/nodes/events` (admin bearer or a valid node signature, same intake as the other `/admin/nodes` endpoints) and re-emits them locally, so `llm-use wait` and the `locaility_wait` MCP tool on the coordinator see worker events too. On `SIGTERM` or `SIGINT` a worker announces `node.draining` and waits a short grace period before exiting, so the coordinator can shed load from a draining node instead of failing requests on it. The full event surface (event schema, SSE/WebSocket/one-shot-wait transports, Unix socket, webhooks, and per-request callbacks) is in `docs/events.md`.

### Second-machine worker checklist

End-to-end, adding one more machine to the pool:

1. **Worker machine**: generate a token (`openssl rand -hex 32`), write it to a `0600` environment file, and start the agent with a reachable bind address:
   ```sh
   locaility-node --host 0.0.0.0 --port 18770 --advertise-host 198.51.100.20 \
     --signing-key-env LOCAILITY_NODE_SIGNING_KEY
   ```
2. **Network path**: prefer Tailscale or WireGuard (encrypted, no firewall holes). On a raw LAN, open the worker control port and contiguous backend port block (`backend_port..=backend_port+slots`, default `18771:18778/tcp` covering shared GPU plus per-slot isolated CPU, hybrid, NVMe, and media servers) in the host firewall only for the coordinator's address (for example `ufw allow from 198.51.100.10 to any port 18770 proto tcp` and `ufw allow from 198.51.100.10 to any port 18771:18778 proto tcp`), and never expose the worker ports to the whole internet.
3. **Transport**: either bearer + HMAC signing (keys in env vars only, rotation via comma-separated lists), or TLS with `ca_cert` for internal-CA certificates, or plain http with `"allow_plaintext": true` on a trusted link only (section 6 has the hardened example).
4. **Coordinator**: add the node to `nodes` (or to the discovery source), export the same `LOCAILITY_NODE_TOKEN` (and signing key variable), and point a slot at it with `"node": "worker-a"`.
5. **Verify**: `POST /admin/nodes/discover` (if discovery is on) or `/admin/reload`, confirm the node shows `state: healthy` in `GET /admin/nodes`, then load a model into the slot and check `X-LOCAILITY-Slot` on a test request.
6. **Spread load**: set `weight`/`priority` for uneven hardware, `tags` plus `"pin": ["tag:<tag>"]` for capability routing, `replica_policy` on multi-replica models, and `enabled: false` to drain a node before maintenance.

### Backward compatibility and migration

- Nothing changes for single-machine or loopback installs: `discovery.mode` defaults to `"static"`, every node field has a default, weights of 1.0 and priority 0 make dispatch fall back to the old least-in-flight order, and `replica_policy: "spread"` keeps the old placement choice on one node.
- Migrating an existing static `nodes` map to discovery is incremental: move entries into the discovery file one at a time; static entries keep winning on collision until you remove them from `config.json`.
- The enriched `/admin/nodes` fields and the discovery endpoints are additive; existing dashboard and CLI consumers keep working.

## 5. Mode B Automated Sharding & Config Hooks (Cross-Node Sharding)

For models larger than any single node's VRAM, LocAIlity orchestrates cross-node `llama.cpp` RPC sharding automatically over the existing signed worker port (`18770`, zero extra router or firewall ports), coexisting alongside single-node Mode A slots and explicit runtime hooks:

- **Coordinator sharded slots (`slots[].shard_nodes`)**:
  - Declare a pooled sharded slot alongside your normal Mode A single-node slots in coordinator `config.json`:
    ```json
    {
      "slots": [
        { "name": "local-gpu", "memory_gib": 16.0 },
        { "name": "worker-a-gpu", "node": "worker-a", "memory_gib": 16.0 },
        {
          "name": "cluster-sharded",
          "memory_gib": 32.0,
          "shard_nodes": ["local", "worker-a"],
          "allow_cpu_shards": false
        }
      ]
    }
    ```
  - Models that fit any single-node Mode A slot always prefer Mode A (zero LAN tensor hops). Models too large for every single node automatically place onto `cluster-sharded`, evicting idle Mode A slots on participating `shard_nodes`, locking all participating nodes in `/control/config` while active, and enforcing scheduler mutual exclusion so Mode A and Mode B never double-book GPU memory.
  - On load, the coordinator starts remote `rpc-server` sessions via signed `POST /rpc/start` (with automatic `/rpc/stop` rollback if any worker rejects or reports `409 node_busy`), opens local loopback ChaCha20-Poly1305 tunnel forwarders, computes proportional `--tensor-split` weights (ordering remote RPC workers first and local GPUs last to match upstream `llama.cpp` device registration), and launches isolated `llama-server` with `GGML_RPC_NO_COMM=1` and `--split-mode layer`. By default, GPU hosts allocate shards from GPU VRAM only (`allow_cpu_shards: false`); CPU-only nodes or slots with `"allow_cpu_shards": true` may contribute system RAM.
- **Authenticated loopback `rpc-server` + ChaCha20-Poly1305 tunnel (`locaility-node /rpc/*`)**:
  - Upstream `rpc-server` (`rpc-server`, `ggml-rpc-server`, or `llama-rpc-server`, auto-discovered on `PATH` and `~/.local/bin` or overridden via `node.rpc_server_bin`) has no authentication of its own, so `locaility-node` never binds `rpc-server` to a LAN interface. Instead, `POST /rpc/start` spawns `rpc-server -H 127.0.0.1 -p <ephemeral>` on worker loopback only after verifying Bearer auth, an HMAC-SHA256 request signature, a private LAN/WireGuard/Tailscale peer IP, a non-empty coordinator allowlist (`--allow-coordinator <UUID_OR_CIDR>` or `node.allowed_coordinators` in worker `config.json`, populated automatically during `locaility node add --ssh`), and the worker busy guard (`409 node_busy` when local slots/downloads are active, UPS is on battery, compilers or `node.protected_processes` are running, `app_guard` defers heavy jobs, CPU load is `>= 70%`, or usable VRAM/RAM after reserves is insufficient).
  - When usable disk after `resources.reserved_disk` is at least `1.15x` the requested shard size, `locaility-node` enables `rpc-server -c` (`LLAMA_CACHE=<state_dir>/cache/rpc`) so warm reloads reuse local tensor files instead of re-uploading multi-GiB weights across the LAN (`POST /control/models` `"action": "prune"` reclaims cached tensor files when idle).
  - Coordinator traffic upgrades over `GET /rpc/tunnel?session=<id>&conn=<n>` (`Upgrade: locaility-rpc-v1`) on port `18770`, pins `X-Locaility-Node-Id`, derives per-connection directional keys from the shared signing secret and nonces, and encrypts every frame (`<= 64 KiB`) in-band with pure-Rust RFC 8439 ChaCha20-Poly1305 AEAD plus `2s` `Ping`/`Pong` heartbeats (`6s` dead-peer timeout). Because raw HTTP/1.1 socket upgrades cannot traverse `https://` TLS-terminating reverse proxies, Mode B shard workers require direct LAN, WireGuard, or Tailscale `http://` URLs with `"allow_plaintext": true`.
- **Shard health, fast teardown, bandit/energy attribution & lifecycle parity**:
  - The coordinator monitors every active shard via non-intrusive `GET /rpc/status` checks and `2s` AEAD tunnel heartbeats. If any participating shard worker drops mid-request or exits unexpectedly, the coordinator immediately closes local tunnel forwarders, terminates the sharded `llama-server` process (eliminating silent `ggml-rpc` TCP hangs), sends concurrent `/rpc/stop` requests to surviving workers so healthy nodes return to Mode A, and surfaces HTTP `503` or an OpenAI SSE error event with `"code": "shard_node_unavailable"` naming the dropped worker (with a single-retry fallback when routed through a `pools.<name>` virtual pool containing a healthy single-node fallback member). Once all `shard_nodes` pass `/health` again, the sharded session reloads lazily on the next request.
  - Sharded executions isolate empirical bandit posteriors under a composite fleet fingerprint (`fp_sharded_<16hex>`, `execution_mode = "sharded"`), incorporate LAN weight-upload and per-token hop latency priors so qualifying single-node Mode A models win first, sum tared active wattage across `local` and remote `shard_nodes`, restrict `locaility bench speed` on sharded-only models to `--mode served` (skipping raw unauthenticated `llama-bench --rpc`), and honor `idle_timeout_s`, `02:00-08:00` quiet hours, persistent `X-LOCAILITY-Task` holds, cooperative unload, and `llm-use down`.
- **Capacity planner, link-speed warnings, pooled `llm-find` & `locaility doctor`**:
  - `locaility plan` inspects active non-loopback LAN interface speed (`net_max_mbps`, `net_kind`) and offers an opt-in `pooled-sharded` layout whenever pooled GPU VRAM across `local` and enabled worker nodes exceeds every single node's VRAM budget, showing the per-node GiB/percentage split and warning on `< 2.5 Gbps` (`1GbE` or `Wi-Fi`) links compared to `10GbE+`.
  - `llm-find status` reports `pooled_vram_budget_gib` and `pooled_shard_nodes` when 2+ GPU nodes are configured; `llm-find need` and `llm-find get` dry-runs classify oversized models that fit pooled VRAM as `[FITS, fit=sharded]`; `llm-find fit` adds a `"node": "cluster-sharded"` matrix row with link-speed-adjusted `est_tok_s` and warnings; and `llm-find prune` (as well as worker `POST /control/models` `"action": "prune"`) reports and reclaims `<state_dir>/cache/rpc` cached tensor files when idle.
  - `locaility doctor` adds a deterministic `sharding_readiness` check validating sharded slot node references, direct `http://` + `allow_plaintext` AEAD tunnel compatibility (flagging unsupported `https://` reverse-proxy shard URLs), worker `node.allowed_coordinators` and `rpc-server` binary availability, and `1GbE` / `Wi-Fi` link-speed warnings.
- **Web Control Panel & `/dashboard/models` Mode B authoring**:
  - On `local (coordinator)`, `GET /admin/control/state` exposes `sharding_plan` (`coordinator_uuid`, `link_speed_mbps`, `link_badge`, `link_warning`, `pooled_vram_gib`, `shard_nodes`, `per_node_vram_gib`, `rpc_cache_bytes`), powering **Coordinator Slots & Cross-Node Sharding (Mode B)** (`#card-ctrl-models-slots-sharding` under `/dashboard/control?tab=models`) with one-click **`+ Add Pooled Sharded Slot`**, per-slot `Cross-node sharded (Mode B)` toggles, live pooled GiB recalculation across `shard_nodes`, and `allow_cpu_shards`.
  - On remote workers, `GET /control/state` (proxied via `GET /admin/nodes/{name}/control/state`) exposes path-scrubbed `sharding` security metadata (`allowed_coordinators`, `allow_experimental_distributed`, `rpc_server_available`, `rpc_server_bin`, `rpc_cache_bytes`, `active_rpc_shards`, `protected_processes`) inside `WorkerSlotsHardwareCard`, while **Authorize Sharding** under `/dashboard/control?tab=nodes` (`POST /admin/control/nodes` `"action": "authorize_sharding"`, supporting `dry_run: true`, `immediate`, and `stage_when_idle`) appends the coordinator's `host_uuid` to the worker's `node.allowed_coordinators` over BatchMode SSH with a `.locaility-bak-YYYYMMDD-HHMMSS` backup.
  - On `/dashboard/models`, `FleetFitCalibratePanel` dynamically displays a `SHARDED` tier column whenever a `cluster-sharded` row is present, `ModelFinderPanel` and `ModelDownloadPlanCard` badge `SHARDED` / `Mode B Sharded` (`fit_mode: "sharded"`) fits, `ModelPrunePanel` reports reclaimable RPC tensor cache bytes, and `ScorecardsTable` adds a `SHARDED` execution-mode filter.
- **Experimental `vLLM` + Ray and `SGLang` multi-node orchestration (`--allow-experimental-distributed`)**:
  - For safetensors models served by `vLLM` (`"distributed_executor_backend": "ray"`, `"pipeline_parallel_size": N`) or `SGLang` (`"runtime": "sglang"` across `shard_nodes`), LocAIlity provides opt-in experimental multi-node lifecycle management on `locaility-node` (`/distributed/{start,stop,status}`).
  - Workers fail closed (`403 experimental_distributed_disabled`) unless explicitly started with `--allow-experimental-distributed` (or `"allow_experimental_distributed": true` in worker `node` config, guarded by `host_priv`), and enforce the same Bearer + HMAC-SHA256 signing, LAN-only IP, `allowed_coordinators`, and `node_busy` gates as Mode B RPC.
  - Unlike `llama.cpp` RPC (where only the coordinator needs `.gguf` weights on disk), `vLLM` + Ray and `SGLang` require model weights on **every** participating node; preflight verifies weight presence across coordinator and all remote `shard_nodes` before startup, returning HTTP `422 weights_missing_on_worker` with `POST /admin/nodes/<worker>/stage` LAN staging instructions and rolling back any started ranks if a node is missing weights.
  - Rank `1..N-1` `SGLang` workers and managed `Ray` head/worker processes carry `"experimental": true` status metadata and synchronize rank-drop teardown (`< 1s` leader + surviving worker stop and `503 shard_node_unavailable`) if any participating worker exits.
- **Explicit runtime config hooks**:
  - **llama.cpp RPC (manual override)**: `"rpc_workers": ["127.0.0.1:50052"]` (plus optional `"tensor_split": "1,1"`) in `config.json`. Never bind manual `rpc-server` to `0.0.0.0` on untrusted networks.
  - **vLLM + Ray**: start a Ray cluster (`ray start --head` / `ray start --address=...`), then set `"distributed_executor_backend": "ray"` and `"pipeline_parallel_size": 2` on the slot/model.
  - **SGLang multi-node**: set `"distributed": {"nnodes": 2, "node_rank": 0, "dist_init_addr": "198.51.100.10:5000"}` on the leader slot/model (plus `NCCL_SOCKET_IFNAME` / `GLOO_SOCKET_IFNAME` in the node environment).

## 6. Transport Security

Coordinator-to-worker traffic gets three layers of protection on top of bearer auth (issue #5): HMAC-SHA256 request signing with replay protection, TLS with an optional custom CA bundle, and a plaintext-HTTP refusal policy. `GET /health` stays unauthenticated on both coordinator and worker so liveness probes keep working.

### Request signing (HMAC-SHA256)

Every coordinator request to a worker is signed with a shared secret and three headers:

| Header | Value |
|---|---|
| `X-Locaility-Timestamp` | Unix seconds when the request was signed |
| `X-Locaility-Nonce` | 32 lowercase hex chars from the OS CSPRNG, unique per request |
| `X-Locaility-Signature` | `v1=` followed by 64 lowercase hex chars (HMAC-SHA256) |

The signature covers this canonical string (no trailing newline), so a proxy cannot swap the method, path, query, or body without breaking verification:

```text
METHOD\npath?query\ntimestamp\nnonce\nsha256_hex(body)
```

Verification on the worker checks, in order: all three headers present, nonce length bounds, timestamp within `--max-skew-s` (default 300) of worker time, then the HMAC against any configured signing key using constant-time comparison (no short-circuit across keys). The nonce is then recorded in a bounded replay cache (10,000 entries, pruned outside the skew window); a replayed nonce is rejected with `replayed nonce`. Failure responses are `401` with a JSON error whose message never contains keys, nonces, or signature values.

**Key source and rotation.** The worker signs-verifies with `--signing-key-env VAR` when set and non-empty, otherwise with the bearer token env. Like bearer tokens, signing keys accept a comma-separated list for zero-downtime rotation: any key in the list may have signed a request, so `LOCAILITY_NODE_SIGNING_KEY="<new>,<old>"` works during a rotation window. The coordinator signs with the FIRST key of its `signing_key_env` (falling back to `token_env`). Keys live in environment variables only, never in `config.json`, and are never logged.

**Enforcement defaults.** A worker binding a non-loopback host turns signature enforcement ON by default when signing keys are configured, and OFF on loopback (open single-machine setups keep working unchanged). Overrides:

- `--require-signed`: always enforce. Exits with code 2 when combined with `--allow-unsigned` or when no signing keys are configured.
- `--allow-unsigned`: never enforce (opt-out for odd setups).
- `--max-skew-s N`: clock-skew window in seconds (default 300, negative rejected).

On the coordinator side, every request is signed whenever a signing key is available (even to loopback workers), so mixed hardened and open clusters work without special cases.

### TLS and plaintext refusal

- **https URLs are always allowed.** Set `"url": "https://gpu-a:18770"` and terminate TLS with your reverse proxy, or use WireGuard/Tailscale/SSH tunnels for network-level encryption.
- **`ca_cert`** pins a custom CA bundle for self-signed or internal-CA certificates: `"ca_cert": "/etc/locaility/ca.pem"`. The gateway passes it to curl as `--cacert` (via a 0600 temporary config file so the URL never appears in the process list).
- **Plaintext http on a non-loopback host is refused.** The coordinator raises an error before connecting unless the node entry sets `"allow_plaintext": true`. Loopback (`http://127.0.0.1`, `localhost`, `[::1]`) is always allowed without any opt-in. Any other scheme (for example `ftp://`) is refused.

### Full hardened example

Worker (`192.0.2.10`), environment file with mode `0600`:

```ini
# /etc/locaility/node.env
LOCAILITY_NODE_TOKEN=replace-with-random-secret
LOCAILITY_NODE_SIGNING_KEY=replace-with-random-signing-key
LOCAILITY_NODE_ID=worker-a
```

```sh
locaility-node --host 0.0.0.0 --port 18770 --advertise-host 192.0.2.10 \
  --signing-key-env LOCAILITY_NODE_SIGNING_KEY --max-skew-s 300
```

Coordinator `config.json`:

```json
{
  "nodes": {
    "worker-a": {
      "url": "https://gpu-a.example.com:18770",
      "token_env": "LOCAILITY_NODE_TOKEN",
      "signing_key_env": "LOCAILITY_NODE_SIGNING_KEY",
      "ca_cert": "/etc/locaility/ca.pem",
      "node_id": "worker-a"
    }
  }
}
```

If the worker is only reachable over a trusted WireGuard/Tailscale link and must stay on plain http, add `"allow_plaintext": true` to its node entry (or use `--allow-unsigned` on the worker when no keys are configured). Never expose plain HTTP worker endpoints on untrusted networks.

## 7. Health Checks, Failover, and Dropout Handling

The gateway watches every configured remote node and fails a request over to a healthy sibling when a node dies mid-request (issue #2). Single-machine installs are unaffected: with no `nodes` configured there is nothing to probe, the implicit `local` node is never probed and never fails over, and an unreachable local backend keeps the plain 502 `backend_error` behavior.

### Health probes

The coordinator runs a background health loop that probes each remote node and drives the scheduler's down-node state:

- Each probe is a `GET <node url>/health` every `gateway.node_health_interval_s` seconds (default 5.0). Set it to 0 or less to disable polling; the health state still updates on mid-request failures and on `/admin/reload`.
- Each probe uses a `gateway.node_health_timeout_s` second timeout (default 3.0).
- A node is marked down after `gateway.node_failure_threshold` consecutive failed probes (default 2; a threshold of 0 or less means immediate). One successful probe marks it healthy again.

Probes use the same transport rules as every other coordinator request: URL validation, bearer plus optional HMAC signing, the optional `ca_cert` bundle, and the optional `node_id` identity echo. The worker's `/health` stays unauthenticated, so liveness probes keep working even when request signing is enforced.

| Key | Default | Meaning |
|---|---|---|
| `gateway.node_health_interval_s` | 5.0 | Seconds between probe cycles; 0 or less disables polling |
| `gateway.node_health_timeout_s` | 3.0 | Per-probe timeout in seconds |
| `gateway.node_failure_threshold` | 2 | Consecutive failures before a node is marked down |

### What a down node means

- The scheduler stops placing new work on the node's slots.
- A model that fits only on slots of down nodes (for example because no healthy sibling has enough memory) fails fast with `503` and code `node_unavailable` (type `server_error`) instead of queueing behind dead nodes until the timeout.
- Idle slots on a down node are emptied, so a recovered node reloads clean. Slots with in-flight requests keep serving until those requests finish.
- When probes succeed again the node is marked healthy and its slots become placeable once more.

### Failover on mid-request failure

If the backend POST to a slot on a remote node fails (transport error, or the response body could not be collected), the gateway marks that node down immediately (the probe threshold would only delay what already happened), records the failed attempt, cleans up the slot, and retries the request exactly once on a healthy sibling slot.

- Failover applies only when the failed slot's node is a configured remote node and a healthy sibling exists. The implicit `local` node never fails over, and a slot whose node vanished from the config does not fail over either.
- A request that failed over carries an `X-LOCAILITY-Failover: <old-slot>-><new-slot>` response header, so clients can see the retry.
- Failover does not cascade: the retry is attempted once, and if it also fails the request errors normally.

### Mid-stream dropout

If a node dies while a streaming response is in flight, the client already holds the 200 header, so the failure can only be reported on the stream itself. The gateway stops forwarding and emits one OpenAI-shaped SSE error event before closing the stream:

```text
data: {"error":{"message":"node 'worker-a' dropped mid-stream while serving 'llama-70b'","type":"server_error","code":"node_unavailable"}}

```

The failed attempt is recorded in the usage log with the failure outcome and the node is marked down. For the local (implicit) node, raw bytes pass through untouched, so single-machine behavior is unchanged.

### Live hardware capability probes and capacity failover (Rust gateway)

In addition to liveness (`/health`), the Rust coordinator and `locaility-node` exchange live hardware capability snapshots:

- **Full worker `/hardware` payload**: `locaility-node GET /hardware` returns the full `HardwareInfo` JSON (`os`, `arch`, `cpu`, `cpu_count`, `ram_total_bytes`, `ram_available_bytes`, `disk_free_bytes`, GPU `vram_total_mib`/`vram_free_mib`/`unified`, `gpu_count`, `profile`, `probed_at_ms`).
- **Mixed-version compatibility**: older worker nodes that return only the legacy subset (`{os, arch, cpu_count, gpus, gpu_count}`) continue working. The coordinator logs a `capability unverified` warning listing the missing fields, marks `hardware.verified: false`, and falls back to configured `slots[].memory_gib`.
- **When probes run**: live hardware is probed during `locaility install`, `locaility update`, and `locaility doctor` (surfacing upgrade, downgrade, profile-drift, or unverified warnings without silently rewriting `config.json`), on seed join (`POST /admin/nodes/discover` and startup discovery), and on periodic healthy cycles in the background health loop.
- **Live scheduling and selection**: the coordinator's scheduler and model selector (`selector.rs`, `/admin/slots`, `llm-use pick`, `locaility_pick`) consult verified live per-node capacity, live `in_flight` / `max_concurrency` occupancy, node health, and model `pin` rules (`slot`, `node:<name>`, `device:cpu`/`device:gpu`, `tag:<tag>`). When a primary warm slot is saturated (`in_flight >= max_concurrency`), selection spills onto an idle warm or empty fitting compatible slot on another healthy node (or dedicated CPU slot), excludes unhealthy nodes whenever healthy candidates exist, and emits additive availability fields (`node`, `slot`, `in_flight`, `max_concurrency`, `busy`, `parallel_ready`) alongside existing `PickResult` fields without hardcoding node names in prompts.
- **Fail-fast failover on `413 hardware_capacity_exceeded`**: when a worker rejects `POST /load` with HTTP `413` (`hardware_capacity_exceeded`, because `need > live_total - reserve`), the coordinator records a per-node capacity block so subsequent requests skip blind retries on that worker, and immediately fails over queued waiters to another healthy fitting node when available. The block clears automatically as soon as a fresh verified `/hardware` probe succeeds.

### Dynamic per-task placement, concurrent DAG fan-out, and trusted LAN staging

For complex tasks with multiple non-conflicting subtasks (for example heavy coding alongside lightweight triage, review, or documentation checks across `local` and `1..N` remote worker nodes), the coordinator plans and executes per-node-per-task fan-out without breaking single-machine setups:

- **Fleet-scale water-filling planner (`POST /admin/plan`, `llm-use plan-task`, `locaility_plan`)**: treats `local` and all `1..N` healthy enabled worker nodes uniformly, sorts parallelizable subtasks most-constrained-first (`large -> medium -> small`), enforces each subtask's minimum tier floor (`allow_tier_downgrade: false` default, overridable via `--allow-tier-downgrade`), and water-fills surviving candidate slots by predicted completion ETA (`est_wait_ms + swap_ms + transfer_ms + est_gen_ms`). Subtasks whose required tier exceeds smaller idle nodes queue cleanly on capable nodes rather than silently downgrading model quality. Invalid overrides (`preferred_node`, `preferred_device`, `max_parallel`) are reported in `override_warnings`.
- **Safe non-disruptive apply, `<task_id>:<subtask_id>` pre-binding, and request targeting headers**: setting `apply: true` (`--apply`) pre-loads idle/empty slots (never interrupting `in_flight > 0`), records temporary TTL leases (`ttl_s`), and pre-binds persistent `<task_id>:<subtask_id>` task holds across local and remote slots (`POST /admin/plan/{task_id}/release` releases both placement leases and `<task_id>:*` task holds). Direct inference requests across `/v1/chat/completions`, `/v1/responses`, and `/v1/messages` also accept `X-LOCAILITY-Node`, `X-LOCAILITY-Slot`, and `X-LOCAILITY-Pin-Mode` (`preferred` default with tier-safe failover across healthy nodes if the target node drops, or `strict` for fast-fail HTTP `503 node_unavailable`), and every proxied response stamps `X-LOCAILITY-Node` alongside `X-LOCAILITY-Slot`.
- **Concurrent DAG and batch fan-out (`llm-ask batch`, `llm-ask chain`, MCP `locaility_ask`)**: `llm-ask batch --subtask [id=]role:prompt ...`, `llm-ask chain SPEC.json` (when `"mode": "dag" | "parallel"` or per-step `depends_on` / `node` / `slot` fields are set), and MCP `locaility_ask` (`subtasks`) pre-plan across the fleet and execute independent DAG waves simultaneously via `tokio::JoinSet`, passing labeled parent outputs into dependent join steps. By default, independent in-flight sibling tasks on healthy nodes settle and preserve their outputs if one branch fails or hits HTTP `410` user cancellation (`--fail-fast` aborts remaining siblings immediately), while downstream dependents of a failed branch mark `skipped_dependency_failed`.
- **Authenticated LAN staging (`POST /admin/nodes/{name}/stage`)**: when a model is already installed on the coordinator or another healthy worker and `allow_lan_stage: true` is requested, the planner emits a `staging_actions` entry instead of an internet download. Workers expose `GET /models/export/{name}` and `POST /models/stage` (bearer token + HMAC signature over declared `X-Locaility-Sha256` checked FIRST before touching disk, disk-reserve pre-check returning `507` if usable disk is insufficient, streaming write to `<state_dir>/models/staged/<filename>.part` with O(1) RAM SHA-256 verification, `422` cleanup on digest mismatch, atomic rename, config registration, and `model.staged` event).
- **Download-approval guardrail**: if a required model is missing across every cluster node, `POST /admin/plan` never starts an internet download; it marks the assignment `approval_required` and populates `download_approvals_required` (`requires_user_approval: true`) so the user can approve `llm-find get --download` explicitly.

### Observability

- **Leak-free public `GET /health` (`sharded_models`):** when any sharded slot is ready or loading, coordinator `GET /health` includes an additive `sharded_models` array (`{model, slot, state, runtime, experimental, total_layers, shards: [{node, layer_start, layer_end, share_pct, state}]}`) containing logical model/node aliases and layer ranges only (never URLs, IP addresses, ports, session IDs, or filesystem paths). Worker `locaility-node GET /health` reports `active_rpc_shards` (`usize`).
- **`GET /admin/slots` and `GET /admin/nodes`:** authenticated `/admin/slots` enriches sharded slots (`execution_mode: "sharded"`, `sharded: true`, `shard_nodes`) with `shard_plan` (`slices` with `allocated_gib`, `layer_start`, `layer_end`, `cache_enabled`, and live `healthy`/`down` `state`, plus `link_speed_mbps`, `link_badge`, `link_warning`, and `experimental`). `GET /admin/nodes` (same admin auth as `/admin/slots`) returns `{"host": ..., "nodes": [...]}` enriched with routing metadata, non-secret security indicators (`transport`, `signed`, `identity_pinned`, `ca_verified`), and per-node `active_shards` summaries whenever a node holds layers of an active sharded model.
- **Dashboard (`/dashboard/nodes`) and Terminal UI (`locaility tui`):** `/dashboard/nodes` mounts a `Cross-Node Sharded Models` card (`#card-sharded-models`) whenever sharded slots exist, rendering a proportional per-node layer split bar (`local: L0-47`, `worker-a: L48-63`), `1GbE` vs `10GbE+` link badges and latency warnings, worker `cached` chips, `experimental` badges for `vLLM`/`SGLang`, `node-active-shard` pills on participating `NodeCard`s, and `SHARDED` tier badges in `Configured Slots` (docs/dashboard.md). `locaility tui` (`[1:Slots & Queue]`) renders width-bounded `[SHARDED]` and `[SHARDED:EXP]` badges with per-node layer ranges.
- The dashboard WebSocket snapshot (`/dashboard/ws`) carries `health.sharded_models`, `slots`, `host`, and `nodes` keys in the same shape as `GET /health`, `GET /admin/slots`, and `GET /admin/nodes`.

## 8. Testing Strategy

### Tier 1: Hardware-Free Verification (Laptop / CI)

Run everything without GPUs or multiple machines:

```sh
cargo test --workspace --locked
cargo clippy --workspace --locked --all-targets -- -D warnings
```

The Rust unit and integration test suites cover:
- Multi-GPU planning (2x, 3x `1`/`2-mixed`/`3`, 4x, 8x, and heterogeneous GPUs), `CUDA_VISIBLE_DEVICES`/`HIP_VISIBLE_DEVICES`/`ROCR_VISIBLE_DEVICES`/`GGML_VK_VISIBLE_DEVICES` isolation, and vLLM/SGLang/llama.cpp distributed CLI flags (`crates/locaility-domain/src/config/planner.rs`, `crates/locaility-server/src/runtime/`).
- Node authentication (`crates/locaility-core/src/crypto/node_auth.rs`): token parsing, multi-token rotation and revocation, worker identity checks, and HTTP 401 enforcement.
- Transport security (`crates/locaility-core/src/crypto/node_transport.rs`): SHA-256/HMAC RFC 4231 test vectors, canonical request signing/verification, nonce replay cache bounds, key rotation, and URL transport validation.
- Node health and mid-request failover (`crates/locaility-server/src/node/node_health.rs`, `crates/locaility-server/src/node/node_failover.rs`, `crates/locaility-server/src/node/node_health_tests.rs`): probe-driven down and recovery, `node_unavailable` fast-fail, pre-header failover with `X-LOCAILITY-Failover`, and mid-stream dropout SSE error handling.
- Node discovery, routing metadata, and node-view payloads (`crates/locaility-server/src/node/node_discovery.rs`, `crates/locaility-server/src/node/node_discovery_tests.rs`, `crates/locaility-server/src/node/node_view.rs`, `crates/locaility-server/src/node/node_view_tests.rs`, `crates/locaility-server/src/scheduler/sched_nodes.rs`, `crates/locaility-server/src/scheduler/sched_nodes_tests.rs`): file/env discovery, static-wins collision merging, weighted least-load dispatch, `tag:`/`node:` pin matching, and `spread`/`pack`/`prefer_local` replica placement.
- Black-box HTTP, WebSocket, security, and standalone CLI suites (`crates/locaility-cli/tests/gateway_http.rs`, `crates/locaility-cli/tests/http_security.rs`, `crates/locaility-cli/tests/events_and_history.rs`, `crates/locaility-cli/tests/cli_and_version.rs`).

### Tier 2: Local & Networked Multi-Host Integration Suite (`crates/locaility-cli/tests/distributed_fleet.rs`)

The pure-Rust distributed integration test target (`crates/locaility-cli/tests/distributed_fleet.rs`) runs CI-safe static/file-discovery metadata and dead-peer failover tests automatically on every `cargo test`, and includes two live hardware/LAN tests that skip cleanly whenever their local model or remote node environment variables are unset:

- **Single-machine loopback GGUF test (`distributed_local_loopback_gguf_scaleout`):** set `LOCAILITY_DIST_TEST_MODEL=/path/to/small.gguf` and run `cargo test --test distributed_fleet -- --nocapture` to spawn two local `locaility-node` processes (`gpu-node` and `cpu-node`) plus an isolated coordinator on ephemeral loopback ports and verify live `llama.cpp` scale-out across both slots.
- **Multi-host networked test (`distributed_network_multi_host_failover`):** set `LOCAILITY_TEST_NODES` to two or more running `locaility-node` instances on separate machines (zero committed config or hardcoded network addresses). It verifies:
  1. All configured remote nodes probe healthy in `GET /admin/nodes`.
  2. Concurrent `/v1/chat/completions` requests are served by more than one distinct node (checked via `X-LOCAILITY-Slot`).
  3. Mid-run node dropout failover: with `LOCAILITY_TEST_DROP_NODE` and `LOCAILITY_TEST_DROP_CMD` (and optional `LOCAILITY_TEST_RESTORE_CMD`), knocks a worker offline mid-run, verifies `/admin/nodes` marks it `down`, confirms traffic fails over to surviving healthy node(s), and optionally verifies recovery. Without `LOCAILITY_TEST_DROP_CMD`, reloads an unreachable canary peer to confirm down-node isolation while healthy nodes continue serving.

```sh
# Example against two remote workers over HTTPS (or WireGuard/Tailscale with LOCAILITY_TEST_ALLOW_PLAINTEXT=1):
LOCAILITY_NODE_TOKEN="replace-with-cluster-secret" \
LOCAILITY_TEST_NODES="worker-a=https://gpu-a.example.com:18770,worker-b=https://gpu-b.example.com:18770" \
LOCAILITY_TEST_MODEL=small \
LOCAILITY_TEST_DROP_NODE=worker-a \
LOCAILITY_TEST_DROP_CMD="ssh gpu-a.example.com 'systemctl --user stop locaility-node'" \
LOCAILITY_TEST_RESTORE_CMD="ssh gpu-a.example.com 'systemctl --user start locaility-node'" \
  cargo test --test distributed_fleet distributed_network_multi_host_failover -- --nocapture
```

### Tier 3: Colleague Real-Hardware Playbook

On a 2, 3, or 4 GPU machine (for example 2-4x NVIDIA H100):

1. **Inspect version, rules, and planner output**:
   ```sh
   locaility --version
   locaility rules check
   locaility detect
   locaility plan
   ```
   Confirm the version matches `VERSION` (`0.4.1+`), rule files are up to date, and `3x H100` proposes `1` (PP=3), `2-mixed` (`[0,1]` + `[2]`), and `3` (3x 1-GPU).
2. **Verify GPU isolation (`nvidia-smi`)**:
   Install with `--layout 2` (or `2-mixed` / `3`) and load two models into `slot1` and `slot2`:
   ```sh
   llm-use load model-a --slot slot1
   llm-use load model-b --slot slot2
   nvidia-smi --query-compute-apps=pid,gpu_uuid,used_memory --format=csv
   ```
   Confirm distinct backend PIDs are bound to distinct GPUs matching `slots[].gpus`.
3. **Verify least-in-flight load distribution (`max_replicas: 2`)**:
   Configure a model with `"max_replicas": 2` on a 2-slot layout, send two concurrent slow requests to `http://127.0.0.1:18765/v1/chat/completions`, and inspect the response headers (`X-LOCAILITY-Slot`) and `GET /admin/slots`:
   - First request lands on `slot1`; while it is in flight (if `max_concurrency` is saturated), the second request scales out into `slot2` and returns `X-LOCAILITY-Slot: slot2`.
4. **Verify 2-machine networked pool (`locaility-node`)**:
   - On Worker (`198.51.100.20`):
     ```sh
     export LOCAILITY_NODE_TOKEN="test-cluster-secret"
     locaility-node --host 0.0.0.0 --port 18770 --advertise-host 198.51.100.20
     ```
   - On Coordinator (`198.51.100.10`): configure `nodes.worker-a` and a slot with `"node": "worker-a"`, export the same `LOCAILITY_NODE_TOKEN`, start `llm-use gateway start`, and run `llm-ask <model> "Reply ready."`.
   - Confirm `GET /admin/slots` shows `"node": "worker-a"` and the request succeeds with `X-LOCAILITY-Slot` pointing to the remote slot.
