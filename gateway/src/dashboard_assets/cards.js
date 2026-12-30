// gateway/src/dashboard_assets/cards.js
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

async function postJSON(path, body) {
  try {
    const headers = Object.assign({ "Content-Type": "application/json" }, authHeaders());
    const r = await fetch(path, { method: "POST", headers, body: JSON.stringify(body || {}) });
    const data = await r.json().catch(() => ({}));
    if (!r.ok) {
      const msg = (data && data.error && data.error.message) ? data.error.message : ("HTTP " + r.status);
      return { __error: msg };
    }
    return data;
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
  // Savings are gross upper-bound estimates over first-pass local work only
  // (issue #56); retry churn and recorded cloud spend/escalations stay visible
  // alongside local share and warm-hit rate.
  const retryTokens = num(u.retry_prompt_tokens, 0) + num(u.retry_completion_tokens, 0);
  const escTokens = num(u.escalation_tokens_in, 0) + num(u.escalation_tokens_out, 0);
  setHTMLIfChanged($("usage"),
    stat(num(u.local_requests, 0), "local requests") +
    stat(num(u.skipped, 0), "skipped") +
    stat(ratio + "%", "local share") +
    stat(num(u.avg_tok_s, 0).toFixed(1), "avg tok/s") +
    stat(num(u.warm_hit_pct, 0).toFixed(0) + "%", "warm hit") +
    stat(num(u.retry_pct, 0).toFixed(1) + "% (" + num(u.retry_requests, 0) + ")", "retry ratio") +
    stat("$" + num(u.est_cloud_saved_usd, 0).toFixed(4), "est. gross saved (upper bound)") +
    stat("$" + num(u.est_cloud_spend_usd, 0).toFixed(4), "est. cloud spend") +
    stat("$" + num(u.est_net_saved_usd, 0).toFixed(4), "est. net saved (upper bound)") +
    (u.est_electricity_cost_usd !== undefined && u.est_electricity_cost_usd !== null
      ? stat("$" + num(u.est_electricity_cost_usd, 0).toFixed(4), "est. electricity cost") +
        stat("$" + num(u.est_net_after_power_usd, 0).toFixed(4), "est. net after power")
      : "") +
    stat(fmtNum(retryTokens) + " ($" + num(u.est_retry_churn_usd, 0).toFixed(4) + ")", "retry churn") +
    stat(fmtNum(num(u.new_prompt_tokens, 0)) + " new / " + fmtNum(num(u.cached_prompt_tokens, 0)) + " cached", "prompt tokens") +
    stat(fmtNum(num(u.cloud_tokens_in, 0) + num(u.cloud_tokens_out, 0)) + " (" + num(u.cloud_requests, 0) + " req)", "recorded cloud tokens") +
    stat(num(u.escalation_requests, 0) + " (" + fmtNum(escTokens) + " tok)", "cloud escalations"));
}

const modelDetailMap = new Map();

function updateModelDetails(map) {
  if (!map || typeof map !== "object") return;
  modelDetailMap.clear();
  for (const [k, v] of Object.entries(map)) {
    if (typeof v === "string" && v) modelDetailMap.set(k, v);
  }
}

function formatModelCell(alias, explicitDetail) {
  if (!alias) return "-";
  const detail = explicitDetail || modelDetailMap.get(alias) || "";
  if (!detail || detail.toLowerCase() === String(alias).toLowerCase()) {
    return esc(alias);
  }
  return '<div class="model-cell"><span class="model-alias">' + esc(alias) +
    '</span><span class="model-detail" title="' + esc(detail) + '">' + esc(detail) + "</span></div>";
}

function renderSlots(s, reserve, resources) {
  if (s.__error !== undefined) {
    setHTMLIfChanged($("slots"), '<span class="muted">unavailable</span>');
    return;
  }
  if (s.model_details) updateModelDetails(s.model_details);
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
    const dev = (r.device || "gpu").toLowerCase() === "cpu" ? "cpu" : "gpu";
    const devPill = '<span class="pill dev-' + dev + '">' + dev.toUpperCase() + "</span>";
    let statePills = '<span class="pill ' + cls + '">' + esc(r.state) + "</span>";
    if (r.ewma_tok_s !== undefined && r.ewma_tok_s !== null) {
      statePills += '<span class="pill sec">' + Number(r.ewma_tok_s).toFixed(1) + " tok/s</span>";
    }
    if (num(r.est_wait_ms, 0) > 0) {
      statePills += '<span class="pill empty">wait ' + num(r.est_wait_ms, 0) + "ms</span>";
    }
    if (num(r.consecutive_errors, 0) > 0) {
      statePills += '<span class="pill down">' + num(r.consecutive_errors, 0) + " err</span>";
    }
    html += '<tr><td><div class="cell-nodes"><span>' + esc(r.name) + "</span>" + devPill + "</div></td>" +
      "<td>" + nodeBadge(r.node || "local", false) + "</td>" +
      "<td>" + formatModelCell(r.model, r.model_detail) + "</td>" +
      '<td><div class="cell-nodes">' + statePills + "</div></td>" +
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
  const hostVersion = host && typeof host === "object" ? host.version : null;
  if (host && typeof host === "object") cards += nodeHostCard(host);
  for (const n of lastNodesList) cards += nodeWorkerCard(n, hostVersion);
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

// Installed LocAIlity version pill for host and worker cards. Highlights
// worker version skew in amber when it differs from the coordinator host.
function nodeVersionPill(ver, hostVer) {
  if (typeof ver !== "string") return "";
  const clean = ver.trim().replace(/^v/i, "");
  if (!clean) return "";
  const cleanHost = typeof hostVer === "string"
    ? hostVer.trim().replace(/^v/i, "")
    : "";
  const mismatch = cleanHost && clean !== cleanHost;
  const cls = mismatch ? "warn" : "empty";
  const title = mismatch
    ? "version mismatch (host v" + cleanHost + ")"
    : "LocAIlity version";
  return '<span class="pill ' + cls + ' node-ver" title="' + esc(title) +
    '">v' + esc(clean) + "</span>";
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

function nodeHardwareLine(hw) {
  if (!hw || typeof hw !== "object") return "";
  const parts = [];
  const gpus = num(hw.gpu_count, 0);
  if (gpus > 0) {
    const gmem = num(hw.vram_total_gib, num(hw.gpu_budget_gib, 0));
    parts.push(gpus + " GPU" + (gpus === 1 ? "" : "s") + (gmem > 0 ? " " + gmem.toFixed(0) + " GiB" : ""));
  }
  const cpus = num(hw.cpu_count, 0);
  if (cpus > 0) parts.push(cpus + " CPU");
  const ram = num(hw.ram_total_gib, 0);
  if (ram > 0) parts.push(ram.toFixed(0) + " GiB RAM");
  const disk = num(hw.disk_free_gib, 0);
  if (disk > 0) parts.push(disk.toFixed(0) + " GiB free");
  if (!parts.length) return "";
  const badge = hw.verified ? "" : ' <span class="pill warn">unverified</span>';
  return '<span class="node-metric muted">hw: ' + esc(parts.join(", ")) + "</span>" + badge;
}

function nodeEnergyLine(en) {
  if (!en || typeof en !== "object") return "";
  const parts = [];
  if (en.wall_w !== null && en.wall_w !== undefined) {
    parts.push("wall " + Math.round(Number(en.wall_w)) + " W");
  } else if (en.total_w !== null && en.total_w !== undefined) {
    parts.push("pwr " + Math.round(Number(en.total_w)) + " W");
  }
  let pill = "";
  if (en.ups_state) {
    const pct = en.battery_pct !== null && en.battery_pct !== undefined
      ? " " + Math.round(Number(en.battery_pct)) + "%"
      : "";
    const cls = en.ups_state === "OB" || en.on_battery_active ? "down" : "ready";
    pill = ' <span class="pill ' + cls + '">UPS ' + esc(en.ups_state) + pct + "</span>";
  }
  if (!parts.length && !pill) return "";
  return (parts.length ? '<span class="node-metric muted">' + esc(parts.join(", ")) + "</span>" : "") + pill;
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
    nodeVersionPill(host.version, null) +
    '<span class="muted node-url">' + esc(host.url || "") + "</span>" +
    // Issue #50: jump straight to this node's feeds in the Live card.
    '<button type="button" class="head-action node-live-jump" data-live-node="local">Live feed</button>' +
    "</div>" +
    '<div class="node-metrics">' +
    '<span class="node-metric">' + num(host.memory_gib, 1) + " GiB, " +
    num(host.in_flight, 0) + "/" + num(host.max_concurrency, 0) + " active</span>" +
    nodeSlotsLine(slots) +
    nodeHardwareLine(host.hardware) +
    nodeEnergyLine(host.energy) +
    (models.length
      ? '<span class="node-metric muted">models: ' + esc(models.join(", ")) + "</span>"
      : '<span class="node-metric muted">idle</span>') +
    "</div>" +
    '<div class="node-meta node-badges">' + auth + disc + "</div>" +
    "</div>";
}

// One remote worker card: non-secret security/source/tags badges, conditional
// weight/priority when non-default, and failure diagnostics only when failing.
function nodeWorkerCard(n, hostVersion) {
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
    nodeVersionPill(n.version, hostVersion) +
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
    nodeHardwareLine(n.hardware) +
    nodeEnergyLine(n.energy) +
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
  if (q.model_details) updateModelDetails(q.model_details);
  const models = q.models || {};
  lastQueueModels = models;
  const keys = Object.keys(models);
  const reserve = q.reserve_waiting || [];
  const holds = q.holds || [];
  const taskQueue = q.task_queue || [];
  const lb = (q.load_balancing && typeof q.load_balancing === "object") ? q.load_balancing : null;
  const pools = (q.pools && typeof q.pools === "object") ? q.pools : {};
  const poolNames = Object.keys(pools);
  let html = "";
  if (lb) {
    const hits = num(lb.affinity_hits, 0);
    const misses = num(lb.affinity_misses, 0);
    const spills = num(lb.affinity_spills, 0);
    const totalAff = hits + misses + spills;
    let lbPills = '<span class="pill sec">LB: ' + esc(lb.mode || "adaptive") + "</span>";
    if (totalAff > 0) {
      const pct = Math.round((hits * 100) / totalAff);
      lbPills += '<span class="pill ready">affinity ' + pct + "% (" + hits + "/" + totalAff + ")</span>";
    }
    if (spills > 0) lbPills += '<span class="pill warn">spills ' + spills + "</span>";
    if (num(lb.pool_overflows, 0) > 0) {
      lbPills += '<span class="pill warn">overflows ' + num(lb.pool_overflows, 0) + "</span>";
    }
    if (num(lb.scale_out_skips, 0) > 0) {
      lbPills += '<span class="pill empty">scale-out skips ' + num(lb.scale_out_skips, 0) + "</span>";
    }
    html += '<div class="lb-bar">' + lbPills + "</div>";
  }
  if (poolNames.length) {
    html += '<div class="muted" style="margin-bottom:4px">model pools</div><div class="pool-list">';
    for (const pname of poolNames) {
      const p = pools[pname] || {};
      const members = Array.isArray(p.members) ? p.members : [];
      let mPills = "";
      for (const m of members) {
        const mCls = m.ready ? "ready" : (m.healthy ? "empty" : "down");
        const w = (m.est_wait_ms !== undefined && m.est_wait_ms !== null && m.est_wait_ms > 0)
          ? " " + m.est_wait_ms + "ms" : "";
        mPills += '<span class="pill ' + mCls + '">' + esc(m.model) + w + "</span>";
      }
      html += '<div class="pool-item"><div class="cell-nodes"><strong>' + esc(pname) +
        '</strong><span class="pill sec">' + esc(p.strategy || "quality_first") + "</span>" +
        mPills + "</div></div>";
    }
    html += "</div>";
  }
  if (reserve.length) {
    html += '<div class="muted" style="margin-bottom:6px">waiting for resource reserve</div>' +
      '<table><thead><tr><th>model</th><th class="num">waited</th><th>last check</th></tr></thead><tbody>';
    for (const r of reserve) {
      html += "<tr><td>" + formatModelCell(r.model) + "</td>" +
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
        "<td>" + formatModelCell(h.model) + "</td>" +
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
      html += "<tr><td>" + esc(t.task) + "</td><td>" + formatModelCell(t.model) + "</td>" +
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
      html += "<tr><td>" + formatModelCell(k) + "</td>" +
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
