// tests/dashboard_playwright.mjs
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { assertSingleMachineHostScopesHidden, multinodeCards } from './dashboard_playwright_multinode.mjs';
import { liveUpcomingCard } from './dashboard_playwright_upcoming.mjs';
import { placementDeviceCards } from './dashboard_playwright_placement.mjs'; import { speedBenchCard } from './dashboard_playwright_speed.mjs';

const require = createRequire(import.meta.url);
const HOME = os.homedir();
const RANGE_IDS = ['1m', '5m', '15m', '30m', '1h', '24h', '7d', '30d'];
const ENERGY_IDS = ['today', '24h', '7d', '30d'];
const DEFAULT_SECTIONS = ['health', 'savings', 'usage', 'live', 'slots', 'queue', 'nodes', 'models', 'profiles', 'speed', 'monitor', 'energy', 'history', 'share', 'effort', 'load'];
const KNOWN_SELECTORS = ['#token', '#save', '#reset-layout', '#new-group-name', '#add-group', '#nodes-discover', '#ranges button', '#rangepop summary', '#rangeopts input', '#energy-ranges button', '#energy-rate-input', '#energy-currency-input', '#energy-tare-input', '#energy-rate-save', '#profiles-view summary', 'button.collapse', 'button.drag-handle', 'button.group-rename', 'button.group-delete', 'button.mon-event', 'button.mon-latest', 'button.live-expand', 'button.live-jump', 'button.node-live-jump', '#live-node-bar button', '#live-upcoming-toggle', '#live-upcoming-select', '#live-upcoming-prev', '#live-upcoming-next', '#live-upcoming-expand', '#live-upcoming-cancel', '#live-upcoming-confirm', '#live-upcoming-keep', 'button.live-int-copy', 'button.live-int-dismiss'];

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

function assert(cond, msg) { if (!cond) throw new Error(msg); }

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
    const newest = cands.filter((c) => fs.existsSync(c)).sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs)[0];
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
  const context = await browser.newContext({ viewport: size });
  const page = await context.newPage();
  trackPage(page, sink);
  return { context, page };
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
  return page.$$eval(selector, (els) => els.map((el) => ({ text: el.textContent.trim(), pressed: el.getAttribute('aria-pressed') })));
}

async function checkboxLabels(page) {
  return page.$$eval('#rangeopts input[type=checkbox]', (els) =>
    els.map((el) => ({
      text: ((el.closest('label') || el.parentElement || el).textContent || '').trim(),
      checked: !!el.checked,
    })));
}

