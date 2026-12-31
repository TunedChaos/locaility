# Dashboard & Web Control Panel

`GET /dashboard` (also reachable via `GET /`, which responds with `307 Temporary Redirect` to `/dashboard`) and `GET /dashboard/{*path}` serve a self-contained SvelteKit 2 + Svelte 5 + Tailwind CSS v4 + DaisyUI v5 single-page application embedded directly inside the `locaility-gateway` Rust binary (zero external CDN, zero runtime Node.js requirement). During source builds, `gateway/build.rs` compiles `dashboard/` into static assets, verifies the zero-CDN invariant across all emitted HTML/JS/CSS bundles, and embeds `200.html` plus immutable hashed `_app/immutable/*` assets into `gateway/src/dashboard.rs`.

## Six-view architecture, responsive sticky navigation, theming, and collapse persistence

Primary navigation adapts across three viewport tiers so section switching remains pinned and reachable while scrolling at every screen size:

- **Wide (`>= 1024px`):** sticky top `AppHeader` plus sticky left sidebar `AppNav`.
- **Medium / split-screen (`640-1023px`):** sticky top `AppHeader` plus a flush sticky horizontal `AppNav` bar directly underneath.
- **Mobile (`< 640px`):** compact single-row sticky `AppHeader` (showing hamburger button, active view badge, connection status, quick-jump button, and token toggle) paired with a slide-over `MobileNavDrawer` containing all six routes with live badges, fleet telemetry chips, and the mobile theme selector.
- **In-page & cross-page navigation (`PageSectionsBar`, `QuickJumpModal`, `BackToTopButton`):** every multi-card page and Control Panel tab includes a compact section-jump strip (auto-expanding collapsed target cards on jump) with `Collapse all` / `Expand all`, contextual `"Configure"` links from telemetry cards straight into `/dashboard/control?tab=<domain>#<card-id>`, a scroll-triggered floating `Top` button that clears `UnsavedChangesBar`, and a zero-dependency `Ctrl+K` (`Cmd+K`) Quick Jump modal searching views, Control Panel domains, cards, and setting keywords.

The six primary routes organize operational telemetry and administration:

| Route | View | Primary responsibilities |
| --- | --- | --- |
| `/dashboard` | **Overview** | Bento KPI row (`Health` + `Usage ROI & Net Savings`), `Active Live Streams` summary, `Fleet & Power Snapshot`, `Usage Monitor & Forensics`, and `History Analytics` time-series charts. |
| `/dashboard/live` | **Live & Queue** | Per-slot streaming `Prompt` and `Output` panes, multi-node live filter bar, crash-durable `Upcoming` queued prompt inspector with inline-confirmed `410` cancel and crash-recovered `Interrupted` prompts, and `Queue, Load Balancer & Task Holds` controls. |
| `/dashboard/nodes` | **Nodes & Slots** | Stacked host and worker `NodeCard` topology with hardware fingerprint (`fp_*`) and top per-tier bandit posterior pills, `Discover` (`POST /admin/nodes/discover`), `+ Add / Provision Node` SSH/static wizard, worker drain/edit/token-rotate/update/remove controls, and `Configured Slots` manual load / cooperative unload table. |
| `/dashboard/models` | **Models & Profiles** | Local and remote worker model inventory, unused-model `Prune` dry-run and execution, Hugging Face workload `ModelFinderPanel` and external `Challengers`, `Empirical Bandit Scorecards & Posteriors` (`Beta(alpha, beta)`, escalations, `tok/s`, latency, `Wh`), `Parameter Profiles & Posture` override editor, and scrollable `Speed & Throughput Benchmarks`. |
| `/dashboard/energy` | **Energy & UPS** | GPU/CPU/wall wattage and kWh/cost rollups (`today`, `24h`, `7d`, `30d`), `USB HID UPS Telemetry & Protection` (`OL`/`OB`, battery charge, runtime, on-battery auto-unload), and `Utility Rate & UPS Calibration ($/kWh)` (`energy.cost_per_kwh`, `energy.currency`, `energy.ups.tare_w`, `energy.ups.nominal_watts`). |
| `/dashboard/control` | **Control Panel** | Six-domain configuration and host lifecycle workspace (`Preferences & Setup`, `Gateway, Routing & Reserves`, `Nodes, Discovery & SSH`, `Models, Runtime & Cleanup`, `Energy & UPS Protection`, `Rules, Webhooks, Services & Doctor`), sticky `UnsavedChangesBar`, and `DiffBackupDrawer`. |

