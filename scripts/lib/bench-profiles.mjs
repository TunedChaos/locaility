// scripts/lib/bench-profiles.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Layer 0 + Layer 1 model profile catalog loader, specificity matcher,
// task-category mapper, and pre-call worst-case USD budget guard for
// scripts/bench-cloud.mjs.

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');

function globMatch(pattern, text) {
  const esc = pattern.replace(/[.+^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*');
  return new RegExp('^' + esc + '$', 'i').test(text);
}

let cachedMergedProfiles = null;

export function resetMergedProfileCache() {
  cachedMergedProfiles = null;
}

function cmpBundleVer(a, b) {
  const pa = String(a || '').split('.').map((x) => Number(x) || 0);
  const pb = String(b || '').split('.').map((x) => Number(x) || 0);
  const len = Math.max(pa.length, pb.length);
  for (let i = 0; i < len; i++) {
    const da = pa[i] || 0, db = pb[i] || 0;
    if (da !== db) return da < db ? -1 : 1;
  }
  return 0;
}

export function loadMergedProfileCatalog() {
  if (cachedMergedProfiles) return cachedMergedProfiles;
  const merged = {};
  let activeVer = '';
  const stateHome = process.env.XDG_STATE_HOME || path.join(os.homedir(), '.local/state');
  const stateDir = process.env.LOCAILITY_STATE || path.join(stateHome, 'locaility');
  const sources = [
    path.join(ROOT, 'rules/model_profiles.json'),
    path.join(stateDir, 'model_profiles.cache.json'),
    process.env.LOCAILITY_PROFILES_BUNDLE || path.resolve(ROOT, '../locaility-profiles/dist/profiles-v1.json'),
  ];
  for (let idx = 0; idx < sources.length; idx++) {
    const file = sources[idx];
    if (!file || !fs.existsSync(file)) continue;
    try {
      const parsed = JSON.parse(fs.readFileSync(file, 'utf8'));
      const ver = parsed?.bundle_version || parsed?.bundle?.bundle_version || parsed?.updated?.replace(/-/g, '.') || '';
      // Never downgrade shipped Layer 0 with an older pre-update cache file; explicit/local dist overlay (idx === 2) always wins.
      if (idx === 1 && activeVer && ver && cmpBundleVer(ver, activeVer) < 0) continue;
      if (ver && (!activeVer || cmpBundleVer(ver, activeVer) > 0)) activeVer = ver;
      const entries = parsed?.profiles || parsed?.bundle?.profiles || {};
      for (const [pat, spec] of Object.entries(entries)) {
        merged[pat] = spec;
      }
    } catch {
      // Fail-safe skip on unreadable optional profile overlay.
    }
  }
  cachedMergedProfiles = merged;
  return merged;
}

export function clampProfileTokens(rawMaxTokens, bounds) {
  let tok = rawMaxTokens;
  if (!Number.isFinite(tok) || !bounds) return tok;
  const floorAbove = bounds.max_tokens_floor_above ?? 0;
  if (Number.isInteger(bounds.max_tokens_min) && tok > floorAbove) {
    tok = Math.max(tok, bounds.max_tokens_min);
  }
  if (Number.isInteger(bounds.max_tokens_max)) {
    tok = Math.min(tok, bounds.max_tokens_max);
  }
  return tok;
}

export function resolveModelProfile(modelId, posture = 'balanced') {
  const entries = loadMergedProfileCatalog();
  const target = String(modelId || '').trim().toLowerCase();
  if (!target || Object.keys(entries).length === 0) return null;
  const shortTarget = target.includes('/') ? target.split('/').pop() : target;
  const candidates = shortTarget !== target ? [target, shortTarget] : [target];

  let best = null;
  let bestScore = -1;
  for (const [pat, spec] of Object.entries(entries)) {
    const patLc = pat.toLowerCase();
    let score = -1;
    if (!patLc.includes('*')) {
      if (patLc === target) score = 10001;
      else if (patLc === shortTarget) score = 10000;
    } else if (patLc === '*') {
      score = 0;
    } else if (candidates.some((c) => globMatch(patLc, c))) {
      score = patLc.replace(/\*/g, '').length;
    }
    if (score < 0) continue;
    if (score > bestScore || (score === bestScore && best && pat < best.pattern)) {
      bestScore = score;
      best = { pattern: pat, spec };
    }
  }
  if (!best) return null;
  const base = { ...(best.spec.defaults || {}) };
  const postureMap = best.spec.by_posture || {};
  if (postureMap[posture]) Object.assign(base, postureMap[posture]);
  if (base.max_tokens) base.max_tokens = clampProfileTokens(base.max_tokens, best.spec.bounds);
  return {
    pattern: best.pattern,
    family: best.spec.family || best.pattern,
    posture,
    thinking_model: best.spec.thinking_model ?? null,
    ...base,
    bounds: best.spec.bounds || {},
    by_task: best.spec.by_task || {},
    pricing: best.spec.pricing || null,
  };
}

export function mapTaskKind(tier, category, taskId = '') {
  if (tier === 'hard') return 'hard';
  if (category === 'review') {
    return /sql|inject|auth|sec|ssrf|traversal|concurren/i.test(taskId) ? 'security_audit' : 'review';
  }
  if (category === 'coding' || category === 'debugging' || category === 'refactoring') return 'code';
  if (category === 'docs') return 'prose';
  return 'routine';
}

export function resolveTaskParams(baseCfg, profile, task) {
  const taskKind = mapTaskKind(task.tier, task.category, task.id);
  const secKind = mapTaskKind('routine', task.category, task.id);
  const byTaskMap = profile?.by_task || {};
  const byTask = task.tier === 'hard'
    ? (byTaskMap.hard || byTaskMap[secKind] || null)
    : (byTaskMap[taskKind] || (taskKind === 'security_audit' ? byTaskMap.review : null) || byTaskMap.routine || null);
  let maxTokens = !baseCfg.maxTokensExplicit
    ? (byTask?.max_tokens || profile?.max_tokens || baseCfg.maxTokens)
    : baseCfg.maxTokens;
  if (!baseCfg.maxTokensExplicit && profile?.bounds) {
    maxTokens = clampProfileTokens(maxTokens, profile.bounds);
  }
  const effort = !baseCfg.effortExplicit
    ? (byTask?.reasoning_effort || profile?.reasoning_effort || (profile?.thinking_model === false ? 'none' : baseCfg.effort))
    : baseCfg.effort;
  const maxRounds = byTask?.max_rounds || null;
  return { taskKind, maxTokens, effort, maxRounds };
}

export function wouldExceedBudget(priorSpend, budgetUsd, promptChars, maxTokens, rates) {
  if (!Number.isFinite(budgetUsd) || budgetUsd <= 0) return { halt: true, estWorstCallUsd: 0 };
  const estInTokens = Math.max(64, Math.ceil((promptChars || 0) / 3));
  const estWorstCallUsd = (estInTokens * (rates?.in || 0) + Math.max(0, maxTokens || 0) * (rates?.out || 0)) / 1e6;
  const halt = priorSpend >= budgetUsd || (priorSpend + estWorstCallUsd > budgetUsd);
  return { halt, estWorstCallUsd };
}
