// dashboard/e2e/dashboard_playwright_licenses.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
// Licenses & Attributions modal and live footer attribution Playwright E2E suite.

export async function licensesModalAndOverflowSuite(browser, sink, base, helpers) {
  for (const vp of [{ width: 1440, height: 900 }, { width: 375, height: 812 }]) {
    const { context, page } = await helpers.newPage(browser, sink, vp);
    await page.goto(base, { waitUntil: 'domcontentloaded' });
    await helpers.waitGatewayConnected(page);
    await page.waitForSelector('[data-testid="open-licenses-modal"]', { state: 'visible', timeout: 15000 });
    await helpers.assertNoOverflow(page, `footer_closed_${vp.width}`);
    await page.click('[data-testid="open-licenses-modal"]');
    await page.waitForSelector('[data-testid="licenses-modal"]', { state: 'visible', timeout: 15000 });
    await helpers.assertNoOverflow(page, `licenses_overview_${vp.width}`);
    await helpers.clickButtonByText(page, '[data-testid="licenses-modal"] button', 'Datasets & Feeds');
    await page.waitForFunction(
      () => document.body.innerText.includes('RyanAlberts/best-of-Agent-Harnesses'),
      null,
      { timeout: 10000 }
    );
    await helpers.assertNoOverflow(page, `licenses_datasets_${vp.width}`);
    await helpers.clickButtonByText(page, '[data-testid="licenses-modal"] button', 'Models & Harnesses');
    await helpers.assertNoOverflow(page, `licenses_models_${vp.width}`);
    await helpers.clickButtonByText(page, '[data-testid="licenses-modal"] button', 'Compiled Notices');
    await page.waitForFunction(
      () => document.body.innerText.includes('SQLite'),
      null,
      { timeout: 10000 }
    );
    await helpers.assertNoOverflow(page, `licenses_compiled_${vp.width}`);
    await page.click('[data-testid="licenses-modal-close"]');
    await page.waitForSelector('[data-testid="licenses-modal"]', { state: 'hidden', timeout: 10000 });
    if (vp.width === 1440) {
      const addRes = await page.evaluate(async () => {
        const r = await fetch('/admin/control/config', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            patch: {
              models: {
                'llama-3.3-live-footer': {
                  url: 'http://127.0.0.1:19999/v1',
                  source: 'meta-llama/Llama-3.3-8B-Instruct',
                },
              },
            },
            apply_mode: 'apply',
            dry_run: false,
          }),
        });
        return { status: r.status, body: await r.text() };
      });
      helpers.assert(addRes.status === 200, 'add llama-3.3-live-footer failed: ' + addRes.body);
      await page.waitForFunction(
        () =>
          Array.from(document.querySelectorAll('[data-testid="footer-required-attribution"]')).some((el) =>
            (el.textContent || '').includes('Built with Llama')
          ),
        null,
        { timeout: 15000 }
      );
      await helpers.assertNoOverflow(page, 'footer_live_llama_added');

      const rmRes = await page.evaluate(async () => {
        const r = await fetch('/admin/control/models', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            action: 'remove',
            name: 'llama-3.3-live-footer',
            apply_mode: 'apply',
            dry_run: false,
          }),
        });
        return { status: r.status, body: await r.text() };
      });
      helpers.assert(rmRes.status === 200, 'remove llama-3.3-live-footer failed: ' + rmRes.body);
      await page.waitForFunction(
        () =>
          !Array.from(document.querySelectorAll('[data-testid="footer-required-attribution"]')).some((el) =>
            (el.textContent || '').includes('Built with Llama')
          ),
        null,
        { timeout: 15000 }
      );
    }
    await context.close();
  }
}
