// scripts/lib/bench-providers.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Zero-dependency SSE streaming API clients for local LocAIlity gateway,
// Google Gemini, OpenAI, and Anthropic direct APIs.

import crypto from 'node:crypto';

export const MODEL_RATES = {
  'gemini-3.1-flash-lite': { in: 0.25, out: 1.5, cached_in: 0.025 },
  'gemini-3.5-flash-lite': { in: 0.3, out: 2.5, cached_in: 0.03 },
  'gemini-3.6-flash': { in: 0.75, out: 3.75, cached_in: 0.075 },
  'gemini-3.7-flash': { in: 0.75, out: 3.75, cached_in: 0.075 },
  'gemini-3.8-flash': { in: 0.825, out: 4.125, cached_in: 0.0825 },
  'gemini-3.1-pro-preview': { in: 2.0, out: 12.0, cached_in: 0.2 },
  'gemini-4-helium': { in: 1.5, out: 7.5, cached_in: 0.075 },
  'gemini-4-hydrogen': { in: 1.5, out: 7.5, cached_in: 0.075 },
  'gemini-4-neon': { in: 3.0, out: 15.0, cached_in: 0.15 },
  'gemini-4-carbon': { in: 4.0, out: 20.0, cached_in: 0.2 },
  'gemini-4-argon': { in: 4.0, out: 20.0, cached_in: 0.2 },
  'gpt-5.4-nano': { in: 0.2, out: 1.25, cached_in: 0.02 },
  'gpt-5.6-luna': { in: 0.2, out: 1.2, cached_in: 0.02 },
  'gpt-5.4-mini': { in: 0.75, out: 4.5, cached_in: 0.075 },
  'gpt-5.3-codex': { in: 1.75, out: 14.0, cached_in: 0.175 },
  'gpt-5.6-terra': { in: 2.0, out: 12.0, cached_in: 0.2 },
  'gpt-5.4': { in: 2.5, out: 15.0, cached_in: 0.25 },
  'gpt-5.5': { in: 5.0, out: 30.0, cached_in: 0.5 },
  'gpt-5.6-sol': { in: 5.5, out: 33.0, cached_in: 0.55 },
  'claude-haiku-5-5': { in: 0.1, out: 0.5, cached_in: 0.01 },
  'claude-haiku-4-5-20251001': { in: 1.0, out: 5.0, cached_in: 0.1 },
  'claude-sonnet-5-5': { in: 2.0, out: 10.0, cached_in: 0.1 },
  'claude-sonnet-5-6': { in: 2.0, out: 10.0, cached_in: 0.1 },
  'claude-sonnet-4-6': { in: 3.0, out: 15.0, cached_in: 0.3 },
  'claude-opus-5-5': { in: 4.0, out: 20.0, cached_in: 0.2 },
  'claude-opus-5-6': { in: 4.0, out: 20.0, cached_in: 0.2 },
  'claude-opus-4-8': { in: 5.0, out: 25.0, cached_in: 0.5 },
  'deepseek/deepseek-v4.1-flash-1214': { in: 0.02, out: 0.1, cached_in: 0.018 },
  'deepseek/deepseek-v4-flash': { in: 0.09, out: 0.18, cached_in: 0.018 },
  'deepseek/deepseek-v4.1-flash': { in: 0.05, out: 0.24, cached_in: 0.018 },
  'deepseek/deepseek-v4.1-flash-1017': { in: 0.04, out: 0.3, cached_in: 0.0111 },
  'deepseek/deepseek-r1-0528': { in: 0.5, out: 2.15, cached_in: 0.35 },
  'deepseek/deepseek-v4-pro': { in: 0.85866, out: 1.5217, cached_in: 0.2 },
};

