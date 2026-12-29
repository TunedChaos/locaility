// scripts/lib/bench-verify.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Deterministic task verifiers matching scripts/bench-ab.sh (zero LLM-as-judge).

import { execFileSync } from 'node:child_process';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const FENCE = '```';
const EN_DASH = '\u2013';
const EM_DASH = '\u2014';
const MAX_LINES = 30;
const MAX_LINE_LENGTH = 88;

// Extract the first fenced code block if present, else return trimmed raw text.
export function extractCode(rawText) {
  const text = String(rawText ?? '').replace(/\r/g, '');
  const open = text.indexOf(FENCE);
  if (open === -1) return text.trim();

  const openEnd = text.indexOf('\n', open);
  if (openEnd === -1) return text.trim();

  const close = text.indexOf('\n' + FENCE, openEnd + 1);
  const body = close === -1 ? text.slice(openEnd + 1) : text.slice(openEnd + 1, close);
  return body.trim();
}

// Run deterministic verification for a benchmark task.
export function verifyTask(task, replyText, workdir) {
  const verifier = task ? (task.verifier ?? task.kind) : undefined;
  try {
    switch (verifier) {
      case 'rust_test':
        return verifyRust(task, replyText, workdir);
      case 'json_review':
        return verifyJson(task, replyText);
      case 'markdown_changelog':
        return verifyText(task, replyText, { maxLineLength: 0 });
      case 'cli_help':
        return verifyText(task, replyText, { maxLineLength: MAX_LINE_LENGTH });
      default:
        return { ok: false, error: 'unknown verifier: ' + String(verifier) };
    }
  } catch (err) {
    return { ok: false, error: conciseError(err) || 'verifier crashed' };
  }
}

function verifyRust(task, replyText, workdir) {
  if (!workdir) return { ok: false, error: 'no workdir supplied for rust_test' };

  const extracted = extractCode(replyText);
  if (!extracted) return { ok: false, error: 'empty Rust output' };

  const dir = String(workdir);
  mkdirSync(dir, { recursive: true });

  const source = extracted + '\n\n' + String(task.harness ?? '') + '\n';
  const codeFile = join(dir, 'solution.rs');
  const binFile = join(dir, 'solution_test');
  writeFileSync(codeFile, source, 'utf8');

  try {
    execFileSync('rustc', ['--edition=2021', '--test', codeFile, '-o', binFile], {
      timeout: 30000,
      stdio: 'pipe',
    });
  } catch (err) {
    return { ok: false, error: 'rustc compile failed:\n' + (conciseError(err) || 'no output') };
  }

  try {
    execFileSync(binFile, ['--nocapture'], { timeout: 10000, stdio: 'pipe' });
  } catch (err) {
    return { ok: false, error: 'unit tests failed:\n' + (conciseError(err) || 'no output') };
  }

  return { ok: true, error: '' };
}

function verifyJson(task, replyText) {
  const raw = extractCode(replyText);
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch (err) {
    return { ok: false, error: 'invalid JSON: ' + (conciseError(err) || 'parse error') };
  }

  if (!parsed || typeof parsed !== 'object' || !Array.isArray(parsed.findings)) {
    return { ok: false, error: 'output is not valid JSON with a findings array' };
  }

  const required = Array.isArray(task.required_categories) ? task.required_categories : [];
  const missing = [];
  for (const cat of required) {
    const found = parsed.findings.some(
      (f) =>
        f &&
        typeof f === 'object' &&
        f.category === cat &&
        typeof f.fix === 'string' &&
        f.fix.trim().length > 3
    );
    if (!found) missing.push(String(cat));
  }

  if (missing.length > 0) {
    return { ok: false, error: 'missing required findings categories: ' + missing.join(' ') };
  }
  return { ok: true, error: '' };
}

function verifyText(task, replyText, options) {
  const maxLineLength = options && options.maxLineLength ? options.maxLineLength : 0;
  const text = String(replyText ?? '').replace(/\r/g, '');

  for (const bad of [EN_DASH, EM_DASH]) {
    const at = text.indexOf(bad);
    if (at !== -1) {
      const label = 'U+' + bad.codePointAt(0).toString(16).toUpperCase().padStart(4, '0');
      const line = text.slice(0, at).split('\n').length;
      return { ok: false, error: 'forbidden dash ' + label + ' on line ' + line };
    }
  }

  const required = Array.isArray(task.required_tokens) ? task.required_tokens : [];
  const missing = [];
  for (const token of required) {
    if (!text.includes(String(token))) missing.push('[' + String(token) + ']');
  }
  if (missing.length > 0) {
    return { ok: false, error: 'missing required tokens: ' + missing.join(' ') };
  }

  if (maxLineLength > 0) {
    const lines = text.split('\n');
    let longest = 0;
    for (const line of lines) {
      if (line.length > longest) longest = line.length;
    }
    if (longest > maxLineLength) {
      return {
        ok: false,
        error: 'line length ' + longest + ' exceeds ' + maxLineLength + '-char limit',
      };
    }
  }

  return { ok: true, error: '' };
}

export function scrubVerifierOutput(text) {
  return String(text ?? '')
    .replace(/\/(home|Users)\/[A-Za-z0-9._-]+/g, '<home>')
    .replace(/\/tmp\/locaility-bench-cloud-[A-Za-z0-9_-]+/g, '<bench-tmp>');
}

function conciseError(err) {
  if (!err) return '';
  const merged = scrubVerifierOutput([toText(err.stderr), toText(err.stdout)].filter(Boolean).join('\n'));
  const lines = merged
    .split('\n')
    .map((l) => l.trimEnd())
    .filter(Boolean);
  if (lines.length > 0) return lines.slice(0, MAX_LINES).join('\n');
  const message = scrubVerifierOutput(toText(err.message).trim());
  return message ? message.split('\n').slice(0, MAX_LINES).join('\n') : '';
}

function toText(value) {
  if (value === undefined || value === null) return '';
  if (Buffer.isBuffer(value)) return value.toString('utf8');
  return String(value);
}