async function sectionState(page, id) {
  return page.evaluate((sid) => {
    const sec = document.querySelector('[data-section-id="' + sid + '"]');
    if (!sec) return null;
    const btn = sec.querySelector(':scope > .card-head button.collapse') || sec.querySelector(':scope > .gbar button.collapse');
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

async function groupState(page, title) {
  return page.evaluate((name) => {
    const all = Array.from(document.querySelectorAll('.card-group'));
    const grp = all.find((g) => ((g.querySelector('.group-title') || {}).textContent || '').trim() === name);
    if (!grp) return null;
    const empty = grp.querySelector('.group-empty');
    return {
      id: grp.getAttribute('data-group-id'),
      title: ((grp.querySelector('.group-title') || {}).textContent || '').trim(),
      count: ((grp.querySelector('.group-count') || {}).textContent || '').trim(),
      emptyVisible: !!empty && empty.offsetParent !== null,
      cards: Array.from(grp.querySelectorAll('.group-body [data-section-id]')).map((c) => c.getAttribute('data-section-id')),
      topLevel: Array.from(document.querySelectorAll('#dash > [data-section-id]')).map((c) => c.getAttribute('data-section-id')),
      nestedGroups: all.filter((g) => g.querySelector('.card-group')).length,
    };
  }, title);
}

// Issue #49: cards and groups are dragged by their whole header (the grip is
// a visual cue and keyboard handle only, and interactive children are guarded
// against starting drags), so drags are fired on .card-head / .gbar.
async function dragOnto(page, srcSelector, targetSelector, place) {
  await page.evaluate(
    ([hsel, tsel, pos]) => {
      const src = document.querySelector(hsel);
      const dst = document.querySelector(tsel);
      if (!src || !dst) throw new Error('drag target missing: ' + hsel + ' -> ' + tsel);
      const rect = dst.getBoundingClientRect();
      const frac = pos === 'before' ? 0.15 : 0.85;
      const coords = { clientX: rect.left + rect.width * frac, clientY: rect.top + rect.height * frac };
      const dt = new DataTransfer();
      const fire = (el, type, extra) => {
        const ev = new DragEvent(type, Object.assign({ bubbles: true, cancelable: true, dataTransfer: dt }, extra || {}));
        el.dispatchEvent(ev);
      };
      fire(src, 'dragstart');
      fire(dst, 'dragenter', coords);
      fire(dst, 'dragover', coords);
      fire(dst, 'drop', coords);
      fire(src, 'dragend');
    },
    [srcSelector, targetSelector, place || 'after']
  );
}

async function collapseToggle(page, id) {
  const sel = '[data-section-id="' + id + '"] > .card-head button.collapse, [data-section-id="' + id + '"] > .gbar button.collapse';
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

async function initialRender(browser, sink, url) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.waitForFunction(() => (document.querySelector('#status') || {}).textContent.includes('ok'), null, { timeout: 20000 });
  await page.waitForFunction(() => document.querySelectorAll('#ranges button').length >= 8, null, { timeout: 20000 });
  await assertNoOverflow(page, '1440x900');
  await page.setViewportSize({ width: 900, height: 900 });
  await page.waitForTimeout(250);
  await assertNoOverflow(page, '900x900');
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.waitForTimeout(250);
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
  }, KNOWN_SELECTORS);
  assert(unknown.length === 0, 'unknown clickable elements: ' + unknown.join(' | '));
  const bad = await page.$$eval('button.collapse', (btns) =>
    btns.filter((b) => !document.getElementById(b.getAttribute('aria-controls') || '')).map((b) => b.getAttribute('aria-controls'))
  );
  assert(bad.length === 0, 'collapse aria-controls missing targets: ' + bad.join(', '));
  await assertSingleMachineHostScopesHidden(page, assert);
  await context.close();
}

async function collapsePersist(browser, sink, url) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.waitForFunction(() => (document.querySelector('#status') || {}).textContent.includes('ok'), null, { timeout: 20000 });
  const ids = await page.$$eval('[data-section-id]', (els) => els.map((e) => e.getAttribute('data-section-id')));
  assert(ids.length >= 14, 'expected 14 sections, saw ' + ids.length);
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
  for (const id of ['monitor', 'energy', 'history']) await collapseToggle(page, id);
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('[data-section-id]', { timeout: 20000 });
  for (const id of ['monitor', 'energy', 'history']) {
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
      clickButtonByText(page, '#ranges button', r)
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
  const after = await pressedStates(page, '#ranges button');
  assert(after.find((s) => s.text === '24h').pressed === 'true', '24h not persisted after reload');
  await page.click('#rangepop > summary');
  assert(await page.$eval('#rangepop', (el) => el.open === true), 'popover did not open');
  const uncheck = async (label) => {
    const boxes = await checkboxLabels(page);
    const idx = boxes.findIndex((b) => b.text === label);
    assert(idx >= 0, 'checkbox missing: ' + label);
    await page.locator('#rangeopts input[type=checkbox]').nth(idx).uncheck({ force: true });
  };
  const check = async (label) => {
    const boxes = await checkboxLabels(page);
    const idx = boxes.findIndex((b) => b.text === label);
    assert(idx >= 0, 'checkbox missing: ' + label);
    await page.locator('#rangeopts input[type=checkbox]').nth(idx).check({ force: true });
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
  await page.locator('#rangeopts input[type=checkbox]').nth(lastIdx).click({ force: true });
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

async function energyRanges(browser, sink, url) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#energy-ranges button', { timeout: 20000 });
  for (const r of ENERGY_IDS) {
    const res = await clickAndAwait(page, (u) => u.includes('/admin/energy') && u.includes('range=' + r), () =>
      clickButtonByText(page, '#energy-ranges button', r)
    );
    if (res) assert(res.status() === 200, 'energy range ' + r + ' status ' + res.status());
    const states = await pressedStates(page, '#energy-ranges button');
    assert(states.find((s) => s.text === r).pressed === 'true', 'energy ' + r + ' not pressed');
    const stored = await page.evaluate(() => localStorage.getItem('locaility.energy.range'));
    assert(stored === r, 'locaility.energy.range is ' + stored);
  }
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#energy-ranges button', { timeout: 20000 });
  const states = await pressedStates(page, '#energy-ranges button');
  assert(states.find((s) => s.text === '30d').pressed === 'true', 'energy range not persisted');
  await context.close();
}

async function nodesDiscover(browser, sink, url) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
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

async function cardGroups(browser, sink, url) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('[data-section-id]', { timeout: 20000 });
  await page.fill('#new-group-name', '');
  await page.click('#add-group');
  await page.waitForSelector('.card-group', { timeout: 10000 });
  let g = await page.evaluate(() => {
    const all = Array.from(document.querySelectorAll('.card-group'));
    const grp = all[all.length - 1];
    return {
      id: grp.getAttribute('data-group-id'),
      title: ((grp.querySelector('.group-title') || {}).textContent || (grp.querySelector('.group-rename-input') || {}).value || '').trim(),
      count: ((grp.querySelector('.group-count') || {}).textContent || '').trim(),
      empty: !!grp.querySelector('.group-empty') && grp.querySelector('.group-empty').offsetParent !== null,
    };
  });
  assert(g.title.length > 0, 'blank add produced empty title');
  assert(g.count === '0', 'new group count is ' + g.count);
  assert(g.empty, 'new group empty state not visible');
  await page.fill('#new-group-name', 'Ops');
  await page.press('#new-group-name', 'Enter');
  assert((await page.$eval('#new-group-name', (el) => el.value)) === '', 'group name input not cleared');
  g = await groupState(page, 'Ops');
  assert(g, 'Ops group not created');
  const opsId = g.id;
  const grpSel = '.card-group[data-group-id="' + opsId + '"]';
  await page.locator(grpSel + ' > .gbar button.group-rename').click();
  // Clicking Rename a second time while already editing must not detach/break the input.
  await page.locator(grpSel + ' > .gbar button.group-rename').click();
  const focused = await page.evaluate(() => (document.activeElement || {}).className || '');
  assert(String(focused).includes('group-rename-input'), 'rename input not focused: ' + focused);
  await page.keyboard.press('Escape');
  assert((await groupState(page, 'Ops')) !== null, 'Escape lost the rename');
  await page.locator(grpSel + ' > .gbar button.group-rename').click();
  await page.fill('.group-rename-input', 'Operations');
  await page.press('.group-rename-input', 'Enter');
  g = await groupState(page, 'Operations');
  assert(g && g.title === 'Operations', 'rename to Operations failed');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('[data-section-id]', { timeout: 20000 });
  assert((await groupState(page, 'Operations')) !== null, 'Operations did not persist');
  await page.locator(grpSel + ' > .gbar button.group-rename').click();
  await page.fill('.group-rename-input', 'Ops Room');
  await page.press('.group-rename-input', 'Tab');
  assert((await groupState(page, 'Ops Room')) !== null, 'blur rename failed');
  await dragOnto(page, '[data-section-id="monitor"] > .card-head', grpSel + ' > .group-body');
  await page.waitForSelector(grpSel + ' [data-section-id="monitor"]', { timeout: 10000 });
  g = await groupState(page, 'Ops Room');
  assert(g.cards.includes('monitor'), 'monitor not moved by header drag');
  assert(g.count === '1', 'Ops Room count is ' + g.count);
  assert(!g.emptyVisible, 'group-empty still visible with a member');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('[data-section-id]', { timeout: 20000 });
  g = await groupState(page, 'Ops Room');
  assert(g.cards.includes('monitor'), 'header drag not persisted');
  await dragOnto(page, '[data-section-id="monitor"] > .card-head', '#dash');
  await page.waitForSelector('#dash > [data-section-id="monitor"]', { timeout: 10000 });
  g = await groupState(page, 'Ops Room');
  assert(g.count === '0', 'Ops Room count after move out is ' + g.count);
  await dragOnto(page, '[data-section-id="nodes"] > .card-head', grpSel + ' > .group-body');
  await page.waitForSelector(grpSel + ' [data-section-id="nodes"]', { timeout: 10000 });
  g = await groupState(page, 'Ops Room');
  assert(g.cards.includes('nodes'), 'drag into group failed');
  assert(g.count === '1', 'Ops Room count after drag is ' + g.count);
  const before = await page.$$eval('#dash > [data-section-id]', (els) => els.map((e) => e.getAttribute('data-section-id')));
  assert(before.indexOf('health') < before.indexOf('savings'), 'expected health before savings initially');
  await dragOnto(page, '[data-section-id="health"] > .card-head', '#dash > [data-section-id="savings"]', 'after');
  const after = await page.$$eval('#dash > [data-section-id]', (els) => els.map((e) => e.getAttribute('data-section-id')));
  assert(after.indexOf('health') > after.indexOf('savings'), 'sibling drag reorder failed');
  const grpOrderBefore = await page.$$eval('#dash > .card-group', (els) => els.map((e) => e.getAttribute('data-group-id')));
  await dragOnto(page, grpSel + ' > .gbar', '#dash > [data-section-id="history"]', 'before');
  const grpOrderAfter = await page.$$eval('#dash > .card-group', (els) => els.map((e) => e.getAttribute('data-group-id')));
  assert(grpOrderAfter.indexOf(opsId) !== grpOrderBefore.indexOf(opsId), 'group reorder failed');
  const nested = await page.$$eval('.card-group', (els) => els.filter((e) => e.querySelector('.card-group')).length);
  assert(nested === 0, 'nested card groups detected');
  const handleSel = '#dash > [data-section-id] .drag-handle';
  await page.locator(handleSel).first().focus();
  const orderStart = await page.$$eval('#dash > [data-section-id]', (els) => els.map((e) => e.getAttribute('data-section-id')));
  await page.keyboard.press('ArrowDown');
  const orderDown = await page.$$eval('#dash > [data-section-id]', (els) => els.map((e) => e.getAttribute('data-section-id')));
  assert(orderDown.join() !== orderStart.join(), 'ArrowDown did not move card');
  await page.keyboard.press('ArrowUp');
  const orderUp = await page.$$eval('#dash > [data-section-id]', (els) => els.map((e) => e.getAttribute('data-section-id')));
  assert(orderUp.join() === orderStart.join(), 'ArrowUp did not restore card order');
  await page.locator(grpSel).locator('button.group-delete').click();
  assert((await groupState(page, 'Ops Room')) === null, 'Ops Room not deleted');
  assert((await page.$('#dash > [data-section-id="nodes"]')) !== null, 'nodes card lost on group delete');
  assert(await page.$eval('#new-group-drop', (el) => el.parentElement === document.getElementById('dash') && el === el.parentElement.lastElementChild), 'placeholder not last in #dash');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('[data-section-id]', { timeout: 20000 });
  assert((await groupState(page, 'Ops Room')) === null, 'group delete not persisted');
  // Issue #49: the dashed #new-group-drop placeholder stays last in #dash and
  // dropping a card on it creates a group holding that card.
  await dragOnto(page, '[data-section-id="savings"] > .card-head', '#new-group-drop');
  await page.waitForFunction(() => Array.from(document.querySelectorAll('.card-group .group-body [data-section-id]')).some((c) => c.getAttribute('data-section-id') === 'savings'), null, { timeout: 10000 });
  assert(await page.$eval('#new-group-drop', (el) => el.parentElement.lastElementChild === el && el.previousElementSibling.classList.contains('card-group')), 'placeholder drop did not pin placeholder last');
  // Issue #49: a drag starting on an interactive child (Collapse button) is
  // blocked so clicks never start drags.
  await page.evaluate(() => {
    const btn = document.querySelector('[data-section-id="usage"] > .card-head button.collapse');
    btn.dispatchEvent(new DragEvent('dragstart', { bubbles: true, cancelable: true, dataTransfer: new DataTransfer() }));
  });
  assert(await page.$eval('[data-section-id="usage"]', (el) => !el.classList.contains('dragging')), 'drag from Collapse button not guarded');
  // Issue #49: Shift+ArrowDown moves a top-level card into the next group.
  await page.locator('[data-section-id="usage"] > .card-head .drag-handle').focus();
  await page.keyboard.press('Shift+ArrowDown');
  assert(await page.$eval('[data-section-id="usage"]', (el) => el.parentElement.classList.contains('group-body')), 'Shift+ArrowDown did not move card into a group');
  await context.close();
}

async function monitorButtons(browser, sink, url) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('button.mon-event', { state: 'visible', timeout: 25000 });
  const res = await clickAndAwait(page, (u) => u.includes('/admin/monitor') && u.includes('around='), () =>
    page.locator('button.mon-event').first().click()
  );
  assert(res, 'no monitor forensics request');
  assert(res.status() === 200, 'monitor around status ' + res.status());
  await page.waitForSelector('button.mon-latest', { state: 'visible', timeout: 10000 });
  const follow = await clickAndAwait(page, (u) => u.includes('/admin/monitor') && !u.includes('around='), () =>
    page.locator('button.mon-latest').first().click()
  );
  assert(follow && follow.status() === 200, 'follow latest request failed');
  await page.waitForSelector('button.mon-latest', { state: 'detached', timeout: 10000 });
  await context.close();
}

