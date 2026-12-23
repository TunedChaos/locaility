# tests/test_live_nodes.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Node-aware live feed tests (issue #50).

The Python unit tests mirror gateway/src/live.rs one for one: the "node"
field on LiveSlot/start_request/snapshot, the "local" fallback for empty or
omitted node names, and the slot-name sort that stays stable regardless of
node. The Node DOM round-trip tests extract the live-view section of the
dashboard JavaScript served by gateway._dashboard_page() and exercise it
against a minimal DOM harness: node badges on columns, the filter bar
(visibility, tab order, counts, aria-pressed), local vs remote filtering,
the filtered idle note, per-node sections, column DOM preservation across
refreshes, and the "Live feed" jump links from the Nodes card.

Run with:  PYTHONPATH=src:. python3 -m pytest tests/test_live_nodes.py -q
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

from locaility import gateway, live  # noqa: E402


def _extract_script(html):
    match = re.search(r"<script>(.*?)</script>", html, re.DOTALL)
    if not match:
        raise AssertionError("dashboard HTML has no <script> block")
    return match.group(1)


def _extract_live_js():
    """The live-view section of the dashboard JavaScript, from its section
    marker up to (not including) the polling refresh()."""
    script = _extract_script(gateway._dashboard_page())
    start = script.index("// ---- Live view")
    end = script.index("async function refresh()")
    return script[start:end]


# ---------------------------------------------------------------------------
# Minimal DOM harness: enough of the DOM for the live-view section, including
# a real innerHTML parser so createLiveCol's markup becomes queryable nodes.
# ---------------------------------------------------------------------------

