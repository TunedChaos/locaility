// dashboard/scripts/capture-readme-screenshots.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Captures sanitized, high-DPI dark-mode dashboard screenshots for README.md.
// Uses real measured `locaility bench speed` results when supplied via
// --bench-results PATH (or found in --state-dir / default local DB); otherwise
// falls back to synthetic RFC 5737 fixtures with a visible "Sample data" label
// drawn inside the captured images.

import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { execFileSync, spawn } from 'node:child_process';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { buildFixtures, sampleSpeedBenchResults } from './lib/readme-screenshot-fixtures.mjs';

const require = createRequire(import.meta.url);
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const HOME = os.homedir();

function parseArgs(argv) {
  const out = {
    bin: '',
    outDir: path.join(ROOT, 'docs', 'images'),
    benchResults: '',
    stateDir: '',
    sample: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === '--bin') out.bin = argv[++i] || '';
    else if (a === '--out-dir') out.outDir = argv[++i] || out.outDir;
    else if (a === '--bench-results') out.benchResults = argv[++i] || '';
    else if (a === '--state-dir') out.stateDir = argv[++i] || '';
    else if (a === '--sample') out.sample = true;
    else if (a.startsWith('--bin=')) out.bin = a.slice(6);
    else if (a.startsWith('--out-dir=')) out.outDir = a.slice(10);
    else if (a.startsWith('--bench-results=')) out.benchResults = a.slice(16);
    else if (a.startsWith('--state-dir=')) out.stateDir = a.slice(12);
  }
  return out;
}

function resolveGatewayBin(explicit) {
  if (explicit && fs.existsSync(explicit)) return explicit;
  for (const rel of [
    'target/release/locaility-gateway',
    'target/debug/locaility-gateway',
    'gateway/target/release/locaility-gateway',
    'gateway/target/debug/locaility-gateway',
  ]) {
    const full = path.join(ROOT, rel);
    if (fs.existsSync(full)) return full;
  }
  throw new Error('locaility-gateway binary not found; run cargo build --release --locked or pass --bin');
}

function resolvePlaywrightModule() {
  if (process.env.PLAYWRIGHT_MODULE) {
    return require.resolve(process.env.PLAYWRIGHT_MODULE);
  }
  for (const name of ['playwright', 'playwright-core']) {
    try {
      return require.resolve(name);
    } catch {
      continue;
    }
  }
  const root = path.join(HOME, '.npm', '_npx');
  if (fs.existsSync(root)) {
    for (const entry of fs.readdirSync(root)) {
      const nm = path.join(root, entry, 'node_modules');
      if (!fs.existsSync(nm)) continue;
      for (const name of ['playwright', 'playwright-core']) {
        if (!fs.existsSync(path.join(nm, name))) continue;
        try {
          return require.resolve(name, { paths: [nm] });
        } catch {
          continue;
        }
      }
    }
  }
  throw new Error('Playwright module not found; set PLAYWRIGHT_MODULE or install playwright');
}

function scanExecutables(dir, depth) {
  const found = [];
  if (depth <= 0) return found;
  let entries = [];
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return found;
  }
  for (const entry of entries) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) found.push(...scanExecutables(full, depth - 1));
    else if (entry.name === 'chrome' || entry.name === 'headless_shell') found.push(full);
  }
  return found;
}

function resolveChromium(pw) {
  if (process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE) {
    if (!fs.existsSync(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE)) {
      throw new Error('PLAYWRIGHT_CHROMIUM_EXECUTABLE missing');
    }
    return process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
  }
  try {
    const built = pw.chromium.executablePath();
    if (built && fs.existsSync(built)) return built;
  } catch {
    // ignore missing default playwright browser binary
  }
  const root = path.join(HOME, '.cache', 'ms-playwright');
  if (fs.existsSync(root)) {
    const cands = [];
    for (const entry of fs.readdirSync(root)) {
      if (!/^(chromium|chromium-browser|chromium_headless_shell)-/.test(entry)) continue;
      cands.push(...scanExecutables(path.join(root, entry), 3));
    }
    const newest = cands
      .filter((c) => fs.existsSync(c))
      .sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs)[0];
    if (newest) return newest;
  }
  for (const sys of ['/usr/bin/google-chrome-stable', '/usr/bin/google-chrome', '/usr/bin/chromium', '/usr/bin/chromium-browser']) {
    if (fs.existsSync(sys)) return sys;
  }
  return null;
}

