#!/usr/bin/env node
// scripts/bench-charts.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Generates 4 publication-grade SVG -> 2x retina PNG comparison charts from
// docs/benchmarks/cloud-comparison-v0.10.json using zero-dependency Node.js
// and rsvg-convert (zero Python).

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  PALETTE,
  esc,
  fmtMs,
  fmtTok,
  fmtUsd,
  markerSvg,
  placeLabels,
  providerColor,
  providerShape,
  renderSvgToPng,
  shortModelName,
  svgOpen,
} from './lib/chart-svg.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

function parseArgs(argv) {
  let input = path.join(ROOT, 'docs/benchmarks/cloud-comparison-v0.11.json');
  let outDir = path.join(ROOT, 'docs/images');
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--in') input = argv[++i];
    else if (argv[i] === '--out-dir') outDir = argv[++i];
  }
  return { input, outDir };
}

function passPct(entry, useFirstPass = false) {
  const c = entry.summary.combined;
  if (!c.total) return 0;
  const num = useFirstPass ? c.first_pass_passed : c.passed;
  return (num / c.total) * 100;
}

function buildParetoChart(entries) {
  const dense = entries.length >= 32;
  const W = dense ? 1440 : 1280, H = dense ? 1040 : 790;
  const pad = { top: 132, right: 48, bottom: 86, left: 78 };
  const plotW = W - pad.left - pad.right;
  const plotH = H - pad.top - pad.bottom;

  const localBandW = dense ? 245 : 205;
  const gapW = 28;
  const logLeft = pad.left + localBandW + gapW;
  const logW = plotW - localBandW - gapW;

  const paidCosts = entries.filter((e) => e.summary.total_cost_usd > 0).map((e) => e.summary.total_cost_usd);
  const minLog = Math.log10(Math.min(0.0025, ...paidCosts) * 0.72);
  const maxLog = Math.log10(Math.max(1.0, ...paidCosts) * 1.65);

  const localEntries = entries.filter((e) => e.provider === 'local' && e.arm !== 'hybrid');
  const localCount = Math.max(1, localEntries.length);

  const mapX = (cost, localIndex = 0) => {
    if (cost <= 0) {
      if (localCount === 1) return pad.left + localBandW / 2;
      const frac = localIndex / (localCount - 1);
      return pad.left + 30 + frac * (localBandW - 60);
    }
    const t = (Math.log10(cost) - minLog) / (maxLog - minLog);
    return logLeft + Math.max(0, Math.min(1, t)) * logW;
  };
  const topHeadroom = dense ? 132 : 46;
  const innerTop = pad.top + topHeadroom;
  const innerH = plotH - topHeadroom;
  const mapY = (pct) => {
    const p = Math.max(0, Math.min(100, pct));
    if (!dense) return innerTop + innerH - (p / 100) * innerH;
    // Zoomed piecewise scale for dense sweeps: 65..100% spans upper 80%, 0..65% spans lower 20%
    if (p >= 65) {
      const f = (p - 65) / 35;
      return innerTop + (1 - f) * (innerH * 0.80);
    }
    const f = p / 65;
    return innerTop + innerH * 0.80 + (1 - f) * (innerH * 0.20);
  };

  const out = [
    svgOpen(
      W,
      H,
      'Quality vs. API Cost Pareto Frontier (20 Deterministic Tasks, v0.11 Profiles)',
      '12 Routine + 8 Tier 2 Hard tasks | 6 Local & LAN Worker GPU Runs ($0 API) vs. 30 Profile-Tuned Cloud Variants vs. 3 LocAIlity Hybrid Arms'
    ),
  ];

  // Plot backgrounds & clean top headers above 100% gridline
  out.push(
    `<rect x="${pad.left}" y="${pad.top}" width="${localBandW}" height="${plotH}" fill="${PALETTE.localBand}" rx="6" />`,
    `<rect x="${logLeft}" y="${pad.top}" width="${logW}" height="${plotH}" fill="${PALETTE.panel}" rx="6" />`,
    `<text x="${pad.left + localBandW / 2}" y="${pad.top - 9}" text-anchor="middle" class="axis-title" fill="${PALETTE.local}">Local GPU ($0 API)</text>`,
    `<text x="${logLeft + logW / 2}" y="${pad.top - 9}" text-anchor="middle" class="axis-title">Cloud API &amp; Hybrid Spend (Log Scale)</text>`
  );

  // Horizontal gridlines
  const yTicks = dense ? [0, 10, 65, 75, 85, 90, 95, 100] : [0, 20, 40, 60, 80, 100];
  for (const pct of yTicks) {
    const y = mapY(pct);
    out.push(
      `<line x1="${pad.left}" y1="${y.toFixed(1)}" x2="${W - pad.right}" y2="${y.toFixed(1)}" stroke="${PALETTE.grid}" stroke-dasharray="${pct === 100 ? '4,4' : '2,3'}" />`,
      `<text x="${pad.left - 10}" y="${(y + 4).toFixed(1)}" text-anchor="end" class="tick">${pct}%</text>`
    );
  }
  if (dense) {
    const brkY = (mapY(65) + mapY(10)) / 2;
    out.push(
      `<line x1="${pad.left - 7}" y1="${(brkY - 3).toFixed(1)}" x2="${pad.left + 7}" y2="${(brkY - 9).toFixed(1)}" stroke="${PALETTE.axis}" stroke-width="1.6" />`,
      `<line x1="${pad.left - 7}" y1="${(brkY + 4).toFixed(1)}" x2="${pad.left + 7}" y2="${(brkY - 2).toFixed(1)}" stroke="${PALETTE.axis}" stroke-width="1.6" />`
    );
  }

  // Vertical log ticks
  for (const tick of [0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0]) {
    const lg = Math.log10(tick);
    if (lg < minLog || lg > maxLog) continue;
    const x = mapX(tick);
    out.push(
      `<line x1="${x.toFixed(1)}" y1="${innerTop}" x2="${x.toFixed(1)}" y2="${pad.top + plotH}" stroke="${PALETTE.grid}" stroke-dasharray="2,3" />`,
      `<text x="${x.toFixed(1)}" y="${pad.top + plotH + 22}" text-anchor="middle" class="tick">${fmtUsd(tick)}</text>`
    );
  }
  out.push(`<text x="${pad.left + localBandW / 2}" y="${pad.top + plotH + 22}" text-anchor="middle" class="tick">$0.00</text>`);

  // Compute Pareto frontier across all effective arms (local pass@5, cloud pass@1, hybrid)
  const candidates = entries.map((e, idx) => ({
    e,
    cost: e.summary.total_cost_usd,
    pct: passPct(e, false),
    idx,
  }));
  candidates.sort((a, b) => a.cost - b.cost || b.pct - a.pct);
  const frontier = [];
  let bestPct = -1;
  for (const c of candidates) {
    if (c.pct > bestPct + 0.01) {
      frontier.push(c);
      bestPct = c.pct;
    }
  }

  // Build points and labels
  const points = [];
  const obstacles = [];
  let localCounter = 0;
  for (const e of entries) {
    const isLocal = e.provider === 'local' && e.arm !== 'hybrid';
    const x = mapX(e.summary.total_cost_usd, isLocal ? localCounter++ : 0);
    const yFinal = mapY(passPct(e, false));
    const color = providerColor(e.provider, e.arm);
    const shape = providerShape(e.provider, e.arm);

    if (isLocal) {
      const yFp = mapY(passPct(e, true));
      if (Math.abs(yFp - yFinal) > 2) {
        out.push(
          `<line x1="${x.toFixed(1)}" y1="${yFp.toFixed(1)}" x2="${x.toFixed(1)}" y2="${(yFinal + 6).toFixed(1)}" stroke="${PALETTE.local}" stroke-width="1.8" stroke-dasharray="3,2" />`
        );
        out.push(markerSvg('hollow-circle', x, yFp, 5.5, color));
        obstacles.push({ x, y: yFp, r: 7 });
        for (let sy = Math.min(yFp, yFinal) + 18; sy < Math.max(yFp, yFinal) - 12; sy += 22) {
          obstacles.push({ x, y: sy, r: 4 });
        }
      }
    }

    const r = e.arm === 'hybrid' ? 9 : 7;
    obstacles.push({ x, y: yFinal, r: r + 2 });

    const bold = e.arm === 'hybrid' || e.model === 'swift-qwen4' || e.model === 'qwen4';
    const label = `${shortModelName(e)} (${e.summary.combined.passed}/${e.summary.combined.total})`;
    const estW = Math.max(52, label.length * (bold ? 7.7 : 7.0) + 14);
    const isRightCrowded = x > W - pad.right - 275;
    let dx = isRightCrowded ? -(estW + 12) : 12;
    let dy = -10;
    if (isLocal) {
      dx = 14;
      dy = e.model === 'qwen' ? -22 : e.model === 'qwen4' ? -24 : e.model === 'swift-qwen4' ? -22 : -14;
    }

    points.push({
      e,
      x,
      y: yFinal,
      color,
      shape,
      r,
      text: label,
      bold,
      dx,
      dy,
      preferLeft: isRightCrowded,
    });
  }

  if (dense) {
    const topSlots = [-116, -86, -56, -26, 14, 40];
    const cloudTop = points.filter((p) => !(p.e.provider === 'local' && p.e.arm !== 'hybrid') && passPct(p.e, false) >= 99).sort((a, b) => a.x - b.x);
    cloudTop.forEach((p, idx) => {
      p.dy = topSlots[idx % topSlots.length];
      p.dx = p.preferLeft ? -(Math.max(52, p.text.length * (p.bold ? 7.7 : 7.0) + 14) + 10) : (idx % 3 === 1 ? -46 : 10);
    });
    const band95 = points.filter((p) => !(p.e.provider === 'local' && p.e.arm !== 'hybrid') && passPct(p.e, false) >= 94 && passPct(p.e, false) < 99).sort((a, b) => a.x - b.x);
    const midSlots = [-24, 14, -44, 34];
    band95.forEach((p, idx) => {
      p.dy = midSlots[idx % midSlots.length];
    });
  }

  // Draw Pareto frontier polyline
  if (frontier.length >= 2) {
    const fPts = frontier
      .map((f) => {
        const pt = points.find((p) => p.e === f.e);
        return pt ? `${pt.x.toFixed(1)},${pt.y.toFixed(1)}` : null;
      })
      .filter(Boolean);
    out.push(
      `<polyline points="${fPts.join(' ')}" fill="none" stroke="#0f172a" stroke-width="2" stroke-dasharray="6,4" opacity="0.55" />`
    );
  }

  // Compute collision-free labels avoiding both other labels and markers
  const placed = placeLabels(
    points,
    {
      minX: pad.left + 4,
      maxX: W - pad.right - 4,
      minY: pad.top + 4,
      maxY: pad.top + plotH - 18,
    },
    obstacles
  );

  // Draw leader lines first
  for (const p of placed) {
    let anchorX;
    let anchorY;
    if (p.x >= p.lx && p.x <= p.lx + p.w) {
      anchorX = Math.max(p.lx + 6, Math.min(p.lx + p.w - 6, p.x));
      anchorY = p.ly > p.y ? p.ly - 1 : p.ly + p.h + 1;
    } else {
      anchorX = p.lx > p.x ? p.lx - 2 : p.lx + p.w + 2;
      anchorY = p.ly + 9;
    }
    const dist = Math.hypot(anchorX - p.x, anchorY - p.y);
    if (dist > 12) {
      out.push(
        `<line x1="${p.x.toFixed(1)}" y1="${p.y.toFixed(1)}" x2="${anchorX.toFixed(1)}" y2="${anchorY.toFixed(1)}" stroke="#94a3b8" stroke-width="1" />`
      );
    }
  }

  // Draw labels
  for (const p of placed) {
    const bold = p.e.arm === 'hybrid' || p.e.model === 'swift-qwen4' || p.e.model === 'qwen4';
    out.push(
      `<rect x="${(p.lx - 2).toFixed(1)}" y="${(p.ly - 1).toFixed(1)}" width="${(p.w + 4).toFixed(1)}" height="${p.h}" rx="3" fill="#ffffff" fill-opacity="0.92" />`,
      `<text x="${p.lx.toFixed(1)}" y="${(p.ly + 11.5).toFixed(1)}" class="${bold ? 'label' : 'label-sm'}">${esc(p.text)}</text>`
    );
  }

  // Draw markers on top so points are always 100% crisp and visible
  for (const p of points) {
    out.push(markerSvg(p.shape, p.x, p.y, p.r, p.color, p.e.arm === 'hybrid' ? '#0f172a' : '#ffffff', 1.8));
  }

  // Axis labels & Legend
  out.push(
    `<text x="${pad.left + plotW / 2}" y="${H - 36}" text-anchor="middle" class="axis-title">Total 20-Task API Spend (USD)</text>`,
    `<text x="24" y="${pad.top + plotH / 2}" text-anchor="middle" transform="rotate(-90 24 ${pad.top + plotH / 2})" class="axis-title">20-Task Pass Rate (%)</text>`
  );

  const legendItems = [
    { label: 'Local pass@5 (filled) / pass@1 (hollow)', shape: 'circle', color: PALETTE.local },
    { label: 'Gemini', shape: 'diamond', color: PALETTE.gemini },
    { label: 'OpenAI', shape: 'square', color: PALETTE.openai },
    { label: 'Anthropic', shape: 'triangle', color: PALETTE.anthropic },
    { label: 'OpenRouter (DeepSeek)', shape: 'hexagon', color: PALETTE.openrouter },
    { label: 'LocAIlity Hybrid', shape: 'star', color: PALETTE.hybrid },
  ];
  let lx = 34;
  for (const item of legendItems) {
    out.push(markerSvg(item.shape, lx + 8, 86, 6, item.color, item.shape === 'star' ? '#0f172a' : '#ffffff', 1.4));
    out.push(`<text x="${lx + 21}" y="90" class="legend">${esc(item.label)}</text>`);
    lx += item.label.length * 6.8 + 34;
  }
  out.push(
    `<text x="32" y="${H - 12}" class="footnote">Dashed line traces the non-dominated Pareto frontier. Local models pay $0 API fees (wall electricity priced at $0.16/kWh USD reference when UPS telemetry is present; hardware amortized separately).</text>`,
    '</svg>'
  );
  return out.join('\n');
}

