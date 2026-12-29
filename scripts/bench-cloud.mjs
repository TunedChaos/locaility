#!/usr/bin/env node
// scripts/bench-cloud.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Zero-dependency multi-provider benchmark runner for LocAIlity.
// Runs deterministic routine (12 tasks) and/or Tier 2 Hard (8 tasks) suites
// against local LocAIlity gateway or direct Gemini, OpenAI, and Anthropic APIs
// using SSE streaming (TTFT, effective tok/s, thinking tokens, real spend),
// with a hard cumulative USD budget circuit breaker and optional hybrid
// local-iterate-then-cloud-escalation mode.

import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { scrubVerifierOutput, verifyTask } from './lib/bench-verify.mjs';
import {
  mapTaskKind,
  resetMergedProfileCache,
  resolveModelProfile,
  resolveTaskParams,
  wouldExceedBudget,
} from './lib/bench-profiles.mjs';
import * as providersMod from './lib/bench-providers.mjs';
import { placeLabels } from './lib/chart-svg.mjs';
const { callProvider, computeCostUsd, releaseLocalTask, resolveRates } = providersMod;

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

function parseArgs(argv) {
  const cfg = {
    arm: 'cloud',
    provider: 'gemini',
    model: '',
    suite: 'both',
    effort: 'medium',
    effortExplicit: false,
    gatewayUrl: process.env.LOCAILITY_GATEWAY_URL || 'http://127.0.0.1:18765',
    maxRounds: null,
    maxTokens: 4096,
    maxTokensExplicit: false,
    useProfile: false,
    posture: 'balanced',
    budgetUsd: 5.0,
    ledgerPath: '',
    taskFilter: '',
    escalateProvider: '',
    escalateModel: '',
    escalateEffort: 'medium',
    escalateEffortExplicit: false,
    inRate: NaN,
    outRate: NaN,
    expectSlot: '',
    labelTag: '',
    outPath: '',
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => argv[++i];
    switch (a) {
      case '--arm': cfg.arm = next(); break;
      case '--provider': cfg.provider = next(); break;
      case '--model': cfg.model = next(); break;
      case '--suite': cfg.suite = next(); break;
      case '--effort': cfg.effort = next(); cfg.effortExplicit = true; break;
      case '--gateway-url': cfg.gatewayUrl = next(); break;
      case '--max-rounds': cfg.maxRounds = Number(next()); break;
      case '--max-tokens': cfg.maxTokens = Number(next()); cfg.maxTokensExplicit = true; break;
      case '--use-profile': cfg.useProfile = true; break;
      case '--posture': cfg.posture = next(); break;
      case '--budget-usd': cfg.budgetUsd = Number(next()); break;
      case '--ledger': cfg.ledgerPath = next(); break;
      case '--task': cfg.taskFilter = next(); break;
      case '--escalate-provider': cfg.escalateProvider = next(); break;
      case '--escalate-model': cfg.escalateModel = next(); break;
      case '--escalate-effort': cfg.escalateEffort = next(); cfg.escalateEffortExplicit = true; break;
      case '--in-rate': cfg.inRate = Number(next()); break;
      case '--out-rate': cfg.outRate = Number(next()); break;
      case '--expect-slot': cfg.expectSlot = next(); break;
      case '--label-tag': cfg.labelTag = next(); break;
      case '--out': cfg.outPath = next(); break;
      case '-h': case '--help':
        printUsage();
        process.exit(0);
      default:
        throw new Error('unknown option: ' + a);
    }
  }
  if (!cfg.model) throw new Error('--model is required');
  if (cfg.arm === 'local' || cfg.arm === 'hybrid') cfg.provider = 'local';
  const profile = cfg.useProfile ? resolveModelProfile(cfg.model, cfg.posture) : null;
  if (profile) {
    if (!cfg.effortExplicit) {
      if (profile.reasoning_effort) cfg.effort = profile.reasoning_effort;
      else if (profile.thinking_model === false) cfg.effort = 'none';
    }
    if (!cfg.maxTokensExplicit && profile.max_tokens) cfg.maxTokens = profile.max_tokens;
    if (cfg.maxRounds === null && profile.max_rounds && cfg.provider === 'local') {
      cfg.maxRounds = profile.max_rounds;
    }
    cfg.profileApplied = profile;
  }
  if (cfg.useProfile && cfg.escalateModel) {
    cfg.escalateProfile = resolveModelProfile(cfg.escalateModel, cfg.posture);
    if (cfg.escalateProfile && !cfg.escalateEffortExplicit) {
      if (cfg.escalateProfile.reasoning_effort) cfg.escalateEffort = cfg.escalateProfile.reasoning_effort;
      else if (cfg.escalateProfile.thinking_model === false) cfg.escalateEffort = 'none';
    }
  }
  if (cfg.maxRounds === null) cfg.maxRounds = cfg.provider === 'local' ? 5 : 1;
  return cfg;
}

