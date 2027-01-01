// dashboard/e2e/dashboard_playwright.mjs
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { controlAndEnergySuite } from './dashboard_playwright_control.mjs';
import { assertSingleMachineHostScopesHidden, multinodeCards } from './dashboard_playwright_multinode.mjs';
import { placementDeviceCards } from './dashboard_playwright_placement.mjs';
import { remoteControlSuite } from './dashboard_playwright_remote_control.mjs';
import { responsiveNavigationSuite } from './dashboard_playwright_navigation.mjs';
import { scorecardsSuite } from './dashboard_playwright_scorecards.mjs';
import { speedBenchCard } from './dashboard_playwright_speed.mjs';
import { liveUpcomingCard } from './dashboard_playwright_upcoming.mjs';

const require = createRequire(import.meta.url);
const HOME = os.homedir();
const RANGE_IDS = ['1m', '5m', '15m', '30m', '1h', '24h', '7d', '30d'];
const KNOWN_OVERVIEW_SELECTORS = [
  'header a[href]',
  '[data-testid="mobile-nav-toggle"]',
  '[data-testid="quick-jump-trigger"]',
  '[data-testid="theme-picker"]',
  '[data-testid="token-toggle"]',
  '#token',
  '#save',
  'nav[aria-label="Dashboard sections"] a[href]',
  '[data-testid="page-sections-bar"] button',
  '[data-testid="back-to-top"]',
  '[data-testid="open-licenses-modal"]',
  '.card-head a[href]',
  '.card-head button[aria-controls]',
  'button.node-live-jump',
  '[data-testid^="node-uuid-"]',
  '[data-testid^="slot-uuid-"]',
  'button.mon-event',
  'button.mon-latest',
  '#ranges button',
  '#rangepop summary',
  '#rangeopts input',
];

function parseArgs(argv) {
  const out = { url: '', authUrl: '', token: '' };
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === '--url') out.url = argv[++i] || '';
    else if (a === '--auth-url') out.authUrl = argv[++i] || '';
    else if (a === '--token') out.token = argv[++i] || '';
    else if (a.startsWith('--url=')) out.url = a.slice(6);
    else if (a.startsWith('--auth-url=')) out.authUrl = a.slice(11);
    else if (a.startsWith('--token=')) out.token = a.slice(8);
  }
  return out;
}

function assert(cond, msg) {
  if (!cond) throw new Error(msg);
}

function resolvePlaywrightModule() {
  if (process.env.PLAYWRIGHT_MODULE) {
    try {
      return require.resolve(process.env.PLAYWRIGHT_MODULE);
    } catch (err) {
      console.error('PLAYWRIGHT_MODULE unresolvable: ' + err.message);
      return null;
    }
  }
  for (const name of ['playwright', 'playwright-core']) {
    try {
      return require.resolve(name);
    } catch {
      continue;
    }
  }
  const root = path.join(HOME, '.npm', '_npx');
  if (!fs.existsSync(root)) return null;
  for (const entry of fs.readdirSync(root)) {
    const nm = path.join(root, entry, 'node_modules');
    if (!fs.existsSync(nm)) continue;
    for (const name of ['playwright', 'playwright-core']) {
      if (!fs.existsSync(path.join(nm, name))) continue;
      try {
        return require.resolve(name, { paths: [nm] });
      } catch {
        continue;
      }
    }
  }
  return null;
}

function scanExecutables(dir, depth) {
  const found = [];
  if (depth <= 0) return found;
  let entries = [];
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return found;
  }
  for (const entry of entries) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) found.push(...scanExecutables(full, depth - 1));
    else if (entry.name === 'chrome' || entry.name === 'headless_shell') found.push(full);
  }
  return found;
}

