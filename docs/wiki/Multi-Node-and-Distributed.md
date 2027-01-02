LocAIlity scales in two independent directions. Pick the one that matches your goal before touching config.

| Goal | Mode | Status |
|---|---|---|
| 2 to 4 models or replicas concurrently across 2/3/4 GPUs on one box | Mode A (same-host slots) | Experimental / community-verified ([#8](https://github.com/TunedChaos/locaility/issues/8)) |
| Pool GPUs on a workstation plus LAN or Tailscale machines | Mode A (`locaility-node`) | Verified on real hardware |
| Serve one model larger than any single machine VRAM | Mode B (cross-node sharding) | Verified in CI (`llama.cpp` RPC); experimental (`vLLM` + Ray / `SGLang`) |

The key insight for Mode A: **weights never cross the network during inference.** Each node loads models onto its own GPUs; only HTTP prompts and streamed tokens travel between the coordinator gateway and the node backend. That is why ordinary LAN or an encrypted overlay link is enough.

Full architecture, security model, and hardware verification playbook: [docs/distributed.md](https://github.com/TunedChaos/locaility/blob/main/docs/distributed.md). Copy-paste starter: [docs/profiles/distributed.md](https://github.com/TunedChaos/locaility/blob/main/docs/profiles/distributed.md).

## 1. Same-machine multi-GPU isolation

Each slot sets explicit GPU visibility variables when its process spawns (`slot_gpu_env()` and `llamacpp_gpu_env()` in `crates/locaility-server/src/runtime/builders.rs`, plus `llamacpp_cpu_env()` to keep dedicated CPU slots off GPUs):

- NVIDIA: `CUDA_VISIBLE_DEVICES` (integer indices such as `0,1`, or `GPU-...` UUIDs)
- AMD ROCm: `HIP_VISIBLE_DEVICES`, `ROCR_VISIBLE_DEVICES`
- llama.cpp Vulkan: `GGML_VK_VISIBLE_DEVICES`

`slots[].gpus` pins a slot even in 1-slot layouts, for example keeping `slot1` on GPU `1` while GPU `0` serves your desktop.

Odd GPU counts do not use TP=3: attention and KV heads rarely divide by 3. For a non-power-of-two count, `locaility plan` proposes pipeline parallelism (`pipeline_parallel_size`, `--pipeline-parallel-size` for vLLM, `--pp-size` for SGLang), and for 3 GPUs also `2-mixed`: `slot1` on GPUs `[0,1]` with `tensor_parallel_size: 2` plus `slot2` on `[2]`. Heterogeneous cards (80 GB plus 24 GB) get a per-GPU isolated layout with its own VRAM budget after 15 percent headroom (minimum 2 GiB), so a 70B model never tries to fit on the small card.

## 2. Mode A: networked GPU pooling

### Start the worker

```sh
export LOCAILITY_NODE_TOKEN="replace-with-random-secret"
locaility-node --host 0.0.0.0 --port 18770 --advertise-host 198.51.100.20
```

Default worker port is `18770`. `--advertise-host` is the address the coordinator can reach; when omitted on a non-loopback `--host`, the agent uses `--host`. The agent refuses to bind non-loopback unless `LOCAILITY_NODE_TOKEN` (or `--token-env`) is set, or `--allow-insecure-lan` is passed.

You can automate worker setup in either direction:

- **From the coordinator over OpenSSH:** `locaility node add worker-a --ssh ops@198.51.100.20` (or MCP `locaility_node` with dry-run preview first) installs a SHA-256-verified binary, writes `0600` `node.env` and `remote-node.env`, installs the service, registers `nodes.worker-a` plus `slots[]`, and hot-reloads `/admin/reload`. Use `locaility node list|status|edit|rotate-token|update|remove` for ongoing management.
- **Directly on the worker machine:** `locaility install --role worker` and `locaility service install --node --advertise-host 198.51.100.20` (defaults to a hardened systemd `--user` unit with `--host 0.0.0.0` and `StartLimitIntervalSec=0`, plus `loginctl enable-linger` checks in `service` and `doctor`; pass `--system` under `sudo` for `/etc/systemd/system/locaility-node.service`). `locaility update` automatically restarts `locaility-node` when `busy_slots == 0`.

### Point the coordinator at it

```json
{
  "nodes": {
    "worker-a": {
      "url": "http://198.51.100.20:18770",
      "token_env": "LOCAILITY_NODE_TOKEN",
      "timeout_s": 900,
      "allow_plaintext": true
    }
  },
  "slots": [
    { "name": "local-gpu", "node": "local", "gpus": [0, 1], "role": "general", "memory_gib": 136.0, "max_concurrency": 8, "tensor_parallel_size": 2 },
    { "name": "worker-gpu", "node": "worker-a", "gpus": [0, 1], "role": "general", "memory_gib": 136.0, "max_concurrency": 8, "tensor_parallel_size": 2 }
  ]
}
```

Plain http to a non-loopback host needs `"allow_plaintext": true`; loopback (`127.0.0.1`, `localhost`, `[::1]`) never does. Start the coordinator with `llm-use gateway start`, then load into the remote slot by name or UUID (`llm-use load <model> --slot worker-gpu` or `--slot <slot_uuid>`). Every host, worker, and slot carries a copyable RFC 4122 `uuid` surfaced in `/admin/nodes`, `/admin/slots`, `/dashboard/nodes`, and `llm-use status`, while `local-*` and `worker-*` entries always sort ahead of custom names.

### Optional routing fields

Per `nodes.<name>`: `url` (required), `token_env` (default `LOCAILITY_NODE_TOKEN`), `timeout_s` (900), `tags` (`[]`, matched by `"tag:<tag>"` pins), `weight` (1.0), `priority` (0, tie-breaker), `enabled` (true; `false` is the drain switch), `node_id`, `allow_plaintext`, `ca_cert`, `signing_key_env`.

Dispatch uses LLM-aware adaptive load balancing (`gateway.load_balancing.mode: "adaptive"` default, or `"weighted"`), tracking per-(slot, model) EWMA throughput, TTFT, load latency, and error backoff with a deterministic cold-start fallback to capacity-normalized `slot.in_flight / (max_concurrency * node_weight)` and a zero-overhead `single-slot` fast path on single-replica setups. Privacy-safe KV-prefix affinity hashes only a bounded normalized prefix (or `X-LOCAILITY-Session`) into a 64-bit integer with zero prompt storage and spills cleanly on saturation. Model knobs: `models.<name>.pin` (slot name, `"node:NAME"`, or `"tag:TAG"`, list entries OR-ed), `max_replicas` (default 1; queue-ETA vs cold-load gated scale-out into empty slots only, never evicts), `replica_policy` (`spread` default, `pack`, `prefer_local`), per-model external OpenAI passthrough (`url`, optional `api_model`, and `allow_plaintext` for Ollama, LM Studio, KTransformers, or AirLLM HTTP servers with no-op unloads), and opt-in `allow_disk_offload: true` for `llama.cpp` `mmap` disk streaming on NVMe SSDs. Top-level `pools.<name>` groups heterogeneous models (`quality_first` overflow, `fastest`, or `weighted`), advertises in `GET /v1/models`, emits `X-LOCAILITY-Pool`, `X-LOCAILITY-Resolved-Model`, and `X-LOCAILITY-Route` headers, and fails over once to healthy secondary members when a primary node drops.

Discovery (`discovery.mode` of `static` default, `file`, or `env`, plus `discovery.file`, `env_var`, `seeds`, `refresh_s`) merges a JSON node list at startup and on `POST /admin/nodes/discover`. Static `nodes` entries always win name collisions and are reported as `overridden`.

### Opt-in coordinator identity and LAN mDNS advertisement

Single-machine and worker-only installs advertise nothing on the network by default. To make a coordinator discoverable on a trusted LAN without exposing `/admin/*` or `/dashboard`:

- **Identity (`0600` Ed25519):** `locaility coordinator identity` initializes `<state_dir>/identity/coordinator.{key,pub}` (`0600`) and prints the public ID (`32-hex`) and `sha256:<64-hex>` fingerprint.
- **Encrypted LAN listener (`gateway.lan`):** `locaility coordinator advertise on` (pass `--yes` or `--enable-lan-listener` when `gateway.host` is loopback) opens the dedicated `locaility-lan-v1` authenticated AEAD listener on `gateway.lan.host:gateway.lan.port` (default `0.0.0.0:18769`, optional `allowed_cidrs` such as `192.0.2.0/24` and `2001:db8::/64`) while keeping `/admin/*` and `/dashboard` loopback-only (`403 lan_admin_forbidden` on LAN).
- **mDNS DNS-SD (`_locaility._tcp.local.`):** publishes `PTR`, `SRV`, `TXT` (`v=1`, `id`, `fp=sha256:<64-hex>`, `proto=lan-aead-v1`, `api=1`, `ver`, `role=coordinator`, `slots`), `A`, and `AAAA` records (for example target `coordinator.example.local`) across active non-virtual LAN interfaces (`gateway.lan.interfaces`), and sends a `TTL=0` goodbye packet on shutdown or drain. Inspect or toggle with `locaility coordinator status` and `locaility coordinator advertise on|off|status`.

### Client coordinator discovery, selection, pinning, and failover

Clients can discover and pin a remote LAN or cross-VLAN coordinator while keeping `127.0.0.1:18765` as the zero-network default:

- **Discovery sources:** `_locaility._tcp.local.` mDNS, unicast DNS-SD SRV/TXT (`_locaility._tcp.<domain>`, generated via `locaility coordinator print-dns --domain example.com`), IT-managed JSON files or `https://` URLs (`locaility coordinator print-it-config --url lan://coordinator.example.local:18769`, `<= 5s` timeout, `<= 64 KiB` cap, redirects refused), or manual `lan://` / `https://` URLs.
- **Trust & `0600` persistence (`<state_dir>/client_coordinator.json`):** discovered records are untrusted until pinned via `--fingerprint sha256:<64-hex>` (or IT `require_pinned: true`) or explicit user-confirmed TOFU; plaintext `http://` beyond loopback is refused without `--allow-plaintext`. DHCP/IP changes verify possession of the pinned Ed25519 key via a 16-byte CSPRNG challenge on `GET /lan/identity`, whereas a changed Ed25519 key blocks immediately with `coordinator_key_changed` until `locaility coordinator forget <ID>`.
- **Precedence, nearest-healthy ordering, and `60s` sticky failover:** CLI `--coordinator` -> `LOCAILITY_GATEWAY_URL` -> saved selection (`local`, `manual`, or `auto`) -> `local`. In `auto` mode, trusted healthy candidates sort by `local` -> same `/24` or `/64` subnet -> lowest RTT -> lexicographic `id`. Pre-accept primary failures fail over strictly across trusted `fallback_order` entries with a `60s` sticky failback cooldown; HTTP `410` user cancellations and mid-stream drops never retry.
- **Surfaces:** `locaility coordinator list|select|forget|print-dns|print-it-config`, `locaility install --coordinator <URL|ID> --coordinator-fingerprint sha256:<64-hex>`, `llm-ask --coordinator <URL|ID>`, loopback `GET/POST /admin/coordinators` (`/dashboard/nodes` `#card-coordinators`), read-only MCP `locaility_coordinator`, and transparent loopback `/v1/*` harness forwarding over `locaility-lan-v1`.

### Approved LAN worker pairing (SAS handshake and `0600` credential sealing)

Workers can request to join a LAN coordinator without SSH or manual token copying while keeping unapproved peers completely excluded from `Config.nodes` and credential material:

- **Worker request (`locaility node join` / `locaility install --role worker`):** generates `<state_dir>/identity/worker.{key,pub}` (`0600`), announces `_locaility-join._tcp.local.` only while active (sending a `TTL=0` goodbye on approve, reject, or expiry), completes a mutual X25519+Ed25519 handshake on `POST /pair/request`, and displays a single-use 6-digit `DDD-DDD` SAS code (`300s` TTL, 3-attempt lockout, per-IP `5/min` and `32` global pending limits).
- **Admin approval (`locaility node pending|approve|reject`, `/dashboard/nodes` `#card-worker-pairing`):** verifies `--code <DDD-DDD>` (or `--fingerprint sha256:<64-hex>`) and requires `--as <distinct-name>` on case-insensitive name collisions. Approval mints unique per-worker `0600` bearer + HMAC credentials outside `config.json`, delivers them sealed under ChaCha20-Poly1305 AEAD to `0600` `worker_credentials.json` (`require_signed: true`, `allow_plaintext: false`, `allow_downloads: false`, `allow_remote_host_priv: false`, Mode B `allowed_coordinators`), registers `lan://<host>:18770` (`source: "paired"`, static wins on collision), and probes `/health` + `/hardware` (#60) to size reserve-honoring slots without unloading busy workers.
- **Revocation, persistent tombstones, worker `leave`, and `0600` audit (`locaility node revoke|leave`, `POST /admin/nodes/pairing/{id}/revoke`):** revoking a paired worker immediately removes it from `Config.nodes` and `Scheduler`, deletes its `0600` paired credentials, tears down active Mode B RPC/distributed sessions, applies `--in-flight cancel` (default) or `drain`, sends a best-effort signed `POST /pair/revoke` notice (making the worker drop `worker_credentials.json` and block old tokens), and writes a `0600` `<state_dir>/pairing/revoked.json` tombstone surviving coordinator restarts until a fresh SAS pairing request (`previously_revoked: true`) is explicitly approved. Workers can also drop local credentials offline via `locaility node leave`. Every transition logs a control-character-sanitized, secret-free record to `0600` `<state_dir>/pairing/audit.jsonl` and emits `pair.requested`, `pair.approved`, `pair.rejected`, `pair.expired`, `coordinator.key_changed`, `node.key_changed`, and `node.revoked`.

## 3. Transport security

Layers stack on top of bearer auth:

1. **Bearer tokens, env only.** Workers accept tokens from `token_env`; the worker accepts a comma-separated list so rotation is zero-downtime. Never put a token in `config.json`; use a `0600` `EnvironmentFile=` on systemd hosts. Generate with `openssl rand -hex 32`.
2. **HMAC-SHA256 request signing.** Signed requests carry `X-Locaility-Timestamp`, `X-Locaility-Nonce` (32 hex chars), and `X-Locaility-Signature` (`v1=` plus 64 hex chars) over `METHOD\npath?query\ntimestamp\nnonce\nsha256_hex(body)`. The worker checks headers, nonce bounds, skew via `--max-skew-s` (default 300), then the HMAC against any key from `--signing-key-env` (falling back to the bearer env), then a bounded 10,000-entry replay cache. Enforcement is ON by default on non-loopback binds when keys exist, OFF on loopback. `--require-signed` and `--allow-unsigned` override.
3. **HTTPS or an encrypted overlay.** https URLs are always allowed. `ca_cert` pins a custom CA bundle for self-signed or internal-CA certificates. Any other scheme, and plain http to a non-loopback host without `allow_plaintext`, is refused.
4. **Worker identity pinning.** Set `node_id` on the coordinator and `--node-id` or `LOCAILITY_NODE_ID` on the worker. The worker echoes it in the `"node_id"` body field and the `X-Locaility-Node-Id` header; the coordinator compares in constant time and rejects a mismatch, so a rogue machine cannot impersonate a configured worker.

`GET /health` stays unauthenticated on both sides so liveness probes keep working under enforcement.

## 4. Health probes, failover, dropout

A background loop probes `GET <node url>/health` every `gateway.node_health_interval_s` (default 5.0; zero or less disables polling) with a `gateway.node_health_timeout_s` timeout (default 3.0). After `gateway.node_failure_threshold` consecutive failures (default 2) the node is marked down; one success restores it.

- The scheduler stops placing new work on down-node slots. Idle slots are emptied so a recovered node reloads clean.
- A model that fits only on down nodes fails fast with `503` and code `node_unavailable` instead of queueing until timeout.
- A mid-request transport failure on a remote slot marks that node down and retries **exactly once** on a healthy sibling, tagged with the `X-LOCAILITY-Failover: <old-slot>-><new-slot>` header. The retry does not cascade.
- The implicit `local` node never fails over and is never probed, so single-machine installs keep plain `502 backend_error` behavior.
- Mid-stream dropout cannot change the status line, so the gateway emits one OpenAI-shaped SSE error event with `code: node_unavailable`, logs the failure, and closes the stream.

Inspect state with `GET /admin/nodes`, which returns a `host` summary plus one enriched entry per remote node: health state, installed LocAIlity `version` (from the coordinator or worker `/health` / `node.ready`), failure count, slot allowance, loaded models, `source`, routing fields, non-secret badges (`transport`, `signed`, `identity_pinned`, `ca_verified`), and (once probed) a live `hardware` capability and drift summary. Token and signing-key values never appear. See [[Dashboard, ROI, and Energy|Dashboard-ROI-and-Energy]] for the Nodes card and Discover button.

On worker join, periodic health checks, `locaility install`/`update`, and `locaility doctor`, the coordinator probes each worker's `GET /hardware` endpoint for full `HardwareInfo` (RAM, disk, GPU VRAM/unified memory, profile, timestamp). Older workers omitting the new fields still work with an explicit `capability unverified` warning and configured-budget fallback. If a worker rejects a load with HTTP `413 hardware_capacity_exceeded`, the coordinator marks a per-node capacity block and fails over to another healthy fitting node without blind retries until a fresh verified `/hardware` probe succeeds.

`llm-use pick` and `locaility_pick` use live per-node slot occupancy (`in_flight` / `max_concurrency`), node health, and model `pin` rules (`slot`, `node:<name>`, `device:cpu`/`device:gpu`, `tag:<tag>`) to route onto warm or idle fitting slots across healthy nodes and report `node`, `slot`, `busy`, and `parallel_ready` hints without hardcoding hostnames in prompts.

## 5. Remote worker model inspection and opt-in downloads

Operators and agents can inspect worker storage and slot capacity or trigger approved model downloads through the coordinator without SSHing into worker hosts:

- Workers expose `GET /models`, `POST /models/plan` (strictly dry-run, zero writes), and `POST /models/download` behind bearer + HMAC + `node_id` auth (`401` first). `POST /models/download` returns `403 downloads_disabled` unless the worker explicitly opted in via `--allow-downloads` or `allow_downloads: true` in worker `config.json`.
- Coordinator admin endpoints: `GET /admin/nodes/{name}/models`, `POST /admin/nodes/{name}/download/plan`, and `POST /admin/nodes/{name}/download` (requires `"confirmed": true`, enforces single-download lock `409 download_in_progress`, reloads config after registration, and emits `download.*` events).
- CLI and MCP: `llm-find need <workload> --node <name>`, `llm-find get <repo> --capability <cap> --node <name>` (dry-run by default; `--download` after explicit user approval stating node name, download size, memory estimate vs slot budget, and remote free disk), and the optional `node` parameter on `locaility_need` / `locaility_find_get`.
- Dynamic per-task placement, concurrent DAG fan-out, and trusted LAN staging: `POST /admin/plan` (`llm-use plan-task`, `locaility_plan`) water-fills subtasks most-constrained-first across `local` and `1..N` healthy worker nodes while enforcing per-subtask tier floors, pre-binds `<task_id>:<subtask_id>` task holds with non-disruptive TTL leases (`POST /admin/plan/{task_id}/release`), and pairs with `X-LOCAILITY-Node` / `X-LOCAILITY-Slot` / `X-LOCAILITY-Pin-Mode` request targeting plus concurrent DAG/batch execution in `llm-ask batch`, `llm-ask chain` (`depends_on`), and MCP `locaility_ask` (`subtasks`). It also stages already-installed cluster weights over authenticated + HMAC-signed LAN (`POST /admin/nodes/{name}/stage` -> worker `POST /models/stage` with streaming SHA-256 verification and `507` disk-reserve check) and always requires explicit user approval before any internet download.

## 6. Worker event forwarding

Workers can push lifecycle events back to the coordinator so one place sees the whole pool: `slot.*` and `task.*`, plus `node.ready` and `node.draining`.

```sh
locaility-node --host 0.0.0.0 --port 18770 --advertise-host 198.51.100.20 \
  --coordinator-event-url https://192.0.2.10:18765
```

`--coordinator-event-url` overrides `gateway.coordinator_event_url` (which also works for the gateway itself, with its push key from `gateway.coordinator_signing_key_env`). The URL must be https or plaintext http on loopback; pass `--allow-plaintext` for a non-loopback coordinator or the worker exits with code 2. Pushes are HMAC-signed with the worker node signing key and verified at `POST /admin/nodes/events`, then re-emitted locally so `llm-use wait` and the `locaility_wait` MCP tool see worker events too. On `SIGTERM` or `SIGINT` a worker announces `node.draining` and waits a grace period so the coordinator can shed load first. Event transports and schema: see [[Events and Automation|Events-and-Automation]].

## 7. Mode B: automated cross-node sharding and config hooks

For one model larger than any single machine's VRAM, LocAIlity sets up and tears down cross-node `llama.cpp` RPC sharding automatically over the existing signed worker port (`18770`, zero extra router or firewall ports):

- **Sharded slot orchestration (`slots[].shard_nodes`)**: declare a pooled sharded slot (for example `"shard_nodes": ["local", "worker-a"]`, `"allow_cpu_shards": false`) alongside single-node Mode A slots, or select the `pooled-sharded` layout in `locaility plan` (which also reports per-node GiB splits and `1GbE` vs `10GbE+` link-speed warnings). Single-node models always prefer Mode A slots (zero LAN tensor hops), while oversized models (`[FITS, fit=sharded]` in `llm-find need/get/fit`) place onto the sharded slot with Mode A/B GPU mutual exclusion and multi-node `/control/config` locks.
- **Loopback `rpc-server` + ChaCha20-Poly1305 AEAD tunnel**: upstream `rpc-server` has no built-in auth, so `locaility-node` never exposes it on a LAN interface. `POST /rpc/start` verifies Bearer + HMAC-SHA256 signatures, a private LAN/WireGuard/Tailscale peer IP, a non-empty coordinator allowlist (`--allow-coordinator <UUID_OR_CIDR>` or `node.allowed_coordinators`, populated automatically by `locaility node add --ssh`), and the `node_busy` guard (`409 node_busy`), then binds `rpc-server` strictly to `127.0.0.1` (enabling `rpc-server -c` local tensor caching when free disk after reserves permits) and tunnels frames over `GET /rpc/tunnel` (`Upgrade: locaility-rpc-v1`) using RFC 8439 ChaCha20-Poly1305 AEAD with `2s` heartbeats.
- **Fast teardown, observability, and experimental runtimes**: if any shard worker drops mid-request, the coordinator terminates the sharded backend within `< 1s`, frees surviving workers back to Mode A, and returns HTTP `503` or an SSE error with `code: shard_node_unavailable` (no silent TCP hangs). Unauthenticated `GET /health` exposes leak-free `sharded_models` layer ranges (logical aliases only), while `/dashboard/nodes` (`Cross-Node Sharded Models`) and `locaility tui` (`[SHARDED]`) show per-node layer splits, `cached` indicators, and link warnings. For safetensors runtimes, `locaility-node --allow-experimental-distributed` enables opt-in experimental `vLLM` + Ray and `SGLang` rank `1..N-1` multi-node orchestration (`/distributed/{start,stop,status}` with all-node weight preflight returning `422 weights_missing_on_worker`), and manual `"rpc_workers"` / `"distributed_executor_backend": "ray"` / `"distributed"` config hooks remain supported.

## 8. Quick verification

1. `POST /admin/nodes/discover` or `/admin/reload`, then confirm `state: healthy` in `GET /admin/nodes`.
2. Load a model into the remote slot and send a test request; check `X-LOCAILITY-Slot` points at the remote slot.
3. On the worker, `nvidia-smi --query-compute-apps=pid,gpu_uuid,used_memory --format=csv` to confirm distinct backend PIDs on the GPUs pinned by `slots[].gpus`.
4. Stop the worker and re-request: expect a fast `503 node_unavailable`, not a hang.
5. For a repeatable multi-host test (skipped cleanly in CI when unconfigured), run `LOCAILITY_TEST_NODES="a=<url>,b=<url>" LOCAILITY_TEST_MODEL=<name> cargo test --test distributed_fleet distributed_network_multi_host_failover -- --nocapture` (optionally with `LOCAILITY_TEST_DROP_NODE` and `LOCAILITY_TEST_DROP_CMD` to verify live mid-run dropout failover). See [docs/distributed.md](https://github.com/TunedChaos/locaility/blob/main/docs/distributed.md).

Next: [[CLI and MCP Reference|CLI-and-MCP-Reference]] for flag detail, [[Hardware Profiles and Resources|Hardware-Profiles-and-Resources]] for sizing, [[Troubleshooting and FAQ|Troubleshooting-and-FAQ]] for handshake and skew failures, and [[Security, Licensing, and Contributing|Security-Licensing-and-Contributing]] for credential handling rules.
