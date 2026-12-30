// gateway/src/dashboard_assets/live_ws.js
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
    if (typeof renderLiveUpcoming === "function") renderLiveUpcoming(live);
    return;
  }
  if (live.enabled === false) {
    liveNote(grid, "Live content disabled or restricted.");
    if (typeof renderLiveUpcoming === "function") renderLiveUpcoming(live);
    return;
  }
  // Issue #50: keep the latest valid payload so filter changes and "Live feed"
  // jump links can re-render without waiting for the next refresh.
  lastLive = live;
  if (live.model_details) updateModelDetails(live.model_details);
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
  if (typeof renderLiveUpcoming === "function") renderLiveUpcoming(live);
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
      '<span class="pill live-device"></span>' +
      '<span class="live-model"></span><span class="live-model-detail"></span><span class="live-slot"></span>' +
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
    device: col.querySelector(".live-device"),
    model: col.querySelector(".live-model"),
    modelDetail: col.querySelector(".live-model-detail"),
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
  if (e.device) {
    const dev = (s.device || "gpu").toLowerCase() === "cpu" ? "cpu" : "gpu";
    setText(e.device, dev.toUpperCase());
    e.device.classList.toggle("dev-cpu", dev === "cpu");
    e.device.classList.toggle("dev-gpu", dev === "gpu");
  }
  setText(e.model, s.model || "-");
  if (e.modelDetail) {
    const det = s.model_detail || (s.model ? modelDetailMap.get(s.model) : "") || "";
    const show = det && (!s.model || det.toLowerCase() !== String(s.model).toLowerCase());
    setText(e.modelDetail, show ? det : "");
    e.modelDetail.title = show ? det : "";
    e.modelDetail.hidden = !show;
  }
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
  if (typeof fetchSpeedBench === "function") fetchSpeedBench();
  if (typeof fetchProfiles === "function") fetchProfiles();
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
  if (m.model_details) updateModelDetails(m.model_details);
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
  if (typeof speedBenchTick === "function") speedBenchTick(false);
  if (typeof profilesTick === "function") profilesTick(false);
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