function buildRoutineVsHardChart(entries) {
  const sorted = [...entries].sort((a, b) => {
    const dp = passPct(b, false) - passPct(a, false);
    if (Math.abs(dp) > 0.01) return dp;
    return a.summary.total_cost_usd - b.summary.total_cost_usd;
  });

  const rowH = 38;
  const pad = { top: 112, right: 245, bottom: 56, left: 250 };
  const W = 1280;
  const H = pad.top + sorted.length * rowH + pad.bottom;
  const barW = W - pad.left - pad.right;

  const out = [
    svgOpen(
      W,
      H,
      'Routine (12 Tasks) vs. Tier 2 Hard (8 Tasks) Pass Rate Breakdown',
      'Local models match frontier cloud on routine tasks; Tier 2 Hard tasks expose where local iterate and cloud escalation separate'
    ),
  ];

  // Legend
  out.push(
    `<rect x="34" y="78" width="14" height="10" rx="2" fill="${PALETTE.routine}" /><text x="54" y="87" class="legend">Routine (12 tasks)</text>`,
    `<rect x="200" y="78" width="14" height="10" rx="2" fill="${PALETTE.local}" /><text x="220" y="87" class="legend">Hard (8 tasks, Local pass@1)</text>`,
    `<rect x="424" y="78" width="14" height="10" rx="2" fill="${PALETTE.localLight}" /><text x="444" y="87" class="legend">Local iterate rescue (pass@5)</text>`,
    `<rect x="668" y="78" width="14" height="10" rx="2" fill="${PALETTE.gemini}" /><text x="688" y="87" class="legend">Hard (Cloud pass@1, colored by lab)</text>`,
    `<rect x="944" y="78" width="14" height="10" rx="2" fill="${PALETTE.hybrid}" /><text x="964" y="87" class="legend">Hybrid</text>`
  );

  for (const pct of [0, 25, 50, 75, 100]) {
    const x = pad.left + (pct / 100) * barW;
    out.push(
      `<line x1="${x.toFixed(1)}" y1="${pad.top - 8}" x2="${x.toFixed(1)}" y2="${H - pad.bottom}" stroke="${PALETTE.grid}" stroke-dasharray="2,3" />`,
      `<text x="${x.toFixed(1)}" y="${H - pad.bottom + 18}" text-anchor="middle" class="tick">${pct}%</text>`
    );
  }

  sorted.forEach((e, i) => {
    const y = pad.top + i * rowH;
    const r = e.summary.routine;
    const h = e.summary.hard;
    const c = e.summary.combined;
    const rPct = r.total ? r.passed / r.total : 0;
    const hFpPct = h.total ? h.first_pass_passed / h.total : 0;
    const hFinalPct = h.total ? h.passed / h.total : 0;
    const color = providerColor(e.provider, e.arm);

    if (i % 2 === 0) {
      out.push(`<rect x="20" y="${y - 2}" width="${W - 40}" height="${rowH - 2}" fill="#f8fafc" rx="4" />`);
    }

    // Model label + tag
    out.push(
      `<text x="${pad.left - 12}" y="${y + 18}" text-anchor="end" class="label">${esc(shortModelName(e))}</text>`,
      `<text x="${pad.left - 12}" y="${y + 31}" text-anchor="end" class="footnote">${esc(e.arm === 'hybrid' ? 'hybrid' : e.provider)}</text>`
    );

    // Routine bar
    out.push(
      `<rect x="${pad.left}" y="${y + 4}" width="${barW}" height="11" rx="3" fill="#e2e8f0" />`,
      `<rect x="${pad.left}" y="${y + 4}" width="${(rPct * barW).toFixed(1)}" height="11" rx="3" fill="${PALETTE.routine}" />`
    );

    // Hard bar (with iterate rescue extension for local/hybrid)
    out.push(`<rect x="${pad.left}" y="${y + 19}" width="${barW}" height="12" rx="3" fill="#e2e8f0" />`);
    if (e.provider === 'local' || e.arm === 'hybrid') {
      if (hFinalPct > hFpPct) {
        out.push(
          `<rect x="${pad.left}" y="${y + 19}" width="${(hFinalPct * barW).toFixed(1)}" height="12" rx="3" fill="${e.arm === 'hybrid' ? '#fcd34d' : PALETTE.localLight}" />`
        );
      }
      out.push(
        `<rect x="${pad.left}" y="${y + 19}" width="${(hFpPct * barW).toFixed(1)}" height="12" rx="3" fill="${color}" />`
      );
    } else {
      out.push(
        `<rect x="${pad.left}" y="${y + 19}" width="${(hFinalPct * barW).toFixed(1)}" height="12" rx="3" fill="${color}" />`
      );
    }

    const energyNote = typeof e.summary.wall_wh === 'number'
      ? `  [${e.summary.wall_wh.toFixed(2)} Wh${typeof e.summary.joules_per_token === 'number' ? `, ${e.summary.joules_per_token.toFixed(2)} J/tok` : ''}]`
      : '';
    const summaryTxt = `${c.passed}/${c.total}  (R:${r.passed}/${r.total}, H:${h.passed}/${h.total})  ${fmtUsd(e.summary.total_cost_usd)}${energyNote}`;
    out.push(`<text x="${pad.left + barW + 10}" y="${y + 22}" class="label-sm">${esc(summaryTxt)}</text>`);
  });

  out.push(
    `<text x="32" y="${H - 12}" class="footnote">Sorted by combined 20-task pass rate, then lowest API cost. R = Routine (12 tasks), H = Tier 2 Hard (8 tasks).</text>`,
    '</svg>'
  );
  return out.join('\n');
}

