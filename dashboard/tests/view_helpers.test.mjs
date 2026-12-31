// dashboard/tests/view_helpers.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import {
	INITIAL_UPCOMING_STATE,
	trimTextLines,
	isScrolledAboveBottom,
	groupLiveSlotsByNode,
	reconcileUpcomingState,
	formatUpcomingHeaderLabel,
	formatUpcomingOptionLabel,
	normalizeUtilityRateInput,
	extractSpeedEnergyMetrics,
	formatProfileTokens,
	formatProfilePrice,
	dedupeSlots,
	formatHardwareSummary,
	locksForNode,
	locksForSlot,
	locksForModel,
	computeStreamDelta,
	extractBlockedDownloadPlan,
	extractRoleChallengers,
	resolveUtilityRateDefaults,
	parseBatchTaskId,
	batchHoldCounts,
	batchQueuedRequestIds,
	normalizeExecutionTier,
	formatTierBadge,
	summarizeCpuSimd,
	summarizeStorageVolumes
} from '../src/lib/utils/view_helpers.ts';

test('trimTextLines preserves trailing newline and drops oldest lines beyond maxLines', () => {
	assert.deepEqual(trimTextLines('', 10), { text: '', trimmedLines: 0 });
	assert.deepEqual(trimTextLines('a\nb\nc', 3), { text: 'a\nb\nc', trimmedLines: 0 });
	assert.deepEqual(trimTextLines('a\nb\nc\n', 3), { text: 'a\nb\nc\n', trimmedLines: 0 });
	assert.deepEqual(trimTextLines('l1\nl2\nl3\nl4\nl5', 3), {
		text: 'l3\nl4\nl5',
		trimmedLines: 2
	});
	assert.deepEqual(trimTextLines('l1\nl2\nl3\nl4\n', 2), {
		text: 'l3\nl4\n',
		trimmedLines: 2
	});
	// Non-positive maxLines defaults to 500
	const fiveHundredTwo = Array.from({ length: 502 }, (_, i) => `row-${i}`).join('\n');
	const res = trimTextLines(fiveHundredTwo, 0);
	assert.equal(res.trimmedLines, 2);
	assert.equal(res.text.startsWith('row-2\n'), true);
});

test('isScrolledAboveBottom uses strict >24px threshold', () => {
	// Exactly 24px above bottom -> still pinned (false)
	assert.equal(isScrolledAboveBottom(500, 276, 200, 24), false);
	// 25px above bottom -> scrolled up (true)
	assert.equal(isScrolledAboveBottom(500, 275, 200, 24), true);
	// At bottom -> pinned (false)
	assert.equal(isScrolledAboveBottom(500, 300, 200, 24), false);
	// Non-finite -> false
	assert.equal(isScrolledAboveBottom(Number.NaN, 0, 200, 24), false);
});

test('groupLiveSlotsByNode handles sectioned multi-node, filtered node, and calm empty states', () => {
	const emptyAll = groupLiveSlotsByNode([], 'all');
	assert.equal(emptyAll.sectioned, false);
	assert.equal(emptyAll.emptyMessage, 'No models actively serving.');

	const emptyWorker = groupLiveSlotsByNode(
		[{ slot: 'slot1', model: 'qwen4', node: 'local', elapsed_ms: 100, tok_per_s: 50 }],
		'worker-gpu'
	);
	assert.equal(emptyWorker.sectioned, false);
	assert.equal(emptyWorker.flatSlots.length, 0);
	assert.equal(emptyWorker.emptyMessage, 'No active feeds on worker-gpu.');

	const multi = groupLiveSlotsByNode(
		[
			{ slot: 'w1', model: 'beta', node: 'worker-gpu', elapsed_ms: 200, tok_per_s: 80 },
			{ slot: 'slot1', model: 'alpha', node: 'local', elapsed_ms: 100, tok_per_s: 120 }
		],
		'all'
	);
	assert.equal(multi.sectioned, true);
	assert.deepEqual(multi.feedNodes, ['local', 'worker-gpu']);
	assert.equal(multi.emptyMessage, '');
});

