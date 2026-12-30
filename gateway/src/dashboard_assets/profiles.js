// gateway/src/dashboard_assets/profiles.js
// SPDX-License-Identifier: AGPL-3.0-or-later
/* Per-model parameter profiles card: posture, local models, and cloud catalog. */

function profileFmtPrice(pricing) {
  if (!pricing) return "-";
  const i = pricing.input_usd_per_1m;
  const o = pricing.output_usd_per_1m;
  if (i === null || i === undefined || o === null || o === undefined) return "-";
  return "$" + Number(i).toFixed(2) + "/$" + Number(o).toFixed(2);
}

function profileFmtTokens(n) {
  if (n === null || n === undefined) return "-";
  const v = Number(n);
  if (!Number.isFinite(v)) return "-";
  if (v >= 1024 && v % 1024 === 0) return (v / 1024) + "K";
  return String(Math.round(v));
}

function profilePolicyPill(policy) {
  const p = policy || "fill_missing";
  const cls = p === "enforce" ? "warn" : p === "clamp" ? "ready" : "empty";
  return '<span class="pill ' + cls + '">' + esc(p) + "</span>";
}

function renderProfiles(data) {
  const host = $("profiles-view");
  const badge = $("profiles-posture");
  if (!host) return;
  if (!data || data.__error !== undefined) {
    if (badge) badge.hidden = true;
    setHTMLIfChanged(host, '<span class="muted">unavailable</span>');
    return;
  }
  const posture = data.posture || "balanced";
  if (badge) {
    badge.hidden = false;
    setText(badge, "posture: " + posture);
  }
  const local = Array.isArray(data.local) ? data.local : [];
  const cloud = Array.isArray(data.cloud) ? data.cloud : [];
  let html = "";

  if (local.length) {
    html +=
      "<table><thead><tr>" +
      "<th>local model</th><th>policy</th>" +
      '<th class="num">max_tok</th><th class="num">temp</th>' +
      '<th>effort</th><th class="num">rounds</th><th>notes</th>' +
      "</tr></thead><tbody>";
    for (const r of local) {
      const mt = profileFmtTokens(r.max_tokens);
      const tp = r.temperature == null ? "-" : Number(r.temperature).toFixed(2);
      const ef = r.reasoning_effort || "-";
      const rd = r.max_rounds == null ? "-" : String(r.max_rounds);
      const warn = Array.isArray(r.avoid_tasks) && r.avoid_tasks.length
        ? "Avoid: " + r.avoid_tasks.join(", ") + ". "
        : "";
      const note = warn + (r.notes || "");
      html +=
        "<tr><td>" + formatModelCell(r.name, r.model_detail) + "</td>" +
        "<td>" + profilePolicyPill(r.policy) + "</td>" +
        '<td class="num">' + esc(mt) + "</td>" +
        '<td class="num">' + esc(tp) + "</td>" +
        "<td>" + esc(ef) + "</td>" +
        '<td class="num">' + esc(rd) + "</td>" +
        '<td class="muted prof-note" title="' + esc(note) + '">' + esc(note.slice(0, 96)) + "</td></tr>";
    }
    html += "</tbody></table>";
  } else {
    html += '<div class="muted">No local models configured yet.</div>';
  }

  if (cloud.length) {
    html +=
      '<details style="margin-top:8px"><summary class="muted" style="cursor:pointer;font-size:12px">' +
      "Cloud catalog profiles (" + cloud.length + " models, $/1M in/out)</summary>" +
      '<table style="margin-top:6px"><thead><tr>' +
      "<th>cloud model</th><th>provider</th><th>effort</th>" +
      '<th class="num">max_tok</th><th class="num">$/1M</th><th>avoid / notes</th>' +
      "</tr></thead><tbody>";
    for (const r of cloud) {
      const mt = profileFmtTokens(r.max_tokens);
      const ef = r.reasoning_effort || "-";
      const avoid = Array.isArray(r.avoid_tasks) && r.avoid_tasks.length
        ? "avoid: " + r.avoid_tasks.join(", ")
        : (r.notes || "");
      html +=
        "<tr><td>" + esc(r.name || "-") + "</td>" +
        "<td>" + esc(r.provider || "-") + "</td>" +
        "<td>" + esc(ef) + "</td>" +
        '<td class="num">' + esc(mt) + "</td>" +
        '<td class="num">' + esc(profileFmtPrice(r.pricing)) + "</td>" +
        '<td class="muted prof-note" title="' + esc(avoid) + '">' + esc(avoid.slice(0, 72)) + "</td></tr>";
    }
    html += "</tbody></table></details>";
  }
  setHTMLIfChanged(host, html);
}

let lastProfilesFetch = 0;

async function fetchProfiles() {
  const data = await getJSON("/admin/profiles");
  renderProfiles(data);
}

function profilesTick(force) {
  if (force || Date.now() - lastProfilesFetch > 15000) {
    lastProfilesFetch = Date.now();
    fetchProfiles();
  }
}