DOM_CORE = r"""
"use strict";
const assert = require("assert");

class ClassList {
  constructor(el) { this.el = el; this.set = new Set(); }
  add(...cs) { for (const c of cs) if (c) this.set.add(c); }
  remove(...cs) { for (const c of cs) this.set.delete(c); }
  contains(c) { return this.set.has(c); }
  toggle(c, force) {
    const on = force === undefined ? !this.set.has(c) : !!force;
    if (on) this.set.add(c); else this.set.delete(c);
    return on;
  }
}

function parseInto(root, html) {
  const stack = [root];
  const re = /<(\/)?([a-zA-Z0-9]+)((?:\s+[\w-]+(?:="[^"]*")?)*)\s*(\/)?>|([^<]+)/g;
  let m;
  while ((m = re.exec(html)) !== null) {
    const top = stack[stack.length - 1];
    if (m[5] !== undefined) { top._text += m[5]; continue; }
    const tag = m[2];
    if (m[1] === "/") { if (stack.length > 1) stack.pop(); continue; }
    const child = new Elem(tag);
    const are = /([\w-]+)(?:="([^"]*)")?/g;
    let a;
    while ((a = are.exec(m[3] || "")) !== null) {
      const k = a[1];
      const v = a[2] === undefined ? "" : a[2];
      child.setAttribute(k, v);
      if (k === "class") child.className = v;
      if (k === "hidden") child.hidden = true;
    }
    top.appendChild(child);
    if (!m[4]) stack.push(child);
  }
}

class Elem {
  constructor(tag) {
    this.tagName = String(tag).toUpperCase();
    this.children = [];
    this.parentElement = null;
    this.dataset = {};
    this.attrs = {};
    this.listeners = {};
    this.classList = new ClassList(this);
    this.hidden = false;
    this.value = "";
    this.id = "";
    this.scrollTop = 0;
    this.scrollHeight = 0;
    this.clientHeight = 0;
    this._text = "";
    this._className = "";
  }
  set className(v) {
    this._className = String(v || "");
    this.classList.set = new Set(this._className.split(/\s+/).filter(Boolean));
  }
  get className() { return this._className; }
  set textContent(v) { this._text = String(v); this.children = []; }
  get textContent() {
    let s = this._text;
    for (const ch of this.children) s += ch.textContent;
    return s;
  }
  set innerHTML(v) { this.children = []; this._text = ""; parseInto(this, String(v || "")); }
  get innerHTML() { return ""; }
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
  removeChild(c) {
    const i = this.children.indexOf(c);
    if (i >= 0) this.children.splice(i, 1);
    c.parentElement = null;
    return c;
  }
  remove() { if (this.parentElement) this.parentElement.removeChild(this); }
  click() {
    this.dispatch("click", { target: this, preventDefault() {}, stopPropagation() {} });
  }
  scrollIntoView(opts) { (this._scrolled = this._scrolled || []).push(opts || {}); }
  closest(sel) {
    let n = this;
    while (n) {
      if (n.matches && n.matches(sel)) return n;
      n = n.parentElement;
    }
    return null;
  }
  addEventListener(ev, fn) { (this.listeners[ev] = this.listeners[ev] || []).push(fn); }
  dispatch(ev, payload) {
    // Events bubble: the target's listeners run first, then each ancestor's.
    const evObj = payload || { target: this, preventDefault() {}, stopPropagation() {} };
    for (let n = this; n; n = n.parentElement) {
      for (const fn of (n.listeners[ev] || []).slice()) fn(evObj);
    }
  }
  matches(sel) {
    for (const part of sel.split(",").map((s) => s.trim())) {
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
    for (const part of sel.split(",").map((s) => s.trim())) {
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

function buildLiveDom() {
  const byId = {};
  const mk = (id, cls) => {
    const el = new Elem("div");
    el.id = id;
    if (cls) el.className = cls;
    byId[id] = el;
    return el;
  };
  // The Live card: #live-section with a collapse toggle, a filter bar above
  // the grid, and the grid itself holding the initial idle note.
  const sec = new Elem("section");
  sec.id = "live-section";
  sec.className = "card dash-full";
  sec.setAttribute("data-section-id", "live");
  byId["live-section"] = sec;
  const head = new Elem("div");
  head.className = "card-head";
  const cbtn = new Elem("button");
  cbtn.className = "collapse";
  head.appendChild(cbtn);
  const body = new Elem("div");
  body.className = "card-body";
  body.id = "body-live";
  const bar = mk("live-node-bar", "live-node-bar");
  bar.hidden = true;
  const grid = mk("live-grid", "live-grid");
  const note = new Elem("div");
  note.className = "muted live-note";
  note.textContent = "No models actively serving.";
  grid.appendChild(note);
  body.append(bar, grid);
  sec.append(head, body);
  // Collapse toggle stands in for the real collapse wiring.
  cbtn.addEventListener("click", () => { sec.classList.toggle("collapsed"); });
  const nodes = mk("nodes");
  const docListeners = {};
  const document = {
    _listeners: docListeners,
    createElement: (t) => new Elem(t),
    createTextNode: (t) => {
      const n = new Elem("#text");
      n._text = String(t);
      return n;
    },
    addEventListener: (ev, fn) => { (docListeners[ev] = docListeners[ev] || []).push(fn); },
    dispatch: (ev, evObj) => { for (const fn of (docListeners[ev] || [])) fn(evObj); },
    getElementById: (id) => byId[id] || null,
  };
  return { byId, sec, cbtn, bar, grid, nodes, document, $: (id) => byId[id] || null };
}

function bootLive() {
  const env = buildLiveDom();
  const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({
    "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
  }[c]));
  const num = (v, d) => (v === undefined || v === null) ? d : v;
  const fn = new Function("$", "document", "esc", "num",
    LIVE_JS + "\ninitLiveNodeBar();\nreturn {" +
    " renderLive, renderNodeBar, layoutLive, selectLiveNode, liveCols, liveKnownNodes," +
    " get filter() { return liveNodeFilter; }," +
    " get lastLive() { return lastLive; } };");
  const api = fn(env.$, env.document, esc, num);
  // Copy plain members, but keep filter/lastLive as live getters: Object.assign
  // would flatten them into a one-time snapshot.
  Object.assign(env, {
    renderLive: api.renderLive,
    renderNodeBar: api.renderNodeBar,
    layoutLive: api.layoutLive,
    selectLiveNode: api.selectLiveNode,
    liveCols: api.liveCols,
    liveKnownNodes: api.liveKnownNodes,
  });
  Object.defineProperty(env, "filter", { get: () => api.filter });
  Object.defineProperty(env, "lastLive", { get: () => api.lastLive });
  return env;
}

function slotView(o) {
  return Object.assign({
    slot: "s", model: "m", task: null, step: null, steps_declared: null,
    round: 0, node: "local", started_at: "2026-01-01T00:00:00Z",
    elapsed_ms: 1000, tokens: 10, tok_per_s: 10.0,
    prompt_preview: "hello", prompt: "hello", output: "world",
    active: true, done: false, phase: "generating",
  }, o || {});
}
"""

