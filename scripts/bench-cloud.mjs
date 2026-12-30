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

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { verifyTask } from './lib/bench-verify.mjs';
import {
  mapTaskKind,
  resolveModelProfile,
  resolveTaskParams,
  wouldExceedBudget,
} from './lib/bench-profiles.mjs';
import * as providersMod from './lib/bench-providers.mjs';
import {
  probeIdleEnergyTare,
  resolveBenchCostPerKwh,
  resolveTargetNodeForSlot,
  startTaskEnergyWindow,
  summarizeRunEnergy,
  summarizeTier,
} from './lib/bench-energy.mjs';
import { runSelfTest } from './lib/bench-cloud-selftest.mjs';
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
    costPerKwh: NaN,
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
      case '--cost-per-kwh': cfg.costPerKwh = Number(next()); break;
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
    '  --cost-per-kwh <usd>           Electricity rate for wall-power cost (default: gateway config or $0.16/kWh USD ref)\n' +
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
  const taskEnergies = [];
  const energyNode = cfg.provider === 'local'
    ? await resolveTargetNodeForSlot(cfg.gatewayUrl, cfg.expectSlot, cfg.model)
    : 'local';
  const idleEnergy = cfg.provider === 'local'
    ? await probeIdleEnergyTare(cfg.gatewayUrl, energyNode, 4, 950)
    : { available: false, tare: { wall_w: null }, costPerKwh: null };
  const resolvedKwh = resolveBenchCostPerKwh(cfg.costPerKwh, idleEnergy.costPerKwh);
  const effCostPerKwh = resolvedKwh.rate;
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
      const energyWin = await startTaskEnergyWindow(
        cfg.gatewayUrl, energyNode, idleEnergy.tare, effCostPerKwh, 1000, idleEnergy.available,
      );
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
      const taskEnergy = await energyWin.finish(fpOut + retryOut);
      if (taskEnergy) taskEnergies.push(taskEnergy);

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
        ...(taskEnergy ? {
          mean_wall_w: taskEnergy.mean_wall_w,
          active_wall_w: taskEnergy.active_wall_w,
          wall_joules: taskEnergy.wall_joules,
          ...(taskEnergy.electricity_cost_usd != null ? { electricity_cost_usd: taskEnergy.electricity_cost_usd } : {}),
        } : {}),
        error: lastErr,
      });
    }
  } finally {
    fs.rmSync(workdir, { recursive: true, force: true });
  }

  const totalWallMs = Math.round(performance.now() - runStart);
  const sum = (fn) => results.reduce((acc, r) => acc + fn(r), 0);
  const localTokensOut = sum((r) => r.local_fp_out + r.local_retry_out);
  const runEnergySummary = summarizeRunEnergy(
    taskEnergies,
    idleEnergy.tare,
    localTokensOut,
    effCostPerKwh,
    resolvedKwh.source,
  );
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
      combined: summarizeTier(results, null),
      routine: summarizeTier(results, 'routine'),
      hard: summarizeTier(results, 'hard'),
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
      ...runEnergySummary,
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
