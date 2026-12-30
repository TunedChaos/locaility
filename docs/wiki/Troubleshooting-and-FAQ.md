When something misbehaves, do not guess. Run the deterministic checks first, read the exact error code, then apply the matching fix below.

## First diagnostic commands

| Command | What it tells you |
| --- | --- |
| `locaility doctor` | Deterministic health checks: 8 baseline checks (version sync, runtime binary, GPUs, PATH links, download lock, SQLite WAL, rule drift, gateway health) plus conditional `rules_audit` and `hardware_drift` checks. |
| `llm-use status` | Slots, loaded models, and the gateway URL agents should point at. |
| `llm-use top` | Live slot, queue, and load view. |
| `locaility rules check` | Whether every rule file is current. A non-zero exit lists the files to update. |
| `locaility --version` | Installed version (or `bin/locaility --version` in a checkout to compare repository versus installed version). |
| `llm-ask usage --days 7` | How much work stayed local over the last week. |

Run `locaility doctor` before changing anything. It is the fastest triage path.

## Where state lives

The config and the usage database live in the state directory:

- Linux and macOS: `$XDG_STATE_HOME/locaility`, usually `~/.local/state/locaility`
- Windows: `%USERPROFILE%\.local\state\locaility`
- Override on any OS: set `LOCAILITY_STATE`

Inside it:

- `config.json`, the static settings the gateway reads (ports, `slots`, `models`, `gateway`, `resources`, `nodes`). The Rust gateway also accepts TOML.
- `locaility.db`, the SQLite usage database in WAL mode (`schema_version` 3): `schema_version`, `schema_migrations`, `usage`, `cloud_usage`, `effort_events`, `resource_samples`, `energy_samples`, `node_energy_samples`, `downloads`, `task_holds`, `task_queue`, `benchmarks`, `speed_benchmarks`, `monitor_samples`, and `monitor_events` tables (counts and metadata only; never prompt or response text).
- `queue.db`, the private (`0600`) SQLite WAL queue store for crash-durable Upcoming queued prompts and non-retryable cancellation (optional Valkey backend, or memory-only with `queue_store.persist_queued_prompts: false`).
- `server.log` and `logs/last-run.log` (combined output captured by `llm-use run`).
- `backups/rules/`, rotated backups created when `locaility` edits agent rule files (keeps the 5 newest backups per target).
- `app-identity-cache.json`, the app-aware reservation cache, capped at 512 entries.

Deleting the state directory starts over. To remove only the agent rules and keep the config, run `locaility rules remove --all`.

## Common problems

### Slot or VRAM pressure, or OOM during a heavy build