SCENARIO_JS = r"""
// ---- 1. Single host: flat grid, subtle local badge, bar hidden.
let app = bootLive();
app.renderLive({ enabled: true, max_lines: 500, slots: [
  slotView({ slot: "qwen4", model: "qwen4-35b", node: "local" }),
]});
assert.strictEqual(app.bar.hidden, true, "bar hidden on a single-host setup");
assert.strictEqual(app.grid.querySelectorAll(":scope > .live-col").length, 1);
const col = app.grid.querySelector(":scope > .live-col");
assert.strictEqual(col.dataset.slot, "qwen4");
const badge = col.querySelector(".live-node");
assert.strictEqual(badge.textContent, "local");
assert.strictEqual(badge.classList.contains("live-node-worker"), false,
  "local badge keeps the subtle style");

// A slot without a node field reads as "local".
app.renderLive({ enabled: true, slots: [
  slotView({ slot: "qwen4", node: undefined }),
]});
assert.strictEqual(app.grid.querySelector(":scope > .live-col .live-node").textContent, "local");

// ---- 2. Two nodes: bar appears, tabs ordered local first, per-node sections.
const workerSlot = slotView({ slot: "worker-slot", model: "m2", node: "worker-b",
  output: "w1" });
app.renderLive({ enabled: true, slots: [
  slotView({ slot: "qwen4", model: "m1", node: "local" }),
  workerSlot,
]});
assert.strictEqual(app.bar.hidden, false, "bar shows once a second node exists");
const tabs = app.bar.querySelectorAll("[data-live-filter]");
assert.deepStrictEqual(tabs.map((t) => t.dataset.liveFilter),
  ["all", "local", "worker-b"], "All first, then local, then alphabetical");
assert.strictEqual(tabs[0].getAttribute("aria-pressed"), "true", "All active by default");
assert.strictEqual(tabs[1].getAttribute("aria-pressed"), "false");
const counts = app.bar.querySelectorAll(".live-node-count");
assert.deepStrictEqual(counts.map((c) => c.textContent), ["2", "1", "1"]);
const sections = app.grid.querySelectorAll(":scope > .live-node-section");
assert.strictEqual(sections.length, 2, "one section per feeding node");
assert.strictEqual(sections[0].dataset.node, "local", "local section first");
assert.strictEqual(sections[1].dataset.node, "worker-b");
const head0 = sections[0].querySelector(".live-node-heading");
assert(head0.textContent.includes("Local host"), "local section heading label");
assert(head0.textContent.includes("1 feed"), "local section feed count");
const head1 = sections[1].querySelector(".live-node-heading");
assert(head1.textContent.includes("Worker node"), "worker section heading label");
assert.strictEqual(app.grid.querySelectorAll(":scope > .live-col").length, 0,
  "sectioned view keeps columns inside their sections");
const wCol = sections[1].querySelector(".live-node-grid").querySelector(":scope > .live-col");
assert.strictEqual(wCol.dataset.slot, "worker-slot");
const wBadge = wCol.querySelector(".live-node");
assert.strictEqual(wBadge.textContent, "worker-b");
assert.strictEqual(wBadge.classList.contains("live-node-worker"), true,
  "remote badge gets the distinct worker style");

// ---- 3. Refresh reuses the column node and only updates text in place.
app.renderLive({ enabled: true, slots: [
  slotView({ slot: "qwen4", model: "m1", node: "local", output: "w2" }),
  slotView({ slot: "worker-slot", model: "m2", node: "worker-b", output: "w1 more" }),
]});
const sections2 = app.grid.querySelectorAll(":scope > .live-node-section");
const wCol2 = sections2[1].querySelector(".live-node-grid").querySelector(":scope > .live-col");
assert.strictEqual(wCol2, wCol, "column node reused, never rebuilt");
assert(wCol.querySelector(".live-output pre").textContent.includes("w1 more"),
  "output updated in place");
assert.strictEqual(app.grid.querySelectorAll(":scope > .live-col").length, 0);

// ---- 4. Filtering to a node: flat grid with only that node's columns.
const localTab = app.bar.querySelector('[data-live-filter="local"]');
localTab.dispatch("click", { target: localTab });
assert.strictEqual(app.filter, "local", "filter switches on tab click");
// The bar re-renders on every filter change, so re-query the pressed tab.
assert.strictEqual(
  app.bar.querySelector('[data-live-filter="local"]').getAttribute("aria-pressed"),
  "true", "clicked tab shows pressed");
assert.strictEqual(
  app.bar.querySelector('[data-live-filter="all"]').getAttribute("aria-pressed"),
  "false", "All unpresses");
const flatCols = app.grid.querySelectorAll(":scope > .live-col");
assert.strictEqual(flatCols.length, 1, "only the local column shows");
assert.strictEqual(flatCols[0].dataset.slot, "qwen4");
assert.strictEqual(app.grid.querySelectorAll(":scope > .live-node-section").length, 0,
  "sections drop when filtering to one node");
assert.strictEqual(app.grid.querySelectorAll(":scope > .live-note").length, 0,
  "no idle note while the node has feeds");
assert.strictEqual(app.bar.hidden, false, "filter bar survives filtering");
// The hidden column leaves the grid (into a detached section subtree) but is
// never destroyed; STEP 5 reattaches the very same node.
assert.notStrictEqual(wCol.parentElement, app.grid, "hidden column leaves the grid");
assert.deepStrictEqual(
  app.grid.querySelectorAll(".live-col").map((c) => c.dataset.slot),
  ["qwen4"], "only the local column stays visible");

// ---- 5. Switching to a remote node shows its column, same node object.
const workerTab = app.bar.querySelector('[data-live-filter="worker-b"]');
workerTab.dispatch("click", { target: workerTab });
assert.strictEqual(app.filter, "worker-b");
const remoteCols = app.grid.querySelectorAll(":scope > .live-col");
assert.strictEqual(remoteCols.length, 1);
assert.strictEqual(remoteCols[0], wCol, "same column object reattached");
assert.strictEqual(remoteCols[0].parentElement, app.grid);

// ---- 6. A node that goes idle keeps the bar and shows the idle note.
app.renderLive({ enabled: true, slots: [
  slotView({ slot: "qwen4", model: "m1", node: "local", output: "w3" }),
]});
assert.strictEqual(app.filter, "worker-b", "filter kept across refreshes");
const idleNote = app.grid.querySelector(":scope > .live-note");
assert(idleNote, "idle note shown for the empty filtered node");
assert.strictEqual(idleNote.textContent, "No active feeds on worker-b.");
assert.strictEqual(app.bar.hidden, false, "bar stays while a node is filtered");
assert(app.liveKnownNodes.has("worker-b"), "known nodes remember the idle node");

// The tab counts drop to zero for the idle node.
const idleCounts = app.bar.querySelectorAll(".live-node-count");
assert.deepStrictEqual(idleCounts.map((c) => c.textContent), ["1", "1", "0"]);

// ---- 7. A selected node that disappears entirely falls back to All.
app.liveKnownNodes.delete("worker-b");
app.renderLive({ enabled: true, slots: [
  slotView({ slot: "qwen4", model: "m1", node: "local" }),
]});
assert.strictEqual(app.filter, "all", "gone node falls back to All");
assert.strictEqual(app.grid.querySelectorAll(":scope > .live-col").length, 1);

// ---- 8. Back to a single host: sections gone, bar hidden again.
assert.strictEqual(app.bar.hidden, true, "bar hidden again on a single host");
assert.strictEqual(app.grid.querySelectorAll(":scope > .live-node-section").length, 0);
assert.strictEqual(app.grid.querySelectorAll(":scope > .live-col").length, 1,
  "flat grid returns for the single host");

// ---- 9. Empty payload with a known remote node: bar shows, All tab active.
app.liveKnownNodes.add("worker-c");
app.renderLive({ enabled: true, slots: [] });
assert.strictEqual(app.bar.hidden, false);
assert(app.bar.querySelector('[data-live-filter="worker-c"]'), "idle worker gets a tab");
assert.strictEqual(app.grid.querySelector(":scope > .live-note").textContent,
  "No models actively serving.");

// ---- 10. "Live feed" jump links: select the node, expand, scroll into view.
app.liveKnownNodes.add("worker-b");
app.renderLive({ enabled: true, slots: [
  slotView({ slot: "qwen4", model: "m1", node: "local" }),
  slotView({ slot: "worker-slot", model: "m2", node: "worker-b", output: "j1" }),
]});
app.sec.classList.add("collapsed");
const jump = new Elem("button");
jump.className = "head-action node-live-jump";
jump.setAttribute("data-live-node", "worker-b");
app.nodes.appendChild(jump);
app.document.dispatch("click", { target: jump });
assert.strictEqual(app.filter, "worker-b", "jump link selects the node");
assert.strictEqual(app.sec.classList.contains("collapsed"), false,
  "jump link expands a collapsed Live card");
const scrolled = app.sec._scrolled || [];
assert.strictEqual(scrolled.length, 1, "jump link scrolls the Live card into view");
assert.strictEqual(scrolled[0].behavior, "smooth");
assert.strictEqual(scrolled[0].block, "start");
const jumpCols = app.grid.querySelectorAll(":scope > .live-col");
assert.strictEqual(jumpCols.length, 1);
assert.strictEqual(jumpCols[0].dataset.slot, "worker-slot");

// A jump link for the local host selects "local".
const jumpLocal = new Elem("button");
jumpLocal.className = "head-action node-live-jump";
jumpLocal.setAttribute("data-live-node", "local");
app.document.dispatch("click", { target: jumpLocal });
assert.strictEqual(app.filter, "local");
assert.strictEqual(app.grid.querySelectorAll(":scope > .live-col").length, 1,
  "local jump shows the local column");

console.log("dashboard-live-nodes-smoke: ok");
"""


