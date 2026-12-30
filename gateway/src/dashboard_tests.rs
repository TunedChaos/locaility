// gateway/src/dashboard_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use http_body_util::BodyExt;

#[tokio::test]
async fn dashboard_serves_html() {
    let resp = handle().await;
    assert_eq!(resp.status(), StatusCode::OK);
    let ctype = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(ctype, "text/html; charset=utf-8");

    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);
    assert!(html.contains("<!doctype html>"));
    assert!(html.contains("/admin/slots"));
    assert!(html.contains("/admin/queue"));
    assert!(html.contains("/admin/usage"));
    assert!(html.contains("setInterval(refresh, 2000)"));
    assert!(html.contains("/dashboard/ws"));
    assert!(html.contains("visibilitychange"));
    assert!(html.contains("/admin/history?range="));
    assert!(html.contains("/admin/monitor"));
    assert!(html.contains("not enough data yet"));
    assert!(html.contains("requestAnimationFrame"));
    for r in ["1m", "5m", "15m", "30m", "1h", "24h", "7d", "30d"] {
        assert!(html.contains(&format!("\"{r}\"")));
    }
    // No external CDN references.
    assert!(!html.contains("cdn."));
    assert!(!html.contains("https://"));
}

#[tokio::test]
async fn dashboard_health_card_renders_running_and_conditional_nodes() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);

    // The Health card renders slots, queued, running and idle timeout in
    // that order, then the node count only when nodes are configured.
    let start = html
        .find("function renderHealth(h)")
        .expect("renderHealth present");
    let end = html[start..].find("\n}").expect("renderHealth end");
    let body = &html[start..start + end];
    let slots = body
        .find("stat(num(h.slots, 0), \"slots\")")
        .expect("slots stat");
    let queued = body
        .find("stat(num(h.queued, 0), \"queued\")")
        .expect("queued stat");
    let running = body
        .find("stat(num(h.running, 0), \"running\")")
        .expect("running stat");
    let idle = body
        .find("stat(num(h.idle_timeout_s, 0) + \"s\", \"idle timeout\")")
        .expect("idle timeout stat");
    assert!(slots < queued, "slots stat comes before queued stat");
    assert!(queued < running, "queued stat comes before running stat");
    assert!(
        running < idle,
        "running stat comes before idle timeout stat"
    );

    // Conditional nodes: only rendered when remote nodes exist; shows
    // healthy/total rollup once the node list arrives, falling back to
    // raw count beforehand.
    assert!(body.contains("num(h.nodes, 0) > 0"));
    assert!(body.contains("stat(num(h.nodes, 0), \"nodes\")"));
    assert!(body.contains("nodes online (1 host + "));
    assert!(body.contains("lastHealth = h;"));
    assert!(body.contains("updateHostScopeBadges();"));
}

#[tokio::test]
async fn dashboard_has_live_section_and_fallback() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);

    // The Live section sits near the top with Health and Savings.
    assert!(html.contains("id=\"live-section\""));
    assert!(html.contains("data-section-id=\"live\""));
    assert!(html.contains("id=\"live-grid\""));
    let live_pos = html.find("id=\"live-section\"").unwrap();
    let health_pos = html.find("data-section-id=\"health\"").unwrap();
    let slots_pos = html.find("data-section-id=\"slots\"").unwrap();
    assert!(health_pos < live_pos);
    assert!(live_pos < slots_pos);

    // Rendering hooks: WS snapshot/live payloads plus the polling
    // fallback to GET /admin/live.
    assert!(html.contains("renderLive"));
    assert!(html.contains("/admin/live"));
    assert!(html.contains("renderLive(m.live)"));
    assert!(html.contains("m.type === \"live\""));

    // Column content: header stats, prompt preview with expand control,
    // and an output panel that auto-scrolls unless the user scrolled up.
    assert!(html.contains("prompt_preview"));
    assert!(html.contains("tok_per_s"));
    assert!(html.contains("elapsed_ms"));
    assert!(html.contains("live-expand"));
    assert!(html.contains("live-output"));
    assert!(html.contains("pane.scrollTop = pane.scrollHeight"));
    assert!(html.contains("Jump to latest"));
    assert!(html.contains("processing prompt..."));
    assert!(html.contains("no task"));
    assert!(html.contains("setHTMLIfChanged"));
    assert!(html.contains("Reset layout"));
    assert!(html.contains("drag-handle"));

    // Responsive wrapping grid and the calm placeholder states.
    assert!(html.contains("repeat(auto-fill, minmax(min(100%, 480px), 1fr))"));
    assert!(html.contains("No models actively serving."));
    assert!(html.contains("Live content disabled or restricted."));
}