function buildLatencyThroughputChart(entries) {
  const list = entries.filter((e) => e.arm !== 'hybrid');
  const order = { local: 0, openrouter: 1, gemini: 2, openai: 3, anthropic: 4 };
  list.sort((a, b) => (order[a.provider] ?? 9) - (order[b.provider] ?? 9) || a.summary.median_ttft_visible_ms - b.summary.median_ttft_visible_ms);

  const rowH = 34;
  const pad = { top: 112, bottom: 56, left: 255, right: 40 };
  const W = 1280;
  const H = pad.top + list.length * rowH + pad.bottom;
  const midGap = 86;
  const panelW = (W - pad.left - pad.right - midGap) / 2;
  const leftX = pad.left;
  const rightX = pad.left + panelW + midGap;

  const maxTtft = Math.max(1000, ...list.map((e) => Math.max(e.summary.median_ttft_ms, e.summary.median_ttft_visible_ms)));
  const maxTps = Math.max(50, ...list.map((e) => e.summary.median_overall_tok_per_sec || 0));

  const out = [
    svgOpen(
      W,
      H,
      'Responsiveness & Throughput: Median TTFT vs. End-to-End Output Speed',
      'Left: Median TTFT to first token (solid) and first visible answer token (tinted) | Right: Overall output tok/s (total output / wall time) + 20-task wall time'
    ),
    `<text x="${leftX + panelW / 2}" y="92" text-anchor="middle" class="axis-title">Median TTFT (first token / visible, lower is faster)</text>`,
    `<text x="${rightX + panelW / 2}" y="92" text-anchor="middle" class="axis-title">Median Overall Output Speed (tok/s, higher is faster)</text>`,
  ];

  // Gridlines
  for (let k = 0; k <= 4; k++) {
    const f = k / 4;
    const x1 = leftX + f * (panelW - 108);
    const x2 = rightX + f * (panelW - 118);
    out.push(
      `<line x1="${x1.toFixed(1)}" y1="${pad.top - 6}" x2="${x1.toFixed(1)}" y2="${H - pad.bottom}" stroke="${PALETTE.grid}" stroke-dasharray="2,3" />`,
      `<text x="${x1.toFixed(1)}" y="${H - pad.bottom + 18}" text-anchor="middle" class="tick">${fmtMs(f * maxTtft)}</text>`,
      `<line x1="${x2.toFixed(1)}" y1="${pad.top - 6}" x2="${x2.toFixed(1)}" y2="${H - pad.bottom}" stroke="${PALETTE.grid}" stroke-dasharray="2,3" />`,
      `<text x="${x2.toFixed(1)}" y="${H - pad.bottom + 18}" text-anchor="middle" class="tick">${Math.round(f * maxTps)}</text>`
    );
  }

  list.forEach((e, i) => {
    const y = pad.top + i * rowH;
    const s = e.summary;
    const color = providerColor(e.provider, e.arm);
    if (i % 2 === 0) {
      out.push(`<rect x="20" y="${y - 2}" width="${W - 40}" height="${rowH - 2}" fill="#f8fafc" rx="4" />`);
    }
    out.push(`<text x="${leftX - 12}" y="${y + 20}" text-anchor="end" class="label">${esc(shortModelName(e))}</text>`);

    const ttftW = (s.median_ttft_ms / maxTtft) * (panelW - 108);
    const visTtftW = (s.median_ttft_visible_ms / maxTtft) * (panelW - 108);
    const ttftLabel = s.median_ttft_visible_ms > s.median_ttft_ms * 1.15
      ? `${fmtMs(s.median_ttft_ms)} / ${fmtMs(s.median_ttft_visible_ms)}`
      : fmtMs(s.median_ttft_visible_ms);
    out.push(
      `<rect x="${leftX}" y="${y + 7}" width="${Math.max(2, visTtftW).toFixed(1)}" height="16" rx="3" fill="${color}" fill-opacity="0.32" />`,
      `<rect x="${leftX}" y="${y + 7}" width="${Math.max(2, ttftW).toFixed(1)}" height="16" rx="3" fill="${color}" />`,
      `<text x="${(leftX + Math.max(visTtftW, ttftW) + 6).toFixed(1)}" y="${y + 19}" class="label-sm">${esc(ttftLabel)}</text>`
    );

    const tps = s.median_overall_tok_per_sec || 0;
    const tpsW = (tps / maxTps) * (panelW - 118);
    const wallS = (s.total_wall_ms / 1000).toFixed(0) + 's';
    out.push(
      `<rect x="${rightX}" y="${y + 7}" width="${Math.max(2, tpsW).toFixed(1)}" height="16" rx="3" fill="${color}" />`,
      `<text x="${(rightX + tpsW + 6).toFixed(1)}" y="${y + 19}" class="label-sm">${tps.toFixed(1)} tok/s (${wallS})</text>`
    );
  });

  out.push(
    `<text x="32" y="${H - 12}" class="footnote">Overall tok/s = billed output tokens (visible + thinking) divided by total wall seconds, preventing unstreamed thinking from inflating decode rates.</text>`,
    '</svg>'
  );
  return out.join('\n');
}

