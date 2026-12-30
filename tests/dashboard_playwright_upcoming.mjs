// tests/dashboard_playwright_upcoming.mjs
// Issues #45 and #46: Upcoming queued prompts dropdown, request_id selection
// stability, inline-confirmed cancel, crash-recovered interrupted prompts, and
// zero-overflow checks across desktop and narrow viewports.

function isWsNoise(msg) {
  return /dashboard\/ws|websocket|web socket|err_connection|net::err_/i.test(String(msg || ''));
}

export async function liveUpcomingCard(browser, sink, url, helpers) {
  const { assert, newPage, assertNoOverflow } = helpers;
  const localSink = { pageerrors: [], consoleErrors: [], http5xx: [] };
  const { context, page } = await newPage(browser, localSink, { width: 1440, height: 900 });
  await page.addInitScript(() => { window.WebSocket = undefined; });

  let phase = 'empty';
  let cancelCalls = [];
  let dismissCalls = [];

  function livePayload() {
    if (phase === 'empty') {
      return { enabled: true, slots: [], upcoming: [], interrupted: [] };
    }
    const baseUpcoming = [
      {
        request_id: 'req-alpha',
        position: 1,
        model: 'qwen4',
        endpoint: '/v1/chat/completions',
        agent: 'coder',
        task: 'task-101',
        step: 1,
        steps_declared: 3,
        prompt_preview: 'First queued preview',
        prompt: 'FULL FIRST QUEUED PROMPT BODY WITH DETAILS',
        status: 'queued',
        wait_ms: 4200,
      },
      {
        request_id: 'req-beta',
        position: 2,
        model: 'qwen',
        endpoint: '/v1/messages',
        agent: 'reviewer',
        task: 'task-202',
        step: 2,
        steps_declared: 4,
        prompt_preview: 'Second queued preview',
        prompt: 'FULL SECOND QUEUED PROMPT BODY FOR REVIEW',
        status: 'queued',
        wait_ms: 1900,
      },
    ];
    const interrupted = phase === 'dismissed'
      ? []
      : [
          {
            request_id: 'req-int-1',
            model: 'qwen4',
            endpoint: '/v1/chat/completions',
            agent: 'crash-agent',
            task: 'task-crash',
            prompt_preview: 'Interrupted prompt preview text',
            prompt: 'FULL INTERRUPTED PROMPT TO COPY',
            status: 'interrupted',
            wait_ms: 9000,
          },
        ];
    if (phase === 'shifted') {
      return {
        enabled: true,
        slots: [],
        upcoming: [Object.assign({}, baseUpcoming[1], { position: 1 })],
        interrupted,
      };
    }
    if (phase === 'cancelled' || phase === 'dismissed') {
      return { enabled: true, slots: [], upcoming: [], interrupted };
    }
    return { enabled: true, slots: [], upcoming: baseUpcoming, interrupted };
  }

  await page.route('**/admin/live**', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(livePayload()),
    })
  );

  await page.route('**/admin/queue/*/cancel', (route) => {
    const reqUrl = route.request().url();
    const m = reqUrl.match(/\/admin\/queue\/([^/]+)\/cancel/);
    const reqId = m ? decodeURIComponent(m[1]) : '';
    cancelCalls.push(reqId);
    phase = 'cancelled';
    return route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ cancelled: true, request_id: reqId }),
    });
  });

  await page.route('**/admin/queue/*/dismiss', (route) => {
    const reqUrl = route.request().url();
    const m = reqUrl.match(/\/admin\/queue\/([^/]+)\/dismiss/);
    const reqId = m ? decodeURIComponent(m[1]) : '';
    dismissCalls.push(reqId);
    phase = 'dismissed';
    return route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ dismissed: true, request_id: reqId }),
    });
  });

  await page.goto(url.replace(/\/+$/, '') + '/live', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#live-upcoming-toggle', { state: 'visible', timeout: 20000 });

  // 1. Empty state auto-collapses to compact "0 queued" bar.
  assert(
    (await page.getAttribute('#live-upcoming-toggle', 'aria-expanded')) === 'false',
    'upcoming panel should auto-collapse when empty'
  );
  assert(
    (await page.innerText('#live-upcoming-toggle')).includes('0 queued'),
    'upcoming empty label should report 0 queued'
  );
  assert((await page.locator('#live-upcoming-select').count()) === 0, 'select must not render while collapsed');

  // 2. Arriving prompts auto-open the panel and populate select + interrupted list.
  phase = 'populated';
  await page.evaluate(() => { if (typeof refresh === 'function') refresh(); });
  await page.waitForSelector('#live-upcoming-select', { state: 'visible', timeout: 10000 });
  assert(
    (await page.getAttribute('#live-upcoming-toggle', 'aria-expanded')) === 'true',
    'upcoming panel should auto-open when prompts arrive'
  );
  assert(
    (await page.locator('#live-upcoming-select').inputValue()) === 'req-alpha',
    'first queued prompt should be selected by default'
  );
  assert(
    (await page.innerText('#live-upcoming-promptbox')).includes('First queued preview'),
    'preview text should show first queued prompt'
  );

  // 3. Expand full prompt and navigate via Next/Prev.
  await page.click('#live-upcoming-expand');
  assert(
    (await page.getAttribute('#live-upcoming-expand', 'aria-expanded')) === 'true',
    'expand toggle did not set aria-expanded=true'
  );
  assert(
    (await page.innerText('#live-upcoming-promptbox')).includes('FULL FIRST QUEUED PROMPT BODY'),
    'full prompt did not render on expand'
  );
  await page.click('#live-upcoming-next');
  assert(
    (await page.locator('#live-upcoming-select').inputValue()) === 'req-beta',
    'Next button did not select req-beta'
  );
  assert(
    (await page.innerText('#live-upcoming-promptbox')).includes('Second queued preview'),
    'selecting req-beta did not update prompt preview'
  );

  // 4. Selection stays pinned to req-beta when req-alpha leaves the queue (shifts to #1).
  phase = 'shifted';
  await page.evaluate(() => { if (typeof refresh === 'function') refresh(); });
  await page.waitForFunction(
    () => {
      const sel = document.querySelector('#live-upcoming-select');
      return sel && sel.options.length === 1 && sel.value === 'req-beta';
    },
    null,
    { timeout: 10000 }
  );

  // 5. Inline-confirmed cancel flow (Keep aborts, Confirm cancel posts to /admin/queue/{id}/cancel).
  await page.click('#live-upcoming-cancel');
  await page.waitForSelector('#live-upcoming-confirm', { state: 'visible', timeout: 5000 });
  await page.click('#live-upcoming-keep');
  await page.waitForSelector('#live-upcoming-cancel', { state: 'visible', timeout: 5000 });
  assert(cancelCalls.length === 0, 'Keep button must not trigger cancel API');

  await page.click('#live-upcoming-cancel');
  await page.waitForSelector('#live-upcoming-confirm', { state: 'visible', timeout: 5000 });
  await page.click('#live-upcoming-confirm');
  await page.waitForFunction(() => !document.querySelector('#live-upcoming-select'), null, { timeout: 10000 });
  assert(cancelCalls.length === 1 && cancelCalls[0] === 'req-beta', 'cancel API call mismatch: ' + cancelCalls.join(','));

  // 6. Crash-recovered interrupted Copy + Dismiss flow.
  await page.waitForSelector('button.live-int-copy', { state: 'visible', timeout: 5000 });
  await page.click('button.live-int-copy');
  await page.waitForSelector('button.live-int-dismiss', { state: 'visible', timeout: 5000 });
  await page.click('button.live-int-dismiss');
  await page.waitForFunction(
    () => (document.querySelector('#live-upcoming-toggle') || {}).getAttribute('aria-expanded') === 'false',
    null,
    { timeout: 10000 }
  );
  assert(dismissCalls.length === 1 && dismissCalls[0] === 'req-int-1', 'dismiss API call mismatch');

  // 7. Zero horizontal overflow at desktop and mobile when populated.
  phase = 'populated';
  await page.evaluate(() => { if (typeof refresh === 'function') refresh(); });
  await page.waitForSelector('#live-upcoming-select', { state: 'visible', timeout: 10000 });
  await assertNoOverflow(page, 'upcoming desktop');
  await page.setViewportSize({ width: 390, height: 844 });
  await page.waitForTimeout(150);
  await assertNoOverflow(page, 'upcoming mobile');

  const realErrors = localSink.consoleErrors.filter((m) => !isWsNoise(m));
  if (localSink.pageerrors.length) sink.pageerrors.push(...localSink.pageerrors);
  if (realErrors.length) sink.consoleErrors.push(...realErrors);
  if (localSink.http5xx.length) sink.http5xx.push(...localSink.http5xx);
  await context.close();
}