- Wrap compiles, test suites, container builds, and other heavy jobs with `llm-use run --errors-only -- <cmd>` so models unload first, the job runs niced, and only the sliced failure tail prints on error.
- Check the reserve preset: `locaility update --resources light --yes` (or `shared`, the default, or `dedicated`). See [docs/resources.md](https://github.com/TunedChaos/locaility/blob/main/docs/resources.md).
- Fine-tune with `reserved_ram`, `reserved_vram`, `reserved_disk`, and `reserved_cpu_threads` in the `resources` section.
- A load that would break the reserve queues instead of failing. `resources.load_queue_timeout_s` sets the wait; unset falls back to `gateway.queue_timeout_s` (default 600), and `0` fails immediately. `GET /admin/queue` reports `reserve_waiting`.
- Set `LOCAILITY_SKIP_RESERVE_CHECK` to skip the reserve check entirely.
- App-aware reservations are on by default and hold memory back while a supported app is running. Tune with `resources.app_aware` and `resources.app_profiles`, or set `LOCAILITY_DISABLE_PKG_LOOKUP=1` to skip package-manager lookups.
- A long task that runs a build between model calls keeps its slot claim, so it is not swapped out mid-run. Send `X-LOCAILITY-Task`, plus `X-LOCAILITY-Task-Pid` for crash detection; a local hold is released after `gateway.task_crash_grace_s` once the owner process is gone.

### 403s and other gateway rejections

- Admin endpoints under `/admin` require `Authorization: Bearer <token>` when the variable named by `gateway.admin_token_env` is set. Without it they are open on loopback only.
- `403 host_forbidden`: the Host header is missing, duplicated, malformed, or not listed in `gateway.allowed_hosts`. Loopback names and the bind host always pass; entries must be exact hostnames or IP literals.
- `403 csrf_forbidden` or `415 unsupported_media_type` on POST or dashboard WebSocket upgrades: fix `Sec-Fetch-Site` / `Origin`, or send a JSON content type.
- `403 live_forbidden` on `GET /admin/live`: `dashboard.live_content` is off, or a configured admin token was not presented.
- `400 secret_detected`: `gateway.secret_guard` is set to `block`. The default is `redact`; `off` disables scanning.
- `llm-use` and `llm-ask` call the same admin endpoints, so a 403 there usually means the admin token variable is not exported in that shell.

### Model stuck in the queue, or not swapping

- `429 queue_full`: that model already holds `gateway.max_queue` (default 64) waiting requests. The response includes `Retry-After`.
- `503 queue_timeout`: the request waited longer than `gateway.queue_timeout_s` (default 600).
- `413 model_too_large`: the model's `memory_gib` fits no slot. Run `locaility plan` for a wider layout.
- `502 backend_error`: the backend failed to load or was unreachable; the slot moves to error then empty, and the next request retries.
- A swap happens only when the current model has no queued or in-flight work. This is deliberate: it stops two busy models from thrashing a slot.
- A slot claimed by a task is never handed to another task. Inspect holds with `GET /admin/queue`, release one with `llm-use release TASK`, or clear them all with bare `llm-use down`.

### Multi-node worker errors

See [docs/distributed.md](https://github.com/TunedChaos/locaility/blob/main/docs/distributed.md).

- `503 node_unavailable`: the model fits only on slots of nodes already marked down. The gateway fails fast instead of queueing behind dead nodes.
- Node down detection: `gateway.node_health_interval_s` (default 5.0), `gateway.node_health_timeout_s` (default 3.0), `gateway.node_failure_threshold` (default 2). Check `GET /admin/nodes` for per-node state.
- Plain http to a non-loopback node URL is refused until that node entry sets `"allow_plaintext": true`. For https with an internal CA, set `ca_cert`.
- `401` from a worker with signing keys: check clock skew (`--max-skew-s`, default 300) and replayed nonces. Keys rotate by passing a comma-separated list. When running `locaility doctor`, `hardware_drift` consults the running local gateway's `/admin/nodes` first so signed clusters do not trigger false 401 warnings when the node signing key is only loaded in the gateway service environment; if the gateway is stopped, export the node's `signing_key_env` / `token_env` or start the gateway.
- Identity mismatch: when a node entry sets `node_id`, the worker must echo the same id via `--node-id ID` or `LOCAILITY_NODE_ID`.
- A worker refused to bind a non-loopback address? Set `LOCAILITY_NODE_TOKEN`, pass `--token-env`, or pass `--allow-insecure-lan` explicitly.
- Failed-over requests carry `X-LOCAILITY-Failover: old-slot->new-slot`, so a retry is visible rather than mysterious.

### Installing without a Rust toolchain

- Prebuilt signed release binaries are published for Linux (`x86_64`, `aarch64`), macOS (`arm64`), and Windows (`x86_64`) with `SHA256SUMS` and SLSA build-provenance attestations. Use `scripts/install.sh`, `scripts/install.ps1`, or Homebrew (`packaging/homebrew/locaility.rb`).
- Building from source remains a first-class option via `--from-source` (`cargo build --release --locked` checking `rust-version` in `gateway/Cargo.toml`).
- The legacy Python backup gateway (`--gateway python`) was removed in `0.7.2`. If you specifically need the old Python prototype, check out release tag `v0.7.0`.

## FAQ

**Does LocAIlity log my prompts?** `locaility.db` and logs never store prompt or response text; the `usage` table records timestamps, agent, model, slot, token counts, timings, and outcome only, and active live output stays in a bounded in-memory buffer per slot. Waiting queued prompts are mirrored after `secret_guard` redaction in the separate private (`0600`) `queue.db` store for dashboard inspection and crash recovery, and are removed immediately via RAII guards when finished, cancelled, disconnected, or timed out; set `queue_store.persist_queued_prompts: false` to keep queued prompts strictly in memory.

**Can I verify prebuilt binaries or build from source?** Yes. Every release ships `SHA256SUMS` plus SLSA build-provenance attestations verifiable with `gh attestation verify`, and `--from-source` compiles `gateway/` locally with `cargo build --release --locked` whenever you prefer a local build.

**Can I use several agents at once?** Yes, that is the point. All agents point at one OpenAI-compatible base URL. The gateway keeps loaded models inside the slot budget, queues per model in FIFO order, caps concurrency per slot, swaps only when a slot is idle, and attributes usage via `X-LOCAILITY-Agent`. See [docs/gateway-spec.md](https://github.com/TunedChaos/locaility/blob/main/docs/gateway-spec.md).

**How do I update?** Run `locaility update --self` on a standalone prebuilt install (downloads the release archive, verifies `SHA256SUMS` fail-closed, atomically swaps the binary, and refreshes rules and links; pass `--version X.Y.Z` to pin a version), or `locaility update` inside a checkout (`--from-source` rebuilds `gateway/`). Rule backups are stored under `<state_dir>/backups/rules/` (5 newest per target); legacy inline `*.locaility-bak-*` backups can be cleaned up with `locaility rules audit --prune-backups --dry-run` followed by `locaility rules audit --prune-backups`. `locaility update-check` runs once per day and never downloads models.

**How do I uninstall?** Remove the rules with `locaility rules remove --all` (it strips only the marked block from each file), then delete the state directory. See the Undo section of [INSTALL.md](https://github.com/TunedChaos/locaility/blob/main/INSTALL.md).

**Where do I see the money saved?** Open the `/dashboard` page the gateway serves for health, slots, queue, and usage ROI. More in [[Dashboard, ROI, and Energy|Dashboard-ROI-and-Energy]].

## Still stuck

Capture `locaility doctor` output, `llm-use status`, and the failing response body, then check [[CLI and MCP Reference|CLI-and-MCP-Reference]] and [[Multi-Node and Distributed|Multi-Node-and-Distributed]].