export function resolveRates(provider, model, overrideIn, overrideOut, profilePricing = null, profilePattern = '') {
  if (provider === 'local') {
    return { in: 0, out: 0, cached_in: 0 };
  }
  const profRates = profilePricing && Number.isFinite(profilePricing.input_usd_per_1m) && Number.isFinite(profilePricing.output_usd_per_1m)
    ? {
        in: profilePricing.input_usd_per_1m,
        out: profilePricing.output_usd_per_1m,
        cached_in: Number.isFinite(profilePricing.cached_input_usd_per_1m)
          ? profilePricing.cached_input_usd_per_1m
          : profilePricing.input_usd_per_1m * 0.1,
      }
    : null;
  const exactKnown = Object.prototype.hasOwnProperty.call(MODEL_RATES, model) ? MODEL_RATES[model] : null;
  const patSpecificity = String(profilePattern || '').replace(/\*/g, '').length;
  const shortLen = String(model || '').split('/').pop().length;
  // Prefer profilePricing when pattern specifically targets this variant (or model isn't in MODEL_RATES);
  // never let a shorter catch-all glob clobber an exact MODEL_RATES entry.
  const base = (profRates && (!exactKnown || !profilePattern || patSpecificity >= shortLen))
    ? profRates
    : (exactKnown ?? profRates ?? { in: 3.0, out: 15.0 });
  const inRate = Number.isFinite(overrideIn) ? overrideIn : base.in;
  const outRate = Number.isFinite(overrideOut) ? overrideOut : base.out;
  const cachedIn = Number.isFinite(overrideIn) ? inRate * 0.1 : (base.cached_in ?? inRate * 0.1);
  return { in: inRate, out: outRate, cached_in: cachedIn };
}

export function stepDownMaxTokens(requestedMaxTokens) {
  const req = Math.max(256, Math.floor(Number(requestedMaxTokens) || 4096));
  const out = [req];
  for (const cap of [8192, 4096]) {
    if (cap < req) out.push(cap);
  }
  return out;
}

export function computeCostUsd(usage, rates) {
  const inTok = Math.max(0, usage.input_tokens || 0);
  const cachedTok = Math.min(inTok, Math.max(0, usage.cached_tokens || 0));
  const uncachedIn = inTok - cachedTok;
  const outTok = Math.max(0, usage.billed_output_tokens || 0);
  return (uncachedIn * rates.in + cachedTok * (rates.cached_in ?? rates.in * 0.1) + outTok * rates.out) / 1e6;
}

export async function callProvider(opts) {
  const { provider } = opts;
  switch (provider) {
    case 'local':
      return callOpenAiCompat({ ...opts, isLocal: true });
    case 'openai':
      return callOpenAiCompat({ ...opts, isLocal: false, isOpenRouter: false });
    case 'openrouter':
      return callOpenAiCompat({ ...opts, isLocal: false, isOpenRouter: true });
    case 'gemini':
      return callGemini(opts);
    case 'anthropic':
      return callAnthropic(opts);
    default:
      throw new Error('unsupported provider: ' + String(provider));
  }
}

// One id per bench-cloud process (one benchmark run). Every request and fix
// round of a task within this run shares bench-<run>-<task>, so real fix
// rounds still count as rounds, while a rerun or a run on another model is a
// new process with a new run id and starts again at round 1.
export const benchRunId = crypto.randomBytes(6).toString('hex');

export function benchTaskTag(taskId) {
  return 'bench-' + benchRunId + '-' + taskId;
}

export async function releaseLocalTask(gatewayUrl, taskId) {
  const headers = { 'Content-Type': 'application/json' };
  if (process.env.LOCAILITY_ADMIN_TOKEN) {
    headers.Authorization = 'Bearer ' + process.env.LOCAILITY_ADMIN_TOKEN;
  }
  const url = gatewayUrl.replace(/\/$/, '') + '/admin/tasks/' + encodeURIComponent(benchTaskTag(taskId)) + '/release';
  try {
    await fetch(url, { method: 'POST', headers, body: '{}', signal: AbortSignal.timeout(5000) });
  } catch {
    // Best-effort cleanup of local task hold.
  }
}

async function fetchWithRetry(url, init, maxAttempts = 3) {
  let lastErr;
  for (let attempt = 1; attempt <= maxAttempts; attempt++) {
    try {
      const res = await fetch(url, { ...init, signal: AbortSignal.timeout(240_000) });
      if ((res.status === 429 || res.status === 503 || res.status === 529) && attempt < maxAttempts) {
        await res.text().catch(() => '');
        await sleep(attempt * 3000);
        continue;
      }
      return res;
    } catch (err) {
      lastErr = err;
      if (attempt < maxAttempts) {
        await sleep(attempt * 2000);
        continue;
      }
    }
  }
  throw lastErr ?? new Error('request failed');
}

