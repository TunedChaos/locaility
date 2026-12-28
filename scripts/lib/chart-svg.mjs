// scripts/lib/chart-svg.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Shared SVG primitives, color palette, collision-aware label placement,
// and rsvg-convert PNG rendering helpers for LocAIlity benchmark charts.

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

export const PALETTE = {
  bg: '#ffffff',
  panel: '#f8fafc',
  localBand: '#ecfdf5',
  grid: '#e2e8f0',
  axis: '#64748b',
  ink: '#0f172a',
  muted: '#475569',
  local: '#059669',
  localLight: '#6ee7b7',
  gemini: '#2563eb',
  openai: '#7c3aed',
  anthropic: '#ea580c',
  openrouter: '#0891b2',
  hybrid: '#d97706',
  routine: '#0284c7',
  visible: '#334155',
  thinking: '#f59e0b',
};

export function providerColor(provider, arm) {
  if (arm === 'hybrid') return PALETTE.hybrid;
  switch (provider) {
    case 'local': return PALETTE.local;
    case 'gemini': return PALETTE.gemini;
    case 'openai': return PALETTE.openai;
    case 'anthropic': return PALETTE.anthropic;
    case 'openrouter': return PALETTE.openrouter;
    default: return PALETTE.muted;
  }
}

export function esc(str) {
  return String(str ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

export function fmtUsd(v) {
  if (v <= 0) return '$0.00';
  if (v < 0.01) return '$' + v.toFixed(4);
  if (v < 0.1) return '$' + v.toFixed(3);
  return '$' + v.toFixed(2);
}

export function fmtMs(ms) {
  if (ms >= 1000) return (ms / 1000).toFixed(1) + 's';
  return Math.round(ms) + 'ms';
}

export function fmtTok(n) {
  if (n >= 1000) return (n / 1000).toFixed(1) + 'K';
  return String(Math.round(n));
}

export function shortModelName(entry) {
  if (entry.arm === 'hybrid') {
    const target = (entry.escalate_model || 'cloud')
      .replace('-preview', '')
      .replace(/^claude-/, '');
    return 'Hybrid (' + entry.model + ' + ' + target + ')';
  }
  const base = String(entry.model || '')
    .replace('-preview', '')
    .replace(/^deepseek\//, '');
  if (entry.label_tag) {
    return `${base} (${entry.label_tag})`;
  }
  const eff = entry.effort_effective || entry.effort_requested || entry.reasoning_effort;
  if ((entry.provider === 'gemini' || entry.provider === 'openrouter') && eff && eff !== 'default') {
    const tag = eff === 'medium' ? 'med' : eff;
    return `${base} (${tag})`;
  }
  return base;
}

export function svgOpen(width, height, title, subtitle) {
  const parts = [];
  parts.push(
    `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}">`,
    '<style>',
    '  text { font-family: "DejaVu Sans", "Liberation Sans", Arial, sans-serif; }',
    '  .title { font-size: 21px; font-weight: 700; fill: #0f172a; }',
    '  .subtitle { font-size: 13px; fill: #475569; }',
    '  .axis-title { font-size: 13px; font-weight: 600; fill: #334155; }',
    '  .tick { font-size: 11.5px; fill: #475569; }',
    '  .label { font-size: 11.5px; font-weight: 600; fill: #0f172a; }',
    '  .label-sm { font-size: 11px; fill: #334155; }',
    '  .legend { font-size: 12px; fill: #1e293b; }',
    '  .footnote { font-size: 11px; fill: #64748b; }',
    '</style>',
    `<rect x="0" y="0" width="${width}" height="${height}" fill="${PALETTE.bg}" rx="10" />`,
    `<text x="32" y="38" class="title">${esc(title)}</text>`,
    `<text x="32" y="60" class="subtitle">${esc(subtitle)}</text>`
  );
  return parts.join('\n');
}

export function markerSvg(shape, cx, cy, r, fill, stroke = '#ffffff', sw = 1.6) {
  switch (shape) {
    case 'diamond': {
      const pts = `${cx},${cy - r * 1.15} ${cx + r * 1.15},${cy} ${cx},${cy + r * 1.15} ${cx - r * 1.15},${cy}`;
      return `<polygon points="${pts}" fill="${fill}" stroke="${stroke}" stroke-width="${sw}" />`;
    }
    case 'square': {
      const s = r * 1.7;
      return `<rect x="${(cx - s / 2).toFixed(1)}" y="${(cy - s / 2).toFixed(1)}" width="${s.toFixed(1)}" height="${s.toFixed(1)}" rx="2" fill="${fill}" stroke="${stroke}" stroke-width="${sw}" />`;
    }
    case 'triangle': {
      const h = r * 1.25;
      const pts = `${cx},${cy - h} ${cx + h},${cy + h * 0.85} ${cx - h},${cy + h * 0.85}`;
      return `<polygon points="${pts}" fill="${fill}" stroke="${stroke}" stroke-width="${sw}" />`;
    }
    case 'hexagon': {
      const pts = [];
      for (let i = 0; i < 6; i++) {
        const ang = (i * Math.PI) / 3 - Math.PI / 6;
        const rad = r * 1.15;
        pts.push(`${(cx + Math.cos(ang) * rad).toFixed(1)},${(cy + Math.sin(ang) * rad).toFixed(1)}`);
      }
      return `<polygon points="${pts.join(' ')}" fill="${fill}" stroke="${stroke}" stroke-width="${sw}" />`;
    }
    case 'star': {
      const pts = [];
      for (let i = 0; i < 10; i++) {
        const ang = -Math.PI / 2 + (i * Math.PI) / 5;
        const rad = i % 2 === 0 ? r * 1.45 : r * 0.65;
        pts.push(`${(cx + Math.cos(ang) * rad).toFixed(1)},${(cy + Math.sin(ang) * rad).toFixed(1)}`);
      }
      return `<polygon points="${pts.join(' ')}" fill="${fill}" stroke="${stroke}" stroke-width="${sw}" />`;
    }
    case 'hollow-circle':
      return `<circle cx="${cx.toFixed(1)}" cy="${cy.toFixed(1)}" r="${r}" fill="#ffffff" stroke="${fill}" stroke-width="2.4" />`;
    default:
      return `<circle cx="${cx.toFixed(1)}" cy="${cy.toFixed(1)}" r="${r}" fill="${fill}" stroke="${stroke}" stroke-width="${sw}" />`;
  }
}

export function providerShape(provider, arm) {
  if (arm === 'hybrid') return 'star';
  switch (provider) {
    case 'local': return 'circle';
    case 'gemini': return 'diamond';
    case 'openai': return 'square';
    case 'anthropic': return 'triangle';
    case 'openrouter': return 'hexagon';
    default: return 'circle';
  }
}

// Iterative 2D label relaxation to prevent overlapping scatter labels and markers.
export function placeLabels(items, bounds, obstacles = []) {
  const placed = items.map((it) => {
    const charW = it.bold ? 7.7 : 7.05;
    const w = Math.max(52, it.text.length * charW + 14);
    const h = 18;
    const dx = it.dx ?? (it.preferLeft ? -(w + 12) : 12);
    const dy = it.dy ?? -8;
    const lx = Math.max(bounds.minX, Math.min(bounds.maxX - w, it.x + dx));
    const ly = Math.max(bounds.minY, Math.min(bounds.maxY - h, it.y + dy));
    return { ...it, w, h, lx, ly, targetX: lx, targetY: ly };
  });

  for (let iter = 0; iter < 720; iter++) {
    let moved = false;
    // Repel label vs label in 2D with boundary-wall awareness
    for (let i = 0; i < placed.length; i++) {
      for (let j = i + 1; j < placed.length; j++) {
        const a = placed[i];
        const b = placed[j];
        const ox = Math.min(a.lx + a.w, b.lx + b.w) - Math.max(a.lx, b.lx);
        const oy = Math.min(a.ly + a.h, b.ly + b.h) - Math.max(a.ly, b.ly);
        if (ox > -6 && oy > -4) {
          const acx = a.lx + a.w / 2, bcx = b.lx + b.w / 2;
          const acy = a.ly + a.h / 2, bcy = b.ly + b.h / 2;
          if (ox + 4 < oy) {
            const pushX = (ox + 7) / 2;
            const aLeft = acx < bcx || (Math.abs(acx - bcx) < 0.5 && i < j);
            if (aLeft && a.lx <= bounds.minX + 2) b.lx += ox + 7;
            else if (!aLeft && b.lx <= bounds.minX + 2) a.lx += ox + 7;
            else if (!aLeft && a.lx + a.w >= bounds.maxX - 2) b.lx -= ox + 7;
            else if (aLeft && b.lx + b.w >= bounds.maxX - 2) a.lx -= ox + 7;
            else if (aLeft) { a.lx -= pushX; b.lx += pushX; }
            else { a.lx += pushX; b.lx -= pushX; }
          } else {
            const pushY = (oy + 6) / 2;
            const aTop = acy < bcy || (Math.abs(acy - bcy) < 0.5 && i < j);
            if (aTop && a.ly <= bounds.minY + 2) b.ly += oy + 6;
            else if (!aTop && b.ly <= bounds.minY + 2) a.ly += oy + 6;
            else if (!aTop && a.ly + a.h >= bounds.maxY - 2) b.ly -= oy + 6;
            else if (aTop && b.ly + b.h >= bounds.maxY - 2) a.ly -= oy + 6;
            else if (aTop) { a.ly -= pushY; b.ly += pushY; }
            else { a.ly += pushY; b.ly -= pushY; }
            const nudgeX = Math.min(12, (ox + 6) / 4);
            if (acx <= bcx) { a.lx -= nudgeX; b.lx += nudgeX; }
            else { a.lx += nudgeX; b.lx -= nudgeX; }
          }
          moved = true;
        }
      }
    }
    // Repel label vs marker obstacles in 2D
    for (const p of placed) {
      for (const ob of obstacles) {
        const ox = Math.min(p.lx + p.w, ob.x + ob.r + 4) - Math.max(p.lx, ob.x - ob.r - 4);
        const oy = Math.min(p.ly + p.h, ob.y + ob.r + 4) - Math.max(p.ly, ob.y - ob.r - 4);
        if (ox > 0 && oy > 0) {
          if (oy <= ox) {
            if (p.ly + p.h / 2 >= ob.y) p.ly += oy + 3;
            else p.ly -= oy + 3;
          } else {
            if (p.lx + p.w / 2 >= ob.x) p.lx += Math.min(16, ox + 3);
            else p.lx -= Math.min(16, ox + 3);
          }
          moved = true;
        }
      }
    }
    for (const p of placed) {
      if (p.lx < bounds.minX) p.lx = bounds.minX;
      if (p.lx + p.w > bounds.maxX) p.lx = bounds.maxX - p.w;
      if (p.ly < bounds.minY) p.ly = bounds.minY;
      if (p.ly + p.h > bounds.maxY) p.ly = bounds.maxY - p.h;
    }
    if (!moved) break;
  }
  return placed;
}

export function renderSvgToPng(svgContent, pngPath, scale = 2) {
  fs.mkdirSync(path.dirname(path.resolve(pngPath)), { recursive: true });
  const tmpSvg = pngPath + '.tmp.svg';
  fs.writeFileSync(tmpSvg, svgContent, 'utf8');
  try {
    execFileSync('rsvg-convert', ['-z', String(scale), '-o', pngPath, tmpSvg], { stdio: 'pipe' });
  } finally {
    fs.rmSync(tmpSvg, { force: true });
  }
}
