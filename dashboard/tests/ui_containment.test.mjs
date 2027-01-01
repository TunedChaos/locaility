// dashboard/tests/ui_containment.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const SRC_ROOT = path.resolve(__dirname, '../src');

function readSrc(relPath) {
	return fs.readFileSync(path.join(SRC_ROOT, relPath), 'utf8');
}

test('CollapsibleCard retains w-full when collapsed so self-start never shrinks flex-col cards horizontally', () => {
	const card = readSrc('lib/components/shell/CollapsibleCard.svelte');
	assert.match(
		card,
		/class="card[^"]*\bw-full\b[^"]*\bmin-w-0\b/,
		'CollapsibleCard <section> must include w-full and min-w-0 so collapsed cards keep 100% row width'
	);
});

test('UpsStatusCard, TagListField, and ModelDownloadPlanCard enforce min-w-0 and anywhere word-wrap containment', () => {
	const ups = readSrc('lib/components/energy/UpsStatusCard.svelte');
	assert.match(
		ups,
		/\[overflow-wrap:anywhere\]/,
		'UpsStatusCard must wrap unbroken UPower device paths inside its tile'
	);
	assert.match(ups, /\bmin-w-0\b/, 'UpsStatusCard stat tiles must declare min-w-0');

	const tags = readSrc('lib/components/control/TagListField.svelte');
	assert.match(
		tags,
		/whitespace-normal[^"]*\[overflow-wrap:anywhere\]|\[overflow-wrap:anywhere\][^"]*whitespace-normal/,
		'TagListField badges must wrap long hostnames/URLs inside parent card'
	);

	const dlPlan = readSrc('lib/components/models/ModelDownloadPlanCard.svelte');
	assert.match(
		dlPlan,
		/\[overflow-wrap:anywhere\]/,
		'ModelDownloadPlanCard must wrap long Hugging Face repo IDs and blocked reasons'
	);
});

test('Control Panel exposes unified RouterControlCard (including ewma_alpha, min_mature_samples, discovery trust) and 5-hook + 7-MCP HooksMcpControlCard', () => {
	const routerCardPath = path.join(SRC_ROOT, 'lib/components/control/RouterControlCard.svelte');
	const hooksMcpPath = path.join(SRC_ROOT, 'lib/components/control/HooksMcpControlCard.svelte');

	assert.equal(fs.existsSync(routerCardPath), true, 'RouterControlCard.svelte missing');
	assert.equal(fs.existsSync(hooksMcpPath), true, 'HooksMcpControlCard.svelte missing');

	const routerCard = fs.readFileSync(routerCardPath, 'utf8');
	assert.match(routerCard, /router\.cost_profile/);
	assert.match(routerCard, /router\.ewma_alpha/);
	assert.match(routerCard, /router\.min_mature_samples/);
	assert.match(routerCard, /router\.discovery\.trusted_hf_orgs/);
	assert.match(routerCard, /router\.discovery\.strict_stage_gguf_header/);

	const hooksMcp = fs.readFileSync(hooksMcpPath, 'utf8');
	assert.match(hooksMcp, /mcp_install/);
	assert.match(hooksMcp, /hooks_audit/);

	const gwPanel = readSrc('lib/components/control/GatewaySecurityPanel.svelte');
	assert.match(gwPanel, /RouterControlCard/);

	const sysPanel = readSrc('lib/components/control/SystemRulesServicesPanel.svelte');
	assert.match(sysPanel, /HooksMcpControlCard/);

	const fitPanel = readSrc('lib/components/models/FleetFitCalibratePanel.svelte');
	assert.match(fitPanel, /\[overflow-wrap:anywhere\]/);
	assert.match(fitPanel, /\bmin-w-0\b/);
	assert.match(fitPanel, /\/admin\/find\/fit/);
	assert.match(fitPanel, /\/admin\/bench\/calibrate/);

	const storagePanel = readSrc('lib/components/control/StorageEnginesControlPanel.svelte');
	assert.match(storagePanel, /\[overflow-wrap:anywhere\]/);
	assert.match(storagePanel, /\bmin-w-0\b/);
	assert.match(storagePanel, /storage_pools/);
	assert.match(storagePanel, /resources\.cgroup_sandbox/);
	assert.match(storagePanel, /resources\.max_swap_delta_gib/);

	assert.match(routerCard, /router\.default_urgency/);
	assert.match(routerCard, /router\.interactive_max_latency_s/);

	const facetCard = readSrc('lib/components/models/FacetLeaderboardCard.svelte');
	assert.match(facetCard, /\[overflow-wrap:anywhere\]/);
	assert.match(facetCard, /\bmin-w-0\b/);
	assert.match(facetCard, /action:\s*'harvest'/);
	assert.match(facetCard, /id:\s*'engineering'/);
	assert.match(facetCard, /id:\s*'game'/);
	assert.match(facetCard, /id:\s*'security'/);
	assert.match(facetCard, /id:\s*'office'/);

	const bridgesCardPath = path.join(SRC_ROOT, 'lib/components/control/CompanionBridgesCard.svelte');
	assert.equal(fs.existsSync(bridgesCardPath), true, 'CompanionBridgesCard.svelte missing');
	const bridgesCard = fs.readFileSync(bridgesCardPath, 'utf8');
	assert.match(bridgesCard, /id="ctrl-sys-companion-bridges"/);
	assert.match(bridgesCard, /\bmin-w-0\b/);
	assert.match(bridgesCard, /\[overflow-wrap:anywhere\]/);
	assert.match(bridgesCard, /bridge_wire/);
	assert.match(bridgesCard, /bridge_remove/);
	assert.match(bridgesCard, /allow_commercial_addon/);
	assert.match(sysPanel, /CompanionBridgesCard/);
});