#[tokio::test]
async fn dashboard_live_feeds_are_node_aware() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);

    // Filter bar above the grid, populated from known nodes plus live
    // slots and hidden on single-host setups.
    assert!(html.contains("id=\"live-node-bar\""));
    let bar_pos = html.find("id=\"live-node-bar\"").unwrap();
    let grid_pos = html.find("id=\"live-grid\"").unwrap();
    assert!(bar_pos < grid_pos);
    assert!(html.contains("liveKnownNodes"));
    assert!(html.contains("renderNodeBar"));
    assert!(html.contains("data-live-filter"));
    assert!(html.contains("aria-pressed"));
    assert!(html.contains("nodes.length <= 1"));

    // Node badges on every live column: subtle for the local host, a
    // distinct worker style for remote nodes.
    assert!(html.contains("pill live-node"));
    assert!(html.contains("live-node-worker"));
    assert!(html.contains("function nodeBadge"));
    assert!(html.contains("e.node.classList.toggle(\"live-node-worker\""));

    // Per-node sections with a badge, label, and feed count when viewing
    // "All" with feeds on more than one node.
    assert!(html.contains("live-node-section"));
    assert!(html.contains("live-node-heading"));
    assert!(html.contains("live-node-grid"));
    assert!(html.contains("function nodeFeedLabel"));
    assert!(html.contains("Local host"));
    assert!(html.contains("Worker node"));

    // A filtered node with no feeds keeps the filter bar and shows the
    // idle note.
    assert!(html.contains("No active feeds on "));

    // Columns are reparented, never rebuilt, so streaming output and
    // scroll position survive refreshes.
    assert!(html.contains("entry.col.parentElement !== c.gridEl"));

    // "Live feed" jump links on the host strip and worker rows select the
    // node, expand the Live card when collapsed, and scroll it into view.
    assert!(html.contains("node-live-jump"));
    assert!(html.contains("data-live-node"));
    assert!(html.contains("function selectLiveNode"));
    assert!(html.contains("sec.scrollIntoView({ behavior: \"smooth\", block: \"start\" })"));
}

#[tokio::test]
async fn dashboard_sections_are_collapsible_with_persisted_state() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);

    // Every card/section carries a data-section-id and a collapse toggle
    // in its header with aria-expanded.
    assert!(html.contains("data-section-id=\"health\""));
    assert!(html.contains("data-section-id=\"savings\""));
    assert!(html.contains("data-section-id=\"usage\""));
    assert!(html.contains("data-section-id=\"live\""));
    assert!(html.contains("data-section-id=\"slots\""));
    assert!(html.contains("data-section-id=\"queue\""));
    assert!(html.contains("data-section-id=\"models\""));
    assert!(html.contains("data-section-id=\"monitor\""));
    assert!(html.contains("data-section-id=\"energy\""));
    assert!(html.contains("data-section-id=\"history\""));
    assert!(html.contains("data-section-id=\"share\""));
    assert!(html.contains("data-section-id=\"effort\""));
    assert!(html.contains("data-section-id=\"load\""));
    assert!(html.contains("class=\"collapse\""));
    assert!(html.contains("aria-expanded"));
    assert!(html.contains("initCollapse"));
    assert!(html.contains(":scope > .card-body"));

    // Collapsed state persists per browser in localStorage.
    assert!(html.contains("locaility.dashboard.collapsed"));
    assert!(html.contains("localStorage.setItem(COLLAPSE_KEY"));

    // Defaults: Health, Savings, and Live start open; secondary sections
    // and the detailed history charts start collapsed.
    assert!(html.contains("data-section-id=\"health\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"savings\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"live\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"usage\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"slots\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"queue\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"models\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"monitor\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"energy\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"history\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"share\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"effort\" data-default=\"open\""));
    assert!(html.contains("data-section-id=\"load\" data-default=\"open\""));
}

