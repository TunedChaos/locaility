// scripts/lib/bench-energy.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// 1 Hz auto-tared wall-power and sensor window helpers for scripts/bench-cloud.mjs,
// plus tier summary rollup and self-test suite.

import assert from 'node:assert/strict';
import { buildEnergyEfficiencyChart } from '../bench-charts.mjs';

const round2 = (n) => Math.round(n * 100) / 100;
const round4 = (n) => Math.round(n * 10000) / 10000;
const round6 = (n) => Math.round(n * 1000000) / 1000000;

export const DEFAULT_BENCH_COST_PER_KWH = 0.16;

export function resolveBenchCostPerKwh(cliCostPerKwh, gatewayCostPerKwh) {
  if (typeof cliCostPerKwh === 'number' && Number.isFinite(cliCostPerKwh) && cliCostPerKwh >= 0) {
    return { rate: cliCostPerKwh, source: 'cli_override' };
  }
  if (typeof gatewayCostPerKwh === 'number' && Number.isFinite(gatewayCostPerKwh) && gatewayCostPerKwh >= 0) {
    return { rate: gatewayCostPerKwh, source: 'gateway_config' };
  }
  return { rate: DEFAULT_BENCH_COST_PER_KWH, source: 'default_reference_usd' };
}

function medianFinite(vals) {
  const clean = vals.filter((v) => typeof v === 'number' && Number.isFinite(v) && v >= 0).sort((a, b) => a - b);
  if (clean.length === 0) return null;
  const mid = Math.floor(clean.length / 2);
  return clean.length % 2 === 1 ? clean[mid] : (clean[mid - 1] + clean[mid]) / 2;
}

function meanFinite(vals) {
  const clean = vals.filter((v) => typeof v === 'number' && Number.isFinite(v) && v >= 0);
  if (clean.length === 0) return null;
  return clean.reduce((a, b) => a + b, 0) / clean.length;
}

function adminHeaders() {
  const h = { Accept: 'application/json' };
  if (process.env.LOCAILITY_ADMIN_TOKEN) {
    h.Authorization = 'Bearer ' + process.env.LOCAILITY_ADMIN_TOKEN;
  }
  return h;
}

export function summarizeTier(results, tierName) {
  const subset = tierName ? results.filter((r) => r.tier === tierName) : results;
  return {
    total: subset.length,
    passed: subset.filter((r) => r.passed).length,
    first_pass_passed: subset.filter((r) => r.passed_first_pass).length,
    escalated: subset.filter((r) => r.escalated).length,
    wall_ms: subset.reduce((s, r) => s + r.wall_ms, 0),
    cost_usd: round4(subset.reduce((s, r) => s + r.cost_usd, 0)),
  };
}

export async function resolveTargetNodeForSlot(gatewayUrl, expectSlot, model) {
  const base = String(gatewayUrl || '').replace(/\/$/, '');
  if (!base) return 'local';
  try {
    const res = await fetch(`${base}/admin/slots`, {
      headers: adminHeaders(),
      signal: AbortSignal.timeout(2000),
    });
    if (!res.ok) return 'local';
    const data = await res.json();
    const slots = Array.isArray(data?.slots) ? data.slots : [];
    if (expectSlot) {
      const hit = slots.find((s) => s?.name === expectSlot);
      if (hit?.node) return String(hit.node);
    }
    if (model) {
      const loaded = slots.find((s) => s?.loaded_model === model || s?.model === model);
      if (loaded?.node) return String(loaded.node);
    }
  } catch {
    // Fall back to coordinator local node when /admin/slots is unreachable.
  }
  return 'local';
}

