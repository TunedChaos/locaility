// dashboard/tests/navigation.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
	PRIMARY_ROUTES,
	CONTROL_TABS,
	PAGE_SECTIONS,
	CONTROL_TAB_SECTIONS,
	resolveControlTabFromUrl,
	countDirtyByControlTab,
	expandChainForSection,
	searchJumpTargets,
	applyManyCollapsed,
	areAllIdsCollapsed
} from '../src/lib/utils/nav_catalog.ts';

test('PRIMARY_ROUTES and CONTROL_TABS expose all 7 primary routes (including API Reference) and 6 control domains with shortLabels', () => {
	assert.equal(PRIMARY_ROUTES.length, 7);
	assert.deepEqual(
		PRIMARY_ROUTES.map((r) => r.key),
		['overview', 'live', 'nodes', 'models', 'energy', 'control', 'api']
	);
	for (const r of PRIMARY_ROUTES) {
		assert.ok(r.shortLabel.length > 0 && r.shortLabel.length <= r.label.length);
	}

	assert.equal(CONTROL_TABS.length, 6);
	assert.deepEqual(
		CONTROL_TABS.map((t) => t.id),
		['preferences', 'gateway', 'nodes', 'models', 'energy', 'system']
	);
	for (const t of CONTROL_TABS) {
		assert.ok(t.shortLabel.length > 0 && t.shortLabel.length <= t.label.length);
	}
});

test('resolveControlTabFromUrl parses valid ?tab=, infers tab from #ctrl-* hash, and rejects malformed inputs safely', () => {
	assert.deepEqual(resolveControlTabFromUrl('?tab=gateway'), {
		tab: 'gateway',
		sectionId: null
	});
	assert.deepEqual(resolveControlTabFromUrl('?tab=bogus', '#ctrl-energy-ups-policy'), {
		tab: 'energy',
		sectionId: 'ctrl-energy-ups-policy'
	});
	assert.deepEqual(resolveControlTabFromUrl('', 'ctrl-sys-hooks-mcp'), {
		tab: 'system',
		sectionId: 'ctrl-sys-hooks-mcp'
	});
	assert.deepEqual(resolveControlTabFromUrl('?tab=unknown', '#evil"selector<script>'), {
		tab: 'preferences',
		sectionId: null
	});
});

test('countDirtyByControlTab tallies draft config paths, setup options, and preferences into owning Control tabs', () => {
	const counts = countDirtyByControlTab(
		[
			'router.ewma_alpha',
			'gateway.idle_timeout_s',
			'nodes.worker1.url',
			'models_cleanup.prune_unused',
			'energy.cost_per_kwh',
			'webhooks'
		],
		{ router_cost_profile: 'quality' },
		{ cloud_fallback: 'never' }
	);
	assert.deepEqual(counts, {
		preferences: 2,
		gateway: 2,
		nodes: 1,
		models: 1,
		energy: 1,
		system: 1
	});
});

test('expandChainForSection includes ancestor container IDs for nested cards and validates known IDs', () => {
	assert.deepEqual(expandChainForSection('savings'), ['history', 'savings']);
	assert.deepEqual(expandChainForSection('routing-sources'), ['history', 'routing-sources']);
	assert.deepEqual(expandChainForSection('ctrl-gw-router'), ['ctrl-gw-router']);
	assert.deepEqual(expandChainForSection('nonexistent-id'), []);
});

test('searchJumpTargets finds pages, Control tabs, cards, and deep setting keywords', () => {
	const all = searchJumpTargets('');
	assert.ok(all.length >= 12, 'empty query should return top-level pages and control tabs');

	const ewmaHits = searchJumpTargets('ewma');
	assert.ok(ewmaHits.length > 0);
	assert.equal(ewmaHits[0].sectionId, 'ctrl-gw-router');
	assert.equal(ewmaHits[0].controlTab, 'gateway');

	const upsHits = searchJumpTargets('ups');
	assert.ok(upsHits.some((h) => h.route === '/energy'));
	assert.ok(upsHits.some((h) => h.sectionId === 'ctrl-energy-ups-policy'));

	const mcpHits = searchJumpTargets('windsurf');
	assert.ok(mcpHits.some((h) => h.sectionId === 'ctrl-sys-rules-hooks' || h.sectionId === 'ctrl-sys-hooks-mcp'));
});