function resolveChromium(pw) {
  if (process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE) {
    assert(fs.existsSync(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE), 'PLAYWRIGHT_CHROMIUM_EXECUTABLE missing');
    return process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
  }
  try {
    const built = pw.chromium.executablePath();
    if (built && fs.existsSync(built)) return built;
  } catch {
    // ignore missing default playwright browser binary
  }
  const root = path.join(HOME, '.cache', 'ms-playwright');
  if (fs.existsSync(root)) {
    const cands = [];
    for (const entry of fs.readdirSync(root)) {
      if (!/^(chromium|chromium-browser|chromium_headless_shell)-/.test(entry)) continue;
      cands.push(...scanExecutables(path.join(root, entry), 3));
    }
    const newest = cands
      .filter((c) => fs.existsSync(c))
      .sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs)[0];
    if (newest) return newest;
  }
  for (const sys of ['/usr/bin/google-chrome-stable', '/usr/bin/google-chrome', '/usr/bin/chromium', '/usr/bin/chromium-browser']) {
    if (fs.existsSync(sys)) return sys;
  }
  return null;
}

function trackPage(page, sink) {
  page.on('pageerror', (err) => sink.pageerrors.push(String((err && err.message) || err)));
  page.on('console', (msg) => {
    if (msg.type() !== 'error') return;
    const url = msg.location && msg.location().url ? msg.location().url : '';
    const loc = url ? ' [' + url + ']' : '';
    sink.consoleErrors.push(msg.text() + loc);
  });
  page.on('response', (res) => {
    if (res.status() >= 500) {
      sink.http5xx.push(res.status() + ' ' + res.url());
    } else if (res.status() >= 400) {
      if (!sink.http4xx) sink.http4xx = [];
      sink.http4xx.push(res.status() + ' ' + res.url());
    }
  });
}

function assertNoErrors(sink, label) {
  assert(sink.pageerrors.length === 0, label + ' pageerrors: ' + sink.pageerrors.join(' | '));
  const extra4xx = sink.http4xx && sink.http4xx.length ? ' (4xx: ' + sink.http4xx.join(', ') + ')' : '';
  assert(sink.consoleErrors.length === 0, label + ' console errors: ' + sink.consoleErrors.join(' | ') + extra4xx);
  assert(sink.http5xx.length === 0, label + ' http 5xx: ' + sink.http5xx.join(' | '));
}

async function assertNoOverflow(page, label) {
  const box = await page.evaluate(() => ({ sw: document.documentElement.scrollWidth, iw: window.innerWidth }));
  assert(box.sw <= box.iw, label + ' horizontal overflow: ' + JSON.stringify(box));
}

async function newPage(browser, sink, size) {
  const context = await browser.newContext({ viewport: size || { width: 1440, height: 900 } });
  const page = await context.newPage();
  trackPage(page, sink);
  return { context, page };
}

async function waitGatewayConnected(page) {
  await page.waitForFunction(
    () => {
      const el = document.querySelector('#status');
      if (!el) return false;
      const title = el.getAttribute('title') || '';
      const text = el.textContent || '';
      return title.includes('(ok)') || /WS Live|Polling/.test(text);
    },
    null,
    { timeout: 20000 },
  );
}

async function clickAndAwait(page, match, action) {
  const pending = page
    .waitForResponse((res) => match(res.url()) && res.status() === 200, { timeout: 10000 })
    .catch(() => null);
  await action();
  return pending;
}

async function buttonIndexByText(page, selector, text) {
  const labels = await page.$$eval(selector, (els) => els.map((el) => el.textContent.trim()));
  return labels.indexOf(text);
}

async function clickButtonByText(page, selector, text, opts) {
  const idx = await buttonIndexByText(page, selector, text);
  assert(idx >= 0, 'button not found: ' + selector + ' ' + text);
  await page.locator(selector).nth(idx).click(opts || {});
}

async function pressedStates(page, selector) {
  return page.$$eval(selector, (els) =>
    els.map((el) => ({ text: el.textContent.trim(), pressed: el.getAttribute('aria-pressed') })),
  );
}

