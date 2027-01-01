// scripts/lib/bench-cloud-selftest.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Deterministic self-test suite for scripts/bench-cloud.mjs (profiles, pricing,
// OpenRouter step-down, budget reservation, scatter label placement, Responses
// SSE candidates, error status surfacing, slot capture, and 1 Hz UPS energy).

import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { scrubVerifierOutput } from './bench-verify.mjs';
import { resetMergedProfileCache, resolveModelProfile } from './bench-profiles.mjs';
import * as providersMod from './bench-providers.mjs';
import { placeLabels } from './chart-svg.mjs';
import * as benchEnergyMod from './bench-energy.mjs';
const { runEnergySelfTest } = benchEnergyMod;

const { callProvider, resolveRates } = providersMod;
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');

export async function runSelfTest() {
  // 1. Merged Layer 0 + Layer 1 profile resolution & specificity
  const helium = resolveModelProfile('gemini-4-helium', 'balanced');
  assert.ok(helium, 'Expected gemini-4-helium profile from Layer 1 bundle');
  assert.equal(helium.reasoning_effort, 'low');
  assert.equal(helium.max_tokens, 8192);
  assert.equal(helium.pricing?.output_usd_per_1m, 7.5);

  const nano = resolveModelProfile('gpt-5.4-nano', 'balanced');
  const full54 = resolveModelProfile('gpt-5.4', 'balanced');
  assert.equal(nano?.pricing?.output_usd_per_1m, 1.25, 'gpt-5.4-nano* must beat gpt-5.4*');
  assert.equal(full54?.pricing?.output_usd_per_1m, 15.0);

  // 2. Category -> profile task kind mapping & Haiku hard-task override
  assert.equal(typeof globalThis.__benchHooks?.mapTaskKind, 'function', 'mapTaskKind missing');
  const { mapTaskKind, resolveTaskParams, wouldExceedBudget } = globalThis.__benchHooks;
  assert.equal(mapTaskKind('hard', 'coding', 'hard-code-glob'), 'hard');
  assert.equal(mapTaskKind('routine', 'coding', 'code-semver'), 'code');
  assert.equal(mapTaskKind('routine', 'debugging', 'debug-offbyone'), 'code');
  assert.equal(mapTaskKind('routine', 'refactoring', 'refactor-dedup-linear'), 'code');
  assert.equal(mapTaskKind('routine', 'review', 'review-sql-injection'), 'security_audit');
  assert.equal(mapTaskKind('routine', 'docs', 'docs-changelog'), 'prose');

  const haiku5 = resolveModelProfile('claude-haiku-5-5', 'balanced');
  const haikuHard = resolveTaskParams(
    { maxTokens: 4096, maxTokensExplicit: false, effort: 'none', effortExplicit: false },
    haiku5,
    { tier: 'hard', category: 'coding', id: 'hard-code-lru-ttl' },
  );
  assert.equal(haikuHard.maxTokens, 8192, 'Haiku 5.5 hard tasks must step up to 8192 max_tokens');

  // 3. Verified pricing for all 33 target cloud variants (zero generic 3/15 unintended fallbacks)
  const ALL_33 = [
    ['openrouter', 'deepseek/deepseek-v4.1-flash-1214', 0.10],
    ['openrouter', 'deepseek/deepseek-v4-flash', 0.18],
    ['openrouter', 'deepseek/deepseek-v4.1-flash', 0.24],
    ['openrouter', 'deepseek/deepseek-v4.1-flash-1017', 0.30],
    ['openrouter', 'deepseek/deepseek-r1-0528', 2.15],
    ['openrouter', 'deepseek/deepseek-v4-pro', 1.5217],
    ['gemini', 'gemini-3.1-flash-lite', 1.50],
    ['gemini', 'gemini-3.5-flash-lite', 2.50],
    ['gemini', 'gemini-3.6-flash', 3.75],
    ['gemini', 'gemini-3.7-flash', 3.75],
    ['gemini', 'gemini-3.8-flash', 4.125],
    ['gemini', 'gemini-4-helium', 7.50],
    ['gemini', 'gemini-4-hydrogen', 7.50],
    ['gemini', 'gemini-3.1-pro-preview', 12.00],
    ['gemini', 'gemini-4-neon', 15.00],
    ['gemini', 'gemini-4-carbon', 20.00],
    ['gemini', 'gemini-4-argon', 20.00],
    ['anthropic', 'claude-haiku-5-5', 0.50],
    ['anthropic', 'claude-haiku-4-5-20251001', 5.00],
    ['anthropic', 'claude-sonnet-5-5', 10.00],
    ['anthropic', 'claude-sonnet-5-6', 10.00],
    ['anthropic', 'claude-sonnet-4-6', 15.00],
    ['anthropic', 'claude-opus-5-5', 20.00],
    ['anthropic', 'claude-opus-5-6', 20.00],
    ['anthropic', 'claude-opus-4-8', 25.00],
    ['openai', 'gpt-5.4-nano', 1.25],
    ['openai', 'gpt-5.6-luna', 1.20],
    ['openai', 'gpt-5.4-mini', 4.50],
    ['openai', 'gpt-5.3-codex', 14.00],
    ['openai', 'gpt-5.6-terra', 12.00],
    ['openai', 'gpt-5.4', 15.00],
    ['openai', 'gpt-5.5', 30.00],
    ['openai', 'gpt-5.6-sol', 33.00],
  ];
  for (const [prov, mod, expectedOut] of ALL_33) {
    const prof = resolveModelProfile(mod, 'balanced');
    const r = resolveRates(prov, mod, NaN, NaN, prof?.pricing, prof?.pattern);
    assert.equal(r.out, expectedOut, `Rate mismatch for ${mod}: got ${r.out}, expected ${expectedOut}`);
  }

  // 4. OpenRouter 402 max_tokens step-down sequence
  assert.equal(typeof providersMod.stepDownMaxTokens, 'function', 'stepDownMaxTokens missing');
  assert.deepEqual(providersMod.stepDownMaxTokens(16384), [16384, 8192, 4096]);
  assert.deepEqual(providersMod.stepDownMaxTokens(8192), [8192, 4096]);
  assert.deepEqual(providersMod.stepDownMaxTokens(4096), [4096]);

  // 5. Pre-call worst-case $10.00 budget reservation guard
  assert.equal(
    wouldExceedBudget(9.85, 10.0, 1800, 12288, { in: 5.5, out: 33.0 }).halt,
    true,
    'Must halt when worst-case call output could breach $10.00',
  );
  assert.equal(
    wouldExceedBudget(9.50, 10.0, 1800, 12288, { in: 5.5, out: 33.0 }).halt,
    false,
    'Must permit call when worst-case call output fits within $10.00',
  );

  // 6. 2D scatter label relaxation on dense 100%-band cluster
  const bounds = { minX: 320, maxX: 1310, minY: 136, maxY: 880 };
  const dense = Array.from({ length: 14 }, (_, idx) => ({
    x: 420 + idx * 44,
    y: 182 + (idx % 2) * 18,
    text: `model-variant-${idx + 1} (20/20)`,
    dx: 10,
    dy: -8,
  }));
  const placed = placeLabels(dense, bounds, dense.map((d) => ({ x: d.x, y: d.y, r: 9 })));
  for (let i = 0; i < placed.length; i++) {
    for (let j = i + 1; j < placed.length; j++) {
      const a = placed[i], b = placed[j];
      const ox = Math.min(a.lx + a.w, b.lx + b.w) - Math.max(a.lx, b.lx);
      const oy = Math.min(a.ly + a.h, b.ly + b.h) - Math.max(a.ly, b.ly);
      assert.ok(ox <= 1 || oy <= 1, `Labels ${i} and ${j} overlap (ox=${ox}, oy=${oy})`);
    }
  }

  // 7. OpenAI /v1/responses candidate & SSE event parser for Responses-only models (gpt-5.3-codex)
  assert.equal(typeof providersMod.buildOpenAiResponsesCandidates, 'function', 'buildOpenAiResponsesCandidates missing');
  const rc = providersMod.buildOpenAiResponsesCandidates('gpt-5.3-codex', [{ role: 'user', content: 'hi' }], 8192, 'medium');
  assert.equal(rc[0].body.max_output_tokens, 8192);
  assert.equal(rc[0].body.reasoning?.effort, 'medium');
  assert.equal(rc[0].body.stream, true);

  // 8. Error-path regression: non-200 on Gemini/Anthropic must surface HTTP status, not ReferenceError
  const origFetch = globalThis.fetch;
  const origGemKey = process.env.GEMINI_API_KEY;
  try {
    process.env.GEMINI_API_KEY = 'test-dummy';
    globalThis.fetch = async () => ({ ok: false, status: 404, text: async () => 'model not found' });
    await assert.rejects(
      () => callProvider({ provider: 'gemini', model: 'gemini-nonexistent', messages: [{ role: 'user', content: 'x' }], maxTokens: 64, effort: 'low' }),
      /HTTP 404: model not found/,
    );
  } finally {
    globalThis.fetch = origFetch;
    if (origGemKey === undefined) delete process.env.GEMINI_API_KEY;
    else process.env.GEMINI_API_KEY = origGemKey;
  }

  // 9. Standalone Layer-0-only fallback (clean clone without Layer 1 dist/ or synced cache)
  const origBundle = process.env.LOCAILITY_PROFILES_BUNDLE;
  const origXdg = process.env.XDG_STATE_HOME;
  try {
    process.env.LOCAILITY_PROFILES_BUNDLE = '/nonexistent-bundle.json';
    process.env.XDG_STATE_HOME = '/nonexistent-state';
    resetMergedProfileCache();
    const l0Helium = resolveModelProfile('gemini-4-helium', 'balanced');
    assert.ok(l0Helium, 'Layer 0 rules/model_profiles.json must resolve gemini-4-helium standalone');
    for (const [prov, mod, expectedOut] of ALL_33) {
      const prof = resolveModelProfile(mod, 'balanced');
      const r = resolveRates(prov, mod, NaN, NaN, prof?.pricing, prof?.pattern);
      assert.equal(r.out, expectedOut, `Layer-0 standalone rate mismatch for ${mod}: got ${r.out}, expected ${expectedOut}`);
    }
    const l0Haiku5 = resolveModelProfile('claude-haiku-5-5', 'balanced');
    assert.equal(
      resolveTaskParams({ maxTokens: 4096, maxTokensExplicit: false, effort: 'none', effortExplicit: false }, l0Haiku5, { tier: 'hard', category: 'coding', id: 'hard-code-lru-ttl' }).maxTokens,
      8192,
      'Layer-0 standalone Haiku 5.5 hard tasks must step up to 8192',
    );
    const l0Qwen4b = resolveModelProfile('qwen3-4b', 'balanced');
    assert.equal(l0Qwen4b?.thinking_model, true, 'Layer-0 standalone qwen3-4b must mark thinking_model=true');
    assert.equal(l0Qwen4b?.max_tokens, 4096, 'Layer-0 standalone qwen3-4b must default max_tokens to 4096');
    assert.equal(
      resolveTaskParams({ maxTokens: 4096, maxTokensExplicit: false, effort: 'none', effortExplicit: false }, l0Qwen4b, { tier: 'routine', category: 'coding', id: 'code-semver' }).maxTokens,
      6144,
      'Layer-0 standalone qwen3-4b code tasks must step up to 6144',
    );
    const l0Qwen14b = resolveModelProfile('qwen3-14b', 'balanced');
    assert.equal(l0Qwen14b?.thinking_model, true, 'Layer-0 standalone qwen3-14b must mark thinking_model=true');
    assert.equal(l0Qwen14b?.max_tokens, 6144, 'Layer-0 standalone qwen3-14b must default max_tokens to 6144');
  } finally {
    if (origBundle === undefined) delete process.env.LOCAILITY_PROFILES_BUNDLE;
    else process.env.LOCAILITY_PROFILES_BUNDLE = origBundle;
    if (origXdg === undefined) delete process.env.XDG_STATE_HOME;
    else process.env.XDG_STATE_HOME = origXdg;
    resetMergedProfileCache();
  }

  // 10. Report Section 4 Hard Matrix TRUNC/FAIL parity against cloud-comparison-v0.11.json
  const mdPath = path.join(ROOT, 'docs/benchmarks/cloud-comparison-v0.11.md');
  if (fs.existsSync(mdPath)) {
    const md = fs.readFileSync(mdPath, 'utf8');
    assert.ok(md.includes('| `gemini-4-carbon` | FAIL | FAIL |'), 'gemini-4-carbon glob must be FAIL, not TRUNC');
    assert.ok(md.includes('| `gemini-3.5-flash-lite` | FAIL | FAIL |'), 'gemini-3.5-flash-lite glob must be FAIL, not TRUNC');
    assert.ok(md.includes('| `claude-haiku-4-5-20251001` | FAIL | FAIL |'), 'claude-haiku-4-5-20251001 glob must be FAIL, not TRUNC');
    assert.ok(md.includes('| `qwen3-0.6b` (local `slot1`) | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | FAIL |'), 'qwen3-0.6b sec-review must be TRUNC');
    assert.ok(md.includes('| `qwen3-0.6b` (LAN `worker-gpu`) | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | FAIL | FAIL | FAIL |'), 'qwen3-0.6b LAN worker Hard row parity');
  }

  // 11. Local X-LOCAILITY-Slot capture, --expect-slot enforcement, and --label-tag parsing
  const origFetchSlot = globalThis.fetch;
  try {
    const encoder = new TextEncoder();
    const ssePayload = [
      'data: {"choices":[{"delta":{"content":"ok"},"finish_reason":null}]}\n\n',
      'data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":8,"completion_tokens":2}}\n\n',
      'data: [DONE]\n\n',
    ].join('');
    globalThis.fetch = async () => ({
      ok: true,
      status: 200,
      headers: new Headers({ 'X-LOCAILITY-Slot': 'worker-gpu', 'X-LOCAILITY-Queue-Ms': '4' }),
      body: new ReadableStream({
        start(ctrl) {
          ctrl.enqueue(encoder.encode(ssePayload));
          ctrl.close();
        },
      }),
    });
    const localRes = await callProvider({
      provider: 'local',
      gatewayUrl: 'http://127.0.0.1:18765',
      model: 'qwen3-0.6b',
      messages: [{ role: 'user', content: 'hi' }],
      maxTokens: 16,
      effort: 'none',
      taskId: 'slot-check',
    });
    assert.equal(localRes.served_slot, 'worker-gpu', 'callProvider(local) must capture X-LOCAILITY-Slot');
    assert.equal(localRes.queue_ms, 4, 'callProvider(local) must capture X-LOCAILITY-Queue-Ms');
  } finally {
    globalThis.fetch = origFetchSlot;
  }
  assert.equal(typeof globalThis.__benchHooks?.parseArgs, 'function', 'parseArgs hook missing');
  const parsedWorker = globalThis.__benchHooks.parseArgs([
    '--arm', 'local', '--model', 'qwen3-0.6b', '--expect-slot', 'worker-gpu', '--label-tag', 'LAN worker',
  ]);
  assert.equal(parsedWorker.expectSlot, 'worker-gpu');
  assert.equal(parsedWorker.labelTag, 'LAN worker');
  assert.equal(typeof globalThis.__benchHooks?.assertExpectedSlot, 'function', 'assertExpectedSlot hook missing');
  globalThis.__benchHooks.assertExpectedSlot('worker-gpu', 'worker-gpu');
  globalThis.__benchHooks.assertExpectedSlot('', 'slot1');
  assert.throws(
    () => globalThis.__benchHooks.assertExpectedSlot('worker-gpu', 'slot1'),
    (err) => err.fatal === true && /expected served slot 'worker-gpu', got 'slot1'/.test(err.message),
  );
  assert.equal(scrubVerifierOutput('/' + 'home/alice/.rustup/lib.rs /tmp/locaility-bench-cloud-q194yJ/s.rs'), '<home>/.rustup/lib.rs <bench-tmp>/s.rs');

  // 12. 1 Hz auto-tared UPS benchmark energy window & chart rendering
  await runEnergySelfTest(globalThis.__benchHooks);
  assert.equal(benchEnergyMod.DEFAULT_BENCH_COST_PER_KWH, 0.16, 'DEFAULT_BENCH_COST_PER_KWH must be 0.16');
  assert.equal(typeof benchEnergyMod.resolveBenchCostPerKwh, 'function', 'resolveBenchCostPerKwh must be exported');
  assert.deepEqual(
    benchEnergyMod.resolveBenchCostPerKwh(NaN, null),
    { rate: 0.16, source: 'default_reference_usd' },
  );
  assert.deepEqual(
    benchEnergyMod.resolveBenchCostPerKwh(NaN, 0.22),
    { rate: 0.22, source: 'gateway_config' },
  );
  assert.deepEqual(
    benchEnergyMod.resolveBenchCostPerKwh(0.0, 0.22),
    { rate: 0.0, source: 'cli_override' },
  );
  const defInteg = benchEnergyMod.integrateEnergySamples(
    { wall_w: 150 },
    [{ ts_ms: 1000, wall_w: 450 }, { ts_ms: 4000, wall_w: 450 }],
    180,
    null,
  );
  assert.equal(defInteg.electricity_cost_usd, 0.00004, 'null costPerKwh must default to $0.16/kWh');
  const zeroInteg = benchEnergyMod.integrateEnergySamples(
    { wall_w: 150 },
    [{ ts_ms: 1000, wall_w: 450 }, { ts_ms: 4000, wall_w: 450 }],
    180,
    0,
  );
  assert.equal(zeroInteg.electricity_cost_usd, 0, 'explicit 0 costPerKwh must report $0');
  const defRollup = benchEnergyMod.summarizeRunEnergy([defInteg], { wall_w: 150 }, 180, null);
  assert.equal(defRollup.cost_per_kwh, 0.16);
  assert.equal(defRollup.cost_per_kwh_source, 'default_reference_usd');
  assert.equal(defRollup.electricity_cost_usd, 0.00004);
  process.stdout.write('bench-cloud --self-test: ALL 12 TEST GROUPS PASSED\n');
}
