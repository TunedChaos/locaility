// dashboard/e2e/dashboard_playwright_upcoming.mjs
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
  let batchDismissCalls = [];
  let retryCalls = [];
  let retryPayloads = [];
  let batchRetryCalls = [];
  let interruptedItems = [
    {
      request_id: 'req-int-1',
      prompt_uuid: '11111111-2222-5333-8444-555555555555',
      retry_count: 0,
      retry_state: 'incomplete',
      retrying: false,
      completed: false,
      replayable: true,
      model: 'qwen4',
      endpoint: '/v1/chat/completions',
      agent: 'crash-agent',
      task: 'task-crash',
      prompt_preview: 'Interrupted prompt preview text',
      prompt: 'FULL INTERRUPTED PROMPT TO COPY',
      status: 'interrupted',
      wait_ms: 9000,
    },
    {
      request_id: 'req-int-2',
      prompt_uuid: '22222222-3333-5444-8555-666666666666',
      retry_count: 1,
      retry_state: 'complete',
      retrying: false,
      completed: true,
      replayable: true,
      retry_output: '{"category":"bug"}',
      model: 'qwen3-coder',
      endpoint: '/v1/chat/completions',
      agent: 'bench-cloud',
      task: 'bench-code-json-escape',
      prompt_preview: 'Completed retried prompt preview',
      prompt: 'FULL COMPLETED RETRIED PROMPT',
      status: 'interrupted',
      wait_ms: 4500,
    },
  ];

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
    const interrupted = phase === 'dismissed' ? [] : interruptedItems;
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

  await page.route('**/admin/queue/dismiss', async (route) => {
    const body = JSON.parse(route.request().postData() || '{}');
    batchDismissCalls.push(body);
    let dismissedIds = [];
    let skipped = 0;
    if (body.all) {
      const keep = [];
      for (const item of interruptedItems) {
        if (item.retrying || item.retry_state === 'retrying') {
          skipped += 1;
          keep.push(item);
        } else {
          dismissedIds.push(item.request_id);
        }
      }
      interruptedItems = keep;
    } else if (Array.isArray(body.request_ids)) {
      const idSet = new Set(body.request_ids);
      interruptedItems = interruptedItems.filter((item) => {
        if (!idSet.has(item.request_id)) return true;
        if (item.retrying || item.retry_state === 'retrying') {
          skipped += 1;
          return true;
        }
        dismissedIds.push(item.request_id);
        return false;
      });
    }
    if (interruptedItems.length === 0) phase = 'dismissed';
    return route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        dismissed: dismissedIds.length,
        request_ids: dismissedIds,
        skipped_retrying: skipped,
      }),
    });
  });

  await page.route('**/admin/queue/*/dismiss', (route) => {
    const reqUrl = route.request().url();
    const m = reqUrl.match(/\/admin\/queue\/([^/]+)\/dismiss/);
    const reqId = m ? decodeURIComponent(m[1]) : '';
    dismissCalls.push(reqId);
    interruptedItems = interruptedItems.filter((i) => i.request_id !== reqId);
    if (interruptedItems.length === 0) phase = 'dismissed';
    return route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ dismissed: true, request_id: reqId }),
    });
  });

  await page.route('**/admin/queue/retry', (route) => {
    const body = JSON.parse(route.request().postData() || '{}');
    batchRetryCalls.push(body);
    const idSet = new Set(body.request_ids || []);
    interruptedItems = interruptedItems.map((i) =>
      idSet.has(i.request_id)
        ? Object.assign({}, i, { retry_state: 'retrying', retrying: true, retry_count: (i.retry_count || 0) + 1 })
        : i
    );
    return route.fulfill({
      status: 202,
      contentType: 'application/json',
      body: JSON.stringify({ retrying: idSet.size, request_ids: Array.from(idSet), skipped: 0 }),
    });
  });

  await page.route('**/admin/queue/*/retry', (route) => {
    const reqUrl = route.request().url();
    const m = reqUrl.match(/\/admin\/queue\/([^/]+)\/retry/);
    const reqId = m ? decodeURIComponent(m[1]) : '';
    const body = JSON.parse(route.request().postData() || '{}');
    retryCalls.push(reqId);
    retryPayloads.push(body);
    interruptedItems = interruptedItems.map((i) =>
      i.request_id === reqId
        ? Object.assign({}, i, {
            model: body.model || i.model,
            retry_state: 'retrying',
            retrying: true,
            retry_count: (i.retry_count || 0) + 1,
          })
        : i
    );
    return route.fulfill({
      status: 202,
      contentType: 'application/json',
      body: JSON.stringify({ retrying: true, request_id: reqId, model: body.model || null }),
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

  // 6. Crash-recovered interrupted 3-state pills, Retry lock, Copy output, and confirmed single + batch Dismiss.
  await page.waitForSelector('.live-int-status-pill[data-retry-state="incomplete"]', { state: 'visible', timeout: 5000 });
  await page.waitForSelector('.live-int-status-pill[data-retry-state="complete"]', { state: 'visible', timeout: 5000 });
  await page.waitForSelector('button.live-int-copy-output[data-req-id="req-int-2"]', { state: 'visible', timeout: 5000 });
  await page.click('button.live-int-copy[data-req-id="req-int-1"]');

  // Expandable Inspect drawer displays full prompt, retry output, and UUID.
  await page.click('button.live-int-inspect[data-req-id="req-int-2"]');
  await page.waitForSelector('.live-int-inspector[data-req-id="req-int-2"]', { state: 'visible', timeout: 5000 });
  const inspectorText = await page.innerText('.live-int-inspector[data-req-id="req-int-2"]');
  assert(
    inspectorText.includes('FULL COMPLETED RETRIED PROMPT') &&
      inspectorText.includes('{"category":"bug"}') &&
      inspectorText.includes('22222222-3333-5444-8555-666666666666'),
    'Inspector did not render full prompt, retry output, and UUID: ' + inspectorText
  );

  // Per-row Dismiss requires inline confirmation (Keep aborts, Confirm dismiss executes).
  await page.click('button.live-int-dismiss[data-req-id="req-int-2"]');
  await page.waitForSelector('button.live-int-keep[data-req-id="req-int-2"]', { state: 'visible', timeout: 5000 });
  await page.click('button.live-int-keep[data-req-id="req-int-2"]');
  assert(dismissCalls.length === 0, 'Keep on per-row dismiss must not call dismiss API');

  // Select model override "auto" and 1-click Retry on incomplete row -> flips to retrying & locks Dismiss/checkbox.
  await page.selectOption('#live-int-model-override', 'auto');
  await page.click('button.live-int-retry[data-req-id="req-int-1"]');
  await page.waitForSelector('.live-int-status-pill[data-retry-state="retrying"]', { state: 'visible', timeout: 5000 });
  assert(retryCalls.length === 1 && retryCalls[0] === 'req-int-1', 'single retry API call mismatch');
  assert(retryPayloads[0] && retryPayloads[0].model === 'auto', 'retry model override was not sent');
  assert(
    await page.locator('button.live-int-dismiss[data-req-id="req-int-1"]').isDisabled(),
    'Dismiss must be disabled while prompt is retrying'
  );
  assert(
    await page.locator('input.live-int-checkbox[data-req-id="req-int-1"]').isDisabled(),
    'Checkbox must be disabled while prompt is retrying'
  );

  // Batch Dismiss All skips the active retrying prompt and dismisses req-int-2 after confirmation.
  await page.click('#live-int-dismiss-all');
  await page.waitForSelector('#live-int-batch-confirm-bar', { state: 'visible', timeout: 5000 });
  assert(
    (await page.innerText('#live-int-batch-confirm-bar')).includes('skipping 1 currently retrying'),
    'Batch confirm bar should note skipped retrying count'
  );
  await page.click('#live-int-batch-confirm');
  await page.waitForFunction(
    () => document.querySelectorAll('li.live-int-item').length === 1,
    null,
    { timeout: 10000 }
  );
  assert(batchDismissCalls.length === 1 && batchDismissCalls[0].all === true, 'batch dismiss all mismatch');

  // Simulate retry completion on req-int-1 -> Copy output appears, Select All + Dismiss Selected removes last row.
  interruptedItems = [
    Object.assign({}, interruptedItems[0], {
      retry_state: 'complete',
      retrying: false,
      completed: true,
      retry_output: 'recovered answer',
    }),
  ];
  await page.evaluate(() => { if (typeof refresh === 'function') refresh(); });
  await page.waitForSelector('button.live-int-copy-output[data-req-id="req-int-1"]', { state: 'visible', timeout: 5000 });
  await page.click('#live-int-select-all');
  await page.waitForSelector('#live-int-dismiss-selected', { state: 'visible', timeout: 5000 });
  await page.click('#live-int-dismiss-selected');
  await page.waitForSelector('#live-int-batch-confirm', { state: 'visible', timeout: 5000 });
  await page.click('#live-int-batch-confirm');
  await page.waitForFunction(
    () => (document.querySelector('#live-upcoming-toggle') || {}).getAttribute('aria-expanded') === 'false',
    null,
    { timeout: 10000 }
  );

  // 7. Zero horizontal overflow at desktop and mobile when populated (with interrupted rows restored).
  interruptedItems = [
    {
      request_id: 'req-int-overflow',
      prompt_uuid: '99999999-aaaa-5bbb-8ccc-dddddddddddd',
      retry_count: 2,
      retry_state: 'incomplete',
      retrying: false,
      completed: false,
      replayable: true,
      model: 'qwen3-coder',
      endpoint: '/v1/chat/completions',
      agent: 'bench-cloud',
      task: 'bench-very-long-task-identifier-for-containment-audit',
      prompt_preview: 'Long interrupted prompt snippet verifying clean flex wrapping and zero overflow',
      prompt: 'FULL INTERRUPTED PROMPT',
      status: 'interrupted',
      wait_ms: 9000,
    },
  ];
  phase = 'populated';
  await page.evaluate(() => { if (typeof refresh === 'function') refresh(); });
  await page.waitForSelector('#live-upcoming-select', { state: 'visible', timeout: 10000 });
  await page.click('button.live-int-inspect[data-req-id="req-int-overflow"]');
  await page.waitForSelector('.live-int-inspector[data-req-id="req-int-overflow"]', { state: 'visible', timeout: 5000 });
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
