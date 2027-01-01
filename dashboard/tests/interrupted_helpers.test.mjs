// dashboard/tests/interrupted_helpers.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import {
	INITIAL_INTERRUPTED_UI_STATE,
	entryRetryState,
	isEntrySelectable,
	isEntryReplayable,
	shortPromptUuid,
	toggleSelectAllInterrupted,
	selectInterruptedByState,
	reconcileInterruptedUiState,
	resolveBatchDismissSummary,
	resolveBatchRetryIds,
	formatBatchDismissPrompt,
	formatBatchRetryPrompt,
	toggleInterruptedExpanded,
	buildRetryModelOptions,
	normalizeRetryModelOverride,
	formatInspectorTimestamp
} from '../src/lib/utils/interrupted_helpers.ts';

const SAMPLE_ENTRIES = [
	{
		request_id: 'req-inc-1',
		prompt_uuid: '11111111-2222-5333-8444-555555555555',
		model: 'qwen3-coder',
		retry_state: 'incomplete',
		retrying: false,
		completed: false,
		replayable: true
	},
	{
		request_id: 'req-ret-2',
		prompt_uuid: '22222222-3333-5444-8555-666666666666',
		model: 'qwen3-4b',
		retry_state: 'retrying',
		retrying: true,
		completed: false,
		replayable: true
	},
	{
		request_id: 'req-done-3',
		prompt_uuid: '33333333-4444-5555-8666-777777777777',
		model: 'qwen3-32b',
		retry_state: 'complete',
		retrying: false,
		completed: true,
		replayable: true,
		retry_output: '{"category":"bug"}'
	},
	{
		request_id: 'req-audio-4',
		prompt_uuid: '44444444-5555-5666-8777-888888888888',
		model: 'whisper-large',
		completed: false,
		retrying: false,
		replayable: false
	}
];

test('entryRetryState, selectability, replayability, and shortPromptUuid handle all 3 states', () => {
	assert.equal(entryRetryState(SAMPLE_ENTRIES[0]), 'incomplete');
	assert.equal(entryRetryState(SAMPLE_ENTRIES[1]), 'retrying');
	assert.equal(entryRetryState(SAMPLE_ENTRIES[2]), 'complete');
	assert.equal(entryRetryState(SAMPLE_ENTRIES[3]), 'incomplete');

	assert.equal(isEntrySelectable(SAMPLE_ENTRIES[0]), true);
	assert.equal(isEntrySelectable(SAMPLE_ENTRIES[1]), false);
	assert.equal(isEntrySelectable(SAMPLE_ENTRIES[2]), true);

	assert.equal(isEntryReplayable(SAMPLE_ENTRIES[0]), true);
	assert.equal(isEntryReplayable(SAMPLE_ENTRIES[1]), false);
	assert.equal(isEntryReplayable(SAMPLE_ENTRIES[2]), false);
	assert.equal(isEntryReplayable(SAMPLE_ENTRIES[3]), false);

	assert.equal(shortPromptUuid('11111111-2222-5333-8444-555555555555'), '11111111');
	assert.equal(shortPromptUuid(''), '');
});

test('toggleSelectAllInterrupted and selectInterruptedByState skip active retrying rows', () => {
	const allSelectable = toggleSelectAllInterrupted(SAMPLE_ENTRIES, []);
	assert.deepEqual(allSelectable, ['req-inc-1', 'req-done-3', 'req-audio-4']);

	// When all selectable rows are checked, toggling Select All clears selection.
	assert.deepEqual(toggleSelectAllInterrupted(SAMPLE_ENTRIES, allSelectable), []);

	// Partial selection toggles up to all selectable rows.
	assert.deepEqual(toggleSelectAllInterrupted(SAMPLE_ENTRIES, ['req-inc-1']), allSelectable);

	assert.deepEqual(selectInterruptedByState(SAMPLE_ENTRIES, 'complete'), ['req-done-3']);
	assert.deepEqual(selectInterruptedByState(SAMPLE_ENTRIES, 'incomplete'), [
		'req-inc-1',
		'req-audio-4'
	]);
});