async function fetchOneEnergySample(gatewayUrl, node) {
  const base = String(gatewayUrl || '').replace(/\/$/, '');
  const url = `${base}/admin/energy/sample?node=${encodeURIComponent(node || 'local')}`;
  try {
    const res = await fetch(url, {
      headers: adminHeaders(),
      signal: AbortSignal.timeout(2500),
    });
    if (!res.ok) return null;
    const j = await res.json();
    return {
      ts_ms: typeof j.ts_ms === 'number' && Number.isFinite(j.ts_ms) ? j.ts_ms : Date.now(),
      wall_w: typeof j.wall_w === 'number' && Number.isFinite(j.wall_w) && j.wall_w >= 0 ? j.wall_w : null,
      gpu_w: typeof j.gpu_w === 'number' && Number.isFinite(j.gpu_w) && j.gpu_w >= 0 ? j.gpu_w : null,
      cpu_w: typeof j.cpu_w === 'number' && Number.isFinite(j.cpu_w) && j.cpu_w >= 0 ? j.cpu_w : null,
      cost_per_kwh: typeof j.cost_per_kwh === 'number' && Number.isFinite(j.cost_per_kwh) && j.cost_per_kwh >= 0
        ? j.cost_per_kwh
        : null,
    };
  } catch {
    return null;
  }
}

export async function probeIdleEnergyTare(gatewayUrl, node = 'local', ticks = 4, sleepMs = 950) {
  const first = await fetchOneEnergySample(gatewayUrl, node);
  if (!first) {
    return { available: false, tare: { wall_w: null, gpu_w: null, cpu_w: null }, costPerKwh: null };
  }
  if (first.wall_w === null || ticks <= 1) {
    return {
      available: true,
      tare: { wall_w: first.wall_w, gpu_w: first.gpu_w, cpu_w: first.cpu_w },
      costPerKwh: first.cost_per_kwh,
    };
  }
  const samples = [first];
  for (let i = 1; i < ticks; i++) {
    await new Promise((r) => setTimeout(r, sleepMs));
    const s = await fetchOneEnergySample(gatewayUrl, node);
    if (s) samples.push(s);
  }
  return {
    available: true,
    tare: {
      wall_w: medianFinite(samples.map((s) => s.wall_w)),
      gpu_w: medianFinite(samples.map((s) => s.gpu_w)),
      cpu_w: medianFinite(samples.map((s) => s.cpu_w)),
    },
    costPerKwh: first.cost_per_kwh,
  };
}

export function integrateEnergySamples(tare, rawSamples, tokensOut, costPerKwh) {
  if (!Array.isArray(rawSamples) || rawSamples.length === 0) return null;
  const samples = rawSamples
    .filter((s) => s && (s.wall_w != null || s.gpu_w != null || s.cpu_w != null))
    .slice()
    .sort((a, b) => a.ts_ms - b.ts_ms);
  if (samples.length === 0) return null;

  const walls = samples.map((s) => s.wall_w).filter((v) => typeof v === 'number' && Number.isFinite(v) && v >= 0);
  if (walls.length === 0) return null;

  const idleW = typeof tare?.wall_w === 'number' && Number.isFinite(tare.wall_w) && tare.wall_w >= 0 ? tare.wall_w : null;
  const medW = medianFinite(walls);
  const meanW = meanFinite(walls);
  const peakW = Math.max(...walls);
  const activeW = Math.min(peakW, Math.max(0, medW - (idleW ?? 0)));

  let wallJ = 0;
  let activeWallJ = 0;
  let anyInterval = false;
  for (let i = 1; i < samples.length; i++) {
    const dtS = (samples[i].ts_ms - samples[i - 1].ts_ms) / 1000;
    if (dtS <= 0) continue;
    const w0 = samples[i - 1].wall_w;
    const w1 = samples[i].wall_w;
    if (w0 != null && w1 != null) {
      const avgW = (w0 + w1) / 2;
      wallJ += avgW * dtS;
      activeWallJ += Math.max(0, avgW - (idleW ?? 0)) * dtS;
      anyInterval = true;
    }
  }

  const wallWh = anyInterval ? round6(wallJ / 3600) : 0;
  const activeWallWh = anyInterval ? Math.min(wallWh, round6(activeWallJ / 3600)) : 0;
  const refJoules = idleW !== null ? activeWallJ : wallJ;
  const jPerTok = anyInterval && tokensOut > 0 ? round4(Math.max(0, refJoules / tokensOut)) : null;
  const { rate } = resolveBenchCostPerKwh(costPerKwh, null);
  const refWh = idleW !== null ? activeWallWh : wallWh;
  const elecUsd = anyInterval ? round6((refWh / 1000) * rate) : null;

  return {
    mean_wall_w: round2(meanW),
    median_wall_w: round2(medW),
    active_wall_w: round2(activeW),
    peak_wall_w: round2(peakW),
    wall_joules: round2(wallJ),
    active_wall_joules: round2(activeWallJ),
    wall_wh: wallWh,
    active_wall_wh: activeWallWh,
    ...(jPerTok !== null ? { joules_per_token: jPerTok } : {}),
    ...(elecUsd !== null ? { electricity_cost_usd: elecUsd } : {}),
  };
}

