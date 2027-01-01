`GET /dashboard` and `GET /dashboard/{*path}` serve a self-contained SvelteKit 2 + Svelte 5 + Tailwind v4 + DaisyUI v5 single-page application embedded directly inside the `locaility-gateway` binary (zero external CDN, zero runtime Node.js dependency). It organizes live telemetry and administration across six views: **Overview** (`/dashboard`), **Live & Queue** (`/dashboard/live`), **Nodes & Slots** (`/dashboard/nodes`), **Models & Profiles** (`/dashboard/models`), **Energy & UPS** (`/dashboard/energy`), and **Control Panel** (`/dashboard/control`).

Canonical references: [docs/dashboard.md](https://github.com/TunedChaos/locaility/blob/main/docs/dashboard.md) and [docs/energy.md](https://github.com/TunedChaos/locaility/blob/main/docs/energy.md).

## Six views, theming, and collapse persistence

- **Overview (`/dashboard`)**: Health KPI card, Usage ROI & Net Savings (including electricity-adjusted net savings when `$/kWh` is configured), Active Live Streams summary, Fleet & Power Snapshot, Usage Monitor & Forensics, and History Analytics charts.
- **Live & Queue (`/dashboard/live`)**: live per-slot streaming Prompt and Output panes, node filter bar, crash-durable **Upcoming** queued prompt inspector (`410` inline cancel and crash-recovered **Interrupted** prompts), and Queue / Load Balancer / Task Holds table.
- **Nodes & Slots (`/dashboard/nodes`)**: stacked host and worker topology cards, `Discover`, `+ Add / Provision Node` static/SSH wizard, worker drain/update/token-rotate actions, and Configured Slots manual load / cooperative unload controls.
- **Models & Profiles (`/dashboard/models`)**: local and remote worker model inventory, unused-model prune dry-run and apply, Hugging Face workload finder and external challengers, parameter profile posture/override editor, and scrollable Speed & Throughput Benchmarks.
- **Energy & UPS (`/dashboard/energy`)**: GPU/CPU/wall wattage and kWh/cost rollups (`today`, `24h`, `7d`, `30d`), USB HID UPS status (`OL`/`OB`, battery charge, runtime, on-battery auto-unload), and the `$/kWh` Utility Rate & UPS Calibration form.
- **Control Panel (`/dashboard/control`)**: six-domain configuration and host lifecycle workspace (`Preferences & Setup`, `Gateway, Routing & Reserves`, `Nodes, Discovery & SSH`, `Models, Runtime & Cleanup`, `Energy & UPS Protection`, `Rules, Webhooks, Services & Doctor`).
- **Themes and collapse state**: eight curated DaisyUI v5 themes (`locaility-dark` default, `locaility-light`, `night`, `dracula`, `nord`, `corporate`, `dark`, `light`) persist in `localStorage` (`locaility.dashboard.theme`), and per-card collapse states persist under `locaility.dashboard.collapsed`.

## Opening it and live updates

- Default install binds to loopback, so open `http://127.0.0.1:18765/dashboard` (no admin token required on loopback).
- Binding to a non-loopback address refuses to start unless `gateway.admin_token_env` (default `LOCAILITY_ADMIN_TOKEN`) is set or `--allow-insecure-lan` is passed (not recommended).
- The app connects to `/dashboard/ws` and receives state snapshots (`health`, `slots`, `queue`, `host`, `nodes`, `holds`, `task_queue`, `usage`, `resources`, `live`, and `control`) on connect and on change (checked once per second), 15 s heartbeats, and coalesced `{"type": "live"}` streaming updates (at most one per 100 ms).
- When disconnected, the store reconnects with exponential backoff (1 s to 30 s) and falls back to 2 s REST polling, pausing automatically while the browser tab is hidden.

## Web Control Panel, execution locks, and `Stage for Idle`

`/dashboard/control` pairs full configuration editing with live execution safety backed by `/admin/control/*`:

- **Mutability tiers**: every field shows a `FieldTierBadge` (`Hot-reload`, `Locked while active`, or `Restart required`). Hot-reloadable settings (`gateway.idle_timeout_s`, `preferences.*`, `profile_posture`, `energy.cost_per_kwh`, `gateway.load_balancing.*`) apply immediately even during active inference.
- **Live WebSocket locks and `409` guard**: when active requests, queued prompts, or task holds lock a scope (`Global`, `LocalHost`, `Slot`, `Node`, or `Model`), `/dashboard/ws` pushes the live `ExecutionLock` so `LockBadge` indicators disable `Apply Now`. Any racing immediate write is rejected fail-closed with HTTP `409 Conflict` (`execution_in_progress`), keeping draft edits intact.
- **Stage for Idle**: clicking **Stage for Idle** queues the validated mutation (`202 Accepted`, `stg-<N>`). The gateway's `ControlCoordinator` drains and applies staged items automatically the moment their required scopes become idle.
- **Dry-run diff and 1-click backup rollback**: **Preview Dry-Run / Backups** opens `DiffBackupDrawer` showing leaf-level `before` vs `after` JSON diffs before writing disk, and every write snapshots `config.json.locaility-bak-*` first for 1-click rollback.
- **Zero secrets and host privilege guard**: literal secrets are scrubbed on read and rejected on write (env-var names only), and host-execution routes (`/admin/control/system`, SSH worker ops, model downloads) enforce `403 control_host_forbidden` against unauthenticated non-loopback peers.

## Nodes and multi-node visibility

The Nodes & Slots view renders topology from `GET /admin/nodes` and `/dashboard/ws` as uniform stacked cards (`.node-list` / `.node-item`):

- **Top row**: `ready`/`down` pill, node name, `host`/`worker` role badge, version pill (`vX.Y.Z`, amber `.warn` on version skew against the host), optional `disabled` pill, URL, optional wall W and `UPS OL`/`OB` pills, **Live feed** jump button, and worker lifecycle actions.
- **Metrics & metadata rows**: slot memory allowance, `in_flight`/`max_concurrency`, deduplicated slot list, verified hardware summary, loaded models, and non-secret security/discovery badges (`https`, `CA`, `signed`, `pinned`, `discovered`/`static`, tags, non-default `wN pM`, and failure counts). Token values and signing keys never appear; see [[Multi-Node and Distributed|Multi-Node-and-Distributed]].
- Consistent node badges (`local` vs worker, or muted eligible nodes) appear across Slots, Queue, Model performance, Models Inventory, and Live, while host-scoped telemetry cards (`Usage Monitor`, `Queue and load`, and single-host `Energy`) display a `local` scope badge when remote workers exist.

## Live prompt and output grid (`/dashboard/live`)

Each running slot column shows `node` and `GPU`/`CPU` device badges, model alias + artifact detail, slot, task/step/round metadata, elapsed time, and `tok/s`, with monotonic streaming `Prompt` (`.live-expand`) and `Output` (`.live-jump`) panes kept strictly in bounded in-memory buffers (never written to `locaility.db` or logs, and gated by `dashboard.live_content` and loopback/admin-token rules). Clicking **Live feed** (`.node-live-jump`) on any node card navigates directly to `/dashboard/live` filtered to that node.

Below active streams, the **Upcoming** panel inspects queued prompts from `queue.db` (or Valkey / memory) pinned by `request_id`, supporting inline-confirmed **Cancel queued prompt** (`POST /admin/queue/{request_id}/cancel` -> non-retryable HTTP `410`) and zero-token `prompt_uuid`-deduplicated crash-recovered **Interrupted** prompts with `incomplete` / `retrying` / `complete` status pills, **Select all** / **Select incomplete** / **Select complete** checkboxes, an inline **Inspect** full prompt/output/metadata viewer, **Retry** + optional model override (`auto` or configured models) + **Copy output** (`POST /admin/queue/{request_id}/retry`, `POST /admin/queue/retry`), **Copy prompt**, and inline-confirmed **Dismiss** / **Dismiss selected** / **Dismiss all** (`POST /admin/queue/{request_id}/dismiss`, `POST /admin/queue/dismiss`).

## Usage monitor, history graphs, and transparent ROI

- **Usage Monitor (`/dashboard`)**: host CPU, RAM, swap, VRAM, GPU power, top processes (`monitor_samples`), and clickable OOM/crash forensics windows (`.mon-event`, `.mon-latest` via `GET /admin/monitor` and `locaility monitor`); see [[CLI and MCP Reference|CLI-and-MCP-Reference]].
- **History Analytics (`/dashboard`)**: `GET /admin/history?range=1m|5m|15m|30m|1h|24h|7d|30d` drives `Local vs cloud share`, `Savings`, `Queue and load`, `Effort`, and `Model performance` (persisting selected and visible ranges in `localStorage`).
- **Transparent ROI**: `GET /admin/usage` and Overview separate clean first-pass local savings (`est. gross saved (upper bound)`) from local retry churn (`retry_pct`, `est_retry_churn_usd`), recorded cloud spend/escalations (`est_net_saved_usd`), and electricity cost (`est. power cost` and `est. net after power` when `energy.cost_per_kwh` is set). See [docs/benchmark-ab.md](https://github.com/TunedChaos/locaility/blob/main/docs/benchmark-ab.md) and [[Architecture and Hybrid Workflow|Architecture-and-Hybrid-Workflow]].

## Energy tracking, USB HID UPS, and `$/kWh` pricing

GPU, CPU (RAPL or `"cpu_estimated": true`), and optional NUT/`upower` USB HID UPS wall-plug wattage are integrated into kWh across `today`, `24h`, `7d`, and `30d`:

| Key | Default | Meaning |
|---|---|---|
| `energy.enabled` | true | Run the energy sampler |
| `energy.interval_s` | 10 | Seconds between samples |
| `energy.retention_days` | 31 | Days of samples kept |
| `energy.cost_per_kwh` | unset (`0.16` setup & bench ref) | Electricity price per kWh (configurable live in `/dashboard/energy`; `locaility setup` and benchmark harnesses default to `$0.16/kWh` USD reference) |
| `energy.currency` | USD | 3-letter ISO currency code |
| `energy.generation` | unset | File or URL with a local generation reading |
| `energy.surplus_threshold_w` | 0 | Net watts at or below this count as surplus |
| `energy.prefer_surplus_windows` | true | Hold new model loads outside surplus windows |
| `energy.surplus_max_wait_s` | 300 | Longest hold waiting for a surplus window |
| `energy.ups.enabled` | false | Enable NUT/`upower` wall-power telemetry and on-battery protection |
| `energy.ups.provider` | `auto` | `nut`, `upower`, or `auto` |
| `energy.ups.nominal_watts` | unset | Rated real-power capacity in watts used with `ups.load` when NUT omits `ups.realpower` |
| `energy.ups.tare_w` | unset | Static background load in watts sharing the UPS (`host_wall_w = max(0, wall_w - tare_w)`) |
| `energy.ups.unload_on_battery` | true | Unload local and worker models and defer new GPU loads after `on_battery_grace_s` on battery (`OB`) |

Surplus scheduling and UPS protection: when a generation source is configured and the latest fresh sample shows net draw above `energy.surplus_threshold_w`, the scheduler holds new model loads until a surplus window appears (up to `energy.surplus_max_wait_s`). When `energy.ups.enabled` is true, `/dashboard/energy` and `/dashboard/nodes` surface wall-plug wattage, tared host wall draw, UPS state (`OL`/`OB` and battery percent), fleet + per-node worker wall draw (`node_energy_samples`), live `$/kWh` utility tariff editing (`POST /admin/control/config` and `POST /admin/energy`), `energy.ups_on_battery` / `energy.ups_on_line` events, and automatic local/worker model unload on sustained battery power. See [[Events and Automation|Events-and-Automation]] and [docs/energy.md](https://github.com/TunedChaos/locaility/blob/main/docs/energy.md).