test('applyManyCollapsed and areAllIdsCollapsed batch-toggle section collapse maps cleanly', () => {
	const ids = PAGE_SECTIONS.models.map((s) => s.id);
	assert.equal(areAllIdsCollapsed({}, ids), false);

	const collapsedMap = applyManyCollapsed({ unrelated: false }, ids, true);
	assert.equal(areAllIdsCollapsed(collapsedMap, ids), true);
	assert.equal(collapsedMap.unrelated, false);

	const expandedMap = applyManyCollapsed(collapsedMap, ids, false);
	assert.equal(areAllIdsCollapsed(expandedMap, ids), false);

	for (const tab of Object.keys(CONTROL_TAB_SECTIONS)) {
		assert.ok(CONTROL_TAB_SECTIONS[tab].length >= 2, `control tab ${tab} should list its cards`);
	}
});

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const SRC_ROOT = path.resolve(__dirname, '../src');
function readSrc(relPath) {
	return fs.readFileSync(path.join(SRC_ROOT, relPath), 'utf8');
}

test('3-tier responsive shell keeps theme-picker unique, pins medium AppNav below AppHeader, and provides MobileNavDrawer', () => {
	assert.equal(
		fs.existsSync(path.join(SRC_ROOT, 'lib/components/shell/NavIcon.svelte')),
		true,
		'NavIcon.svelte must exist'
	);
	assert.equal(
		fs.existsSync(path.join(SRC_ROOT, 'lib/components/shell/MobileNavDrawer.svelte')),
		true,
		'MobileNavDrawer.svelte must exist'
	);

	const header = readSrc('lib/components/shell/AppHeader.svelte');
	const drawer = readSrc('lib/components/shell/MobileNavDrawer.svelte');
	const nav = readSrc('lib/components/shell/AppNav.svelte');
	const layout = readSrc('routes/+layout.svelte');

	assert.match(header, /data-testid="mobile-nav-toggle"/);
	assert.match(header, /data-testid="quick-jump-trigger"/);
	assert.match(header, /data-testid="theme-picker"/);
	assert.doesNotMatch(
		drawer,
		/data-testid="theme-picker"/,
		'MobileNavDrawer must use mobile-theme-picker to avoid strict-mode collision'
	);
	assert.match(drawer, /data-testid="mobile-theme-picker"/);
	assert.match(nav, /aria-label="Dashboard sections"/);
	assert.match(nav, /hidden sm:block/);
	assert.match(nav, /--app-header-h/);
	assert.match(layout, /--sticky-top-offset/);
});

