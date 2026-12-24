// scripts/capture-readme-screenshots.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Captures sanitized, high-DPI dark-mode dashboard screenshots for README.md
// using synthetic RFC 5737 fixtures against an isolated temporary gateway.

import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const HOME = os.homedir();

function parseArgs(argv) {
  const out = {
    bin: '',
    outDir: path.join(ROOT, 'docs', 'images'),
  };
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === '--bin') out.bin = argv[++i] || '';
    else if (a === '--out-dir') out.outDir = argv[++i] || out.outDir;
    else if (a.startsWith('--bin=')) out.bin = a.slice(6);
    else if (a.startsWith('--out-dir=')) out.outDir = a.slice(10);
  }
  return out;
}

function resolveGatewayBin(explicit) {
  if (explicit && fs.existsSync(explicit)) return explicit;
  for (const rel of [
    'gateway/target/release/locaility-gateway',
    'gateway/target/debug/locaility-gateway',
  ]) {
    const full = path.join(ROOT, rel);
    if (fs.existsSync(full)) return full;
  }
  throw new Error('locaility-gateway binary not found; build gateway first or pass --bin');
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

function buildFixtures() {
  const now = Math.floor(Date.now() / 1000);
  const host = {
    name: 'local',
    role: 'host',
    state: 'healthy',
    version: '0.9.7',
    url: 'http://127.0.0.1:18765',
    slots: ['gpu0', 'cpu0'],
    memory_gib: 24,
    max_concurrency: 2,
    in_flight: 1,
    models: ['coder-35b-moe'],
    admin_auth: true,
    discovery_mode: 'file',
    hardware: {
      verified: true,
      profile: 'llamacpp-single',
      os: 'linux',
      arch: 'x86_64',
      cpu_count: 16,
      ram_total_gib: 64.0,
      disk_free_gib: 412.5,
      gpu_count: 1,
      gpu_budget_gib: 20.4,
      cpu_budget_gib: 54.4,
      drift: [],
    },
  };
  const gpuWorker = {
    name: 'worker-gpu',
    url: 'https://198.51.100.10:18770',
    version: '0.9.7',
    state: 'healthy',
    consecutive_failures: 0,
    last_error: null,
    slots: ['w1'],
    source: 'discovered',
    tags: ['gpu', 'lan'],
    weight: 1.5,
    priority: 10,
    enabled: true,
    memory_gib: 8,
    max_concurrency: 2,
    in_flight: 1,
    models: ['triage-7b'],
    transport: 'https',
    signed: true,
    identity_pinned: true,
    ca_verified: true,
    hardware: {
      verified: true,
      profile: 'llamacpp-single',
      os: 'linux',
      arch: 'x86_64',
      cpu_count: 12,
      ram_total_gib: 32.0,
      disk_free_gib: 185.0,
      gpu_count: 1,
      gpu_budget_gib: 6.0,
      cpu_budget_gib: 27.2,
      drift: [],
    },
  };
  const backupWorker = {
    name: 'worker-backup',
    url: 'http://198.51.100.11:18770',
    version: '0.9.6',
    state: 'down',
    consecutive_failures: 3,
    last_error: 'connection refused',
    slots: ['w2'],
    source: 'static',
    tags: ['backup'],
    weight: 1,
    priority: 0,
    enabled: false,
    memory_gib: 16,
    max_concurrency: 1,
    in_flight: 0,
    models: [],
    transport: 'http',
    signed: false,
    identity_pinned: false,
    ca_verified: false,
  };

  return [
    [
      '**/health',
      {
        status: 'ok',
        version: '0.9.7',
        api_version: 1,
        slots: 4,
        queued: 1,
        running: 2,
        idle_timeout_s: 900,
        nodes: 2,
      },
    ],
    ['**/admin/nodes', { host, nodes: [gpuWorker, backupWorker] }],
    [
      '**/admin/slots',
      {
        slots: [
          {
            name: 'gpu0',
            node: 'local',
            device: 'gpu',
            model: 'coder-35b-moe',
            state: 'ready',
            in_flight: 1,
            idle_for_s: 0,
            ewma_tok_s: 94.8,
            est_wait_ms: 210,
            samples: 24,
          },
          {
            name: 'cpu0',
            node: 'local',
            device: 'cpu',
            model: 'embed-small',
            state: 'ready',
            in_flight: 0,
            idle_for_s: 38,
            ewma_tok_s: 41.2,
            est_wait_ms: 0,
            samples: 11,
          },
          {
            name: 'w1',
            node: 'worker-gpu',
            device: 'gpu',
            model: 'triage-7b',
            state: 'ready',
            in_flight: 1,
            idle_for_s: 0,
            ewma_tok_s: 138.4,
            est_wait_ms: 145,
            samples: 18,
          },
          {
            name: 'w2',
            node: 'worker-backup',
            device: 'gpu',
            model: null,
            state: 'empty',
            in_flight: 0,
            idle_for_s: 240,
          },
        ],
      },
    ],
    [
      '**/admin/queue',
      {
        models: {
          'coder-35b-moe': {
            waiting: 1,
            in_flight: 1,
            oldest_wait_ms: 340,
            nodes: ['local'],
            eligible_nodes: ['local'],
          },
          'triage-7b': {
            waiting: 0,
            in_flight: 1,
            oldest_wait_ms: 0,
            nodes: ['worker-gpu'],
            eligible_nodes: ['local', 'worker-gpu'],
          },
          'embed-small': {
            waiting: 0,
            in_flight: 0,
            oldest_wait_ms: 0,
            nodes: ['local'],
            eligible_nodes: ['local', 'worker-backup'],
          },
        },
        holds: [
          {
            task: 'task-refactor-14',
            slot: 'gpu0',
            node: 'local',
            model: 'coder-35b-moe',
            rounds: 2,
            steps_done: 2,
            steps_declared: 3,
            age_s: 24,
          },
          {
            task: 'task-triage-08',
            slot: 'w1',
            node: 'worker-gpu',
            model: 'triage-7b',
            rounds: 1,
            steps_done: 1,
            steps_declared: 1,
            age_s: 7,
          },
        ],
        task_queue: [],
        reserve_waiting: [],
        load_balancing: {
          mode: 'adaptive',
          affinity_hits: 34,
          affinity_misses: 5,
          affinity_spills: 2,
          pool_overflows: 3,
          scale_out_skips: 4,
        },
        pools: {
          'pool:code': {
            strategy: 'quality_first',
            overflow_wait_ms: 4000,
            advertise_in_models: true,
            members: [
              { model: 'coder-35b-moe', healthy: true, ready: true, est_wait_ms: 210 },
              { model: 'triage-7b', healthy: true, ready: true, est_wait_ms: 145 },
            ],
          },
        },
      },
    ],
    [
      '**/admin/history**',
      {
        range: '24h',
        enough: true,
        t: [now - 14400, now - 10800, now - 7200, now - 3600, now],
        cloud_share: {
          local_requests: [28, 42, 39, 51, 46],
          cloud_requests: [1, 1, 0, 2, 1],
        },
        models: [
          { model: 'coder-35b-moe', requests: 118, tok_s: 94.8, ttft_ms: 165 },
          { model: 'triage-7b', requests: 64, tok_s: 138.4, ttft_ms: 92 },
          { model: 'embed-small', requests: 24, tok_s: 41.2, ttft_ms: 48 },
        ],
        resources: {
          ram_used_gib: [22.1, 24.4, 23.8, 25.2, 24.7],
          vram_used_gib: [17.4, 18.2, 18.2, 18.5, 18.3],
          ram_reserve_gib: 9.6,
          ram_total_gib: 64.0,
        },
        queue: { depth: [0, 1, 0, 2, 1] },
        savings: {
          cloud_tokens_avoided: 19400000,
          est_cloud_saved_usd: 112.4,
          est_cloud_spend_usd: 0.4635,
          retry_pct: 4.8,
          retry_tokens: 205500,
          escalation_requests: 2,
          is_estimate: true,
          new_prompt_tokens: 4820000,
          cached_prompt_tokens: 14580000,
          cloud_tokens_in: 62000,
          cloud_tokens_out: 18500,
        },
        effort: {
          tasks: 48,
          avg_rounds: 1.18,
          clean_first_pass_pct: 91.7,
          avg_tokens: 3150,
          avg_wall_ms: 4210,
        },
      },
    ],
    [
      '**/admin/live**',
      {
        enabled: true,
        max_lines: 500,
        slots: [
          {
            slot: 'gpu0',
            model: 'coder-35b-moe',
            node: 'local',
            task: 'task-refactor-14',
            step: 2,
            steps_declared: 3,
            round: 2,
            phase: 'generating',
            elapsed_ms: 1420,
            tokens: 134,
            tok_per_s: 94.8,
            prompt_preview: 'Add fail-closed URL validation and unit tests for per-model external passthrough.',
            prompt: 'Add fail-closed URL validation and unit tests for per-model external passthrough.',
            output:
              'Validating transport scheme before slot dispatch:\n- allow https:// and loopback http:// by default\n- reject off-host plaintext unless allow_plaintext=true\n- treat unload as a no-op for externally managed servers.',
            active: true,
            done: false,
          },
          {
            slot: 'w1',
            model: 'triage-7b',
            node: 'worker-gpu',
            task: 'task-triage-08',
            step: 1,
            steps_declared: 1,
            round: 1,
            phase: 'generating',
            elapsed_ms: 680,
            tokens: 94,
            tok_per_s: 138.4,
            prompt_preview: 'Classify the 4 failing unit tests in build log and extract root cause.',
            prompt: 'Classify the 4 failing unit tests in build log and extract root cause.',
            output:
              'Root cause: static-runtime fixtures set url + memory_gib to test slot ceilings.\nFix: scope external URL memory-cap bypass to non-static native runtimes.',
            active: true,
            done: false,
          },
        ],
        upcoming: [
          {
            request_id: 'req-demo-0042',
            position: 1,
            model: 'coder-35b-moe',
            endpoint: '/v1/chat/completions',
            agent: 'codex-cli',
            task: 'task-docs-15',
            step: 1,
            steps_declared: 2,
            prompt_preview: 'Draft concise release notes for v0.9.7 summarizing the TunedChaos org migration and hybrid backends.',
            prompt: 'Draft concise release notes for v0.9.7 summarizing the TunedChaos org migration and hybrid backends.',
            status: 'queued',
            wait_ms: 340,
          },
        ],
        interrupted: [],
      },
    ],
    [
      '**/admin/usage**',
      {
        local_requests: 206,
        skipped: 5,
        local_ratio: 0.976,
        avg_tok_s: 109.4,
        warm_hit_pct: 94,
        retry_pct: 4.8,
        retry_requests: 10,
        est_cloud_saved_usd: 112.4,
        est_cloud_spend_usd: 0.4635,
        est_net_saved_usd: 111.9365,
        retry_prompt_tokens: 184000,
        retry_completion_tokens: 21500,
        est_retry_churn_usd: 0.8745,
        is_estimate: true,
        new_prompt_tokens: 4820000,
        cached_prompt_tokens: 14580000,
        cloud_tokens_in: 62000,
        cloud_tokens_out: 18500,
        cloud_requests: 5,
        escalation_requests: 2,
        escalation_tokens_in: 19200,
        escalation_tokens_out: 4800,
      },
    ],
    ['**/admin/resources**', { preset: 'shared', app_assessment: {} }],
  ];
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const bin = resolveGatewayBin(args.bin);
  const pwMod = resolvePlaywrightModule();
  const pw = require(pwMod);
  const { chromium } = pw;
  const executablePath = resolveChromium(pw);
  fs.mkdirSync(args.outDir, { recursive: true });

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
    for (const [pattern, body] of buildFixtures()) {
      await page.route(pattern, (route) =>
        route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify(body),
        }),
      );
    }

    await page.goto(`http://127.0.0.1:${port}/dashboard`, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#nodes .node-item.node-worker', { timeout: 20000 });
    await page.waitForSelector('#ch-models table', { timeout: 20000 });
    await page.waitForSelector('#live-grid .live-col', { timeout: 20000 });
    await page.waitForTimeout(400);

    // Screenshot 1: Top overview (header + Health + Savings + Usage ROI + Live).
    const overviewClip = await page.evaluate(() => {
      const live = document.querySelector('[data-section-id="live"]');
      const rect = live.getBoundingClientRect();
      return {
        x: 0,
        y: 0,
        width: window.innerWidth,
        height: Math.ceil(rect.bottom + window.scrollY + 18),
      };
    });
    const overviewPath = path.join(args.outDir, 'dashboard-overview.png');
    await page.screenshot({ path: overviewPath, fullPage: true, clip: overviewClip });

    // Screenshot 2: Multi-node control plane (Slots + Queue + Nodes).
    const multinodeClip = await page.evaluate(() => {
      const slots = document.querySelector('[data-section-id="slots"]');
      const queue = document.querySelector('[data-section-id="queue"]');
      const nodes = document.querySelector('[data-section-id="nodes"]');
      const rects = [slots, queue, nodes].map((el) => el.getBoundingClientRect());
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