async function readSseStream(res, onEvent) {
  const reader = res.body.getReader();
  const decoder = new TextDecoder('utf-8');
  let buf = '';
  let eventName = '';
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    buf += decoder.decode(value, { stream: true });
    let nl;
    while ((nl = buf.indexOf('\n')) !== -1) {
      const line = buf.slice(0, nl).replace(/\r$/, '');
      buf = buf.slice(nl + 1);
      if (line === '') {
        eventName = '';
        continue;
      }
      if (line.startsWith('event:')) {
        eventName = line.slice(6).trim();
        continue;
      }
      if (line.startsWith('data:')) {
        const data = line.slice(5).trim();
        if (!data || data === '[DONE]') continue;
        onEvent(eventName, data);
      }
    }
  }
  if (buf.trim().startsWith('data:')) {
    const data = buf.trim().slice(5).trim();
    if (data && data !== '[DONE]') onEvent(eventName, data);
  }
}

const responsesOnlyModels = new Set();

async function callOpenAiCompat({
  isLocal,
  isOpenRouter = false,
  gatewayUrl,
  model,
  messages,
  maxTokens,
  effort,
  taskId,
  profileHeader = '',
  taskKind = '',
}) {
  if (!isLocal && !isOpenRouter && responsesOnlyModels.has(model)) {
    return callOpenAiResponses({ model, messages, maxTokens, effort });
  }
  const url = isLocal
    ? gatewayUrl.replace(/\/$/, '') + '/v1/chat/completions'
    : isOpenRouter
      ? 'https://openrouter.ai/api/v1/chat/completions'
      : 'https://api.openai.com/v1/chat/completions';
  const headers = { 'Content-Type': 'application/json' };
  if (isLocal) {
    const taskTag = benchTaskTag(taskId);
    const hash = crypto.createHash('sha256').update('prompt-task:' + taskTag).digest();
    hash[6] = (hash[6] & 0x0f) | 0x50;
    hash[8] = (hash[8] & 0x3f) | 0x80;
    const h = hash.subarray(0, 16).toString('hex');
    const promptUuid = `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20, 32)}`;
    headers['X-LOCAILITY-Agent'] = 'bench-cloud';
    headers['X-LOCAILITY-Task'] = taskTag;
    headers['X-LOCAILITY-Prompt-Id'] = promptUuid;
    headers['X-LOCAILITY-Profile'] = profileHeader || 'off';
    if (taskKind) headers['X-LOCAILITY-Task-Kind'] = taskKind;
  } else if (isOpenRouter) {
    const key = process.env.OPENROUTER_API_KEY;
    if (!key) throw new Error('OPENROUTER_API_KEY is not set');
    headers.Authorization = 'Bearer ' + key;
    headers['HTTP-Referer'] = 'https://github.com/TunedChaos/locaility';
    headers['X-Title'] = 'LocAIlity Benchmark';
  } else {
    const key = process.env.OPENAI_API_KEY;
    if (!key) throw new Error('OPENAI_API_KEY is not set');
    headers.Authorization = 'Bearer ' + key;
  }

  const tokenSteps = isOpenRouter ? stepDownMaxTokens(maxTokens) : [maxTokens];
  let res;
  let effectiveEffort = effort || 'default';
  let tStart = performance.now();
  for (let s = 0; s < tokenSteps.length; s++) {
    const curMaxTokens = tokenSteps[s];
    const localBody = {
      model,
      messages,
      max_tokens: curMaxTokens,
      stream: true,
      stream_options: { include_usage: true },
    };
    if (!profileHeader || profileHeader === 'off') localBody.temperature = 0.0;
    const attempts = isLocal
      ? [{ body: localBody, eff: 'local' }]
      : isOpenRouter
        ? buildOpenRouterCandidates(model, messages, curMaxTokens, effort)
        : buildOpenAiCandidates(model, messages, curMaxTokens, effort);

    for (let i = 0; i < attempts.length; i++) {
      tStart = performance.now();
      effectiveEffort = attempts[i].eff;
      res = await fetchWithRetry(url, { method: 'POST', headers, body: JSON.stringify(attempts[i].body) });
      if (res.ok || res.status !== 400 || i === attempts.length - 1) break;
      await res.text().catch(() => '');
    }
    if (isOpenRouter && res && res.status === 402 && s < tokenSteps.length - 1) {
      await res.text().catch(() => '');
      continue;
    }
    break;
  }
  if (!res.ok) {
    const errText = await res.text().catch(() => '');
    if (!isLocal && !isOpenRouter && res.status === 404 && errText.includes('v1/responses')) {
      responsesOnlyModels.add(model);
      return callOpenAiResponses({ model, messages, maxTokens, effort });
    }
    throw new Error('HTTP ' + res.status + ': ' + errText.slice(0, 400));
  }

  let text = '';
  let thinkChars = 0;
  let firstAnyMs = null;
  let firstVisibleMs = null;
  let finishReason = '';
  let usage = null;
  let timings = null;

  await readSseStream(res, (_ev, raw) => {
    let chunk;
    try { chunk = JSON.parse(raw); } catch { return; }
    if (chunk.usage) usage = chunk.usage;
    if (chunk.timings) timings = chunk.timings;
    const choice = chunk.choices && chunk.choices[0];
    if (!choice) return;
    if (choice.finish_reason) finishReason = choice.finish_reason;
    const delta = choice.delta || {};
    const reasoning = delta.reasoning_content || delta.reasoning || '';
    const content = delta.content || '';
    if (reasoning) {
      if (firstAnyMs === null) firstAnyMs = performance.now() - tStart;
      thinkChars += reasoning.length;
    }
    if (content) {
      const now = performance.now() - tStart;
      if (firstAnyMs === null) firstAnyMs = now;
      if (firstVisibleMs === null) firstVisibleMs = now;
      text += content;
    }
  });

  const wallMs = performance.now() - tStart;
  const inputTokens = usage?.prompt_tokens ?? 0;
  const cachedTokens = usage?.prompt_tokens_details?.cached_tokens ?? timings?.cache_n ?? 0;
  const billedOut = usage?.completion_tokens ?? 0;
  let thinkingTokens = usage?.completion_tokens_details?.reasoning_tokens ?? 0;
  let thinkingEstimated = false;
  if (thinkingTokens === 0 && thinkChars > 0 && billedOut > 0) {
    thinkingTokens = Math.round(billedOut * (thinkChars / (thinkChars + text.length)));
    thinkingEstimated = true;
  }
  const visibleOut = Math.max(0, billedOut - thinkingTokens);
  return finalizeMetrics({
    text,
    input_tokens: inputTokens,
    cached_tokens: Math.max(0, cachedTokens),
    visible_output_tokens: visibleOut,
    thinking_tokens: thinkingTokens,
    thinking_estimated: thinkingEstimated,
    billed_output_tokens: billedOut,
    ttft_ms: firstAnyMs ?? wallMs,
    ttft_visible_ms: firstVisibleMs ?? wallMs,
    wall_ms: wallMs,
    predicted_tps: timings?.predicted_per_second ?? null,
    finish_reason: finishReason,
    effective_effort: effectiveEffort,
    served_slot: isLocal ? (res.headers?.get?.('x-locaility-slot') || null) : null,
    queue_ms: isLocal ? Number(res.headers?.get?.('x-locaility-queue-ms') || 0) : 0,
  });
}

