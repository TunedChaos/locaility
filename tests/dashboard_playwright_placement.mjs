// tests/dashboard_playwright_placement.mjs
// Issue #48: GPU/CPU device pills in Slots and Live views plus live hardware
// capability summary on host and worker Nodes cards with zero horizontal
// overflow across desktop, tablet, and narrow viewports.

function placementFixtures() {
  const host = {
    name: 'local',
    role: 'host',
    state: 'healthy',
    url: 'http://127.0.0.1:18765',
    slots: ['gpu0', 'cpu0'],
    gpu_slots: 1,
    cpu_slots: 1,
    memory_gib: 40,
    max_concurrency: 2,
    in_flight: 2,
    models: ['big-coder', 'small-fast'],
    admin_auth: false,
    discovery_mode: 'static',
    hardware: {
      verified: true,
      os: 'linux',
      arch: 'x86_64',
      gpu_count: 1,
      vram_total_gib: 24,
      gpu_budget_gib: 24,
      cpu_count: 16,
      ram_total_gib: 64,
      cpu_budget_gib: 16,
      disk_free_gib: 420,
    },
  };
  const worker = {
    name: 'worker-cpu',
    url: 'https://198.51.100.25:18770',
    state: 'healthy',
    consecutive_failures: 0,
    last_error: null,
    slots: ['w-cpu0'],
    gpu_slots: 0,
    cpu_slots: 1,
    source: 'static',
    tags: ['cpu'],
    weight: 1,
    priority: 0,
    enabled: true,
    memory_gib: 32,
    max_concurrency: 1,
    in_flight: 1,
    models: ['small-fast'],
    transport: 'https',
    signed: true,
    identity_pinned: true,
    ca_verified: true,
    hardware: {
      verified: true,
      os: 'linux',
      arch: 'x86_64',
      gpu_count: 0,
      vram_total_gib: 0,
      gpu_budget_gib: 0,
      cpu_count: 12,
      ram_total_gib: 64,
      cpu_budget_gib: 32,
      disk_free_gib: 280,
    },
  };
  return [
    ['**/health', { status: 'ok', version: '0.8.4', slots: 3, queued: 0, running: 3, idle_timeout_s: 900, nodes: 1 }],
    ['**/admin/nodes', { host, nodes: [worker] }],
    ['**/admin/slots', {
      slots: [
        { name: 'gpu0', node: 'local', device: 'gpu', model: 'big-coder', state: 'ready', in_flight: 1, idle_for_s: 0 },
        { name: 'cpu0', node: 'local', device: 'cpu', model: 'small-fast', state: 'ready', in_flight: 1, idle_for_s: 0 },
        { name: 'w-cpu0', node: 'worker-cpu', device: 'cpu', model: 'small-fast', state: 'ready', in_flight: 1, idle_for_s: 0 },
      ],
    }],
    ['**/admin/queue', { models: {}, holds: [], task_queue: [], reserve_waiting: [] }],
    ['**/admin/live**', {
      enabled: true,
      max_lines: 500,
      slots: [
        { slot: 'gpu0', model: 'big-coder', node: 'local', device: 'gpu', phase: 'generating', elapsed_ms: 800, tok_per_s: 70, prompt_preview: 'Implement parser', prompt: 'Implement parser', output: 'fn parse() {}', done: false },
        { slot: 'cpu0', model: 'small-fast', node: 'local', device: 'cpu', phase: 'generating', elapsed_ms: 500, tok_per_s: 28, prompt_preview: 'Triage log', prompt: 'Triage log', output: 'OK', done: false },
        { slot: 'w-cpu0', model: 'small-fast', node: 'worker-cpu', device: 'cpu', phase: 'generating', elapsed_ms: 600, tok_per_s: 24, prompt_preview: 'Worker review', prompt: 'Worker review', output: 'Looks good', done: false },
      ],
    }],
  ];
}

export async function placementDeviceCards(browser, _sink, baseUrl, helpers) {
  const { assert, newPage, assertNoOverflow } = helpers;
  const base = baseUrl.replace(/\/+$/, '');
  const localSink = { pageerrors: [], consoleErrors: [], http5xx: [] };
  const { context, page } = await newPage(browser, localSink);
  try {
    await page.addInitScript(() => {
      window.WebSocket = undefined;
    });
    for (const [pattern, body] of placementFixtures()) {
      await page.route(pattern, async (route) => {
        await route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify(body),
        });
      });
    }

    await page.goto(base + '/nodes', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#slots .pill.dev-gpu', { timeout: 20000 });
    await page.waitForSelector('#slots .pill.dev-cpu', { timeout: 20000 });

    const slotGpu = await page.locator('#slots .pill.dev-gpu').count();
    const slotCpu = await page.locator('#slots .pill.dev-cpu').count();
    assert(slotGpu === 1, 'expected 1 GPU pill in Slots, got ' + slotGpu);
    assert(slotCpu === 2, 'expected 2 CPU pills in Slots, got ' + slotCpu);

    const nodesText = await page.locator('#nodes').innerText();
    assert(nodesText.includes('1 GPU 24 GiB'), 'host card missing GPU capability summary: ' + nodesText);
    assert(nodesText.includes('64 GiB RAM'), 'host card missing RAM capability summary: ' + nodesText);
    assert(nodesText.includes('420 GiB free'), 'host card missing free disk summary: ' + nodesText);
    assert(nodesText.includes('12 CPU'), 'worker card missing CPU count: ' + nodesText);
    assert(nodesText.includes('280 GiB free'), 'worker card missing free disk summary: ' + nodesText);

    for (const [label, width, height] of [['desktop', 1440, 900], ['tablet', 900, 800], ['narrow', 390, 844]]) {
      await page.setViewportSize({ width, height });
      await page.waitForTimeout(150);
      await assertNoOverflow(page, 'placement_nodes_' + label);
    }

    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(base + '/live', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#live-grid .live-device.dev-gpu', { timeout: 20000 });

    const liveGpu = await page.locator('#live-grid .live-device.dev-gpu').count();
    const liveCpu = await page.locator('#live-grid .live-device.dev-cpu').count();
    assert(liveGpu === 1, 'expected 1 GPU pill in Live, got ' + liveGpu);
    assert(liveCpu === 2, 'expected 2 CPU pills in Live, got ' + liveCpu);

    for (const [label, width, height] of [['desktop', 1440, 900], ['tablet', 900, 800], ['narrow', 390, 844]]) {
      await page.setViewportSize({ width, height });
      await page.waitForTimeout(150);
      await assertNoOverflow(page, 'placement_live_' + label);
    }

    assert(localSink.pageerrors.length === 0, 'placement pageerrors: ' + localSink.pageerrors.join(' | '));
    assert(localSink.http5xx.length === 0, 'placement http5xx: ' + localSink.http5xx.join(' | '));
  } finally {
    await context.close();
  }
}