#[tokio::test]
async fn dashboard_has_energy_card() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);

    // Card markup with the range selector and the two render targets.
    assert!(html.contains("<h2>Energy</h2>"));
    assert!(html.contains("data-section-id=\"energy\""));
    assert!(html.contains("id=\"body-energy\""));
    assert!(html.contains("id=\"energy-ranges\""));
    assert!(html.contains("id=\"energy-stats\""));
    assert!(html.contains("id=\"energy-hint\""));

    // Polling: ~10 s, gated on visibility, and refreshed on tab reveal.
    assert!(html.contains("/admin/energy?range="));
    assert!(html.contains("function energyTick"));
    assert!(html.contains("lastEnergyFetch < 10000"));
    assert!(html.contains("setInterval(() => energyTick(false), 10000)"));
    assert!(html.contains("energyTick(true)"));

    // Range buttons and the stat labels the card renders.
    assert!(html.contains("const ENERGY_RANGES = [\"today\", \"24h\", \"7d\", \"30d\"]"));
    assert!(html.contains("\"gpu now\""));
    assert!(html.contains("\"cpu now\""));
    assert!(html.contains("\"total now\""));
    assert!(html.contains("\"generation now\""));
    assert!(html.contains("\"net now\""));
    assert!(html.contains("kWh "));
    assert!(html.contains("\"cost \""));
    assert!(html.contains("app guard: defer heavy jobs"));

    // Energy sits in the default card order between monitor and history.
    assert!(html.contains("\"monitor\", \"energy\", \"history\""));
}

#[tokio::test]
async fn dashboard_monitor_layout_has_no_double_percent_and_has_headers() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);

    assert!(html.contains("mon-summary"));
    assert!(html.contains("mon-scroll"));
    assert!(html.contains(
        "<th>time</th><th class=\"num\">cpu</th><th class=\"num\">ram GiB</th><th class=\"num\">vram GiB</th><th class=\"num\">gpu</th>"
    ));
    assert!(!html.contains("fmtMon(peak.max_cpu_pct, \"%\", 0) + \"%\""));
}

#[tokio::test]
async fn dashboard_nodes_card_shows_topology_and_discover() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);

    // The markers required by issue #33.
    assert!(html.contains("nodes-discover"));
    assert!(html.contains("/admin/nodes/discover"));
    assert!(html.contains("renderNodes"));
    assert!(html.contains("identity_pinned"));
    assert!(html.contains("ca_verified"));

    // Issues #33/#51: renderNodes takes the host summary plus the worker
    // list and renders uniform stacked cards; a single-machine install
    // stays compact with no worker cards.
    assert!(html.contains("function renderNodes(host, list)"));
    assert!(html.contains("function nodeHostCard(host)"));
    assert!(html.contains("function nodeWorkerCard(n, hostVersion)"));
    assert!(html.contains("function nodeVersionPill(ver, hostVer)"));
    assert!(html.contains("node-ver"));
    assert!(html.contains("no remote nodes configured"));
    assert!(html.contains("node-list"));
    assert!(html.contains("node-item node-host"));
    assert!(html.contains("node-item node-worker"));
    assert!(html.contains("node-badges"));

    // Host card badges: admin auth vs open localhost, plus discovery mode.
    assert!(html.contains("admin auth"));
    assert!(html.contains("open (localhost)"));
    assert!(html.contains("discovery: "));

    // Worker card non-secret security and role badges.
    assert!(html.contains("pill sec\">CA</span>"));
    assert!(html.contains("pill sec\">signed</span>"));
    assert!(html.contains("unsigned"));
    assert!(html.contains("pill sec\">pinned</span>"));
    assert!(html.contains("pill worker\">worker</span>"));
    assert!(html.contains("pill empty\">disabled</span>"));

    // Discover button wiring: compact header action, status span, auth'd
    // POST, and a refresh after the pass.
    assert!(html.contains("id=\"nodes-discover\""));
    assert!(html.contains("id=\"nodes-discover-msg\""));
    assert!(html.contains("class=\"head-action\""));
    assert!(html.contains("function initDiscover()"));
    assert!(html.contains("method: \"POST\""));
    assert!(html.contains("headers: authHeaders()"));
    assert!(html.contains("initDiscover();"));

    // The card containers keep overflow-x: auto as a safety net.
    assert!(html.contains("#slots, #queue, #nodes, #ch-models"));
}