function buildOpenRouterCandidates(model, messages, maxTokens, effort) {
  const list = [];
  if (effort && effort !== 'none') {
    list.push({
      eff: effort,
      body: { model, messages, temperature: 0.0, max_tokens: maxTokens, reasoning: { effort }, stream: true, stream_options: { include_usage: true } },
    });
  } else if (effort === 'none') {
    list.push({
      eff: 'none',
      body: { model, messages, temperature: 0.0, max_tokens: maxTokens, reasoning: { enabled: false }, stream: true, stream_options: { include_usage: true } },
    });
  }
  list.push({
    eff: 'default',
    body: { model, messages, temperature: 0.0, max_tokens: maxTokens, stream: true, stream_options: { include_usage: true } },
  });
  return list;
}

export function buildOpenAiResponsesCandidates(model, messages, maxTokens, effort) {
  const input = messages.map((m) => ({ role: m.role, content: m.content }));
  const list = [];
  if (effort && effort !== 'none') {
    list.push({
      eff: effort,
      body: { model, input, max_output_tokens: maxTokens, reasoning: { effort }, stream: true },
    });
  }
  list.push({
    eff: 'default',
    body: { model, input, max_output_tokens: maxTokens, stream: true },
  });
  return list;
}

async function callOpenAiResponses({ model, messages, maxTokens, effort }) {
  const key = process.env.OPENAI_API_KEY;
  if (!key) throw new Error('OPENAI_API_KEY is not set');
  const url = 'https://api.openai.com/v1/responses';
  const headers = { 'Content-Type': 'application/json', Authorization: 'Bearer ' + key };
  const attempts = buildOpenAiResponsesCandidates(model, messages, maxTokens, effort);

  let res;
  let effectiveEffort = effort || 'default';
  let tStart = performance.now();
  for (let i = 0; i < attempts.length; i++) {
    tStart = performance.now();
    effectiveEffort = attempts[i].eff;
    res = await fetchWithRetry(url, { method: 'POST', headers, body: JSON.stringify(attempts[i].body) });
    if (res.ok || res.status !== 400 || i === attempts.length - 1) break;
    await res.text().catch(() => '');
  }
  if (!res.ok) {
    const errText = await res.text().catch(() => '');
    throw new Error('HTTP ' + res.status + ': ' + errText.slice(0, 400));
  }

  let text = '';
  let thinkChars = 0;
  let firstAnyMs = null;
  let firstVisibleMs = null;
  let finishReason = 'stop';
  let usage = null;

  await readSseStream(res, (ev, raw) => {
    let chunk;
    try { chunk = JSON.parse(raw); } catch { return; }
    const type = chunk.type || ev;
    if (type === 'response.output_text.delta' && typeof chunk.delta === 'string' && chunk.delta) {
      const now = performance.now() - tStart;
      if (firstAnyMs === null) firstAnyMs = now;
      if (firstVisibleMs === null) firstVisibleMs = now;
      text += chunk.delta;
    } else if (
      (type === 'response.reasoning_summary_text.delta' || type === 'response.reasoning_text.delta') &&
      typeof chunk.delta === 'string' &&
      chunk.delta
    ) {
      if (firstAnyMs === null) firstAnyMs = performance.now() - tStart;
      thinkChars += chunk.delta.length;
    } else if ((type === 'response.completed' || type === 'response.incomplete') && chunk.response) {
      if (chunk.response.usage) usage = chunk.response.usage;
      if (chunk.response.status === 'incomplete') finishReason = 'length';
      if (!text && Array.isArray(chunk.response.output)) {
        for (const item of chunk.response.output) {
          for (const c of item?.content || []) {
            if (c?.type === 'output_text' && typeof c.text === 'string') text += c.text;
          }
        }
      }
    }
  });

  const wallMs = performance.now() - tStart;
  const inputTokens = usage?.input_tokens ?? 0;
  const cachedTokens = usage?.input_tokens_details?.cached_tokens ?? 0;
  const billedOut = usage?.output_tokens ?? 0;
  let thinkingTokens = usage?.output_tokens_details?.reasoning_tokens ?? 0;
  let thinkingEstimated = false;
  if (thinkingTokens === 0 && thinkChars > 0 && billedOut > 0) {
    thinkingTokens = Math.round(billedOut * (thinkChars / (thinkChars + text.length)));
    thinkingEstimated = true;
  }
  const visibleOut = Math.max(0, billedOut - thinkingTokens);
  return finalizeMetrics({
    text,
    input_tokens: inputTokens,
    cached_tokens: Math.max(0, cachedTokens),
    visible_output_tokens: visibleOut,
    thinking_tokens: thinkingTokens,
    thinking_estimated: thinkingEstimated,
    billed_output_tokens: billedOut,
    ttft_ms: firstAnyMs ?? wallMs,
    ttft_visible_ms: firstVisibleMs ?? wallMs,
    wall_ms: wallMs,
    predicted_tps: null,
    finish_reason: finishReason,
    effective_effort: effectiveEffort,
  });
}