async function checkboxLabels(page) {
  return page.$$eval('#rangeopts input[type=checkbox]', (els) =>
    els.map((el) => ({
      text: ((el.closest('label') || el.parentElement || el).textContent || '').trim(),
      checked: !!el.checked,
    })),
  );
}

async function sectionState(page, id) {
  return page.evaluate((sid) => {
    const sec = document.querySelector('[data-section-id="' + sid + '"]');
    if (!sec) return null;
    const btn = sec.querySelector(':scope > .card-head button[aria-controls]');
    const body = sec.querySelector(':scope > .card-body');
    if (!btn || !body) return null;
    const bodyRect = body.getBoundingClientRect();
    return {
      expanded: btn.getAttribute('aria-expanded'),
      label: (btn.querySelector('.collapse-label') || {}).textContent || '',
      controls: btn.getAttribute('aria-controls'),
      display: getComputedStyle(body).display,
      bodyHeight: Math.round(bodyRect.height),
      height: Math.round(sec.getBoundingClientRect().height),
      collapsed: sec.classList.contains('collapsed'),
    };
  }, id);
}

async function collapseToggle(page, id) {
  const sel = '[data-section-id="' + id + '"] > .card-head button[aria-controls]';
  await page.locator(sel).first().click();
}

async function runSuite(name, browser, sink, fn) {
  try {
    await fn();
  } catch (err) {
    console.error('FAIL: ' + name);
    console.error(err && err.stack ? err.stack : String(err));
    await browser.close().catch(() => {});
    process.exit(1);
  }
  assertNoErrors(sink, name);
  console.log('PASS: ' + name);
}

async function initialRenderAndNavigation(browser, sink, url) {
  const base = url.replace(/\/+$/, '');
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(base, { waitUntil: 'domcontentloaded' });
  await waitGatewayConnected(page);
  await page.waitForFunction(() => document.querySelectorAll('#ranges button').length >= 8, null, { timeout: 20000 });
  await assertNoOverflow(page, '1440x900');

  const unknown = await page.evaluate((sels) => {
    const visible = (el) => {
      const cs = getComputedStyle(el);
      if (cs.display === 'none' || cs.visibility === 'hidden') return false;
      if (el.offsetParent === null && cs.position !== 'fixed') return false;
      return true;
    };
    const nodes = Array.from(document.querySelectorAll('a[href], button, summary, select, input'));
    const out = [];
    for (const el of nodes) {
      if (!visible(el)) continue;
      const ok = sels.some((s) => {
        try {
          return el.matches(s);
        } catch {
          return false;
        }
      });
      if (ok) continue;
      out.push(el.tagName.toLowerCase() + '#' + (el.id || '') + '.' + (el.className || '') + ' ' + (el.textContent || '').trim().slice(0, 30));
    }
    return out;
  }, KNOWN_OVERVIEW_SELECTORS);
  assert(unknown.length === 0, 'unknown clickable elements on Overview: ' + unknown.join(' | '));

  const bad = await page.$$eval('.card-head button[aria-controls]', (btns) =>
    btns.filter((b) => !document.getElementById(b.getAttribute('aria-controls') || '')).map((b) => b.getAttribute('aria-controls')),
  );
  assert(bad.length === 0, 'collapse aria-controls missing targets: ' + bad.join(', '));

  // Verify DaisyUI theme switching and localStorage persistence.
  await page.selectOption('[data-testid="theme-picker"]', 'dracula');
  assert(
    (await page.evaluate(() => document.documentElement.getAttribute('data-theme'))) === 'dracula',
    'data-theme did not update to dracula',
  );
  assert(
    (await page.evaluate(() => localStorage.getItem('locaility.dashboard.theme'))) === 'dracula',
    'locaility.dashboard.theme did not persist dracula',
  );
  await page.reload({ waitUntil: 'domcontentloaded' });
  await waitGatewayConnected(page);
  assert(
    (await page.evaluate(() => document.documentElement.getAttribute('data-theme'))) === 'dracula',
    'dracula theme did not restore on reload',
  );
  await page.selectOption('[data-testid="theme-picker"]', 'locaility-dark');

  // Verify multi-view navigation across all 7 routes via AppNav (including API Reference).
  const navRoutes = [
    ['Live & Queue', '/dashboard/live', '[data-section-id="live"]'],
    ['Nodes & Slots', '/dashboard/nodes', '[data-section-id="nodes"]'],
    ['Models & Profiles', '/dashboard/models', '[data-section-id="speed"]'],
    ['Energy & UPS', '/dashboard/energy', '[data-section-id="energy"]'],
    ['Control Panel', '/dashboard/control', '[role="tablist"][aria-label="Control Panel domains"]'],
    ['API Reference', '/dashboard/api', '[data-testid="api-reference-page"]'],
    ['Overview', '/dashboard', '[data-section-id="health"]'],
  ];
  for (const [label, expectedPath, landmark] of navRoutes) {
    await page.locator('nav[aria-label="Dashboard sections"] a').filter({ hasText: label }).first().click();
    await page.waitForSelector(landmark, { timeout: 15000 });
    const pathname = await page.evaluate(() => window.location.pathname.replace(/\/+$/, ''));
    assert(pathname === expectedPath, 'nav ' + label + ' expected ' + expectedPath + ', got ' + pathname);
    await assertNoOverflow(page, 'nav_' + label);
    if (expectedPath === '/dashboard/api') {
      await page.waitForSelector('[data-testid="api-llms-txt-link"]', { state: 'visible', timeout: 10000 });
      await page.waitForSelector('[data-testid="api-copy-llms-txt"]', { state: 'visible', timeout: 10000 });
      await page.waitForSelector('[data-testid="api-openapi-link"]', { state: 'visible', timeout: 10000 });
      const llmsHead = await page.evaluate(async () => {
        const r = await fetch('/llms.txt');
        const txt = await r.text();
        return { status: r.status, startsOk: txt.startsWith('# LocAIlity Gateway HTTP API') };
      });
      assert(llmsHead.status === 200 && llmsHead.startsOk, '/llms.txt check failed: ' + JSON.stringify(llmsHead));
    }
  }

  await assertSingleMachineHostScopesHidden(page, assert, base);
  await context.close();
}

