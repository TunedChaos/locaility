// dashboard/src/lib/utils/interrupted_helpers.ts
import type { InterruptedEntry } from '../types/gateway.ts';

export type InterruptedRetryState = 'incomplete' | 'retrying' | 'complete';
export type BatchDismissMode = 'selected' | 'all' | null;

export interface InterruptedUiState {
	selectedIds: string[];
	pendingRowDismissId: string | null;
	pendingBatchDismissMode: BatchDismissMode;
	pendingBatchRetry: boolean;
	expandedIds: string[];
	retryModelOverride: string;
}

export interface BatchDismissSummary {
	ids: string[];
	incompleteCount: number;
	completeCount: number;
	skippedRetryingCount: number;
}

export const INITIAL_INTERRUPTED_UI_STATE: InterruptedUiState = {
	selectedIds: [],
	pendingRowDismissId: null,
	pendingBatchDismissMode: null,
	pendingBatchRetry: false,
	expandedIds: [],
	retryModelOverride: ''
};

export function entryRetryState(
	entry: Pick<InterruptedEntry, 'retry_state' | 'retrying' | 'completed'> | null | undefined
): InterruptedRetryState {
	if (!entry) return 'incomplete';
	if (entry.retry_state === 'retrying' || entry.retrying === true) return 'retrying';
	if (entry.retry_state === 'complete' || entry.completed === true) return 'complete';
	return 'incomplete';
}

export function isEntrySelectable(entry: InterruptedEntry | null | undefined): boolean {
	return Boolean(entry?.request_id) && entryRetryState(entry) !== 'retrying';
}

export function isEntryReplayable(entry: InterruptedEntry | null | undefined): boolean {
	return (
		Boolean(entry?.request_id) &&
		entryRetryState(entry) === 'incomplete' &&
		entry?.replayable !== false
	);
}

export function shortPromptUuid(uuid: string | null | undefined): string {
	const clean = String(uuid || '').trim();
	if (!clean) return '';
	const idx = clean.indexOf('-');
	return idx > 0 ? clean.slice(0, idx) : clean.slice(0, 8);
}

export function selectableInterruptedIds(entries: readonly InterruptedEntry[]): string[] {
	return entries.filter((e) => isEntrySelectable(e)).map((e) => e.request_id);
}

export function toggleSelectAllInterrupted(
	entries: readonly InterruptedEntry[],
	selectedIds: readonly string[]
): string[] {
	const selectable = selectableInterruptedIds(entries);
	if (selectable.length === 0) return [];
	const selectedSet = new Set(selectedIds);
	const allChecked = selectable.every((id) => selectedSet.has(id));
	return allChecked ? [] : selectable;
}

export function selectInterruptedByState(
	entries: readonly InterruptedEntry[],
	state: 'incomplete' | 'complete'
): string[] {
	return entries
		.filter((e) => isEntrySelectable(e) && entryRetryState(e) === state)
		.map((e) => e.request_id);
}

export function resolveBatchRetryIds(
	entries: readonly InterruptedEntry[],
	selectedIds: readonly string[]
): string[] {
	const selectedSet = new Set(selectedIds);
	return entries
		.filter((e) => selectedSet.has(e.request_id) && isEntryReplayable(e))
		.map((e) => e.request_id);
}

export function resolveBatchDismissSummary(
	entries: readonly InterruptedEntry[],
	selectedIds: readonly string[],
	mode: 'selected' | 'all'
): BatchDismissSummary {
	const selectedSet = new Set(selectedIds);
	const ids: string[] = [];
	let incompleteCount = 0;
	let completeCount = 0;
	let skippedRetryingCount = 0;

	for (const entry of entries) {
		if (mode === 'selected' && !selectedSet.has(entry.request_id)) continue;
		const st = entryRetryState(entry);
		if (st === 'retrying') {
			skippedRetryingCount += 1;
			continue;
		}
		ids.push(entry.request_id);
		if (st === 'complete') completeCount += 1;
		else incompleteCount += 1;
	}
	return { ids, incompleteCount, completeCount, skippedRetryingCount };
}