#[tokio::test]
async fn dashboard_multinode_cards_cohesive_layout() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);

    // Shared multi-node state across Slots, Queue, Nodes, Health, Models.
    assert!(html.contains("let lastHealth = null;"));
    assert!(html.contains("let lastNodesList = null;"));
    assert!(html.contains("let lastQueueModels = {};"));
    assert!(html.contains("const slotNodeMap = new Map();"));
    assert!(html.contains("function hasRemoteNodes()"));

    // Slots card: node column and slot -> node lookup map.
    assert!(html.contains("slotNodeMap.set(r.name, r.node || \"local\")"));
    assert!(html.contains("<th>slot</th><th>node</th><th>model</th>"));
    assert!(html.contains("nodeBadge(r.node || \"local\", false)"));

    // Queue card: node column for active/eligible nodes and hold badges.
    assert!(html.contains("lastQueueModels = models;"));
    assert!(html.contains("function formatModelNodes(modelName)"));
    assert!(html.contains("m.eligible_nodes"));
    assert!(html.contains("nodeBadge(n, false)"));
    assert!(html.contains("nodeBadge(n, true)"));
    assert!(html.contains("slotNodeMap.get(h.slot)"));
    assert!(html.contains("renderModelsCard(lastHistoryModels)"));

    // Host-scoped telemetry badges and local load legend suffix.
    assert!(html.contains("id=\"monitor-scope\""));
    assert!(html.contains("id=\"energy-scope\""));
    assert!(html.contains("id=\"load-scope\""));
    assert!(html.contains("function updateHostScopeBadges()"));
    assert!(html.contains("function loadLegendItems()"));
    assert!(html.contains("hasRemoteNodes() ? \" (local)\" : \"\""));
    assert!(html.contains("legend(\"lg-load\", loadLegendItems())"));

    // Nodes card: uniform 3-row cards and conditional routing/errors.
    assert!(html.contains("node-top"));
    assert!(html.contains("node-metrics"));
    assert!(html.contains("node-meta"));
    assert!(html.contains("function nodeSlotsLine(slots)"));
    assert!(html.contains("node-down"));
    assert!(html.contains("w !== 1 || p !== 0"));
    assert!(html.contains("consecutive_failures"));
    assert!(html.contains("data-live-node=\"local\""));

    // Models card: extracted renderer with node column.
    assert!(html.contains("function renderModelsCard(models)"));
    assert!(html.contains("<th>model</th><th>node</th><th class=\"num\">requests</th>"));

    // Refresh and WS snapshot ordering: Slots and Nodes run before Health
    // and Queue, and applySnapshot merges top-level holds/task_queue.
    let r_start = html
        .find("async function refresh()")
        .expect("refresh present");
    let r_end = html[r_start..].find("\n}").expect("refresh end");
    let r_body = &html[r_start..r_start + r_end];
    assert!(r_body.find("renderSlots(").unwrap() < r_body.find("renderHealth(").unwrap());
    assert!(r_body.find("renderNodes(").unwrap() < r_body.find("renderQueue(").unwrap());

    let s_start = html
        .find("function applySnapshot(m)")
        .expect("applySnapshot present");
    let s_end = html[s_start..].find("\n}").expect("applySnapshot end");
    let s_body = &html[s_start..s_start + s_end];
    assert!(s_body.contains("m.holds"));
    assert!(s_body.contains("m.task_queue"));
    assert!(s_body.find("renderSlots(").unwrap() < s_body.find("renderHealth(").unwrap());
    assert!(s_body.find("renderNodes(").unwrap() < s_body.find("renderQueue(").unwrap());

    // Live view markers remain intact for dashboard JS tests.
    assert!(html.contains("// ---- Live view"));
    assert!(html.contains("function nodeSort(a, b)"));
    assert!(html.contains("function nodeBadge(node, muted)"));
    assert!(html.contains("function nodeFeedLabel(node)"));
}