async function collapsePersist(browser, sink, url) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await waitGatewayConnected(page);
  await page.waitForSelector('[data-section-id="models"]', { timeout: 20000 });
  const ids = await page.$$eval('[data-section-id]', (els) => els.map((e) => e.getAttribute('data-section-id')));
  assert(ids.length >= 10, 'expected >=10 sections on Overview, saw ' + ids.length);
  for (const id of ids) {
    const before = await sectionState(page, id);
    assert(before, 'section missing contract: ' + id);
    assert(before.expanded === 'true', id + ' initial aria-expanded');
    assert(before.display !== 'none', id + ' initial body hidden');
    assert(before.bodyHeight > 0, id + ' initial body height not positive');
    await collapseToggle(page, id);
    const after = await sectionState(page, id);
    assert(after.expanded === 'false', id + ' collapsed aria-expanded');
    assert(after.label.trim() === 'Expand', id + ' collapse label after collapse');
    assert(after.collapsed, id + ' missing collapsed class');
    assert(after.display === 'none', id + ' body still visible');
    assert(after.bodyHeight === 0, id + ' collapsed body still has height');
    assert(after.height < before.height, id + ' height did not shrink (' + before.height + ' -> ' + after.height + ')');
    await collapseToggle(page, id);
    const back = await sectionState(page, id);
    assert(back.expanded === 'true', id + ' re-expand aria-expanded');
    assert(back.label.trim() === 'Collapse', id + ' re-expand label wrong');
    assert(back.display !== 'none', id + ' re-expand body hidden');
    assert(back.bodyHeight > 0, id + ' re-expand body height zero');
    assert(back.height > after.height, id + ' height did not grow back');
  }
  for (const id of ['health', 'monitor', 'history']) await collapseToggle(page, id);
  const rawStored = await page.evaluate(() => localStorage.getItem('locaility.dashboard.collapsed'));
  assert(rawStored && rawStored.includes('"monitor":true'), 'locaility.dashboard.collapsed missing monitor: ' + rawStored);
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('[data-section-id]', { timeout: 20000 });
  for (const id of ['health', 'monitor', 'history']) {
    const st = await sectionState(page, id);
    assert(st && st.display === 'none' && st.expanded === 'false', id + ' not persisted collapsed');
    await collapseToggle(page, id);
  }
  await context.close();
}