test('reconcileUpcomingState auto-opens, pins selection across queue shifts, and auto-collapses', () => {
	// 1. Empty initial state stays collapsed
	let st = reconcileUpcomingState(INITIAL_UPCOMING_STATE, [], 0, true);
	assert.equal(st.expanded, false);
	assert.equal(st.selectedRequestId, null);

	// 2. Arriving prompts auto-expand and select first request_id
	st = reconcileUpcomingState(st, ['req-alpha', 'req-beta'], 1, true);
	assert.equal(st.expanded, true);
	assert.equal(st.selectedRequestId, 'req-alpha');

	// 3. User selects req-beta and expands prompt + opens cancel confirm
	st = {
		...st,
		selectedRequestId: 'req-beta',
		pendingCancelId: 'req-beta',
		promptExpanded: true
	};

	// 4. req-alpha leaves queue -> req-beta shifts to #1 and stays selected!
	st = reconcileUpcomingState(st, ['req-beta'], 1, true);
	assert.equal(st.selectedRequestId, 'req-beta');
	assert.equal(st.pendingCancelId, 'req-beta');
	assert.equal(st.promptExpanded, true);

	// 5. req-beta cancelled, 1 interrupted remains -> stays expanded for interrupted dismissal!
	st = reconcileUpcomingState(st, [], 1, true);
	assert.equal(st.expanded, true);
	assert.equal(st.selectedRequestId, null);
	assert.equal(st.pendingCancelId, null);

	// 6. Interrupted dismissed -> total drops from 1 to 0 -> auto-collapses!
	st = reconcileUpcomingState(st, [], 0, true);
	assert.equal(st.expanded, false);

	// 7. Manual user collapse prevents auto-open while items remain
	st = reconcileUpcomingState(st, ['req-1'], 0, true);
	assert.equal(st.expanded, true);
	const manuallyCollapsed = { ...st, expanded: false, userCollapsed: true };
	const nextTick = reconcileUpcomingState(manuallyCollapsed, ['req-1', 'req-2'], 0, true);
	assert.equal(nextTick.expanded, false);

	// 8. Restricted live resets everything
	const restricted = reconcileUpcomingState(st, ['req-1'], 1, false);
	assert.equal(restricted.expanded, false);
	assert.equal(restricted.selectedRequestId, null);
});

test('formatUpcomingHeaderLabel and formatUpcomingOptionLabel match dashboard contract', () => {
	assert.equal(formatUpcomingHeaderLabel(0, 0), 'Upcoming (0 queued)');
	assert.equal(formatUpcomingHeaderLabel(2, 1), 'Upcoming (2 queued, 1 interrupted)');

	const opt = formatUpcomingOptionLabel(
		{
			request_id: 'req-1',
			position: 2,
			model: 'qwen4',
			wait_ms: 65_000,
			agent: 'coder',
			task: 't-9',
			prompt_preview: 'Refactor   the\nqueue   handler'
		},
		1
	);
	assert.equal(opt, '#2 | qwen4 | 1m 5s | coder/t-9 | Refactor the queue handler');
});

test('normalizeUtilityRateInput validates $/kWh, currency, tare_w, and nominal_watts', () => {
	const okRes = normalizeUtilityRateInput({
		costPerKwh: '0.145',
		currency: ' cad ',
		tareW: '18',
		nominalWatts: '900'
	});
	assert.equal(okRes.ok, true);
	if (okRes.ok) {
		assert.deepEqual(okRes.directPayload, {
			cost_per_kwh: 0.145,
			currency: 'CAD',
			tare_w: 18,
			nominal_watts: 900
		});
		assert.deepEqual(okRes.configPatch, {
			'energy.cost_per_kwh': 0.145,
			'energy.currency': 'CAD',
			'energy.ups.tare_w': 18,
			'energy.ups.nominal_watts': 900
		});
	}

	const clearedOptional = normalizeUtilityRateInput({
		costPerKwh: 0,
		currency: 'USD',
		tareW: '',
		nominalWatts: null
	});
	assert.equal(clearedOptional.ok, true);
	if (clearedOptional.ok) {
		assert.equal(clearedOptional.configPatch['energy.ups.tare_w'], null);
		assert.equal(clearedOptional.configPatch['energy.ups.nominal_watts'], null);
	}

	assert.equal(
		normalizeUtilityRateInput({ costPerKwh: '12.5', currency: 'USD' }).ok,
		false
	);
	assert.equal(
		normalizeUtilityRateInput({ costPerKwh: '-0.01', currency: 'USD' }).ok,
		false
	);
	assert.equal(
		normalizeUtilityRateInput({ costPerKwh: '0.15', currency: 'US' }).ok,
		false
	);
	assert.equal(
		normalizeUtilityRateInput({ costPerKwh: '0.15', currency: 'USD', tareW: '-5' }).ok,
		false
	);
	assert.equal(
		normalizeUtilityRateInput({ costPerKwh: '0.15', currency: 'USD', nominalWatts: '0' }).ok,
		false
	);
});