export function reconcileInterruptedUiState(
	prev: Partial<InterruptedUiState> & Pick<InterruptedUiState, 'selectedIds' | 'pendingRowDismissId' | 'pendingBatchDismissMode' | 'pendingBatchRetry'>,
	entries: readonly InterruptedEntry[]
): InterruptedUiState {
	if (entries.length === 0) return { ...INITIAL_INTERRUPTED_UI_STATE };
	const existingIdSet = new Set(entries.map((e) => e.request_id).filter(Boolean));
	const selectableSet = new Set(selectableInterruptedIds(entries));
	const selectedIds = prev.selectedIds.filter((id) => selectableSet.has(id));
	const expandedIds = (prev.expandedIds ?? []).filter((id) => existingIdSet.has(id));
	const retryModelOverride = String(prev.retryModelOverride ?? '');
	const pendingRowDismissId =
		prev.pendingRowDismissId && selectableSet.has(prev.pendingRowDismissId)
			? prev.pendingRowDismissId
			: null;

	let pendingBatchDismissMode = prev.pendingBatchDismissMode;
	if (pendingBatchDismissMode === 'selected' && selectedIds.length === 0) {
		pendingBatchDismissMode = null;
	} else if (pendingBatchDismissMode === 'all' && selectableSet.size === 0) {
		pendingBatchDismissMode = null;
	}

	const pendingBatchRetry =
		prev.pendingBatchRetry && resolveBatchRetryIds(entries, selectedIds).length > 0;

	return {
		selectedIds,
		pendingRowDismissId,
		pendingBatchDismissMode,
		pendingBatchRetry,
		expandedIds,
		retryModelOverride
	};
}

export function toggleInterruptedExpanded(
	expandedIds: readonly string[],
	requestId: string
): string[] {
	if (!requestId) return [...expandedIds];
	return expandedIds.includes(requestId)
		? expandedIds.filter((id) => id !== requestId)
		: [...expandedIds, requestId];
}

export function normalizeRetryModelOverride(raw: string | null | undefined): string | null {
	const trimmed = String(raw ?? '').trim();
	if (!trimmed || trimmed.toLowerCase() === 'original') return null;
	return trimmed;
}

export function buildRetryModelOptions(
	queueModels: Record<string, unknown> | null | undefined,
	pools?: Record<string, unknown> | null | undefined
): string[] {
	const seen = new Set<string>();
	for (const src of [queueModels, pools]) {
		if (!src) continue;
		for (const key of Object.keys(src)) {
			const clean = key.trim();
			if (clean && clean !== 'auto') seen.add(clean);
		}
	}
	return ['auto', ...Array.from(seen).sort()];
}

export function formatInspectorTimestamp(ms: number | null | undefined): string {
	if (typeof ms !== 'number' || !Number.isFinite(ms) || ms <= 0) return 'unknown';
	const iso = new Date(ms).toISOString();
	return `${iso.slice(0, 10)} ${iso.slice(11, 19)} UTC`;
}

export function formatBatchDismissPrompt(
	mode: 'selected' | 'all',
	summary: BatchDismissSummary
): string {
	const total = summary.ids.length;
	const noun = total === 1 ? 'prompt' : 'prompts';
	const scope = mode === 'selected' ? `${total} selected interrupted ${noun}` : `${total} interrupted ${noun}`;
	const detailParts: string[] = [];
	if (summary.incompleteCount > 0) {
		detailParts.push(`including ${summary.incompleteCount} incomplete`);
	} else if (total > 0) {
		detailParts.push('all complete');
	}
	if (summary.skippedRetryingCount > 0) {
		detailParts.push(`skipping ${summary.skippedRetryingCount} currently retrying`);
	}
	const detail = detailParts.length > 0 ? ` (${detailParts.join(', ')})` : '';
	return `Dismiss ${scope}${detail}? This permanently removes the crash-recovered records.`;
}

export function formatBatchRetryPrompt(count: number, modelOverride?: string | null): string {
	const noun = count === 1 ? 'prompt' : 'prompts';
	const model = normalizeRetryModelOverride(modelOverride);
	if (model) {
		return `Retry ${count} selected incomplete ${noun} with model ${model} on the gateway now?`;
	}
	return `Retry ${count} selected incomplete ${noun} on the gateway now?`;
}
