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
	assert.match(facetCard, /filterFacetScorecardRows/);
	assert.match(facetCard, /ewma_wh/);
	assert.match(facetCard, /execution_mode/);
	assert.match(facetCard, /row\.hardware_fingerprint/);

	const prunePanel = readSrc('lib/components/models/ModelPrunePanel.svelte');
	assert.match(prunePanel, /\bmin-w-0\b/);
	assert.match(prunePanel, /\[overflow-wrap:anywhere\]/);
	assert.match(prunePanel, /dominated/);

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

test('Live Streams lays out multi-node feeds and wide single-slot Prompt/Output panes side-by-side based on card container width', () => {
	const livePage = readSrc('routes/live/+page.svelte');
	assert.match(
		livePage,
		/id="live-grid"\s+class="@container\/live-grid\s+min-w-0"/,
		'#live-grid must declare a named @container/live-grid with min-w-0'
	);
	assert.doesNotMatch(
		livePage,
		/auto-fill/,
		'Live Streams grids must use auto-fit instead of auto-fill so single feeds do not leave blank half-card tracks'
	);
	assert.match(
		livePage,
		/live-node-sections[^"]*\bgrid\b[^"]*@min-\[936px\]\/live-grid:grid-cols-2/,
		'Sectioned multi-node wrapper must switch to a multi-column grid when the Live Streams card is wide enough'
	);
	assert.match(
		livePage,
		/repeat\(auto-fit,minmax\(min\(100%,460px\),1fr\)\)/,
		'Slot grids must use auto-fit tracks sized to at least 460px (clamped to 100%)'
	);

	const liveSlot = readSrc('lib/components/live/LiveSlotColumn.svelte');
	assert.match(
		liveSlot,
		/@container\/slot\b[^"]*\bmin-w-0\b/,
		'LiveSlotColumn must declare a named @container/slot with min-w-0'
	);
	assert.match(
		liveSlot,
		/live-panes[^"]*\bgrid\b[^"]*@min-\[880px\]\/slot:grid-cols-2/,
		'LiveSlotColumn must place Prompt and Output panes side-by-side when a single slot card spans wide containers'
	);
	assert.match(
		liveSlot,
		/\[overflow-wrap:anywhere\]/,
		'LiveSlotColumn must wrap unbroken tokens and task strings inside grid columns'
	);
});

test('Nodes, Upcoming, Queue, Overview, and Energy cards use container-responsive grids and Svelte 5 attachments', () => {
	const nodesPage = readSrc('routes/nodes/+page.svelte');
	assert.match(
		nodesPage,
		/id="nodes"\s+class="@container\/nodes\s+min-w-0"/,
		'Nodes container must declare @container/nodes with min-w-0'
	);
	assert.match(
		nodesPage,
		/node-list[^"]*\bgrid\b[^"]*repeat\(auto-fit,minmax\(min\(100%,540px\),1fr\)\)/,
		'Nodes list must lay out multi-node cards side-by-side via auto-fit'
	);

	const upcoming = readSrc('lib/components/live/UpcomingQueuePanel.svelte');
	assert.match(
		upcoming,
		/@container\/upcoming\b/,
		'UpcomingQueuePanel must declare @container/upcoming'
	);
	assert.match(
		upcoming,
		/@min-\[900px\]\/upcoming:grid-cols-\[minmax\(260px,340px\)_minmax\(0,1fr\)\]/,
		'UpcomingQueuePanel must pair the clickable queue rail beside the prompt preview on wide cards'
	);

	const queueCard = readSrc('lib/components/live/QueueAndHoldsCard.svelte');
	assert.match(
		queueCard,
		/pool-list[^"]*\bgrid\b[^"]*repeat\(auto-fit,minmax\(min\(100%,360px\),1fr\)\)/,
		'QueueAndHoldsCard pool-list must use auto-fit columns'
	);
	assert.match(
		queueCard,
		/queue-compact-tables[^"]*\bgrid\b[^"]*repeat\(auto-fit,minmax\(min\(100%,460px\),1fr\)\)/,
		'QueueAndHoldsCard must pair compact reserveWaiting and taskQueue tables side-by-side when wide'
	);

	const overview = readSrc('routes/+page.svelte');
	assert.match(overview, /@container\/overview\b/, 'Overview must declare @container/overview');
	assert.match(overview, /@min-\[920px\]\/overview:grid-cols-12/, 'Overview bento grids must respond to container width');
	assert.match(
		overview,
		/overview-fleet-nodes[^"]*\bgrid\b[^"]*repeat\(auto-fit,minmax\(min\(100%,280px\),1fr\)\)/,
		'Overview Fleet & Power Snapshot node rows must use an auto-fit grid'
	);

	const energy = readSrc('routes/energy/+page.svelte');
	assert.match(energy, /@container\/energy\b/, 'Energy route must declare @container/energy');
	assert.match(energy, /@min-\[860px\]\/energy:grid-cols-12/, 'Energy bottom cards must respond to container width');

	const monitor = readSrc('lib/components/overview/MonitorForensicsCard.svelte');
	assert.match(monitor, /@container\/monitor\b/, 'MonitorForensicsCard must declare @container/monitor');

	const history = readSrc('lib/components/overview/HistorySection.svelte');
	assert.match(history, /@container\/history\b/, 'HistorySection must declare @container/history');

	const routing = readSrc('lib/components/overview/RoutingHistoryCard.svelte');
	assert.match(routing, /@container\/routing\b/, 'RoutingHistoryCard must declare @container/routing');

	const interrupted = readSrc('lib/components/live/InterruptedPromptsSection.svelte');
	assert.match(
		interrupted,
		/\{@attach\b/,
		'InterruptedPromptsSection must use Svelte 5 {@attach ...} for checkbox indeterminate sync'
	);
	assert.doesNotMatch(
		interrupted,
		/\buse:/,
		'InterruptedPromptsSection must not use deprecated Svelte use: actions'
	);

	const liveCol = readSrc('lib/components/live/LiveSlotColumn.svelte');
	assert.match(liveCol, /data-testid="live-slot-stop"/);
	assert.match(liveCol, /data-testid="live-slot-stop-confirm-bar"/);
	assert.match(liveCol, /expected_request_id/);
	assert.match(liveCol, /loop aborted/);
	assert.match(liveCol, /\bw-full\b[^"]*\bmin-w-0\b.*\[overflow-wrap:anywhere\]/);

	const gwPanel = readSrc('lib/components/control/GatewaySecurityPanel.svelte');
	assert.match(gwPanel, /id="ctrl-gw-loop-guard"/);
	assert.match(gwPanel, /gateway\.loop_guard\.enabled/);
	assert.match(gwPanel, /gateway\.loop_guard\.min_tokens_before_check/);
	assert.match(gwPanel, /gateway\.loop_guard\.reasoning_repeat_threshold/);
	assert.match(gwPanel, /gateway\.loop_guard\.content_repeat_threshold/);
	assert.match(gwPanel, /gateway\.loop_guard\.reasoning_starvation_ratio/);
	assert.match(gwPanel, /gateway\.loop_guard\.post_ttft_stall_timeout_s/);
	assert.match(gwPanel, /\[overflow-wrap:anywhere\]/);

	const prefsPanel = readSrc('lib/components/control/PreferencesPanel.svelte');
	assert.match(prefsPanel, /\bmin-w-0\b/);
	assert.match(prefsPanel, /\[overflow-wrap:anywhere\]/);

	assert.match(overview, /data-testid="overview-loop-aborts"/);
	assert.match(overview, /data-testid="overview-subagent-usage"/);

	const coordCard = readSrc('lib/components/nodes/CoordinatorSelectionCard.svelte');
	assert.match(coordCard, /\bw-full\b[^"]*\bmin-w-0\b/);
	assert.match(coordCard, /\[overflow-wrap:anywhere\]/);
	assert.match(coordCard, /\/admin\/coordinators/);

	const discCard = readSrc('lib/components/control/NodesDiscoveryCard.svelte');
	assert.match(discCard, /gateway\.lan\.enabled/);
	assert.match(discCard, /gateway\.lan\.advertise/);
	assert.match(discCard, /\[overflow-wrap:anywhere\]/);

	const pairingCard = readSrc('lib/components/nodes/PendingWorkerPairingCard.svelte');
	assert.match(pairingCard, /\bw-full\b[^"]*\bmin-w-0\b/);
	assert.match(pairingCard, /\[overflow-wrap:anywhere\]/);
	assert.match(pairingCard, /\/admin\/nodes\/pairing/);
	assert.match(pairingCard, /name_conflict/);
	assert.match(pairingCard, /previously_revoked/);
	assert.match(pairingCard, /revoked-workers-section/);
	assert.match(pairingCard, /pairing-audit-section/);

	const nodeCard = readSrc('lib/components/nodes/NodeCard.svelte');
	assert.match(nodeCard, /\/admin\/nodes\/pairing\/\$\{encodeURIComponent\(worker\.name\)\}\/revoke/);
	assert.match(nodeCard, /revoke-paired-node-/);
});