function buildOpenAiCandidates(model, messages, maxTokens, effort) {
  const list = [];
  if (effort && effort !== 'none') {
    list.push({
      eff: effort,
      body: {
        model,
        messages,
        max_completion_tokens: maxTokens,
        reasoning_effort: effort,
        stream: true,
        stream_options: { include_usage: true },
      },
    });
  }
  list.push({
    eff: 'default',
    body: {
      model,
      messages,
      max_completion_tokens: maxTokens,
      stream: true,
      stream_options: { include_usage: true },
    },
  });
  return list;
}

async function callGemini({ model, messages, maxTokens, effort }) {
  const key = process.env.GEMINI_API_KEY;
  if (!key) throw new Error('GEMINI_API_KEY is not set');
  const url =
    'https://generativelanguage.googleapis.com/v1beta/models/' +
    encodeURIComponent(model) +
    ':streamGenerateContent?alt=sse';
  const headers = { 'Content-Type': 'application/json', 'x-goog-api-key': key };
  const contents = messages.map((m) => ({
    role: m.role === 'assistant' ? 'model' : 'user',
    parts: [{ text: m.content }],
  }));

  const candidates = [];
  if (effort && effort !== 'none') {
    candidates.push({
      eff: effort,
      body: {
        contents,
        generationConfig: {
          maxOutputTokens: maxTokens,
          thinkingConfig: { thinkingLevel: effort.toUpperCase(), includeThoughts: true },
        },
      },
    });
  }
  candidates.push({
    eff: 'default',
    body: { contents, generationConfig: { maxOutputTokens: maxTokens } },
  });

  let res;
  let effectiveEffort = effort || 'default';
  let tStart = performance.now();
  for (let i = 0; i < candidates.length; i++) {
    tStart = performance.now();
    effectiveEffort = candidates[i].eff;
    res = await fetchWithRetry(url, { method: 'POST', headers, body: JSON.stringify(candidates[i].body) });
    if (res.ok || res.status !== 400 || i === candidates.length - 1) break;
    await res.text().catch(() => '');
  }
  if (!res.ok) {
    const errText = await res.text().catch(() => '');
    throw new Error('HTTP ' + res.status + ': ' + errText.slice(0, 400));
  }

  let text = '';
  let firstAnyMs = null;
  let firstVisibleMs = null;
  let finishReason = '';
  let meta = null;

  await readSseStream(res, (_ev, raw) => {
    let chunk;
    try { chunk = JSON.parse(raw); } catch { return; }
    if (chunk.usageMetadata) meta = chunk.usageMetadata;
    const cand = chunk.candidates && chunk.candidates[0];
    if (!cand) return;
    if (cand.finishReason) finishReason = cand.finishReason;
    const parts = cand.content?.parts || [];
    for (const part of parts) {
      if (typeof part.text !== 'string' || !part.text) continue;
      const now = performance.now() - tStart;
      if (firstAnyMs === null) firstAnyMs = now;
      if (part.thought) continue;
      if (firstVisibleMs === null) firstVisibleMs = now;
      text += part.text;
    }
  });

  const wallMs = performance.now() - tStart;
  const inputTokens = meta?.promptTokenCount ?? 0;
  const cachedTokens = meta?.cachedContentTokenCount ?? 0;
  const visibleOut = meta?.candidatesTokenCount ?? 0;
  const thinkingTokens = meta?.thoughtsTokenCount ?? 0;
  const billedOut = visibleOut + thinkingTokens;
  return finalizeMetrics({
    text,
    input_tokens: inputTokens,
    cached_tokens: Math.max(0, cachedTokens),
    visible_output_tokens: visibleOut,
    thinking_tokens: thinkingTokens,
    thinking_estimated: false,
    billed_output_tokens: billedOut,
    ttft_ms: firstAnyMs ?? wallMs,
    ttft_visible_ms: firstVisibleMs ?? wallMs,
    wall_ms: wallMs,
    predicted_tps: null,
    finish_reason: finishReason,
    effective_effort: effectiveEffort,
  });
}

