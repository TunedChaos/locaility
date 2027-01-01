// dashboard/e2e/dashboard_playwright_remote_control.mjs
// End-to-end Playwright coverage for Multi-Node Control Panel:
// - Single-machine hides [data-testid="control-target-device"]
// - NodeCard "Configure Node" deep-link to /dashboard/control?node=worker-gpu&tab=models
// - Per-device draft isolation between local and worker-gpu
// - Coordinator-only tab badges and 1-click "Switch to local (coordinator)"
// - Remote worker dry-run diff, immediate apply, legacy 404 upgrade card, and SSH restart
// - Zero horizontal overflow across desktop, tablet, and mobile viewports

function buildRemoteControlFixtures(stateRef) {
  const now = Math.floor(Date.now() / 1000);
  const host = {
    name: 'local',
    role: 'host',
    state: 'healthy',
    version: '0.18.0',
    url: 'http://127.0.0.1:18765',
    slots: ['slot1'],
    memory_gib: 24,
    max_concurrency: 1,
    in_flight: 0,
    models: [],
    admin_auth: false,
    discovery_mode: 'static',
  };
  const workerGpu = {
    name: 'worker-gpu',
    url: 'https://198.51.100.20:18770',
    version: '0.18.0',
    state: 'healthy',
    consecutive_failures: 0,
    last_error: null,
    slots: ['wgpu0'],
    source: 'static',
    tags: ['gpu'],
    weight: 1,
    priority: 0,
    enabled: true,
    memory_gib: 16,
    max_concurrency: 1,
    in_flight: 0,
    models: [],
    transport: 'https',
    signed: true,
    identity_pinned: true,
    ca_verified: true,
  };
  const workerLegacy = {
    name: 'worker-legacy',
    url: 'https://198.51.100.21:18770',
    version: '0.15.0',
    state: 'healthy',
    consecutive_failures: 0,
    last_error: null,
    slots: ['wleg0'],
    source: 'static',
    tags: [],
    weight: 1,
    priority: 0,
    enabled: true,
    memory_gib: 8,
    max_concurrency: 1,
    in_flight: 0,
    models: [],
    transport: 'https',
    signed: true,
    identity_pinned: false,
    ca_verified: true,
  };

  return {
    health: {
      status: 'ok',
      version: '0.18.0',
      slots: 3,
      queued: 0,
      running: 0,
      idle_timeout_s: 900,
      nodes: 2,
    },
    nodes: { host, nodes: [workerGpu, workerLegacy] },
    slots: {
      slots: [
        { name: 'slot1', node: 'local', model: null, state: 'empty', in_flight: 0, memory_gib: 24, device: 'gpu' },
        { name: 'wgpu0', node: 'worker-gpu', model: null, state: 'empty', in_flight: 0, memory_gib: 16, device: 'gpu' },
        { name: 'wleg0', node: 'worker-legacy', model: null, state: 'empty', in_flight: 0, memory_gib: 8, device: 'gpu' },
      ],
    },
    localState: () => ({
      config: {
        schema_version: 1,
        runtime: 'llama.cpp',
        threads: 8,
        gateway: { host: '127.0.0.1', port: 18765, idle_timeout_s: 900 },
        energy: { enabled: true, cost_per_kwh: stateRef.localKwh, currency: 'USD', ups: { enabled: false } },
      },
      setup_options: [],
      setup_features: {},
      preferences: [],
      field_tiers: { 'energy.cost_per_kwh': 'hot_reload', threads: 'execution_locked' },
      locks: [],
      staged: [],
      recent: [],
      restart_required: false,
      backups: [],
    }),
    workerGpuState: () => ({
      node: 'worker-gpu',
      node_meta: {
        name: 'worker-gpu',
        url: 'https://198.51.100.20:18770',
        enabled: true,
        has_ssh_target: true,
        ssh_target: 'ops@198.51.100.20',
        service_scope: 'user',
      },
      config: {
        schema_version: 1,
        runtime: 'llama.cpp',
        threads: 6,
        slots: [
          { name: 'wgpu0', role: 'general', device: 'gpu', memory_gib: 16, max_concurrency: 1, keep_warm: false },
        ],
        energy: { enabled: true, cost_per_kwh: stateRef.workerKwh, currency: 'USD', ups: { enabled: true } },
        models_cleanup: { prune_unused: true, window_days: 30, min_requests: 1 },
      },
      setup_options: [],
      preferences: [],
      field_tiers: { 'energy.cost_per_kwh': 'hot_reload', threads: 'execution_locked', slots: 'restart_required' },
      locks: [],
      staged: [],
      recent: [],
      restart_required: stateRef.workerRestartRequired,
      backups: [
        { name: 'config.json.locaility-bak-20261230-120000', size_bytes: 512, modified_ts: now - 600 },
      ],
      allow_downloads: false,
      allow_remote_host_priv: false,
    }),
  };
}

