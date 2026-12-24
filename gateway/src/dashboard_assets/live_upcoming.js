// gateway/src/dashboard_assets/live_upcoming.js
// Issues #45 and #46: Upcoming queued prompts viewer, inline-confirmed cancel,
// and crash-recovered interrupted prompt list inside the Live card.
(function () {
  "use strict";

  var upcoming = [];
  var interrupted = [];
  var selectedRequestId = null;
  var pendingCancelId = null;
  var userCollapsed = false;
  var expanded = false;
  var promptExpanded = false;
  var prevTotal = 0;
  var statusMsg = "";
  var statusTimer = null;
  var lastHead = null;
  var lastBody = null;

  function el() { return $("live-upcoming"); }

  function selIdx() {
    for (var i = 0; i < upcoming.length; i++) {
      if (upcoming[i] && upcoming[i].request_id === selectedRequestId) return i;
    }
    return -1;
  }

  function fmtWait(ms) {
    var s = Math.max(0, Math.round((Number(ms) || 0) / 1000));
    return s >= 60 ? Math.floor(s / 60) + "m " + (s % 60) + "s" : s + "s";
  }

  function snippet(r) {
    var s = String((r && (r.prompt_preview || r.prompt)) || "").replace(/\s+/g, " ").trim();
    return s.length > 84 ? s.slice(0, 84) + "..." : s;
  }

  function metaLabel(r) {
    var parts = [];
    if (r && r.agent) parts.push(r.agent);
    if (r && r.task) parts.push(r.task);
    return parts.join("/");
  }

  function pill(k, v) {
    return '<span class="pill live-up-pill"><span class="muted">' + esc(k) + "</span> " + esc(v) + "</span>";
  }

  function headerHTML() {
    var q = upcoming.length, n = interrupted.length;
    var label = "Upcoming (" + q + " queued" + (n > 0 ? ", " + n + " interrupted" : "") + ")";
    var h = '<button id="live-upcoming-toggle" class="live-up-toggle" type="button" aria-expanded="' +
      (expanded ? "true" : "false") + '"><span class="chevron" aria-hidden="true">' +
      (expanded ? "\u25BE" : "\u25B8") + "</span> " + esc(label) + "</button>";
    if (statusMsg) {
      h += '<span class="live-up-status" role="status">' + esc(statusMsg) + "</span>";
    }
    return h;
  }

  function bodyHTML() {
    if (!expanded) return "";
    var h = '<div class="live-up-body">';
    var i = selIdx();
    var cur = i >= 0 ? upcoming[i] : null;
    if (cur) {
      h += '<div class="live-up-controls"><select id="live-upcoming-select" aria-label="Select queued prompt">';
      for (var k = 0; k < upcoming.length; k++) {
        var r = upcoming[k];
        if (!r) continue;
        var pos = r.position != null ? r.position : (k + 1);
        var who = metaLabel(r);
        var optLabel = "#" + pos + " | " + (r.model || "?") + " | " + fmtWait(r.wait_ms) +
          (who ? " | " + who : "") + (snippet(r) ? " | " + snippet(r) : "");
        h += '<option value="' + esc(r.request_id) + '"' +
          (r.request_id === selectedRequestId ? " selected" : "") + ">" + esc(optLabel) + "</option>";
      }
      h += "</select>";
      var prevDis = i <= 0 || upcoming.length <= 1 ? " disabled" : "";
      var nextDis = i >= upcoming.length - 1 || upcoming.length <= 1 ? " disabled" : "";
      h += '<button id="live-upcoming-prev" type="button"' + prevDis + ">Prev</button>" +
        '<button id="live-upcoming-next" type="button"' + nextDis + ">Next</button></div>";

      var pills = pill("model", cur.model || "?") + pill("wait", fmtWait(cur.wait_ms));
      if (cur.agent) pills += pill("agent", cur.agent);
      if (cur.task) pills += pill("task", cur.task);
      if (cur.step != null) {
        pills += pill("step", cur.steps_declared != null
          ? (cur.step + "/" + cur.steps_declared)
          : String(cur.step));
      }
      h += '<div class="live-up-meta">' + pills + "</div>";

      var text = promptExpanded
        ? String(cur.prompt || cur.prompt_preview || "")
        : String(cur.prompt_preview || cur.prompt || "");
      h += '<div class="live-pane">' +
        '<div class="live-pane-head"><span class="live-pane-title">Queued prompt</span>' +
        '<button id="live-upcoming-expand" class="live-up-expand" type="button" aria-expanded="' +
        (promptExpanded ? "true" : "false") + '">' +
        (promptExpanded ? "Show latest message" : "Show full prompt") + "</button></div>" +
        '<div class="live-prompt' + (promptExpanded ? " expanded" : "") + '" id="live-upcoming-promptbox">' +
        esc(text) + "</div></div>";

      if (pendingCancelId && pendingCancelId === cur.request_id) {
        h += '<div class="live-up-confirm" role="alert">' +
          "<span>Cancel this queued prompt? The waiting client receives a non-retryable cancellation.</span>" +
          '<button id="live-upcoming-confirm" class="live-up-danger" type="button">Confirm cancel</button>' +
          '<button id="live-upcoming-keep" type="button">Keep</button></div>';
      } else {
        h += '<div class="live-up-actions"><button id="live-upcoming-cancel" class="live-up-danger" type="button">Cancel queued prompt</button></div>';
      }
    } else if (!interrupted.length) {
      h += '<div class="muted live-up-empty">No queued prompts.</div>';
    }

    if (interrupted.length) {
      h += '<div class="live-interrupted"><div class="live-int-title">Interrupted (crash recovered)</div><ul class="live-int-list">';
      for (var j = 0; j < interrupted.length; j++) {
        var it = interrupted[j];
        if (!it) continue;
        var who2 = metaLabel(it);
        h += '<li class="live-int-item">' +
          '<div class="live-int-info">' +
          '<span class="live-int-meta">' + esc((it.model || "?") + (who2 ? " | " + who2 : "")) + "</span>" +
          '<span class="live-int-preview">' + esc(snippet(it)) + "</span></div>" +
          '<div class="live-int-btns">' +
          '<button class="live-int-copy" type="button" data-req-id="' + esc(it.request_id) + '">Copy prompt</button>' +
          '<button class="live-int-dismiss" type="button" data-req-id="' + esc(it.request_id) + '">Dismiss</button>' +
          "</div></li>";
      }
      h += "</ul></div>";
    }
    return h + "</div>";
  }

  function render(forceBody) {
    var box = el();
    if (!box || box.hidden) return;
    var headEl = $("live-upcoming-headwrap");
    var bodyEl = $("live-upcoming-body");
    if (!headEl || !bodyEl) {
      box.innerHTML = '<div id="live-upcoming-headwrap" class="live-up-head"></div>' +
        '<div id="live-upcoming-body" class="live-up-wrap"></div>';
      headEl = $("live-upcoming-headwrap");
      bodyEl = $("live-upcoming-body");
      lastHead = null;
      lastBody = null;
    }
    var h = headerHTML();
    if (h !== lastHead) {
      setHTMLIfChanged(headEl, h);
      lastHead = h;
    }
    // Avoid collapsing an open <select> dropdown during background wait-time ticks.
    if (!forceBody && document.activeElement && document.activeElement.id === "live-upcoming-select") {
      return;
    }
    var b = bodyHTML();
    if (b !== lastBody) {
      var pbox = $("live-upcoming-promptbox");
      var pScroll = pbox ? pbox.scrollTop : 0;
      setHTMLIfChanged(bodyEl, b);
      lastBody = b;
      var pboxAfter = $("live-upcoming-promptbox");
      if (pboxAfter && pScroll) pboxAfter.scrollTop = pScroll;
    }
  }

  function setStatus(msg) {
    statusMsg = msg;
    clearTimeout(statusTimer);
    statusTimer = setTimeout(function () { statusMsg = ""; render(false); }, 6000);
    render(true);
  }

  function postJSON(path) {
    return fetch(path, {
      method: "POST",
      headers: Object.assign({ "Content-Type": "application/json" }, authHeaders()),
      body: "{}",
    });
  }

  async function doCancel(id, btn) {
    if (!id) return;
    btn.disabled = true;
    try {
      var res = await postJSON("/admin/queue/" + encodeURIComponent(id) + "/cancel");
      if (res.ok) {
        setStatus("Cancelled queued prompt.");
      } else if (res.status === 409) {
        setStatus("Prompt already started running.");
      } else {
        var msg = "";
        try {
          var j = await res.json();
          msg = (j && j.error && (j.error.message || (typeof j.error === "string" ? j.error : ""))) ||
            (j && (j.detail || j.message)) || "";
        } catch (e) {}
        setStatus(msg || ("Cancel failed (HTTP " + res.status + ")."));
      }
    } catch (err) {
      setStatus("Cancel request failed: " + ((err && err.message) || "network error"));
    }
    pendingCancelId = null;
    render(true);
    if (typeof refresh === "function") refresh();
  }

  async function doDismiss(id, btn) {
    if (!id) return;
    btn.disabled = true;
    try {
      var res = await postJSON("/admin/queue/" + encodeURIComponent(id) + "/dismiss");
      setStatus(res.ok ? "Dismissed interrupted prompt." : ("Dismiss failed (HTTP " + res.status + ")."));
    } catch (err) {
      setStatus("Dismiss request failed: " + ((err && err.message) || "network error"));
    }
    if (typeof refresh === "function") refresh();
  }

  async function copyPrompt(reqId, btn) {
    var rec = null;
    for (var i = 0; i < interrupted.length; i++) {
      if (interrupted[i] && interrupted[i].request_id === reqId) rec = interrupted[i];
    }
    var text = rec ? String(rec.prompt || rec.prompt_preview || "") : "";
    var old = btn.textContent;
    var ok = false;
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
        ok = true;
      }
    } catch (e) {}
    if (!ok) {
      var ta = document.createElement("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.appendChild(ta);
      ta.select();
      try { ok = document.execCommand("copy"); } catch (e) {}
      document.body.removeChild(ta);
    }
    btn.textContent = ok ? "Copied" : "Copy failed";
    setTimeout(function () { if (btn.isConnected) btn.textContent = old; }, 1200);
  }

  function onClick(e) {
    var btn = e.target && e.target.closest ? e.target.closest("button") : null;
    if (!btn || btn.disabled) return;
    var id = btn.id;
    if (id === "live-upcoming-toggle") {
      expanded = !expanded;
      userCollapsed = !expanded && (upcoming.length + interrupted.length) > 0;
      render(true);
    } else if (id === "live-upcoming-prev" || id === "live-upcoming-next") {
      var i = selIdx();
      var j = Math.max(0, Math.min(upcoming.length - 1, i + (id === "live-upcoming-next" ? 1 : -1)));
      if (j !== i && upcoming[j]) {
        selectedRequestId = upcoming[j].request_id;
        pendingCancelId = null;
        promptExpanded = false;
        render(true);
      }
    } else if (id === "live-upcoming-expand") {
      promptExpanded = !promptExpanded;
      render(true);
    } else if (id === "live-upcoming-cancel") {
      pendingCancelId = selectedRequestId;
      render(true);
    } else if (id === "live-upcoming-keep") {
      pendingCancelId = null;
      render(true);
    } else if (id === "live-upcoming-confirm") {
      doCancel(pendingCancelId, btn);
    } else if (btn.classList.contains("live-int-copy")) {
      copyPrompt(btn.getAttribute("data-req-id"), btn);
    } else if (btn.classList.contains("live-int-dismiss")) {
      doDismiss(btn.getAttribute("data-req-id"), btn);
    }
  }

  function onChange(e) {
    if (e.target && e.target.id === "live-upcoming-select") {
      selectedRequestId = e.target.value;
      pendingCancelId = null;
      promptExpanded = false;
      render(true);
    }
  }

  window.initLiveUpcoming = function initLiveUpcoming() {
    var box = el();
    if (!box || box.__liveUpInit) return;
    box.__liveUpInit = true;
    box.addEventListener("click", onClick);
    box.addEventListener("change", onChange);
  };

  window.renderLiveUpcoming = function renderLiveUpcoming(live) {
    var box = el();
    if (!box) return;
    if (!live || live.__error !== undefined || live.enabled === false) {
      upcoming = [];
      interrupted = [];
      selectedRequestId = null;
      pendingCancelId = null;
      promptExpanded = false;
      expanded = false;
      userCollapsed = false;
      prevTotal = 0;
      lastHead = null;
      lastBody = null;
      box.hidden = true;
      box.innerHTML = "";
      return;
    }
    upcoming = Array.isArray(live.upcoming) ? live.upcoming : [];
    interrupted = Array.isArray(live.interrupted) ? live.interrupted : [];
    box.hidden = false;
    var total = upcoming.length + interrupted.length;
    if (total === 0) {
      if (prevTotal > 0) expanded = false;
      userCollapsed = false;
      selectedRequestId = null;
      pendingCancelId = null;
    } else if (prevTotal === 0 && !userCollapsed) {
      expanded = true;
    } else if (!userCollapsed && !expanded) {
      expanded = true;
    }
    prevTotal = total;
    if (selIdx() < 0) {
      selectedRequestId = upcoming.length ? upcoming[0].request_id : null;
      pendingCancelId = null;
      promptExpanded = false;
    } else if (pendingCancelId && pendingCancelId !== selectedRequestId) {
      pendingCancelId = null;
    }
    render(false);
  };
})();