test('app.css enforces pointer cursor on enabled interactive buttons/links/tabs/options/disclosures while modal backdrops keep cursor-default', () => {
	const appCss = readSrc('app.css');
	assert.match(
		appCss,
		/@layer\s+base\s*\{[\s\S]*?a\[href\]:not\(\[aria-disabled='true'\]\)[\s\S]*?summary:not\(\[aria-disabled='true'\]\)[\s\S]*?button:not\(:disabled\):not\(\[aria-disabled='true'\]\)[\s\S]*?\[role='button'\]:not\(:disabled\):not\(\[aria-disabled='true'\]\)[\s\S]*?\[role='tab'\]:not\(:disabled\):not\(\[aria-disabled='true'\]\)[\s\S]*?\[role='menuitem'\]:not\(:disabled\):not\(\[aria-disabled='true'\]\)[\s\S]*?\[role='option'\]:not\(:disabled\):not\(\[aria-disabled='true'\]\)[\s\S]*?cursor:\s*pointer;/,
		'app.css must declare an @layer base cursor: pointer rule for enabled buttons, links, tabs, options, menu items, and disclosures'
	);
	assert.match(
		appCss,
		/button:is\(:disabled,\s*\[aria-disabled='true'\]\)[\s\S]*?cursor:\s*default;/,
		'app.css must declare cursor: default for disabled buttons and interactive roles'
	);
	assert.match(
		appCss,
		/\.btn:is\(\.btn-disabled,\s*:disabled,\s*\[disabled\],\s*\[aria-disabled='true'\]\)\s*\{\s*cursor:\s*default;\s*\}/,
		'app.css must normalize disabled DaisyUI .btn computed cursor to default'
	);

	const quickJump = readSrc('lib/components/shell/QuickJumpModal.svelte');
	assert.match(
		quickJump,
		/data-testid="quick-jump-backdrop"[\s\S]{0,120}\bcursor-default\b/,
		'QuickJumpModal dimmed backdrop button must declare cursor-default'
	);

	const mobileDrawer = readSrc('lib/components/shell/MobileNavDrawer.svelte');
	assert.match(
		mobileDrawer,
		/data-testid="mobile-nav-backdrop"[\s\S]{0,120}\bcursor-default\b/,
		'MobileNavDrawer dimmed backdrop button must declare cursor-default'
	);

	const diffDrawer = readSrc('lib/components/control/DiffBackupDrawer.svelte');
	assert.match(
		diffDrawer,
		/aria-label="Close drawer backdrop"[\s\S]{0,120}\bcursor-default\b/,
		'DiffBackupDrawer dimmed backdrop button must declare cursor-default'
	);
});
