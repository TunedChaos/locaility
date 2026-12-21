# tests/test_dashboard_groups.py
"""Tests for dashboard Usage Monitor collapse fix and generic card groups (issue #42).

Verifies that:
- Python's _dashboard_page() serves the exact same HTML as gateway/src/dashboard.rs.
- The Usage Monitor and Energy card bodies avoid ID-selector display overrides.
- The embedded dashboard JavaScript passes `node --check` (when node is present).
- Headless JS checks verify collapse/expand persistence, creating/renaming/deleting
  groups, moving cards across groups, reload persistence, and layout reset.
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
            "card-group-select",
            "data-drop-group",
            "function createNewGroup()",
            "function deleteGroup(gid)",
            "function startRename(g)",
            "function resetLayout()",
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
    LAYOUT_JS + "\ninitLayout(); initCollapse(); return { groups, dash, createNewGroup, deleteGroup, startRename, resetLayout };"
  );
  const api = fn(env.$, env.document, localStorage, () => { resized += 1; });
  return Object.assign(env, api, { getResized: () => resized });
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

// Move Usage Monitor and Nodes into Operations via their Move select.
const monSel = mon.querySelector(".card-group-select");
monSel.value = customId;
monSel.dispatch("change");
const nodesCard = app.dash.querySelector('[data-section-id="nodes"]');
const nodesSel = nodesCard.querySelector(".card-group-select");
nodesSel.value = customId;
nodesSel.dispatch("change");
assert.strictEqual(app.groups.get(customId).countEl.textContent, "2");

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