function buildTokenThinkingChart(entries) {
  const list = entries.filter((e) => e.arm !== 'hybrid');
  list.sort((a, b) => b.summary.tokens_out_total - a.summary.tokens_out_total);

  const rowH = 34;
  const pad = { top: 112, right: 235, bottom: 56, left: 255 };
  const W = 1280;
  const H = pad.top + list.length * rowH + pad.bottom;
  const barW = W - pad.left - pad.right;
  const maxTok = Math.max(1000, ...list.map((e) => e.summary.tokens_out_total));

  const out = [
    svgOpen(
      W,
      H,
      'Output vs. Hidden Thinking Token Overhead (20 Tasks Combined)',
      'Total output tokens generated across all 20 tasks (split into visible answer tokens vs. hidden thinking tokens)'
    ),
    `<rect x="34" y="78" width="14" height="10" rx="2" fill="${PALETTE.visible}" /><text x="54" y="87" class="legend">Visible answer tokens</text>`,
    `<rect x="225" y="78" width="14" height="10" rx="2" fill="${PALETTE.thinking}" /><text x="245" y="87" class="legend">Hidden thinking / reasoning tokens</text>`,
  ];

  for (let k = 0; k <= 5; k++) {
    const f = k / 5;
    const x = pad.left + f * barW;
    out.push(
      `<line x1="${x.toFixed(1)}" y1="${pad.top - 6}" x2="${x.toFixed(1)}" y2="${H - pad.bottom}" stroke="${PALETTE.grid}" stroke-dasharray="2,3" />`,
      `<text x="${x.toFixed(1)}" y="${H - pad.bottom + 18}" text-anchor="middle" class="tick">${fmtTok(f * maxTok)}</text>`
    );
  }

  list.forEach((e, i) => {
    const y = pad.top + i * rowH;
    const s = e.summary;
    const visW = (s.tokens_visible / maxTok) * barW;
    const thkW = (s.tokens_thinking / maxTok) * barW;
    const thkPct = s.tokens_out_total > 0 ? Math.round((s.tokens_thinking / s.tokens_out_total) * 100) : 0;

    if (i % 2 === 0) {
      out.push(`<rect x="20" y="${y - 2}" width="${W - 40}" height="${rowH - 2}" fill="#f8fafc" rx="4" />`);
    }
    out.push(
      `<text x="${pad.left - 12}" y="${y + 20}" text-anchor="end" class="label">${esc(shortModelName(e))}</text>`,
      `<rect x="${pad.left}" y="${y + 7}" width="${Math.max(1, visW).toFixed(1)}" height="16" rx="2" fill="${PALETTE.visible}" />`
    );
    if (thkW > 0.5) {
      out.push(
        `<rect x="${(pad.left + visW).toFixed(1)}" y="${y + 7}" width="${thkW.toFixed(1)}" height="16" rx="2" fill="${PALETTE.thinking}" />`
      );
    }
    const estTag = s.thinking_estimated && s.tokens_thinking > 0 ? '*' : '';
    const thinkPart = e.provider === 'anthropic' && s.tokens_thinking === 0
      ? 'split n/a+'
      : `${thkPct}% think${estTag}`;
    const note = `${fmtTok(s.tokens_out_total)} tok (${thinkPart}) | ${fmtUsd(s.total_cost_usd)}`;
    out.push(`<text x="${(pad.left + visW + thkW + 8).toFixed(1)}" y="${y + 19}" class="label-sm">${esc(note)}</text>`);
  });

  out.push(
    `<text x="32" y="${H - 12}" class="footnote">*Thinking split estimated where API omits a separate count. +Anthropic adaptive thinking tokens are billed inside output_tokens without wire-level split.</text>`,
    '</svg>'
  );
  return out.join('\n');
}