async function historyRanges(browser, sink, url) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#ranges button', { timeout: 20000 });
  for (const r of RANGE_IDS) {
    const res = await clickAndAwait(page, (u) => u.includes('/admin/history') && u.includes('range=' + encodeURIComponent(r)), () =>
      clickButtonByText(page, '#ranges button', r),
    );
    if (res) assert(res.status() === 200, 'history range ' + r + ' status ' + res.status());
    const states = await pressedStates(page, '#ranges button');
    const mine = states.find((s) => s.text === r);
    assert(mine && mine.pressed === 'true', 'range ' + r + ' not pressed');
    for (const s of states) {
      if (s.text === r) continue;
      assert(s.pressed === 'false', 'sibling ' + s.text + ' still pressed');
    }
    const stored = await page.evaluate(() => localStorage.getItem('locaility_dash_range'));
    assert(stored === r, 'locaility_dash_range is ' + stored);
  }
  await clickButtonByText(page, '#ranges button', '24h');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#ranges button', { timeout: 20000 });
  await page.waitForSelector('#usage .v', { timeout: 20000 });
  const after = await pressedStates(page, '#ranges button');
  assert(after.find((s) => s.text === '24h').pressed === 'true', '24h not persisted after reload');
  await page.click('#rangepop > summary');
  assert(await page.$eval('#rangepop', (el) => el.open === true), 'popover did not open');
  const uncheck = async (label) => {
    const boxes = await checkboxLabels(page);
    const idx = boxes.findIndex((b) => b.text === label);
    assert(idx >= 0, 'checkbox missing: ' + label);
    await page.locator('#rangeopts input[type=checkbox]').nth(idx).uncheck();
  };
  const check = async (label) => {
    const boxes = await checkboxLabels(page);
    const idx = boxes.findIndex((b) => b.text === label);
    assert(idx >= 0, 'checkbox missing: ' + label);
    await page.locator('#rangeopts input[type=checkbox]').nth(idx).check();
  };
  await uncheck('1m');
  assert((await pressedStates(page, '#ranges button')).find((s) => s.text === '1m') === undefined, '1m button still visible');
  await uncheck('24h');
  const repressed = (await pressedStates(page, '#ranges button')).filter((s) => s.pressed === 'true');
  assert(repressed.length >= 1, 'no fallback range pressed after hiding active range');
  for (let i = 0; i < 12; i += 1) {
    const boxes = await checkboxLabels(page);
    if (boxes.filter((b) => b.checked).length <= 1) break;
    const next = boxes.find((b) => b.checked);
    if (!next) break;
    await uncheck(next.text);
  }
  const last = (await checkboxLabels(page)).filter((b) => b.checked);
  assert(last.length === 1, 'expected one checkbox left, saw ' + last.length);
  const lastIdx = (await checkboxLabels(page)).findIndex((b) => b.text === last[0].text);
  await page.locator('#rangeopts input[type=checkbox]').nth(lastIdx).click();
  const still = (await checkboxLabels(page)).find((b) => b.text === last[0].text);
  assert(still && still.checked, 'last checkbox could be unchecked');
  for (const b of await checkboxLabels(page)) {
    if (b.checked) continue;
    await check(b.text);
  }
  assert((await page.$$eval('#ranges button', (els) => els.length)) === 8, 'buttons not restored to 8');
  await page.click('#rangepop > summary');
  assert(await page.$eval('#rangepop', (el) => el.open === false), 'popover did not close');
  await context.close();
}

