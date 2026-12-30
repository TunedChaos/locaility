`GET /dashboard` serves one self-contained page: plain HTML, CSS and vanilla JavaScript embedded in the binary, no CDN and no build step. It covers health, slots, queue, usage, the live prompt/output grid, history graphs, savings and energy.

Canonical references: [docs/dashboard.md](https://github.com/TunedChaos/locaility/blob/main/docs/dashboard.md) and [docs/energy.md](https://github.com/TunedChaos/locaility/blob/main/docs/energy.md).

## Mental model

The page is a read-only cockpit over data the gateway already collects. Nothing extra is required to start: the sampler threads write into SQLite and the dashboard renders whatever exists. Empty states say "not enough data yet" until real traffic arrives.

## Opening it

- Default install binds to loopback, so open `http://127.0.0.1:18765/dashboard`.
- Loopback binds need no admin token. Admin routes are open there by default.
- Binding to a non-loopback address refuses to start unless a token is configured or `--allow-insecure-lan` / `gateway.allow_insecure_lan: true` is passed (not recommended).

## Live updates and fallback

- The page opens a WebSocket to `/dashboard/ws`.
- The gateway pushes a snapshot of health, slots, queue, usage and the live view on connect and on change (checked once per second), plus a heartbeat every 15 seconds.
- While requests run it also sends live slot updates, coalesced to at most one per 100 ms.
- If the socket drops, the page reconnects with backoff (1 s doubling to 30 s) and polls the REST endpoints every 2 seconds instead.
- Socket and polling both pause while the tab is hidden and resume when it becomes visible.

## Health, slots and queue

The Health card lists slots, queued (waiting for a slot, never dispatched), running (in flight across all slots) and the idle timeout in seconds. When at least one remote node is configured, a fifth stat shows `<healthy>/<total>` (`nodes online (1 host + N worker(s))`), highlighting red if any worker is down. The same fields travel in the `/dashboard/ws` snapshot and in `GET /health`.

## Nodes and multi-node visibility

The Nodes card renders topology from the `host` and `nodes` keys of the WebSocket snapshot and `GET /admin/nodes` as uniform stacked cards (`.node-list` / `.node-item`) for the local host and each remote worker:

- **Top row**: state pill (`ready` or `down`), node name, role badge (`host` or `worker`), installed LocAIlity version badge (`vX.Y.Z`, highlighted in amber when a worker's version differs from the host), optional `disabled` pill when `enabled` is false, URL, and a **Live feed** jump button.
- **Metrics row**: slot memory allowance in GiB, `in_flight`/`max_concurrency` active count, slot names, live verified hardware capability summary (GPUs/VRAM, CPUs, RAM, free disk), and loaded models (or `idle`).
- **Metadata row**: non-secret badges (admin auth and discovery mode on the host; discovery source `static` or `discovered`, `transport`, `CA`, `signed` or `unsigned`, `pinned`, tags, and conditional routing or failure details on workers).
- A **Discover** button in the header runs `POST /admin/nodes/discover` and reports added, overridden and failed probes.
- With no remote nodes the card stays compact: the host card plus a muted "no remote nodes configured" line.
- When remote workers are configured, consistent node badges (`local` vs worker name, or muted eligible nodes) also appear across **Slots**, **Queue** (models and task holds), **Model performance**, and **Live**, while **Usage Monitor**, **Energy**, and **Queue and load** carry a `local` scope badge for host hardware telemetry. **Slots** also displays inline EWMA `tok/s` and estimated wait pills once a slot completes requests, and **Queue** shows a compact load-balancing bar (mode, affinity hit rate, spills, pool overflows, scale-out skips) plus configured virtual model pools.

Token values and signing keys never appear in payloads or on the page; only booleans do. See [[Multi-Node and Distributed|Multi-Node-and-Distributed]].

## Live prompt and output grid

The Live card has one column per running slot: a trimmed prompt preview with an expand control, and the output lined up under it. Column headers show model, slot, task id, step and fix round, elapsed time and tokens per second.

- Visibility: prompt and output are served only to clients that pass the live-content rules. When an admin token is configured it must be presented even from loopback; otherwise only loopback clients qualify. `dashboard.live_content` turns content off entirely, leaving a placeholder.
- Ownership: each slot carries a `node` field (reading `local` when absent) and `device` (`gpu` or `cpu`), shown as compact badges per column (and alongside slot names in the Slots card).
- Filtering: with more than one feed, a tab bar appears with All plus one tab per node (local first, then alphabetical) with feed counts. All groups columns into per-node sections; a single node shows a flat grid.
- Jump links: `.node-live-jump` on the host strip and each worker row selects that node, expands the Live card and scrolls to it. `.live-expand` opens the full prompt.
- Content stays in a bounded in-memory buffer per slot and is never written to the usage database or logs.
- Upcoming queued prompts and cancel: below the active columns, an auto-collapsing **Upcoming** panel shows waiting prompts ordered by queue position (backed by private `0600` SQLite WAL `queue.db`, optional Valkey, or memory-only via `queue_store.persist_queued_prompts: false`, after `secret_guard`), pinned by `request_id` across queue shifts, with inline-confirmed **Cancel queued prompt** (`POST /admin/queue/{request_id}/cancel`; returns `409` once running) and a crash-recovered **Interrupted** list with **Copy prompt** and **Dismiss** (`POST /admin/queue/{request_id}/dismiss`).
- Polling fallback reads `GET /admin/live`, which enforces admin auth before the live-content rules.

## Usage monitor and forensics

The Usage Monitor card displays host hardware telemetry (CPU, RAM, swap, VRAM, GPU power, and top processes from `monitor_samples`) alongside OOM-kill and crash forensics events (`.mon-event`, `.mon-latest` from `monitor_events`), served via `GET /admin/monitor` and inspectable from the CLI with `locaility monitor`. All telemetry lives in `locaility.db`, survives restarts, and stores zero prompt or response text. For the full command surface, see [[CLI and MCP Reference|CLI-and-MCP-Reference]].

## History graphs and time ranges

`GET /admin/history?range=RANGE` returns downsampled series, at most 240 points each. Valid ranges: `1m`, `5m`, `15m`, `30m`, `1h`, `24h`, `7d`, `30d`. Anything else returns 400.

| Graph | Source |
|---|---|
| Local vs cloud share | usage rows per bucket: local requests and cloud skips, requests and tokens |
| Effort | `effort_events`: tasks, average rounds, clean first-pass rate, tokens, wall time |
| Model performance | usage rows per model: requests, tokens per second, time to first token |
| Queue and load | `resource_samples`: queue depth, RAM, VRAM, CPU, with a dashed RAM ceiling |
| Savings | local tokens served instead of cloud, plus an estimated cost |

Notes:

- The time range picker sits in the top toolbar, outside the History group, so charts stay controllable if cards move or the group is renamed.
- A small ranges menu chooses which ranges are visible; the choice and selection persist in `localStorage`.
- `usage.ttft_ms` is measured for streaming requests to the first content-bearing chunk; non-streaming requests store latency there. Failed requests, skips and embeddings leave it null, and the first-token column shows a dash until then.
- Clients mark a task with an `X-LOCAILITY-Task` header (up to 128 characters). Successful local generations increment that task's rounds and upsert one `effort_events` row; failed requests and skips create none.
- The gateway samples queue depth, RAM, VRAM and CPU into `resource_samples` every 10 seconds and keeps 31 days.

## ROI and savings

The Savings graph converts local tokens served instead of a cloud model into an estimated cost using the configured cloud prices. Because the underlying data is counts and token totals only, no prompt or output text is needed to produce the estimate. Transparent ROI accounting (`GET /admin/usage` and `llm-ask usage`) also separates clean first-pass local work from retry churn and cloud escalations so net cloud reduction stays honest; see [docs/benchmark-ab.md](https://github.com/TunedChaos/locaility/blob/main/docs/benchmark-ab.md) for the reproducible 12-task A/B harness (`scripts/bench-ab.sh`). Pair it with the energy figures below for a true operating cost picture, and see [[Architecture and Hybrid Workflow|Architecture-and-Hybrid-Workflow]] for how cloud skips are decided.

## Card groups and layout

- Every card and group has a collapse toggle; collapsed state persists in `localStorage` under `locaility.dashboard.collapsed`. Health, Savings and Live start open; detailed history charts start collapsed.
- **Create a group**: type a name in the toolbar and click **+ New group** (or press Enter). A dashed "Drop cards here" zone appears in each empty group, and a placeholder at the bottom of the grid creates a new group from a dropped card.
- **Rename or delete**: **Rename** edits inline (Enter or blur saves, Escape cancels); **Delete** returns member cards to the main grid.
- **Move**: the whole card or group header is the drag surface. Drop on a card to reorder, on a group body or header to group, or on the grid background to ungroup. Buttons, inputs, selects, links and editable text never start a drag. Groups never nest.
- **Keyboard**: focus a grip and use Arrow keys to reorder. Shift+ArrowDown moves a card into the next group (wrapping), Shift+ArrowUp into the previous group or ungroups it.
- **Reset layout** clears saved order, custom groups and collapsed states, restoring the default History group (`Local vs cloud share`, `Effort`, `Queue and load`) and expanding everything. Group definitions persist under `locaility.dashboard.groups`.

## Admin auth and network safety

- Token env var name comes from `gateway.admin_token_env` (default `LOCAILITY_ADMIN_TOKEN`). Generate one with `openssl rand -base64 32`.
- Send it as `Authorization: Bearer <token>`, or as the first WebSocket message, a JSON object with a `token` field within 5 seconds. Never in the URL; `?token=...` is ignored.
- Store it in an environment variable or a systemd `EnvironmentFile` with `0600` permissions, never in `config.json` or git.
- Admin responses carry `Cache-Control: no-store` and `Referrer-Policy: no-referrer`. Requests pass a strict Host allowlist (`gateway.allowed_hosts`), and mutating requests and WebSocket upgrades pass CSRF and JSON Content-Type checks.

More on licensing and hardening: [[Security, Licensing, and Contributing|Security-Licensing-and-Contributing]].

## Energy tracking

GPU and CPU power is sampled, integrated into kWh and compared against local generation such as solar or a battery.

- CPU watts come from RAPL counters under `/sys/class/powercap/intel-rapl:*/energy_uj`. When unreadable and `energy.cpu_estimate` is true (default), watts are estimated as `budget * (0.15 + 0.85 * cpu_utilization)`, where budget is `energy.cpu_tdp_w`, else a readable RAPL package power limit, else 65 W.
- Estimated samples are flagged `"cpu_estimated": true` in `/admin/energy`, labelled "cpu now (estimated)" on the dashboard, and noted by `locaility energy status`. Set `energy.cpu_estimate` to false to leave CPU watts empty instead.
- Real RAPL readings without root are opt-in via a udev rule granting a group read access; see [docs/energy.md](https://github.com/TunedChaos/locaility/blob/main/docs/energy.md) for the exact commands and the privacy caveat.
- Ranges: `today` starts at local midnight; `24h`, `7d` and `30d` are rolling windows, selectable from the Energy card.

Key config:

| Key | Default | Meaning |
|---|---|---|
| `energy.enabled` | true | Run the energy sampler |
| `energy.interval_s` | 10 | Seconds between samples |
| `energy.retention_days` | 31 | Days of samples kept |
| `energy.cost_per_kwh` | unset | Price used for cost estimates |
| `energy.currency` | USD | Currency label |
| `energy.generation` | unset | File or URL with a local generation reading |
| `energy.surplus_threshold_w` | 0 | Net watts at or below this count as surplus |
| `energy.prefer_surplus_windows` | true | Hold new model loads outside surplus windows |
| `energy.surplus_max_wait_s` | 300 | Longest hold waiting for a surplus window |
| `energy.ups.enabled` | false | Optional NUT/`upower` wall-power telemetry and on-battery model auto-unload |
| `energy.ups.provider` | `auto` | `nut`, `upower`, or `auto` |
| `energy.ups.nominal_watts` | unset | Rated real-power capacity in watts used with `ups.load` when NUT omits `ups.realpower` |
| `energy.ups.tare_w` | unset | Static background load in watts sharing the UPS (`host_wall_w = max(0, wall_w - tare_w)`) |
| `energy.ups.unload_on_battery` | true | Unload local models and defer new GPU loads after `on_battery_grace_s` on battery (`OB`) |

Surplus scheduling: when a generation source is configured and the latest fresh sample shows net draw above `energy.surplus_threshold_w`, the scheduler holds new model loads until a surplus window appears, ending the hold after `energy.surplus_max_wait_s`. Requests for an already loaded model are never held. When `energy.ups.enabled` is true, the Energy card also shows wall-plug wattage, UPS state (`OL`/`OB` and battery percent), fleet + per-node worker wall draw (`node_energy_samples`), an inline **Utility rate** editor (`POST /admin/energy`), and net-of-electricity savings on the Savings card, emits `energy.ups_on_battery` / `energy.ups_on_line`, and auto-unloads local and worker models on sustained battery power. See [[Events and Automation|Events-and-Automation]] and [docs/energy.md](https://github.com/TunedChaos/locaility/blob/main/docs/energy.md).
