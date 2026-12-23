// gateway/src/dashboard.rs
//! GET /dashboard: a self-contained live view (zero CDN) of gateway health,
//! slots, queue, usage ROI, and the live prompt/output grid (issue #17).
//! The page prefers live updates over /dashboard/ws (snapshot plus per-slot
//! {"type": "live"} pushes) and falls back to polling /health, /admin/slots,
//! /admin/queue, /admin/usage, and /admin/live every 2 seconds. An optional
//! admin token (stored in localStorage) is attached so the admin endpoints
//! work when gateway.admin_token_env is configured. Every card and section
//! has a collapse toggle whose state persists per browser in localStorage.

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::Response;

/// The full HTML document. Kept as a constant so tests can assert on markers
/// and the handler stays a thin wrapper.
const PAGE: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>locaility gateway</title>
<link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Ccircle cx='8' cy='8' r='6' fill='%233fb950'/%3E%3C/svg%3E">
<style>
  :root { color-scheme: dark; }
  * { box-sizing: border-box; }
  body {
    margin: 0; padding: 24px;
    font: 14px/1.5 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    background: #0d1117; color: #e6edf3;
  }
  header { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; margin-bottom: 20px; }
  h1 { font-size: 18px; margin: 0; font-weight: 600; }
  .dot { width: 10px; height: 10px; border-radius: 50%; background: #6e7681; flex: 0 0 auto; }
  .dot.up { background: #3fb950; }
  .dot.down { background: #f85149; }
  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(320px, 1fr)); gap: 16px; }
  /* Top row: Health, Savings, Usage ROI in three equal columns; stacked on narrow screens. */
  .grid.top { grid-template-columns: repeat(3, minmax(0, 1fr)); }
  @media (max-width: 900px) { .grid.top { grid-template-columns: minmax(0, 1fr); } }
  .grid.top .chart .empty { padding: 12px 0; }
  /* Second row: Slots, Queue, Model performance; Model performance gets the most width. */
  .grid.second { grid-template-columns: minmax(0, 1.1fr) minmax(0, 1.3fr) minmax(0, 1.6fr); }
  @media (max-width: 1200px) { .grid.second { grid-template-columns: minmax(0, 1fr); } }
  .grid.second .chart .empty { padding: 12px 0; }
  /* Narrower Slots and Queue cards: tighter cell padding and slightly smaller table text so no column is cut off. */
  .grid.second th, .grid.second td { padding: 6px 5px; font-size: 12px; }
  .grid.second .pill { padding: 1px 6px; }
  .card { background: #161b22; border: 1px solid #30363d; border-radius: 8px; padding: 16px; min-width: 0; }
  .card h2 { font-size: 13px; text-transform: uppercase; letter-spacing: .05em; color: #8b949e; margin: 0 0 12px; }
  /* Collapsible sections (issue #17): every card/section has a header with a
     toggle button; a .collapsed element hides its .card-body. */
  /* Issue #49: the whole card header is the drag surface, not just the grip. */
  .card-head {
    display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin-bottom: 12px;
    cursor: grab;
  }
  .card-head:active { cursor: grabbing; }
  .card-head button:not(.drag-handle), .group-head button:not(.drag-handle) { cursor: pointer; }
  .group-head input { cursor: text; }
  .card-head h2 { margin: 0; }
  [data-section-id].collapsed > .card-head, [data-section-id].collapsed > .gbar { margin-bottom: 0; }
  /* Issue #42: collapsed or hidden bodies stay hidden no matter what display
     rule a layout class (like .card-body.stack) would otherwise apply. */
  [data-section-id].collapsed > .card-body, .card-body[hidden] { display: none !important; }
  .collapse {
    margin-left: auto; display: inline-flex; align-items: center; gap: 6px;
    background: transparent; border: 1px solid transparent; color: #8b949e;
    padding: 2px 8px; font-size: 12px; white-space: nowrap;
  }
  .collapse:hover { background: #21262d; border-color: #30363d; }
  .collapse .chevron { display: inline-block; transition: transform .12s ease; }
  [data-section-id].collapsed > .card-head .collapse .chevron,
  [data-section-id].collapsed > .gbar .collapse .chevron { transform: rotate(-90deg); }
  /* Live view (issue #17): one column per running slot, wrapping into new
     prompt+output rows once the columns no longer fit at a readable width. */
  .live-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 480px), 1fr));
    gap: 16px;
  }
  .live-note { padding: 24px 0; text-align: center; }
  .live-col {
    background: #0d1117; border: 1px solid #30363d; border-radius: 6px;
    padding: 12px; display: flex; flex-direction: column; gap: 8px; min-width: 0;
  }
  .live-head { display: flex; align-items: baseline; gap: 8px; flex-wrap: wrap; font-size: 12px; }
  .live-model { font-size: 13px; font-weight: 600; color: #e6edf3; }
  .live-slot { color: #58a6ff; }
  .live-meta { color: #8b949e; }
  .live-prompt { background: #161b22; border: 1px solid #21262d; border-radius: 4px; padding: 8px; }
  .live-prompt-preview { white-space: pre-wrap; word-break: break-word; max-height: 96px; overflow: hidden; }
  .live-prompt-full { white-space: pre-wrap; word-break: break-word; margin-top: 8px; border-top: 1px solid #21262d; padding-top: 8px; max-height: 240px; overflow-y: auto; }
  .live-expand { margin-top: 6px; padding: 2px 8px; font-size: 12px; }
  /* Output panel sits directly under the prompt; fixed height so long
     streams scroll inside the column instead of stretching the grid. */
  .live-output {
    background: #010409; border: 1px solid #21262d; border-radius: 4px;
    padding: 8px; height: 200px; overflow-y: auto;
  }
  .live-output pre { margin: 0; font: inherit; white-space: pre-wrap; word-break: break-word; }
  /* Issue #50/#51: node-aware live feeds and multi-node dashboard cards. Node
     badges share one visual language across Live, Nodes, Slots, Queue, and
     Models: host is blue, worker is purple, muted gray is eligible-but-idle. */
  .live-node-bar { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; margin-bottom: 12px; }
  .live-node-bar[hidden] { display: none; }
  .live-node-bar .seg button { display: inline-flex; align-items: baseline; gap: 6px; }
  .live-node-count { font-size: 11px; color: #8b949e; }
  .live-node-bar .seg button[aria-pressed="true"] .live-node-count { color: #e6edf3; }
  .pill.live-node { color: #58a6ff; border-color: #388bfd66; }
  .pill.live-node-worker { color: #a371f7; border-color: #8957e566; }
  .pill.live-node-muted { color: #8b949e; border-color: #30363d; opacity: .82; }
  .host-scope { font-size: 11px; padding: 1px 6px; }
  .host-scope[hidden] { display: none; }
  .live-node-section { margin-top: 16px; }
  .live-node-heading {
    display: flex; align-items: center; gap: 8px; flex-wrap: wrap;
    font-size: 12px; color: #8b949e; margin-bottom: 8px;
  }
  .live-node-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 480px), 1fr));
    gap: 16px;
  }
  table { width: 100%; border-collapse: collapse; font-size: 13px; }
  #slots, #queue, #nodes, #ch-models, #monitor-procs, #monitor-events { overflow-x: auto; }
  /* Issue #42: stacked card bodies (Usage Monitor, Energy) use a class, not
     ID selectors, so the collapse display rules above can win. */
  .card-body.stack { display: flex; flex-direction: column; gap: 12px; }
  .mon-summary { font-size: 12px; line-height: 1.5; white-space: normal; word-break: break-word; margin-bottom: 6px; }
  .mon-scroll { max-height: 300px; overflow: auto; border-top: 1px solid #21262d; }
  .mon-scroll thead th { position: sticky; top: 0; background: #161b22; z-index: 1; }
  #monitor-events td:last-child { white-space: normal; word-break: break-word; }
  /* Narrow screens: tighter page and cell padding so tables fit without clipping. */
  @media (max-width: 560px) {
    body { padding: 12px; }
    .card { padding: 12px; }
    th, td { padding: 6px 4px; }
    /* The use bar repeats the requests column; drop it when space is tight. */
    #ch-models th:last-child, #ch-models td:last-child { display: none; }
  }
  th, td { text-align: left; padding: 6px 8px; border-bottom: 1px solid #21262d; white-space: nowrap; }
  th { color: #8b949e; font-weight: 500; }
  td.num, th.num { text-align: right; }
  /* Issue #51: zero-overflow compact tables inside dashboard cards. Headers
     wrap only at word boundaries (never mid-word); cells break long tokens
     without collapsing short column titles, and numeric values stay single-line. */
  #slots th, #slots td, #queue th, #queue td, #ch-models th, #ch-models td {
    font-size: 12px; padding: 5px 4px; vertical-align: middle;
  }
  #slots th, #queue th, #ch-models th { white-space: normal; word-break: normal; overflow-wrap: normal; }
  #slots td, #queue td, #ch-models td { white-space: normal; overflow-wrap: break-word; }
  #slots td.num, #queue td.num, #ch-models td.num { white-space: nowrap; }
  #ch-models th:last-child, #ch-models td:last-child { min-width: 36px; }
  .cell-nodes { display: flex; flex-wrap: wrap; gap: 3px; align-items: center; }
  .muted { color: #8b949e; }
  .stat { display: flex; gap: 24px; flex-wrap: wrap; }
  .stat .v { font-size: 22px; font-weight: 600; }
  .stat .v.err { color: #f85149; }
  .stat .l { font-size: 12px; color: #8b949e; }
  .pill { display: inline-block; padding: 1px 8px; border-radius: 999px; font-size: 12px; border: 1px solid #30363d; }
  #slots .pill, #queue .pill, #ch-models .pill { font-size: 11px; padding: 1px 6px; white-space: nowrap; }
  .pill.ready { color: #3fb950; border-color: #2ea04366; }
  .pill.loading { color: #d29922; border-color: #d2992266; }
  .pill.empty { color: #8b949e; }
  .pill.down { color: #f85149; border-color: #f8514966; }
  /* Nodes card (issues #33/#51): uniform stacked cards for the coordinator host
     and every remote worker, with three rows (identity, metrics, badges) that
     wrap cleanly without horizontal scrolling. */
  .node-list { display: flex; flex-direction: column; gap: 10px; }
  .node-item {
    display: flex; flex-direction: column; gap: 6px;
    font-size: 12px; background: #0d1117; border: 1px solid #21262d;
    border-radius: 6px; padding: 10px 12px; min-width: 0;
  }
  .node-item.node-host { border-color: #30363d; }
  .node-item.node-down { border-color: #f8514966; }
  .node-item strong { font-weight: 600; }
  .node-top {
    display: flex; align-items: center; flex-wrap: wrap; gap: 6px 8px;
    min-width: 0;
  }
  .node-url { font-size: 11px; overflow-wrap: anywhere; min-width: 0; }
  .node-top .node-live-jump { margin-left: auto; }
  .node-metrics { display: flex; flex-wrap: wrap; gap: 4px 12px; min-width: 0; }
  .node-metric { overflow-wrap: anywhere; }
  .node-meta { display: flex; flex-wrap: wrap; gap: 4px 6px; align-items: center; }
  .node-err { overflow-wrap: anywhere; }
  .node-badges { display: flex; align-items: center; flex-wrap: wrap; gap: 4px; }
  .pill.host { color: #58a6ff; border-color: #388bfd66; }
  .pill.worker { color: #a371f7; border-color: #8957e566; }
  .pill.warn { color: #d29922; border-color: #d2992266; }
  .pill.sec { color: #39c5cf; border-color: #39c5cf66; }
  .head-action {
    background: #21262d; border: 1px solid #30363d; color: #e6edf3;
    border-radius: 6px; padding: 2px 8px; font-size: 12px; cursor: pointer;
  }
  .head-action:hover { background: #30363d; }
  .head-action:disabled { opacity: .5; cursor: default; }
  .err { color: #f85149; }
  input#token {
    background: #0d1117; border: 1px solid #30363d; color: #e6edf3;
    border-radius: 6px; padding: 6px 10px; font: inherit; min-width: 220px;
  }
  button {
    background: #21262d; border: 1px solid #30363d; color: #e6edf3;
    border-radius: 6px; padding: 6px 12px; font: inherit; cursor: pointer;
  }
  footer { margin-top: 20px; color: #6e7681; font-size: 12px; }
  .graphs { margin-top: 24px; }
  .gbar { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; margin-bottom: 12px; }
  .gbar h2 { font-size: 13px; text-transform: uppercase; letter-spacing: .05em; color: #8b949e; margin: 0; }
  .seg { display: inline-flex; border: 1px solid #30363d; border-radius: 6px; overflow: hidden; }
  .seg button { border: 0; border-radius: 0; border-right: 1px solid #30363d; padding: 4px 10px; }
  .seg button:last-child { border-right: 0; }
  .seg button[aria-pressed="true"] { background: #1f6feb; }
  .pop { position: relative; }
  .pop summary { cursor: pointer; color: #8b949e; font-size: 12px; }
  .popbody { position: absolute; z-index: 2; right: 0; background: #161b22; border: 1px solid #30363d; border-radius: 6px; padding: 8px 10px; display: grid; gap: 4px; min-width: 110px; }
  /* One chart per row, full width, so every graph stays legible. */
  .charts { margin-top: 0; grid-template-columns: minmax(0, 1fr); }
  .card.wide { grid-column: 1 / -1; }
  /* SVGs are drawn at the container's real pixel size by drawChart (1 SVG unit = 1 CSS px). */
  .chart svg { display: block; max-width: 100%; }
  .chart .empty { color: #8b949e; padding: 60px 0; text-align: center; }
  .legend { display: flex; gap: 12px; flex-wrap: wrap; font-size: 14px; color: #8b949e; margin-bottom: 6px; }
  .legend i { display: inline-block; width: 10px; height: 10px; border-radius: 2px; margin-right: 4px; vertical-align: -1px; }

  /* Dashboard layout: one grid so cards can be reordered within and across rows. */
  .dash { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 16px; align-items: start; }
  .dash > .dash-full { grid-column: 1 / -1; }
  .dash > .graphs { margin-top: 0; }
  @media (max-width: 1100px) { .dash { grid-template-columns: minmax(0, 1fr); } }
  /* Issue #49: the grip stays as a visual cue and the keyboard handle; the
     surrounding header carries the drag. */
  .drag-handle {
    cursor: grab; background: transparent; border: 1px solid transparent; color: #8b949e;
    padding: 2px 6px; font-size: 14px; line-height: 1; border-radius: 4px;
  }
  .drag-handle:hover, .drag-handle:focus-visible { background: #21262d; border-color: #30363d; color: #e6edf3; }
  .drag-handle:active { cursor: grabbing; }
  .dragging { opacity: .45; }
  .drop-target { outline: 2px dashed #58a6ff; outline-offset: 2px; }
  /* Issue #42: compact toolbar above the grid with the history range picker
     and the group creator, so charts keep their range selector even when
     cards move out of the History group or the group is renamed or deleted. */
  .dash-toolbar {
    display: flex; align-items: center; gap: 8px; flex-wrap: wrap;
    margin-bottom: 16px; padding: 8px 10px;
    background: #161b22; border: 1px solid #30363d; border-radius: 8px;
  }
  #new-group-name {
    background: #0d1117; border: 1px solid #30363d; color: #e6edf3;
    border-radius: 6px; padding: 5px 8px; font: inherit; min-width: 160px;
  }
  /* Issue #42: generic collapsible card groups. A group is a top-level #dash
     item with a header bar (drag handle, title, card count, rename, delete,
     collapse) and a .group-body grid holding its member cards. */
  .card-group {
    min-width: 0; background: #11161d; border: 1px solid #30363d;
    border-radius: 8px; padding: 14px;
  }
  .gbar.group-head { margin-bottom: 12px; cursor: grab; }
  .gbar.group-head:active { cursor: grabbing; }
  .group-title {
    font-size: 13px; text-transform: uppercase; letter-spacing: .05em;
    color: #8b949e; margin: 0;
  }
  .group-rename-input {
    background: #0d1117; border: 1px solid #388bfd; color: #e6edf3;
    border-radius: 6px; padding: 3px 8px; font: inherit; min-width: 140px;
  }
  .group-rename, .group-delete { white-space: nowrap; }
  /* Member cards lay out in a responsive grid inside the group body. */
  .group-body {
    display: grid; grid-template-columns: repeat(auto-fit, minmax(320px, 1fr));
    gap: 16px; align-items: start;
  }
  .group-body.charts { grid-template-columns: minmax(0, 1fr); }
  .group-body > .card.wide, .group-body > .dash-full { grid-column: 1 / -1; }
  .group-body.drop-target { outline-offset: -2px; }
  /* Issue #49: an empty group is a prominent dashed drop-zone card; it lights
     up while a card is dragged over the group. */
  .group-empty {
    border: 1px dashed #30363d; border-radius: 8px; padding: 24px 12px;
    text-align: center; font-size: 13px;
  }
  .group-body.drop-target .group-empty {
    border-color: #58a6ff; color: #e6edf3; background: #161b22;
  }
  /* Issue #49: dashed placeholder at the end of the grid. Dropping a card on
     it creates a new group containing that card. Never persisted. */
  #new-group-drop {
    grid-column: 1 / -1; border: 1px dashed #30363d; border-radius: 8px;
    padding: 18px; text-align: center; font-size: 13px;
  }
  #new-group-drop.drop-target { border-color: #58a6ff; color: #e6edf3; background: #161b22; }
  /* Live panes: each pane is one header bar plus one scrollable body. */
  .live-pane { position: relative; display: flex; flex-direction: column; min-width: 0; }
  .live-pane-head {
    display: flex; align-items: center; gap: 8px; padding: 4px 8px;
    background: #161b22; border: 1px solid #21262d; border-bottom: 0; border-radius: 4px 4px 0 0;
    font-size: 12px; color: #8b949e;
  }
  .live-pane-title { color: #e6edf3; font-weight: 600; }
  .live-pane-head .live-expand { margin-left: auto; padding: 1px 8px; font-size: 12px; }
  .live-prompt {
    background: #161b22; border: 1px solid #21262d; border-radius: 0 0 4px 4px; padding: 8px;
    white-space: pre-wrap; word-break: break-word; height: 120px; overflow-y: auto;
  }
  .live-prompt.expanded { height: 320px; }
  .live-output { border-radius: 0 0 4px 4px; }
  .live-wait { padding: 4px 0; }
  .live-done { color: #3fb950; }
  .live-jump {
    position: absolute; right: 18px; bottom: 10px; z-index: 1;
    font-size: 12px; padding: 2px 10px; border-radius: 12px;
    background: #1f6feb; color: #fff; border: 1px solid #388bfd;
  }
</style>
</head>
<body>
<header>
  <span class="dot" id="dot"></span>
  <h1>locaility gateway</h1>
  <span class="muted" id="status">connecting...</span>
  <span style="flex:1"></span>
  <input id="token" type="password" placeholder="admin token (optional)" autocomplete="off">
  <button id="save">save</button>
  <button type="button" id="reset-layout" title="Restore the default card order, groups, and expand every card">Reset layout</button>
</header>

<div class="dash-toolbar">
  <span class="muted" style="font-size:12px">History range</span>
  <div class="seg" id="ranges" role="group" aria-label="Time range"></div>
  <details class="pop" id="rangepop">
    <summary title="Choose which ranges are shown">ranges</summary>
    <div class="popbody" id="rangeopts"></div>
  </details>
  <span style="flex:1"></span>
  <input id="new-group-name" type="text" placeholder="New group name" maxlength="48" aria-label="New group name">
  <button type="button" id="add-group" title="Create a new card group">+ New group</button>
</div>

<div class="dash" id="dash">
  <div class="card" data-section-id="health" data-default="open">
    <div class="card-head">
      <h2>Health</h2>
      <button type="button" class="collapse" aria-expanded="true" aria-controls="body-health"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
    </div>
    <div class="card-body" id="body-health">
      <div class="stat" id="health"><span class="muted">loading</span></div>
    </div>
  </div>
  <div class="card" data-section-id="savings" data-default="open">
    <div class="card-head">
      <h2>Savings</h2>
      <button type="button" class="collapse" aria-expanded="true" aria-controls="body-savings"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
    </div>
    <div class="card-body" id="body-savings">
      <div class="chart" id="ch-savings"><span class="muted">loading</span></div>
    </div>
  </div>
  <div class="card" data-section-id="usage" data-default="open">
    <div class="card-head">
      <h2>Usage ROI</h2>
      <button type="button" class="collapse" aria-expanded="true" aria-controls="body-usage"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
    </div>
    <div class="card-body" id="body-usage">
      <div class="stat" id="usage"><span class="muted">loading</span></div>
    </div>
  </div>

<section class="card dash-full" id="live-section" data-section-id="live" data-default="open">
  <div class="card-head">
    <h2>Live</h2>
    <button type="button" class="collapse" aria-expanded="true" aria-controls="body-live"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
  </div>
  <div class="card-body" id="body-live">
    <div id="live-node-bar" class="live-node-bar" hidden></div>
    <div class="live-grid" id="live-grid"><div class="muted live-note">No models actively serving.</div></div>
  </div>
</section>


  <div class="card" data-section-id="slots" data-default="open">
    <div class="card-head">
      <h2>Slots</h2>
      <button type="button" class="collapse" aria-expanded="true" aria-controls="body-slots"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
    </div>
    <div class="card-body" id="body-slots">
      <div id="slots"><span class="muted">loading</span></div>
    </div>
  </div>
  <div class="card" data-section-id="queue" data-default="open">
    <div class="card-head">
      <h2>Queue</h2>
      <button type="button" class="collapse" aria-expanded="true" aria-controls="body-queue"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
    </div>
    <div class="card-body" id="body-queue">
      <div id="queue"><span class="muted">loading</span></div>
    </div>
  </div>
  <div class="card" data-section-id="nodes" data-default="open">
    <div class="card-head">
      <h2>Nodes</h2>
      <button type="button" id="nodes-discover" class="head-action" title="Run node discovery now">Discover</button>
      <span id="nodes-discover-msg" class="muted" style="font-size:12px"></span>
      <button type="button" class="collapse" aria-expanded="true" aria-controls="body-nodes"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
    </div>
    <div class="card-body" id="body-nodes">
      <div id="nodes"><span class="muted">loading</span></div>
    </div>
  </div>
  <div class="card" data-section-id="models" data-default="open">
    <div class="card-head">
      <h2>Model performance</h2>
      <button type="button" class="collapse" aria-expanded="true" aria-controls="body-models"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
    </div>
    <div class="card-body" id="body-models">
      <div class="chart" id="ch-models"><span class="muted">loading</span></div>
    </div>
  </div>

  <div class="card" data-section-id="monitor" data-default="open">
    <div class="card-head">
      <h2>Usage Monitor</h2>
      <span id="monitor-scope" class="pill host host-scope" hidden title="Hardware metrics from the local coordinator host">local</span>
      <button type="button" class="collapse" aria-expanded="true" aria-controls="body-monitor"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
    </div>
    <div class="card-body stack" id="body-monitor">
      <div class="stat" id="monitor-stats"><span class="muted">loading</span></div>
      <div id="monitor-procs"></div>
      <div id="monitor-events"></div>
      <div id="monitor-forensics"></div>
    </div>
  </div>

  <div class="card" data-section-id="energy" data-default="open">
    <div class="card-head">
      <h2>Energy</h2>
      <span id="energy-scope" class="pill host host-scope" hidden title="Power and energy metrics from the local coordinator host">local</span>
      <div class="seg" id="energy-ranges" role="group" aria-label="Energy time range" style="margin-left:auto"></div>
      <button type="button" class="collapse" aria-expanded="true" aria-controls="body-energy"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
    </div>
    <div class="card-body stack" id="body-energy">
      <div class="stat" id="energy-stats"><span class="muted">loading</span></div>
      <div id="energy-hint" class="muted"></div>
    </div>
  </div>


<section class="card-group graphs dash-full" data-section-id="history" data-default="open" data-group-id="history">
  <div class="gbar group-head">
    <h2 class="group-title">History</h2>
    <span class="pill empty group-count">3</span>
    <button type="button" class="head-action group-rename" title="Rename this group">Rename</button>
    <button type="button" class="head-action group-delete" title="Delete this group; its cards move back to the dashboard">Delete</button>
    <button type="button" class="collapse" aria-expanded="true" aria-controls="body-history"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
  </div>
  <div class="card-body group-body grid charts" id="body-history" data-drop-group="history">
      <div class="card wide" data-section-id="share" data-default="open">
        <div class="card-head">
          <h2>Local vs cloud share</h2>
          <button type="button" class="collapse" aria-expanded="true" aria-controls="body-share"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
        </div>
        <div class="card-body" id="body-share"><div class="legend" id="lg-share"></div><div class="chart" id="ch-share"></div></div>
      </div>
      <div class="card" data-section-id="effort" data-default="open">
        <div class="card-head">
          <h2>Effort</h2>
          <button type="button" class="collapse" aria-expanded="true" aria-controls="body-effort"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
        </div>
        <div class="card-body" id="body-effort"><div class="chart" id="ch-effort"></div></div>
      </div>
      <div class="card" data-section-id="load" data-default="open">
        <div class="card-head">
          <h2>Queue and load</h2>
          <span id="load-scope" class="pill host host-scope" hidden title="RAM and VRAM metrics from the local coordinator host">local</span>
          <button type="button" class="collapse" aria-expanded="true" aria-controls="body-load"><span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span></button>
        </div>
        <div class="card-body" id="body-load"><div class="legend" id="lg-load"></div><div class="chart" id="ch-load"></div></div>
      </div>
  </div>
</section>

  <div id="new-group-drop" class="muted">Drop a card here to create a new group</div>
</div>
<footer>live updates over WebSocket (/dashboard/ws), falling back to polling every 2s</footer>

<script>
"use strict";
const TOKEN_KEY = "locaility_admin_token";
const $ = (id) => document.getElementById(id);

function authHeaders() {
  const t = localStorage.getItem(TOKEN_KEY);
  return t ? { Authorization: "Bearer " + t } : {};
}

async function getJSON(path) {
  try {
    const r = await fetch(path, { headers: authHeaders() });
    if (!r.ok) return { __error: r.status };
    return await r.json();
  } catch (e) {
    return { __error: String(e && e.message || e) };
  }
}

function esc(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({
    "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
  }[c]));
}

function num(v, d) { return (v === undefined || v === null) ? d : v; }

// Issue #51: cross-card multi-node state shared by Health, Slots, Queue,
// Nodes, Models, and the host-scoped telemetry badges.
let lastHealth = null;
let lastNodesList = null;
let lastQueueModels = {};
let lastHistoryModels = null;
const slotNodeMap = new Map();

function hasRemoteNodes() {
  return (Array.isArray(lastNodesList) && lastNodesList.length > 0) ||
    !!(lastHealth && num(lastHealth.nodes, 0) > 0);
}

// Active serving nodes for a model when loaded, otherwise eligible nodes
// rendered muted so multi-node placement stays visible.
function formatModelNodes(modelName) {
  const m = lastQueueModels[modelName];
  if (m && Array.isArray(m.nodes) && m.nodes.length > 0) {
    return '<div class="cell-nodes">' + m.nodes.map((n) => nodeBadge(n, false)).join("") + "</div>";
  }
  if (m && Array.isArray(m.eligible_nodes) && m.eligible_nodes.length > 0) {
    return '<div class="cell-nodes">' + m.eligible_nodes.map((n) => nodeBadge(n, true)).join("") + "</div>";
  }
  return '<span class="muted">-</span>';
}

function loadLegendItems() {
  const suffix = hasRemoteNodes() ? " (local)" : "";
  return [
    ["queue depth", COLORS[2]],
    ["RAM used GiB" + suffix, COLORS[0]],
    ["VRAM used GiB" + suffix, COLORS[3]],
    ["RAM ceiling (total - reserve)" + suffix, COLORS[4]],
  ];
}

// Host-scoped telemetry cards wear a compact "local" badge once remote workers
// exist so multi-node readers never mistake host metrics for fleet totals.
function updateHostScopeBadges() {
  const multi = hasRemoteNodes();
  for (const id of ["monitor-scope", "energy-scope", "load-scope"]) {
    const el = $(id);
    if (el) el.hidden = !multi;
  }
  const lg = $("lg-load");
  if (lg && lg.children.length) legend("lg-load", loadLegendItems());
}

function renderHealth(h) {
  const dot = $("dot"), status = $("status");
  if (h.__error !== undefined) {
    dot.className = "dot down";
    setHTMLIfChanged(status, '<span class="err">unreachable (' + esc(h.__error) + ')</span>');
    setHTMLIfChanged($("health"), '<span class="err">gateway not responding</span>');
    return;
  }
  lastHealth = h;
  dot.className = "dot up";
  status.textContent = "v" + num(h.version, "?") + " - " + num(h.status, "?");
  let stats =
    stat(num(h.slots, 0), "slots") +
    stat(num(h.queued, 0), "queued") +
    stat(num(h.running, 0), "running") +
    stat(num(h.idle_timeout_s, 0) + "s", "idle timeout");
  // Remote nodes only matter when at least one is configured: single-machine
  // setups keep a clean Health card. Once the worker list arrives, show the
  // healthy/total rollup and highlight degradation in red.
  const list = Array.isArray(lastNodesList) ? lastNodesList : [];
  if (num(h.nodes, 0) > 0 || list.length > 0) {
    if (list.length > 0) {
      const totalN = 1 + list.length;
      let healthy = 1;
      for (const n of list) if (n && n.state !== "down") healthy++;
      stats += stat(
        healthy + "/" + totalN,
        "nodes online (1 host + " + list.length + " worker" + (list.length === 1 ? "" : "s") + ")",
        healthy === totalN ? "" : "err",
      );
    } else {
      stats += stat(num(h.nodes, 0), "nodes");
    }
  }
  setHTMLIfChanged($("health"), stats);
  updateHostScopeBadges();
}

function stat(v, l, cls) {
  return '<div><div class="v' + (cls ? " " + esc(cls) : "") + '">' + esc(v) + '</div><div class="l">' + esc(l) + "</div></div>";
}

function renderUsage(u) {
  if (u.__error !== undefined) {
    setHTMLIfChanged($("usage"), '<span class="muted">unavailable</span>');
    return;
  }
  const ratio = (num(u.local_ratio, 0) * 100).toFixed(1);
  // Savings are always an estimate (issue #18): label them as such and show
  // the cached vs new prompt token split plus any recorded cloud-side usage.
  const est = u.is_estimate ? " (estimate)" : "";
  setHTMLIfChanged($("usage"),
    stat(num(u.local_requests, 0), "local requests") +
    stat(num(u.skipped, 0), "skipped") +
    stat(ratio + "%", "local share") +
    stat(num(u.avg_tok_s, 0).toFixed(1), "avg tok/s") +
    stat(num(u.warm_hit_pct, 0).toFixed(0) + "%", "warm hit") +
    stat("$" + num(u.est_cloud_saved_usd, 0).toFixed(4), "est. cloud saved" + est) +
    stat(fmtNum(num(u.new_prompt_tokens, 0)) + " new / " + fmtNum(num(u.cached_prompt_tokens, 0)) + " cached", "prompt tokens") +
    stat(fmtNum(num(u.cloud_tokens_in, 0) + num(u.cloud_tokens_out, 0)), "recorded cloud tokens") +
    stat(num(u.cloud_requests, 0), "cloud requests"));
}

function renderSlots(s, reserve, resources) {
  if (s.__error !== undefined) {
    setHTMLIfChanged($("slots"), '<span class="muted">unavailable</span>');
    return;
  }
  const rows = s.slots || [];
  slotNodeMap.clear();
  for (const r of rows) if (r.name) slotNodeMap.set(r.name, r.node || "local");
  let note = "";
  if (resources && resources.__error === undefined) {
    const ag = resources.app_assessment || {};
    const preset = resources.preset || "shared";
    if (ag.reason) {
      let extra = "";
      if (ag.defer_heavy_jobs) extra = " (deferring heavy jobs)";
      else if (ag.max_slots_cap !== null && ag.max_slots_cap !== undefined) extra = " (max " + ag.max_slots_cap + " slot)";
      note += '<div class="muted" style="margin-bottom:6px"><span class="pill loading">reserve</span> preset ' +
        esc(preset) + " | " + esc(ag.reason) + esc(extra) + "</div>";
    } else if (resources.preset) {
      note += '<div class="muted" style="margin-bottom:6px">reserve preset: ' + esc(preset) + " (no heavy apps detected)</div>";
    }
  }
  if (reserve && reserve.length) {
    note += '<div class="muted" style="margin-bottom:6px">' + reserve.length +
      " load(s) waiting for the resource reserve</div>";
  }
  if (!rows.length) { setHTMLIfChanged($("slots"), note + '<span class="muted">no slots</span>'); return; }
  let html = "<table><thead><tr><th>slot</th><th>node</th><th>model</th><th>state</th>" +
    '<th class="num">in-flight</th><th class="num">idle</th></tr></thead><tbody>';
  for (const r of rows) {
    const cls = r.state === "ready" ? "ready" : (r.state === "loading" ? "loading" : "empty");
    html += "<tr><td>" + esc(r.name) + "</td>" +
      "<td>" + nodeBadge(r.node || "local", false) + "</td>" +
      "<td>" + esc(r.model || "-") + "</td>" +
      '<td><span class="pill ' + cls + '">' + esc(r.state) + "</span></td>" +
      '<td class="num">' + num(r.in_flight, 0) + "</td>" +
      '<td class="num">' + num(r.idle_for_s, 0) + "s</td></tr>";
  }
  html += "</tbody></table>";
  setHTMLIfChanged($("slots"), note + html);
}

// Issues #33/#51: uniform stacked cards for the coordinator host and every
// remote worker. Single-machine setups keep the local host card plus one muted
// line; multi-node setups stack worker cards with identical layout and zero
// horizontal scrolling.
function renderNodes(host, list) {
  if (host === null && (list === null || list === undefined)) {
    setHTMLIfChanged($("nodes"), '<span class="muted">unavailable</span>');
    return;
  }
  liveKnownNodes.clear();
  liveKnownNodes.add("local");
  lastNodesList = Array.isArray(list) ? list : [];
  for (const n of lastNodesList) if (n && n.name) liveKnownNodes.add(n.name);
  let cards = "";
  if (host && typeof host === "object") cards += nodeHostCard(host);
  for (const n of lastNodesList) cards += nodeWorkerCard(n);
  let html = cards ? '<div class="node-list">' + cards + "</div>" : "";
  if (!lastNodesList.length) {
    html += '<div class="muted" style="margin-top:8px">no remote nodes configured</div>';
  }
  setHTMLIfChanged($("nodes"), html);
  if (lastLive) renderLive(lastLive);
  updateHostScopeBadges();
  if (lastHealth) renderHealth(lastHealth);
}

// State pill shared by the host and worker cards: the health monitor reports
// "down" or "healthy", the dashboard shows "ready".
function nodeStatePill(state) {
  const down = state === "down";
  return '<span class="pill ' + (down ? "down" : "ready") + '">' +
    (down ? "down" : "ready") + "</span>";
}

// Deduplicated slot list rendered once per node card.
function nodeSlotsLine(slots) {
  const uniq = [];
  const seen = new Set();
  for (const s of Array.isArray(slots) ? slots : []) {
    if (s && !seen.has(s)) { seen.add(s); uniq.push(s); }
  }
  return uniq.length ? '<span class="node-metric muted">slots: ' + esc(uniq.join(", ")) + "</span>" : "";
}

// Coordinator host card: same three-row layout as workers so the node stack
// reads cohesively.
function nodeHostCard(host) {
  const slots = Array.isArray(host.slots) ? host.slots : [];
  const models = Array.isArray(host.models) ? host.models : [];
  const auth = '<span class="pill ' + (host.admin_auth ? "ready" : "empty") + '">' +
    (host.admin_auth ? "admin auth" : "open (localhost)") + "</span>";
  const disc = host.discovery_mode
    ? '<span class="pill sec">discovery: ' + esc(host.discovery_mode) + "</span>"
    : "";
  return '<div class="node-item node-host">' +
    '<div class="node-top">' + nodeStatePill(host.state) +
    "<strong>" + esc(host.name || "local") + "</strong>" +
    '<span class="pill host">host</span>' +
    '<span class="muted node-url">' + esc(host.url || "") + "</span>" +
    // Issue #50: jump straight to this node's feeds in the Live card.
    '<button type="button" class="head-action node-live-jump" data-live-node="local">Live feed</button>' +
    "</div>" +
    '<div class="node-metrics">' +
    '<span class="node-metric">' + num(host.memory_gib, 1) + " GiB, " +
    num(host.in_flight, 0) + "/" + num(host.max_concurrency, 0) + " active</span>" +
    nodeSlotsLine(slots) +
    (models.length
      ? '<span class="node-metric muted">models: ' + esc(models.join(", ")) + "</span>"
      : '<span class="node-metric muted">idle</span>') +
    "</div>" +
    '<div class="node-meta node-badges">' + auth + disc + "</div>" +
    "</div>";
}

// One remote worker card: non-secret security/source/tags badges, conditional
// weight/priority when non-default, and failure diagnostics only when failing.
function nodeWorkerCard(n) {
  const slots = Array.isArray(n.slots) ? n.slots : [];
  const models = Array.isArray(n.models) ? n.models : [];
  const down = n.state === "down";
  const badges = [];
  const tCls = n.transport === "https" ? "ready" : n.transport === "http" ? "warn" : "empty";
  badges.push('<span class="pill ' + tCls + '">' + esc(n.transport || "unknown") + "</span>");
  if (n.ca_verified) badges.push('<span class="pill sec">CA</span>');
  badges.push(n.signed
    ? '<span class="pill sec">signed</span>'
    : '<span class="muted">unsigned</span>');
  if (n.identity_pinned) badges.push('<span class="pill sec">pinned</span>');
  badges.push('<span class="pill ' + (n.source === "discovered" ? "ready" : "empty") + '">' +
    esc(n.source || "static") + "</span>");
  if (Array.isArray(n.tags) && n.tags.length) {
    for (const t of n.tags) badges.push('<span class="pill empty">' + esc(t) + "</span>");
  }
  let meta = badges.join("");
  const w = num(n.weight, 1), p = num(n.priority, 0);
  if (w !== 1 || p !== 0) meta += ' <span class="muted">w' + w + " p" + p + "</span>";
  const fails = num(n.consecutive_failures, 0);
  if (fails > 0 || down) {
    meta += ' <span class="err node-err">' + fails + " failure(s)";
    if (n.last_error) meta += ": " + esc(n.last_error);
    meta += "</span>";
  }
  return '<div class="node-item node-worker' + (down ? " node-down" : "") + '">' +
    '<div class="node-top">' + nodeStatePill(n.state) +
    "<strong>" + esc(n.name) + "</strong>" +
    '<span class="pill worker">worker</span>' +
    (n.enabled === false ? '<span class="pill empty">disabled</span>' : "") +
    '<span class="muted node-url">' + esc(n.url || "") + "</span>" +
    // Issue #50: jump straight to this node's feeds in the Live card.
    '<button type="button" class="head-action node-live-jump" data-live-node="' +
    esc(n.name) + '">Live feed</button>' +
    "</div>" +
    '<div class="node-metrics">' +
    '<span class="node-metric">' + num(n.memory_gib, 0) + " GiB, " +
    num(n.in_flight, 0) + "/" + num(n.max_concurrency, 0) + " active</span>" +
    nodeSlotsLine(slots) +
    (models.length
      ? '<span class="node-metric muted">models: ' + esc(models.join(", ")) + "</span>"
      : '<span class="node-metric muted">idle</span>') +
    "</div>" +
    '<div class="node-meta node-badges">' + meta + "</div>" +
    "</div>";
}

function renderQueue(q) {
  if (q.__error !== undefined) {
    setHTMLIfChanged($("queue"), '<span class="muted">unavailable</span>');
    return;
  }
  const models = q.models || {};
  lastQueueModels = models;
  const keys = Object.keys(models);
  const reserve = q.reserve_waiting || [];
  const holds = q.holds || [];
  const taskQueue = q.task_queue || [];
  let html = "";
  if (reserve.length) {
    html += '<div class="muted" style="margin-bottom:6px">waiting for resource reserve</div>' +
      '<table><thead><tr><th>model</th><th class="num">waited</th><th>last check</th></tr></thead><tbody>';
    for (const r of reserve) {
      html += "<tr><td>" + esc(r.model || "-") + "</td>" +
        '<td class="num">' + Math.round(num(r.waited_s, 0)) + "s</td>" +
        "<td>" + esc(r.reason || "-") + "</td></tr>";
    }
    html += "</tbody></table>";
  }
  if (holds.length) {
    html += '<div class="muted" style="margin-bottom:6px">task holds</div>' +
      '<table><thead><tr><th>task</th><th>slot</th><th>model</th>' +
      '<th class="num">rounds</th><th class="num">steps</th><th class="num">age</th></tr></thead><tbody>';
    for (const h of holds) {
      const steps = h.steps_declared
        ? num(h.steps_done, 0) + "/" + num(h.steps_declared, 0)
        : num(h.steps_done, 0);
      const node = h.node || slotNodeMap.get(h.slot) || "local";
      html += "<tr><td>" + esc(h.task) + '</td><td><div class="cell-nodes"><span>' + esc(h.slot || "-") +
        "</span>" + nodeBadge(node, false) + "</div></td>" +
        "<td>" + esc(h.model || "-") + "</td>" +
        '<td class="num">' + num(h.rounds, 0) + "</td>" +
        '<td class="num">' + steps + "</td>" +
        '<td class="num">' + Math.round(num(h.age_s, 0)) + "s</td></tr>";
    }
    html += "</tbody></table>";
  }
  if (taskQueue.length) {
    html += '<div class="muted" style="margin-bottom:6px">queued tasks</div>' +
      '<table><thead><tr><th>task</th><th>model</th><th class="num">waiting</th></tr></thead><tbody>';
    for (const t of taskQueue) {
      html += "<tr><td>" + esc(t.task) + "</td><td>" + esc(t.model || "-") + "</td>" +
        '<td class="num">' + Math.round(num(t.wait_s, 0)) + "s</td></tr>";
    }
    html += "</tbody></table>";
  }
  if (keys.length) {
    html += "<table><thead><tr><th>model</th><th>node</th>" +
      '<th class="num">waiting</th><th class="num">in-flight</th><th class="num">oldest</th>' +
      "</tr></thead><tbody>";
    for (const k of keys) {
      const m = models[k] || {};
      html += "<tr><td>" + esc(k) + "</td>" +
        "<td>" + formatModelNodes(k) + "</td>" +
        '<td class="num">' + num(m.waiting, 0) + "</td>" +
        '<td class="num">' + num(m.in_flight, 0) + "</td>" +
        '<td class="num">' + num(m.oldest_wait_ms, 0) + "ms</td></tr>";
    }
    html += "</tbody></table>";
  }
  if (!html) html = '<span class="muted">no models</span>';
  setHTMLIfChanged($("queue"), html);
  if (lastHistoryModels) renderModelsCard(lastHistoryModels);
}

// ---- Live view (issue #17): one column per running slot, prompt on top and
// output directly below it. Columns are keyed by slot name and updated in
// place, so streaming output and the user's scroll position survive refreshes.

const liveCols = new Map();
let liveMaxLines = 500;
// Issue #50: node-aware live feeds. The filter is "all" or a node name and
// lives in memory only; known nodes come from the Nodes card and live slots.
let liveNodeFilter = "all";
let lastLive = null;
const liveKnownNodes = new Set(["local"]);

// Node order for tabs and sections: "local" first, then alphabetical.
function nodeSort(a, b) {
  if (a === b) return 0;
  if (a === "local") return -1;
  if (b === "local") return 1;
  return a.localeCompare(b);
}

function nodeBadge(node, muted) {
  return '<span class="pill live-node' + (node === "local" ? "" : " live-node-worker") +
    (muted ? " live-node-muted" : "") + '">' + esc(node) + "</span>";
}

function nodeFeedLabel(node) {
  return node === "local" ? "Local host" : "Worker node";
}

// Skip DOM writes whose result would be identical, so unchanged panels never
// repaint or flash. Scroll offsets inside the element are kept.
function setHTMLIfChanged(el, html) {
  if (!el) return false;
  if (el.__lfakHTML === html) return false;
  const top = el.scrollTop, left = el.scrollLeft;
  el.innerHTML = html;
  el.__lfakHTML = html;
  if (top) el.scrollTop = top;
  if (left) el.scrollLeft = left;
  return true;
}

function setText(el, text) {
  if (el && el.textContent !== text) el.textContent = text;
}

function liveNote(grid, msg) {
  const bar = $("live-node-bar");
  if (bar) bar.hidden = true;
  for (const [, entry] of liveCols) entry.col.remove();
  liveCols.clear();
  // Issue #50: drop any per-node sections left over from earlier renders.
  for (const sec of Array.from(grid.querySelectorAll(":scope > .live-node-section"))) sec.remove();
  let note = grid.querySelector(":scope > .live-note");
  if (!note) {
    grid.innerHTML = "";
    note = document.createElement("div");
    note.className = "muted live-note";
    grid.appendChild(note);
  }
  setText(note, msg);
}

function renderLive(live) {
  const grid = $("live-grid");
  if (!live || live.__error !== undefined) {
    liveNote(grid, live && live.__error === 403
      ? "Live content disabled or restricted."
      : "Live view unavailable.");
    return;
  }
  if (live.enabled === false) {
    liveNote(grid, "Live content disabled or restricted.");
    return;
  }
  // Issue #50: keep the latest valid payload so filter changes and "Live feed"
  // jump links can re-render without waiting for the next refresh.
  lastLive = live;
  if (live.max_lines) liveMaxLines = live.max_lines;
  const slots = live.slots || [];
  // Issue #50: group slots by their owning node; a missing node means "local".
  const byNode = new Map();
  for (const s of slots) {
    if (!s || !s.slot) continue;
    const node = s.node || "local";
    if (!byNode.has(node)) byNode.set(node, []);
    byNode.get(node).push(s);
  }
  renderNodeBar(byNode);
  const seen = new Set();
  for (const s of slots) {
    if (!s || !s.slot) continue;
    seen.add(s.slot);
    if (!liveCols.has(s.slot)) liveCols.set(s.slot, createLiveCol(s.slot));
    updateLiveCol(liveCols.get(s.slot), s);
  }
  // Columns are added or removed by slot key; existing columns are never rebuilt.
  for (const [name, entry] of liveCols) {
    if (!seen.has(name)) { entry.col.remove(); liveCols.delete(name); }
  }
  layoutLive(byNode);
}

// Issue #50: the node filter tabs above the live grid, "All" plus every known
// node ("local" first, then alphabetical) with per-node feed counts. Hidden on
// single-host setups. A selected node that disappears falls back to "All".
function renderNodeBar(byNode) {
  const bar = $("live-node-bar");
  if (!bar) return;
  for (const n of byNode.keys()) liveKnownNodes.add(n);
  // A selected node that disappears falls back to "All" before anything else,
  // so the reset also happens when only one node remains.
  if (liveNodeFilter !== "all" && !liveKnownNodes.has(liveNodeFilter)) {
    liveNodeFilter = "all";
  }
  const nodes = Array.from(liveKnownNodes).sort(nodeSort);
  if (nodes.length <= 1) {
    bar.hidden = true;
    setHTMLIfChanged(bar, "");
    return;
  }
  bar.hidden = false;
  let total = 0;
  const counts = new Map();
  for (const [n, list] of byNode) {
    const c = (list || []).length;
    if (c) { counts.set(n, c); total += c; }
  }
  let html = '<span class="muted" style="font-size:12px">node</span>' +
    '<div class="seg" role="group" aria-label="Live node filter">' +
    liveTab("all", "All", total) + "\n";
  for (const n of nodes) html += liveTab(n, n, counts.get(n) || 0) + "\n";
  html += "</div>";
  setHTMLIfChanged(bar, html);
}

function liveTab(name, label, count) {
  const active = liveNodeFilter === name;
  return '<button type="button" data-live-filter="' + esc(name) +
    '" aria-pressed="' + (active ? "true" : "false") + '">' +
    esc(label) + ' <span class="live-node-count">' + count + "</span></button>";
}

// Issue #50: place the visible columns into the flat grid or per-node
// sections. Column nodes are moved, never rebuilt, so streaming output and
// the user's scroll position survive refreshes and filter changes.
function layoutLive(byNode) {
  const grid = $("live-grid");
  const filter = liveNodeFilter;
  const feedNodes = [];
  for (const [n, list] of byNode) if (list && list.length) feedNodes.push(n);
  feedNodes.sort(nodeSort);
  const sectioned = filter === "all" && feedNodes.length > 1;
  // Drop sections that no longer apply (filter changed or node went idle).
  for (const sec of Array.from(grid.querySelectorAll(":scope > .live-node-section"))) {
    if (!sectioned || feedNodes.indexOf(sec.dataset.node) === -1) sec.remove();
  }
  const containers = [];
  if (sectioned) {
    for (const n of feedNodes) {
      let sec = null;
      for (const el of grid.querySelectorAll(":scope > .live-node-section")) {
        if (el.dataset.node === n) { sec = el; break; }
      }
      if (!sec) {
        sec = document.createElement("div");
        sec.className = "live-node-section";
        sec.dataset.node = n;
        sec.innerHTML = '<div class="live-node-heading"></div><div class="live-node-grid"></div>';
        grid.appendChild(sec);
      }
      const list = byNode.get(n);
      setHTMLIfChanged(sec.querySelector(".live-node-heading"),
        nodeBadge(n) + "<span>" + nodeFeedLabel(n) + "</span>" +
        '<span class="muted">' + list.length + (list.length === 1 ? " feed" : " feeds") + "</span>");
      containers.push({ gridEl: sec.querySelector(".live-node-grid"), slots: list });
    }
    // In the sectioned view no column sits directly in the grid.
    for (const child of Array.from(grid.querySelectorAll(":scope > .live-col"))) {
      child.remove();
    }
  } else {
    let slots;
    if (filter === "all") {
      slots = [];
      for (const [, list] of byNode) slots = slots.concat(list);
      slots.sort((a, b) => (a.slot || "").localeCompare(b.slot || ""));
    } else {
      slots = byNode.get(filter) || [];
    }
    containers.push({ gridEl: grid, slots: slots });
  }
  // Move columns into their containers; detach columns no container wants.
  for (const c of containers) {
    const wanted = new Set();
    for (const s of c.slots) {
      const entry = liveCols.get(s.slot);
      if (!entry) continue;
      wanted.add(s.slot);
      if (entry.col.parentElement !== c.gridEl) c.gridEl.appendChild(entry.col);
    }
    for (const child of Array.from(c.gridEl.querySelectorAll(":scope > .live-col"))) {
      if (!wanted.has(child.dataset.slot)) child.remove();
    }
  }
  // The idle note for a filtered node with no feeds keeps the filter bar.
  let noteMsg = "";
  if (filter !== "all" && !(byNode.get(filter) || []).length) {
    noteMsg = "No active feeds on " + filter + ".";
  } else if (filter === "all" && !feedNodes.length) {
    noteMsg = "No models actively serving.";
  }
  let note = grid.querySelector(":scope > .live-note");
  if (noteMsg) {
    if (!note) {
      note = document.createElement("div");
      note.className = "muted live-note";
      grid.appendChild(note);
    }
    setText(note, noteMsg);
  } else if (note) {
    note.remove();
  }
}

// Issue #50: selecting a node from a "Live feed" jump link or the filter bar,
// then re-rendering with the latest live payload.
function selectLiveNode(node) {
  liveNodeFilter = node;
  liveKnownNodes.add(node);
  if (lastLive) renderLive(lastLive);
}

function initLiveNodeBar() {
  const bar = $("live-node-bar");
  if (bar) {
    bar.addEventListener("click", (ev) => {
      const btn = ev.target.closest ? ev.target.closest("[data-live-filter]") : null;
      if (!btn) return;
      liveNodeFilter = btn.dataset.liveFilter;
      if (lastLive) renderLive(lastLive);
    });
  }
  // "Live feed" jump links on the Nodes card: select that node, expand the
  // Live card when collapsed, and scroll it into view.
  document.addEventListener("click", (ev) => {
    const btn = ev.target.closest ? ev.target.closest(".node-live-jump") : null;
    if (!btn) return;
    selectLiveNode(btn.dataset.liveNode || "local");
    const sec = $("live-section");
    if (!sec) return;
    const parentGroup = sec.closest ? sec.closest(".card-group") : null;
    if (parentGroup && parentGroup.classList.contains("collapsed")) {
      const gbtn = parentGroup.querySelector(":scope > .gbar .collapse");
      if (gbtn) gbtn.click();
    }
    if (sec.classList.contains("collapsed")) {
      const cbtn = sec.querySelector(":scope > .card-head .collapse, .collapse");
      if (cbtn) cbtn.click();
    }
    sec.scrollIntoView({ behavior: "smooth", block: "start" });
  });
}

function nearBottom(el) {
  return el.scrollHeight - el.scrollTop - el.clientHeight < 24;
}

// Auto-scroll: stick to the bottom while new text arrives; scrolling up pauses
// it and shows "Jump to latest"; scrolling back to the bottom resumes it.
function bindFollow(pane, jump) {
  pane.dataset.pinned = "1";
  pane.addEventListener("scroll", () => {
    const pinned = nearBottom(pane);
    pane.dataset.pinned = pinned ? "1" : "0";
    jump.hidden = pinned;
  });
  jump.addEventListener("click", () => {
    pane.dataset.pinned = "1";
    pane.scrollTop = pane.scrollHeight;
    jump.hidden = true;
  });
}

function countLines(text) {
  if (!text) return 0;
  const parts = text.split("\n");
  if (parts.length && parts[parts.length - 1] === "") parts.pop();
  return parts.length;
}

// Drop oldest lines from the top of a text node until it fits the line cap.
// When the reader is paused above the bottom, shift scrollTop by the removed
// height so the visible text stays put.
function trimPaneLines(pane, target, maxLines) {
  const text = target.textContent;
  const parts = text.split("\n");
  const trailing = parts.length > 0 && parts[parts.length - 1] === "";
  const body = trailing ? parts.slice(0, -1) : parts;
  if (body.length <= maxLines) return;
  const before = pane.scrollHeight;
  const pinned = pane.dataset.pinned !== "0";
  target.textContent = body.slice(body.length - maxLines).join("\n") + (trailing ? "\n" : "");
  if (!pinned) {
    const removed = before - pane.scrollHeight;
    if (removed > 0) pane.scrollTop = Math.max(0, pane.scrollTop - removed);
  }
}

// Update a text node with the new full text: append only the new tail when the
// text grew, otherwise replace. Then apply the line cap and auto-scroll.
function updateFeed(pane, target, jump, text) {
  text = text || "";
  const prev = target.__lfakText === undefined ? target.textContent : target.__lfakText;
  if (prev !== text) {
    if (prev && text.length > prev.length && text.startsWith(prev)) {
      target.appendChild(document.createTextNode(text.slice(prev.length)));
    } else if (prev && text.length < prev.length && prev.endsWith(text)) {
      // Server trimmed oldest lines and nothing new arrived.
      target.textContent = text;
    } else if (prev && prev.length > 0) {
      // Server trimmed oldest lines and appended: find where the old tail starts.
      let k = Math.min(prev.length, text.length);
      let matched = false;
      const probe = text.slice(0, Math.min(64, text.length));
      let idx = prev.indexOf(probe);
      while (idx !== -1) {
        if (prev.endsWith(text.slice(0, prev.length - idx)) && prev.length - idx <= text.length) {
          matched = true;
          break;
        }
        idx = prev.indexOf(probe, idx + 1);
      }
      if (matched) {
        const keepFrom = idx;
        // Rebuild minimally: drop removed prefix by replacing text, then keep going.
        target.textContent = text;
      } else {
        target.textContent = text;
      }
    } else {
      target.textContent = text;
    }
    target.__lfakText = text;
    trimPaneLines(pane, target, liveMaxLines);
    target.__lfakText = text;
  }
  if (pane.dataset.pinned !== "0") pane.scrollTop = pane.scrollHeight;
  jump.hidden = pane.dataset.pinned !== "0";
}

function createLiveCol(name) {
  const col = document.createElement("div");
  col.className = "live-col";
  col.dataset.slot = name;
  col.innerHTML =
    '<div class="live-head">' +
      '<span class="pill live-node"></span>' +
      '<span class="live-model"></span><span class="live-slot"></span>' +
      '<span class="live-meta live-task"></span><span class="live-meta live-step"></span>' +
      '<span class="live-meta live-round"></span><span class="live-meta live-elapsed"></span>' +
      '<span class="live-meta live-rate"></span><span class="live-meta live-done" hidden>done</span>' +
    "</div>" +
    '<div class="live-pane">' +
      '<div class="live-pane-head"><span class="live-pane-title">Prompt</span>' +
        '<span class="live-pane-sub">latest message</span>' +
        '<button type="button" class="live-expand" aria-expanded="false">Show full prompt</button></div>' +
      '<div class="live-prompt" tabindex="0"></div>' +
      '<button type="button" class="live-jump" hidden>Jump to latest</button>' +
    "</div>" +
    '<div class="live-pane">' +
      '<div class="live-pane-head"><span class="live-pane-title">Output</span></div>' +
      '<div class="live-output"><pre></pre></div>' +
      '<button type="button" class="live-jump" hidden>Jump to latest</button>' +
    "</div>";
  $("live-grid").appendChild(col);
  const panes = col.querySelectorAll(".live-pane");
  const prompt = col.querySelector(".live-prompt");
  const out = col.querySelector(".live-output");
  const pjump = panes[0].querySelector(".live-jump");
  const ojump = panes[1].querySelector(".live-jump");
  bindFollow(prompt, pjump);
  bindFollow(out, ojump);
  const btn = col.querySelector(".live-expand");
  btn.addEventListener("click", () => {
    const open = !prompt.classList.contains("expanded");
    prompt.classList.toggle("expanded", open);
    btn.setAttribute("aria-expanded", open ? "true" : "false");
    btn.textContent = open ? "Show latest message" : "Show full prompt";
    const entry = liveCols.get(name);
    if (entry && entry.last) updateLiveCol(entry, entry.last, true);
  });
  return {
    col: col,
    node: col.querySelector(".live-node"),
    model: col.querySelector(".live-model"),
    slot: col.querySelector(".live-slot"),
    task: col.querySelector(".live-task"),
    step: col.querySelector(".live-step"),
    round: col.querySelector(".live-round"),
    elapsed: col.querySelector(".live-elapsed"),
    rate: col.querySelector(".live-rate"),
    done: col.querySelector(".live-done"),
    sub: col.querySelector(".live-pane-sub"),
    prompt: prompt,
    pjump: pjump,
    out: out,
    outPre: out.querySelector("pre"),
    ojump: ojump,
    last: null,
  };
}

function updateLiveCol(e, s, force) {
  e.last = s;
  // Issue #50: the node badge; remote nodes get the distinct worker style.
  const node = s.node || "local";
  setText(e.node, node);
  e.node.classList.toggle("live-node-worker", node !== "local");
  setText(e.model, s.model || "-");
  setText(e.slot, s.slot);
  setText(e.task, s.task ? "task " + s.task : "no task");
  let step = "";
  if (s.step !== null && s.step !== undefined) {
    step = "step " + s.step + (s.steps_declared ? "/" + s.steps_declared : "");
  }
  setText(e.step, step);
  e.step.hidden = !step;
  const round = s.round > 0 ? "round " + s.round : "";
  setText(e.round, round);
  e.round.hidden = !round;
  setText(e.elapsed, (num(s.elapsed_ms, 0) / 1000).toFixed(1) + "s");
  const processing = s.phase === "processing";
  setText(e.rate, processing ? "processing prompt..." : num(s.tok_per_s, 0).toFixed(1) + " tok/s");
  e.done.hidden = !s.done;

  const expanded = e.prompt.classList.contains("expanded");
  setText(e.sub, expanded ? "full prompt" : "latest message");
  const promptText = expanded ? (s.prompt || s.prompt_preview || "") : (s.prompt_preview || "");
  if (force) e.prompt.__lfakText = undefined;
  if (force) e.prompt.textContent = "";
  updateFeed(e.prompt, e.prompt, e.pjump, promptText);

  let output = s.output || "";
  if (!output && processing) output = "";
  updateFeed(e.out, e.outPre, e.ojump, output);
  let wait = e.out.querySelector(".live-wait");
  if (!s.output && processing) {
    if (!wait) {
      wait = document.createElement("div");
      wait.className = "muted live-wait";
      wait.textContent = "processing prompt...";
      e.out.appendChild(wait);
    }
  } else if (wait) {
    wait.remove();
  }
}
async function refresh() {
  const [health, slots, queue, nodes, usage, live, resources] = await Promise.all([
    getJSON("/health"),
    getJSON("/admin/slots"),
    getJSON("/admin/queue"),
    getJSON("/admin/nodes"),
    getJSON("/admin/usage"),
    getJSON("/admin/live"),
    getJSON("/admin/resources"),
  ]);
  // Issue #51: populate slotNodeMap and lastNodesList before Health, Queue,
  // and History render their per-node rollups and badges.
  renderSlots(slots, (queue && queue.reserve_waiting) || [], resources);
  renderNodes(
    nodes && nodes.__error === undefined ? (nodes.host || null) : null,
    nodes && nodes.__error === undefined ? nodes.nodes : null,
  );
  renderHealth(health);
  renderQueue(queue);
  renderUsage(usage);
  renderLive(live);
}

function initToken() {
  const saved = localStorage.getItem(TOKEN_KEY);
  if (saved) $("token").value = saved;
  $("save").addEventListener("click", () => {
    const v = $("token").value.trim();
    if (v) localStorage.setItem(TOKEN_KEY, v);
    else localStorage.removeItem(TOKEN_KEY);
    refresh();
    if (ws) { const s = ws; ws = null; try { s.close(); } catch (e) {} }
    connect();
  });
}

// Issue #33: run a discovery pass on demand. The button stays disabled while
// the pass runs; the result (added/overridden counts, failed probes) or the
// error goes in the compact status span next to the button.
async function initDiscover() {
  const btn = $("nodes-discover"), msg = $("nodes-discover-msg");
  if (!btn) return;
  btn.addEventListener("click", async () => {
    btn.disabled = true;
    msg.className = "muted";
    msg.textContent = "discovering...";
    try {
      const r = await fetch("/admin/nodes/discover", {
        method: "POST",
        headers: authHeaders(),
      });
      const j = await r.json().catch(() => ({}));
      if (!r.ok) {
        msg.className = "err";
        const em = j.error && j.error.message ? j.error.message : r.status;
        msg.textContent = "discovery failed (" + em + ")";
      } else {
        const d = j.discovery || {};
        const added = (d.added || []).length;
        const overridden = (d.overridden || []).length;
        const failedSeeds = (j.seeds || []).filter((s) => s.ok === false).length;
        msg.textContent = "added " + added + ", overridden " + overridden +
          (failedSeeds ? ", " + failedSeeds + " probe(s) failed" : "");
      }
    } catch (e) {
      msg.className = "err";
      msg.textContent = "discovery failed (" + String(e && e.message || e) + ")";
    }
    btn.disabled = false;
    refresh();
  });
}

// Live updates: WebSocket first, 2-second polling as the fallback.
let pollTimer = null;
let ws = null;
let retryMs = 1000;
let retryTimer = null;
let lastMsg = 0;
let watchdog = null;

function startPolling() {
  if (pollTimer === null && !document.hidden) pollTimer = setInterval(refresh, 2000);
}
function stopPolling() {
  if (pollTimer !== null) { clearInterval(pollTimer); pollTimer = null; }
}
function applySnapshot(m) {
  const qObj = Object.assign({}, m.queue || {});
  // Issue #51: Rust WS snapshots place holds and task_queue at the top level.
  if (qObj.holds === undefined && m.holds !== undefined) qObj.holds = m.holds;
  if (qObj.task_queue === undefined && m.task_queue !== undefined) qObj.task_queue = m.task_queue;
  renderSlots(m.slots || {}, qObj.reserve_waiting || [], m.resources);
  renderNodes(m.host || null, m.nodes || []);
  renderHealth(m.health || {});
  renderQueue(qObj);
  renderUsage(m.usage || {});
  renderLive(m.live);
}
function scheduleReconnect() {
  if (retryTimer !== null || document.hidden) return;
  retryTimer = setTimeout(() => { retryTimer = null; connect(); }, retryMs);
  retryMs = Math.min(retryMs * 2, 30000);
}
function connect() {
  if (!window.WebSocket || document.hidden) { startPolling(); return; }
  if (ws && (ws.readyState === 0 || ws.readyState === 1)) return;
  let sock;
  try {
    const proto = location.protocol === "https:" ? "wss://" : "ws://";
    sock = new WebSocket(proto + location.host + "/dashboard/ws");
  } catch (e) {
    startPolling();
    scheduleReconnect();
    return;
  }
  ws = sock;
  sock.onopen = () => {
    const t = localStorage.getItem(TOKEN_KEY);
    if (t) sock.send(JSON.stringify({ token: t }));
    lastMsg = Date.now();
  };
  sock.onmessage = (ev) => {
    lastMsg = Date.now();
    let m;
    try { m = JSON.parse(ev.data); } catch (e) { return; }
    if (m.type === "snapshot") {
      retryMs = 1000;
      stopPolling();
      applySnapshot(m);
      historyTick(false);
    } else if (m.type === "live") {
      renderLive(m);
    } else if (m.type === "error") {
      sock.close();
    }
  };
  sock.onclose = () => {
    if (ws !== sock) return;
    ws = null;
    startPolling();
    scheduleReconnect();
  };
  sock.onerror = () => { try { sock.close(); } catch (e) {} };
}
if (watchdog === null) {
  watchdog = setInterval(() => {
    if (ws && ws.readyState === 1 && Date.now() - lastMsg > 45000) ws.close();
  }, 15000);
}
document.addEventListener("visibilitychange", () => {
  if (document.hidden) {
    stopPolling();
    if (retryTimer !== null) { clearTimeout(retryTimer); retryTimer = null; }
    if (ws) { const s = ws; ws = null; try { s.close(); } catch (e) {} }
  } else {
    refresh();
    connect();
  }
});

// ---- History graphs (plain SVG, no libraries) ----
const ALL_RANGES = ["1m", "5m", "15m", "30m", "1h", "24h", "7d", "30d"];
const RANGE_KEY = "locaility_dash_range";
const VISIBLE_KEY = "locaility_dash_visible_ranges";
const COLORS = ["#3fb950", "#f0883e", "#58a6ff", "#d2a8ff", "#f85149"];
const histCache = new Map();
let curRange = localStorage.getItem(RANGE_KEY) || "1h";
if (!ALL_RANGES.includes(curRange)) curRange = "1h";
let visibleRanges = (() => {
  try { const v = JSON.parse(localStorage.getItem(VISIBLE_KEY) || "null"); if (Array.isArray(v) && v.length) return ALL_RANGES.filter(r => v.includes(r)); } catch (e) {}
  return ALL_RANGES.slice();
})();
if (!visibleRanges.includes(curRange)) curRange = visibleRanges[visibleRanges.length - 1];
let histDirty = false;
let histFrame = 0;
let lastHistFetch = 0;

function fmtTime(t, range) {
  const d = new Date(t * 1000);
  const p = (n) => String(n).padStart(2, "0");
  if (range === "7d" || range === "30d") return (d.getMonth() + 1) + "/" + d.getDate();
  if (range === "24h") return p(d.getHours()) + ":" + p(d.getMinutes());
  return p(d.getHours()) + ":" + p(d.getMinutes()) + ":" + p(d.getSeconds());
}
function fmtNum(v) {
  if (v === null || v === undefined) return "-";
  const a = Math.abs(v);
  if (a >= 1e6) return (v / 1e6).toFixed(1) + "M";
  if (a >= 1e3) return (v / 1e3).toFixed(1) + "k";
  return (Math.round(v * 10) / 10).toString();
}
function emptyChart(id, msg) { setHTMLIfChanged($(id), '<div class="empty">' + esc(msg) + "</div>"); }

// series: [{name, color, values, kind: "line"|"bar"|"stack"}], dashed: [{value, color, label}]
// unit: optional string appended to the top Y label (units otherwise stay in the legend; plain numbers).
function drawChart(id, t, range, series, dashed, unit) {
  const el = $(id);
  // Draw at the container's real pixel width so 1 SVG unit = 1 CSS px and text never shrinks.
  const W = Math.max(240, el.clientWidth || 600);
  const PLOT_H = 240, R = 10, T = 10, B = 30;
  const H = T + PLOT_H + B;
  const n = t.length;
  let max = 0;
  for (const s of series) for (let i = 0; i < n; i++) {
    const v = s.kind === "stack" ? null : s.values[i];
    if (v !== null && v !== undefined && v > max) max = v;
  }
  if (series.some(s => s.kind === "stack")) {
    for (let i = 0; i < n; i++) {
      let sum = 0;
      for (const s of series) if (s.kind === "stack") sum += s.values[i] || 0;
      if (sum > max) max = sum;
    }
  }
  for (const d of dashed || []) {
    if (d.value === null || d.value === undefined || d.total === undefined || d.total === null) continue;
    const lvl = Math.max(0, d.total - d.value);
    if (lvl > max) max = lvl;
  }
  if (max <= 0) max = 1;
  max *= 1.1;
  const L = Math.max(46, Math.ceil(fmtNum(max).length * 7.5) + 14);
  const x = (i) => L + (n <= 1 ? (W - L - R) / 2 : ((i + 0.5) * (W - L - R)) / n);
  const y = (v) => T + PLOT_H * (1 - v / max);
  let out = '<svg width="' + W + '" height="' + H + '" viewBox="0 0 ' + W + " " + H + '" role="img">';
  // Y axis: 5 gridlines with readable values (top label carries the unit when given).
  const YT = 4;
  for (let g = 0; g <= YT; g++) {
    const v = (max * g) / YT, yy = y(v).toFixed(1);
    out += '<line x1="' + L + '" x2="' + (W - R) + '" y1="' + yy + '" y2="' + yy + '" stroke="#21262d"/>';
    const lab = g === YT && unit ? fmtNum(v) + " " + unit : fmtNum(v);
    out += '<text x="' + (L - 6) + '" y="' + (Number(yy) + 4) + '" fill="#8b949e" font-size="12" text-anchor="end">' + esc(lab) + "</text>";
  }
  const stacks = series.filter(s => s.kind === "stack");
  if (stacks.length) {
    const bw = Math.max(2, ((W - L - R) / Math.max(n, 1)) * 0.8);
    const base = new Array(n).fill(0);
    for (const s of stacks) {
      let d = "";
      for (let i = 0; i < n; i++) {
        const v = s.values[i] || 0;
        if (v <= 0) continue;
        const y0 = y(base[i]), y1 = y(base[i] + v);
        d += "M" + (x(i) - bw / 2).toFixed(1) + " " + y0.toFixed(1) + "h" + bw.toFixed(1) + "V" + y1.toFixed(1) + "h" + (-bw).toFixed(1) + "Z";
        base[i] += v;
      }
      out += '<path d="' + d + '" fill="' + s.color + '" opacity="0.9"/>';
    }
  }
  for (const s of series) {
    if (s.kind === "stack") continue;
    // Connect consecutive non-null points, bridging gaps, so sparse samples still form a line.
    let d = "", pen = false, lastI = -1;
    for (let i = 0; i < n; i++) {
      const v = s.values[i];
      if (v === null || v === undefined) continue;
      d += (pen ? "L" : "M") + x(i).toFixed(1) + " " + y(v).toFixed(1);
      pen = true;
      lastI = i;
    }
    out += '<path d="' + d + '" fill="none" stroke="' + s.color + '" stroke-width="2" vector-effect="non-scaling-stroke"/>';
    // Visible marker on the latest non-null sample.
    if (lastI >= 0) {
      const v = s.values[lastI];
      out += '<circle cx="' + x(lastI).toFixed(1) + '" cy="' + y(v).toFixed(1) + '" r="3.5" fill="' + s.color + '"/>';
    }
    // Isolated samples (no non-null neighbor) would be invisible as a bare path; mark them too.
    for (let i = 0; i < n; i++) {
      const v = s.values[i];
      if (v === null || v === undefined || i === lastI) continue;
      const prev = i > 0 ? s.values[i - 1] : null, next = i < n - 1 ? s.values[i + 1] : null;
      if ((prev === null || prev === undefined) && (next === null || next === undefined)) {
        out += '<circle cx="' + x(i).toFixed(1) + '" cy="' + y(v).toFixed(1) + '" r="3.5" fill="' + s.color + '"/>';
      }
    }
  }
  for (const dl of dashed || []) {
    if (dl.value === null || dl.value === undefined || dl.total === undefined || dl.total === null) continue;
    const yy = y(Math.max(0, dl.total - dl.value)).toFixed(1);
    out += '<line x1="' + L + '" x2="' + (W - R) + '" y1="' + yy + '" y2="' + yy + '" stroke="' + dl.color + '" stroke-width="2" stroke-dasharray="5 4" vector-effect="non-scaling-stroke"/>';
  }
  // X axis: readable time labels spread across the axis, skipping any that would overlap.
  if (n) {
    // Evenly spaced time labels; drop any that would overlap the previous one.
    const plotW = W - L - R;
    const maxLabels = Math.max(2, Math.min(n, Math.floor(plotW / 95) + 1, 8));
    const placed = [];
    for (let k = 0; k < maxLabels; k++) {
      const i = maxLabels === 1 ? 0 : Math.round((k * (n - 1)) / (maxLabels - 1));
      const text = fmtTime(t[i], range);
      const tw = text.length * 7.3;
      let x0 = x(i) - tw / 2, anchor = "middle";
      if (k === 0) { x0 = x(i); anchor = "start"; }
      else if (k === maxLabels - 1) { x0 = x(i) - tw; anchor = "end"; }
      const x1 = x0 + tw;
      if (placed.length && x0 < placed[placed.length - 1].x1 + 12) {
        if (k === maxLabels - 1 && placed.length > 1) placed.pop();
        else continue;
      }
      placed.push({ x: x(i), text, anchor, x1 });
    }
    for (const lb of placed) {
      out += '<text x="' + lb.x.toFixed(1) + '" y="' + (H - 8) + '" fill="#8b949e" font-size="12" text-anchor="' + lb.anchor + '">' + esc(lb.text) + "</text>";
    }
  }
  out += "</svg>";
  setHTMLIfChanged($(id), out);
}
function legend(id, items) {
  setHTMLIfChanged($(id), items.map(it => '<span><i style="background:' + it[1] + '"></i>' + esc(it[0]) + "</span>").join(""));
}

// Issue #51: extracted so Queue updates can refresh live node badges on the
// Model performance table without waiting for the next history poll.
function renderModelsCard(models) {
  if (!models || !models.length) {
    lastHistoryModels = null;
    emptyChart("ch-models", "not enough data yet");
    return;
  }
  lastHistoryModels = models;
  const maxReq = Math.max(...models.map(m => m.requests), 1);
  setHTMLIfChanged($("ch-models"),
    '<table><thead><tr><th>model</th><th>node</th><th class="num">requests</th><th class="num">tok/s</th><th class="num">first token</th><th>use</th></tr></thead><tbody>' +
    models.map(m => "<tr><td>" + esc(m.model) + "</td><td>" + formatModelNodes(m.model) +
      '</td><td class="num">' + m.requests + '</td><td class="num">' + fmtNum(m.tok_s) +
      '</td><td class="num">' + (m.ttft_ms === null || m.ttft_ms === undefined ? "-" : fmtNum(m.ttft_ms) + " ms") +
      '</td><td><div style="background:' + COLORS[2] + ";height:8px;border-radius:2px;width:" + Math.round(100 * m.requests / maxReq) + '%"></div></td></tr>').join("") +
    "</tbody></table>");
}

function renderHistory(h) {
  if (!h || h.__error !== undefined) {
    lastHistoryModels = null;
    for (const id of ["ch-share", "ch-effort", "ch-models", "ch-load", "ch-savings"]) emptyChart(id, "history unavailable");
    return;
  }
  const range = h.range, t = h.t || [];
  if (!h.enough) {
    lastHistoryModels = null;
    for (const id of ["ch-share", "ch-models", "ch-load", "ch-savings"]) emptyChart(id, "not enough data yet");
  } else {
    const cs = h.cloud_share;
    legend("lg-share", [["local requests", COLORS[0]], ["cloud (skipped) requests", COLORS[1]]]);
    drawChart("ch-share", t, range, [
      { kind: "stack", color: COLORS[0], values: cs.local_requests },
      { kind: "stack", color: COLORS[1], values: cs.cloud_requests },
    ]);
    renderModelsCard(h.models || []);
    const r = h.resources, q = h.queue;
    legend("lg-load", loadLegendItems());
    drawChart("ch-load", t, range, [
      { color: COLORS[2], values: q.depth },
      { color: COLORS[0], values: r.ram_used_gib },
      { color: COLORS[3], values: r.vram_used_gib },
    ], [{ value: r.ram_reserve_gib, total: r.ram_total_gib, color: COLORS[4] }]);
    // Shared savings fields from the backend (issue #18); fall back to the
    // naive average-rate calc for older payloads that lack them.
    const sv = h.savings || {};
    const saved = sv.cloud_tokens_avoided || 0;
    const rates = h.rates || {};
    const usd = sv.est_cloud_saved_usd !== undefined && sv.est_cloud_saved_usd !== null
      ? sv.est_cloud_saved_usd
      : saved * ((rates.input_usd_per_1m || 0) + (rates.output_usd_per_1m || 0)) / 2 / 1e6;
    const est = sv.is_estimate ? " (estimate)" : "";
    setHTMLIfChanged($("ch-savings"), '<div class="stat">' + stat(fmtNum(saved), "cloud tokens avoided") + stat("$" + usd.toFixed(4), "est. cost avoided" + est) +
      stat(fmtNum(num(sv.new_prompt_tokens, 0)) + " new / " + fmtNum(num(sv.cached_prompt_tokens, 0)) + " cached", "prompt tokens") +
      stat(fmtNum(num(sv.cloud_tokens_in, 0) + num(sv.cloud_tokens_out, 0)), "recorded cloud tokens") + "</div>");
  }
  const ef = h.effort || {};
  if (!ef.tasks) emptyChart("ch-effort", "not enough data yet (no task effort recorded)");
  else setHTMLIfChanged($("ch-effort"), '<div class="stat">' + stat(ef.tasks, "tasks") + stat(fmtNum(ef.avg_rounds), "avg rounds") +
    stat(ef.clean_first_pass_pct === null ? "-" : fmtNum(ef.clean_first_pass_pct) + "%", "clean first pass") +
    stat(fmtNum(ef.avg_tokens), "avg tokens") + stat(ef.avg_wall_ms === null ? "-" : fmtNum(ef.avg_wall_ms / 1000) + "s", "avg wall time") + "</div>");
}

function scheduleHistoryDraw() {
  if (histFrame || document.hidden) { histDirty = true; return; }
  histFrame = requestAnimationFrame(() => {
    histFrame = 0;
    histDirty = false;
    renderHistory(histCache.get(curRange));
  });
}
async function loadHistory(range, force) {
  const cached = histCache.get(range);
  if (cached && range === curRange) scheduleHistoryDraw();
  if (cached && !force && Date.now() - (cached.__at || 0) < 5000) return;
  const h = await getJSON("/admin/history?range=" + encodeURIComponent(range));
  h.__at = Date.now();
  histCache.set(range, h);
  if (range === curRange) scheduleHistoryDraw();
}
function renderRangeButtons() {
  const seg = $("ranges");
  seg.innerHTML = "";
  for (const r of visibleRanges) {
    const b = document.createElement("button");
    b.type = "button";
    b.textContent = r;
    b.setAttribute("aria-pressed", r === curRange ? "true" : "false");
    b.addEventListener("click", () => {
      curRange = r;
      localStorage.setItem(RANGE_KEY, r);
      renderRangeButtons();
      scheduleHistoryDraw();
      loadHistory(r, false);
    });
    seg.appendChild(b);
  }
  const opts = $("rangeopts");
  opts.innerHTML = "";
  for (const r of ALL_RANGES) {
    const lab = document.createElement("label");
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = visibleRanges.includes(r);
    cb.addEventListener("change", () => {
      const next = ALL_RANGES.filter(x => x === r ? cb.checked : visibleRanges.includes(x));
      if (!next.length) { cb.checked = true; return; }
      visibleRanges = next;
      localStorage.setItem(VISIBLE_KEY, JSON.stringify(visibleRanges));
      if (!visibleRanges.includes(curRange)) {
        curRange = visibleRanges[visibleRanges.length - 1];
        localStorage.setItem(RANGE_KEY, curRange);
        loadHistory(curRange, false);
      }
      renderRangeButtons();
      scheduleHistoryDraw();
    });
    lab.appendChild(cb);
    lab.appendChild(document.createTextNode(" " + r));
    opts.appendChild(lab);
  }
}
function historyTick(force) {
  if (document.hidden) return;
  if (!force && Date.now() - lastHistFetch < 10000) return;
  lastHistFetch = Date.now();
  loadHistory(curRange, true);
}
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) { if (histDirty) scheduleHistoryDraw(); historyTick(true); monitorTick(true); energyTick(true); }
});
renderRangeButtons();
historyTick(true);
setInterval(() => historyTick(false), 10000);

// ---- Usage Monitor (issue #23): periodic resource samples plus OOM/crash
// events. Clicking an event pins the forensics window around it; "follow
// latest" returns to tracking the newest event.
let monitorSelectedTs = null;
let lastMonitorFetch = 0;

function fmtMon(v, unit, digits) {
  if (v === null || v === undefined) return "-";
  return Number(v).toFixed(digits === undefined ? 1 : digits) + (unit || "");
}

function renderMonitor(m) {
  if (m.__error !== undefined) {
    setHTMLIfChanged($("monitor-stats"), '<span class="muted">unavailable</span>');
    return;
  }
  const s = m.latest_sample;
  if (!s) {
    setHTMLIfChanged($("monitor-stats"), '<span class="muted">no samples yet</span>');
    setHTMLIfChanged($("monitor-procs"), "");
    setHTMLIfChanged($("monitor-events"), "");
    setHTMLIfChanged($("monitor-forensics"), "");
    return;
  }
  setHTMLIfChanged($("monitor-stats"),
    stat(fmtMon(s.cpu_pct, "%", 0), "cpu") +
    stat(fmtMon(s.ram_used_gib) + " / " + fmtMon(s.ram_total_gib), "ram GiB") +
    stat(fmtMon(s.swap_used_gib), "swap GiB") +
    stat(fmtMon(s.vram_used_gib) + " / " + fmtMon(s.vram_total_gib), "vram GiB") +
    stat(fmtMon(s.gpu_util_pct, "%", 0), "gpu util") +
    stat(fmtMon(s.gpu_power_w, " W", 0), "gpu power"));
  const procs = (s.top_procs || []).map((p) =>
    "<tr><td>" + esc(p.name) + '</td><td class="num">' + num(p.pid, "-") +
    '</td><td class="num">' + fmtMon(p.rss_mib, "", 0) + " MiB</td></tr>").join("");
  setHTMLIfChanged($("monitor-procs"), procs
    ? '<table><thead><tr><th>top processes</th><th class="num">pid</th><th class="num">rss</th></tr></thead><tbody>' + procs + "</tbody></table>"
    : "");
  const evs = (m.events || []).map((e) =>
    '<tr><td><button type="button" class="mon-event" data-ts="' + e.ts + '">' + fmtTime(e.ts, "1h") + "</button></td>" +
    "<td>" + esc(e.kind) + "</td><td>" + esc(e.process || "-") + (e.pid ? " (" + e.pid + ")" : "") + "</td>" +
    '<td class="muted">' + esc(e.summary) + "</td></tr>").join("");
  setHTMLIfChanged($("monitor-events"),
    '<table><thead><tr><th>recent events</th><th>kind</th><th>process</th><th>summary</th></tr></thead><tbody>' +
    (evs || '<tr><td colspan="4" class="muted">no events recorded</td></tr>') + "</tbody></table>");
  const w = m.window || {};
  const rows = (w.samples || []).slice(-30).map((x) =>
    "<tr><td>" + fmtTime(x.ts, "1h") + '</td><td class="num">' + fmtMon(x.cpu_pct, "%", 0) +
    '</td><td class="num">' + fmtMon(x.ram_used_gib) + '</td><td class="num">' + fmtMon(x.vram_used_gib) +
    '</td><td class="num">' + fmtMon(x.gpu_power_w, " W", 0) + "</td></tr>").join("");
  const peak = w.peak || {};
  const summary = "window " + fmtTime(w.from, "1h") + " - " + fmtTime(w.to, "1h") +
    " | peaks: ram " + fmtMon(peak.max_ram_used_gib) + " GiB, swap " + fmtMon(peak.max_swap_used_gib) +
    " GiB, vram " + fmtMon(peak.max_vram_used_gib) + " GiB, cpu " + fmtMon(peak.max_cpu_pct, "%", 0) +
    ", gpu " + fmtMon(peak.max_gpu_power_w, " W", 0);
  setHTMLIfChanged($("monitor-forensics"),
    '<div class="mon-summary muted">' + esc(summary) + "</div>" +
    '<div class="mon-scroll"><table><thead><tr><th>time</th><th class="num">cpu</th><th class="num">ram GiB</th><th class="num">vram GiB</th><th class="num">gpu</th></tr></thead><tbody>' +
    (rows || '<tr><td colspan="5" class="muted">no samples in window</td></tr>') + "</tbody></table></div>" +
    (monitorSelectedTs === null ? "" :
      '<p><button type="button" class="mon-latest">follow latest event</button></p>'));
}

function monitorTick(force) {
  if (document.hidden) return;
  if (!force && Date.now() - lastMonitorFetch < 5000) return;
  lastMonitorFetch = Date.now();
  const q = monitorSelectedTs === null ? "" : "?around=" + monitorSelectedTs;
  getJSON("/admin/monitor" + q).then(renderMonitor);
}

// Events render dynamically, so clicks are delegated on the document.
document.addEventListener("click", (ev) => {
  const t = ev.target;
  if (!t.closest) return;
  const btn = t.closest(".mon-event");
  if (btn) {
    monitorSelectedTs = Number(btn.getAttribute("data-ts"));
    monitorTick(true);
    return;
  }
  if (t.closest(".mon-latest")) {
    monitorSelectedTs = null;
    monitorTick(true);
  }
});
monitorTick(true);
setInterval(() => monitorTick(false), 5000);

// ---- Energy (issue #24): power draw, generation input, and surplus hints.
// Polls only while the tab is visible, at most every 10 s. The range buttons
// pick which summary window the kWh/cost stats describe.
const ENERGY_RANGES = ["today", "24h", "7d", "30d"];
const ENERGY_RANGE_KEY = "locaility.energy.range";
let curEnergyRange = localStorage.getItem(ENERGY_RANGE_KEY) || "today";
if (ENERGY_RANGES.indexOf(curEnergyRange) < 0) curEnergyRange = "today";
let lastEnergyFetch = 0;

function renderEnergyRanges() {
  const seg = $("energy-ranges");
  seg.innerHTML = "";
  for (const r of ENERGY_RANGES) {
    const b = document.createElement("button");
    b.type = "button";
    b.textContent = r;
    b.setAttribute("aria-pressed", r === curEnergyRange ? "true" : "false");
    b.addEventListener("click", () => {
      curEnergyRange = r;
      try { localStorage.setItem(ENERGY_RANGE_KEY, r); } catch (e) {}
      renderEnergyRanges();
      energyTick(true);
    });
    seg.appendChild(b);
  }
}

function energyKwh(v) {
  if (v === null || v === undefined) return "-";
  return Number(v).toFixed(3) + " kWh";
}

function renderEnergy(e) {
  if (e.__error !== undefined) {
    setHTMLIfChanged($("energy-stats"), '<span class="muted">unavailable</span>');
    setHTMLIfChanged($("energy-hint"), "");
    return;
  }
  const l = e.latest || {};
  const s = e.summary || {};
  const cfg = e.config || {};
  const cur = cfg.currency || "USD";
  const range = e.summary ? e.summary.range : curEnergyRange;
  setHTMLIfChanged($("energy-stats"),
    stat(fmtMon(l.gpu_w, " W", 0), "gpu now") +
    stat(fmtMon(l.cpu_w, " W", 0), l.cpu_estimated ? "cpu now (estimated)" : "cpu now") +
    stat(fmtMon(l.total_w, " W", 0), "total now") +
    stat(fmtMon(l.generation_w, " W", 0), "generation now") +
    stat(fmtMon(l.net_w, " W", 0), "net now") +
    stat(energyKwh(s.total_kwh), "kWh " + range) +
    (s.cost === null || s.cost === undefined ? ""
      : stat(Number(s.cost).toFixed(2) + " " + cur, "cost " + range)));
  const h = e.hint || {};
  let hint = h.hint || "";
  if (h.defer_heavy_jobs) hint += " (app guard: defer heavy jobs)";
  setHTMLIfChanged($("energy-hint"), hint ? esc(hint) : "");
}

function energyTick(force) {
  if (document.hidden) return;
  if (!force && Date.now() - lastEnergyFetch < 10000) return;
  lastEnergyFetch = Date.now();
  getJSON("/admin/energy?range=" + encodeURIComponent(curEnergyRange)).then(renderEnergy);
}

renderEnergyRanges();
energyTick(true);
setInterval(() => energyTick(false), 10000);

// Redraw charts when their container width actually changes (rAF-debounced,
// skipped while the tab is hidden). ResizeObserver, with window resize fallback.
const CHART_IDS = ["ch-share", "ch-effort", "ch-models", "ch-load", "ch-savings"];
const chartWidths = new Map();
for (const id of CHART_IDS) { const el = $(id); if (el) chartWidths.set(id, el.clientWidth); }
let resizeFrame = 0;
function scheduleChartResize() {
  if (resizeFrame || document.hidden) return;
  resizeFrame = requestAnimationFrame(() => {
    resizeFrame = 0;
    if (document.hidden) return;
    let changed = false;
    for (const id of CHART_IDS) {
      const el = $(id);
      if (!el) continue;
      const w = el.clientWidth;
      if (chartWidths.get(id) !== w) { chartWidths.set(id, w); changed = true; }
    }
    if (changed) renderHistory(histCache.get(curRange));
  });
}
if (typeof ResizeObserver !== "undefined") {
  const chartRO = new ResizeObserver(scheduleChartResize);
  for (const id of CHART_IDS) { const el = $(id); if (el) chartRO.observe(el); }
} else {
  window.addEventListener("resize", scheduleChartResize);
}


// ---- Card layout, groups, and collapse (drag to rearrange) ----
// Native HTML5 drag and drop from a handle in each card or group header. Cards
// move as nodes, so their content, scroll position, and collapse state survive.
// Issue #42: cards can also live inside generic collapsible groups. The group
// model persists in GROUPS_KEY and is restored on load; Reset layout returns
// everything to the defaults.
const LAYOUT_KEY = "locaility.dashboard.layout";
const CHART_ORDER_KEY = "locaility.dashboard.chartlayout";
const GROUPS_KEY = "locaility.dashboard.groups";
const DEFAULT_ORDER = ["health", "savings", "usage", "live", "slots", "queue", "nodes", "models", "monitor", "energy", "history"];
const DEFAULT_CHARTS = ["share", "effort", "load"];

const dash = $("dash");
const groups = new Map(); // group id -> { id, el, body, titleEl, countEl, emptyEl }
let dragEl = null;
let groupSeq = 0;

function readOrder(key) {
  try { const v = JSON.parse(localStorage.getItem(key) || "null"); return Array.isArray(v) ? v : null; } catch (e) { return null; }
}
function saveOrder(key, container) {
  const ids = [...container.children].map(el => el.dataset.sectionId).filter(Boolean);
  try { localStorage.setItem(key, JSON.stringify(ids)); } catch (e) {}
}
function applyOrder(container, order) {
  if (!container || !order) return;
  const map = new Map();
  for (const el of container.children) if (el.dataset.sectionId) map.set(el.dataset.sectionId, el);
  const ids = order.filter(id => map.has(id));
  for (const id of map.keys()) if (!ids.includes(id)) ids.push(id);
  for (const id of ids) container.appendChild(map.get(id));
  // Issue #49: the new-group drop placeholder has no section id, so keep it
  // pinned as the last child after any reorder.
  const tail = container.querySelector(":scope > #new-group-drop");
  if (tail) container.appendChild(tail);
}

function findCard(id) { return dash.querySelector('[data-section-id="' + id + '"]'); }
function groupSection(id) { return dash.querySelector('[data-group-id="' + id + '"]'); }
function groupBody(id) {
  const sec = groupSection(id);
  return sec ? sec.querySelector(":scope > .group-body") : null;
}
// The group a card currently belongs to ("", i.e. top level, when ungrouped).
function groupOf(el) {
  let p = el.parentElement;
  while (p && p !== dash) {
    if (p.classList && p.classList.contains("group-body")) return p.dataset.dropGroup || "";
    p = p.parentElement;
  }
  return "";
}
function childIds(container) {
  return [...container.children].map(el => el.dataset.sectionId).filter(Boolean);
}

// Persist the whole layout: top-level order (cards and groups), each group's
// title and member cards, plus the legacy per-container order keys so older
// saved layouts keep working.
function saveGroups() {
  const order = [];
  const gs = [];
  for (const el of dash.children) {
    const sid = el.dataset.sectionId;
    if (sid) order.push(sid);
    const gid = el.dataset.groupId;
    if (gid) {
      const g = groups.get(gid);
      const body = el.querySelector(":scope > .group-body");
      gs.push({ id: gid, title: g ? g.titleEl.textContent.trim() : "Group", cards: body ? childIds(body) : [] });
    }
  }
  try { localStorage.setItem(GROUPS_KEY, JSON.stringify({ groups: gs, order: order })); } catch (e) {}
  saveOrder(LAYOUT_KEY, dash);
  const hb = groupBody("history");
  if (hb) saveOrder(CHART_ORDER_KEY, hb);
}
// Any layout mutation funnels through persist(): save, refresh counts, then
// redraw charts at their new widths.
function persist() {
  saveGroups();
  refreshGroupUi();
  scheduleChartResize();
}

function clearDropTargets() {
  for (const el of document.querySelectorAll(".drop-target")) el.classList.remove("drop-target");
}

function isGroupEl(el) {
  return Boolean(el && el.dataset && el.dataset.groupId);
}

// Keyboard reorder within the current container (arrow keys on the handle).
function moveItem(el, dir) {
  const parent = el.parentElement;
  if (!parent) return;
  const sibs = [...parent.children].filter(x => x.dataset && x.dataset.sectionId);
  const i = sibs.indexOf(el);
  const j = i + dir;
  if (j < 0 || j >= sibs.length) return;
  if (dir < 0) parent.insertBefore(el, sibs[j]);
  else parent.insertBefore(sibs[j], el);
  const h = el.querySelector(":scope > .card-head .drag-handle, :scope > .gbar .drag-handle");
  if (h) h.focus();
  persist();
}

// Issue #49: Shift+Arrow moves a card across groups from the keyboard.
// Shift+ArrowDown moves into the next group (wrapping to the first); a
// top-level card enters the next group after its position. Shift+ArrowUp
// moves into the previous group; out of the first group it ungroups the card
// onto #dash at the group's position.
function groupEls() {
  return [...dash.children].filter(isGroupEl)
    .map(el => groups.get(el.dataset.groupId))
    .filter(Boolean);
}

function moveCardGroup(card, dir) {
  const gs = groupEls();
  if (!gs.length) return;
  const cur = groupOf(card);
  let target = null;
  let ungroup = false;
  if (dir > 0) {
    if (cur) {
      const i = gs.findIndex(g => g.id === cur);
      target = gs[(i + 1) % gs.length];
    } else {
      const kids = [...dash.children];
      const ci = kids.indexOf(card);
      const gi = gs.findIndex(g => kids.indexOf(g.el) > ci);
      target = gs[gi < 0 ? 0 : gi];
    }
  } else if (cur) {
    const i = gs.findIndex(g => g.id === cur);
    if (i > 0) target = gs[i - 1];
    else ungroup = true;
  }
  if (ungroup) dash.insertBefore(card, gs[0].el);
  else if (target) target.body.appendChild(card);
  else return;
  const h = card.querySelector(":scope > .card-head .drag-handle, :scope > .gbar .drag-handle");
  if (h) h.focus();
  persist();
}

function refreshGroupUi() {
  for (const g of groups.values()) {
    const n = [...g.body.children].filter(el => el.classList && el.classList.contains("card")).length;
    g.countEl.textContent = String(n);
    g.countEl.classList.toggle("empty", n === 0);
    g.emptyEl.hidden = n > 0;
  }
  const tail = dash.querySelector(":scope > #new-group-drop");
  if (tail && dash.lastChild !== tail) dash.appendChild(tail);
}

// Issue #49: the whole card/group header is the drag surface. Interactive
// children (buttons other than the grip, inputs, selects, links, editable
// text) never start a drag, so Collapse, Rename, Discover, and the rename
// input keep working while dragging from the grip or header always works.
const DRAG_BLOCK_SELECTOR = "button, input, select, textarea, a, [contenteditable]";

function isDragBlocked(target) {
  if (!target || !target.closest) return false;
  if (target.closest(".drag-handle")) return false;
  return Boolean(target.closest(DRAG_BLOCK_SELECTOR));
}

function bindHeaderDrag(header, node, id) {
  header.draggable = true;
  header.addEventListener("pointerdown", (ev) => {
    header.draggable = !isDragBlocked(ev.target);
  });
  header.addEventListener("pointerup", () => { header.draggable = true; });
  header.addEventListener("pointercancel", () => { header.draggable = true; });
  header.addEventListener("dragstart", (ev) => {
    if (isDragBlocked(ev.target)) { ev.preventDefault(); return; }
    if (dragEl && dragEl !== node) dragEl.classList.remove("dragging");
    dragEl = node;
    node.classList.add("dragging");
    ev.dataTransfer.effectAllowed = "move";
    try { ev.dataTransfer.setData("text/plain", id); } catch (e) {}
    if (ev.dataTransfer.setDragImage) ev.dataTransfer.setDragImage(node, 20, 20);
  });
  header.addEventListener("dragend", () => {
    header.draggable = true;
    node.classList.remove("dragging");
    clearDropTargets();
    dragEl = null;
  });
}

// ---- Groups (issue #42): generic collapsible card groups ----
// A group is a top-level #dash item: a header bar (grip, title, card
// count, rename, delete, collapse) plus a .group-body grid holding its member
// cards. Groups are created, renamed, deleted, and reordered like any card.
function nextGroupId() {
  groupSeq += 1;
  return "group-" + Date.now().toString(36) + "-" + groupSeq;
}

function registerGroupElement(sec) {
  const id = sec.dataset.groupId;
  const bar = sec.querySelector(":scope > .gbar");
  const body = sec.querySelector(":scope > .group-body");
  if (!id || !bar || !body) return null;
  let handle = bar.querySelector(".drag-handle");
  if (!handle) {
    handle = document.createElement("button");
    handle.type = "button";
    handle.className = "drag-handle";
    handle.title = "Drag the header to move this group, or use arrow up and arrow down";
    handle.setAttribute("aria-label", "Move " + id + " group. Arrow keys reorder; groups never nest.");
    handle.textContent = "\u2630";
    bar.insertBefore(handle, bar.firstChild);
  }
  const titleEl = bar.querySelector(".group-title");
  const countEl = bar.querySelector(".group-count");
  const renameBtn = bar.querySelector(".group-rename");
  const deleteBtn = bar.querySelector(".group-delete");
  const collapseBtn = bar.querySelector(".collapse");
  let emptyEl = body.querySelector(":scope > .group-empty");
  if (!emptyEl) {
    emptyEl = document.createElement("div");
    emptyEl.className = "group-empty muted";
    emptyEl.textContent = "Drop cards here";
    body.appendChild(emptyEl);
  }
  const g = { id: id, el: sec, body: body, titleEl: titleEl, countEl: countEl, emptyEl: emptyEl };
  groups.set(id, g);
  bindHeaderDrag(bar, sec, id);
  bindGroupHandle(g);
  bindGroupDrop(g);
  if (renameBtn) {
    renameBtn.addEventListener("mousedown", (ev) => { if (!g.titleEl.parentElement) ev.preventDefault(); });
    renameBtn.addEventListener("click", () => startRename(g));
  }
  if (deleteBtn) deleteBtn.addEventListener("click", () => deleteGroup(g.id));
  if (collapseBtn) bindCollapse(sec, collapseBtn, body);
  return g;
}

function buildGroup(id, title, opts) {
  opts = opts || {};
  const sec = document.createElement("section");
  sec.className = "card-group dash-full" + (opts.graphs ? " graphs" : "");
  sec.dataset.sectionId = id;
  sec.dataset.groupId = id;
  sec.dataset.default = "open";
  const bar = document.createElement("div");
  bar.className = "gbar group-head";
  const handle = document.createElement("button");
  handle.type = "button";
  handle.className = "drag-handle";
  handle.title = "Drag the header to move this group, or use arrow up and arrow down";
  handle.setAttribute("aria-label", "Move " + id + " group. Arrow keys reorder; groups never nest.");
  handle.textContent = "\u2630";
  const titleEl = document.createElement("h2");
  titleEl.className = "group-title";
  titleEl.textContent = title || "Group";
  const countEl = document.createElement("span");
  countEl.className = "pill empty group-count";
  countEl.textContent = "0";
  const renameBtn = document.createElement("button");
  renameBtn.type = "button";
  renameBtn.className = "head-action group-rename";
  renameBtn.title = "Rename this group";
  renameBtn.textContent = "Rename";
  const deleteBtn = document.createElement("button");
  deleteBtn.type = "button";
  deleteBtn.className = "head-action group-delete";
  deleteBtn.title = "Delete this group; its cards move back to the dashboard";
  deleteBtn.textContent = "Delete";
  const collapseBtn = document.createElement("button");
  collapseBtn.type = "button";
  collapseBtn.className = "collapse";
  collapseBtn.setAttribute("aria-expanded", "true");
  collapseBtn.innerHTML = '<span class="chevron" aria-hidden="true">&#9662;</span><span class="collapse-label">Collapse</span>';
  bar.append(handle, titleEl, countEl, renameBtn, deleteBtn, collapseBtn);
  const body = document.createElement("div");
  body.className = "card-body group-body" + (opts.graphs ? " grid charts" : "");
  body.id = "body-" + id;
  body.dataset.dropGroup = id;
  collapseBtn.setAttribute("aria-controls", body.id);
  const emptyEl = document.createElement("div");
  emptyEl.className = "group-empty muted";
  emptyEl.textContent = "Drop cards here";
  body.appendChild(emptyEl);
  sec.append(bar, body);
  if (opts.before && opts.before.parentElement === dash) dash.insertBefore(sec, opts.before);
  else dash.appendChild(sec);
  return registerGroupElement(sec);
}

// Keyboard: grip handles move the element. ArrowUp/ArrowDown reorder within
// the current container; Shift+ArrowDown/Shift+ArrowUp move a card into the
// next/previous group. Groups never nest, so the group handle uses plain
// arrows only; dragging happens on the whole header (bindHeaderDrag).
function bindGroupHandle(g) {
  const handle = g.el.querySelector(":scope > .gbar .drag-handle");
  handle.addEventListener("keydown", (ev) => {
    if (ev.key === "ArrowUp" || ev.key === "ArrowLeft") { ev.preventDefault(); moveItem(g.el, -1); }
    if (ev.key === "ArrowDown" || ev.key === "ArrowRight") { ev.preventDefault(); moveItem(g.el, 1); }
  });
}

function bindGroupDrop(g) {
  // Drop a card into the group body (even when empty) or onto the group header.
  g.body.addEventListener("dragover", (ev) => {
    if (!dragEl || isGroupEl(dragEl) || dragEl === g.el) return;
    ev.preventDefault();
    ev.stopPropagation();
    ev.dataTransfer.dropEffect = "move";
    g.body.classList.add("drop-target");
  });
  g.body.addEventListener("dragleave", (ev) => {
    if (ev.target === g.body) g.body.classList.remove("drop-target");
  });
  g.body.addEventListener("drop", (ev) => {
    g.body.classList.remove("drop-target");
    if (!dragEl || isGroupEl(dragEl)) return;
    ev.preventDefault();
    ev.stopPropagation();
    g.body.appendChild(dragEl);
    persist();
  });
  // Dropping onto the group section itself: a group reorders among #dash
  // children; a card moves into this group.
  g.el.addEventListener("dragover", (ev) => {
    if (!dragEl || dragEl === g.el) return;
    ev.preventDefault();
    ev.dataTransfer.dropEffect = "move";
    g.el.classList.add("drop-target");
  });
  g.el.addEventListener("dragleave", (ev) => {
    if (ev.target === g.el) g.el.classList.remove("drop-target");
  });
  g.el.addEventListener("drop", (ev) => {
    g.el.classList.remove("drop-target");
    if (!dragEl || dragEl === g.el) return;
    ev.preventDefault();
    ev.stopPropagation();
    if (isGroupEl(dragEl)) {
      const rect = g.el.getBoundingClientRect();
      const after = (ev.clientY - rect.top) > rect.height / 2;
      if (after) dash.insertBefore(dragEl, g.el.nextSibling);
      else dash.insertBefore(dragEl, g.el);
    } else {
      g.body.appendChild(dragEl);
    }
    persist();
  });
}

// Inline rename: Enter or blur saves, Escape cancels, empty keeps the old name.
function startRename(g) {
  if (!g.titleEl.parentElement) {
    const cur = g.el.querySelector(":scope > .gbar .group-rename-input");
    if (cur) cur.focus();
    return;
  }
  const input = document.createElement("input");
  input.type = "text";
  input.className = "group-rename-input";
  input.maxLength = 48;
  input.value = g.titleEl.textContent.trim();
  input.setAttribute("aria-label", "Group name");
  g.titleEl.replaceWith(input);
  input.focus();
  input.select();
  let done = false;
  function finish(save) {
    if (done) return;
    done = true;
    const val = input.value.trim();
    input.replaceWith(g.titleEl);
    if (save && val && val !== g.titleEl.textContent) {
      g.titleEl.textContent = val;
      persist();
    }
  }
  input.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") { ev.preventDefault(); finish(true); }
    else if (ev.key === "Escape") { ev.preventDefault(); finish(false); }
  });
  input.addEventListener("blur", () => finish(true));
}

function deleteGroup(gid) {
  const g = groups.get(gid);
  if (!g) return;
  for (const card of [...g.body.children]) {
    if (card.classList && card.classList.contains("card")) dash.insertBefore(card, g.el);
  }
  g.el.remove();
  groups.delete(gid);
  try {
    const c = JSON.parse(localStorage.getItem(COLLAPSE_KEY) || "{}") || {};
    if (c[gid] !== undefined) { delete c[gid]; localStorage.setItem(COLLAPSE_KEY, JSON.stringify(c)); }
  } catch (e) {}
  persist();
}

function bindCardControls(card) {
  const id = card.dataset.sectionId;
  const head = card.querySelector(":scope > .card-head");
  if (!head || !id) return;
  if (!head.querySelector(".drag-handle")) {
    const handle = document.createElement("button");
    handle.type = "button";
    handle.className = "drag-handle";
    handle.title = "Drag the header to move this card, or use arrow up and arrow down (Shift adds arrows to move between groups)";
    handle.setAttribute("aria-label", "Move " + id + " card. Arrow keys reorder within the group, Shift plus arrow down or up moves the card to the next or previous group.");
    handle.textContent = "\u2630";
    head.insertBefore(handle, head.firstChild);
    handle.addEventListener("keydown", (ev) => {
      if (ev.shiftKey && (ev.key === "ArrowDown" || ev.key === "ArrowUp")) {
        ev.preventDefault();
        moveCardGroup(card, ev.key === "ArrowDown" ? 1 : -1);
        return;
      }
      if (ev.key === "ArrowUp" || ev.key === "ArrowLeft") { ev.preventDefault(); moveItem(card, -1); }
      if (ev.key === "ArrowDown" || ev.key === "ArrowRight") { ev.preventDefault(); moveItem(card, 1); }
    });
  }
  // Issue #49: the whole header is the drag surface; the grip stays as the
  // visual cue and the keyboard handle.
  bindHeaderDrag(head, card, id);
  card.addEventListener("dragover", (ev) => {
    if (!dragEl || dragEl === card) return;
    if (isGroupEl(dragEl) && card.parentElement !== dash) return;
    ev.preventDefault();
    ev.stopPropagation();
    ev.dataTransfer.dropEffect = "move";
    card.classList.add("drop-target");
  });
  card.addEventListener("dragleave", () => card.classList.remove("drop-target"));
  card.addEventListener("drop", (ev) => {
    card.classList.remove("drop-target");
    if (!dragEl || dragEl === card) return;
    if (isGroupEl(dragEl) && card.parentElement !== dash) return;
    ev.preventDefault();
    ev.stopPropagation();
    const parent = card.parentElement;
    const rect = card.getBoundingClientRect();
    const after = (ev.clientY - rect.top) > rect.height / 2 || (ev.clientX - rect.left) > rect.width / 2;
    if (after) parent.insertBefore(dragEl, card.nextSibling);
    else parent.insertBefore(dragEl, card);
    persist();
  });
}

function readSavedGroups() {
  try {
    const v = JSON.parse(localStorage.getItem(GROUPS_KEY) || "null");
    if (v && typeof v === "object" && Array.isArray(v.groups)) return v;
  } catch (e) {}
  return null;
}

function restoreGroups(saved) {
  // Register the initial History group present in HTML first, then reconcile
  // against saved state (if any) so custom groups, renames, and deletions
  // survive page reloads.
  const allCards = new Map();
  for (const card of dash.querySelectorAll(".card[data-section-id]")) {
    allCards.set(card.dataset.sectionId, card);
  }
  if (!saved) {
    const hist = groupSection("history");
    if (hist) registerGroupElement(hist);
    const hb = groupBody("history");
    if (hb) applyOrder(hb, readOrder(CHART_ORDER_KEY) || DEFAULT_CHARTS);
    applyOrder(dash, readOrder(LAYOUT_KEY) || DEFAULT_ORDER);
    return;
  }
  // Move every card to top-level #dash and remove existing group wrappers
  // before rebuilding the saved groups cleanly.
  for (const card of allCards.values()) dash.appendChild(card);
  for (const sec of [...dash.querySelectorAll(":scope > [data-group-id]")]) sec.remove();
  groups.clear();
  for (const gSpec of saved.groups) {
    if (!gSpec || typeof gSpec.id !== "string" || !gSpec.id) continue;
    const g = buildGroup(gSpec.id, gSpec.title || "Group", { graphs: gSpec.id === "history" });
    if (Array.isArray(gSpec.cards)) {
      for (const cid of gSpec.cards) {
        const card = allCards.get(cid);
        if (card) g.body.appendChild(card);
      }
    }
  }
  applyOrder(dash, Array.isArray(saved.order) ? saved.order : DEFAULT_ORDER);
}

function createNewGroup() {
  const input = $("new-group-name");
  const raw = input ? input.value.trim() : "";
  const title = raw || ("Group " + (groups.size + 1));
  if (input) input.value = "";
  // Keep the new-group placeholder pinned last in #dash.
  const g = buildGroup(nextGroupId(), title, { before: $("new-group-drop") });
  // Issue #49: a group made without a name starts in inline rename mode so
  // the user can type its name right away; an empty group shows the dashed
  // "Drop cards here" drop-zone card.
  if (g && !raw) startRename(g);
  persist();
}

// Issue #49: the dashed placeholder at the end of #dash. Dropping a card on
// it creates a new group containing that card. Groups are never accepted
// (groups do not nest) and the placeholder is never persisted.
function bindNewGroupDrop() {
  const ph = $("new-group-drop");
  if (!ph) return;
  ph.addEventListener("dragover", (ev) => {
    if (!dragEl || isGroupEl(dragEl)) return;
    ev.preventDefault();
    ev.stopPropagation();
    ev.dataTransfer.dropEffect = "move";
    ph.classList.add("drop-target");
  });
  ph.addEventListener("dragleave", () => ph.classList.remove("drop-target"));
  ph.addEventListener("drop", (ev) => {
    ph.classList.remove("drop-target");
    if (!dragEl || isGroupEl(dragEl)) return;
    ev.preventDefault();
    ev.stopPropagation();
    const card = dragEl;
    dragEl = null;
    const g = buildGroup(nextGroupId(), "Group " + (groups.size + 1), { before: ph });
    g.body.appendChild(card);
    startRename(g);
    persist();
  });
}

function resetLayout() {
  try {
    localStorage.removeItem(LAYOUT_KEY);
    localStorage.removeItem(CHART_ORDER_KEY);
    localStorage.removeItem(GROUPS_KEY);
    localStorage.removeItem(COLLAPSE_KEY);
  } catch (e) {}
  const allCards = new Map();
  for (const card of dash.querySelectorAll(".card[data-section-id]")) {
    allCards.set(card.dataset.sectionId, card);
    dash.appendChild(card);
  }
  for (const sec of [...dash.querySelectorAll(":scope > [data-group-id]")]) sec.remove();
  groups.clear();
  const hist = buildGroup("history", "History", { graphs: true });
  for (const cid of DEFAULT_CHARTS) {
    const card = allCards.get(cid);
    if (card) hist.body.appendChild(card);
  }
  applyOrder(dash, DEFAULT_ORDER);
  for (const el of dash.querySelectorAll("[data-section-id]")) {
    const btn = el.querySelector(":scope > .card-head .collapse, :scope > .gbar .collapse");
    const body = el.querySelector(":scope > .card-body");
    if (btn && body) applyCollapsed(el, btn, body, false);
  }
  refreshGroupUi();
  scheduleChartResize();
}

function initLayout() {
  for (const card of dash.querySelectorAll(".card[data-section-id]")) {
    bindCardControls(card);
  }
  restoreGroups(readSavedGroups());
  // Allow dropping a card onto the #dash background to ungroup it.
  dash.addEventListener("dragover", (ev) => {
    if (!dragEl || isGroupEl(dragEl)) return;
    if (ev.target !== dash) return;
    ev.preventDefault();
    ev.dataTransfer.dropEffect = "move";
  });
  dash.addEventListener("drop", (ev) => {
    if (!dragEl || isGroupEl(dragEl)) return;
    if (ev.target !== dash) return;
    ev.preventDefault();
    // Keep the new-group placeholder pinned as the last child of #dash.
    const tail = dash.querySelector(":scope > #new-group-drop");
    if (tail) dash.insertBefore(dragEl, tail);
    else dash.appendChild(dragEl);
    persist();
  });
  bindNewGroupDrop();
  const addBtn = $("add-group");
  const nameInput = $("new-group-name");
  if (addBtn) addBtn.addEventListener("click", createNewGroup);
  if (nameInput) nameInput.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") { ev.preventDefault(); createNewGroup(); }
  });
  const reset = $("reset-layout");
  if (reset) reset.addEventListener("click", resetLayout);
  refreshGroupUi();
}

// ---- Collapsible sections (issue #17, #42): every [data-section-id] card
// and group gets a toggle in its header. The collapsed state persists per
// browser in localStorage.
const COLLAPSE_KEY = "locaility.dashboard.collapsed";

function readCollapsedMap() {
  try {
    return JSON.parse(localStorage.getItem(COLLAPSE_KEY) || "{}") || {};
  } catch (e) {
    return {};
  }
}

function applyCollapsed(el, btn, body, collapsed) {
  el.classList.toggle("collapsed", collapsed);
  btn.setAttribute("aria-expanded", collapsed ? "false" : "true");
  const label = btn.querySelector(".collapse-label");
  if (label) label.textContent = collapsed ? "Expand" : "Collapse";
  body.hidden = collapsed;
}

function bindCollapse(el, btn, body) {
  if (!el || !btn || !body || btn.dataset.collapseBound) return;
  btn.dataset.collapseBound = "1";
  const id = el.getAttribute("data-section-id");
  const saved = readCollapsedMap();
  const def = el.getAttribute("data-default") !== "collapsed";
  applyCollapsed(el, btn, body, id in saved ? !!saved[id] : !def);
  btn.addEventListener("click", () => {
    const nowCollapsed = el.classList.contains("collapsed");
    const cur = readCollapsedMap();
    cur[id] = !nowCollapsed;
    applyCollapsed(el, btn, body, !nowCollapsed);
    if (nowCollapsed) scheduleChartResize();
    try {
      localStorage.setItem(COLLAPSE_KEY, JSON.stringify(cur));
    } catch (e) {}
  });
}

function initCollapse() {
  for (const el of document.querySelectorAll("[data-section-id]")) {
    const btn = el.querySelector(":scope > .card-head .collapse, :scope > .gbar .collapse");
    const body = el.querySelector(":scope > .card-body");
    if (btn && body) bindCollapse(el, btn, body);
  }
}

initToken();
initLayout();
initCollapse();
initDiscover();
initLiveNodeBar();
refresh();
connect();
</script>
</body>
</html>
"##;

/// GET /dashboard handler. Serves the self-contained HTML page.
pub async fn handle() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("referrer-policy", "no-referrer")
        .body(Body::from(PAGE))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

#[cfg(test)]
mod tests {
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
        assert!(html.contains("function nodeWorkerCard(n)"));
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

        // Live view markers remain intact for test_live_nodes.py extraction.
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
}
