// tests/dashboard_playwright_speed.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
// Playwright checks for the Speed benchmarks card and "Sample data" banner (issue #85).

export async function speedBenchCard(browser, sink, url, { assert, newPage, assertNoOverflow }) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  try {
    await page.route('**/admin/bench/speed', (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          source: 'measured',
          results: [
            {
              model: 'qwen4',
              mode: 'served',
              quant: 'IQ4_XS',
              backend: 'Vulkan',
              pp_tok_s: 2400.5,
              tg_tok_s: 152.3,
              ttft_ms: 18.2,
              measured_at: '2026-12-26T08:00:00Z',
            },
          ],
        }),
      }),
    );
    await page.goto(url, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#speed-bench table', { timeout: 15000 });
    const measuredText = await page.textContent('#speed-bench');
    assert(measuredText.includes('qwen4'), 'speed table missing model qwen4');
    assert(measuredText.includes('measured 2026-12-26'), 'speed table missing measured date label');
    const bannerHidden = await page.getAttribute('#sample-data-banner', 'hidden');
    assert(bannerHidden !== null, 'sample banner must stay hidden for measured results');
    await assertNoOverflow(page, 'speed_measured');

    await page.unroute('**/admin/bench/speed');
    await page.route('**/admin/bench/speed', (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          source: 'sample',
          results: [
            {
              model: 'coder-35b-moe',
              mode: 'raw',
              quant: 'Q4_K_M',
              backend: 'Vulkan',
              pp_tok_s: 2899.0,
              tg_tok_s: 94.8,
              ttft_ms: null,
              measured_at: '2026-12-26T00:00:00Z',
            },
          ],
        }),
      }),
    );
    await page.evaluate(() => fetchSpeedBench());
    await page.waitForSelector('#sample-data-banner:not([hidden])', { timeout: 10000 });
    const bannerText = await page.textContent('#sample-data-banner');
    assert(bannerText.includes('Sample data'), 'sample banner must show Sample data');
    const sampleText = await page.textContent('#speed-bench');
    assert(sampleText.includes('Sample data'), 'sample table row must show Sample data pill');
    await assertNoOverflow(page, 'speed_sample');
  } finally {
    await context.close();
  }
}
