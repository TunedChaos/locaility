// gateway/src/dashboard_assets/charts.js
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
    // Shared savings fields from the backend (issue #18 / #56): first-pass
    // local work only, clearly labeled as a gross upper-bound estimate beside
    // retry churn, recorded cloud spend, and escalations.
    const sv = h.savings || {};
    const saved = sv.cloud_tokens_avoided || 0;
    const rates = h.rates || {};
    const usd = sv.est_cloud_saved_usd !== undefined && sv.est_cloud_saved_usd !== null
      ? sv.est_cloud_saved_usd
      : saved * ((rates.input_usd_per_1m || 0) + (rates.output_usd_per_1m || 0)) / 2 / 1e6;
    setHTMLIfChanged($("ch-savings"), '<div class="stat">' +
      stat(fmtNum(saved), "first-pass tokens local") +
      stat("$" + usd.toFixed(4), "est. gross avoided (upper bound)") +
      stat("$" + num(sv.est_cloud_spend_usd, 0).toFixed(4), "est. cloud spend") +
      stat(num(sv.retry_pct, 0).toFixed(1) + "% (" + fmtNum(num(sv.retry_tokens, 0)) + " tok)", "retry churn") +
      stat(fmtNum(num(sv.new_prompt_tokens, 0)) + " new / " + fmtNum(num(sv.cached_prompt_tokens, 0)) + " cached", "prompt tokens") +
      stat(fmtNum(num(sv.cloud_tokens_in, 0) + num(sv.cloud_tokens_out, 0)) + " (" + num(sv.escalation_requests, 0) + " esc)", "recorded cloud tokens") + "</div>");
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
  const ups = e.ups || null;
  let upsStats = "";
  if (ups && ups.enabled) {
    const r = ups.reading || {};
    const st = r.state || "UNKNOWN";
    const pct = r.battery_pct !== null && r.battery_pct !== undefined ? " " + Math.round(r.battery_pct) + "%" : "";
    upsStats += stat(fmtMon(l.wall_w !== undefined && l.wall_w !== null ? l.wall_w : r.wall_w, " W", 0), "wall now (UPS)");
    if (r.host_wall_w !== null && r.host_wall_w !== undefined && cfg.ups && num(cfg.ups.tare_w, 0) > 0) {
      upsStats += stat(fmtMon(r.host_wall_w, " W", 0), "host wall (tared)");
    }
    upsStats += stat(st + pct, "UPS state", st === "OB" ? "err" : "");
    if (s.wall_kwh !== null && s.wall_kwh !== undefined) {
      upsStats += stat(energyKwh(s.host_wall_kwh !== null && s.host_wall_kwh !== undefined && cfg.ups && num(cfg.ups.tare_w, 0) > 0 ? s.host_wall_kwh : s.wall_kwh), "wall kWh " + range);
    }
    if (s.wall_cost !== null && s.wall_cost !== undefined) {
      upsStats += stat(Number(s.wall_cost).toFixed(2) + " " + cur, "wall cost " + range);
    }
  }
  const rateEl = $("energy-rate-input");
  const curEl = $("energy-currency-input");
  const tareEl = $("energy-tare-input");
  if (rateEl && document.activeElement !== rateEl) {
    rateEl.value = cfg.cost_per_kwh !== null && cfg.cost_per_kwh !== undefined ? String(cfg.cost_per_kwh) : "";
  }
  if (curEl && document.activeElement !== curEl) {
    curEl.value = cfg.currency || "USD";
  }
  if (tareEl && document.activeElement !== tareEl) {
    const tw = cfg.ups && cfg.ups.tare_w !== null && cfg.ups.tare_w !== undefined ? String(cfg.ups.tare_w) : "";
    tareEl.value = tw;
  }
  const fleet = e.fleet || null;
  let fleetStats = "";
  const scopeEl = $("energy-scope");
  if (fleet && num(fleet.reporting_nodes, 1) > 1) {
    if (scopeEl) {
      scopeEl.textContent = "fleet (" + num(fleet.reporting_nodes, 1) + ")";
      scopeEl.hidden = false;
    }
    if (fleet.wall_w !== null && fleet.wall_w !== undefined) {
      fleetStats += stat(fmtMon(fleet.wall_w, " W", 0), "fleet wall now");
    }
    if (fleet.wall_kwh !== null && fleet.wall_kwh !== undefined) {
      fleetStats += stat(energyKwh(fleet.wall_kwh), "fleet wall kWh " + range);
    }
    if (fleet.wall_cost !== null && fleet.wall_cost !== undefined) {
      fleetStats += stat(Number(fleet.wall_cost).toFixed(2) + " " + cur, "fleet wall cost " + range);
    }
  } else if (scopeEl) {
    scopeEl.textContent = "local";
  }
  setHTMLIfChanged($("energy-stats"),
    stat(fmtMon(l.gpu_w, " W", 0), "gpu now") +
    stat(fmtMon(l.cpu_w, " W", 0), l.cpu_estimated ? "cpu now (estimated)" : "cpu now") +
    stat(fmtMon(l.total_w, " W", 0), "total now") +
    upsStats +
    fleetStats +
    stat(fmtMon(l.generation_w, " W", 0), "generation now") +
    stat(fmtMon(l.net_w, " W", 0), "net now") +
    stat(energyKwh(s.total_kwh), "kWh " + range) +
    (s.cost === null || s.cost === undefined ? ""
      : stat(Number(s.cost).toFixed(2) + " " + cur, "cost " + range)));
  const h = e.hint || {};
  let hint = h.hint || "";
  if (ups && ups.block_reason) hint = ups.block_reason + (hint ? " | " + hint : "");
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
if ($("energy-rate-save")) {
  $("energy-rate-save").addEventListener("click", async () => {
    const msg = $("energy-rate-msg");
    const rateRaw = ($("energy-rate-input") && $("energy-rate-input").value || "").trim();
    const curRaw = ($("energy-currency-input") && $("energy-currency-input").value || "USD").trim();
    const tareRaw = ($("energy-tare-input") && $("energy-tare-input").value || "").trim();
    const body = { currency: curRaw || "USD" };
    if (rateRaw === "") body.clear_cost = true;
    else body.cost_per_kwh = Number(rateRaw);
    if (tareRaw !== "") body.tare_w = Number(tareRaw);
    if (msg) msg.textContent = "saving...";
    const res = await postJSON("/admin/energy", body);
    if (res.__error !== undefined) {
      if (msg) msg.textContent = "error: " + res.__error;
      return;
    }
    if (msg) msg.textContent = "saved";
    energyTick(true);
    getJSON("/admin/usage").then(renderUsage);
  });
}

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