async function liveCard(browser, sink, url) {
  const sink2 = { pageerrors: [], consoleErrors: [], http5xx: [] };
  const { context, page } = await newPage(browser, sink2, { width: 1440, height: 900 });
  await page.addInitScript(() => { window.WebSocket = undefined; });
  await page.route('**/admin/live**', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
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
    })
  );
  await page.goto(url, { waitUntil: 'domcontentloaded' });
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
  await page.waitForFunction(() => {
    const el = document.querySelector('.live-output');
    return el.scrollHeight - el.scrollTop - el.clientHeight < 80;
  }, null, { timeout: 10000 });
  await outJump.waitFor({ state: 'hidden', timeout: 10000 });
  // Issue #50: The "Live feed" jump link on the Nodes card re-expands and scrolls to the Live card.
  await collapseToggle(page, 'live');
  await page.click('.node-live-jump[data-live-node="local"]');
  await page.waitForSelector('[data-section-id="live"]:not(.collapsed) .live-col', { timeout: 10000 });
  const unexpectedConsole = sink2.consoleErrors.filter((m) => !/websocket/i.test(m));
  assert(sink2.pageerrors.length === 0, 'live_card_buttons pageerrors: ' + sink2.pageerrors.join(' | '));
  assert(unexpectedConsole.length === 0, 'live_card_buttons console errors: ' + unexpectedConsole.join(' | '));
  assert(sink2.http5xx.length === 0, 'live_card_buttons http 5xx: ' + sink2.http5xx.join(' | '));
  await context.close();
}

