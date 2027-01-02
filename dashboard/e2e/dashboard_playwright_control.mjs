// dashboard/e2e/dashboard_playwright_control.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
// End-to-end Playwright suite for /dashboard/energy ($/kWh utility rate,
// range persistence, UPS status) and /dashboard/control (dry-run JSON diff,
// immediate hot-reload, WebSocket live execution locks, 409 conflict guard,
// stage-for-idle auto-apply, 1-click backup rollback, and 6-view zero overflow).

const ENERGY_RANGES = ['today', '24h', '7d', '30d'];
const ALL_VIEWS = ['', '/live', '/nodes', '/models', '/energy', '/control'];
const VIEWPORTS = [
  ['desktop', 1440, 900],
  ['tablet', 900, 800],
  ['mobile', 390, 844],
];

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

export async function controlAndEnergySuite(browser, sink, url, helpers) {
  const { assert, newPage, assertNoOverflow, clickAndAwait, clickButtonByText, pressedStates } = helpers;
  const base = url.replace(/\/+$/, '');
  const origin = new URL(base).origin;
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });

  try {
    // 1. Energy & $/kWh Utility Pricing (/dashboard/energy)
    await page.goto(base + '/energy', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#energy-ranges button', { timeout: 20000 });
    await page.waitForSelector('#energy-stats .v', { timeout: 20000 });

    for (const r of ENERGY_RANGES) {
      const res = await clickAndAwait(
        page,
        (u) => u.includes('/admin/energy') && u.includes('range=' + r),
        () => clickButtonByText(page, '#energy-ranges button', r),
      );
      if (res) assert(res.status() === 200, 'energy range ' + r + ' status ' + res.status());
      const states = await pressedStates(page, '#energy-ranges button');
      assert(states.find((s) => s.text === r)?.pressed === 'true', 'energy range ' + r + ' not pressed');
      const stored = await page.evaluate(() => localStorage.getItem('locaility.energy.range'));
      assert(stored === r, 'locaility.energy.range expected ' + r + ', got ' + stored);
    }

    const upsText = await page.locator('[data-section-id="ups-status"]').innerText();
    assert(upsText.includes('disabled'), 'UPS card should report disabled state by default: ' + upsText);
    assert(upsText.includes('locaility energy ups'), 'UPS card should display CLI guidance');

    const rateForm = page.locator('[data-testid="utility-rate-form"]');
    await rateForm.locator('input[name="cost_per_kwh"]').fill('0.16');
    await rateForm.locator('input[name="currency"]').fill('USD');
    const saveRateRes = page.waitForResponse(
      (res) => res.url().includes('/admin/control/config') && res.request().method() === 'POST',
      { timeout: 15000 },
    );
    await rateForm.locator('button[type="submit"]').click();
    const rateResp = await saveRateRes;
    assert(rateResp.status() === 200, 'utility rate save HTTP status ' + rateResp.status());
    await rateForm.locator('[role="status"]').waitFor({ state: 'visible', timeout: 10000 });
    assert(
      (await rateForm.locator('[role="status"]').innerText()).includes('0.16 USD/kWh'),
      'utility rate status banner did not confirm 0.16 USD/kWh',
    );

    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#energy-ranges button', { timeout: 20000 });
    await page.waitForFunction(
      () => {
        const el = document.querySelector('[data-testid="utility-rate-form"] input[name="cost_per_kwh"]');
        return el && Number(el.value) === 0.16;
      },
      null,
      { timeout: 15000 },
    );
    const persistedStates = await pressedStates(page, '#energy-ranges button');
    assert(persistedStates.find((s) => s.text === '30d')?.pressed === 'true', 'energy 30d range not persisted');
    assert(
      (await rateForm.locator('input[name="currency"]').inputValue()) === 'USD',
      'currency USD not persisted after reload',
    );
    await page.waitForFunction(
      () => (document.querySelector('#energy-stats') || {}).textContent?.includes('USD'),
      null,
      { timeout: 15000 },
    );

    // Ensure next config backup gets a distinct second-granularity filename stamp.
    await sleep(1150);

    // 2. Control Panel Immediate Hot-Reload & Dry-Run Diff (/dashboard/control)
    await page.goto(base + '/control', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('[data-control-tab="gateway"]', { timeout: 20000 });
    await page.waitForFunction(
      () => document.body.innerText.includes('require_attestation'),
      null,
      { timeout: 15000 },
    );
    const prefDupReport = await page.evaluate(() => {
      const dupes = [];
      for (const sel of document.querySelectorAll('#body-ctrl-preferences select, #body-ctrl-setup-options select')) {
        const labels = Array.from(sel.options).map((o) => o.textContent.trim());
        if (new Set(labels).size !== labels.length) {
          dupes.push({ kind: 'select', label: sel.getAttribute('aria-label'), labels });
        }
      }
      let attestLabels = null;
      for (const card of document.querySelectorAll('#body-ctrl-preferences .grid > div')) {
        const btns = Array.from(card.querySelectorAll('button[aria-pressed]')).map((b) =>
          b.textContent.trim(),
        );
        if (btns.length > 0 && new Set(btns).size !== btns.length) {
          dupes.push({ kind: 'buttons', text: card.textContent.slice(0, 60), btns });
        }
        if (card.textContent.includes('require_attestation')) {
          attestLabels = btns;
        }
      }
      return { dupes, attestLabels };
    });
    assert(
      prefDupReport.dupes.length === 0,
      'duplicate choice labels rendered in PreferencesPanel: ' + JSON.stringify(prefDupReport.dupes),
    );
    assert(
      JSON.stringify(prefDupReport.attestLabels) === JSON.stringify(['Off', 'Required']),
      'expected require_attestation buttons ["Off","Required"], got ' +
        JSON.stringify(prefDupReport.attestLabels),
    );

    await page.click('[data-control-tab="gateway"]');
    const idleLabel = page.locator('#body-ctrl-gw-tunables label').filter({ hasText: 'gateway.idle_timeout_s' }).first();
    const idleInput = idleLabel.locator('input[type="number"]');
    await idleInput.waitFor({ state: 'visible', timeout: 15000 });
    assert((await idleInput.inputValue()) === '900', 'expected initial idle_timeout_s 900');

    await idleInput.fill('600');
    await page.waitForSelector('#control-open-diff', { state: 'visible', timeout: 10000 });
    const barText = await page.locator('aside[aria-label="Configuration change controls"]').innerText();
    assert(barText.includes('1 unsaved edit'), 'unsaved bar missing dirty count: ' + barText);
    assert(barText.includes('1 hot-reload'), 'unsaved bar missing hot-reload tier count: ' + barText);

    const dryRunRes = page.waitForResponse(
      (res) => res.url().includes('/admin/control/config') && res.request().method() === 'POST',
      { timeout: 15000 },
    );
    await page.click('#control-open-diff');
    assert((await dryRunRes).status() === 200, 'dry-run diff preview did not return 200');

    const drawer = page.locator('[role="dialog"][aria-labelledby="diff-backup-drawer-title"]');
    await drawer.waitFor({ state: 'visible', timeout: 10000 });
    const diffRow = drawer.locator('table tbody tr').filter({ hasText: 'gateway.idle_timeout_s' }).first();
    await diffRow.waitFor({ state: 'visible', timeout: 10000 });
    const diffRowText = await diffRow.innerText();
    for (const expected of ['gateway.idle_timeout_s', '900', '600', 'hot_reload']) {
      assert(diffRowText.includes(expected), 'dry-run diff row missing ' + expected + ': ' + diffRowText);
    }

    await page.keyboard.press('Escape');
    await drawer.waitFor({ state: 'hidden', timeout: 10000 });

    const applyRes = page.waitForResponse(
      (res) => res.url().includes('/admin/control/config') && res.request().method() === 'POST',
      { timeout: 15000 },
    );
    await page.click('#control-apply-now');
    assert((await applyRes).status() === 200, 'immediate hot-reload apply did not return 200');

    await waitUntil(
      async () => {
        const h = await fetchJson(origin + '/health');
        return h.ok && h.body && h.body.idle_timeout_s === 600;
      },
      10000,
      '/health idle_timeout_s === 600',
    );

    await page.getByRole('button', { name: /Backups & Staged Queue/i }).click();
    await drawer.waitFor({ state: 'visible', timeout: 10000 });
    await drawer.getByRole('tab', { name: /Config Backups/i }).click();
    const newestBackupRow = drawer.locator('table tbody tr').first();
    await newestBackupRow.waitFor({ state: 'visible', timeout: 10000 });
    const pre600Backup = (await newestBackupRow.locator('td').first().innerText()).trim();
    assert(
      /^config\.json\.locaility-bak-/.test(pre600Backup),
      'expected config.json.locaility-bak-* filename, got ' + pre600Backup,
    );
    await page.keyboard.press('Escape');
    await drawer.waitFor({ state: 'hidden', timeout: 10000 });

    // Ensure next config backup gets a distinct second-granularity filename stamp.
    await sleep(1150);

    // 3. WebSocket Live Execution Lock + 409 Guard + Stage-for-Idle Auto-Apply
    const presetLabel = page
      .locator('#body-ctrl-gw-lb-reserves label')
      .filter({ hasText: 'Resource Reserve Preset' })
      .first();
    const holdRes = await fetchJson(origin + '/admin/tasks/e2e-hold-1/hold', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ slots: ['slot1'], local_only: true }),
    });
    assert(holdRes.status === 200, 'failed to acquire e2e-hold-1: ' + JSON.stringify(holdRes.body));

    try {
      // Verify server 409 execution_in_progress guard on immediate LocalHost-locked mutation.
      const conflictRes = await fetchJson(origin + '/admin/control/config', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          dry_run: false,
          mode: 'immediate',
          patch: { 'resources.preset': 'dedicated' },
        }),
      });
      assert(conflictRes.status === 409, 'expected 409 on locked immediate apply, got ' + conflictRes.status);
      assert(
        conflictRes.body?.error?.code === 'execution_in_progress',
        'expected execution_in_progress code: ' + JSON.stringify(conflictRes.body),
      );
      assert(
        Array.isArray(conflictRes.body?.blocking_locks) &&
          conflictRes.body.blocking_locks.some((l) => l.scope === 'local_host'),
        'expected local_host blocking lock in 409 payload',
      );

      // Confirm /dashboard/ws pushed the live ExecutionLock without reloading the page.
      await page.waitForFunction(
        () => document.body.innerText.includes('Locked ('),
        null,
        { timeout: 15000 },
      );

      await presetLabel.locator('select').selectOption('dedicated');

      await page.waitForFunction(
        () => {
          const btn = document.querySelector('#control-apply-now');
          return btn && btn.disabled === true;
        },
        null,
        { timeout: 10000 },
      );
      assert((await presetLabel.innerText()).includes('Locked'), 'preset field missing live LockBadge');
      assert(!(await page.locator('#control-stage-idle').isDisabled()), '#control-stage-idle should be enabled');

      const stageRes = page.waitForResponse(
        (res) => res.url().includes('/admin/control/config') && res.request().method() === 'POST',
        { timeout: 15000 },
      );
      await page.click('#control-stage-idle');
      assert((await stageRes).status() === 202, 'stage-for-idle expected HTTP 202 Accepted');

      await page.waitForFunction(
        () => document.body.innerText.includes('1 staged'),
        null,
        { timeout: 10000 },
      );

      await page.getByRole('button', { name: /1 staged waiting for idle/i }).click();
      await drawer.waitFor({ state: 'visible', timeout: 10000 });
      const drawerStagedText = await drawer.innerText();
      assert(/staged for idle queue \(1\)/i.test(drawerStagedText), 'expected 1 queued staged item: ' + drawerStagedText);
      assert(drawerStagedText.includes('stg-'), 'staged queue missing stg-* item id');
    } finally {
      const relRes = await fetchJson(origin + '/admin/tasks/e2e-hold-1/release', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: '{}',
      });
      assert(relRes.status === 200, 'failed to release e2e-hold-1: ' + JSON.stringify(relRes.body));
    }

    // Confirm staged change automatically drains and applies once hold releases.
    await page.waitForFunction(
      () => {
        const dlg = document.querySelector('[role="dialog"][aria-labelledby="diff-backup-drawer-title"]');
        return dlg && /staged for idle queue \(0\)/i.test(dlg.innerText) && dlg.innerText.includes('Apply 1 config change(s)');
      },
      null,
      { timeout: 15000 },
    );
    await waitUntil(
      async () => {
        const r = await fetchJson(origin + '/admin/resources');
        return r.ok && r.body && r.body.preset === 'dedicated';
      },
      10000,
      '/admin/resources preset === dedicated after staged auto-apply',
    );
    await waitUntil(
      async () => (await presetLabel.locator('select').inputValue()) === 'dedicated',
      10000,
      'Control Panel select auto-refreshed to dedicated without Refresh State',
    );

    // 4. 1-Click Config Backup Rollback (also verify post-drain backup appeared automatically)
    await drawer.getByRole('tab', { name: /Config Backups/i }).click();
    await waitUntil(
      async () => (await drawer.locator('table tbody tr').count()) >= 3,
      10000,
      'Config Backups auto-refreshed with post-staged backup snapshot',
    );
    assert(
      (await drawer.locator('table tbody tr').first().locator('td').first().innerText()).trim() !== pre600Backup,
      'expected newly created backup row above pre600Backup after staged drain',
    );
    const targetBackupRow = drawer.locator('table tbody tr').filter({ hasText: pre600Backup }).first();
    await targetBackupRow.waitFor({ state: 'visible', timeout: 10000 });
    const restoreRes = page.waitForResponse(
      (res) => res.url().includes('/admin/control/backups/restore') && res.request().method() === 'POST',
      { timeout: 15000 },
    );
    await targetBackupRow.getByRole('button', { name: 'Restore Now' }).click();
    assert((await restoreRes).status() === 200, 'backup restore expected HTTP 200');

    await waitUntil(
      async () => {
        const h = await fetchJson(origin + '/health');
        return h.ok && h.body && h.body.idle_timeout_s === 900;
      },
      10000,
      '/health idle_timeout_s restored to 900',
    );
    await page.keyboard.press('Escape');
    await drawer.waitFor({ state: 'hidden', timeout: 10000 });

    // 4b. Collapse full-width regression + new Bandit Router, Discovery Trust, and Hooks/MCP cards
    await page.click('[data-control-tab="preferences"]');
    const setupCard = page.locator('[data-section-id="ctrl-setup-options"]');
    await setupCard.waitFor({ state: 'visible', timeout: 10000 });
    const expandedWidth = await setupCard.evaluate((el) => el.getBoundingClientRect().width);
    assert(expandedWidth > 600, 'expected full desktop width on ctrl-setup-options, got ' + expandedWidth);
    const collapseBtn = setupCard.locator('.card-head button[aria-controls="body-ctrl-setup-options"]');
    await collapseBtn.click();
    assert((await collapseBtn.getAttribute('aria-expanded')) === 'false', 'expected aria-expanded=false when collapsed');
    const collapsedWidth = await setupCard.evaluate((el) => el.getBoundingClientRect().width);
    assert(
      Math.abs(collapsedWidth - expandedWidth) <= 2,
      'collapsed ctrl-setup-options shrunk horizontally from ' + expandedWidth + 'px to ' + collapsedWidth + 'px',
    );
    await collapseBtn.click();
    assert((await collapseBtn.getAttribute('aria-expanded')) === 'true', 'expected aria-expanded=true when expanded');

    await page.click('[data-control-tab="gateway"]');
    await page.locator('[data-section-id="ctrl-gw-router"]').waitFor({ state: 'visible', timeout: 10000 });
    const routerCardText = await page.locator('[data-section-id="ctrl-gw-router"]').innerText();
    assert(
      routerCardText.includes('Cost Profile') &&
        routerCardText.includes('router.discovery.trusted_hf_orgs'),
      'RouterControlCard missing Cost Profile or router.discovery.trusted_hf_orgs: ' + routerCardText,
    );

    await page.click('[data-control-tab="system"]');
    await page.locator('[data-section-id="ctrl-sys-hooks-mcp"]').waitFor({ state: 'visible', timeout: 10000 });
    const hooksMcpText = await page.locator('[data-section-id="ctrl-sys-hooks-mcp"]').innerText();
    for (const expectedPlat of ['gemini', 'generic', 'codex', 'opencode', 'copilot']) {
      assert(
        hooksMcpText.includes(expectedPlat),
        'HooksMcpControlCard missing platform ' + expectedPlat + ': ' + hooksMcpText,
      );
    }

    // 4c. Long UPower device target containment inside UpsStatusCard (/org/freedesktop/UPower/devices/ups_hiddev4)
    const upowerRouteHandler = async (route) => {
      const upstream = await route.fetch();
      const json = await upstream.json();
      json.ups = {
        enabled: true,
        on_battery_active: false,
        reading: {
          state: 'OL',
          battery_pct: 100,
          load_pct: 18,
          runtime_s: 2450,
          wall_w: 142,
          provider: 'upower',
          target: '/org/freedesktop/UPower/devices/ups_hiddev4',
        },
      };
      if (json.config) {
        json.config.ups = {
          ...(json.config.ups || {}),
          enabled: true,
          provider: 'upower',
          unload_on_battery: true,
          on_battery_grace_s: 15,
          low_battery_pct: 25,
        };
      }
      await route.fulfill({ response: upstream, json });
    };
    await page.route('**/admin/energy*', upowerRouteHandler);
    try {
      await page.goto(base + '/energy', { waitUntil: 'domcontentloaded' });
      await page.waitForFunction(
        () =>
          document
            .querySelector('[data-section-id="ups-status"]')
            ?.innerText.includes('/org/freedesktop/UPower/devices/ups_hiddev4'),
        null,
        { timeout: 15000 },
      );
      const upsTileOverflow = await page.evaluate(() => {
        const card = document.querySelector('[data-section-id="ups-status"]');
        if (!card) return ['missing ups-status card'];
        const bad = [];
        for (const tile of card.querySelectorAll('#body-ups-status .grid > div')) {
          if (tile.scrollWidth > tile.clientWidth + 1) {
            bad.push({
              text: tile.textContent.trim(),
              scrollWidth: tile.scrollWidth,
              clientWidth: tile.clientWidth,
            });
          }
        }
        return bad;
      });
      assert(
        upsTileOverflow.length === 0,
        'UpsStatusCard tile overflowed horizontally: ' + JSON.stringify(upsTileOverflow),
      );
    } finally {
      await page.unroute('**/admin/energy*', upowerRouteHandler);
    }

    // 4b. Coding Harnesses 44-CLI Auto-Pool Card + Advisor & Two-Stage Install Modal
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(base + '/control?tab=system', { waitUntil: 'domcontentloaded' });
    const harnessCard = page.locator('#card-ctrl-sys-harnesses');
    await harnessCard.waitFor({ state: 'visible', timeout: 15000 });
    await page.waitForFunction(
      () => {
        const el = document.querySelector('#card-ctrl-sys-harnesses');
        return el && el.innerText.includes('Dynamic Joint Router Mode') && el.innerText.includes('opencode');
      },
      null,
      { timeout: 15000 },
    );

    await page.click('[data-testid="open-harness-advisor"]');
    const advisorDlg = page.locator('[role="dialog"][aria-labelledby="harness-advisor-title"]');
    await advisorDlg.waitFor({ state: 'visible', timeout: 10000 });
    await page.waitForFunction(
      () => {
        const dlg = document.querySelector('[role="dialog"][aria-labelledby="harness-advisor-title"]');
        return dlg && dlg.innerText.includes('Top Pick:');
      },
      null,
      { timeout: 10000 },
    );
    await advisorDlg.getByRole('button', { name: /Two-Stage Install/i }).click();
    await advisorDlg.locator('input[placeholder*="Harness ID"]').fill('aider');
    await advisorDlg.getByRole('button', { name: /Check Prerequisites/i }).click();
    await page.waitForFunction(
      () => {
        const dlg = document.querySelector('[role="dialog"][aria-labelledby="harness-advisor-title"]');
        return dlg && dlg.innerText.includes('Stage 1: Runtime Prerequisites') && dlg.innerText.includes('aider-chat');
      },
      null,
      { timeout: 10000 },
    );
    await advisorDlg.getByRole('button', { name: 'Close' }).click();
    await advisorDlg.waitFor({ state: 'hidden', timeout: 10000 });

    // Unwired harnesses in the isolated E2E state (0 wired) must NOT show active green Auto-Pool toggles!
    const checkedUnwiredToggles = await page.evaluate(() => {
      const toggles = Array.from(document.querySelectorAll('#card-ctrl-sys-harnesses input[data-testid^="auto-pool-toggle-"]'));
      return toggles.filter((el) => el.checked).length;
    });
    assert(
      checkedUnwiredToggles === 0,
      'expected 0 checked Auto-Pool toggles when 0 harnesses are wired to isolated test gateway, got ' + checkedUnwiredToggles,
    );

    // 4c. Default Harness Auto dropdown (pinned at index 0 + tooltip), Split Installed/Available list, Inline PTY Drawer & Secrets Vault
    const harnessSelectInfo = await page.evaluate(() => {
      const sel = document.querySelector('[data-testid="default-harness-select"]');
      if (!sel) return null;
      const first = sel.options[0];
      return {
        title: sel.getAttribute('title') || '',
        firstValue: first ? first.value : '',
        firstText: first ? first.textContent.trim() : '',
      };
    });
    assert(harnessSelectInfo !== null, 'missing [data-testid="default-harness-select"]');
    assert(harnessSelectInfo.firstValue === 'auto', 'Default Harness index 0 must be auto, got ' + harnessSelectInfo.firstValue);
    assert(
      harnessSelectInfo.firstText.toLowerCase().includes('auto') &&
        harnessSelectInfo.firstText.toLowerCase().includes('ideal harness'),
      'Default Harness index 0 label should describe Auto: ' + harnessSelectInfo.firstText,
    );
    assert(
      harnessSelectInfo.title.toLowerCase().includes('ideal harness'),
      'Default Harness select missing Auto tooltip: ' + harnessSelectInfo.title,
    );

    await page.locator('[data-testid="installed-harnesses-section"]').waitFor({ state: 'visible', timeout: 10000 });
    await page.locator('[data-testid="available-harnesses-section"]').waitFor({ state: 'visible', timeout: 10000 });
    const ptyMockHandler = async (route) => {
      const req = route.request();
      if (req.method() === 'POST') {
        let postData = {};
        try {
          postData = JSON.parse(req.postData() || '{}');
        } catch {}
        if (postData.action === 'harness_pty_start' || postData.action === 'harness_pty_status') {
          await route.fulfill({
            status: 200,
            contentType: 'application/json',
            body: JSON.stringify({
              session_id: 'pty-e2e-1',
              harness_id: postData.harness || 'aider',
              stage: 'done',
              status: 'succeeded',
              prompt_state: { kind: 'none' },
              chunks: [{ seq: 1, text: 'Mock PTY installer completed cleanly.\n' }],
              next_seq: 1,
              exit_code: 0,
              wire_action: 'updated',
            }),
          });
          return;
        }
      }
      await route.continue();
    };
    await page.route('**/admin/control/system', ptyMockHandler);
    try {
      const installBtns = page.locator('[data-testid^="install-harness-btn-"]');
      if ((await installBtns.count()) > 0) {
        const firstInstallBtn = installBtns.first();
        await firstInstallBtn.waitFor({ state: 'visible', timeout: 10000 });
        await firstInstallBtn.click();
        const ptyDrawer = page.locator('[data-testid="harness-pty-drawer"]');
        await ptyDrawer.waitFor({ state: 'visible', timeout: 10000 });
        const confirmPrereq = ptyDrawer.locator('[data-testid="confirm-pty-prereqs-btn"]');
        if (await confirmPrereq.isVisible()) {
          await confirmPrereq.click();
        }
        await page.waitForFunction(
          () =>
            document
              .querySelector('[data-testid="harness-pty-drawer"]')
              ?.innerText.includes('Mock PTY installer completed cleanly.'),
          null,
          { timeout: 10000 },
        );
      } else {
        const installedRows = await page.locator('[data-testid="installed-harnesses-section"] tbody tr').count();
        assert(installedRows > 0, 'Expected installed harness rows when 0 uninstalled harnesses remain');
      }
    } finally {
      await page.unroute('**/admin/control/system', ptyMockHandler);
    }

    // Write-only Secrets Vault card
    const secretsCard = page.locator('#card-ctrl-sys-secrets');
    await secretsCard.waitFor({ state: 'visible', timeout: 10000 });
    await secretsCard.locator('[data-testid="secret-name-input"]').fill('TEST_E2E_TOKEN');
    await secretsCard.locator('[data-testid="secret-value-input"]').fill('e2e_secret_val_998877');
    await secretsCard.locator('[data-testid="secret-save-btn"]').click();
    await page.waitForFunction(
      () => document.querySelector('#card-ctrl-sys-secrets')?.innerText.includes('TEST_E2E_TOKEN'),
      null,
      { timeout: 10000 },
    );
    const secretsText = await secretsCard.innerText();
    assert(!secretsText.includes('e2e_secret_val_998877'), 'SecretsVaultCard leaked secret value in DOM');
    await secretsCard.getByRole('button', { name: 'Delete' }).first().click();

    // Default Model Auto dropdown on /control?tab=models
    await page.goto(base + '/control?tab=models', { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('[data-testid="default-model-select"]', { timeout: 15000 });
    const modelSelectInfo = await page.evaluate(() => {
      const sel = document.querySelector('[data-testid="default-model-select"]');
      if (!sel) return null;
      const first = sel.options[0];
      return {
        title: sel.getAttribute('title') || '',
        firstValue: first ? first.value : '',
        firstText: first ? first.textContent.trim() : '',
      };
    });
    assert(modelSelectInfo !== null, 'missing [data-testid="default-model-select"]');
    assert(modelSelectInfo.firstValue === 'auto', 'Default Model index 0 must be auto, got ' + modelSelectInfo.firstValue);
    assert(
      modelSelectInfo.firstText.toLowerCase().includes('auto') &&
        modelSelectInfo.firstText.toLowerCase().includes('ideal model'),
      'Default Model index 0 label should describe Auto: ' + modelSelectInfo.firstText,
    );

    // 5. Zero horizontal overflow across all 6 views at desktop, tablet, and mobile
    for (const [vpLabel, width, height] of VIEWPORTS) {
      await page.setViewportSize({ width, height });
      for (const route of ALL_VIEWS) {
        await page.goto(base + route, { waitUntil: 'domcontentloaded' });
        await page.waitForSelector('main', { timeout: 15000 });
        await page.waitForTimeout(150);
        await assertNoOverflow(page, 'view_' + (route || 'overview') + '_' + vpLabel);
      }
    }
  } finally {
    await fetchJson(origin + '/admin/tasks/e2e-hold-1/release', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: '{}',
    }).catch(() => {});
    await context.close();
  }
}