#[tokio::test]
async fn dashboard_monitor_collapse_fix_and_generic_card_groups() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);

    // Issue #42: Usage Monitor and Energy bodies use .card-body.stack
    // rather than ID-specificity display rules so collapsing hides them.
    assert!(!html.contains("#body-monitor, #body-energy { display: flex;"));
    assert!(html.contains(".card-body.stack { display: flex;"));
    assert!(html.contains("class=\"card-body stack\" id=\"body-monitor\""));
    assert!(html.contains("class=\"card-body stack\" id=\"body-energy\""));
    assert!(html.contains(
        "[data-section-id].collapsed > .card-body, .card-body[hidden] { display: none !important; }"
    ));

    // Issue #42: generic collapsible card group controls and persistence.
    assert!(html.contains("locaility.dashboard.groups"));
    assert!(html.contains("id=\"add-group\""));
    assert!(html.contains("id=\"new-group-name\""));
    assert!(html.contains("class=\"card-group"));
    assert!(html.contains("group-rename"));
    assert!(html.contains("group-delete"));
    assert!(html.contains("data-drop-group"));
    assert!(html.contains(":scope > .card-head .collapse, :scope > .gbar .collapse"));

    // Issue #49: the per-card group dropdown is gone entirely.
    assert!(!html.contains("card-group-select"));
    // Issue #49: empty groups render a dashed "Drop cards here" zone and
    // the grid ends with a new-group drop placeholder.
    assert!(html.contains("id=\"new-group-drop\""));
    assert!(html.contains("Drop a card here to create a new group"));
    assert!(html.contains("Drop cards here"));
    assert!(html.contains("border: 1px dashed #30363d"));
    // Issue #49: full headers are the drag surface with an interactive
    // child guard; keyboard moves cover groups via Shift+arrows.
    assert!(html.contains("function bindHeaderDrag(header, node, id)"));
    assert!(html.contains("DRAG_BLOCK_SELECTOR"));
    assert!(html.contains("function moveCardGroup(card, dir)"));
    assert!(html.contains("cursor: grab;"));
    assert!(html.contains("cursor: grabbing;"));
}

#[tokio::test]
async fn dashboard_roi_separates_retry_churn_and_labels_upper_bound() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);

    // Issue #56: dollar-equivalent figures are explicitly labeled as gross
    // upper-bound estimates alongside retry ratio, retry churn, cloud spend,
    // and escalations.
    assert!(html.contains("est. gross saved (upper bound)"));
    assert!(html.contains("est. net saved (upper bound)"));
    assert!(html.contains("est. cloud spend"));
    assert!(html.contains("retry ratio"));
    assert!(html.contains("retry churn"));
    assert!(html.contains("cloud escalations"));
    assert!(html.contains("est. gross avoided (upper bound)"));
    assert!(html.contains("first-pass tokens local"));
}

#[tokio::test]
async fn dashboard_includes_speed_card_and_sample_banner() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);
    assert!(html.contains("class=\"card dash-span-2\" data-section-id=\"speed\""));
    assert!(html.contains("id=\"speed-bench\""));
    assert!(html.contains("id=\"sample-data-banner\""));
    assert!(html.contains("/admin/bench/speed"));
    assert!(html.contains("Sample data"));
}

#[tokio::test]
async fn dashboard_includes_model_profiles_card() {
    let resp = handle().await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);
    assert!(html.contains("data-section-id=\"profiles\""));
    assert!(html.contains("id=\"profiles-view\""));
    assert!(html.contains("id=\"profiles-posture\""));
    assert!(html.contains("/admin/profiles"));
    assert!(html.contains("renderProfiles"));
    assert!(html.contains("Model profiles"));
    assert!(html.contains("formatModelCell"));
    assert!(html.contains("live-model-detail"));
}

#[tokio::test]
async fn root_redirects_temporarily_to_dashboard() {
    use axum::response::IntoResponse;
    let resp = redirect_root().await.into_response();
    assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT);
    let loc = resp
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(loc, "/dashboard");
}
