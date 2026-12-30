// gateway/src/dashboard_assets/speed.js
// SPDX-License-Identifier: AGPL-3.0-or-later
/* Speed and throughput benchmarks card and sample-data banner (issue #85). */

function speedDayOf(iso) {
  if (!iso || typeof iso !== "string") return null;
  const m = iso.match(/^(\d{4})-(\d{2})-(\d{2})/);
  return m ? m[0] : null;
}

function speedSourcePill(payloadSource, row) {
  if (payloadSource === "sample" || (row && row.source === "sample")) {
    return '<span class="pill warn">Sample data</span>';
  }
  const day = speedDayOf(row && row.measured_at);
  return day
    ? '<span class="pill ready">measured ' + esc(day) + "</span>"
    : '<span class="pill ready">measured</span>';
}

function renderSpeedBench(data) {
  const host = $("speed-bench");
  const banner = $("sample-data-banner");
  if (!host) return;
  if (!data || data.__error !== undefined) {
    if (banner) banner.hidden = true;
    setHTMLIfChanged(host, '<span class="muted">unavailable</span>');
    return;
  }
  const results = Array.isArray(data.results) ? data.results : [];
  const source = data.source || "empty";
  if (banner) banner.hidden = source !== "sample";
  if (!results.length) {
    setHTMLIfChanged(
      host,
      '<span class="muted">no throughput benchmarks recorded yet (run locaility bench speed)</span>'
    );
    return;
  }
  let html =
    "<table><thead><tr>" +
    "<th>model</th><th>mode</th><th>quant</th><th>backend</th>" +
    '<th class="num">pp tok/s</th><th class="num">tg tok/s</th>' +
    '<th class="num">ttft ms</th><th>source</th>' +
    "</tr></thead><tbody>";
  for (const r of results) {
    const pp = r.pp_tok_s === null || r.pp_tok_s === undefined ? "-" : fmtNum(r.pp_tok_s);
    const tg = r.tg_tok_s === null || r.tg_tok_s === undefined ? "-" : fmtNum(r.tg_tok_s);
    const ttft = r.ttft_ms === null || r.ttft_ms === undefined ? "-" : fmtNum(r.ttft_ms);
    const repoTail = r.hf_repo ? String(r.hf_repo).split(/[\\/]/).pop() : "";
    const modelCell = typeof formatModelCell === "function"
      ? formatModelCell(r.model, repoTail)
      : esc(r.model || "-");
    html +=
      "<tr><td>" + modelCell + "</td>" +
      "<td>" + esc(r.mode || "-") + "</td>" +
      "<td>" + esc(r.quant || "-") + "</td>" +
      "<td>" + esc(r.backend || "-") + "</td>" +
      '<td class="num">' + esc(pp) + "</td>" +
      '<td class="num">' + esc(tg) + "</td>" +
      '<td class="num">' + esc(ttft) + "</td>" +
      "<td>" + speedSourcePill(source, r) + "</td></tr>";
  }
  html += "</tbody></table>";
  setHTMLIfChanged(host, html);
}

let lastSpeedFetch = 0;

async function fetchSpeedBench() {
  const data = await getJSON("/admin/bench/speed");
  renderSpeedBench(data);
}

function speedBenchTick(force) {
  if (force || Date.now() - lastSpeedFetch > 10000) {
    lastSpeedFetch = Date.now();
    fetchSpeedBench();
  }
}
