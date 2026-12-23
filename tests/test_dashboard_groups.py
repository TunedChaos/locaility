# tests/test_dashboard_groups.py
"""Tests for dashboard Usage Monitor collapse fix, generic card groups (issue #42),
and the issue #49 grouping UX polish.

Verifies that:
- Python's _dashboard_page() serves the exact same HTML as gateway/src/dashboard.rs.
- The Usage Monitor and Energy card bodies avoid ID-selector display overrides.
- The per-card .card-group-select dropdown is gone; empty groups render a dashed
  "Drop cards here" drop-zone card and #dash ends with a new-group drop placeholder.
- The embedded dashboard JavaScript passes `node --check` (when node is present).
- Headless JS checks verify collapse/expand persistence, creating/renaming/deleting
  groups, full-header drag-and-drop into and out of groups, the interactive-child
  drag guard, the non-nesting guard, keyboard group moves (Shift+arrows), the
  new-group placeholder drop, reload persistence, and layout reset.
"""

import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "src"))

from locaility import gateway  # noqa: E402


def _extract_script(html):
    match = re.search(r"<script>(.*?)</script>", html, re.DOTALL)
    if not match:
        raise AssertionError("dashboard HTML has no <script> block")
    return match.group(1)


class DashboardCardGroupsTests(unittest.TestCase):
    def test_python_dashboard_matches_rust_and_has_collapse_fix_and_groups(self):
        html = gateway._dashboard_page()
        rs_path = os.path.join(ROOT, "gateway", "src", "dashboard.rs")
        with open(rs_path, encoding="utf-8") as fh:
            rs_text = fh.read()
        start = rs_text.index('r##"') + 4
        end = rs_text.index('"##;', start)
        self.assertEqual(html, rs_text[start:end])

        # Issue #42 collapse CSS fix: no ID-specificity flex override on monitor/energy.
        self.assertNotIn("#body-monitor, #body-energy { display: flex;", html)
        self.assertIn(".card-body.stack { display: flex;", html)
        self.assertIn('class="card-body stack" id="body-monitor"', html)
        self.assertIn('class="card-body stack" id="body-energy"', html)
        self.assertIn(
            "[data-section-id].collapsed > .card-body, .card-body[hidden] { display: none !important; }",
            html,
        )

        # Issue #42 generic card group controls and persistence markers.
        for marker in (
            "locaility.dashboard.groups",
            'id="add-group"',
            'id="new-group-name"',
            "card-group",
            "group-rename",
            "group-delete",
            "data-drop-group",
            "function createNewGroup()",
            "function deleteGroup(gid)",
            "function startRename(g)",
            "function resetLayout()",
        ):
            self.assertIn(marker, html)

        # Issue #49: the per-card group dropdown is gone entirely.
        self.assertNotIn("card-group-select", html)

        # Issue #49 markers: empty-group drop zone, new-group placeholder,
        # full-header drag with interactive-child guard, keyboard group moves.
        for marker in (
            'id="new-group-drop"',
            "Drop a card here to create a new group",
            "Drop cards here",
            "function bindHeaderDrag(header, node, id)",
            "DRAG_BLOCK_SELECTOR",
            "function moveCardGroup(card, dir)",
            "function bindNewGroupDrop()",
            "cursor: grab;",
            "cursor: grabbing;",
            "border: 1px dashed #30363d",
        ):
            self.assertIn(marker, html)

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_embedded_js_syntax_valid(self):
        script = _extract_script(gateway._dashboard_page())
        with tempfile.NamedTemporaryFile("w", suffix=".js", delete=False, encoding="utf-8") as tf:
            tf.write(script)
            path = tf.name
        try:
            proc = subprocess.run(
                ["node", "--check", path],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
        finally:
            os.unlink(path)

    @unittest.skipUnless(shutil.which("node"), "node not installed")
    def test_collapse_and_groups_round_trip_in_node(self):
        script = _extract_script(gateway._dashboard_page())
        # Extract the layout/groups/collapse section cleanly and exercise its
        # pure state transitions against a minimal localStorage + DOM harness.
        idx = script.index("// ---- Card layout, groups, and collapse")
        end_idx = script.index("initToken();", idx)
        layout_js = script[idx:end_idx]

        harness = r"""
"use strict";
const assert = require("assert");

class ClassList {
  constructor(el) { this.el = el; this.set = new Set(); }
  add(...cs) { for (const c of cs) if (c) this.set.add(c); this._sync(); }
  remove(...cs) { for (const c of cs) this.set.delete(c); this._sync(); }
  contains(c) { return this.set.has(c); }
  toggle(c, force) {
    const on = force === undefined ? !this.set.has(c) : !!force;
    if (on) this.set.add(c); else this.set.delete(c);
    this._sync();
    return on;
  }
  _sync() { this.el._className = [...this.set].join(" "); }
}

class Elem {
  constructor(tag) {
    this.tagName = tag.toUpperCase();
    this.children = [];
    this.parentElement = null;
    this.dataset = {};
    this.attrs = {};
    this.listeners = {};
    this.classList = new ClassList(this);
    this.hidden = false;
    this.textContent = "";
    this.value = "";
    this.id = "";
  }
  set className(v) {
    this.classList.set = new Set(String(v || "").split(/\s+/).filter(Boolean));
    this._className = v;
  }
  get className() { return this._className || ""; }
  set innerHTML(v) {
    this.children = [];
    if (v && v.includes("collapse-label")) {
      const sp = new Elem("span");
      sp.className = "collapse-label";
      sp.textContent = "Collapse";
      this.appendChild(sp);
    }
  }
  get options() { return this.children.filter(c => c.tagName === "OPTION"); }
  setAttribute(k, v) {
    this.attrs[k] = String(v);
    if (k.startsWith("data-")) {
      const key = k.slice(5).replace(/-([a-z])/g, (_, ch) => ch.toUpperCase());
      this.dataset[key] = String(v);
    }
  }
  getAttribute(k) {
    if (k in this.attrs) return this.attrs[k];
    if (k.startsWith("data-")) {
      const key = k.slice(5).replace(/-([a-z])/g, (_, ch) => ch.toUpperCase());
      return key in this.dataset ? this.dataset[key] : null;
    }
    return null;
  }
  appendChild(c) {
    if (c.parentElement) c.parentElement.removeChild(c);
    c.parentElement = this;
    this.children.push(c);
    return c;
  }
  append(...cs) { for (const c of cs) this.appendChild(c); }
  insertBefore(c, ref) {
    if (!ref) return this.appendChild(c);
    if (c.parentElement) c.parentElement.removeChild(c);
    const i = this.children.indexOf(ref);
    c.parentElement = this;
    if (i < 0) this.children.push(c); else this.children.splice(i, 0, c);
    return c;
  }
  removeChild(c) {
    const i = this.children.indexOf(c);
    if (i >= 0) this.children.splice(i, 1);
    c.parentElement = null;
    return c;
  }
  remove() { if (this.parentElement) this.parentElement.removeChild(this); }
  replaceWith(other) {
    if (!this.parentElement) return;
    this.parentElement.insertBefore(other, this);
    this.remove();
  }
  focus() {}
  select() {}
  get lastChild() { return this.children[this.children.length - 1] || null; }
  closest(sel) {
    let n = this;
    while (n) {
      if (n.matches(sel)) return n;
      n = n.parentElement;
    }
    return null;
  }
  addEventListener(ev, fn) { (this.listeners[ev] = this.listeners[ev] || []).push(fn); }
  dispatch(ev, payload) { for (const fn of (this.listeners[ev] || [])) fn(payload || { preventDefault() {}, stopPropagation() {} }); }
  matches(sel) {
    for (const part of sel.split(",").map(s => s.trim())) {
      if (this._matchOne(part)) return true;
    }
    return false;
  }
  _matchOne(sel) {
    let s = sel.replace(/^:scope\s*>\s*/, "");
    if (s.includes(" ")) {
      const toks = s.split(/\s+/);
      const last = toks[toks.length - 1];
      if (!this._matchSimple(last)) return false;
      let p = this.parentElement;
      while (p) {
        if (p._matchSimple(toks[0])) return true;
        p = p.parentElement;
      }
      return false;
    }
    return this._matchSimple(s);
  }
  _matchSimple(s) {
    const tagM = s.match(/^[a-zA-Z][a-zA-Z0-9-]*/);
    if (tagM) {
      if (this.tagName !== tagM[0].toUpperCase()) return false;
      s = s.slice(tagM[0].length);
    }
    const idM = s.match(/^#([a-zA-Z0-9_-]+)/);
    if (idM) {
      if (this.id !== idM[1]) return false;
      s = s.slice(idM[0].length);
    }
    const attrM = s.match(/\[([^\]=]+)(?:="([^"]*)")?\]/);
    if (attrM) {
      const got = this.getAttribute(attrM[1]);
      if (attrM[2] === undefined ? got === null : got !== attrM[2]) return false;
      s = s.replace(attrM[0], "");
    }
    for (const cls of (s.match(/\.([a-zA-Z0-9_-]+)/g) || [])) {
      if (!this.classList.contains(cls.slice(1))) return false;
    }
    return true;
  }
  querySelectorAll(sel) {
    const out = [];
    for (const part of sel.split(",").map(s => s.trim())) {
      const direct = part.startsWith(":scope >");
      const clean = part.replace(/^:scope\s*>\s*/, "");
      if (direct && clean.includes(" ")) {
        const [first, ...rest] = clean.split(/\s+/);
        for (const ch of this.children) {
          if (ch._matchSimple(first)) {
            for (const sub of ch.querySelectorAll(rest.join(" "))) out.push(sub);
          }
        }
      } else if (direct) {
        for (const ch of this.children) if (ch._matchSimple(clean)) out.push(ch);
      } else {
        const walk = (n) => {
          for (const ch of n.children) {
            if (ch._matchOne(clean)) out.push(ch);
            walk(ch);
          }
        };
        walk(this);
      }
    }
    return out;
  }
  querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
}

const store = {};
const localStorage = {
  getItem: (k) => (k in store ? store[k] : null),
  setItem: (k, v) => { store[k] = String(v); },
  removeItem: (k) => { delete store[k]; },
};

function makeCard(id, title) {
  const card = new Elem("div");
  card.className = "card";
  card.setAttribute("data-section-id", id);
  card.setAttribute("data-default", "open");
  const head = new Elem("div");
  head.className = "card-head";
  const h2 = new Elem("h2");
  h2.textContent = title;
  const btn = new Elem("button");
  btn.className = "collapse";
  btn.innerHTML = '<span class="collapse-label">Collapse</span>';
  head.append(h2, btn);
  const body = new Elem("div");
  body.className = id === "monitor" || id === "energy" ? "card-body stack" : "card-body";
  body.id = "body-" + id;
  card.append(head, body);
  return card;
}

function makeHistoryGroup() {
  const sec = new Elem("section");
  sec.className = "card-group graphs dash-full";
  sec.setAttribute("data-section-id", "history");
  sec.setAttribute("data-group-id", "history");
  sec.setAttribute("data-default", "open");
  const bar = new Elem("div");
  bar.className = "gbar group-head";
  const h2 = new Elem("h2"); h2.className = "group-title"; h2.textContent = "History";
  const cnt = new Elem("span"); cnt.className = "pill group-count"; cnt.textContent = "3";
  const ren = new Elem("button"); ren.className = "group-rename";
  const del = new Elem("button"); del.className = "group-delete";
  const col = new Elem("button"); col.className = "collapse"; col.innerHTML = '<span class="collapse-label">Collapse</span>';
  bar.append(h2, cnt, ren, del, col);
  const body = new Elem("div");
  body.className = "card-body group-body grid charts";
  body.id = "body-history";
  body.setAttribute("data-drop-group", "history");
  body.append(makeCard("share", "Share"), makeCard("effort", "Effort"), makeCard("load", "Load"));
  sec.append(bar, body);
  return sec;
}

function buildDom() {
  const byId = {};
  const dash = new Elem("div"); dash.id = "dash"; byId["dash"] = dash;
  for (const [id, title] of [
    ["health", "Health"], ["savings", "Savings"], ["usage", "Usage"], ["live", "Live"],
    ["slots", "Slots"], ["queue", "Queue"], ["nodes", "Nodes"], ["models", "Models"],
    ["monitor", "Usage Monitor"], ["energy", "Energy"],
  ]) dash.appendChild(makeCard(id, title));
  dash.appendChild(makeHistoryGroup());
  const ph = new Elem("div");
  ph.id = "new-group-drop";
  ph.className = "muted";
  ph.textContent = "Drop a card here to create a new group";
  dash.appendChild(ph);
  byId["new-group-drop"] = ph;
  const addBtn = new Elem("button"); addBtn.id = "add-group"; byId["add-group"] = addBtn;
  const nameInput = new Elem("input"); nameInput.id = "new-group-name"; byId["new-group-name"] = nameInput;
  const resetBtn = new Elem("button"); resetBtn.id = "reset-layout"; byId["reset-layout"] = resetBtn;
  const document = {
    createElement: (t) => new Elem(t),
    getElementById: (id) => byId[id] || null,
    querySelectorAll: (sel) => dash.querySelectorAll(sel),
    querySelector: (sel) => dash.querySelector(sel),
  };
  return { dash, document, $: (id) => byId[id] || null, addBtn, nameInput, resetBtn };
}

function boot() {
  const env = buildDom();
  let resized = 0;
  const fn = new Function(
    "$", "document", "localStorage", "scheduleChartResize",
    LAYOUT_JS + "\ninitLayout(); initCollapse(); return { groups, dash, createNewGroup, deleteGroup, startRename, resetLayout, moveCardGroup };"
  );
  const api = fn(env.$, env.document, localStorage, () => { resized += 1; });
  return Object.assign(env, api, { getResized: () => resized });
}

// ---- Drag simulation helpers (issue #49) ----
function dragEv(target, extra) {
  let prevented = false;
  const ev = {
    target: target,
    preventDefault() { prevented = true; },
    stopPropagation() {},
    dataTransfer: { effectAllowed: "", dropEffect: "", setData() {}, setDragImage() {} },
    get defaultPrevented() { return prevented; },
  };
  return Object.assign(ev, extra || {});
}

function cardHead(card) { return card.querySelector(":scope > .card-head"); }

function startDrag(card) { cardHead(card).dispatch("dragstart", dragEv(cardHead(card))); }

function endDrag(card) { cardHead(card).dispatch("dragend", dragEv(cardHead(card))); }

function dropOn(el) {
  el.dispatch("dragover", dragEv(el));
  el.dispatch("drop", dragEv(el));
}

function dragCardInto(card, targetEl) {
  startDrag(card);
  dropOn(targetEl);
  endDrag(card);
}

// 1. Usage Monitor collapse toggles .collapsed, body.hidden, aria-expanded, and persists.
let app = boot();
const mon = app.dash.querySelector('[data-section-id="monitor"]');
const monBtn = mon.querySelector(":scope > .card-head .collapse");
const monBody = mon.querySelector(":scope > .card-body");
assert.strictEqual(mon.classList.contains("collapsed"), false);
assert.strictEqual(monBody.hidden, false);
monBtn.dispatch("click");
assert.strictEqual(mon.classList.contains("collapsed"), true);
assert.strictEqual(monBody.hidden, true);
assert.strictEqual(monBtn.getAttribute("aria-expanded"), "false");
assert.strictEqual(JSON.parse(store["locaility.dashboard.collapsed"]).monitor, true);

// 2. Create custom group, rename it, move monitor & nodes into it, collapse it.
app.nameInput.value = "Ops";
app.addBtn.dispatch("click");
const customId = [...app.groups.keys()].find(k => k !== "history");
assert(customId, "custom group created");
assert.strictEqual(app.groups.get(customId).titleEl.textContent, "Ops");

// Rename inline via Enter.
app.startRename(app.groups.get(customId));
const renInput = app.groups.get(customId).el.querySelector(".group-rename-input");
assert(renInput, "inline rename input shown");
renInput.value = "Operations";
renInput.dispatch("keydown", { key: "Enter", preventDefault() {} });
assert.strictEqual(app.groups.get(customId).titleEl.textContent, "Operations");

// Move Usage Monitor and Nodes into Operations by dragging their full headers
// (issue #49 replaces the old per-card group dropdown).
const nodesCard = app.dash.querySelector('[data-section-id="nodes"]');
const opsBody = app.groups.get(customId).body;
assert(cardHead(mon).draggable === true, "card header is the drag surface");
dragCardInto(mon, opsBody);
dragCardInto(nodesCard, opsBody);
assert.strictEqual(app.groups.get(customId).countEl.textContent, "2");
assert.strictEqual(mon.parentElement, opsBody);
assert.strictEqual(mon.classList.contains("dragging"), false);

// Interactive-child guard: a dragstart originating on the Collapse button
// never starts a drag, while dragging from the grip handle itself still works.
const guardEv = dragEv(monBtn);
cardHead(mon).dispatch("dragstart", guardEv);
assert.strictEqual(guardEv.defaultPrevented, true, "guard blocks drag on buttons");
assert.strictEqual(mon.classList.contains("dragging"), false);
assert.strictEqual(app.dash.querySelector('[data-section-id="monitor"]').parentElement, opsBody);
const gripEv = dragEv(mon.querySelector(":scope > .card-head .drag-handle"));
cardHead(mon).dispatch("dragstart", gripEv);
assert.strictEqual(gripEv.defaultPrevented, false, "dragging from grip handle is allowed");
assert.strictEqual(mon.classList.contains("dragging"), true);
endDrag(mon);

// Empty group drop-zone card: create a group with no name (starts in inline
// rename mode), then drag a card onto its dashed "Drop cards here" zone.
app.nameInput.value = "";
app.addBtn.dispatch("click");
const emptyId = [...app.groups.keys()].filter(k => k !== "history" && k !== customId).pop();
assert(emptyId, "second custom group created");
const emptyG = app.groups.get(emptyId);
assert(emptyG.emptyEl, "empty group has a drop-zone card");
assert.strictEqual(emptyG.emptyEl.textContent, "Drop cards here");
const savings = app.dash.querySelector('[data-section-id="savings"]');
dragCardInto(savings, emptyG.body);
assert.strictEqual(emptyG.countEl.textContent, "1");
assert.strictEqual(savings.parentElement, emptyG.body);
assert.strictEqual(emptyG.emptyEl.hidden, true, "drop-zone card hides once filled");

// New-group placeholder: dropping a card on the dashed #new-group-drop
// placeholder at the end of #dash creates a new group containing that card.
const ph = app.dash.querySelector("#new-group-drop");
assert(ph, "new-group drop placeholder exists");
const live = app.dash.querySelector('[data-section-id="live"]');
dragCardInto(live, ph);
const phGroup = [...app.groups.values()].find(g => g.body.children.includes(live));
assert(phGroup, "placeholder drop created a group holding the card");
assert.strictEqual(phGroup.countEl.textContent, "1");
assert.strictEqual(app.dash.lastChild, ph, "placeholder stays pinned last in #dash");

// Ungroup: dragging a card out of its group onto the #dash background
// returns it to the top level.
startDrag(live);
dropOn(app.dash);
endDrag(live);
assert.strictEqual(live.parentElement, app.dash, "card ungrouped onto #dash");
assert.strictEqual(phGroup.countEl.textContent, "0");
assert.strictEqual(app.dash.lastChild, ph, "placeholder still last after ungroup");

// Non-nesting guard: dragging one group over another group's body is
// refused; groups only reorder among #dash children.
const emptySec = emptyG.el;
const histBody = app.groups.get("history").body;
emptySec.querySelector(":scope > .gbar").dispatch("dragstart", dragEv(emptySec.querySelector(":scope > .gbar")));
const nestOver = dragEv(histBody);
histBody.dispatch("dragover", nestOver);
assert.strictEqual(nestOver.defaultPrevented, false, "group body refuses group drops");
histBody.dispatch("drop", dragEv(histBody));
assert.strictEqual(emptySec.parentElement, app.dash, "group never nests inside another group");
emptySec.querySelector(":scope > .gbar").dispatch("dragend", dragEv(emptySec.querySelector(":scope > .gbar")));

// Keyboard group moves (issue #49): Shift+ArrowDown/Up move a card into the
// next/previous group; out of the first group it ungroups.
const monHandle = mon.querySelector(":scope > .card-head .drag-handle");
assert(monHandle, "card grip handle exists for keyboard moves");
monHandle.dispatch("keydown", { key: "ArrowDown", shiftKey: true, preventDefault() {} });
assert.strictEqual(mon.parentElement, emptyG.body, "Shift+Down moves card into the next group");
monHandle.dispatch("keydown", { key: "ArrowUp", shiftKey: true, preventDefault() {} });
assert.strictEqual(mon.parentElement, app.groups.get(customId).body, "Shift+Up moves card back to the previous group");
// A card in the first group ungroups with Shift+Up.
const share = app.dash.querySelector('[data-section-id="share"]');
assert.strictEqual(share.parentElement, app.groups.get("history").body);
const shareHandle = share.querySelector(":scope > .card-head .drag-handle");
shareHandle.dispatch("keydown", { key: "ArrowUp", shiftKey: true, preventDefault() {} });
assert.strictEqual(share.parentElement, app.dash, "Shift+Up out of the first group ungroups the card");

// Collapse the Operations group.
const opsBtn = app.groups.get(customId).el.querySelector(":scope > .gbar .collapse");
opsBtn.dispatch("click");
assert.strictEqual(app.groups.get(customId).el.classList.contains("collapsed"), true);
assert.strictEqual(app.groups.get(customId).body.hidden, true);

// 3. Simulated reload restores Operations, its members, and collapsed states.
app = boot();
assert(app.groups.has(customId), "custom group restored after reload");
assert.strictEqual(app.groups.get(customId).titleEl.textContent, "Operations");
assert.strictEqual(app.groups.get(customId).el.classList.contains("collapsed"), true);
assert.strictEqual(app.groups.get(customId).countEl.textContent, "2");
const monAfter = app.dash.querySelector('[data-section-id="monitor"]');
assert.strictEqual(monAfter.classList.contains("collapsed"), true);
assert.strictEqual(monAfter.parentElement, app.groups.get(customId).body);
// The placeholder is never persisted and is present after reload.
assert(app.dash.querySelector("#new-group-drop"), "placeholder survives reload");
assert.strictEqual(app.dash.lastChild, app.dash.querySelector("#new-group-drop"));

// 4. Delete Operations group: member cards return safely to top-level #dash.
app.deleteGroup(customId);
assert.strictEqual(app.groups.has(customId), false);
assert.strictEqual(monAfter.parentElement, app.dash);

// 5. Reset layout restores default History group and expands all cards.
app.resetBtn.dispatch("click");
assert.strictEqual(app.groups.size, 1);
assert(app.groups.has("history"));
assert.strictEqual(app.groups.get("history").countEl.textContent, "3");
assert.strictEqual(monAfter.classList.contains("collapsed"), false);
assert.strictEqual(monAfter.querySelector(":scope > .card-body").hidden, false);
assert.strictEqual(store["locaility.dashboard.groups"], undefined);
assert.strictEqual(app.dash.lastChild, app.dash.querySelector("#new-group-drop"), "placeholder last after reset");
console.log("dashboard-groups-smoke: ok");
"""
        full_code = f"const LAYOUT_JS = {layout_js!r};\n" + harness
        with tempfile.NamedTemporaryFile("w", suffix=".js", delete=False, encoding="utf-8") as tf:
            tf.write(full_code)
            path = tf.name
        try:
            proc = subprocess.run(
                ["node", path],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
            self.assertIn("dashboard-groups-smoke: ok", proc.stdout)
        finally:
            os.unlink(path)


if __name__ == "__main__":
    unittest.main()