test('extractSpeedEnergyMetrics, profile formatters, hardware summary, and lock selectors', () => {
	assert.deepEqual(extractSpeedEnergyMetrics(null), { wallW: null, jPerTok: null });
	assert.deepEqual(
		extractSpeedEnergyMetrics({ energy: { wall_w: 215.4, j_per_tok: 1.32 } }),
		{ wallW: 215.4, jPerTok: 1.32 }
	);
	assert.deepEqual(
		extractSpeedEnergyMetrics({ avg_wall_w: 180, joules_per_tok: 0.95 }),
		{ wallW: 180, jPerTok: 0.95 }
	);

	assert.equal(formatProfileTokens(null), '-');
	assert.equal(formatProfileTokens(32768), '32K');
	assert.equal(formatProfileTokens(1500), '1500');

	assert.equal(formatProfilePrice(null), '-');
	assert.equal(
		formatProfilePrice({ input_usd_per_1m: 3, output_usd_per_1m: 15 }),
		'$3.00/$15.00'
	);

	assert.deepEqual(dedupeSlots(['slot1', 'slot2', 'slot1', '']), ['slot1', 'slot2']);
	assert.deepEqual(
		formatHardwareSummary({
			gpu_count: 1,
			vram_total_gib: 24,
			cpu_count: 16,
			ram_total_gib: 64,
			disk_free_gib: 120,
			verified: false
		}),
		{
			text: '1 GPU 24 GiB, 16 CPU, 64 GiB RAM, 120 GiB free',
			unverified: true
		}
	);

	const locks = [
		{
			scope: 'global',
			target: null,
			reason: 'Gateway has active requests, queued prompts, or task holds',
			running: 1,
			queued: 0,
			holds: 1
		},
		{
			scope: 'local_host',
			target: null,
			reason: 'Local host has active inference or task holds',
			running: 1,
			queued: 0,
			holds: 1
		},
		{
			scope: 'node',
			target: 'worker-gpu',
			reason: 'Node worker-gpu active',
			running: 1,
			queued: 0,
			holds: 0
		},
		{
			scope: 'slot',
			target: 'slot1',
			reason: 'Slot slot1 running qwen4',
			running: 1,
			queued: 0,
			holds: 0
		},
		{
			scope: 'model',
			target: 'qwen4',
			reason: 'Model qwen4 in use',
			running: 1,
			queued: 0,
			holds: 1
		}
	];
	// Specific targets match their locks while idle workers and unloaded models ignore global summary lock
	assert.equal(locksForNode('local', locks).length, 1);
	assert.equal(locksForNode('local', locks)[0].scope, 'local_host');
	assert.equal(locksForNode('worker-gpu', locks).length, 1);
	assert.deepEqual(locksForNode('worker-idle', locks), []);
	assert.equal(locksForSlot('slot1', 'local', 'qwen4', locks).length, 2);
	assert.equal(locksForModel('qwen4', locks).length, 1);
	assert.deepEqual(locksForModel('unloaded-model', locks), []);
});

test('extractRoleChallengers reads Rust RoleChallengerReport.candidates with challengers fallback', () => {
	const candidate = { id: 'org/challenger', download_gib: 12.4 };
	assert.deepEqual(extractRoleChallengers({ role: 'code', candidates: [candidate] }), [
		candidate
	]);
	assert.deepEqual(extractRoleChallengers({ role: 'code', challengers: [candidate] }), [
		candidate
	]);
	assert.deepEqual(extractRoleChallengers({ role: 'code' }), []);
	assert.deepEqual(extractRoleChallengers(null), []);
});

test('extractBlockedDownloadPlan recovers HTTP 400 blocked fit-check plans and rejects error envelopes', () => {
	const blockedPlan = {
		code: 4,
		repo: 'org/big-model-GGUF',
		capability: 'code',
		download_size_gib: 42.5,
		memory_estimate_gib: 46.0,
		slot_budget_gib: 24.0,
		disk_free_before_gib: 120.0,
		fits: false,
		blocked: [{ code: 4, message: 'estimated memory 46.0 GiB exceeds slot budget 24.0 GiB' }]
	};
	assert.deepEqual(extractBlockedDownloadPlan(blockedPlan), blockedPlan);
	assert.equal(
		extractBlockedDownloadPlan({
			error: { message: "'repo' is required", code: 'invalid_request' }
		}),
		null
	);
	assert.equal(extractBlockedDownloadPlan('HTTP 400'), null);
	assert.equal(extractBlockedDownloadPlan(null), null);
});

test('computeStreamDelta appends suffix for monotonic streaming and replaces on trim or reset', () => {
	assert.deepEqual(computeStreamDelta('hello', 'hello'), { mode: 'noop', suffix: '' });
	assert.deepEqual(computeStreamDelta('', 'first token'), {
		mode: 'replace',
		suffix: 'first token'
	});
	assert.deepEqual(computeStreamDelta('first ', 'first second'), {
		mode: 'append',
		suffix: 'second'
	});
	assert.deepEqual(computeStreamDelta('line1\nline2\n', 'line2\nline3\n'), {
		mode: 'replace',
		suffix: 'line2\nline3\n'
	});
	assert.deepEqual(computeStreamDelta('old stream', ''), {
		mode: 'replace',
		suffix: ''
	});
});

