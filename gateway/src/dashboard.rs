// gateway/src/dashboard.rs
//! GET /dashboard: a self-contained live view (zero CDN) of gateway health,
//! slots, queue, and usage ROI. The page polls /health, /admin/slots,
//! /admin/queue, and /admin/usage every 2 seconds. An optional admin token
//! (stored in localStorage) is attached so the admin endpoints work when
//! gateway.admin_token_env is configured.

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
  .card { background: #161b22; border: 1px solid #30363d; border-radius: 8px; padding: 16px; }
  .card h2 { font-size: 13px; text-transform: uppercase; letter-spacing: .05em; color: #8b949e; margin: 0 0 12px; }
  table { width: 100%; border-collapse: collapse; font-size: 13px; }
  #slots, #queue, #ch-models { overflow-x: auto; }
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
  .muted { color: #8b949e; }
  .stat { display: flex; gap: 24px; flex-wrap: wrap; }
  .stat .v { font-size: 22px; font-weight: 600; }
  .stat .l { font-size: 12px; color: #8b949e; }
  .pill { display: inline-block; padding: 1px 8px; border-radius: 999px; font-size: 12px; border: 1px solid #30363d; }
  .pill.ready { color: #3fb950; border-color: #2ea04366; }
  .pill.loading { color: #d29922; border-color: #d2992266; }
  .pill.empty { color: #8b949e; }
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
</header>

<div class="grid top">
  <div class="card">
    <h2>Health</h2>
    <div class="stat" id="health"><span class="muted">loading</span></div>
  </div>
  <div class="card">
    <h2>Savings</h2>
    <div class="chart" id="ch-savings"><span class="muted">loading</span></div>
  </div>
  <div class="card">
    <h2>Usage ROI</h2>
    <div class="stat" id="usage"><span class="muted">loading</span></div>
  </div>
</div>

<div class="grid second" style="margin-top:16px">
  <div class="card">
    <h2>Slots</h2>
    <div id="slots"><span class="muted">loading</span></div>
  </div>
  <div class="card">
    <h2>Queue</h2>
    <div id="queue"><span class="muted">loading</span></div>
  </div>
  <div class="card">
    <h2>Model performance</h2>
    <div class="chart" id="ch-models"><span class="muted">loading</span></div>
  </div>
</div>

<section class="graphs">
  <div class="gbar">
    <h2>History</h2>
    <div class="seg" id="ranges" role="group" aria-label="Time range"></div>
    <details class="pop" id="rangepop">
      <summary title="Choose which ranges are shown">ranges</summary>
      <div class="popbody" id="rangeopts"></div>
    </details>
  </div>
  <div class="grid charts">
    <div class="card wide"><h2>Local vs cloud share</h2><div class="legend" id="lg-share"></div><div class="chart" id="ch-share"></div></div>
    <div class="card"><h2>Effort</h2><div class="chart" id="ch-effort"></div></div>
    <div class="card"><h2>Queue and load</h2><div class="legend" id="lg-load"></div><div class="chart" id="ch-load"></div></div>
  </div>
</section>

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

function renderHealth(h) {
  const dot = $("dot"), status = $("status");
  if (h.__error !== undefined) {
    dot.className = "dot down";
    status.innerHTML = '<span class="err">unreachable (' + esc(h.__error) + ')</span>';
    $("health").innerHTML = '<span class="err">gateway not responding</span>';
    return;
  }
  dot.className = "dot up";
  status.textContent = "v" + num(h.version, "?") + " - " + num(h.status, "?");
  $("health").innerHTML =
    stat(num(h.slots, 0), "slots") +
    stat(num(h.queued, 0), "queued") +
    stat(num(h.idle_timeout_s, 0) + "s", "idle timeout");
}

function stat(v, l) {
  return '<div><div class="v">' + esc(v) + '</div><div class="l">' + esc(l) + "</div></div>";
}

function renderUsage(u) {
  if (u.__error !== undefined) {
    $("usage").innerHTML = '<span class="muted">unavailable</span>';
    return;
  }
  const ratio = (num(u.local_ratio, 0) * 100).toFixed(1);
  $("usage").innerHTML =
    stat(num(u.local_requests, 0), "local requests") +
    stat(num(u.skipped, 0), "skipped") +
    stat(ratio + "%", "local share") +
    stat(num(u.avg_tok_s, 0).toFixed(1), "avg tok/s") +
    stat(num(u.warm_hit_pct, 0).toFixed(0) + "%", "warm hit") +
    stat("$" + num(u.est_cloud_saved_usd, 0).toFixed(4), "cloud saved");
}

function renderSlots(s, reserve) {
  if (s.__error !== undefined) {
    $("slots").innerHTML = '<span class="muted">unavailable</span>';
    return;
  }
  const rows = s.slots || [];
  let note = "";
  if (reserve && reserve.length) {
    note = '<div class="muted" style="margin-bottom:6px">' + reserve.length +
      " load(s) waiting for the resource reserve</div>";
  }
  if (!rows.length) { $("slots").innerHTML = note + '<span class="muted">no slots</span>'; return; }
  let html = "<table><thead><tr><th>slot</th><th>model</th><th>state</th>" +
    '<th class="num">in-flight</th><th class="num">idle</th></tr></thead><tbody>';
  for (const r of rows) {
    const cls = r.state === "ready" ? "ready" : (r.state === "loading" ? "loading" : "empty");
    html += "<tr><td>" + esc(r.name) + "</td><td>" + esc(r.model || "-") + "</td>" +
      '<td><span class="pill ' + cls + '">' + esc(r.state) + "</span></td>" +
      '<td class="num">' + num(r.in_flight, 0) + "</td>" +
      '<td class="num">' + num(r.idle_for_s, 0) + "s</td></tr>";
  }
  html += "</tbody></table>";
  $("slots").innerHTML = note + html;
}

function renderQueue(q) {
  if (q.__error !== undefined) {
    $("queue").innerHTML = '<span class="muted">unavailable</span>';
    return;
  }
  const models = q.models || {};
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
        '<td class="num">' + num(r.waited_s, 0) + "s</td>" +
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
      html += "<tr><td>" + esc(h.task) + "</td><td>" + esc(h.slot || "-") + "</td>" +
        "<td>" + esc(h.model || "-") + "</td>" +
        '<td class="num">' + num(h.rounds, 0) + "</td>" +
        '<td class="num">' + steps + "</td>" +
        '<td class="num">' + num(h.age_s, 0) + "s</td></tr>";
    }
    html += "</tbody></table>";
  }
  if (taskQueue.length) {
    html += '<div class="muted" style="margin-bottom:6px">queued tasks</div>' +
      '<table><thead><tr><th>task</th><th>model</th><th class="num">waiting</th></tr></thead><tbody>';
    for (const t of taskQueue) {
      html += "<tr><td>" + esc(t.task) + "</td><td>" + esc(t.model || "-") + "</td>" +
        '<td class="num">' + num(t.wait_s, 0) + "s</td></tr>";
    }
    html += "</tbody></table>";
  }
  if (keys.length) {
    html += "<table><thead><tr><th>model</th>" +
      '<th class="num">waiting</th><th class="num">in-flight</th><th class="num">oldest</th>' +
      "</tr></thead><tbody>";
    for (const k of keys) {
      const m = models[k] || {};
      html += "<tr><td>" + esc(k) + "</td>" +
        '<td class="num">' + num(m.waiting, 0) + "</td>" +
        '<td class="num">' + num(m.in_flight, 0) + "</td>" +
        '<td class="num">' + num(m.oldest_wait_ms, 0) + "ms</td></tr>";
    }
    html += "</tbody></table>";
  }
  if (!html) html = '<span class="muted">no models</span>';
  $("queue").innerHTML = html;
}

async function refresh() {
  const [health, slots, queue, usage] = await Promise.all([
    getJSON("/health"),
    getJSON("/admin/slots"),
    getJSON("/admin/queue"),
    getJSON("/admin/usage"),
  ]);
  renderHealth(health);
  renderSlots(slots, (queue && queue.reserve_waiting) || []);
  renderQueue(queue);
  renderUsage(usage);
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
  renderHealth(m.health || {});
  renderSlots(m.slots || {}, (m.queue && m.queue.reserve_waiting) || []);
  renderQueue(m.queue || {});
  renderUsage(m.usage || {});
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
function emptyChart(id, msg) { $(id).innerHTML = '<div class="empty">' + esc(msg) + "</div>"; }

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
  $(id).innerHTML = out;
}
function legend(id, items) {
  $(id).innerHTML = items.map(it => '<span><i style="background:' + it[1] + '"></i>' + esc(it[0]) + "</span>").join("");
}

function renderHistory(h) {
  if (!h || h.__error !== undefined) {
    for (const id of ["ch-share", "ch-effort", "ch-models", "ch-load", "ch-savings"]) emptyChart(id, "history unavailable");
    return;
  }
  const range = h.range, t = h.t || [];
  if (!h.enough) {
    for (const id of ["ch-share", "ch-models", "ch-load", "ch-savings"]) emptyChart(id, "not enough data yet");
  } else {
    const cs = h.cloud_share;
    legend("lg-share", [["local requests", COLORS[0]], ["cloud (skipped) requests", COLORS[1]]]);
    drawChart("ch-share", t, range, [
      { kind: "stack", color: COLORS[0], values: cs.local_requests },
      { kind: "stack", color: COLORS[1], values: cs.cloud_requests },
    ]);
    const models = h.models || [];
    if (!models.length) emptyChart("ch-models", "not enough data yet");
    else {
      const maxReq = Math.max(...models.map(m => m.requests), 1);
      $("ch-models").innerHTML = "<table><thead><tr><th>model</th><th class=\"num\">requests</th><th class=\"num\">tok/s</th><th class=\"num\">first token</th><th>use</th></tr></thead><tbody>" +
        models.map(m => "<tr><td>" + esc(m.model) + '</td><td class="num">' + m.requests + '</td><td class="num">' + fmtNum(m.tok_s) + '</td><td class="num">' + (m.ttft_ms === null || m.ttft_ms === undefined ? "-" : fmtNum(m.ttft_ms) + " ms") +
          '</td><td><div style="background:' + COLORS[2] + ";height:8px;border-radius:2px;width:" + Math.round(100 * m.requests / maxReq) + '%"></div></td></tr>').join("") + "</tbody></table>";
    }
    const r = h.resources, q = h.queue;
    legend("lg-load", [["queue depth", COLORS[2]], ["RAM used GiB", COLORS[0]], ["VRAM used GiB", COLORS[3]], ["RAM ceiling (total - reserve)", COLORS[4]]]);
    drawChart("ch-load", t, range, [
      { color: COLORS[2], values: q.depth },
      { color: COLORS[0], values: r.ram_used_gib },
      { color: COLORS[3], values: r.vram_used_gib },
    ], [{ value: r.ram_reserve_gib, total: r.ram_total_gib, color: COLORS[4] }]);
    const saved = h.savings.cloud_tokens_avoided || 0;
    const rates = h.rates || {};
    const usd = saved * ((rates.input_usd_per_1m || 0) + (rates.output_usd_per_1m || 0)) / 2 / 1e6;
    $("ch-savings").innerHTML = '<div class="stat">' + stat(fmtNum(saved), "cloud tokens avoided") + stat("$" + usd.toFixed(4), "est. cost avoided") + "</div>";
  }
  const ef = h.effort || {};
  if (!ef.tasks) emptyChart("ch-effort", "not enough data yet (no task effort recorded)");
  else $("ch-effort").innerHTML = '<div class="stat">' + stat(ef.tasks, "tasks") + stat(fmtNum(ef.avg_rounds), "avg rounds") +
    stat(ef.clean_first_pass_pct === null ? "-" : fmtNum(ef.clean_first_pass_pct) + "%", "clean first pass") +
    stat(fmtNum(ef.avg_tokens), "avg tokens") + stat(ef.avg_wall_ms === null ? "-" : fmtNum(ef.avg_wall_ms / 1000) + "s", "avg wall time") + "</div>";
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
  if (!document.hidden) { if (histDirty) scheduleHistoryDraw(); historyTick(true); }
});
renderRangeButtons();
historyTick(true);
setInterval(() => historyTick(false), 10000);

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

initToken();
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
        assert!(html.contains("not enough data yet"));
        assert!(html.contains("requestAnimationFrame"));
        for r in ["1m", "5m", "15m", "30m", "1h", "24h", "7d", "30d"] {
            assert!(html.contains(&format!("\"{r}\"")));
        }
        // No external CDN references.
        assert!(!html.contains("cdn."));
        assert!(!html.contains("https://"));
    }
}