export async function startTaskEnergyWindow(gatewayUrl, node, tare, costPerKwh, intervalMs = 1000, enabled = true) {
  if (!enabled) {
    return { async finish() { return null; } };
  }
  const collected = [];
  const first = await fetchOneEnergySample(gatewayUrl, node);
  if (first) collected.push(first);
  let stopped = false;
  const timer = setInterval(async () => {
    if (stopped) return;
    const s = await fetchOneEnergySample(gatewayUrl, node);
    if (!stopped && s) collected.push(s);
  }, intervalMs);
  if (typeof timer.unref === 'function') timer.unref();

  return {
    async finish(tokensOut) {
      stopped = true;
      clearInterval(timer);
      const last = await fetchOneEnergySample(gatewayUrl, node);
      if (last) collected.push(last);
      return integrateEnergySamples(tare, collected, tokensOut, costPerKwh);
    },
  };
}

export function summarizeRunEnergy(taskEnergies, tare, totalTokensOut, costPerKwh, costPerKwhSource) {
  const valid = (taskEnergies || []).filter((e) => e && typeof e.mean_wall_w === 'number');
  if (valid.length === 0) return {};
  const idleW = typeof tare?.wall_w === 'number' && Number.isFinite(tare.wall_w) && tare.wall_w >= 0
    ? round2(tare.wall_w)
    : null;
  const medW = round2(medianFinite(valid.map((e) => e.median_wall_w ?? e.mean_wall_w)) ?? 0);
  const peakW = round2(Math.max(...valid.map((e) => e.peak_wall_w ?? e.mean_wall_w)));
  const activeW = round2(Math.min(peakW, Math.max(0, medW - (idleW ?? 0))));
  const wallJ = valid.reduce((s, e) => s + (e.wall_joules || 0), 0);
  const activeWallJ = valid.reduce((s, e) => s + (e.active_wall_joules ?? e.wall_joules ?? 0), 0);
  const wallWh = round6(wallJ / 3600);
  const activeWallWh = Math.min(wallWh, round6(activeWallJ / 3600));
  const refJ = idleW !== null ? activeWallJ : wallJ;
  const jPerTok = totalTokensOut > 0 ? round4(Math.max(0, refJ / totalTokensOut)) : null;
  const resolved = resolveBenchCostPerKwh(costPerKwh, null);
  const rate = resolved.rate;
  const source = costPerKwhSource || resolved.source;
  const refWh = idleW !== null ? activeWallWh : wallWh;
  const elecUsd = round6((refWh / 1000) * rate);

  return {
    ...(idleW !== null ? { idle_wall_w: idleW } : {}),
    median_wall_w: medW,
    active_wall_w: activeW,
    peak_wall_w: peakW,
    wall_wh: wallWh,
    active_wall_wh: activeWallWh,
    ...(jPerTok !== null ? { joules_per_token: jPerTok } : {}),
    cost_per_kwh: rate,
    cost_per_kwh_source: source,
    electricity_cost_usd: elecUsd,
  };
}

