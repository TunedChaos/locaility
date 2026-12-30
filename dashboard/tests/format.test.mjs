// dashboard/tests/format.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import {
	ALL_HISTORY_RANGES,
	fmtNum,
	fmtUsd,
	fmtDurationS,
	fmtWaitMs,
	fmtClockTime,
	fmtKwh,
	cleanVersion,
	nodeSort,
	guardVisibleRanges,
	classifyConfigPath,
	locksForConfigPath
} from '../src/lib/utils/format.ts';

test('fmtNum formats nulls, small values, thousands, millions, and negatives', () => {
	assert.equal(fmtNum(null), '-');
	assert.equal(fmtNum(undefined), '-');
	assert.equal(fmtNum(Number.NaN), '-');
	assert.equal(fmtNum(0), '0');
	assert.equal(fmtNum(42.56), '42.6');
	assert.equal(fmtNum(1500), '1.5k');
	assert.equal(fmtNum(2_350_000), '2.4M');
	assert.equal(fmtNum(-12_400), '-12.4k');
});

test('fmtUsd, fmtDurationS, fmtWaitMs, fmtKwh, cleanVersion, fmtClockTime', () => {
	assert.equal(fmtUsd(null), '-');
	assert.equal(fmtUsd(1.08), '$1.0800');
	assert.equal(fmtUsd(12.345, 2), '$12.35');

	assert.equal(fmtDurationS(undefined), '-');
	assert.equal(fmtDurationS(45), '45s');
	assert.equal(fmtDurationS(125), '2m 5s');
	assert.equal(fmtDurationS(3725), '1h 2m');

	assert.equal(fmtWaitMs(null), '-');
	assert.equal(fmtWaitMs(320), '320ms');
	assert.equal(fmtWaitMs(1450), '1.5s');

	assert.equal(fmtKwh(null), '-');
	assert.equal(fmtKwh(1.23456), '1.235 kWh');

	assert.equal(cleanVersion('v0.12.0'), '0.12.0');
	assert.equal(cleanVersion(' V1.2.3 '), '1.2.3');
	assert.equal(cleanVersion(null), '');

	const sampleTs = Math.floor(new Date(2026, 11, 28, 8, 5, 9).getTime() / 1000);
	assert.equal(fmtClockTime(sampleTs, '1h'), '08:05:09');
	assert.equal(fmtClockTime(sampleTs, '24h'), '08:05');
	assert.equal(fmtClockTime(sampleTs, '7d'), '12/28');
	assert.equal(fmtClockTime(sampleTs, '30d'), '12/28');
});

test('nodeSort orders local first then alphabetical', () => {
	const list = ['worker-z', 'worker-a', 'local', 'alpha-node'];
	assert.deepEqual([...list].sort(nodeSort), ['local', 'alpha-node', 'worker-a', 'worker-z']);
	assert.equal(nodeSort('local', 'local'), 0);
});

test('guardVisibleRanges enforces at least 1 visible range and updates activeRange when hidden', () => {
	const hide1m = guardVisibleRanges(ALL_HISTORY_RANGES, ALL_HISTORY_RANGES, '1m', false, '1h');
	assert.equal(hide1m.visibleRanges.includes('1m'), false);
	assert.equal(hide1m.activeRange, '1h');

	const hideActive = guardVisibleRanges(ALL_HISTORY_RANGES, ['5m', '1h', '24h'], '1h', false, '1h');
	assert.deepEqual(hideActive.visibleRanges, ['5m', '24h']);
	assert.equal(hideActive.activeRange, '24h');

	const lastGuard = guardVisibleRanges(ALL_HISTORY_RANGES, ['24h'], '24h', false, '24h');
	assert.deepEqual(lastGuard.visibleRanges, ['24h']);
	assert.equal(lastGuard.activeRange, '24h');
	assert.equal(lastGuard.blocked, true);

	const reEnable = guardVisibleRanges(ALL_HISTORY_RANGES, ['24h'], '5m', true, '24h');
	assert.deepEqual(reEnable.visibleRanges, ['5m', '24h']);
});

test('classifyConfigPath and locksForConfigPath match gateway control locks semantics', () => {
	const activeLocks = [
		{
			scope: 'slot',
			target: 'slot1',
			reason: 'Slot slot1 is running qwen4 (1 in flight)',
			running: 1,
			queued: 0,
			holds: 0
		},
		{
			scope: 'local_host',
			target: null,
			reason: 'Local host has active inference or task holds',
			running: 1,
			queued: 0,
			holds: 0
		},
		{
			scope: 'node',
			target: 'worker.lan',
			reason: 'Node worker.lan has 1 active request',
			running: 1,
			queued: 0,
			holds: 0
		},
		{
			scope: 'model',
			target: 'qwen4.gguf',
			reason: 'Model qwen4.gguf has 1 active request',
			running: 1,
			queued: 0,
			holds: 0
		},
		{
			scope: 'global',
			target: null,
			reason: 'Gateway has active requests, queued prompts, or task holds',
			running: 2,
			queued: 0,
			holds: 0
		}
	];

	assert.equal(classifyConfigPath('gateway.idle_timeout_s').tier, 'hot_reload');
	assert.deepEqual(locksForConfigPath('gateway.idle_timeout_s', activeLocks), []);
	assert.deepEqual(locksForConfigPath('energy.ups.nominal_watts', activeLocks), []);

	assert.equal(classifyConfigPath('gateway.port').tier, 'restart_required');
	assert.equal(locksForConfigPath('gateway.port', activeLocks).length, 1);
	assert.equal(locksForConfigPath('gateway.port', activeLocks)[0].scope, 'global');

	assert.equal(classifyConfigPath('models.qwen4.gguf.context').tier, 'execution_locked');
	const modelLocks = locksForConfigPath('models.qwen4.gguf.context', activeLocks);
	assert.equal(modelLocks.length, 1);
	assert.equal(modelLocks[0].target, 'qwen4.gguf');

	const unlockedModel = locksForConfigPath('models.idle-model.context', activeLocks);
	assert.deepEqual(unlockedModel, []);

	const nodeLocks = locksForConfigPath('nodes.worker.lan.weight', activeLocks);
	assert.equal(nodeLocks.length, 1);
	assert.equal(nodeLocks[0].target, 'worker.lan');

	const localHostLocks = locksForConfigPath('energy.ups.unload_on_battery', activeLocks);
	assert.equal(localHostLocks.length, 1);
	assert.equal(localHostLocks[0].scope, 'local_host');
});
