// dashboard/tests/mode_helpers.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
	isSpecializedRuntime,
	formatRuntimeLabel,
	formatUrgencyBadge,
	resolveQueueModelModes
} from '../src/lib/utils/mode_helpers.ts';
import { filterScorecardRows } from '../src/lib/utils/scorecard_helpers.ts';

test('isSpecializedRuntime and formatRuntimeLabel omit default llamacpp/static and surface specialized engines', () => {
	assert.equal(isSpecializedRuntime(null), false);
	assert.equal(isSpecializedRuntime(''), false);
	assert.equal(isSpecializedRuntime('llamacpp'), false);
	assert.equal(isSpecializedRuntime('llama.cpp'), false);
	assert.equal(isSpecializedRuntime('static'), false);
	assert.equal(formatRuntimeLabel('llamacpp'), null);

	for (const rt of ['ik_llamacpp', 'bitnet', 'ktransformers', 'airllm', 'vllm', 'sglang', 'mlx']) {
		assert.equal(isSpecializedRuntime(rt), true);
		assert.equal(formatRuntimeLabel(`  ${rt.toUpperCase()} `), rt);
	}
});

test('formatUrgencyBadge formats interactive, normal, and background urgency levels cleanly', () => {
	assert.equal(formatUrgencyBadge(null), null);
	assert.equal(formatUrgencyBadge(''), null);
	assert.equal(formatUrgencyBadge('bogus'), null);

	const inter = formatUrgencyBadge('Interactive');
	assert.equal(inter?.urgency, 'interactive');
	assert.equal(inter?.label, 'interactive');
	assert.match(inter?.classes ?? '', /urg-interactive/);

	const norm = formatUrgencyBadge('normal');
	assert.equal(norm?.urgency, 'normal');
	assert.match(norm?.classes ?? '', /urg-normal/);

	const bg = formatUrgencyBadge('BACKGROUND');
	assert.equal(bg?.urgency, 'background');
	assert.match(bg?.classes ?? '', /urg-background/);
});

test('resolveQueueModelModes prioritizes active serving modes and marks eligible fallback modes muted', () => {
	const active = resolveQueueModelModes({
		execution_modes: ['hybrid', 'gpu'],
		eligible_modes: ['hybrid', 'gpu', 'cpu'],
		runtime: 'ktransformers'
	});
	assert.deepEqual(active, {
		modes: ['hybrid', 'gpu'],
		muted: false,
		runtime: 'ktransformers'
	});

	const idleEligible = resolveQueueModelModes({
		execution_modes: [],
		eligible_modes: ['nvme', 'cpu'],
		runtime: 'llamacpp'
	});
	assert.deepEqual(idleEligible, {
		modes: ['nvme', 'cpu'],
		muted: true,
		runtime: null
	});

	assert.deepEqual(resolveQueueModelModes(null), {
		modes: [],
		muted: false,
		runtime: null
	});
});

test('filterScorecardRows filters by execution_mode alongside node and task_tier', () => {
	const rows = [
		{
			node_id: 'local',
			hardware_fingerprint: 'fp_1',
			model_id: 'qwen4',
			task_tier: 'large',
			execution_mode: 'gpu',
			alpha: 8,
			beta: 2,
			posterior_mean: 0.8,
			posterior_std: 0.1,
			effective_samples: 10,
			ewma_latency_ms: 900,
			ewma_tok_s: 140,
			ewma_wh: 0.05,
			ewma_cloud_reviews: 0,
			total_runs: 10,
			escalations: 1,
			escalation_rate: 0.1,
			is_seeded: true,
			prior_source: 'calibrate',
			last_used_at: null,
			updated_at: '2026-12-30T00:00:00Z'
		},
		{
			node_id: 'local',
			hardware_fingerprint: 'fp_1',
			model_id: 'qwen-moe',
			task_tier: 'large',
			execution_mode: 'hybrid',
			alpha: 7,
			beta: 3,
			posterior_mean: 0.7,
			posterior_std: 0.12,
			effective_samples: 10,
			ewma_latency_ms: 1400,
			ewma_tok_s: 62,
			ewma_wh: 0.07,
			ewma_cloud_reviews: 0,
			total_runs: 5,
			escalations: 0,
			escalation_rate: 0,
			is_seeded: true,
			prior_source: 'calibrate',
			last_used_at: null,
			updated_at: '2026-12-30T00:00:00Z'
		}
	];

	assert.equal(filterScorecardRows(rows, 'all', 'all').length, 2);
	assert.equal(filterScorecardRows(rows, 'all', 'all', 'all').length, 2);
	assert.deepEqual(
		filterScorecardRows(rows, 'all', 'large', 'hybrid').map((r) => r.model_id),
		['qwen-moe']
	);
	assert.equal(filterScorecardRows(rows, 'all', 'large', 'nvme').length, 0);
});

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const SRC_ROOT = path.resolve(__dirname, '../src');
function readSrc(relPath) {
	return fs.readFileSync(path.join(SRC_ROOT, relPath), 'utf8');
}

test('QueueAndHoldsCard, UpcomingQueuePanel, LiveSlotColumn, Overview, ScorecardsTable, and ModelsInventory render mode, runtime, and urgency badges', () => {
	assert.equal(
		fs.existsSync(path.join(SRC_ROOT, 'lib/components/shell/ModeBadges.svelte')),
		true,
		'ModeBadges.svelte must exist'
	);

	const queueCard = readSrc('lib/components/live/QueueAndHoldsCard.svelte');
	const upcomingPanel = readSrc('lib/components/live/UpcomingQueuePanel.svelte');
	const liveCol = readSrc('lib/components/live/LiveSlotColumn.svelte');
	const overviewPage = readSrc('routes/+page.svelte');
	const scorecardsTable = readSrc('lib/components/models/ScorecardsTable.svelte');
	const modelsInv = readSrc('lib/components/models/ModelsInventory.svelte');

	assert.match(queueCard, /ModeBadges/);
	assert.match(queueCard, /default_urgency/);
	assert.match(queueCard, /cost_profile/);
	assert.match(queueCard, /resolveQueueModelModes/);

	assert.match(upcomingPanel, /ModeBadges/);
	assert.match(upcomingPanel, /selectedEntry\.urgency/);

	assert.match(liveCol, /slot\.execution_mode\s*\|\|\s*slot\.device/);
	assert.match(liveCol, /formatRuntimeLabel|ModeBadges/);
	assert.match(liveCol, /formatUrgencyBadge|ModeBadges/);

	assert.match(overviewPage, /ModeBadges/);
	assert.match(scorecardsTable, /ModeBadges/);
	assert.match(scorecardsTable, /data-testid="scorecards-mode-filter"/);
	assert.match(modelsInv, /ModeBadges/);
});