async function nodesDiscover(browser, sink, url) {
  const base = url.replace(/\/+$/, '');
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(base + '/nodes', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#nodes-discover', { timeout: 20000 });
  const res = await clickAndAwait(page, (u) => u.includes('/admin/nodes/discover'), () => page.click('#nodes-discover'));
  assert(res, 'no POST /admin/nodes/discover response');
  assert(res.status() === 200, 'discover status ' + res.status());
  await page.waitForFunction(() => !document.querySelector('#nodes-discover').disabled, null, { timeout: 20000 });
  const msg = await page.$eval('#nodes-discover-msg', (el) => el.textContent.trim());
  assert(/added \d+, overridden \d+/.test(msg), 'unexpected discover message: ' + msg);
  await page.waitForSelector('.node-host', { timeout: 10000 });
  const hostText = await page.$eval('.node-host', (el) => el.textContent.replace(/\s+/g, ' ').trim());
  assert(!/slot1,\s*slot2\s+slots:\s*slot1,\s*slot2/.test(hostText), 'duplicate slot list in node host strip: ' + hostText);
  await context.close();
}

async function monitorButtons(browser, sink, url) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('button.mon-event', { state: 'visible', timeout: 25000 });
  const res = await clickAndAwait(page, (u) => u.includes('/admin/monitor') && u.includes('around='), () =>
    page.locator('button.mon-event').first().click(),
  );
  assert(res, 'no monitor forensics request');
  assert(res.status() === 200, 'monitor around status ' + res.status());
  await page.waitForSelector('button.mon-latest', { state: 'visible', timeout: 10000 });
  const follow = await clickAndAwait(page, (u) => u.includes('/admin/monitor') && !u.includes('around='), () =>
    page.locator('button.mon-latest').first().click(),
  );
  assert(follow && follow.status() === 200, 'follow latest request failed');
  await page.waitForSelector('button.mon-latest', { state: 'detached', timeout: 10000 });
  await context.close();
}