test('PageSectionsBar, QuickJumpModal, BackToTopButton, and cross-page Configure deep-links are wired across views', () => {
	for (const rel of [
		'lib/components/shell/PageSectionsBar.svelte',
		'lib/components/shell/QuickJumpModal.svelte',
		'lib/components/shell/BackToTopButton.svelte'
	]) {
		assert.equal(fs.existsSync(path.join(SRC_ROOT, rel)), true, `${rel} must exist`);
	}

	const sectionsBar = readSrc('lib/components/shell/PageSectionsBar.svelte');
	const quickJump = readSrc('lib/components/shell/QuickJumpModal.svelte');
	const backTop = readSrc('lib/components/shell/BackToTopButton.svelte');
	const card = readSrc('lib/components/shell/CollapsibleCard.svelte');
	const layout = readSrc('routes/+layout.svelte');

	assert.match(sectionsBar, /data-testid="page-sections-bar"/);
	assert.match(sectionsBar, /data-testid="sections-collapse-all"/);
	assert.match(quickJump, /data-testid="quick-jump-modal"/);
	assert.match(quickJump, /data-testid="quick-jump-input"/);
	assert.match(backTop, /data-testid="back-to-top"/);
	assert.match(card, /\bscroll-mt-sticky\b/);
	assert.match(layout, /QuickJumpModal/);
	assert.match(layout, /BackToTopButton/);

	const upsCard = readSrc('lib/components/energy/UpsStatusCard.svelte');
	const scorecards = readSrc('lib/components/models/ScorecardsTable.svelte');
	const inventory = readSrc('lib/components/models/ModelsInventory.svelte');
	const nodesPage = readSrc('routes/nodes/+page.svelte');
	const livePage = readSrc('routes/live/+page.svelte');

	assert.match(upsCard, /\?tab=energy#ctrl-energy-ups-policy/);
	assert.match(scorecards, /\?tab=gateway#ctrl-gw-router/);
	assert.match(inventory, /\?tab=models#ctrl-models-cleanup/);
	assert.match(nodesPage, /\?tab=nodes#ctrl-nodes-discovery/);
	assert.match(livePage, /\?tab=gateway#ctrl-gw-tunables/);
});

test('Control Panel domain navigation is sticky, responsive across mobile/tablet/desktop, badges dirty tabs, and syncs ?tab=', () => {
	const ctrlPage = readSrc('routes/control/+page.svelte');
	assert.match(ctrlPage, /data-testid="control-sticky-bar"/);
	assert.match(ctrlPage, /data-testid="control-domain-select"/);
	assert.match(ctrlPage, /role="tablist"/);
	assert.match(ctrlPage, /aria-label="Control Panel domains"/);
	assert.match(ctrlPage, /data-control-tab=/);
	assert.match(ctrlPage, /--sticky-top-offset/);
	assert.match(ctrlPage, /--ctrl-bar-h/);
	assert.match(ctrlPage, /resolveControlTabFromUrl/);
	assert.match(ctrlPage, /countDirtyByControlTab/);
	assert.match(ctrlPage, /PageSectionsBar/);
});

test('countDirtyByControlTab maps all top-level and cross-namespace Control Panel field paths to their actual UI tab', () => {
	const counts = countDirtyByControlTab(
		[
			'default_model',
			'threads',
			'nice',
			'load_timeout',
			'busy_timeout',
			'no_gpu_pinning',
			'profile_posture',
			'model_profiles.qwen4.temperature',
			'storage_pools',
			'resources.cgroup_sandbox',
			'resources.max_swap_delta_gib',
			'gateway.node_health_interval_s',
			'gateway.node_health_timeout_s',
			'gateway.node_failure_threshold',
			'rules.max_send_backs',
			'resources.preset',
			'dashboard.live_max_lines'
		],
		{},
		{}
	);
	assert.deepEqual(counts, {
		preferences: 0,
		gateway: 3,
		nodes: 3,
		models: 11,
		energy: 0,
		system: 0
	});
});

test('stacked modal Escape isolation, viewport resize body-unlock, dynamic UnsavedChangesBar clearance, root scroll-padding sync, and ARIA tablist/combobox contracts', () => {
	const quickJump = readSrc('lib/components/shell/QuickJumpModal.svelte');
	const mobileDrawer = readSrc('lib/components/shell/MobileNavDrawer.svelte');
	const layout = readSrc('routes/+layout.svelte');
	const backTop = readSrc('lib/components/shell/BackToTopButton.svelte');
	const unsavedBar = readSrc('lib/components/control/UnsavedChangesBar.svelte');
	const ctrlPage = readSrc('routes/control/+page.svelte');
	const appCss = readSrc('app.css');

	// C1: stopImmediatePropagation, z-index ordering above DiffBackupDrawer, and modifier guards
	assert.match(quickJump, /stopImmediatePropagation\(\)/);
	assert.match(quickJump, /z-\[60\]/);
	assert.match(mobileDrawer, /stopImmediatePropagation\(\)/);
	assert.match(mobileDrawer, /z-\[55\]/);
	assert.match(layout, /!e\.shiftKey\s*&&\s*!e\.altKey/);
	assert.match(layout, /e\.repeat/);
	const diffIdx = layout.indexOf('<DiffBackupDrawer');
	const qjIdx = layout.indexOf('<QuickJumpModal');
	assert.ok(diffIdx > 0 && qjIdx > diffIdx, 'QuickJumpModal must mount after DiffBackupDrawer in +layout.svelte');

	// C2: crossing >= 40rem (sm) closes mobileNavOpen so body overflow never stays locked
	assert.match(layout, /matchMedia\(['"]\(min-width:\s*40rem\)['"]\)/);

	// I1: dynamic --unsaved-bar-h height clearance between UnsavedChangesBar and BackToTopButton
	assert.match(unsavedBar, /offsetHeight/);
	assert.match(backTop, /--unsaved-bar-h/);

	// I3: root documentElement CSS var sync without double scroll-padding + scroll-margin addition
	assert.match(layout, /document\.documentElement\.style/);
	assert.match(layout, /setProperty\(['"]--sticky-top-offset['"]/);
	assert.match(ctrlPage, /document\.documentElement\.style\.setProperty\(['"]--ctrl-bar-h['"]/);
	assert.doesNotMatch(
		appCss,
		/\.scroll-mt-sticky\s*\{\s*scroll-margin-top:\s*calc\(/,
		'scroll-mt-sticky must not duplicate html scroll-padding-top offset'
	);

	// I4 + M1 + hash effect loop prevention: ARIA combobox/listbox, ARIA tablist/tabpanel + ArrowLeft/ArrowRight, unconditional URL tab sync, and untrack on hash jump
	assert.match(quickJump, /role="combobox"/);
	assert.match(quickJump, /aria-activedescendant=/);
	assert.match(quickJump, /<li role="none">/);
	assert.match(ctrlPage, /role="tabpanel"/);
	assert.match(ctrlPage, /aria-controls="control-tabpanel"/);
	assert.match(ctrlPage, /ArrowRight/);
	assert.doesNotMatch(ctrlPage, /if \(search\.includes\('tab='\)/);
	assert.match(layout, /untrack\(/);
	assert.match(ctrlPage, /untrack\(/);
});