async function resetLayout(browser, sink, url) {
  const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
  await page.goto(url, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('[data-section-id]', { timeout: 20000 });
  await collapseToggle(page, 'health');
  await page.fill('#new-group-name', 'Temp Group');
  await page.click('#add-group');
  await page.waitForSelector('.card-group', { timeout: 10000 });
  await page.click('#reset-layout');
  await page.waitForTimeout(400);
  const states = await page.$$eval('[data-section-id]', (els) =>
    els.map((el) => {
      const btn = el.querySelector(':scope > .card-head button.collapse') || el.querySelector(':scope > .gbar button.collapse');
      return { id: el.getAttribute('data-section-id'), expanded: btn ? btn.getAttribute('aria-expanded') : null };
    })
  );
  for (const s of states) assert(s.expanded === 'true', s.id + ' not expanded after reset');
  const groups = await page.$$eval('.card-group', (els) =>
    els.map((el) => ({
      title: ((el.querySelector('.group-title') || {}).textContent || '').trim(),
      cards: Array.from(el.querySelectorAll('.group-body [data-section-id]')).map((c) => c.getAttribute('data-section-id')),
    }))
  );
  assert(groups.length === 1, 'expected 1 group after reset, saw ' + groups.length);
  assert(groups[0].title === 'History', 'reset group title is ' + groups[0].title);
  assert(['share', 'effort', 'load'].every((id) => groups[0].cards.includes(id)), 'reset group members wrong: ' + groups[0].cards.join(','));
  const cleared = [
    'locaility.dashboard.layout',
    'locaility.dashboard.charts',
    'locaility.dashboard.collapsed',
    'locaility.dashboard.groups',
  ];
  for (const key of cleared) {
    const val = await page.evaluate((k) => localStorage.getItem(k), key);
    assert(val === null || val === '' || val === '[]' || val === '{}', key + ' not cleared: ' + val);
  }
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('[data-section-id]', { timeout: 20000 });
  const groups2 = await page.$$eval('.card-group', (els) => els.map((el) => ((el.querySelector('.group-title') || {}).textContent || '').trim()));
  assert(groups2.length === 1 && groups2[0] === 'History', 'reset not persisted: ' + groups2.join(','));
  await context.close();
}

async function adminTokenAuth(browser, sink, opts) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await context.newPage();
  const authSink = { pageerrors: [], consoleErrors: [], http5xx: [] };
  trackPage(page, authSink);
  const slots = page.waitForResponse((res) => res.url().includes('/admin/slots') && res.status() === 401, { timeout: 25000 }).catch(() => null);
  await page.goto(opts.authUrl, { waitUntil: 'domcontentloaded' });
  const unauth = await slots;
  assert(unauth, 'no unauthenticated /admin/slots 401 observed');
  assert(authSink.pageerrors.length === 0, 'admin_token_auth_unauth pageerrors: ' + authSink.pageerrors.join(' | '));
  assert(authSink.http5xx.length === 0, 'admin_token_auth_unauth http 5xx: ' + authSink.http5xx.join(' | '));
  const nonAuthConsole = authSink.consoleErrors.filter((m) => !/401|Unauthorized|WebSocket/i.test(m));
  assert(nonAuthConsole.length === 0, 'admin_token_auth_unauth console errors: ' + nonAuthConsole.join(' | '));
  await page.waitForSelector('#token', { timeout: 20000 });
  await page.fill('#token', opts.token);
  const okAfterSave = page.waitForResponse((res) => res.url().includes('/admin/slots') && res.status() === 200, { timeout: 25000 });
  await page.click('#save');
  await okAfterSave;
  await page.waitForFunction(() => (document.querySelector('#status') || {}).textContent.includes('ok'), null, { timeout: 20000 });
  assert((await page.evaluate(() => localStorage.getItem('locaility_admin_token'))) === opts.token, 'admin token not stored');
  const okAfterReload = page.waitForResponse((res) => res.url().includes('/admin/slots') && res.status() === 200, { timeout: 25000 });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#token', { timeout: 20000 });
  assert((await page.$eval('#token', (el) => el.value)) === opts.token, 'token not restored after reload');
  await okAfterReload;
  await page.fill('#token', '');
  await page.click('#save');
  await page.waitForTimeout(400);
  assert((await page.evaluate(() => localStorage.getItem('locaility_admin_token'))) === null, 'admin token not cleared');
  assert(authSink.pageerrors.length === 0, 'admin_token_auth pageerrors: ' + authSink.pageerrors.join(' | '));
  assert(authSink.http5xx.length === 0, 'admin_token_auth http 5xx: ' + authSink.http5xx.join(' | '));
  await context.close();
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  if (!args.url) { console.error('usage: node tests/dashboard_playwright.mjs --url <open-gateway-url> [--auth-url <auth-gateway-url> --token <token>]'); process.exit(2); }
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
  const steps = [
    ['initial_render_and_inventory', () => initialRender(browser, sink, args.url)],
    ['collapse_all_sections_and_persist', () => collapsePersist(browser, sink, args.url)],
    ['history_ranges_and_popover', () => historyRanges(browser, sink, args.url)],
    ['energy_ranges', () => energyRanges(browser, sink, args.url)],
    ['nodes_discover', () => nodesDiscover(browser, sink, args.url)],
    ['card_groups_full_lifecycle', () => cardGroups(browser, sink, args.url)],
    ['monitor_forensics_buttons', () => monitorButtons(browser, sink, args.url)],
    ['live_card_buttons', () => liveCard(browser, sink, args.url)],
    ['live_upcoming_and_cancel', () => liveUpcomingCard(browser, sink, args.url, { assert, newPage, assertNoOverflow })],
    ['multinode_cards_and_zero_overflow', () => multinodeCards(browser, sink, args.url, { assert, newPage, assertNoOverflow, collapseToggle })],
    ['placement_device_and_hardware_cards', () => placementDeviceCards(browser, sink, args.url, { assert, newPage, assertNoOverflow })],
    ['speed_bench_card_measured_and_sample', () => speedBenchCard(browser, sink, args.url, { assert, newPage, assertNoOverflow })],
    ['reset_layout', () => resetLayout(browser, sink, args.url)],
  ];
  if (args.authUrl && args.token) steps.push(['admin_token_auth', () => adminTokenAuth(browser, sink, args)]);
  for (const [name, fn] of steps) await runSuite(name, browser, sink, fn);
  assertNoErrors(sink, 'all_suites');
  await browser.close();
  console.log('OK: dashboard playwright suite complete');
}

main().catch((err) => { console.error(err && err.stack ? err.stack : String(err)); process.exit(1); });