function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.on('error', reject);
    s.listen(0, '127.0.0.1', () => {
      const { port } = s.address();
      s.close(() => resolve(port));
    });
  });
}

async function waitForHealth(port) {
  for (let i = 0; i < 100; i += 1) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/health`);
      if (r.ok) return;
    } catch {
      // retry until ready
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`temporary gateway on 127.0.0.1:${port} did not become healthy`);
}

function loadMeasuredSpeedResults(args, bin) {
  if (args.sample) return null;
  if (args.benchResults) {
    const raw = JSON.parse(fs.readFileSync(args.benchResults, 'utf8'));
    const list = Array.isArray(raw.results) ? raw.results : Array.isArray(raw) ? raw : [];
    return list.length > 0 ? list : null;
  }
  const stateDir = args.stateDir || process.env.LOCAILITY_STATE || '';
  if (!stateDir || !fs.existsSync(path.join(stateDir, 'locaility.db'))) {
    return null;
  }
  try {
    const stdout = execFileSync(bin, ['kit', 'bench', 'speed', 'show', '--json'], {
      env: { ...process.env, LOCAILITY_STATE: stateDir },
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    });
    const parsed = JSON.parse(stdout);
    const list = Array.isArray(parsed.results) ? parsed.results : [];
    return list.length > 0 ? list : null;
  } catch {
    return null;
  }
}

function applyMeasuredOverlay(fixtures, measured) {
  if (!measured || measured.length === 0) {
    return [
      ...fixtures,
      ['**/admin/bench/speed', { source: 'sample', results: sampleSpeedBenchResults() }],
    ];
  }
  const byModel = new Map();
  for (const r of measured) {
    if (!r || !r.model) continue;
    const prev = byModel.get(r.model);
    if (!prev || r.mode === 'served') byModel.set(r.model, r);
  }
  const updated = fixtures.map(([pattern, body]) => {
    if (pattern === '**/admin/slots' && Array.isArray(body.slots)) {
      const slots = body.slots.map((s) => {
        const m = byModel.get(s.model);
        if (!m || typeof m.tg_tok_s !== 'number') return s;
        return { ...s, ewma_tok_s: m.tg_tok_s };
      });
      return [pattern, { ...body, slots }];
    }
    if (pattern === '**/admin/history**' && Array.isArray(body.models)) {
      const models = body.models.map((item) => {
        const m = byModel.get(item.model);
        if (!m) return item;
        return {
          ...item,
          tok_s: typeof m.tg_tok_s === 'number' ? m.tg_tok_s : item.tok_s,
          ttft_ms: typeof m.ttft_ms === 'number' ? m.ttft_ms : item.ttft_ms,
        };
      });
      return [pattern, { ...body, models }];
    }
    return [pattern, body];
  });
  return [...updated, ['**/admin/bench/speed', { source: 'measured', results: measured }]];
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const bin = resolveGatewayBin(args.bin);
  const pwMod = resolvePlaywrightModule();
  const pw = require(pwMod);
  const { chromium } = pw;
  const executablePath = resolveChromium(pw);
  fs.mkdirSync(args.outDir, { recursive: true });

  const measured = loadMeasuredSpeedResults(args, bin);
  const modeLabel = measured ? `measured (${measured.length} row(s))` : 'sample (labeled fallback)';
  const routes = applyMeasuredOverlay(buildFixtures(), measured);

  const port = await freePort();
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'locaility-shots-'));
  const stateDir = path.join(work, 'state');
  fs.mkdirSync(stateDir, { recursive: true });
  const cfgPath = path.join(work, 'config.json');
  fs.writeFileSync(
    cfgPath,
    JSON.stringify(
      {
        schema_version: 1,
        runtime: 'static',
        gateway: { host: '127.0.0.1', port, idle_timeout_s: 900 },
        slots: [
          { name: 'gpu0', role: 'general', memory_gib: 24, max_concurrency: 2, tensor_parallel_size: 1 },
        ],
        models: {},
      },
      null,
      2,
    ),
  );

  const env = { ...process.env, LOCAILITY_STATE: stateDir };
  delete env.LOCAILITY_ADMIN_TOKEN;
  const child = spawn(bin, ['--config', cfgPath, '--state-dir', stateDir], {
    env,
    stdio: 'ignore',
  });

  let browser;
  try {
    await waitForHealth(port);
    const launchOpts = { headless: true };
    if (executablePath) launchOpts.executablePath = executablePath;
    browser = await chromium.launch(launchOpts);
    const context = await browser.newContext({
      viewport: { width: 1440, height: 1000 },
      deviceScaleFactor: 2,
      colorScheme: 'dark',
    });
    const page = await context.newPage();
    await page.addInitScript(() => {
      window.WebSocket = undefined;
    });
    for (const [pattern, body] of routes) {
      await page.route(pattern, (route) =>
        route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify(body),
        }),
      );
    }

    await page.goto(`http://127.0.0.1:${port}/dashboard`, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#health .v', { timeout: 20000 });
    await page.waitForSelector('#usage .v', { timeout: 20000 });
    await page.waitForSelector('[data-section-id="overview-fleet"] .node-live-jump', { timeout: 20000 });
    await page.waitForSelector('#ch-models table', { timeout: 20000 });
    if (!measured) {
      await page.waitForSelector('#sample-data-banner:not([hidden])', { timeout: 10000 });
    }
    await page.waitForTimeout(400);

    // Screenshot 1: Top overview (header + optional sample banner + Health + Usage ROI + Active Live + Fleet Snapshot).
    const overviewClip = await page.evaluate(() => {
      const live = document.querySelector('[data-section-id="overview-live"]');
      const fleet = document.querySelector('[data-section-id="overview-fleet"]');
      const bottom = Math.max(
        live ? live.getBoundingClientRect().bottom : 0,
        fleet ? fleet.getBoundingClientRect().bottom : 0,
      );
      return {
        x: 0,
        y: 0,
        width: window.innerWidth,
        height: Math.ceil(bottom + window.scrollY + 18),
      };
    });
    const overviewPath = path.join(args.outDir, 'dashboard-overview.png');
    await page.screenshot({ path: overviewPath, fullPage: true, clip: overviewClip });

    // Screenshot 2: Multi-node control plane (/dashboard/nodes: Fleet Topology + Configured Slots).
    await page.goto(`http://127.0.0.1:${port}/dashboard/nodes`, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#nodes .node-item.node-worker', { timeout: 20000 });
    await page.waitForSelector('#slots table', { timeout: 20000 });
    await page.waitForTimeout(300);
    const multinodeClip = await page.evaluate(() => {
      const nodes = document.querySelector('[data-section-id="nodes"]');
      const slots = document.querySelector('[data-section-id="slots"]');
      const rects = [nodes, slots].filter(Boolean).map((el) => el.getBoundingClientRect());
      const top = Math.max(0, Math.floor(Math.min(...rects.map((r) => r.top)) + window.scrollY - 14));
      const bottom = Math.ceil(Math.max(...rects.map((r) => r.bottom)) + window.scrollY + 18);
      return {
        x: 0,
        y: top,
        width: window.innerWidth,
        height: bottom - top,
      };
    });
    const multinodePath = path.join(args.outDir, 'dashboard-multinode.png');
    await page.screenshot({ path: multinodePath, fullPage: true, clip: multinodeClip });

    console.log(`mode: ${modeLabel}`);
    console.log(`captured ${overviewPath} (${overviewClip.width}x${overviewClip.height}@2x)`);
    console.log(`captured ${multinodePath} (${multinodeClip.width}x${multinodeClip.height}@2x)`);
    await context.close();
  } finally {
    if (browser) await browser.close();
    child.kill('SIGTERM');
    fs.rmSync(work, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error('capture-readme-screenshots: ' + (err && err.stack ? err.stack : String(err)));
  process.exit(1);
});
