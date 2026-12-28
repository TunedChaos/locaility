// gateway/src/dashboard_assets/layout.js


// ---- Card layout, groups, and collapse (drag to rearrange) ----
// Native HTML5 drag and drop from a handle in each card or group header. Cards
// move as nodes, so their content, scroll position, and collapse state survive.
// Issue #42: cards can also live inside generic collapsible groups. The group
// model persists in GROUPS_KEY and is restored on load; Reset layout returns
// everything to the defaults.
const LAYOUT_KEY = "locaility.dashboard.layout";
const CHART_ORDER_KEY = "locaility.dashboard.chartlayout";
const GROUPS_KEY = "locaility.dashboard.groups";
const DEFAULT_ORDER = ["health", "savings", "usage", "live", "slots", "queue", "nodes", "models", "speed", "profiles", "monitor", "energy", "history"];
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
if (typeof initLiveUpcoming === "function") initLiveUpcoming();
refresh();
connect();