async function callAnthropic({ model, messages, maxTokens, effort }) {
  const key = process.env.ANTHROPIC_API_KEY;
  if (!key) throw new Error('ANTHROPIC_API_KEY is not set');
  const url = 'https://api.anthropic.com/v1/messages';
  const headers = {
    'Content-Type': 'application/json',
    'x-api-key': key,
    'anthropic-version': '2023-06-01',
  };

  const candidates = [];
  if (effort && effort !== 'none' && !model.includes('haiku')) {
    candidates.push({
      eff: effort,
      body: {
        model,
        messages,
        max_tokens: maxTokens,
        stream: true,
        thinking: { type: 'adaptive' },
        output_config: { effort },
      },
    });
    candidates.push({
      eff: 'budget-' + Math.min(2048, Math.floor(maxTokens / 2)),
      body: {
        model,
        messages,
        max_tokens: maxTokens,
        stream: true,
        thinking: { type: 'enabled', budget_tokens: Math.min(2048, Math.floor(maxTokens / 2)) },
      },
    });
  }
  candidates.push({
    eff: 'default',
    body: { model, messages, max_tokens: maxTokens, stream: true },
  });

  let res;
  let effectiveEffort = effort || 'default';
  let tStart = performance.now();
  for (let i = 0; i < candidates.length; i++) {
    tStart = performance.now();
    effectiveEffort = candidates[i].eff;
    res = await fetchWithRetry(url, { method: 'POST', headers, body: JSON.stringify(candidates[i].body) });
    if (res.ok || res.status !== 400 || i === candidates.length - 1) break;
    await res.text().catch(() => '');
  }
  if (!res.ok) {
    const errText = await res.text().catch(() => '');
    throw new Error('HTTP ' + res.status + ': ' + errText.slice(0, 400));
  }

  let text = '';
  let thinkChars = 0;
  let firstAnyMs = null;
  let firstVisibleMs = null;
  let finishReason = '';
  let inputTokens = 0;
  let cachedTokens = 0;
  let billedOut = 0;

  await readSseStream(res, (ev, raw) => {
    let chunk;
    try { chunk = JSON.parse(raw); } catch { return; }
    const type = chunk.type || ev;
    if (type === 'message_start' && chunk.message?.usage) {
      inputTokens = chunk.message.usage.input_tokens ?? 0;
      cachedTokens = chunk.message.usage.cache_read_input_tokens ?? 0;
    } else if (type === 'content_block_delta' && chunk.delta) {
      const now = performance.now() - tStart;
      if (chunk.delta.type === 'thinking_delta' && chunk.delta.thinking) {
        if (firstAnyMs === null) firstAnyMs = now;
        thinkChars += chunk.delta.thinking.length;
      } else if (chunk.delta.type === 'text_delta' && chunk.delta.text) {
        if (firstAnyMs === null) firstAnyMs = now;
        if (firstVisibleMs === null) firstVisibleMs = now;
        text += chunk.delta.text;
      }
    } else if (type === 'message_delta') {
      if (chunk.delta?.stop_reason) finishReason = chunk.delta.stop_reason;
      if (chunk.usage?.output_tokens !== undefined) billedOut = chunk.usage.output_tokens;
    }
  });

  const wallMs = performance.now() - tStart;
  const thinkingEstimated = thinkChars > 0;
  const thinkingTokens = thinkingEstimated && billedOut > 0
    ? Math.round(billedOut * (thinkChars / (thinkChars + text.length)))
    : 0;
  const visibleOut = Math.max(0, billedOut - thinkingTokens);
  return finalizeMetrics({
    text,
    input_tokens: inputTokens,
    cached_tokens: Math.max(0, cachedTokens),
    visible_output_tokens: visibleOut,
    thinking_tokens: thinkingTokens,
    thinking_estimated: thinkingEstimated,
    billed_output_tokens: billedOut,
    ttft_ms: firstAnyMs ?? wallMs,
    ttft_visible_ms: firstVisibleMs ?? wallMs,
    wall_ms: wallMs,
    predicted_tps: null,
    finish_reason: finishReason,
    effective_effort: effectiveEffort,
  });
}

