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
});