- **DaisyUI v5 theming**: the top header theme selector switches immediately across eight curated themes (`locaility-dark` default, `locaility-light`, `night`, `dracula`, `nord`, `corporate`, `dark`, `light`), setting `data-theme` on `<html>` and persisting per browser in `localStorage` (`locaility.dashboard.theme`).
- **Collapsible cards**: every `CollapsibleCard` carries a `Collapse` / `Expand` toggle (`aria-expanded`, `aria-controls="body-<id>"`) whose state persists per browser in `localStorage` (`locaility.dashboard.collapsed`), preserving full row/column width (`w-full`) when collapsed while preventing vertical height stretching in multi-column CSS Grid rows. All stat tiles, dynamic paths, Hugging Face repo IDs, and tag badges enforce container word-wrap (`min-w-0`, `[overflow-wrap:anywhere]`) so unspaced strings never overflow their parent box.

## Web Control Panel, execution-phase locking, and safe config lifecycle

`/dashboard/control` exposes full secret-free configuration and lifecycle management backed by `/admin/control/{state,config,staged/{id}/cancel,backups/restore,nodes,models,system}`:

1. **Execution-phase mutability tiers (`FieldTierBadge`)**: every configuration path is classified by `gateway/src/control/locks.rs` into one of three tiers:
   - `hot_reload`: safe to apply immediately even while inference or task holds are running (for example `gateway.idle_timeout_s`, `router.*`, `preferences.*`, `setup.*`, `profile_posture`, `model_profiles.*`, `energy.enabled`, `energy.cost_per_kwh`, `energy.currency`, `energy.ups.tare_w`, `energy.ups.nominal_watts`, `gateway.load_balancing.*`, `webhooks`).
   - `execution_locked`: safe to hot-reload without restarting the process, but locked while active inference, model loading, queued prompts, or persistent task holds touch its scope (`Global`, `LocalHost`, `Slot(name)`, `Node(name)`, or `Model(name)`), such as `resources.*`, `energy.ups.enabled`, `default_model`, `runtime`, `nodes.<name>.*`, and `models.<name>.*`.
   - `restart_required`: requires `Global` idle to write cleanly and sets `restart_required: true` until the gateway process restarts (for example `gateway.host`, `gateway.port`, `gateway.admin_token_env`, `slots.*`, `queue_store.backend`).
2. **Real-time WebSocket locks and `409` race guard**: `/dashboard/ws` snapshots broadcast a live `control` slice (`locks`, `staged`, `recent`, `restart_required`). When a scope becomes busy (such as an in-flight request or `POST /admin/tasks/{id}/hold`), `LockBadge` pills appear automatically on affected fields and disable `#control-apply-now`. If activity starts mid-click before an immediate write completes, the server rejects the write fail-closed with HTTP `409 Conflict` (`code: "execution_in_progress"`, returning `blocking_locks`), keeping draft edits intact and offering one-click staging.
3. **Stage for Idle (`mode: "stage_when_idle"`)**: clicking **Stage for Idle** (`#control-stage-idle`) submits the validated mutation delta (`202 Accepted`, assigning `stg-<N>`). A background `ControlCoordinator` worker (`gateway/src/control/mod.rs`) subscribes to gateway lifecycle events and drains unlocked staged actions in FIFO order the moment their required scopes go idle, recording outcomes in `Recent Staged Activity` and broadcasting updates over `/dashboard/ws`. Pending items can be cancelled anytime via `POST /admin/control/staged/{id}/cancel`.
4. **Dry-run leaf diff and automatic backup rollback (`DiffBackupDrawer`)**: clicking **Preview Dry-Run / Backups** (`#control-open-diff`) calls `POST /admin/control/config` with `dry_run: true` (the fail-safe default when `dry_run` is omitted), displaying exact `before` vs `after` JSON values, mutability tiers, active `locked_by` reasons, and `reload_diff` summary before touching disk. Every live config write or backup restore creates a timestamped `config.json.locaility-bak-YYYYMMDD-HHMMSS` snapshot first; the **Config Backups** tab previews or restores any snapshot in one click (`POST /admin/control/backups/restore`).
5. **Zero-secret and host-privilege boundaries**: raw tokens, passwords, and API keys are scrubbed before `GET /admin/control/state` and rejected on write (only `^[A-Z_][A-Z0-9_]*$` environment variable names are accepted). Host-privileged operations (`/admin/control/system` including 5-platform lifecycle hooks and 7-platform MCP client configs, mutating worker lifecycle and endpoint actions on `/admin/control/nodes`, local/remote model downloads, supply-chain trust settings under `router.discovery.*`, and host-exec or worker-endpoint config paths such as `server_bin`, `python`, `models.*.run`, or `nodes.*.url`) require a valid admin bearer token when configured or a strict loopback client (`127.0.0.1` / `::1`) otherwise, returning `403 control_host_forbidden` to unauthenticated LAN peers even under `--allow-insecure-lan`.