async function liveCard(browser, _sink, url) {
  const base = url.replace(/\/+$/, '');
  const sink2 = { pageerrors: [], consoleErrors: [], http5xx: [] };
  const { context, page } = await newPage(browser, sink2, { width: 1440, height: 900 });
  await page.addInitScript(() => {
    window.WebSocket = undefined;
  });
  await page.route('**/admin/live**', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        enabled: true,
        slots: [
          {
            slot: 'slot1',
            model: 'demo',
            node: 'local',
            phase: 'generating',
            elapsed_ms: 1500,
            tok_per_s: 42.5,
            prompt_preview: 'Short latest msg',
            prompt: 'FULL PROMPT LINE 1\nFULL PROMPT LINE 2\nFULL PROMPT DETAIL',
            output: Array.from({ length: 80 }, (_, i) => 'output line ' + (i + 1)).join('\n'),
            done: false,
          },
        ],
      }),
    }),
  );
  await page.goto(base + '/live', { waitUntil: 'domcontentloaded' });
  await page.waitForFunction(() => document.querySelector('.live-col') && document.querySelector('.live-expand'), null, { timeout: 20000 });
  await page.waitForFunction(() => (document.querySelector('.live-prompt') || {}).textContent.includes('Short latest msg'), null, { timeout: 20000 });
  await page.click('.live-expand');
  assert((await page.getAttribute('.live-expand', 'aria-expanded')) === 'true', 'live-expand not expanded');
  assert((await page.innerText('.live-expand')).trim() === 'Show latest message', 'live-expand label wrong when expanded');
  await page.waitForFunction(() => (document.querySelector('.live-prompt') || {}).textContent.includes('FULL PROMPT DETAIL'), null, { timeout: 10000 });
  await page.click('.live-expand');
  assert((await page.getAttribute('.live-expand', 'aria-expanded')) === 'false', 'live-expand not collapsed');
  assert((await page.innerText('.live-expand')).trim() === 'Show full prompt', 'live-expand label wrong when collapsed');
  await page.evaluate(() => {
    const el = document.querySelector('.live-output');
    el.scrollTop = 0;
    el.dispatchEvent(new Event('scroll'));
  });
  const outJump = page.locator('.live-pane').nth(1).locator('.live-jump');
  await outJump.waitFor({ state: 'visible', timeout: 10000 });
  await outJump.click();
  await page.waitForFunction(
    () => {
      const el = document.querySelector('.live-output');
      return el.scrollHeight - el.scrollTop - el.clientHeight < 80;
    },
    null,
    { timeout: 10000 },
  );
  await outJump.waitFor({ state: 'hidden', timeout: 10000 });

  // Clicking "Live feed" on Nodes navigates to /dashboard/live filtered to that node.
  await page.goto(base + '/nodes', { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.node-live-jump[data-live-node="local"]', { timeout: 15000 });
  await page.click('.node-live-jump[data-live-node="local"]');
  await page.waitForSelector('[data-section-id="live"] .live-col[data-slot="slot1"]', { timeout: 10000 });

  const unexpectedConsole = sink2.consoleErrors.filter((m) => !/websocket/i.test(m));
  assert(sink2.pageerrors.length === 0, 'live_card_buttons pageerrors: ' + sink2.pageerrors.join(' | '));
  assert(unexpectedConsole.length === 0, 'live_card_buttons console errors: ' + unexpectedConsole.join(' | '));
  assert(sink2.http5xx.length === 0, 'live_card_buttons http 5xx: ' + sink2.http5xx.join(' | '));
  await context.close();
}

async function adminTokenAuth(browser, _sink, opts) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  const authSink = { pageerrors: [], consoleErrors: [], http5xx: [] };
  trackPage(page, authSink);
  const slots401 = page.waitForResponse((res) => res.url().includes('/admin/slots') && res.status() === 401, { timeout: 25000 }).catch(() => null);
  await page.goto(opts.authUrl, { waitUntil: 'domcontentloaded' });
  const unauth = await slots401;
  assert(unauth, 'no unauthenticated /admin/slots 401 observed');
  assert(authSink.pageerrors.length === 0, 'admin_token_auth_unauth pageerrors: ' + authSink.pageerrors.join(' | '));
  assert(authSink.http5xx.length === 0, 'admin_token_auth_unauth http 5xx: ' + authSink.http5xx.join(' | '));
  const nonAuthConsole = authSink.consoleErrors.filter((m) => !/401|Unauthorized|WebSocket/i.test(m));
  assert(nonAuthConsole.length === 0, 'admin_token_auth_unauth console errors: ' + nonAuthConsole.join(' | '));

  // Token dialog auto-opens on 401 authRequired.
  await page.waitForSelector('#token', { state: 'visible', timeout: 20000 });
  await page.fill('#token', opts.token);
  const okAfterSave = page.waitForResponse((res) => res.url().includes('/admin/slots') && res.status() === 200, { timeout: 25000 });
  await page.click('#save');
  await okAfterSave;
  await waitGatewayConnected(page);
  assert((await page.evaluate(() => localStorage.getItem('locaility_admin_token'))) === opts.token, 'admin token not stored');

  const okAfterReload = page.waitForResponse((res) => res.url().includes('/admin/slots') && res.status() === 200, { timeout: 25000 });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await okAfterReload;
  await page.click('[data-testid="token-toggle"]');
  await page.waitForSelector('#token', { state: 'visible', timeout: 10000 });
  assert((await page.$eval('#token', (el) => el.value)) === opts.token, 'token not restored after reload');

  await page.fill('#token', '');
  await page.click('#save');
  await page.waitForTimeout(400);
  assert((await page.evaluate(() => localStorage.getItem('locaility_admin_token'))) === null, 'admin token not cleared');
  assert(authSink.pageerrors.length === 0, 'admin_token_auth pageerrors: ' + authSink.pageerrors.join(' | '));
  assert(authSink.http5xx.length === 0, 'admin_token_auth http 5xx: ' + authSink.http5xx.join(' | '));
  await context.close();
}