export async function remoteControlSuite(browser, _sink, url, helpers) {
  const { assert, newPage, assertNoOverflow } = helpers;
  const base = url.replace(/\/+$/, '');

  // 1. Single-machine gateway hides [data-testid="control-target-device"]
  {
    const singleSink = { pageerrors: [], consoleErrors: [], http5xx: [] };
    const { context, page } = await newPage(browser, singleSink, { width: 1440, height: 900 });
    await page.goto(base + '/control', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('[data-testid="control-sticky-bar"]', { timeout: 15000 });
    await page.waitForTimeout(250);
    assert(
      (await page.locator('[data-testid="control-target-device"]').count()) === 0,
      'single-machine install must hide Target Device selector',
    );
    assert(singleSink.pageerrors.length === 0, 'single-machine control pageerrors');
    await context.close();
  }

  // 2. Multi-node cluster E2E flow
  const stateRef = {
    localKwh: 0.14,
    workerKwh: 0.15,
    workerRestartRequired: true,
    appliedPayloads: [],
    restartedViaSsh: 0,
  };
  const fx = buildRemoteControlFixtures(stateRef);
  const multiSink = { pageerrors: [], consoleErrors: [], http5xx: [] };
  const { context, page } = await newPage(browser, multiSink, { width: 1440, height: 900 });
  await page.addInitScript(() => {
    window.WebSocket = undefined;
  });

  await page.route('**/health', (r) =>
    r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(fx.health) }),
  );
  await page.route('**/admin/nodes', (r) =>
    r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(fx.nodes) }),
  );
  await page.route('**/admin/slots', (r) =>
    r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(fx.slots) }),
  );
  await page.route('**/admin/control/state', (r) =>
    r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(fx.localState()) }),
  );
  await page.route('**/admin/nodes/worker-gpu/control/state', (r) =>
    r.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(fx.workerGpuState()) }),
  );
  await page.route('**/admin/nodes/worker-legacy/control/state', (r) =>
    r.fulfill({
      status: 404,
      contentType: 'application/json',
      body: JSON.stringify({
        error: {
          code: 'worker_control_unsupported',
          message: "worker 'worker-legacy' does not support remote control endpoints (/control/*)",
        },
        node: 'worker-legacy',
      }),
    }),
  );
  await page.route('**/admin/nodes/worker-gpu/control/system', (r) =>
    r.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        node: 'worker-gpu',
        services: {
          scope: 'user',
          linger: 'enabled',
          units: [{ target: 'node', path: '~/.config/systemd/user/locaility-node.service', installed: true, active: true }],
        },
        doctor: {
          status: 'ok',
          checks: [{ id: 'runtime_bin', status: 'ok', detail: 'llama-server found' }],
        },
      }),
    }),
  );
  await page.route('**/admin/nodes/worker-gpu/control/config', async (route) => {
    const req = JSON.parse(route.request().postData() || '{}');
    const newKwh = req?.patch?.['energy.cost_per_kwh'];
    const changes =
      newKwh !== undefined
        ? [{ path: 'energy.cost_per_kwh', before: stateRef.workerKwh, after: newKwh, tier: 'hot_reload', locked_by: [] }]
        : [];
    if (req.dry_run === false) {
      stateRef.appliedPayloads.push(req);
      if (typeof newKwh === 'number') stateRef.workerKwh = newKwh;
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ ok: true, applied: true, node: 'worker-gpu', changes, restart_needed: false }),
      });
    } else {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ dry_run: true, node: 'worker-gpu', changes, blocking_locks: [], restart_needed: false }),
      });
    }
  });
  await page.route('**/admin/nodes/worker-gpu/control/service/restart', async (route) => {
    stateRef.restartedViaSsh += 1;
    stateRef.workerRestartRequired = false;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ ok: true, restarted: true, node: 'worker-gpu', service_scope: 'user' }),
    });
  });

  // Navigate to /dashboard/nodes and click "Configure Node" on worker-gpu
  await page.goto(base + '/nodes', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('[data-testid="configure-node-worker-gpu"]', { timeout: 15000 });
  await page.click('[data-testid="configure-node-worker-gpu"]');
  await page.waitForSelector('[data-testid="control-target-device"]', { timeout: 15000 });
  await page.waitForSelector('#card-ctrl-worker-slots', { timeout: 15000 });

  assert(page.url().includes('node=worker-gpu'), 'Configure Node must set ?node=worker-gpu: ' + page.url());
  assert(
    (await page.locator('[data-testid="control-target-device"]').inputValue()) === 'worker-gpu',
    'target device dropdown must select worker-gpu',
  );
  assert(
    (await page.locator('[data-testid="control-tab-coord-preferences"]').count()) === 1 &&
      (await page.locator('[data-testid="control-tab-coord-gateway"]').count()) === 1,
    'coordinator-only tabs must show Coordinator badge when remote worker selected',
  );

  // Trigger 1-click SSH restart when restart_required && has_ssh_target
  await page.waitForSelector('[data-testid="control-restart-worker-ssh"]', { timeout: 10000 });
  await page.click('[data-testid="control-restart-worker-ssh"]');
  await page.waitForFunction(() => !document.querySelector('[data-testid="control-restart-worker-ssh"]'), null, {
    timeout: 10000,
  });
  assert(stateRef.restartedViaSsh === 1, 'expected 1 SSH service restart POST');

  // Clicking coordinator-only tab shows callout and 1-click Switch to local
  await page.click('#control-tab-gateway');
  await page.waitForSelector('[data-testid="control-coordinator-only-callout"]', { timeout: 10000 });
  await page.click('[data-testid="control-switch-to-local"]');
  await page.waitForFunction(
    () => {
      const sel = document.querySelector('[data-testid="control-target-device"]');
      return sel && sel.value === 'local';
    },
    null,
    { timeout: 10000 },
  );

  // Per-device draft isolation: edit local $/kWh, switch to worker-gpu, edit & apply worker-gpu $/kWh, verify local draft intact
  await page.click('#control-tab-energy');
  await page.waitForSelector('#card-ctrl-energy-sensors', { timeout: 10000 });
  const kwhInput = page.locator('input[placeholder="0.145"]').first();
  await kwhInput.fill('0.19');
  await page.waitForSelector('[data-testid="unsaved-target-badge"]', { timeout: 10000 });
  assert(
    (await page.locator('[data-testid="unsaved-target-badge"]').innerText()).includes('Target: local'),
    'unsaved bar must show Target: local',
  );

  await page.selectOption('[data-testid="control-target-device"]', 'worker-gpu');
  await page.waitForSelector('[data-testid="control-other-device-dirty"]', { timeout: 10000 });
  assert((await kwhInput.inputValue()) === '0.15', 'worker-gpu must load its own $/kWh (0.15), not local draft');

  await kwhInput.fill('0.24');
  await page.click('#control-open-diff');
  await page.waitForSelector('[data-testid="drawer-target-badge"]', { timeout: 10000 });
  assert(
    (await page.locator('[data-testid="drawer-target-badge"]').innerText()).includes('Target: worker-gpu'),
    'diff drawer must badge Target: worker-gpu',
  );
  await page.locator('[role="dialog"] button:has-text("Apply Now")').click();
  await page.waitForFunction(() => !document.querySelector('[role="dialog"]'), null, { timeout: 10000 });
  assert(stateRef.appliedPayloads.length === 1 && stateRef.workerKwh === 0.24, 'worker-gpu config apply failed');

  // Switch back to local -> local unsaved 0.19 edit is still preserved!
  await page.selectOption('[data-testid="control-target-device"]', 'local');
  await page.waitForFunction(
    () => {
      const inp = document.querySelector('input[placeholder="0.145"]');
      return inp && inp.value === '0.19';
    },
    null,
    { timeout: 10000 },
  );
  await page.click('#control-discard');

  // Legacy 404 worker renders Upgrade Required card
  await page.selectOption('[data-testid="control-target-device"]', 'worker-legacy');
  await page.waitForSelector('[data-testid="control-worker-upgrade-card"]', { timeout: 10000 });
  assert(
    (await page.locator('[data-testid="control-update-legacy-worker"]').count()) === 1,
    'legacy worker card must offer 1-click Update via SSH button',
  );

  // Responsive zero-overflow check on remote worker control panel across desktop, tablet, and mobile
  await page.selectOption('[data-testid="control-target-device"]', 'worker-gpu');
  await page.click('#control-tab-models');
  await page.waitForSelector('#card-ctrl-worker-slots', { timeout: 10000 });
  for (const size of [{ width: 1440, height: 900 }, { width: 900, height: 800 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(size);
    await page.waitForTimeout(150);
    await assertNoOverflow(page, 'remote-control-' + size.width);
  }

  assert(multiSink.pageerrors.length === 0, 'remote-control pageerrors: ' + multiSink.pageerrors.join(' | '));
  assert(multiSink.http5xx.length === 0, 'remote-control http5xx: ' + multiSink.http5xx.join(' | '));
  await context.close();
}
