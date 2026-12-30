# Dashboard

GET /dashboard (also reachable via GET /, which responds with 307 Temporary Redirect to /dashboard) serves a self-contained page (plain HTML, CSS and vanilla JavaScript embedded in the binary, no CDN, no build step). It shows health, slots, queue, usage, speed benchmarks, model profiles, and the live prompt/output grid (displaying each model alias alongside its sanitized underlying GGUF or repo artifact subtitle when distinct), plus history graphs. Every card and section has a collapse toggle in its header; the collapsed state is remembered per browser in localStorage, with Health, Savings and Live open by default and the detailed history charts collapsed.

## Layout, collapse, and card groups

Every dashboard card and group has a Collapse/Expand toggle in its header; collapsed state is saved per browser in `localStorage` (`locaility.dashboard.collapsed`). Stacked cards such as Usage Monitor and Energy use a `.card-body.stack` class rather than ID display overrides so collapsing hides the entire card body reliably across reloads.

Cards can be arranged freely into custom collapsible groups:

- **Create a group**: enter an optional name in the toolbar above the grid and click **+ New group** (or press Enter). An unnamed group starts in inline rename mode with a "Group N" title. A dashed **Drop cards here** zone also appears inside every empty group; drag a card into it to fill the group. At the bottom of the grid a dashed placeholder reads "Drop a card here to create a new group"; dropping a card on it creates a new group already holding that card. The placeholder is never saved and never accepts group drops.
- **Rename or delete a group**: click **Rename** in any group header for inline editing (Enter or blur saves, Escape cancels), or click **Delete** to remove the group and return its member cards cleanly to the main grid.
- **Move cards and groups**: the entire card header and group header are the drag surface (the grip is a visual cue only). Drag onto another card to reorder, onto a group body or header to group, or onto the main grid background to ungroup. Interactive children (buttons, inputs, selects, links, editable text) never start a drag, so Collapse, Rename, and Discover keep working. Groups reorder at the top level and never nest inside other groups.
- **Keyboard moves**: focus a card's grip handle and press Arrow Up/Down/Left/Right to reorder within its group. Shift+ArrowDown moves the card into the next group (wrapping to the first), Shift+ArrowUp moves it into the previous group or ungroups it from the first. Group handles reorder groups with the plain arrows only.
- **Persistence and reset**: group definitions, titles, card memberships, and top-level ordering persist in `localStorage` (`locaility.dashboard.groups`). Clicking **Reset layout** clears saved order, custom groups, and collapsed states, restoring the default History group (`Local vs cloud share`, `Effort`, `Queue and load`) and expanding every section.
- **History time range bar**: the time range picker sits in the top toolbar outside the History group so charts remain controllable even if cards are moved out of the History group or the group is renamed or deleted.

## Health card

The Health card shows four stats in order: slots, queued (requests waiting for a slot, never counting dispatched ones), running (requests in flight across all slots) and the idle timeout in seconds. A fifth stat appears only when at least one remote node is configured, so single-machine setups keep a clean card: once the node list arrives, it reports `<healthy>/<total>` with the label `nodes online (1 host + N worker(s))` and highlights the value in red whenever a worker is down (before the node list arrives, it shows the raw configured count). The same fields travel in the /dashboard/ws snapshot health object and in GET /health (gateway-spec section 3.2).

## Nodes card

The Nodes card renders the node topology carried by the `host` and `nodes` keys of the /dashboard/ws snapshot and GET /admin/nodes (gateway-spec section 3.3) as uniform stacked cards (`.node-list` / `.node-item`) so the local host and every remote worker share one zero-overflow visual language across desktop and narrow viewports. Each card uses a 3-row layout:

- **Top row**: state pill (`ready` or `down`), node name, role badge (`host` in blue or `worker` in purple), installed LocAIlity version badge (`vX.Y.Z`, highlighted in amber when a worker's version differs from the coordinator host, hidden when unprobed/legacy), optional `disabled` pill when `enabled` is false, URL, and a right-aligned **Live feed** jump button (`data-live-node`).
- **Metrics row**: memory allowance in GiB, `in_flight`/`max_concurrency` active count, slot names (listed once without duplication), live verified hardware capability summary (`hw: N GPU X GiB, M CPU, R GiB RAM, D GiB free`, with an `unverified` pill if the worker returned legacy fields only), and loaded models (or muted `idle`).
- **Metadata row**: non-secret badges (`admin auth` or `open (localhost)` and discovery mode on the host; discovery source `static` or `discovered`, transport `https`/`http`/`http-loopback`, `CA`, `signed` or `unsigned`, `pinned`, and tags on workers). Routing weight/priority (`wN pM`) appear only when non-default (`weight != 1` or `priority != 0`), and failure counts plus `last_error` appear only when a worker has failures or is `down`. Token and signing-key values never appear in the payload or on the page.

With no remote nodes configured the card stays compact for single-machine setups: the host card plus one muted "no remote nodes configured" line.

The card header carries a Discover button that runs POST /admin/nodes/discover (gateway-spec section 3.3). It stays disabled while the pass runs and reports the result (added and overridden counts, failed probes) or the error in a compact status span next to it.

## Multi-node visibility across Slots, Queue, Models, and host telemetry

When remote workers are configured, node badges stay consistent across every card (blue for `local`, purple for remote workers, muted gray for unloaded eligible nodes):

- **Slots**: shows each slot's `GPU` or `CPU` device pill alongside its slot name, a `node` column showing each slot's owning node badge (`local` or worker name), and inline EWMA `tok/s`, `wait <N>ms`, and error-count pills inside the state cell once the slot records completions.
- **Queue**: displays a compact load-balancing telemetry bar (`LB: adaptive|weighted`, affinity hit rate, spills, pool overflows, scale-out skips) and any configured virtual model pools (`pool-list` showing strategy and per-member readiness/wait ETA), adds a `node` column to the models table showing active nodes currently holding each model (or muted eligible nodes when unloaded), and shows each task hold's owning node badge alongside its slot.
- **Model performance**: adds a `node` column showing live active or eligible node badges for each model from the current queue snapshot.
- **Host-scoped telemetry**: Usage Monitor, Energy, and Queue and load display a compact `local` scope badge in their card headers (and Queue and load appends `(local)` to its RAM, VRAM, and RAM ceiling legend items) only when remote workers are configured, clarifying that host hardware sensors reflect the local coordinator.
- **Zero-overflow tables**: Slots, Queue, and Model performance use compact wrapping cells with right-aligned numeric columns so cards stay inside their grid tracks without horizontal clipping at desktop, tablet, and narrow mobile widths.

## Live updates

The page opens a WebSocket to /dashboard/ws. The gateway sends a snapshot of health, slots, queue, usage and the live view when the page connects and again whenever that snapshot changes (checked once per second), plus a heartbeat every 15 seconds. While requests are running it also sends {"type": "live"} messages carrying the current live slots, coalesced to at most one per 100 ms so a busy stream cannot flood the socket. The page reconnects with backoff (1 s doubling to 30 s) and polls the REST endpoints every 2 seconds while the socket is down. It closes the socket and stops polling while the tab is hidden, and reconnects when the tab is visible again.

The Live grid has one column per running slot: the prompt (a preview showing the start and end with the middle trimmed, with an expand control for the full prompt) on one row and the output lined up under it, wrapping into new rows once the columns no longer fit at a readable width. Headers show the model, slot, task id, step and fix round, elapsed time and tokens per second. Prompt and output content is served only to clients that pass the live-content rules (issue #53: when an admin token is configured it must be presented even from loopback; otherwise only loopback clients), and dashboard.live_content (gateway-spec section 4) turns it off entirely; with it off the grid shows a placeholder. Content stays in a bounded in-memory buffer per slot and is never written to the database or logs. The polling fallback reads GET /admin/live (gateway-spec section 3.3), which enforces admin auth before the live-content rules.

Each live slot carries its `node` (reading `local` when absent) and `device` (`gpu` or `cpu`), shown as compact badges on every column. When more than one node has feeds, a filter bar appears above the grid with an All tab and one tab per node ("local" first, then alphabetical), each with a feed count. Selecting a node shows only its columns in a flat grid; the All view groups columns into per-node sections. The choice lives in memory only, and a selected node that disappears falls back to All. Column DOM nodes are never rebuilt on refresh, so streaming output and scroll position survive. The Nodes card gets a "Live feed" jump link on the host strip and every worker row: clicking it selects that node, expands the Live card when it is collapsed, and scrolls it into view.

### Upcoming queued prompts, cancel, and crash recovery

Below the active columns, the Live card includes an **Upcoming** panel backed by the gateway's crash-durable `QueueStore` (`<state-dir>/queue.db` SQLite WAL with `0600` permissions by default, optional Valkey backend, or memory-only via `queue_store.persist_queued_prompts: false`):

- **Auto-collapse and selection stability**: when nothing is queued or interrupted, the panel collapses to a compact `Upcoming (0 queued)` bar. When prompts enter the queue it auto-opens (unless manually collapsed), presenting an ordered selector (`#pos | model | wait | agent/task | snippet`), `Prev`/`Next` navigation, and a `Show full prompt` toggle. Selection pins by `request_id` so queue shifts never jump the viewer to another prompt.
- **Inline-confirmed Cancel (queued only)**: clicking **Cancel queued prompt** reveals an inline **Confirm cancel** / **Keep** bar (no browser `confirm()` dialog) that calls `POST /admin/queue/{request_id}/cancel`. The waiting client immediately receives HTTP `410 Gone` (`prompt_cancelled_by_user`, `X-LOCAILITY-Do-Not-Retry: true`, `do_not_resubmit: true`) so agents do not retry or escalate to cloud. Once a prompt starts executing, cancellation is refused with `409 Conflict` (`prompt_already_running`).
- **Crash-recovered Interrupted prompts**: if the gateway restarts after an abrupt crash while prompts were queued or running, those rows are marked `interrupted` (never auto-replayed) and appear in an **Interrupted (crash recovered)** list with **Copy prompt** and **Dismiss** (`POST /admin/queue/{request_id}/dismiss`) actions.
- **Privacy and gating**: `upcoming` and `interrupted` obey the exact same live-content rules as active feeds (`dashboard.live_content` + loopback/admin token), and prompts pass through `secret_guard` before persistence so raw secrets never touch `queue.db` or Valkey.

When an admin token is configured (gateway.admin_token_env, default LOCAILITY_ADMIN_TOKEN), the browser sends the saved token as its first message, a JSON object with a token field, within 5 seconds. A request that already carries a valid Authorization: Bearer header is accepted directly. The token is never put in the URL. The gateway binds to loopback by default, the same as the rest of the dashboard.

## History graphs

GET /admin/history?range=RANGE returns downsampled series for one range. Ranges: 1m, 5m, 15m, 30m, 1h, 24h, 7d, 30d. An unknown range returns 400. The same admin auth as the other /admin endpoints applies. Each series has at most 240 points.

| Graph | Source |
| --- | --- |
| Local vs cloud share | usage rows per bucket: local requests and cloud skips, requests and tokens |
| Effort | effort_events table: tasks, average rounds, clean first pass rate, average tokens and wall time. Filled by the gateway from the X-LOCAILITY-Task header and successful local generations |
| Model performance | usage rows per model: requests, tokens per second, time to first token when recorded |
| Queue and load | resource_samples: queue depth, RAM used, VRAM used, CPU, with the RAM ceiling (total minus the configured reserve) drawn as a dashed line |
| Savings | first-pass local tokens served instead of a cloud model, gross upper-bound cost equivalent, separate fix-loop retry churn, and recorded cloud spend and escalations |

### Transparent ROI accounting

To prevent local fix-loop retries from inflating estimated cloud savings:

- **First-pass vs retry churn**: each local generation row records `rounds` and `is_retry` (`0` for first-pass `rounds <= 1`, `1` for fix-loop retries `rounds > 1`). Only first-pass local tokens feed `est_cloud_saved_usd` / `est_gross_cloud_saved_usd` (labeled `est. gross saved (upper bound)` in the dashboard and `savings_basis: "gross_upper_bound_first_pass"` in JSON). Retry requests, retry tokens, `retry_ratio`, `retry_pct`, and `est_retry_churn_usd` are reported separately so loop overhead stays visible.
- **Cloud spend and escalations**: rows recorded via `POST /admin/usage/cloud` or `llm-ask cloud` populate `est_cloud_spend_usd` and `est_net_saved_usd` (`est_gross_cloud_saved_usd - est_cloud_spend_usd`). Any cloud row explicitly marked with `escalation: true` (`--escalation`), carrying a reason containing `escalat`, or sharing a `task_id` with an earlier local request is counted under `escalation_requests`, `escalation_tokens_in`, `escalation_tokens_out`, and `est_escalation_spend_usd`.
- **Inline utility rate and net-of-electricity ROI**: the Energy card includes an inline **Utility rate** control (`$/kWh`, currency code, optional `UPS tare W`, and **Save** calling `POST /admin/energy`) alongside fleet + per-node wall-draw summaries when remote workers report energy (`node_energy_samples`). When `energy.cost_per_kwh` is configured, `/admin/usage` and the Savings card also surface `est_electricity_cost_usd` and `est_net_after_power_usd`.
- **Reproducible real-task A/B evidence**: see [docs/benchmark-ab.md](benchmark-ab.md) for the 12-task coding, debugging, refactoring, and review benchmark comparing cloud-only execution against LocAIlity's local-first workflow.
- **Unified throughput benchmarks**: see [docs/bench-speed.md](bench-speed.md) for `locaility bench speed` (`raw`, `served`, `show`, scrubbed `export`), `GET /admin/bench/speed`, and the 2-column scrollable Speed benchmarks dashboard card (sticky table headers, horizontal and vertical overflow containment, and `"Sample data"` labeling for placeholders).

The gateway samples queue depth, RAM, VRAM and CPU every 10 seconds into resource_samples and keeps 31 days.

The range picker is a segmented button group. Switching redraws immediately from cached data and then refreshes. The small ranges menu chooses which ranges are shown; the choice and the selected range are saved in localStorage. Redraws are batched with requestAnimationFrame, and nothing runs while the tab is hidden. When a range has fewer than two data points, the chart says "not enough data yet".

The gateway records time to first token and task effort itself, so these graphs fill in from real traffic.

Time to first token: for a streaming request the gateway measures the milliseconds from when it started inference to the first server-sent chunk that carries actual content (role-only, empty and ping chunks are ignored), and stores it in usage.ttft_ms. A non-streaming request has no separate first-token moment, so its ttft_ms equals its latency. Failed requests, cloud skips and embeddings leave ttft_ms null. The model performance graph's first-token column shows "-" until usage.ttft_ms is filled.

Task effort: a client marks a task by sending an `X-LOCAILITY-Task` header (up to 128 characters, trimmed; an empty or missing value is ignored). Requests carrying the same header belong to one task, and each finished successful local generation increments that task's rounds. The gateway upserts an effort_events row per task: rounds is the number of requests in the task so far, tokens the task's total prompt plus completion tokens, wall_ms the single request's latency on the first round and the first-to-last request time afterwards, and clean_first_pass is set when rounds is 1. A request with no task header is its own one-round task. Failed requests and skips create no effort row. The effort graph stays "not enough data yet" until at least one successful local generation is recorded.

## Database migration

On start, the gateway runs forward-only schema migrations automatically for `locaility.db` (currently frozen at schema version `3`, covering `usage`, `cloud_usage`, `effort_events`, `resource_samples`, `energy_samples`, `node_energy_samples`, `monitor_samples`, `monitor_events`, `downloads`, `task_holds`, `task_queue`, `benchmarks`, and `speed_benchmarks`) and `queue.db` (schema version `1`, `queue_entries`), rejecting newer-than-supported schema versions fail-closed. Nothing is dropped or rewritten, and existing rows are kept; see [docs/migrations.md](migrations.md).

## Local distributed test

scripts/distributed-local-test.sh starts a coordinator gateway on 127.0.0.1:18981 and two locaility-node workers on 127.0.0.1:18982 (GPU) and 127.0.0.1:18984 (CPU only), loads one small chat GGUF on both, and checks that both slots serve requests through the coordinator. Set LOCAILITY_DIST_TEST_MODEL to the GGUF path. Without it the script exits 77 (skipped). It never downloads anything and does not touch the installed gateway on 18765. It is not run in CI.


## Security and networked defaults

By default, `locaility-gateway` binds to `127.0.0.1` (loopback) and does not
require an admin token, so single-machine local installs work with no extra
setup.

When you bind the gateway to a non-loopback address (for example `0.0.0.0`,
`::1` is loopback, while `::` or a LAN address is not), startup refuses unless an
admin token is configured in the environment variable named by
`gateway.admin_token_env` (default `LOCAILITY_ADMIN_TOKEN`), or you explicitly
pass `--allow-insecure-lan` / `gateway.allow_insecure_lan: true` (not recommended).

Generate a strong token (at least 16 characters; 32+ bytes recommended):

    openssl rand -base64 32

Rules to keep tokens safe:
- Store the token in an environment variable or systemd `EnvironmentFile` with
  `0600` permissions, never in `config.json` or git.
- Admin endpoints send `Cache-Control: no-store` and
  `Referrer-Policy: no-referrer`.
- Never pass tokens in URLs (`?token=...` is ignored). The dashboard sends the
  token in `Authorization: Bearer <token>` headers and as the first WebSocket
  message.
- Every request passes a strict Host allowlist (`gateway.allowed_hosts`,
  issue #53) and mutating requests and WebSocket upgrades pass CSRF and JSON
  Content-Type checks, so pages reached through DNS rebinding or a cross-site
  origin are rejected even on loopback binds.


## End-to-end Playwright testing

`tests/dashboard_playwright.mjs` (plus `tests/dashboard_playwright_upcoming.mjs`,
`tests/dashboard_playwright_multinode.mjs`, and
`tests/dashboard_playwright_placement.mjs`)
run headless Chromium against isolated temporary gateway instances (one open
with seeded SQLite monitor and energy rows, one admin-token protected) and
verify every interactive control on `/dashboard`:

- Complete clickable-element inventory (fails if a new button, link, select,
  summary, or input is added without coverage).
- All collapse/expand buttons across cards and groups, visual height shrink,
  and `localStorage` persistence across reloads.
- History range toggles, range visibility popover checkboxes, and the minimum-1
  visible range guard.
- Energy range toggles, Nodes `Discover` action, Usage Monitor forensics
  (`.mon-event` and `.mon-latest`), Live card controls (`.live-expand` and
  `.live-jump`), the Nodes card "Live feed" jump link (`.node-live-jump`
  re-expanding and scrolling to the Live card), card groups (create, inline
  rename, whole-header drag into groups and ungrouping onto the grid, the
  new-group drop placeholder, the
  interactive-child drag guard, Shift+Arrow keyboard group moves, plain-arrow
  reorder, delete), `Reset layout`, and admin token login/logout.
- Zero `console.error`, zero uncaught `pageerror`, zero HTTP 5xx, and zero
  horizontal overflow (page-wide and inside every card) at desktop, tablet, and
  narrow mobile viewports, including a dedicated multi-node card layout suite
  (`tests/dashboard_playwright_multinode.mjs`) covering stacked Nodes cards,
  Slots/Queue/Models node badges, Health degraded rollup, and host-scoped
  telemetry badges.

Run the end-to-end Playwright wrapper directly against the compiled gateway binary (requires Node.js, `sqlite3`, and Playwright):

    ./scripts/run-dashboard-playwright.sh

Or point `tests/dashboard_playwright.mjs` at already-running open and admin-token-protected gateway instances:

    node tests/dashboard_playwright.mjs --url http://127.0.0.1:18765/dashboard --auth-url http://127.0.0.1:18767/dashboard --token "$LOCAILITY_ADMIN_TOKEN"

When Playwright or Chromium is not installed (for example on bare CI runners),
the script skips cleanly (exit code `77`). You can point it at a specific module
or binary via `PLAYWRIGHT_MODULE` and `PLAYWRIGHT_CHROMIUM_EXECUTABLE`.
