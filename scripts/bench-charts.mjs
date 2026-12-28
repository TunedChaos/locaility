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
  let input = path.join(ROOT, 'docs/benchmarks/cloud-comparison-v0.10.json');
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
  const W = dense ? 1380 : 1280, H = dense ? 960 : 790;
  const pad = { top: 132, right: 44, bottom: 86, left: 78 };
  const plotW = W - pad.left - pad.right;
  const plotH = H - pad.top - pad.bottom;

  const localBandW = 205;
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
      return pad.left + 26 + frac * (localBandW - 52);
    }
    const t = (Math.log10(cost) - minLog) / (maxLog - minLog);
    return logLeft + Math.max(0, Math.min(1, t)) * logW;
  };
  const innerTop = pad.top + 46;
  const innerH = plotH - 46;
  const mapY = (pct) => innerTop + innerH - (Math.max(0, Math.min(100, pct)) / 100) * innerH;

  const out = [
    svgOpen(
      W,
      H,
      'Quality vs. API Cost Pareto Frontier (20 Deterministic Tasks)',
      '12 Routine + 8 Tier 2 Hard tasks | Local Vulkan ($0 API) vs. Direct Cloud & OpenRouter (4K & Profile-Tuned) vs. LocAIlity Hybrid'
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
  for (const pct of [0, 20, 40, 60, 80, 100]) {
    const y = mapY(pct);
    out.push(
      `<line x1="${pad.left}" y1="${y.toFixed(1)}" x2="${W - pad.right}" y2="${y.toFixed(1)}" stroke="${PALETTE.grid}" stroke-dasharray="${pct === 100 ? '4,4' : '2,3'}" />`,
      `<text x="${pad.left - 10}" y="${(y + 4).toFixed(1)}" text-anchor="end" class="tick">${pct}%</text>`
    );
  }

  // Vertical log ticks
  for (const tick of [0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.25, 0.5, 1.0]) {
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
      }
    }

    const r = e.arm === 'hybrid' ? 9 : 7;
    obstacles.push({ x, y: yFinal, r: r + 2 });

    const label = `${shortModelName(e)} (${e.summary.combined.passed}/${e.summary.combined.total})`;
    const estW = Math.max(48, label.length * 7.1 + 14);
    const isRightCrowded = x > W - pad.right - 260;
    let dx = isRightCrowded ? -(estW + 12) : 12;
    let dy = -8;
    // Hand-tuned initial nudges for tight clusters before relaxation
    if (isLocal) {
      dx = 14;
      dy = e.model === 'qwen' ? 14 : e.model === 'qwen3-coder' ? -22 : -8;
      if (e.model === 'swift-qwen4') { dx = 12; dy = -18; }
      if (e.model === 'qwen4') { dx = 12; dy = -4; }
    } else if (e.arm === 'hybrid') {
      dx = -96;
      dy = -44;
    } else if (e.model === 'gemini-3.8-flash' && e.effort_effective === 'low') {
      dx = -(estW + 46);
      dy = -22;
    } else if (e.model === 'claude-sonnet-5-6') {
      dx = -(estW + 14);
      dy = 22;
    } else if (e.model === 'gemini-4-hydrogen' && e.effort_effective === 'low') {
      dx = 26;
      dy = -34;
    } else if (e.model === 'gpt-5.6-terra') {
      dx = 14;
      dy = 24;
    } else if (e.model === 'gpt-5.6-sol') {
      dx = -44;
      dy = 24;
    } else if (e.model === 'claude-opus-5-6') {
      dx = 14;
      dy = 42;
    } else if (e.model === 'gpt-5.6-luna') {
      dx = 14;
      dy = -10;
    } else if (e.model === 'claude-haiku-5-5') {
      dx = 16;
      dy = 4;
    } else if (e.model === 'gemini-4-neon') {
      dx = -96;
      dy = 20;
    } else if (e.model === 'gemini-4-hydrogen' && e.effort_effective === 'medium') {
      dx = -(estW + 12);
      dy = -10;
    } else if (e.model === 'gemini-3.8-flash' && e.effort_effective === 'medium') {
      dx = -(estW + 12);
      dy = 10;
    } else if (e.model === 'gemini-3.1-pro-preview') {
      dx = -(estW + 12);
      dy = 10;
    } else if (e.provider === 'openrouter') {
      if (e.model.endsWith('-1017') && e.label_tag === 'prof') {
        dx = -(estW + 16);
        dy = -26;
      } else if (e.model.endsWith('-1214') && e.label_tag === 'prof') {
        dx = -165;
        dy = -26;
      } else if (e.model.endsWith('-flash') && e.label_tag === 'prof') {
        dx = 16;
        dy = 36;
      } else if (e.model.endsWith('-1017')) {
        dx = 16;
        dy = 46;
      } else if (e.model.endsWith('-1214')) {
        dx = 14;
        dy = 22;
      } else {
        dx = 14;
        dy = 18;
      }
    }

    points.push({
      e,
      x,
      y: yFinal,
      color,
      shape,
      r,
      text: label,
      dx,
      dy,
      preferLeft: isRightCrowded,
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
    `<text x="32" y="${H - 12}" class="footnote">Dashed line traces the non-dominated Pareto frontier. Local models pay $0 API fees (electricity and hardware amortized separately).</text>`,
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

    const summaryTxt = `${c.passed}/${c.total}  (R:${r.passed}/${r.total}, H:${h.passed}/${h.total})  ${fmtUsd(e.summary.total_cost_usd)}`;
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
  for (const [name, svg] of charts) {
    const dest = path.join(outDir, name);
    renderSvgToPng(svg, dest, 2);
    process.stdout.write(`rendered ${dest}\n`);
  }
}

main();
