// tests/dashboard_playwright_speed.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
// Playwright checks for the Speed benchmarks 2-column scrollable card and
// "Sample data" banner (issue #85).

async function assertSpeedCardContained(page, assert, label) {
  const geom = await page.evaluate(() => {
    const card = document.querySelector('[data-section-id="speed"]');
    const modelsCard = document.querySelector('[data-section-id="models"]');
    const host = document.querySelector('#speed-bench');
    const table = document.querySelector('#speed-bench table');
    if (!card || !host || !table) return null;
    const cardRect = card.getBoundingClientRect();
    const modelsRect = modelsCard ? modelsCard.getBoundingClientRect() : null;
    const hostRect = host.getBoundingClientRect();
    const cs = getComputedStyle(host);
    const thCs = table.querySelector('thead th') ? getComputedStyle(table.querySelector('thead th')) : null;
    return {
      vw: window.innerWidth,
      cardWidth: cardRect.width,
      modelsWidth: modelsRect ? modelsRect.width : 0,
      cardRight: cardRect.right,
      hostRight: hostRect.right,
      hostClientWidth: host.clientWidth,
      hostScrollWidth: host.scrollWidth,
      hostClientHeight: host.clientHeight,
      hostScrollHeight: host.scrollHeight,
      overflowX: cs.overflowX,
      overflowY: cs.overflowY,
      stickyTh: thCs ? thCs.position : '',
    };
  });
  assert(geom, label + ': missing speed card DOM');
  assert(geom.overflowX === 'auto', label + ': expected #speed-bench overflow-x auto, got ' + geom.overflowX);
  assert(geom.overflowY === 'auto', label + ': expected #speed-bench overflow-y auto, got ' + geom.overflowY);
  assert(geom.stickyTh === 'sticky', label + ': expected sticky thead th, got ' + geom.stickyTh);
  assert(geom.hostRight <= geom.cardRight + 1, label + ': #speed-bench bled past card right border: ' + JSON.stringify(geom));
  if (geom.vw >= 1101 && geom.modelsWidth > 0) {
    assert(
      geom.cardWidth >= geom.modelsWidth * 1.8,
      label + ': expected 2-column width on desktop, got ' + JSON.stringify(geom),
    );
    assert(
      geom.hostScrollWidth <= geom.hostClientWidth + 2,
      label + ': 8 columns should fit inside 2-column desktop card without clipping: ' + JSON.stringify(geom),
    );
  }
  return geom;
}

