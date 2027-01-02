// dashboard/e2e/dashboard_playwright_navigation.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
// End-to-end Playwright verification for 3-tier responsive sticky navigation,
// mobile slide-over drawer, sticky adaptive Control Panel ?tab= sync & dirty
// badges, PageSectionsBar card jumper + Expand/Collapse All, cross-page
// Configure deep-links, Ctrl+K QuickJumpModal, and BackToTopButton clearance.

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
    await new Promise((r) => setTimeout(r, 80));
  }
  throw new Error('timed out waiting for ' + label + (lastErr ? ': ' + lastErr.message : ''));
}

export async function responsiveNavigationSuite(browser, sink, url, helpers) {
  const { assert, newPage, assertNoOverflow } = helpers;
  const base = url.replace(/\/+$/, '');

  // 1. Medium / Split-Screen (768x800): sticky top AppHeader + flush sticky AppNav
  {
    const { context, page } = await newPage(browser, sink, { width: 768, height: 800 });
    try {
      await page.goto(base + '/models', { waitUntil: 'domcontentloaded' });
      await page.waitForSelector('[data-section-id="models-inventory"]', { timeout: 20000 });
      await page.evaluate(() => {
        document.body.style.minHeight = '2400px';
        window.scrollTo(0, 520);
      });
      await page.waitForTimeout(150);

      const headerBox = await page.locator('header').boundingBox();
      const navBox = await page.locator('nav[aria-label="Dashboard sections"]').boundingBox();
      assert(headerBox && Math.abs(headerBox.y) <= 2, '768px header must stick at top=0, got ' + JSON.stringify(headerBox));
      assert(
        navBox && navBox.y >= headerBox.height - 2 && navBox.y <= headerBox.height + 4,
        '768px AppNav must stick flush under AppHeader, got header=' +
          JSON.stringify(headerBox) +
          ' nav=' +
          JSON.stringify(navBox),
      );
      await assertNoOverflow(page, 'medium_768_scrolled');

      // Navigate directly from the sticky medium nav bar without scrolling back up.
      await page.locator('nav[aria-label="Dashboard sections"] a').filter({ hasText: 'Energy & UPS' }).click();
      await page.waitForSelector('[data-section-id="energy"]', { timeout: 15000 });
      const pathAfter = await page.evaluate(() => window.location.pathname.replace(/\/+$/, ''));
      assert(pathAfter === '/dashboard/energy', 'expected /dashboard/energy, got ' + pathAfter);
    } finally {
      await context.close();
    }
  }

  // 2. Mobile (<640px, 390x844): compact single-row sticky header, hamburger drawer,
  //    mobile theme picker, and sticky mobile Control Panel <select> domain switcher.
  {
    const { context, page } = await newPage(browser, sink, { width: 390, height: 844 });
    try {
      await page.goto(base, { waitUntil: 'domcontentloaded' });
      await page.waitForSelector('[data-testid="mobile-nav-toggle"]', { state: 'visible', timeout: 20000 });

      const activePill = (await page.locator('[data-testid="mobile-active-page"]').innerText()).trim();
      assert(activePill === 'Overview', 'mobile active page pill expected Overview, got ' + activePill);

      await page.evaluate(() => {
        document.body.style.minHeight = '2400px';
        window.scrollTo(0, 480);
      });
      await page.waitForTimeout(120);
      const mobileHeaderBox = await page.locator('header').boundingBox();
      assert(
        mobileHeaderBox && Math.abs(mobileHeaderBox.y) <= 2 && mobileHeaderBox.height <= 60,
        'mobile header must stay single-row sticky <= 60px, got ' + JSON.stringify(mobileHeaderBox),
      );

      // Open slide-over drawer while scrolled down.
      await page.click('[data-testid="mobile-nav-toggle"]');
      await page.waitForSelector('[role="dialog"][aria-label="Mobile navigation"]', {
        state: 'visible',
        timeout: 10000,
      });
      await assertNoOverflow(page, 'mobile_390_drawer_open');

      const mobileCursors = await page.evaluate(() => ({
        backdrop: getComputedStyle(document.querySelector('[data-testid="mobile-nav-backdrop"]')).cursor,
        navLink: getComputedStyle(document.querySelector('[data-testid="mobile-nav-link-control"]')).cursor,
        quickJumpBtn: getComputedStyle(document.querySelector('[data-testid="mobile-quick-jump-btn"]')).cursor,
        themeSelect: getComputedStyle(document.querySelector('[data-testid="mobile-theme-picker"]')).cursor,
      }));
      assert(
        mobileCursors.backdrop === 'default',
        'mobile drawer backdrop expected cursor default, got ' + mobileCursors.backdrop,
      );
      assert(
        mobileCursors.navLink === 'pointer' && mobileCursors.quickJumpBtn === 'pointer',
        'mobile drawer nav link and quick jump button expected cursor pointer, got ' +
          JSON.stringify(mobileCursors),
      );
      assert(
        mobileCursors.themeSelect === 'default',
        'mobile theme <select> expected cursor default, got ' + mobileCursors.themeSelect,
      );

      // Switch theme inside mobile drawer and restore default.
      await page.selectOption('[data-testid="mobile-theme-picker"]', 'nord');
      assert(
        (await page.evaluate(() => document.documentElement.getAttribute('data-theme'))) === 'nord',
        'mobile theme picker did not apply nord',
      );
      await page.selectOption('[data-testid="mobile-theme-picker"]', 'locaility-dark');

      // Navigate to Control Panel via drawer link and verify drawer auto-closes.
      await page.click('[data-testid="mobile-nav-link-control"]');
      await page.waitForSelector('[data-testid="control-domain-select"]', {
        state: 'visible',
        timeout: 15000,
      });
      assert(
        (await page.evaluate(
          () => getComputedStyle(document.querySelector('[data-testid="control-domain-select"]')).cursor,
        )) === 'default',
        'mobile Control Panel domain <select> expected cursor default',
      );
      const drawerStillOpen = await page
        .locator('[role="dialog"][aria-label="Mobile navigation"]')
        .isVisible();
      assert(!drawerStillOpen, 'mobile navigation drawer should close automatically on route change');
      assert(
        (await page.locator('[data-testid="mobile-active-page"]').innerText()).trim() === 'Control',
        'mobile active page pill should update to Control',
      );

      // Scroll down on mobile Control Panel and switch domain via sticky <select>.
      await page.evaluate(() => {
        document.body.style.minHeight = '2600px';
        window.scrollTo(0, 420);
      });
      await page.waitForTimeout(120);
      const ctrlStickyBox = await page.locator('[data-testid="control-sticky-bar"]').boundingBox();
      assert(
        ctrlStickyBox && ctrlStickyBox.y >= 32 && ctrlStickyBox.y <= 68,
        'mobile Control Panel sticky bar must stay pinned below header, got ' + JSON.stringify(ctrlStickyBox),
      );
      await page.selectOption('[data-testid="control-domain-select"]', 'gateway');
      await page.waitForSelector('[data-section-id="ctrl-gw-router"]', { timeout: 15000 });
      const searchAfter = await page.evaluate(() => window.location.search);
      assert(searchAfter.includes('tab=gateway'), 'mobile domain select must sync ?tab=gateway, got ' + searchAfter);
      await assertNoOverflow(page, 'mobile_390_control_gateway');

      // I1 on mobile: dirty edit wraps UnsavedChangesBar to multi-row; BackToTopButton must still sit above it.
      await waitUntil(
        () =>
          page.evaluate(() => {
            const inp = document.querySelector('[data-section-id="ctrl-gw-tunables"] input[type="number"]');
            return inp && Number(inp.value) > 0;
          }),
        15000,
        'mobile gateway tunables loaded',
      );
      const mobInp = page.locator('[data-section-id="ctrl-gw-tunables"] input[type="number"]').first();
      const mobOrig = await mobInp.inputValue();
      await mobInp.fill(String(Number(mobOrig || '900') + 10));
      await mobInp.dispatchEvent('change');
      await page.evaluate(() => window.scrollTo(0, 520));
      await page.waitForSelector('[data-testid="back-to-top"]', { state: 'visible', timeout: 10000 });
      await page.waitForTimeout(120);
      const mobTopBox = await page.locator('[data-testid="back-to-top"]').boundingBox();
      const mobUnsavedBox = await page.locator('aside[aria-label="Configuration change controls"]').boundingBox();
      assert(
        mobTopBox && mobUnsavedBox && mobTopBox.y + mobTopBox.height <= mobUnsavedBox.y + 2,
        'mobile BackToTopButton must clear multi-row UnsavedChangesBar: top=' +
          JSON.stringify(mobTopBox) +
          ' unsaved=' +
          JSON.stringify(mobUnsavedBox),
      );
      await page.click('#control-discard');

      // C2: opening MobileNavDrawer (<640px) and resizing viewport >=640px must unlock body overflow.
      await page.click('[data-testid="mobile-nav-toggle"]');
      await page.waitForSelector('[role="dialog"][aria-label="Mobile navigation"]', {
        state: 'visible',
        timeout: 10000,
      });
      assert(
        (await page.evaluate(() => document.body.style.overflow)) === 'hidden',
        'body overflow should lock while mobile drawer is open',
      );
      await page.setViewportSize({ width: 900, height: 800 });
      await waitUntil(
        async () => (await page.evaluate(() => document.body.style.overflow)) !== 'hidden',
        5000,
        'resizing >=640px unlocks body overflow',
      );
    } finally {
      await context.close();
    }
  }

  // 3. Desktop (1440x900): sticky Control Panel tabs, ?tab= reload persistence,
  //    dirty-tab badges, BackToTopButton clearing UnsavedChangesBar, PageSectionsBar,
  //    cross-page Configure deep-links, and Ctrl+K QuickJumpModal.
  {
    const { context, page } = await newPage(browser, sink, { width: 1440, height: 900 });
    try {
      await page.goto(base + '/control', { waitUntil: 'domcontentloaded' });
      await page.waitForSelector('[data-control-tab="gateway"]', { state: 'visible', timeout: 20000 });
      await page.waitForFunction(
        () => {
          const inp = document.querySelector('[data-section-id="ctrl-setup-options"] input[type="number"]');
          return inp && inp.value !== '';
        },
        null,
        { timeout: 15000 },
      );

      await page.click('[data-control-tab="gateway"]');
      await page.waitForSelector('[data-section-id="ctrl-gw-tunables"]', { timeout: 15000 });
      assert(
        (await page.evaluate(() => window.location.search)).includes('tab=gateway'),
        'clicking Gateway tab should write ?tab=gateway',
      );

      // Reload preserves ?tab=gateway.
      await page.reload({ waitUntil: 'domcontentloaded' });
      await page.waitForSelector('[data-section-id="ctrl-gw-tunables"]', { timeout: 20000 });
      assert(
        (await page.locator('[data-control-tab="gateway"]').getAttribute('aria-selected')) === 'true',
        '?tab=gateway should restore active tab after reload',
      );

      // Wait for controlStore.serverState to finish loading before mutating draft input.
      await waitUntil(
        () =>
          page.evaluate(() => {
            const inp = document.querySelector('[data-section-id="ctrl-gw-tunables"] input[type="number"]');
            return inp && Number(inp.value) > 0;
          }),
        15000,
        'gateway tunables loaded',
      );

      // Dirty edit produces per-tab dirty badge; scroll reveals BackToTopButton above UnsavedChangesBar.
      const tunableInput = page.locator('[data-section-id="ctrl-gw-tunables"] input[type="number"]').first();
      const origVal = await tunableInput.inputValue();
      await tunableInput.fill(String(Number(origVal || '900') + 15));
      await tunableInput.dispatchEvent('change');

      await page.waitForSelector('[data-testid="control-tab-dirty-gateway"]', {
        state: 'visible',
        timeout: 10000,
      });

      await page.evaluate(() => {
        document.body.style.minHeight = '2800px';
        window.scrollTo(0, 620);
      });
      await page.waitForSelector('[data-testid="back-to-top"]', { state: 'visible', timeout: 10000 });

      const desktopCtrlBox = await page.locator('[data-testid="control-sticky-bar"]').boundingBox();
      assert(
        desktopCtrlBox && desktopCtrlBox.y >= 34 && desktopCtrlBox.y <= 80,
        'desktop Control Panel bar must remain sticky on scroll, got ' + JSON.stringify(desktopCtrlBox),
      );

      const backTopBox = await page.locator('[data-testid="back-to-top"]').boundingBox();
      const unsavedBox = await page.locator('aside[aria-label="Configuration change controls"]').boundingBox();
      assert(
        backTopBox && unsavedBox && backTopBox.y + backTopBox.height <= unsavedBox.y + 2,
        'BackToTopButton must sit above UnsavedChangesBar, got topBtn=' +
          JSON.stringify(backTopBox) +
          ' unsaved=' +
          JSON.stringify(unsavedBox),
      );

      await page.click('#control-discard');

      // Click BackToTopButton and confirm scroll returns to top.
      await page.click('[data-testid="back-to-top"]');
      await waitUntil(
        () => page.evaluate(() => window.scrollY <= 8),
        10000,
        'BackToTopButton scrollY -> 0',
      );

      // PageSectionsBar on /models: Collapse all -> Jump to collapsed 'speed' auto-expands it.
      await page.goto(base + '/models', { waitUntil: 'domcontentloaded' });
      await page.waitForSelector('[data-testid="page-sections-bar"]', { timeout: 15000 });
      await page.click('[data-testid="sections-collapse-all"]');
      assert(
        (await page.locator('[data-section-id="speed"] > .card-head button[aria-controls]').getAttribute('aria-expanded')) ===
          'false',
        'Collapse all should collapse speed card',
      );
      await page.click('[data-jump-section="speed"]');
      await waitUntil(
        async () =>
          (await page
            .locator('[data-section-id="speed"] > .card-head button[aria-controls]')
            .getAttribute('aria-expanded')) === 'true',
        10000,
        'jumping via PageSectionsBar auto-expands speed card',
      );
      // Restore expanded state cleanly.
      await page.evaluate(() => localStorage.removeItem('locaility.dashboard.collapsed'));

      // Cross-page Configure deep-link from /energy UpsStatusCard -> /control?tab=energy#ctrl-energy-ups-policy
      await page.goto(base + '/energy', { waitUntil: 'domcontentloaded' });
      await page.waitForSelector('[data-testid="configure-ups-policy-link"]', { timeout: 15000 });
      await page.evaluate(() =>
        localStorage.setItem('locaility.dashboard.collapsed', JSON.stringify({ 'ctrl-energy-ups-policy': true })),
      );
      await page.click('[data-testid="configure-ups-policy-link"]');
      await page.waitForSelector('[data-section-id="ctrl-energy-ups-policy"]', { timeout: 15000 });
      await waitUntil(
        async () =>
          (await page
            .locator('[data-section-id="ctrl-energy-ups-policy"] > .card-head button[aria-controls]')
            .getAttribute('aria-expanded')) === 'true',
        10000,
        'deep-linked ctrl-energy-ups-policy card auto-expanded',
      );

      // Ctrl+K QuickJumpModal: search 'ewma', press Enter -> lands on Gateway tab with ctrl-gw-router expanded.
      await page.evaluate(() =>
        localStorage.setItem('locaility.dashboard.collapsed', JSON.stringify({ 'ctrl-gw-router': true })),
      );
      await page.keyboard.press('Control+k');
      await page.waitForSelector('[data-testid="quick-jump-modal"]', { state: 'visible', timeout: 10000 });
      await page.fill('[data-testid="quick-jump-input"]', 'ewma');
      await page.keyboard.press('Enter');
      await page.waitForSelector('[data-section-id="ctrl-gw-router"]', { timeout: 15000 });
      await waitUntil(
        async () =>
          (await page
            .locator('[data-section-id="ctrl-gw-router"] > .card-head button[aria-controls]')
            .getAttribute('aria-expanded')) === 'true',
        10000,
        'QuickJumpModal Enter navigates and expands ctrl-gw-router',
      );

      // Ctrl+K + Escape closes cleanly, and Ctrl+Shift+K is ignored.
      await page.keyboard.press('Control+Shift+K');
      await page.waitForTimeout(100);
      assert(
        !(await page.locator('[data-testid="quick-jump-modal"]').isVisible()),
        'Ctrl+Shift+K must not hijack browser DevTools shortcut',
      );

      // C1: QuickJumpModal opened over DiffBackupDrawer renders on top and Escape closes ONLY QuickJumpModal.
      await page.click('#control-open-diff, button:has-text("Backups")');
      await page.waitForSelector('#diff-backup-drawer-title', { state: 'visible', timeout: 10000 });
      await page.keyboard.press('Control+k');
      await page.waitForSelector('[data-testid="quick-jump-modal"]', { state: 'visible', timeout: 10000 });

      const desktopCursors = await page.evaluate(() => {
        const cursorOf = (sel) => {
          const el = document.querySelector(sel);
          return el ? getComputedStyle(el).cursor : null;
        };
        const refreshBtn = document.querySelector('[data-testid="control-sticky-bar"] button.btn');
        let disabledBtnCursor = null;
        if (refreshBtn) {
          const prev = refreshBtn.disabled;
          refreshBtn.disabled = true;
          disabledBtnCursor = getComputedStyle(refreshBtn).cursor;
          refreshBtn.disabled = prev;
        }
        const ctrlTab = document.querySelector('[data-control-tab="gateway"]');
        let disabledTabCursor = null;
        if (ctrlTab) {
          const prev = ctrlTab.disabled;
          ctrlTab.disabled = true;
          disabledTabCursor = getComputedStyle(ctrlTab).cursor;
          ctrlTab.disabled = prev;
        }
        return {
          mainNav: cursorOf('nav[aria-label="Dashboard sections"] a'),
          ctrlTabActive: cursorOf('[data-control-tab="preferences"]'),
          ctrlTabInactive: cursorOf('[data-control-tab="gateway"]'),
          drawerTab: cursorOf('[aria-labelledby="diff-backup-drawer-title"] [role="tab"]'),
          drawerBackdrop: cursorOf('button[aria-label="Close drawer backdrop"]'),
          quickJumpOption: cursorOf('[data-testid="quick-jump-modal"] [role="option"]'),
          quickJumpBackdrop: cursorOf('[data-testid="quick-jump-backdrop"]'),
          themeSelect: cursorOf('[data-testid="theme-picker"]'),
          disabledBtnCursor,
          disabledTabCursor,
        };
      });
      assert(
        desktopCursors.mainNav === 'pointer' &&
          desktopCursors.ctrlTabActive === 'pointer' &&
          desktopCursors.ctrlTabInactive === 'pointer' &&
          desktopCursors.drawerTab === 'pointer' &&
          desktopCursors.quickJumpOption === 'pointer',
        'desktop nav, Control Panel sub-nav tabs, drawer tabs, and quick-jump options must compute cursor pointer, got ' +
          JSON.stringify(desktopCursors),
      );
      assert(
        desktopCursors.drawerBackdrop === 'default' &&
          desktopCursors.quickJumpBackdrop === 'default' &&
          desktopCursors.themeSelect === 'default' &&
          desktopCursors.disabledBtnCursor === 'default' &&
          desktopCursors.disabledTabCursor === 'default',
        'modal/drawer backdrops, <select> dropdowns, and disabled buttons/tabs must compute cursor default, got ' +
          JSON.stringify(desktopCursors),
      );

      await page.keyboard.press('Escape');
      await waitUntil(
        async () => !(await page.locator('[data-testid="quick-jump-modal"]').isVisible()),
        5000,
        'Escape closes topmost QuickJumpModal',
      );
      assert(
        await page.locator('#diff-backup-drawer-title').isVisible(),
        'Escape inside QuickJumpModal must not dismiss underlying DiffBackupDrawer',
      );
      await page.keyboard.press('Escape');
      await waitUntil(
        async () => !(await page.locator('#diff-backup-drawer-title').isVisible()),
        5000,
        'second Escape closes DiffBackupDrawer',
      );

      // M1: Navigating back to /control without ?tab= resets activeTab to preferences.
      await page.locator('nav[aria-label="Dashboard sections"] a').filter({ hasText: 'Control Panel' }).click();
      await waitUntil(
        async () => (await page.locator('[data-control-tab="preferences"]').getAttribute('aria-selected')) === 'true',
        5000,
        'bare /dashboard/control resets activeTab to preferences',
      );

      // Nested #savings inside collapsed 'history' on Overview: QuickJump expands both ancestor and child.
      await page.evaluate(() =>
        localStorage.setItem('locaility.dashboard.collapsed', JSON.stringify({ history: true, savings: true })),
      );
      await page.keyboard.press('Control+k');
      await page.waitForSelector('[data-testid="quick-jump-modal"]', { state: 'visible', timeout: 10000 });
      await page.fill('[data-testid="quick-jump-input"]', 'savings history');
      await page.keyboard.press('Enter');
      await page.waitForSelector('[data-section-id="savings"]', { timeout: 15000 });
      await waitUntil(
        async () =>
          (await page.locator('[data-section-id="history"] > .card-head button[aria-controls]').getAttribute('aria-expanded')) ===
            'true' &&
          (await page.locator('[data-section-id="savings"] > .card-head button[aria-controls]').getAttribute('aria-expanded')) ===
            'true',
        10000,
        'nested savings jump expands both history and savings cards',
      );
      await page.evaluate(() => localStorage.removeItem('locaility.dashboard.collapsed'));

      const overviewCursors = await page.evaluate(() => ({
        rangePill: document.querySelector('#ranges button')
          ? getComputedStyle(document.querySelector('#ranges button')).cursor
          : null,
        rangeSummary: document.querySelector('#rangepop > summary')
          ? getComputedStyle(document.querySelector('#rangepop > summary')).cursor
          : null,
        sectionJump: document.querySelector('[data-jump-section]')
          ? getComputedStyle(document.querySelector('[data-jump-section]')).cursor
          : null,
      }));
      assert(
        overviewCursors.rangePill === 'pointer' &&
          overviewCursors.rangeSummary === 'pointer' &&
          overviewCursors.sectionJump === 'pointer',
        'Overview segmented range pills, summary disclosure, and section jump buttons must compute cursor pointer, got ' +
          JSON.stringify(overviewCursors),
      );
    } finally {
      await context.close();
    }
  }
}
