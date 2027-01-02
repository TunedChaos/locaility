// dashboard/e2e/dashboard_playwright_scorecards.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
// End-to-end Playwright suite for Phase 2A empirical bandit scorecards
// (/dashboard/models, /dashboard/nodes) and probabilistic router controls
// (/dashboard/control -> Gateway, Routing & Reserves).

async function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function fetchJson(url, opts) {
  const res = await fetch(url, opts);
  const text = await res.text();
  let body = null;
  try {
    body = text ? JSON.parse(text) : null;
  } catch {
    body = text;
  }
  return { status: res.status, ok: res.ok, body };
}

async function waitUntil(fn, timeoutMs, label) {
  const deadline = Date.now() + timeoutMs;
  let lastErr = null;
  while (Date.now() < deadline) {
    try {
      const val = await fn();
      if (val) return val;
    } catch (err) {
      lastErr = err;
    }
    await sleep(100);
  }
  throw new Error('timed out waiting for ' + label + (lastErr ? ': ' + lastErr.message : ''));
}

export async function scorecardsSuite(browser, sink, url, helpers) {
  const { assert, newPage, assertNoOverflow, clickButtonByText } = helpers;
  const base = url.replace(/\/+$/, '');
  const origin = new URL(base).origin;
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });

  try {
    // 1. Live /nodes hardware fingerprint pill on the coordinator host card.
    await page.goto(base + '/nodes', { waitUntil: 'domcontentloaded' });
    const hostFp = page.locator('.node-host [data-testid="node-hw-fp"]').first();
    await hostFp.waitFor({ state: 'visible', timeout: 15000 });
    const fpText = (await hostFp.innerText()).trim();
    const fpTitle = (await hostFp.getAttribute('title')) || '';
    assert(/^fp_[0-9a-f]{6,}/.test(fpText), 'expected fp_* short fingerprint pill on host node, got ' + fpText);
    assert(fpTitle.startsWith('Hardware fingerprint: fp_'), 'expected full fingerprint title, got ' + fpTitle);

    // 2. Populated multi-node scorecards table (/models) and tier/node pills (/nodes).
    const baseNodes = await fetchJson(origin + '/admin/nodes');
    assert(baseNodes.ok && baseNodes.body?.host, 'expected GET /admin/nodes host payload');
    const mockRows = [
      {
        node_id: 'local',
        hardware_fingerprint: 'fp_ea280a3be3225214',
        model_id: 'qwen4',
        task_tier: 'large',
        alpha: 8.5,
        beta: 1.5,
        posterior_mean: 0.85,
        posterior_std: 0.1076,
        effective_samples: 10.0,
        ewma_latency_ms: 1420.4,
        ewma_tok_s: 156.4,
        ewma_wh: 0.0842,
        ewma_cloud_reviews: 0.1,
        total_runs: 10,
        escalations: 1,
        escalation_rate: 0.1,
        is_seeded: true,
        prior_source: 'calibrate',
        last_used_at: '2026-12-30T18:00:00Z',
        updated_at: '2026-12-30T18:00:00Z',
      },
      {
        node_id: 'local',
        hardware_fingerprint: 'fp_ea280a3be3225214',
        model_id: 'qwen3-coder',
        task_tier: 'medium',
        execution_mode: 'hybrid',
        runtime: 'ktransformers',
        alpha: 4.0,
        beta: 1.0,
        posterior_mean: 0.8,
        posterior_std: 0.1633,
        effective_samples: 5.0,
        ewma_latency_ms: 640.0,
        ewma_tok_s: 198.2,
        ewma_wh: 0.031,
        ewma_cloud_reviews: 0.0,
        total_runs: 2,
        escalations: 0,
        escalation_rate: 0.0,
        is_seeded: true,
        prior_source: 'calibrate',
        last_used_at: '2026-12-30T17:55:00Z',
        updated_at: '2026-12-30T17:55:00Z',
      },
      {
        node_id: 'worker-gpu',
        hardware_fingerprint: 'fp_9911223344556677',
        model_id: 'qwen3-0.6b',
        task_tier: 'small',
        alpha: 4.2,
        beta: 0.8,
        posterior_mean: 0.84,
        posterior_std: 0.1497,
        effective_samples: 5.0,
        ewma_latency_ms: 0,
        ewma_tok_s: 0,
        ewma_wh: 0,
        ewma_cloud_reviews: 0,
        total_runs: 0,
        escalations: 0,
        escalation_rate: 0,
        is_seeded: false,
        prior_source: 'hf_leaderboard',
        last_used_at: null,
        updated_at: '2026-12-30T17:50:00Z',
      },
    ];

    const enrichedNodesPayload = {
      host: {
        ...baseNodes.body.host,
        hardware_fingerprint: 'fp_ea280a3be3225214',
        scorecard_summaries: [
          { task_tier: 'large', model_id: 'qwen4', alpha: 8.5, beta: 1.5, mean_p_success: 0.85, total_runs: 10, is_seeded: true },
          { task_tier: 'medium', model_id: 'qwen3-coder', alpha: 4.0, beta: 1.0, mean_p_success: 0.8, total_runs: 2, is_seeded: true },
        ],
        scorecards: {
          router: baseNodes.body.host.scorecards?.router || {
            enabled: true,
            cost_profile: 'balanced',
            cloud_bypass_enabled: true,
            proxy_cloud_bypass_action: 'headers_only',
            min_bypass_samples: 5,
            prior_strength: 5.0,
            max_effective_samples: 100.0,
            exploration_max_tier: 'medium',
            exploration_budget_ratio: 0.1,
            default_kwh_usd: 0.16,
          },
          node_fingerprints: {
            local: 'fp_ea280a3be3225214',
            'worker-gpu': 'fp_9911223344556677',
          },
          rows: mockRows,
        },
      },
      nodes: baseNodes.body.nodes || [],
    };

    const { context: mockCtx, page: mockPage } = await browser.newContext({ viewport: { width: 1440, height: 900 } }).then(async (ctx) => ({
      context: ctx,
      page: await ctx.newPage(),
    }));
    try {
      await mockPage.addInitScript(() => {
        // Force HTTP polling on mockPage so live /dashboard/ws never overwrites mocked /admin/nodes.
        delete window.WebSocket;
      });
      await mockPage.route('**/dashboard/ws*', (route) => route.abort());
      await mockPage.route('**/admin/nodes', (route) =>
        route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify(enrichedNodesPayload),
        }),
      );

      await mockPage.goto(base + '/nodes', { waitUntil: 'domcontentloaded' });
      await mockPage.waitForSelector('[data-testid="node-tier-scorecard"]', { timeout: 15000 });
      const nodeBadgesText = await mockPage.locator('.node-host').innerText();
      assert(nodeBadgesText.includes('large: qwen4 85%'), 'missing large tier scorecard pill on host card: ' + nodeBadgesText);
      assert(nodeBadgesText.includes('medium: qwen3-coder 80%'), 'missing medium tier scorecard pill on host card: ' + nodeBadgesText);
      await assertNoOverflow(mockPage, 'nodes_scorecards_1440');

      await mockPage.goto(base + '/models', { waitUntil: 'domcontentloaded' });
      await mockPage.waitForFunction(
        () => (document.querySelector('[data-section-id="models-4tier-fit"]') || {}).textContent?.includes('bitnet'),
        null,
        { timeout: 15000 },
      );
      const fitPanelText = await mockPage.locator('[data-section-id="models-4tier-fit"]').innerText();
      for (const expectedFit of ['bitnet', 'ik_llamacpp', 'ktransformers', 'airllm', 'Seed Physics Scorecards']) {
        assert(fitPanelText.includes(expectedFit), '4-tier fit panel missing ' + expectedFit + ': ' + fitPanelText);
      }
      await mockPage.waitForSelector('#bandit-scorecards table', { timeout: 15000 });
      const barText = await mockPage.locator('[data-testid="scorecards-router-bar"]').innerText();
      assert(barText.includes('bandit: enabled'), 'router bar missing bandit: enabled: ' + barText);
      assert(barText.includes('profile: balanced'), 'router bar missing profile: balanced: ' + barText);

      const tableText = await mockPage.locator('#bandit-scorecards').innerText();
      for (const expected of ['qwen4', '85%', 'a=8.5 b=1.5', '1/10', '0.084 Wh', 'HYBRID', 'ktransformers', 'empirical', 'calibrated', 'weak prior']) {
        assert(tableText.includes(expected), 'scorecards table missing ' + expected + ': ' + tableText);
      }
      assert((await mockPage.locator('#bandit-scorecards tbody tr').count()) === 3, 'expected 3 scorecard rows');

      await clickButtonByText(mockPage, '[data-testid="scorecards-mode-filter"] button', 'HYBRID');
      assert((await mockPage.locator('#bandit-scorecards tbody tr').count()) === 1, 'expected 1 HYBRID scorecard row');
      await clickButtonByText(mockPage, '[data-testid="scorecards-mode-filter"] button', 'all');
      assert((await mockPage.locator('#bandit-scorecards tbody tr').count()) === 3, 'expected 3 rows after clearing mode filter');

      await clickButtonByText(mockPage, '[data-testid="scorecards-router-bar"] button', 'large');
      assert((await mockPage.locator('#bandit-scorecards tbody tr').count()) === 1, 'expected 1 large row');
      await clickButtonByText(mockPage, '[data-testid="scorecards-router-bar"] button', 'all');
      assert((await mockPage.locator('#bandit-scorecards tbody tr').count()) === 3, 'expected 3 rows after clearing tier filter');
      await clickButtonByText(mockPage, '[data-testid="scorecards-router-bar"] button', 'worker-gpu');
      assert((await mockPage.locator('#bandit-scorecards tbody tr').count()) === 1, 'expected 1 worker-gpu row');

      await assertNoOverflow(mockPage, 'models_scorecards_1440');
      await mockPage.setViewportSize({ width: 390, height: 844 });
      await mockPage.waitForTimeout(200);
      await assertNoOverflow(mockPage, 'models_scorecards_390');
    } finally {
      await mockCtx.close();
    }

    // 3. Control Panel RouterControlCard live hot-reload (/dashboard/control).
    await sleep(1150);
    await page.goto(base + '/control', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('[data-control-tab="gateway"]', { timeout: 20000 });
    await page.click('[data-control-tab="gateway"]');

    const profileSelect = page.locator('[data-testid="router-cost-profile"]');
    await profileSelect.waitFor({ state: 'visible', timeout: 15000 });
    assert((await profileSelect.inputValue()) === 'balanced', 'expected initial router.cost_profile balanced');
    assert((await page.locator('[data-testid="router-optimization-profile"]').inputValue()) === 'balanced', 'expected initial router.optimization_profile balanced');
    assert((await page.locator('[data-testid="router-default-urgency"]').inputValue()) === 'normal', 'expected initial router.default_urgency normal');
    assert(await page.locator('[data-testid="router-enabled-toggle"]').isChecked(), 'expected router.enabled checked');
    assert(await page.locator('[data-testid="router-allow-downtier-toggle"]').isChecked(), 'expected router.allow_verified_downtier checked');
    assert(await page.locator('[data-testid="router-prefer-minimal-toggle"]').isChecked(), 'expected router.prefer_minimal_sufficient checked');
    assert(await page.locator('[data-testid="router-auto-eco-toggle"]').isChecked(), 'expected router.auto_eco_on_battery checked');
    assert(await page.locator('[data-testid="router-step-up-toggle"]').isChecked(), 'expected router.auto_step_up_on_retry checked');
    assert(await page.locator('[data-testid="router-auto-probe-toggle"]').isChecked(), 'expected router.auto_probe_idle checked');

    // Verify Phase 4 ChallengerRadarBanner + Phase 3 ChallengerLadderCard on live /models.
    await page.goto(base + '/models', { waitUntil: 'domcontentloaded' });
    const radarBanner = page.locator('[data-testid="challenger-radar-banner"]');
    await radarBanner.waitFor({ state: 'visible', timeout: 15000 });
    await waitUntil(
      async () => (await page.locator('[data-testid="radar-profile-badge"]').innerText()).includes('profile=balanced'),
      15000,
      'ChallengerRadarBanner effective_profile loaded',
    );
    const covText = await page.locator('[data-testid="radar-coverage-badge"]').innerText();
    assert(covText.includes('calibrated='), 'expected radar coverage badge text, got: ' + covText);

    const ladderCard = page.locator('[data-testid="challenger-ladder-card"]');
    await ladderCard.waitFor({ state: 'visible', timeout: 15000 });
    await page.fill('[data-testid="decide-prompt-input"]', 'Extract fields from ```json\n{"ok":true}\n```');
    await page.selectOption('[data-testid="decide-optimize-select"]', 'accuracy');
    await page.click('[data-testid="router-decide-btn"]');
    await page.waitForSelector('[data-testid="decide-arms-table"]', { timeout: 15000 });
    let decideText = await ladderCard.innerText();
    assert(decideText.includes('tier=small'), 'expected short fenced json prompt to classify as tier=small, got: ' + decideText);
    assert(decideText.includes('profile=accuracy'), 'expected optimize=accuracy reflected in decide output, got: ' + decideText);

    await page.selectOption('[data-testid="decide-optimize-select"]', 'speed');
    await page.click('[data-testid="router-decide-btn"]');
    await waitUntil(
      async () => (await ladderCard.innerText()).includes('profile=speed'),
      10000,
      'optimize=speed reflected in decide output',
    );
    decideText = await ladderCard.innerText();
    assert(decideText.includes('profile=speed'), 'expected profile=speed badge, got: ' + decideText);

    await page.click('[data-testid="query-challengers-btn"]');
    await waitUntil(
      async () => (await page.locator('[data-testid="challengers-results"]').innerText()).includes('llm-find get'),
      15000,
      'efficiency challengers dry-run commands rendered',
    );
    await assertNoOverflow(page, 'models_challenger_ladder_1440');
    await page.setViewportSize({ width: 390, height: 844 });
    await page.waitForTimeout(150);
    await assertNoOverflow(page, 'models_radar_ladder_390');
    await page.setViewportSize({ width: 1440, height: 900 });

    await page.goto(base + '/control', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('[data-control-tab="gateway"]', { timeout: 20000 });
    await page.click('[data-control-tab="gateway"]');
    await profileSelect.waitFor({ state: 'visible', timeout: 15000 });

    await page.click('[data-control-tab="models"]');
    await page.waitForSelector('[data-section-id="ctrl-models-storage-engines"]', { timeout: 15000 });
    assert(await page.locator('[data-testid="cgroup-sandbox-toggle"]').isChecked(), 'expected resources.cgroup_sandbox checked');
    await assertNoOverflow(page, 'control_models_storage_engines_1440');
    await page.click('[data-control-tab="gateway"]');
    await profileSelect.waitFor({ state: 'visible', timeout: 15000 });

    const routerCardText = await page.locator('#body-ctrl-gw-router').innerText();
    for (const org of ['Qwen', 'unsloth', 'bartowski']) {
      assert(routerCardText.includes(org), 'expected default trusted HF org chip ' + org);
    }

    await profileSelect.selectOption('fastest');
    await page.waitForSelector('#control-apply-now', { state: 'visible', timeout: 10000 });
    const applyFastest = page.waitForResponse(
      (res) => res.url().includes('/admin/control/config') && res.request().method() === 'POST',
      { timeout: 15000 },
    );
    await page.click('#control-apply-now');
    assert((await applyFastest).status() === 200, 'router.cost_profile hot-reload apply expected HTTP 200');

    await waitUntil(
      async () => {
        const n = await fetchJson(origin + '/admin/nodes');
        return n.ok && n.body?.host?.scorecards?.router?.cost_profile === 'fastest';
      },
      10000,
      '/admin/nodes host.scorecards.router.cost_profile === fastest',
    );

    // Restore default balanced profile cleanly.
    await sleep(1150);
    await profileSelect.selectOption('balanced');
    await page.waitForSelector('#control-apply-now', { state: 'visible', timeout: 10000 });
    const applyBalanced = page.waitForResponse(
      (res) => res.url().includes('/admin/control/config') && res.request().method() === 'POST',
      { timeout: 15000 },
    );
    await page.click('#control-apply-now');
    assert((await applyBalanced).status() === 200, 'router.cost_profile restore expected HTTP 200');

    await waitUntil(
      async () => {
        const n = await fetchJson(origin + '/admin/nodes');
        return n.ok && n.body?.host?.scorecards?.router?.cost_profile === 'balanced';
      },
      10000,
      '/admin/nodes host.scorecards.router.cost_profile restored to balanced',
    );

    // 4. Overview Bandit & failover routing history card (#routing-sources / #ch-routing).
    const histCheck = await fetchJson(origin + '/admin/history?range=1h');
    assert(
      histCheck.ok && histCheck.body?.routing && Array.isArray(histCheck.body.routing.bandit_primary),
      'expected GET /admin/history routing slice: ' + JSON.stringify(histCheck.body?.routing),
    );
    await page.goto(base + '/', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('[data-section-id="routing-sources"] #ch-routing', { timeout: 15000 });
    const routingLegend = await page.locator('#lg-routing').innerText();
    for (const lbl of ['bandit primary', 'fallback', 'cloud bypass', 'pinned']) {
      assert(routingLegend.includes(lbl), 'missing routing legend item ' + lbl + ': ' + routingLegend);
    }
    await assertNoOverflow(page, 'overview_routing_history_1440');
  } finally {
    await context.close();
  }
}