export async function speedBenchCard(browser, sink, url, { assert, newPage, assertNoOverflow }) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  try {
    const measuredRows = [
      { model: 'qwen', hf_repo: 'unsloth/Qwen3.8-27B-GGUF', mode: 'raw', quant: 'Q4_K_M', backend: 'Vulkan', pp_tok_s: 942.1, tg_tok_s: 45.6, ttft_ms: null, measured_at: '2026-12-28T08:00:00Z' },
      { model: 'qwen', hf_repo: 'unsloth/Qwen3.8-27B-GGUF', mode: 'served', quant: 'Q4_K_M', backend: 'Vulkan', pp_tok_s: 711.1, tg_tok_s: 42.5, ttft_ms: 232.3, measured_at: '2026-12-28T08:05:00Z' },
      { model: 'qwen3-0.6b', hf_repo: 'Qwen/Qwen3-0.6B-GGUF', mode: 'raw', quant: 'Q8_0', backend: 'Vulkan', pp_tok_s: 23800.0, tg_tok_s: 614.6, ttft_ms: null, measured_at: '2026-12-28T08:10:00Z' },
      { model: 'qwen3-0.6b', hf_repo: 'Qwen/Qwen3-0.6B-GGUF', mode: 'served', quant: 'Q8_0', backend: 'remote', pp_tok_s: 2700.0, tg_tok_s: 220.6, ttft_ms: 43.2, measured_at: '2026-12-28T08:15:00Z' },
      { model: 'qwen3-coder', hf_repo: 'unsloth/Qwen3-Coder-30B-A3B-GGUF', mode: 'raw', quant: 'UD-Q4_K_XL', backend: 'Vulkan', pp_tok_s: 4000.0, tg_tok_s: 234.9, ttft_ms: null, measured_at: '2026-12-28T08:20:00Z' },
      { model: 'qwen3-coder', hf_repo: 'unsloth/Qwen3-Coder-30B-A3B-GGUF', mode: 'served', quant: 'UD-Q4_K_XL', backend: 'Vulkan', pp_tok_s: 3100.0, tg_tok_s: 198.2, ttft_ms: 58.0, measured_at: '2026-12-28T08:25:00Z' },
      { model: 'qwen4', hf_repo: 'unsloth/Qwen3.5-35B-A3B-GGUF', mode: 'raw', quant: 'UD-IQ4_XS', backend: 'Vulkan', pp_tok_s: 3000.0, tg_tok_s: 143.9, ttft_ms: null, measured_at: '2026-12-28T08:30:00Z' },
      { model: 'qwen4', hf_repo: 'unsloth/Qwen3.5-35B-A3B-GGUF', mode: 'served', quant: 'UD-IQ4_XS', backend: 'Vulkan', pp_tok_s: 1500.0, tg_tok_s: 164.4, ttft_ms: 164.9, measured_at: '2026-12-28T08:35:00Z' },
      { model: 'swift-qwen4', mode: 'raw', quant: 'IQ4_XS', backend: 'Vulkan', pp_tok_s: 3100.0, tg_tok_s: 143.7, ttft_ms: null, measured_at: '2026-12-28T08:40:00Z' },
      { model: 'swift-qwen4', mode: 'served', quant: 'IQ4_XS', backend: 'Vulkan', pp_tok_s: 1400.0, tg_tok_s: 162.3, ttft_ms: 168.4, measured_at: '2026-12-28T08:45:00Z' },
      { model: 'deepseek-r1', mode: 'raw', quant: 'Q4_K_M', backend: 'Vulkan', pp_tok_s: 1850.0, tg_tok_s: 88.4, ttft_ms: null, measured_at: '2026-12-28T08:50:00Z' },
      { model: 'deepseek-r1', mode: 'served', quant: 'Q4_K_M', backend: 'Vulkan', pp_tok_s: 1420.0, tg_tok_s: 79.1, ttft_ms: 195.0, measured_at: '2026-12-28T08:55:00Z' },
    ];
    await page.route('**/admin/bench/speed', (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ source: 'measured', results: measuredRows }),
      }),
    );
    await page.goto(url, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#speed-bench table', { timeout: 15000 });
    const measuredText = await page.textContent('#speed-bench');
    assert(measuredText.includes('qwen4'), 'speed table missing model qwen4');
    assert(measuredText.includes('measured 2026-12-28'), 'speed table missing measured date label');
    const bannerHidden = await page.getAttribute('#sample-data-banner', 'hidden');
    assert(bannerHidden !== null, 'sample banner must stay hidden for measured results');
    await assertNoOverflow(page, 'speed_measured_1440');
    const desktopGeom = await assertSpeedCardContained(page, assert, 'speed_desktop_1440');
    assert(desktopGeom.hostScrollHeight > desktopGeom.hostClientHeight, '12 rows with subtitles should scroll vertically inside max-height');

    await page.setViewportSize({ width: 480, height: 800 });
    await page.waitForTimeout(200);
    await assertNoOverflow(page, 'speed_measured_480');
    const mobileGeom = await assertSpeedCardContained(page, assert, 'speed_mobile_480');
    assert(mobileGeom.hostScrollWidth > mobileGeom.hostClientWidth, 'narrow 480px card should scroll horizontally instead of clipping');
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.waitForTimeout(200);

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