function finalizeMetrics(m) {
  const totalSec = Math.max(m.wall_ms / 1000, 0.001);
  const visWindowSec = (m.wall_ms - m.ttft_visible_ms) / 1000;
  const anyWindowSec = (m.wall_ms - m.ttft_ms) / 1000;
  const hiddenThinking = m.thinking_tokens > 0 && Math.abs(m.ttft_ms - m.ttft_visible_ms) < 5;
  const visibleTps = m.visible_output_tokens > 0
    ? (visWindowSec > 0.05 ? m.visible_output_tokens / visWindowSec : m.visible_output_tokens / totalSec)
    : 0;
  const overallTps = m.billed_output_tokens > 0 ? m.billed_output_tokens / totalSec : 0;
  const effTps = hiddenThinking
    ? visibleTps
    : (m.billed_output_tokens > 0
      ? (anyWindowSec > 0.05 ? m.billed_output_tokens / anyWindowSec : overallTps)
      : 0);
  return {
    ...m,
    ttft_ms: round1(m.ttft_ms),
    ttft_visible_ms: round1(m.ttft_visible_ms),
    wall_ms: Math.round(m.wall_ms),
    eff_tok_per_sec: round1(effTps),
    visible_stream_tok_per_sec: round1(visibleTps),
    overall_tok_per_sec: round1(overallTps),
  };
}

function round1(n) {
  return Math.round(n * 10) / 10;
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}