test('reconcileInterruptedUiState prunes missing or retrying IDs and closes stale confirmations', () => {
	const dirty = {
		selectedIds: ['req-inc-1', 'req-ret-2', 'req-vanished'],
		pendingRowDismissId: 'req-ret-2',
		pendingBatchDismissMode: 'selected',
		pendingBatchRetry: false
	};
	const next = reconcileInterruptedUiState(dirty, SAMPLE_ENTRIES);
	assert.deepEqual(next.selectedIds, ['req-inc-1']);
	// Row that switched to retrying must close its pending per-row dismiss confirmation.
	assert.equal(next.pendingRowDismissId, null);
	// Selected mode still has req-inc-1, so batch dismiss confirmation remains open.
	assert.equal(next.pendingBatchDismissMode, 'selected');

	// If only retrying rows remain, all confirmations and selections clear.
	const onlyRetrying = [SAMPLE_ENTRIES[1]];
	const cleared = reconcileInterruptedUiState(
		{
			selectedIds: ['req-inc-1'],
			pendingRowDismissId: null,
			pendingBatchDismissMode: 'all',
			pendingBatchRetry: true
		},
		onlyRetrying
	);
	assert.deepEqual(cleared, INITIAL_INTERRUPTED_UI_STATE);
});

test('resolveBatchDismissSummary, resolveBatchRetryIds, and confirmation copy include incomplete and retrying warnings', () => {
	const allSum = resolveBatchDismissSummary(SAMPLE_ENTRIES, [], 'all');
	assert.deepEqual(allSum, {
		ids: ['req-inc-1', 'req-done-3', 'req-audio-4'],
		incompleteCount: 2,
		completeCount: 1,
		skippedRetryingCount: 1
	});
	const msgAll = formatBatchDismissPrompt('all', allSum);
	assert.match(msgAll, /3 interrupted prompts/);
	assert.match(msgAll, /2 incomplete/);
	assert.match(msgAll, /skipping 1 currently retrying/);

	const selDone = resolveBatchDismissSummary(SAMPLE_ENTRIES, ['req-done-3'], 'selected');
	const msgDone = formatBatchDismissPrompt('selected', selDone);
	assert.match(msgDone, /1 selected interrupted prompt/);
	assert.match(msgDone, /all complete/);

	// Batch retry filters selected IDs down to replayable incomplete rows only.
	assert.deepEqual(
		resolveBatchRetryIds(SAMPLE_ENTRIES, ['req-inc-1', 'req-done-3', 'req-audio-4']),
		['req-inc-1']
	);
	assert.match(formatBatchRetryPrompt(2), /Retry 2 selected incomplete prompts on the gateway now/);
	assert.match(
		formatBatchRetryPrompt(2, 'qwen3-8b'),
		/Retry 2 selected incomplete prompts with model qwen3-8b on the gateway now/
	);
});

test('inspector expansion, model override options, and timestamp formatting stay resilient across state refreshes', () => {
	let exp = toggleInterruptedExpanded([], 'req-inc-1');
	assert.deepEqual(exp, ['req-inc-1']);
	exp = toggleInterruptedExpanded(exp, 'req-ret-2');
	assert.deepEqual(exp, ['req-inc-1', 'req-ret-2']);
	assert.deepEqual(toggleInterruptedExpanded(exp, 'req-inc-1'), ['req-ret-2']);

	// Expanded rows remain open even while retrying or complete, and drop only vanished IDs.
	const rec = reconcileInterruptedUiState(
		{
			...INITIAL_INTERRUPTED_UI_STATE,
			expandedIds: ['req-ret-2', 'req-done-3', 'req-vanished'],
			retryModelOverride: 'auto'
		},
		SAMPLE_ENTRIES
	);
	assert.deepEqual(rec.expandedIds, ['req-ret-2', 'req-done-3']);
	assert.equal(rec.retryModelOverride, 'auto');

	assert.equal(normalizeRetryModelOverride(''), null);
	assert.equal(normalizeRetryModelOverride('  original  '), null);
	assert.equal(normalizeRetryModelOverride('  auto '), 'auto');
	assert.equal(normalizeRetryModelOverride('qwen3-8b'), 'qwen3-8b');

	assert.deepEqual(
		buildRetryModelOptions({ 'qwen3-8b': {}, auto: {}, 'qwen3-4b': {} }, { 'fast-pool': {} }),
		['auto', 'fast-pool', 'qwen3-4b', 'qwen3-8b']
	);

	assert.equal(formatInspectorTimestamp(0), 'unknown');
	assert.equal(formatInspectorTimestamp(null), 'unknown');
	assert.equal(formatInspectorTimestamp(Date.UTC(2027, 0, 1, 18, 30, 5)), '2027-01-01 18:30:05 UTC');
});