## Health card

The Health card on `/dashboard` shows four stats in order: `slots`, `queued` (requests waiting for a slot, never counting dispatched ones), `running` (requests in flight across all slots), and `idle timeout` in seconds. A fifth stat appears only when at least one remote node is configured, so single-machine setups stay compact: once the node list arrives, it reports `<healthy>/<total>` with the label `nodes online (1 host + N worker(s))` and highlights the value in red whenever a worker is down. The same fields travel in the `/dashboard/ws` snapshot `health` object and in `GET /health` (gateway-spec section 3.2).

## Nodes & Slots view (`/dashboard/nodes`)

The Fleet Topology card renders the `host` and `nodes` keys of `/dashboard/ws` and `GET /admin/nodes` (gateway-spec section 3.3) as uniform stacked cards (`.node-list` / `.node-item`) so the local host and every remote worker share one zero-overflow layout across desktop, tablet, and mobile viewports:

- **Top row**: state pill (`ready` or `down`), node name, role badge (`host` or `worker`), installed LocAIlity version badge (`vX.Y.Z`, highlighted with `.warn` when a worker's version differs from the coordinator host), optional `disabled` pill when `enabled` is false, URL, optional wall-wattage and `UPS OL`/`OB` badges, a **Live feed** jump button (`data-live-node`), and per-worker lifecycle actions (`Drain` / `Stage Drain` / `Enable`, `Edit`, `Rotate Token`, `Update`, `Remove`).
- **Metrics row**: memory allowance in GiB, `in_flight`/`max_concurrency` active count, deduplicated slot names, live verified hardware capability summary (`hw: N GPU X GiB, M CPU, R GiB RAM, D GiB free`, with an `unverified` pill if the worker returned legacy fields only), and loaded models (or `idle`).
- **Metadata row**: non-secret badges (`admin auth` or `open (localhost)` and discovery mode on the host; discovery source `static` or `discovered`, transport `https`/`http`/`http-loopback`, `CA`, `signed` or `unsigned`, `pinned`, and tags on workers), plus the node's active `fp_*` hardware fingerprint pill (`[data-testid="node-hw-fp"]`) and top per-tier empirical bandit posterior badges (`large`/`medium`/`small` `[data-testid="node-tier-scorecard"]`). Routing weight/priority (`wN pM`) appear only when non-default (`weight != 1` or `priority != 0`), and failure counts plus `last_error` appear only when a worker has failures or is `down`. Token and signing-key values never appear in the payload or on the page.

The card header carries a **Discover** button (`POST /admin/nodes/discover`) and **+ Add / Provision Node** (`NodeWizardModal` supporting dry-run preview, static registration, or BatchMode SSH worker provisioning). Below Fleet Topology, **Configured Slots** (`#slots`) provides a manual `Load Model` / `Unload Idle Slots` toolbar plus per-slot cooperative `Unload` (and two-step `Force?` confirmation when a task hold is idle).

## Multi-node visibility across Slots, Queue, Models, and host telemetry

When remote workers are configured, node badges stay consistent across every view (`local` vs `.live-node-worker`, and `.live-node-muted` for unloaded eligible nodes):

- **Slots (`/dashboard/nodes`)**: shows each slot's `GPU` or `CPU` device pill alongside its slot name, a `node` column showing each slot's owning node badge, active `LockBadge` indicators, and inline EWMA `tok/s`, `wait <N>ms`, and error-count pills inside the state cell.
- **Queue (`/dashboard/live`)**: displays a load-balancing telemetry bar (`LB: adaptive|weighted`, affinity hit rate, spills, pool overflows, scale-out skips), configured virtual model pools (`pool-list`), active task holds with `<batch_id>:<subtask_id>` batch badges plus per-hold `Release`, `Release batch`, and `Release all holds` controls, and a `node` column on the models table. Live slot streams and `Upcoming` queued prompts likewise render `<batch_id>:<subtask_id>` batch pills and one-click `Cancel batch` actions when sibling subtasks are queued.
- **Model performance (`/dashboard`) and Models Inventory (`/dashboard/models`)**: display active or muted eligible node placement badges for each model, plus a node selector on `/dashboard/models` to inspect remote worker disk headroom and models (`GET /admin/nodes/{name}/models`).
- **Host-scoped telemetry**: Usage Monitor (`/dashboard`), Queue and load (`/dashboard`), and Energy (`/dashboard/energy`, when remote workers do not report fleet energy) display a compact `local` scope badge (`#monitor-scope`, `#load-scope`, `#energy-scope`), hidden automatically on single-machine setups.

## Live updates and `/dashboard/live`

The app opens a WebSocket to `/dashboard/ws`. The gateway sends a snapshot of `health`, `slots`, `queue`, `host`, `nodes`, `holds`, `task_queue`, `usage`, `resources`, `control`, and `live` on connect and whenever state changes (checked once per second), plus a heartbeat every 15 seconds. While requests are running it also pushes `{"type": "live"}` messages coalesced to at most one per 100 ms. If the socket drops, the store reconnects with exponential backoff (1 s doubling to 30 s) and polls REST endpoints every 2 seconds while disconnected (halting unauthenticated background churn automatically on HTTP `401`). Socket and polling pause while the browser tab is hidden and resume when visible.

In `/dashboard/live`, each active slot column (`.live-col`) renders monotonic streaming text deltas into `Prompt` (`.live-prompt`, with `.live-expand` toggling `Show full prompt` / `Show latest message`) and `Output` (`.live-output`) without rebuilding DOM nodes, preserving scroll position and surfacing a floating **Jump to latest** button (`.live-jump`) whenever scrolled more than 24 px above the bottom. Clicking **Live feed** (`.node-live-jump`) on any host or worker card in Overview or Nodes & Slots navigates directly to `/dashboard/live` filtered to that node.

### Upcoming queued prompts, cancel, and crash recovery

Below the active live streams on `/dashboard/live`, the **Upcoming** panel inspects the gateway's crash-durable `QueueStore` (`<state-dir>/queue.db` SQLite WAL with `0600` permissions by default, optional Valkey, or memory-only via `queue_store.persist_queued_prompts: false`):

- **Auto-collapse and selection stability**: collapses to `Upcoming (0 queued)` when empty, auto-opens when prompts arrive, and pins selection by `request_id` across queue shifts (`#live-upcoming-select`, `Prev`/`Next`, `#live-upcoming-expand`).
- **Inline-confirmed Cancel (queued only)**: clicking **Cancel queued prompt** (`#live-upcoming-cancel`) opens an inline **Confirm cancel** / **Keep** bar calling `POST /admin/queue/{request_id}/cancel`, waking the waiting client with non-retryable HTTP `410 Gone` (`prompt_cancelled_by_user`, `X-LOCAILITY-Do-Not-Retry: true`).
- **Crash-recovered Interrupted prompts**: prompts that were queued or in flight during an unexpected restart appear under **Interrupted (crash recovered)** with **Copy prompt** (`.live-int-copy`) and **Dismiss** (`.live-int-dismiss`, `POST /admin/queue/{request_id}/dismiss`).

## Energy, USB HID UPS, and `$/kWh` utility pricing (`/dashboard/energy`)

`/dashboard/energy` combines `EnergyOverview` (`#energy-ranges`: `today`, `24h`, `7d`, `30d`, persisted in `locaility.energy.range`), `UpsStatusCard` (`OL`/`OB` line state, battery percentage, load percentage, remaining runtime, wall wattage, and on-battery model auto-unload status), and `UtilityRateCard` (`[data-testid="utility-rate-form"]`).

Saving an electricity tariff (`$/kWh`, 3-letter ISO currency code, and optional UPS tare/nominal watts) persists immediately to `config.json` via `POST /admin/control/config`, unlocking both cumulative kWh cost rollups on `/dashboard/energy` and electricity-adjusted net ROI (`est. power cost` and `est. net after power`) in the Overview `Usage ROI & Net Savings` card.

## History graphs and transparent ROI accounting

`GET /admin/history?range=RANGE` returns downsampled series (at most 240 points per series) for `1m`, `5m`, `15m`, `30m`, `1h`, `24h`, `7d`, and `30d` (`400` on unknown range). The `#ranges` toolbar and `#rangepop` visibility menu persist in `localStorage` (`locaility_dash_range` and `locaility_dash_visible_ranges`) and enforce at least one visible range button at all times.

| Graph | Source |
| --- | --- |
| Local vs cloud share | `usage` rows per bucket: local requests and cloud skips |
| Savings | First-pass local tokens served instead of cloud, gross upper-bound cost equivalent, separate fix-loop retry churn, and recorded cloud spend/escalations |
| Queue and load | `resource_samples`: queue depth, RAM used, VRAM used, and dashed RAM ceiling (total minus configured reserve) |
| Effort | `effort_events`: tasks, average rounds, clean first-pass rate, average tokens, and average wall time from `X-LOCAILITY-Task` |
| Model performance | `usage` rows per model: node badges, requests, tokens per second, and time to first token (`ttft_ms`) |
| Bandit & failover routing | `usage.reason` time series and source breakdown (`bandit_primary`, `fallback_*`, `bandit_cloud_bypass`, and direct `pinned` local requests) |

To prevent local fix-loop retries from inflating estimated cloud savings:

- **First-pass vs retry churn**: only first-pass local tokens (`rounds <= 1`, `is_retry = 0`) feed `est_cloud_saved_usd` (`est. gross saved (upper bound)`). Retry requests, retry tokens, `retry_pct`, and `est_retry_churn_usd` are reported separately so loop overhead stays visible.
- **Cloud spend, escalations, and power cost**: rows recorded via `POST /admin/usage/cloud` or `llm-ask cloud` populate `est_cloud_spend_usd` and `est_net_saved_usd`. When `energy.cost_per_kwh` is configured (via `/dashboard/energy`, `POST /admin/control/config`, `POST /admin/energy`, or `locaility energy set`), `GET /admin/usage` also deducts `est_electricity_cost_usd` (combining local and remote worker `node_energy_samples`) to report `est_net_after_power_usd`, while `GET /admin/energy/sample` powers `1 Hz` auto-tared benchmark wall-power windows.
- **Benchmarks & Efficiency Challengers**: see [docs/benchmark-ab.md](benchmark-ab.md) for the reproducible A/B task harness, `ChallengerLadderCard` on `/dashboard/models` (`POST /admin/router/decide`, `GET /admin/find/challengers`, and `POST /admin/bench/challenge`) for live prompt routing simulation, Pareto/tier-gap challenger discovery, and manual ascending quick-bench calibration, and [docs/bench-speed.md](bench-speed.md) for `locaility bench speed`, `GET /admin/bench/speed`, and the global `Sample data` banner (`#sample-data-banner`) shown whenever synthetic placeholder speed rows are rendered.

## Database migration and security defaults

On start, the gateway runs forward-only schema migrations automatically for `locaility.db` (frozen at schema version `3`, covering `usage`, `cloud_usage`, `effort_events`, `resource_samples`, `energy_samples`, `node_energy_samples`, `monitor_samples`, `monitor_events`, `downloads`, `task_holds`, `task_queue`, `benchmarks`, `speed_benchmarks`, and `model_scorecards`) and `queue.db` (schema version `1`), rejecting newer-than-supported schema versions fail-closed; see [docs/migrations.md](migrations.md).

By default, `locaility-gateway` binds to `127.0.0.1` (loopback) and requires no admin token on localhost. Non-loopback binds refuse to start unless `gateway.admin_token_env` (default `LOCAILITY_ADMIN_TOKEN`) is set in the environment (minimum 16 characters; `openssl rand -base64 32` recommended) or `--allow-insecure-lan` is explicitly passed. Tokens are sent via `Authorization: Bearer <token>` on REST calls and as the first JSON message on `/dashboard/ws` (never in URLs), and all requests pass `gateway.allowed_hosts` plus CSRF and JSON `Content-Type` checks.

## End-to-end Playwright and unit testing

Pure frontend helpers and state reducers are unit-tested with Node's built-in test runner (`node --test dashboard/tests/*.test.mjs`) and typechecked via `npm --prefix dashboard run check` (`svelte-check`).

`tests/dashboard_playwright.mjs` (importing `tests/dashboard_playwright_control.mjs`, `tests/dashboard_playwright_multinode.mjs`, `tests/dashboard_playwright_upcoming.mjs`, `tests/dashboard_playwright_placement.mjs`, `tests/dashboard_playwright_speed.mjs`, `tests/dashboard_playwright_scorecards.mjs`, and `tests/dashboard_playwright_navigation.mjs`) runs headless Chromium against isolated open and admin-token-protected `locaility-gateway` instances via `./scripts/run-dashboard-playwright.sh`:

- Multi-view navigation across all 6 SvelteKit routes, clickable-element inventory on Overview, DaisyUI theme switching (`locaility.dashboard.theme`), and collapsible card persistence (`locaility.dashboard.collapsed`).
- History range toggles and `#rangepop` min-1 visible-range guard, Usage Monitor forensics (`button.mon-event` and `button.mon-latest`), Nodes `Discover`, Live streaming expand/scroll-jump and `.node-live-jump` cross-route node filtering, Upcoming queued prompt `410` cancel and Interrupted Copy/Dismiss, multi-node badges (`wall W` + `UPS OL/OB`), fleet energy rollups (`fleet (N)`), GPU/CPU placement pills, Speed benchmarks scrollable container and `Sample data` banner, and admin bearer token login/reload/clear flow.
- Energy & Control Panel E2E (`tests/dashboard_playwright_control.mjs` and `tests/dashboard_playwright_scorecards.mjs`): `/dashboard/energy` range persistence, UPS card rendering (including unbroken `/org/freedesktop/UPower/devices/ups_hiddev4` tile containment), and `$/kWh` Utility Rate save + reload persistence; `/dashboard/control` dry-run JSON diff preview (`#control-open-diff`), immediate hot-reload apply (`#control-apply-now` updating live `/health`), full-width preservation when collapsing cards, `RouterControlCard` (`router.*` and `router.discovery.*`), empirical bandit `ScorecardsTable`, and `HooksMcpControlCard` (5 lifecycle hook platforms + 7 MCP client platforms), live `/dashboard/ws` execution lock propagation on `POST /admin/tasks/{id}/hold`, server `409 execution_in_progress` conflict guard, `#control-stage-idle` (`202 Accepted`) and automatic drain/apply on hold release, 1-click `config.json.locaility-bak-*` rollback, and zero `console.error`, zero `pageerror`, zero HTTP `5xx`, and zero horizontal overflow across all 6 views at desktop (`1440x900`), tablet (`900x800`), and mobile (`390x844`).

Run the end-to-end Playwright wrapper directly against the compiled gateway binary (requires Node.js, `sqlite3`, and Playwright):

    ./scripts/run-dashboard-playwright.sh