function assertExpectedSlot(expectSlot, servedSlot) {
  if (expectSlot && servedSlot !== expectSlot) {
    throw Object.assign(new Error(`expected served slot '${expectSlot}', got '${servedSlot || 'none'}'`), { fatal: true });
  }
}

globalThis.__benchHooks = { assertExpectedSlot, mapTaskKind, parseArgs, resolveTaskParams, wouldExceedBudget };

function printUsage() {
  process.stdout.write(
    'Usage: node scripts/bench-cloud.mjs --arm local|cloud|hybrid --provider local|gemini|openai|anthropic|openrouter --model <id> [options]\n' +
    'Options:\n' +
    '  --suite routine|hard|both      Task suite (default: both)\n' +
    '  --effort low|medium|high|none  Reasoning effort (default: medium)\n' +
    '  --max-rounds <n>               Max rounds (default: 5 local, 1 cloud)\n' +
    '  --max-tokens <n>               Max output tokens per call (default: 4096)\n' +
    '  --use-profile                  Seed defaults from rules/model_profiles.json\n' +
    '  --posture eco|balanced|quality Profile posture when --use-profile is set\n' +
    '  --budget-usd <usd>             Hard cumulative spend limit (default: 5.00)\n' +
    '  --ledger <path>                Shared JSONL spend ledger across models\n' +
    '  --task <id>                    Run only a single task id\n' +
    '  --escalate-provider <p>        Cloud provider for hybrid escalation\n' +
    '  --escalate-model <m>           Cloud model for hybrid escalation\n' +
    '  --expect-slot <slot>           Require local gateway X-LOCAILITY-Slot match\n' +
    '  --label-tag <tag>              Optional chart/report label tag\n' +
    '  --out <path>                   Write JSON report to file\n'
  );
}

function loadTasks(suite, taskFilter) {
  const files = [];
  if (suite === 'routine' || suite === 'both') {
    files.push({ tier: 'routine', file: path.join(ROOT, 'docs/benchmarks/ab-tasks.json') });
  }
  if (suite === 'hard' || suite === 'both') {
    files.push({ tier: 'hard', file: path.join(ROOT, 'docs/benchmarks/ab-tasks-hard.json') });
  }
  if (files.length === 0) throw new Error('invalid --suite: ' + suite);

  const tasks = [];
  for (const entry of files) {
    const raw = JSON.parse(fs.readFileSync(entry.file, 'utf8'));
    for (const t of raw.tasks || []) {
      if (taskFilter && t.id !== taskFilter) continue;
      tasks.push({ ...t, tier: entry.tier });
    }
  }
  return tasks;
}

function readLedgerSpend(ledgerPath) {
  if (!ledgerPath || !fs.existsSync(ledgerPath)) return 0;
  let total = 0;
  for (const line of fs.readFileSync(ledgerPath, 'utf8').split('\n')) {
    if (!line.trim()) continue;
    try {
      const row = JSON.parse(line);
      if (typeof row.cost_usd === 'number') total += row.cost_usd;
    } catch {
      // Ignore malformed trailing line.
    }
  }
  return total;
}