export async function runEnergySelfTest(hooks) {
  const parsed = hooks.parseArgs([
    '--arm', 'local', '--model', 'qwen4', '--cost-per-kwh', '0.16',
  ]);
  assert.equal(parsed.costPerKwh, 0.16, '--cost-per-kwh must parse into cfg.costPerKwh');

  const integ = integrateEnergySamples(
    { wall_w: 150, gpu_w: 20, cpu_w: 15 },
    [
      { ts_ms: 1000, wall_w: 450, gpu_w: 250, cpu_w: 55 },
      { ts_ms: 2000, wall_w: 450, gpu_w: 250, cpu_w: 55 },
      { ts_ms: 4000, wall_w: 450, gpu_w: 250, cpu_w: 55 },
    ],
    180,
    0.20,
  );
  assert.ok(integ, 'Expected integrated energy object');
  assert.equal(integ.mean_wall_w, 450);
  assert.equal(integ.active_wall_w, 300);
  assert.equal(integ.peak_wall_w, 450);
  assert.equal(integ.wall_joules, 1350);
  assert.equal(integ.active_wall_joules, 900);
  assert.equal(integ.joules_per_token, 5);
  assert.ok(integ.electricity_cost_usd > 0);

  const clamped = integrateEnergySamples(
    { wall_w: 220 },
    [
      { ts_ms: 0, wall_w: 185 },
      { ts_ms: 2000, wall_w: 175 },
    ],
    100,
    0.16,
  );
  assert.equal(clamped.active_wall_w, 0);
  assert.equal(clamped.active_wall_joules, 0);
  assert.equal(clamped.joules_per_token, 0);

  const origFetch = globalThis.fetch;
  try {
    let tick = 0;
    globalThis.fetch = async (url) => {
      assert.ok(String(url).includes('/admin/energy/sample?node=local'));
      tick += 1;
      const wall = tick <= 2 ? 140 : 420;
      return {
        ok: true,
        status: 200,
        json: async () => ({
          node: 'local',
          ts_ms: tick * 1000,
          wall_w: wall,
          gpu_w: wall - 100,
          cpu_w: 40,
          cost_per_kwh: 0.16,
          currency: 'USD',
        }),
      };
    };
    const tareInfo = await probeIdleEnergyTare('http://127.0.0.1:18765', 'local', 2, 1);
    assert.equal(tareInfo.tare.wall_w, 140);
    assert.equal(tareInfo.costPerKwh, 0.16);

    const win = await startTaskEnergyWindow('http://127.0.0.1:18765', 'local', tareInfo.tare, 0.16, 5);
    await new Promise((r) => setTimeout(r, 15));
    const taskEn = await win.finish(140);
    assert.ok(taskEn && taskEn.mean_wall_w === 420);
    assert.equal(taskEn.active_wall_w, 280);

    const rollup = summarizeRunEnergy([taskEn], tareInfo.tare, 140, 0.16);
    assert.equal(rollup.idle_wall_w, 140);
    assert.equal(rollup.median_wall_w, 420);
    assert.equal(rollup.active_wall_w, 280);
    assert.ok(rollup.wall_wh >= rollup.active_wall_wh);

    const svg = buildEnergyEfficiencyChart([
      {
        arm: 'local',
        provider: 'local',
        model: 'qwen4',
        summary: {
          combined: { passed: 19, total: 20, first_pass_passed: 18 },
          wall_wh: 1.85,
          active_wall_wh: 1.12,
          joules_per_token: 2.35,
          median_wall_w: 430,
          active_wall_w: 270,
        },
      },
    ]);
    assert.ok(svg && svg.includes('Measured Wall Energy') && svg.includes('J/tok'));

    globalThis.fetch = async () => ({ ok: false, status: 503, json: async () => ({}) });
    const downTare = await probeIdleEnergyTare('http://127.0.0.1:18765', 'worker-3900x', 2, 1);
    assert.equal(downTare.available, false);
  } finally {
    globalThis.fetch = origFetch;
  }
}