test('resolveUtilityRateDefaults falls back to serverState config when energy.config.ups is null', () => {
	const energyCfgUpsDisabled = {
		cost_per_kwh: 0.145,
		currency: 'cad',
		ups: null
	};
	const rawServerConfig = {
		energy: {
			cost_per_kwh: 0.145,
			currency: 'CAD',
			ups: {
				enabled: false,
				tare_w: 18,
				nominal_watts: 900
			}
		}
	};
	assert.deepEqual(resolveUtilityRateDefaults(energyCfgUpsDisabled, rawServerConfig), {
		costPerKwh: '0.145',
		currency: 'CAD',
		tareW: '18',
		nominalWatts: '900'
	});

	// When user clears tare_w and nominal_watts (null in serverConfig), inputs become ''
	assert.deepEqual(
		resolveUtilityRateDefaults(
			{ cost_per_kwh: 0.12, currency: 'USD', ups: null },
			{ energy: { cost_per_kwh: 0.12, currency: 'USD', ups: {} } }
		),
		{
			costPerKwh: '0.12',
			currency: 'USD',
			tareW: '',
			nominalWatts: ''
		}
	);
});

test('parseBatchTaskId, batchHoldCounts, and batchQueuedRequestIds group multi-node batch subtasks', () => {
	assert.equal(parseBatchTaskId(null), null);
	assert.equal(parseBatchTaskId('   '), null);
	assert.deepEqual(parseBatchTaskId('plain-task-1'), {
		batchId: null,
		subtaskId: 'plain-task-1',
		raw: 'plain-task-1'
	});
	assert.deepEqual(parseBatchTaskId('batch-77:core-impl'), {
		batchId: 'batch-77',
		subtaskId: 'core-impl',
		raw: 'batch-77:core-impl'
	});

	const counts = batchHoldCounts([
		{ task: 'batch-77:core-impl' },
		{ task: 'batch-77:docs-check' },
		{ task: 'plain-task-1' }
	]);
	assert.deepEqual(counts, { 'batch-77': 2 });

	const queued = [
		{ request_id: 'req-1', task: 'batch-77:core-impl' },
		{ request_id: 'req-2', task: 'other:sub' },
		{ request_id: 'req-3', task: 'batch-77:docs-check' }
	];
	assert.deepEqual(batchQueuedRequestIds(queued, 'batch-77'), ['req-1', 'req-3']);
	assert.deepEqual(batchQueuedRequestIds(queued, null), []);
});

test('normalizeExecutionTier, formatTierBadge, summarizeCpuSimd, and summarizeStorageVolumes format 4-tier metadata', () => {
	assert.equal(normalizeExecutionTier(undefined), 'gpu');
	assert.equal(normalizeExecutionTier('gpu-ram-hybrid'), 'hybrid');
	assert.equal(normalizeExecutionTier('CPU'), 'cpu');
	assert.equal(normalizeExecutionTier('nvme-offload'), 'nvme');

	assert.equal(formatTierBadge('hybrid').label, 'HYBRID');
	assert.equal(formatTierBadge('nvme').label, 'NVMe');
	assert.equal(formatTierBadge('cpu').label, 'CPU');
	assert.equal(formatTierBadge('gpu').label, 'GPU');

	assert.deepEqual(
		summarizeCpuSimd({
			avx2: true,
			avx512f: true,
			avx512_vnni: true,
			amx_int8: true,
			numa_nodes: 2,
			est_ram_bw_gb_s: 84.6
		}),
		['AMX', 'AVX-512 VNNI', '2 NUMA', '~85 GB/s RAM']
	);

	assert.deepEqual(
		summarizeStorageVolumes([
			{
				path: '/mnt/nvme',
				device: 'nvme0n1',
				tier: 'nvme',
				rotational: false,
				free_bytes: 1e11,
				est_read_mb_s: 3480.2
			},
			{
				path: '/mnt/archive',
				device: 'sda',
				tier: 'rotational_hdd',
				rotational: true,
				free_bytes: 5e11,
				est_read_mb_s: 145
			}
		]),
		[
			{ key: 'nvme0n1', label: 'NVMe nvme0n1 3480 MB/s', isSlow: false },
			{ key: 'sda', label: 'HDD sda 145 MB/s', isSlow: true }
		]
	);
});