async function licensesModalAndOverflowSuite(browser, sink, base, helpers) {
  for (const vp of [{ width: 1440, height: 900 }, { width: 375, height: 812 }]) {
    const { context, page } = await helpers.newPage(browser, sink, vp);
    await page.goto(base, { waitUntil: 'domcontentloaded' });
    await waitGatewayConnected(page);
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
      // Verify live mid-session footer attribution refresh without page reload or modal open.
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
      assert(addRes.status === 200, 'add llama-3.3-live-footer failed: ' + addRes.body);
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
      assert(rmRes.status === 200, 'remove llama-3.3-live-footer failed: ' + rmRes.body);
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

async function main() {
  const args = parseArgs(process.argv.slice(2));
  if (!args.url) {
    console.error('usage: node dashboard/e2e/dashboard_playwright.mjs --url <open-gateway-url> [--auth-url <auth-gateway-url> --token <token>]');
    process.exit(2);
  }
  const pwPath = resolvePlaywrightModule();
  if (!pwPath) {
    console.error('playwright not found: set PLAYWRIGHT_MODULE or install playwright');
    process.exit(77);
  }
  const pw = require(pwPath);
  const exe = resolveChromium(pw);
  if (!exe) {
    console.error('no chromium executable found: set PLAYWRIGHT_CHROMIUM_EXECUTABLE');
    process.exit(77);
  }
  const browser = await pw.chromium.launch({ headless: true, executablePath: exe });
  const sink = { pageerrors: [], consoleErrors: [], http5xx: [] };
  const helpers = { assert, newPage, assertNoOverflow, collapseToggle, clickAndAwait, clickButtonByText, pressedStates };
  const steps = [
    ['initial_render_and_navigation', () => initialRenderAndNavigation(browser, sink, args.url)],
    ['collapse_all_sections_and_persist', () => collapsePersist(browser, sink, args.url)],
    ['history_ranges_and_popover', () => historyRanges(browser, sink, args.url)],
    ['nodes_discover', () => nodesDiscover(browser, sink, args.url)],
    ['monitor_forensics_buttons', () => monitorButtons(browser, sink, args.url)],
    ['live_card_buttons', () => liveCard(browser, sink, args.url)],
    ['live_upcoming_and_cancel', () => liveUpcomingCard(browser, sink, args.url, helpers)],
    ['multinode_cards_and_zero_overflow', () => multinodeCards(browser, sink, args.url, helpers)],
    ['placement_device_and_hardware_cards', () => placementDeviceCards(browser, sink, args.url, helpers)],
    ['speed_bench_card_measured_and_sample', () => speedBenchCard(browser, sink, args.url, helpers)],
    ['control_panel_and_energy_e2e', () => controlAndEnergySuite(browser, sink, args.url, helpers)],
    ['bandit_scorecards_and_router_controls', () => scorecardsSuite(browser, sink, args.url, helpers)],
    ['responsive_navigation_and_quick_jump', () => responsiveNavigationSuite(browser, sink, args.url, helpers)],
    ['multinode_remote_worker_control_panel', () => remoteControlSuite(browser, sink, args.url, helpers)],
    ['licenses_modal_and_zero_overflow', () => licensesModalAndOverflowSuite(browser, sink, args.url, helpers)],
  ];
  if (args.authUrl && args.token) steps.push(['admin_token_auth', () => adminTokenAuth(browser, sink, args)]);
  for (const [name, fn] of steps) await runSuite(name, browser, sink, fn);
  assertNoErrors(sink, 'all_suites');
  await browser.close();
  console.log('OK: dashboard playwright suite complete');
}

main().catch((err) => {
  console.error(err && err.stack ? err.stack : String(err));
  process.exit(1);
});