export function buildEnergyEfficiencyChart(entries) {
  const list = entries.filter((e) => typeof e?.summary?.wall_wh === 'number' || typeof e?.summary?.joules_per_token === 'number');
  if (list.length === 0) return null;
  list.sort((a, b) => (a.summary.joules_per_token ?? 1e9) - (b.summary.joules_per_token ?? 1e9));

  const rowH = 40;
  const pad = { top: 112, bottom: 56, left: 255, right: 44 };
  const W = 1280;
  const H = pad.top + list.length * rowH + pad.bottom;
  const midGap = 86;
  const panelW = (W - pad.left - pad.right - midGap) / 2;
  const leftX = pad.left;
  const rightX = pad.left + panelW + midGap;

  const maxWh = Math.max(0.5, ...list.map((e) => e.summary.wall_wh || 0));
  const maxJpt = Math.max(1.0, ...list.map((e) => e.summary.joules_per_token || 0));

  const out = [
    svgOpen(
      W,
      H,
      'Measured Wall Energy & Efficiency (CyberPower UPS 1 Hz Auto-Tared)',
      'Left: Total wall Wh (idle baseline vs. active inference delta) | Right: Active energy per output token (J/tok, lower is better)'
    ),
    `<text x="${leftX + panelW / 2}" y="92" text-anchor="middle" class="axis-title">Measured Wall Energy (Wh: solid active delta, tinted whole-UPS)</text>`,
    `<text x="${rightX + panelW / 2}" y="92" text-anchor="middle" class="axis-title">Active Energy per Output Token (J/tok)</text>`,
  ];

  for (let k = 0; k <= 4; k++) {
    const f = k / 4;
    const x1 = leftX + f * (panelW - 170);
    const x2 = rightX + f * (panelW - 135);
    out.push(
      `<line x1="${x1.toFixed(1)}" y1="${pad.top - 6}" x2="${x1.toFixed(1)}" y2="${H - pad.bottom}" stroke="${PALETTE.grid}" stroke-dasharray="2,3" />`,
      `<text x="${x1.toFixed(1)}" y="${H - pad.bottom + 18}" text-anchor="middle" class="tick">${(f * maxWh).toFixed(2)} Wh</text>`,
      `<line x1="${x2.toFixed(1)}" y1="${pad.top - 6}" x2="${x2.toFixed(1)}" y2="${H - pad.bottom}" stroke="${PALETTE.grid}" stroke-dasharray="2,3" />`,
      `<text x="${x2.toFixed(1)}" y="${H - pad.bottom + 18}" text-anchor="middle" class="tick">${(f * maxJpt).toFixed(1)} J</text>`
    );
  }

  list.forEach((e, i) => {
    const y = pad.top + i * rowH;
    const s = e.summary;
    const color = providerColor(e.provider, e.arm);
    if (i % 2 === 0) {
      out.push(`<rect x="20" y="${y - 2}" width="${W - 40}" height="${rowH - 2}" fill="#f8fafc" rx="4" />`);
    }
    out.push(`<text x="${leftX - 12}" y="${y + 23}" text-anchor="end" class="label">${esc(shortModelName(e))}</text>`);

    const totW = ((s.wall_wh || 0) / maxWh) * (panelW - 170);
    const activeOrWallWh = s.active_wall_wh ?? s.wall_wh ?? 0;
    const actW = (activeOrWallWh / maxWh) * (panelW - 170);
    const rate = typeof s.cost_per_kwh === 'number' && s.cost_per_kwh >= 0 ? s.cost_per_kwh : 0.16;
    const pwrUsd = typeof s.electricity_cost_usd === 'number'
      ? s.electricity_cost_usd
      : (activeOrWallWh / 1000) * rate;
    const wLabel = `${activeOrWallWh.toFixed(2)} / ${(s.wall_wh || 0).toFixed(2)} Wh ($${pwrUsd.toFixed(4)})`;
    out.push(
      `<rect x="${leftX}" y="${y + 9}" width="${Math.max(2, totW).toFixed(1)}" height="18" rx="3" fill="${color}" fill-opacity="0.28" />`,
      `<rect x="${leftX}" y="${y + 9}" width="${Math.max(2, actW).toFixed(1)}" height="18" rx="3" fill="${color}" />`,
      `<text x="${(leftX + Math.max(totW, actW) + 6).toFixed(1)}" y="${y + 22}" class="label-sm">${esc(wLabel)}</text>`
    );

    const jpt = s.joules_per_token || 0;
    const jptW = (jpt / maxJpt) * (panelW - 135);
    const passStr = s.combined?.total ? ` (${s.combined.passed}/${s.combined.total})` : '';
    out.push(
      `<rect x="${rightX}" y="${y + 9}" width="${Math.max(2, jptW).toFixed(1)}" height="18" rx="3" fill="${color}" />`,
      `<text x="${(rightX + jptW + 6).toFixed(1)}" y="${y + 22}" class="label-sm">${jpt.toFixed(2)} J/tok${esc(passStr)}</text>`
    );
  });

  out.push(
    `<text x="32" y="${H - 12}" class="footnote">Pre-run 1 Hz idle tare subtracts background loads sharing the UPS; active_wall_w = max(0, wall_w - idle_wall_w). Electricity cost uses configured $/kWh or the $0.16/kWh USD reference default.</text>`,
    '</svg>'
  );
  return out.join('\n');
}

function main() {
  const { input, outDir } = parseArgs(process.argv.slice(2));
  const data = JSON.parse(fs.readFileSync(input, 'utf8'));
  const entries = data.models || [];
  if (entries.length === 0) throw new Error('no models found in ' + input);

  const charts = [
    ['bench-pareto-cost-quality.png', buildParetoChart(entries)],
    ['bench-routine-vs-hard.png', buildRoutineVsHardChart(entries)],
    ['bench-latency-throughput.png', buildLatencyThroughputChart(entries)],
    ['bench-token-thinking.png', buildTokenThinkingChart(entries)],
  ];
  const energySvg = buildEnergyEfficiencyChart(entries);
  if (energySvg) {
    charts.push(['bench-energy-efficiency.png', energySvg]);
  }
  for (const [name, svg] of charts) {
    const dest = path.join(outDir, name);
    renderSvgToPng(svg, dest, 2);
    process.stdout.write(`rendered ${dest}\n`);
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
