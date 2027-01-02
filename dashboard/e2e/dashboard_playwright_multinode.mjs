// dashboard/e2e/dashboard_playwright_multinode.mjs
// Issue #51: multi-node dashboard card layout, node attribution, host-scoped
// telemetry badges, and zero-overflow checks across desktop, tablet, and narrow
// viewports across Overview, Energy, Nodes & Slots, and Live & Queue routes.

function isWsNoise(msg) {
  return /dashboard\/ws|websocket|web socket|err_connection|net::err_/i.test(String(msg || ''));
}

export async function assertSingleMachineHostScopesHidden(page, assert, baseUrl) {
  const base = baseUrl.replace(/\/+$/, '');
  for (const id of ['monitor-scope', 'load-scope']) {
    assert((await page.locator('#' + id).count()) === 1, 'single-machine missing #' + id);
    const hidden = await page.locator('#' + id).evaluate((el) => el.hidden === true);
    assert(hidden, 'single-machine #' + id + ' must stay hidden');
  }
  await page.goto(base + '/energy', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#energy-ranges', { timeout: 15000 });
  assert((await page.locator('#energy-scope').count()) === 1, 'single-machine missing #energy-scope');
  assert(
    await page.locator('#energy-scope').evaluate((el) => el.hidden === true),
    'single-machine #energy-scope must stay hidden',
  );
  await page.goto(base + '/nodes', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#slots', { timeout: 15000 });
  assert((await page.locator('#card-sharded-models').count()) === 0, 'single-machine must hide #card-sharded-models');
  assert((await page.locator('[data-jump-section="sharded-models"]').count()) === 0, 'single-machine must hide sharded-models section jump');
  await page.goto(base, { waitUntil: 'domcontentloaded' });
}

function buildFixtures() {
  const now = Math.floor(Date.now() / 1000);
  const host = {
    name: 'local',
    role: 'host',
    state: 'healthy',
    version: '0.9.5',
    url: 'http://127.0.0.1:18765',
    slots: ['slot1', 'slot2'],
    memory_gib: 24,
    max_concurrency: 2,
    in_flight: 1,
    models: ['alpha'],
    admin_auth: false,
    discovery_mode: 'mdns',
    active_shards: [
      { slot: 'cluster-sharded', model: 'omega-70b', runtime: 'sglang', experimental: true, share_pct: 60.0, layer_start: 0, layer_end: 47 },
    ],
  };
  const gpu = {
    name: 'worker-gpu',
    url: 'https://198.51.100.10:18770',
    version: '0.9.5',
    state: 'healthy',
    consecutive_failures: 0,
    last_error: null,
    slots: ['w1'],
    source: 'discovered',
    tags: ['gpu', 'fast'],
    weight: 2,
    priority: 10,
    enabled: true,
    memory_gib: 32,
    max_concurrency: 2,
    in_flight: 1,
    models: ['beta'],
    transport: 'https',
    signed: true,
    identity_pinned: true,
    ca_verified: true,
    energy: { wall_w: 162.4, ups_state: 'OL', battery_pct: 100 },
    active_shards: [
      { slot: 'cluster-sharded', model: 'omega-70b', runtime: 'sglang', experimental: true, share_pct: 40.0, layer_start: 48, layer_end: 79 },
    ],
  };
  const down = {
    name: 'worker-backup',
    url: 'http://198.51.100.11:18770',
    version: '0.9.4',
    state: 'down',
    consecutive_failures: 3,
    last_error: 'connection refused',
    slots: ['w2'],
    source: 'static',
    tags: [],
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
    ['**/health', {
      status: 'ok',
      version: '0.9.5',
      slots: 5,
      queued: 1,
      running: 2,
      idle_timeout_s: 900,
      nodes: 2,
      sharded_models: [
        {
          model: 'omega-70b',
          slot: 'cluster-sharded',
          state: 'ready',
          runtime: 'sglang',
          experimental: true,
          total_layers: 80,
          shards: [
            { node: 'local', layer_start: 0, layer_end: 47, share_pct: 60.0, state: 'healthy' },
            { node: 'worker-gpu', layer_start: 48, layer_end: 79, share_pct: 40.0, state: 'healthy' },
          ],
        },
      ],
    }],
    ['**/admin/nodes', { host, nodes: [gpu, down] }],
    ['**/admin/slots', {
      slots: [
        { name: 'slot1', node: 'local', model: 'alpha', state: 'ready', in_flight: 1, idle_for_s: 0, ewma_tok_s: 142.5, est_wait_ms: 320, samples: 8 },
        { name: 'slot2', node: 'local', model: null, state: 'empty', in_flight: 0, idle_for_s: 42 },
        { name: 'w1', node: 'worker-gpu', model: 'beta', state: 'ready', in_flight: 1, idle_for_s: 0, ewma_tok_s: 95.0, est_wait_ms: 480, samples: 6 },
        { name: 'w2', node: 'worker-backup', model: null, state: 'empty', in_flight: 0, idle_for_s: 120 },
        {
          name: 'cluster-sharded',
          node: 'local',
          device: 'gpu',
          execution_mode: 'sharded',
          runtime: 'sglang',
          sharded: true,
          shard_nodes: ['local', 'worker-gpu'],
          model: 'omega-70b',
          state: 'ready',
          in_flight: 0,
          idle_for_s: 12,
          shard_plan: {
            runtime: 'sglang',
            experimental: true,
            total_layers: 80,
            link_badge: '1GbE',
            link_speed_mbps: 1000,
            link_warning: '1GbE link adds ~2.5 ms/token cross-node hop latency; 10GbE+ recommended',
            slices: [
              { node: 'local', device: 'gpu', allocated_gib: 24.0, share_pct: 60.0, layer_start: 0, layer_end: 47, cache_enabled: false, state: 'healthy' },
              { node: 'worker-gpu', device: 'gpu', allocated_gib: 16.0, share_pct: 40.0, layer_start: 48, layer_end: 79, cache_enabled: true, state: 'healthy' },
            ],
          },
        },
      ],
    }],
    ['**/admin/queue', {
      models: {
        alpha: { waiting: 1, in_flight: 1, oldest_wait_ms: 420, nodes: ['local'], eligible_nodes: ['local', 'worker-gpu'] },
        beta: { waiting: 0, in_flight: 1, oldest_wait_ms: 0, nodes: ['worker-gpu'], eligible_nodes: ['worker-gpu'] },
        gamma: { waiting: 0, in_flight: 0, oldest_wait_ms: 0, nodes: [], eligible_nodes: ['local', 'worker-backup'] },
      },
      holds: [
        { task: 'task-build-01', slot: 'slot1', node: 'local', model: 'alpha', rounds: 2, steps_done: 1, steps_declared: 3, age_s: 18 },
        { task: 'task-review-02', slot: 'w1', node: 'worker-gpu', model: 'beta', rounds: 1, steps_done: 1, steps_declared: null, age_s: 9 },
        { task: 'batch-42:docs-check', slot: 'slot2', node: 'local', model: 'alpha', rounds: 1, steps_done: 0, steps_declared: 1, age_s: 4 },
      ],
      task_queue: [],
      reserve_waiting: [],
      load_balancing: {
        mode: 'adaptive',
        affinity_hits: 9,
        affinity_misses: 2,
        affinity_spills: 1,
        pool_overflows: 2,
        scale_out_skips: 3,
      },
      pools: {
        'pool:code': {
          strategy: 'quality_first',
          overflow_wait_ms: 4000,
          advertise_in_models: true,
          members: [
            { model: 'alpha', healthy: true, ready: true, est_wait_ms: 320 },
            { model: 'beta', healthy: true, ready: true, est_wait_ms: 480 },
          ],
        },
      },
    }],
    ['**/admin/history**', {
      range: '24h',
      enough: true,
      t: [now - 3600, now - 1800, now],
      cloud_share: { local_requests: [4, 6, 8], cloud_requests: [1, 0, 1] },
      models: [
        { model: 'alpha', requests: 12, tok_s: 145.2, ttft_ms: 180 },
        { model: 'beta', requests: 8, tok_s: 92.4, ttft_ms: 240 },
        { model: 'gamma', requests: 3, tok_s: 60.0, ttft_ms: null },
      ],
      resources: { ram_used_gib: [14, 15, 16], vram_used_gib: [10, 11, 12], ram_reserve_gib: 4, ram_total_gib: 32 },
      queue: { depth: [0, 1, 1] },
      savings: {
        cloud_tokens_avoided: 120000,
        est_cloud_saved_usd: 1.08,
        is_estimate: true,
        new_prompt_tokens: 90000,
        cached_prompt_tokens: 30000,
        cloud_tokens_in: 5000,
        cloud_tokens_out: 2000,
      },
      effort: { tasks: 4, avg_rounds: 1.5, clean_first_pass_pct: 75, avg_tokens: 4200, avg_wall_ms: 3500 },
    }],
    ['**/admin/live**', {
      enabled: true,
      max_lines: 500,
      slots: [
        { slot: 'slot1', model: 'alpha', node: 'local', task: 'batch-42:core-impl', phase: 'generating', elapsed_ms: 900, tok_per_s: 140, prompt_preview: 'Local prompt', prompt: 'Local prompt', output: 'Local output', done: false },
        { slot: 'w1', model: 'beta', node: 'worker-gpu', task: 'batch-42:worker-sub', phase: 'generating', elapsed_ms: 1200, tok_per_s: 95, prompt_preview: 'Worker prompt', prompt: 'Worker prompt', output: 'Worker output', done: false },
      ],
    }],
    ['**/admin/usage**', {
      local_requests: 23,
      skipped: 2,
      local_ratio: 0.92,
      avg_tok_s: 120.5,
      warm_hit_pct: 80,
      est_cloud_saved_usd: 1.08,
      is_estimate: true,
      new_prompt_tokens: 90000,
      cached_prompt_tokens: 30000,
      cloud_tokens_in: 5000,
      cloud_tokens_out: 2000,
      cloud_requests: 2,
    }],
    ['**/admin/resources**', { preset: 'shared', app_assessment: {} }],
    ['**/admin/energy**', {
      latest: { gpu_w: 220, cpu_w: 55, total_w: 275, wall_w: 320, cpu_estimated: false },
      summary: { range: 'today', total_kwh: 0.72, wall_kwh: 0.84, wall_cost: 0.13 },
      config: { cost_per_kwh: 0.16, currency: 'USD', ups: { enabled: true, tare_w: 40 } },
      ups: { enabled: true, reading: { state: 'OL', battery_pct: 100, wall_w: 320, host_wall_w: 280 } },
      fleet: { reporting_nodes: 2, wall_w: 482, wall_kwh: 1.24, wall_cost: 0.20 },
      hint: { hint: 'normal line power' },
    }],
  ];
}

async function assertResponsiveOverflow(page, assertNoOverflow, prefix) {
  for (const size of [{ width: 1440, height: 900 }, { width: 900, height: 800 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(size);
    await page.waitForTimeout(150);
    await assertNoOverflow(page, prefix + '-' + size.width);
  }
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.waitForTimeout(100);
}

export async function multinodeCards(browser, _sink, url, helpers) {
  const { assert, newPage, assertNoOverflow } = helpers;
  const base = url.replace(/\/+$/, '');
  const sink2 = { pageerrors: [], consoleErrors: [], http5xx: [] };
  const { context, page } = await newPage(browser, sink2, { width: 1440, height: 900 });
  await page.addInitScript(() => {
    window.WebSocket = undefined;
  });
  for (const [pattern, body] of buildFixtures()) {
    await page.route(pattern, (route) =>
      route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(body) }),
    );
  }

  // 1. Overview (/dashboard): degraded health rollup, model performance node badges, host-scope badges.
  await page.goto(base, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#ch-models table', { timeout: 20000 });
  await page.waitForSelector('#lg-load span', { timeout: 20000 });

  const errVals = await page.locator('#health .v.err').allInnerTexts();
  assert(errVals.some((t) => t.trim() === '2/3'), 'health missing degraded 2/3 stat: ' + errVals.join(','));
  assert((await page.locator('#health').innerText()).includes('nodes online (1 host + 2 workers)'), 'health missing clarified nodes label');

  const modelHeaders = await page.$$eval('#ch-models thead th', (els) => els.map((e) => e.textContent.trim().toLowerCase()));
  assert(modelHeaders.includes('node'), 'models table missing node header: ' + modelHeaders.join(','));
  for (const model of ['alpha', 'beta']) {
    const row = page.locator('#ch-models tbody tr').filter({ hasText: model }).first();
    assert((await row.locator('.live-node:not(.live-node-muted)').count()) >= 1, 'models active badge missing for ' + model);
  }
  const gammaModel = page.locator('#ch-models tbody tr').filter({ hasText: 'gamma' }).first();
  assert((await gammaModel.locator('.live-node-muted').count()) >= 2, 'models muted eligible badges missing for gamma');

  for (const id of ['monitor-scope', 'load-scope']) {
    assert(await page.locator('#' + id).evaluate((el) => el.hidden === false), 'multi-node #' + id + ' should be visible');
  }
  const loadText = await page.locator('#lg-load').innerText();
  for (const bit of ['RAM used GiB (local)', 'VRAM used GiB (local)', 'RAM ceiling (total - reserve) (local)']) {
    assert(loadText.includes(bit), 'lg-load missing ' + bit + ': ' + loadText);
  }
  await assertResponsiveOverflow(page, assertNoOverflow, 'multinode-overview');

  // 2. Energy (/dashboard/energy): fleet #energy-scope and fleet wall stats visible when remote nodes report fleet energy.
  await page.goto(base + '/energy', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#energy-scope', { timeout: 15000 });
  assert(await page.locator('#energy-scope').evaluate((el) => el.hidden === false), 'multi-node #energy-scope should be visible');
  assert((await page.locator('#energy-scope').innerText()).includes('fleet (2)'), 'energy-scope missing fleet (2)');
  const energyStatsText = await page.locator('#energy-stats').innerText();
  assert(energyStatsText.includes('fleet wall now'), 'energy missing fleet wall now: ' + energyStatsText);

  // 3. Nodes & Slots (/dashboard/nodes): stacked cards, version skew warning, EWMA pills, Live feed jump.
  await page.goto(base + '/nodes', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#nodes .node-item.node-worker', { timeout: 20000 });
  await page.waitForSelector('#slots table', { timeout: 20000 });

  assert((await page.locator('#nodes .node-list').count()) === 1, 'missing #nodes .node-list');
  assert((await page.locator('#nodes .node-item.node-host').count()) === 1, 'expected 1 host card');
  assert((await page.locator('#nodes .node-item.node-worker').count()) === 2, 'expected 2 worker cards');
  assert((await page.locator('#nodes table').count()) === 0, 'unexpected table inside #nodes');

  const hostVer = page.locator('.node-item.node-host .node-ver').first();
  assert((await hostVer.innerText()).trim() === 'v0.9.5', 'host card missing v0.9.5 version pill');
  assert(!(await hostVer.evaluate((el) => el.classList.contains('warn'))), 'host version pill must not warn');

  const gpuCard = page.locator('.node-item.node-worker').filter({ hasText: 'worker-gpu' }).first();
  const gpuVer = gpuCard.locator('.node-ver').first();
  assert((await gpuVer.innerText()).trim() === 'v0.9.5', 'worker-gpu missing v0.9.5 version pill');
  assert(!(await gpuVer.evaluate((el) => el.classList.contains('warn'))), 'matching worker version must not warn');
  const gpuText = await gpuCard.innerText();
  for (const bit of ['w2 p10', 'https', 'CA', 'signed', 'pinned', 'discovered', 'gpu', 'fast', 'wall 162 W', 'UPS OL 100%']) {
    assert(gpuText.includes(bit), 'worker-gpu card missing ' + bit + ': ' + gpuText);
  }
  assert(!gpuText.includes('failure(s)'), 'healthy worker-gpu should hide failure text');

  const downCard = page.locator('.node-item.node-worker').filter({ hasText: 'worker-backup' }).first();
  const downVer = downCard.locator('.node-ver').first();
  assert((await downVer.innerText()).trim() === 'v0.9.4', 'worker-backup missing v0.9.4 version pill');
  assert(await downVer.evaluate((el) => el.classList.contains('warn')), 'mismatched worker version must warn');
  assert(((await downVer.getAttribute('title')) || '').includes('host v0.9.5'), 'mismatched worker title missing host version');
  assert(await downCard.evaluate((el) => el.classList.contains('node-down')), 'worker-backup missing .node-down');
  assert((await downCard.locator('.pill').filter({ hasText: 'disabled' }).count()) >= 1, 'worker-backup missing disabled pill');
  const errText = await downCard.locator('.node-err').first().innerText();
  assert(errText.includes('3 failure(s): connection refused'), 'worker-backup error mismatch: ' + errText);
  assert(!(await downCard.innerText()).includes('w1 p0'), 'worker-backup should hide default w1 p0');

  const slotHeaders = await page.$$eval('#slots thead th', (els) => els.map((e) => e.textContent.trim().toLowerCase()));
  assert(slotHeaders.includes('node'), 'slots table missing node header: ' + slotHeaders.join(','));
  assert((await page.locator('#slots .live-node:not(.live-node-worker)').filter({ hasText: 'local' }).count()) >= 1, 'slots missing local badge');
  assert((await page.locator('#slots .live-node-worker').filter({ hasText: 'worker-gpu' }).count()) >= 1, 'slots missing worker-gpu badge');
  const slotsText = await page.locator('#slots').innerText();
  assert(slotsText.includes('142.5 tok/s'), 'slots missing EWMA tok/s pill: ' + slotsText);
  assert(slotsText.includes('wait 320ms'), 'slots missing est_wait_ms pill: ' + slotsText);
  assert(slotsText.includes('SHARDED'), 'slots missing SHARDED badge: ' + slotsText);
  assert((await page.locator('#card-sharded-models').count()) === 1, 'missing #card-sharded-models');
  const shardedText = await page.locator('#card-sharded-models').innerText();
  for (const bit of ['omega-70b', 'L0-47', 'L48-79', 'cached', 'experimental', '1GbE', '10GbE+ recommended']) {
    assert(shardedText.includes(bit), 'sharded card missing ' + bit + ': ' + shardedText);
  }
  assert((await page.locator('[data-testid="node-active-shard"]').count()) === 2, 'expected 2 node-active-shard badges across host and worker-gpu');
  await assertResponsiveOverflow(page, assertNoOverflow, 'multinode-nodes');

  // 4. Clicking worker-gpu "Live feed" navigates to /dashboard/live filtered to worker-gpu + Queue LB/pools.
  await gpuCard.locator('.node-live-jump[data-live-node="worker-gpu"]').click();
  await page.waitForSelector('#live-grid .live-col[data-slot="w1"]', { timeout: 15000 });
  const visibleSlots = await page.$$eval('#live-grid .live-col', (els) => els.map((e) => e.dataset.slot));
  assert(visibleSlots.length === 1 && visibleSlots[0] === 'w1', 'worker-gpu live jump filter wrong: ' + visibleSlots.join(','));
  assert(
    (await page.locator('#live-grid .live-col[data-slot="w1"] .live-batch').innerText()).includes('batch batch-42'),
    'worker-gpu live column missing batch badge',
  );

  const lbText = await page.locator('#queue .lb-bar').first().innerText();
  for (const bit of ['LB: adaptive', 'affinity 75%', 'spills 1', 'overflows 2', 'scale-out skips 3']) {
    assert(lbText.includes(bit), 'queue lb-bar missing ' + bit + ': ' + lbText);
  }
  const poolsText = await page.locator('#queue .pool-list').first().innerText();
  for (const bit of ['pool:code', 'quality_first', 'alpha 320ms', 'beta 480ms']) {
    assert(poolsText.includes(bit), 'queue pool-list missing ' + bit + ': ' + poolsText);
  }
  const hold1 = page.locator('#queue tr').filter({ hasText: 'task-build-01' }).first();
  const hold2 = page.locator('#queue tr').filter({ hasText: 'task-review-02' }).first();
  const holdBatch = page.locator('#queue tr').filter({ hasText: 'docs-check' }).first();
  assert((await hold1.locator('.live-node:not(.live-node-worker)').filter({ hasText: 'local' }).count()) >= 1, 'hold1 missing local badge');
  assert((await hold2.locator('.live-node-worker').filter({ hasText: 'worker-gpu' }).count()) >= 1, 'hold2 missing worker-gpu badge');
  assert((await holdBatch.innerText()).includes('batch batch-42'), 'batch hold row missing batch badge');
  assert((await holdBatch.locator('button').filter({ hasText: 'Release batch' }).count()) === 1, 'batch hold row missing Release batch action');
  const queueModelRows = page.locator('#queue table').last().locator('tbody tr');
  for (const model of ['alpha', 'beta']) {
    const row = queueModelRows.filter({ hasText: model }).first();
    assert((await row.locator('.live-node:not(.live-node-muted)').count()) >= 1, 'queue active badge missing for ' + model);
  }
  const gammaQueue = queueModelRows.filter({ hasText: 'gamma' }).first();
  assert((await gammaQueue.locator('.live-node-muted').count()) >= 2, 'queue muted eligible badges missing for gamma');
  await assertResponsiveOverflow(page, assertNoOverflow, 'multinode-live');

  const unexpectedConsole = sink2.consoleErrors.filter((m) => !isWsNoise(m));
  assert(sink2.pageerrors.length === 0, 'multinode pageerrors: ' + sink2.pageerrors.join(' | '));
  assert(unexpectedConsole.length === 0, 'multinode console errors: ' + unexpectedConsole.join(' | '));
  assert(sink2.http5xx.length === 0, 'multinode http 5xx: ' + sink2.http5xx.join(' | '));
  await context.close();

  // Live end-to-end utility kWh rate & UPS tare persistence against the real gateway (/dashboard/energy).
  const sink3 = { pageerrors: [], consoleErrors: [], http5xx: [] };
  const live = await newPage(browser, sink3, { width: 1280, height: 900 });
  await live.page.goto(base + '/energy', { waitUntil: 'domcontentloaded' });
  await live.page.waitForSelector('#energy-rate-save', { timeout: 15000 });
  await live.page.fill('#energy-rate-input', '0.165');
  await live.page.fill('#energy-currency-input', 'USD');
  await live.page.fill('#energy-tare-input', '35');
  await live.page.click('#energy-rate-save');
  await live.page.waitForFunction(
    () => /saved/i.test((document.getElementById('energy-rate-msg')?.textContent || '').trim()),
    null,
    { timeout: 10000 },
  );
  await live.page.reload({ waitUntil: 'domcontentloaded' });
  await live.page.waitForFunction(
    () => Number(document.getElementById('energy-rate-input')?.value) === 0.165,
    null,
    { timeout: 10000 },
  );
  assert((await live.page.inputValue('#energy-tare-input')) === '35', 'persisted tare mismatch');
  const unexpectedLiveConsole = sink3.consoleErrors.filter((m) => !isWsNoise(m));
  assert(
    sink3.pageerrors.length === 0 && unexpectedLiveConsole.length === 0 && sink3.http5xx.length === 0,
    'live energy rate errors: ' + [...sink3.pageerrors, ...unexpectedLiveConsole, ...sink3.http5xx].join(' | '),
  );
  await live.page.waitForTimeout(1150);
  await live.context.close();
}