class LiveNodeParityTests(unittest.TestCase):
    """Mirror gateway/src/live.rs node tests one for one."""

    def test_node_defaults_to_local(self):
        tracker = live.LiveTracker()
        tracker.start_request("s1", "m", prompt_text="p")
        snap = tracker.snapshot()
        self.assertEqual(snap[0]["node"], "local")

    def test_empty_node_falls_back_to_local(self):
        tracker = live.LiveTracker()
        tracker.start_request("s1", "m", node="", prompt_text="p")
        self.assertEqual(tracker.snapshot()[0]["node"], "local")

    def test_node_reports_owner(self):
        tracker = live.LiveTracker()
        tracker.start_request("s1", "m", node="worker-b", prompt_text="p")
        tracker.start_request("s2", "m", node="worker-a", prompt_text="p")
        snap = tracker.snapshot()
        self.assertEqual(snap[0]["node"], "worker-b")
        self.assertEqual(snap[1]["node"], "worker-a")

    def test_snapshot_sort_stays_slot_order(self):
        tracker = live.LiveTracker()
        tracker.start_request("s2", "m", node="worker-a")
        tracker.start_request("s3", "m", node="local")
        tracker.start_request("s1", "m", node="worker-b")
        snap = tracker.snapshot()
        self.assertEqual([e["slot"] for e in snap], ["s1", "s2", "s3"])
        self.assertEqual([e["node"] for e in snap],
                         ["worker-b", "worker-a", "local"])

    def test_live_slot_node_fallback(self):
        self.assertEqual(live.LiveSlot("s", "m").node, "local")
        self.assertEqual(live.LiveSlot("s", "m", node="").node, "local")
        self.assertEqual(live.LiveSlot("s", "m", node="worker-a").node, "worker-a")
        self.assertEqual(live.LiveSlot("s", "m").snapshot_json()["node"], "local")

    def test_python_dashboard_page_has_node_feed_markers(self):
        # The page Python serves must carry the node-aware live markers, so
        # gateway.py's _dashboard_page() extraction stays in sync with
        # gateway/src/dashboard.rs.
        html = gateway._dashboard_page()
        for marker in (
            'id="live-node-bar"',
            "liveKnownNodes",
            "renderNodeBar",
            "data-live-filter",
            "live-node-section",
            "live-node-heading",
            "live-node-grid",
            "node-live-jump",
            "data-live-node",
            "No active feeds on ",
            "function selectLiveNode",
            "initLiveNodeBar();",
        ):
            self.assertIn(marker, html)


@unittest.skipUnless(shutil.which("node"), "node not installed")
class LiveNodeDomTests(unittest.TestCase):
    def test_node_feed_dom_round_trip(self):
        live_js = _extract_live_js()
        full_code = "const LIVE_JS = %r;\n%s%s" % (
            live_js, DOM_CORE, SCENARIO_JS)
        with tempfile.NamedTemporaryFile(
                "w", suffix=".js", delete=False, encoding="utf-8") as tf:
            tf.write(full_code)
            path = tf.name
        try:
            proc = subprocess.run(
                ["node", path], capture_output=True, text=True, check=False)
        finally:
            os.unlink(path)
        self.assertEqual(
            proc.returncode, 0,
            "live-node DOM round trip failed:\nSTDOUT:\n%s\nSTDERR:\n%s"
            % (proc.stdout, proc.stderr))
        self.assertIn("dashboard-live-nodes-smoke: ok", proc.stdout)


if __name__ == "__main__":
    unittest.main()