function appendLedger(ledgerPath, row) {
  if (!ledgerPath) return;
  fs.mkdirSync(path.dirname(path.resolve(ledgerPath)), { recursive: true });
  fs.appendFileSync(ledgerPath, JSON.stringify(row) + '\n', 'utf8');
}

function median(values) {
  const clean = values.filter((v) => typeof v === 'number' && Number.isFinite(v)).sort((a, b) => a - b);
  if (clean.length === 0) return 0;
  const mid = Math.floor(clean.length / 2);
  return clean.length % 2 === 1 ? clean[mid] : Math.round(((clean[mid - 1] + clean[mid]) / 2) * 10) / 10;
}

function round4(n) { return Math.round(n * 10000) / 10000; }
function round1(n) { return Math.round(n * 10) / 10; }

async function runSelfTest() {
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
  process.stdout.write('bench-cloud --self-test: ALL 11 TEST GROUPS PASSED\n');
}

async function main() {
  if (process.argv.includes('--self-test')) {
    await runSelfTest();
    return;
  }
  const cfg = parseArgs(process.argv.slice(2));
  const tasks = loadTasks(cfg.suite, cfg.taskFilter);
  if (tasks.length === 0) throw new Error('no matching tasks found');

  const rates = resolveRates(cfg.provider, cfg.model, cfg.inRate, cfg.outRate, cfg.profileApplied?.pricing, cfg.profileApplied?.pattern);
  const escRates = cfg.escalateModel
    ? resolveRates(cfg.escalateProvider, cfg.escalateModel, NaN, NaN, cfg.escalateProfile?.pricing, cfg.escalateProfile?.pattern)
    : { in: 0, out: 0, cached_in: 0 };

  const workdir = fs.mkdtempSync(path.join(os.tmpdir(), 'locaility-bench-cloud-'));
  const results = [];
  let runCostUsd = 0;
  let budgetHalted = false;
  let effectiveEffort = cfg.effort;
  const servedSlotsSet = new Set();
  const runStart = performance.now();

  try {
    for (const task of tasks) {
      const taskResolved = resolveTaskParams(cfg, cfg.profileApplied, task);
      const callMaxTokens = taskResolved.maxTokens;
      const callEffort = taskResolved.effort;
      const taskMaxRounds = cfg.provider === 'local' && taskResolved.maxRounds
        ? Math.min(cfg.maxRounds, taskResolved.maxRounds)
        : cfg.maxRounds;

      const priorSpend = cfg.ledgerPath ? Math.max(readLedgerSpend(cfg.ledgerPath), runCostUsd) : runCostUsd;
      if (cfg.provider !== 'local') {
        const preGuard = wouldExceedBudget(priorSpend, cfg.budgetUsd, task.prompt.length, callMaxTokens, rates);
        if (preGuard.halt) {
          process.stderr.write(
            `bench-cloud: BUDGET HALT before ${task.id}: spent $${priorSpend.toFixed(4)} + ` +
            `worst-case $${preGuard.estWorstCallUsd.toFixed(4)} > limit $${cfg.budgetUsd.toFixed(2)}\n`
          );
          budgetHalted = true;
          break;
        }
      }

      const taskStart = performance.now();
      let messages = [{ role: 'user', content: task.prompt }];
      let passed = false;
      let passedFirstPass = false;
      let escalated = false;
      let rounds = 0;
      let lastErr = '';

      let fpIn = 0, fpOut = 0, fpVis = 0, fpThink = 0, fpCached = 0;
      let retryIn = 0, retryOut = 0, retryVis = 0, retryThink = 0;
      let cloudIn = 0, cloudOut = 0, cloudVis = 0, cloudThink = 0, cloudCached = 0;
      let taskCostUsd = 0;
      let firstTtftMs = 0, firstVisTtftMs = 0, firstTps = 0, firstOverallTps = 0, firstVisTps = 0;
      let firstSlot = null;
      let thinkingEstimated = false;

      for (let round = 1; round <= taskMaxRounds; round++) {
        if (cfg.provider !== 'local' && round > 1) {
          const roundSpend = cfg.ledgerPath ? Math.max(readLedgerSpend(cfg.ledgerPath), runCostUsd) : runCostUsd;
          const msgChars = messages.reduce((s, m) => s + (m.content?.length || 0), 0);
          const rGuard = wouldExceedBudget(roundSpend, cfg.budgetUsd, msgChars, callMaxTokens, rates);
          if (rGuard.halt) {
            budgetHalted = true;
            break;
          }
        }
        rounds = round;
        let res;
        try {
          res = await callProvider({
            provider: cfg.provider,
            gatewayUrl: cfg.gatewayUrl,
            model: cfg.model,
            messages,
            maxTokens: callMaxTokens,
            effort: callEffort,
            taskId: task.id,
            profileHeader: cfg.useProfile ? cfg.posture : 'off',
            taskKind: taskResolved.taskKind,
          });
          if (cfg.provider === 'local') {
            assertExpectedSlot(cfg.expectSlot, res.served_slot);
            if (res.served_slot) servedSlotsSet.add(res.served_slot);
            if (round === 1) firstSlot = res.served_slot;
          }
        } catch (err) {
          if (err?.fatal) { if (cfg.provider === 'local') await releaseLocalTask(cfg.gatewayUrl, task.id); throw err; }
          lastErr = 'api error: ' + String(err.message || err);
          break;
        }

        effectiveEffort = res.effective_effort || effectiveEffort;
        if (res.thinking_estimated) thinkingEstimated = true;
        const callCost = computeCostUsd(res, rates);
        taskCostUsd += callCost;
        runCostUsd += callCost;
        if (cfg.provider !== 'local') {
          appendLedger(cfg.ledgerPath, {
            ts: new Date().toISOString(),
            provider: cfg.provider,
            model: cfg.model,
            task: task.id,
            round,
            cost_usd: callCost,
            input_tokens: res.input_tokens,
            billed_output_tokens: res.billed_output_tokens,
          });
        }

        if (round === 1) {
          firstTtftMs = res.ttft_ms;
          firstVisTtftMs = res.ttft_visible_ms;
          firstTps = res.predicted_tps ?? res.eff_tok_per_sec;
          firstOverallTps = res.overall_tok_per_sec;
          firstVisTps = res.visible_stream_tok_per_sec;
        }

        if (cfg.provider === 'local') {
          if (round === 1) {
            fpIn += res.input_tokens; fpOut += res.billed_output_tokens;
            fpVis += res.visible_output_tokens; fpThink += res.thinking_tokens;
            fpCached += res.cached_tokens;
          } else {
            retryIn += res.input_tokens; retryOut += res.billed_output_tokens;
            retryVis += res.visible_output_tokens; retryThink += res.thinking_tokens;
          }
        } else {
          cloudIn += res.input_tokens; cloudOut += res.billed_output_tokens;
          cloudVis += res.visible_output_tokens; cloudThink += res.thinking_tokens;
          cloudCached += res.cached_tokens;
        }

        const v = verifyTask(task, res.text, path.join(workdir, task.id));
        if (v.ok) {
          passed = true;
          if (round === 1) passedFirstPass = true;
          lastErr = '';
          break;
        }
        lastErr = v.error;
        messages = [
          ...messages,
          { role: 'assistant', content: res.text },
          { role: 'user', content: 'Verification failed:\n' + v.error + '\nFix the issue and return ONLY the corrected output.' },
        ];
      }

      if (cfg.provider === 'local') {
        await releaseLocalTask(cfg.gatewayUrl, task.id);
      }

      if (cfg.arm === 'hybrid' && !passed && cfg.escalateProvider && cfg.escalateModel) {
        const escPrompt =
          task.prompt +
          '\n\nLocal iterate attempt failed deterministic verification with:\n' +
          lastErr +
          '\nProvide ONLY the fixed final answer.';
        const escResolved = resolveTaskParams(
          {
            maxTokens: cfg.escalateProfile?.max_tokens || 8192,
            maxTokensExplicit: false,
            effort: cfg.escalateEffort,
            effortExplicit: cfg.escalateEffortExplicit,
          },
          cfg.escalateProfile,
          task,
        );
        const curSpend = cfg.ledgerPath ? Math.max(readLedgerSpend(cfg.ledgerPath), runCostUsd) : runCostUsd;
        const escGuard = wouldExceedBudget(curSpend, cfg.budgetUsd, escPrompt.length, escResolved.maxTokens, escRates);
        if (escGuard.halt) {
          budgetHalted = true;
        } else {
          escalated = true;
          try {
            const eres = await callProvider({
              provider: cfg.escalateProvider,
              gatewayUrl: cfg.gatewayUrl,
              model: cfg.escalateModel,
              messages: [{ role: 'user', content: escPrompt }],
              maxTokens: escResolved.maxTokens,
              effort: escResolved.effort,
              taskId: task.id + '-esc',
            });
            const escCost = computeCostUsd(eres, escRates);
            taskCostUsd += escCost;
            runCostUsd += escCost;
            cloudIn += eres.input_tokens; cloudOut += eres.billed_output_tokens;
            cloudVis += eres.visible_output_tokens; cloudThink += eres.thinking_tokens;
            cloudCached += eres.cached_tokens;
            appendLedger(cfg.ledgerPath, {
              ts: new Date().toISOString(),
              provider: cfg.escalateProvider,
              model: cfg.escalateModel,
              task: task.id + '-esc',
              round: 1,
              cost_usd: escCost,
              input_tokens: eres.input_tokens,
              billed_output_tokens: eres.billed_output_tokens,
            });
            const ev = verifyTask(task, eres.text, path.join(workdir, task.id + '-esc'));
            if (ev.ok) {
              passed = true;
              lastErr = '';
            } else {
              lastErr = ev.error;
            }
          } catch (err) {
            lastErr = 'escalation api error: ' + String(err.message || err);
          }
        }
      }

      const wallMs = Math.round(performance.now() - taskStart);
      process.stderr.write(
        `bench-cloud: [${cfg.model}] ${task.id.padEnd(28)} (${task.tier.padEnd(7)}) ` +
        `pass=${String(passed).padEnd(5)} r=${rounds} ttft=${firstTtftMs}ms tps=${firstTps} ` +
        `tok=${(fpOut + retryOut + cloudOut)} think=${(fpThink + retryThink + cloudThink)} ` +
        `wall=${wallMs}ms cost=$${taskCostUsd.toFixed(4)}\n`
      );

      results.push({
        id: task.id,
        tier: task.tier,
        category: task.category,
        passed,
        passed_first_pass: passedFirstPass,
        escalated,
        rounds,
        ttft_ms: firstTtftMs,
        ttft_visible_ms: firstVisTtftMs,
        eff_tok_per_sec: firstTps,
        overall_tok_per_sec: firstOverallTps,
        visible_stream_tok_per_sec: firstVisTps,
        wall_ms: wallMs,
        local_fp_in: fpIn,
        local_fp_out: fpOut,
        local_fp_visible: fpVis,
        local_fp_thinking: fpThink,
        local_fp_cached: fpCached,
        local_retry_in: retryIn,
        local_retry_out: retryOut,
        local_retry_visible: retryVis,
        local_retry_thinking: retryThink,
        cloud_in: cloudIn,
        cloud_out: cloudOut,
        cloud_visible: cloudVis,
        cloud_thinking: cloudThink,
        cloud_cached: cloudCached,
        thinking_estimated: thinkingEstimated,
        cost_usd: round4(taskCostUsd),
        ...(firstSlot ? { served_slot: firstSlot } : {}),
        error: lastErr,
      });
    }
  } finally {
    fs.rmSync(workdir, { recursive: true, force: true });
  }

  const totalWallMs = Math.round(performance.now() - runStart);
  const summarizeTier = (tierName) => {
    const subset = tierName ? results.filter((r) => r.tier === tierName) : results;
    return {
      total: subset.length,
      passed: subset.filter((r) => r.passed).length,
      first_pass_passed: subset.filter((r) => r.passed_first_pass).length,
      escalated: subset.filter((r) => r.escalated).length,
      wall_ms: subset.reduce((s, r) => s + r.wall_ms, 0),
      cost_usd: round4(subset.reduce((s, r) => s + r.cost_usd, 0)),
    };
  };

  const sum = (fn) => results.reduce((acc, r) => acc + fn(r), 0);
  const report = {
    arm: cfg.arm,
    provider: cfg.provider,
    model: cfg.model,
    ...(cfg.labelTag ? { label_tag: cfg.labelTag } : {}),
    ...(cfg.expectSlot ? { expected_slot: cfg.expectSlot } : {}),
    ...(servedSlotsSet.size ? { served_slots: [...servedSlotsSet] } : {}),
    escalate_provider: cfg.escalateProvider || null,
    escalate_model: cfg.escalateModel || null,
    suite: cfg.suite,
    effort_requested: cfg.effort,
    effort_effective: effectiveEffort,
    max_rounds: cfg.maxRounds,
    max_tokens: cfg.maxTokens,
    profile_applied: cfg.profileApplied ? { pattern: cfg.profileApplied.pattern, posture: cfg.profileApplied.posture } : null,
    rates_usd_per_1m: { input: rates.in, output: rates.out },
    measured_at: new Date().toISOString(),
    budget_halted: budgetHalted,
    summary: {
      combined: summarizeTier(null),
      routine: summarizeTier('routine'),
      hard: summarizeTier('hard'),
      total_rounds: sum((r) => r.rounds),
      retry_rounds: sum((r) => Math.max(0, r.rounds - 1)),
      median_ttft_ms: median(results.map((r) => r.ttft_ms)),
      median_ttft_visible_ms: median(results.map((r) => r.ttft_visible_ms)),
      median_eff_tok_per_sec: median(results.map((r) => r.eff_tok_per_sec)),
      median_overall_tok_per_sec: median(results.map((r) => r.overall_tok_per_sec)),
      median_visible_stream_tok_per_sec: median(results.map((r) => r.visible_stream_tok_per_sec)),
      total_wall_ms: totalWallMs,
      tokens_in: sum((r) => r.local_fp_in + r.local_retry_in + r.cloud_in),
      tokens_out_total: sum((r) => r.local_fp_out + r.local_retry_out + r.cloud_out),
      tokens_visible: sum((r) => r.local_fp_visible + r.local_retry_visible + r.cloud_visible),
      tokens_thinking: sum((r) => r.local_fp_thinking + r.local_retry_thinking + r.cloud_thinking),
      thinking_estimated: results.some((r) => r.thinking_estimated),
      total_cost_usd: round4(runCostUsd),
      avg_wall_s: results.length ? round1(totalWallMs / results.length / 1000) : 0,
    },
    tasks: results,
  };

  const json = JSON.stringify(report, null, 2) + '\n';
  if (cfg.outPath) {
    fs.mkdirSync(path.dirname(path.resolve(cfg.outPath)), { recursive: true });
    fs.writeFileSync(cfg.outPath, json, 'utf8');
  }
  process.stdout.write(json);
  if (budgetHalted) process.exit(3);
}

main().catch((err) => {
  process.stderr.write('bench-cloud: fatal: ' + String(err.stack || err) + '\n');
  process.exit(1);
});
