<!-- dashboard/src/lib/components/live/InterruptedPromptsSection.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';
	import InterruptedPromptInspector from '$lib/components/live/InterruptedPromptInspector.svelte';
	import ModeBadges from '$lib/components/shell/ModeBadges.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { InterruptedEntry } from '$lib/types/gateway';
	import {
		buildRetryModelOptions,
		entryRetryState,
		formatBatchDismissPrompt,
		formatBatchRetryPrompt,
		INITIAL_INTERRUPTED_UI_STATE,
		isEntryReplayable,
		isEntrySelectable,
		normalizeRetryModelOverride,
		reconcileInterruptedUiState,
		resolveBatchDismissSummary,
		resolveBatchRetryIds,
		selectableInterruptedIds,
		selectInterruptedByState,
		shortPromptUuid,
		toggleInterruptedExpanded,
		toggleSelectAllInterrupted,
		type InterruptedUiState
	} from '$lib/utils/interrupted_helpers';
	import { formatPromptSnippet, formatUpcomingMetaLabel } from '$lib/utils/view_helpers';

	let {
		interrupted,
		busyAction,
		onBusyChange,
		onStatus
	}: {
		interrupted: InterruptedEntry[];
		busyAction: boolean;
		onBusyChange: (busy: boolean) => void;
		onStatus: (msg: string) => void;
	} = $props();

	let uiState = $state<InterruptedUiState>({ ...INITIAL_INTERRUPTED_UI_STATE });
	let copiedKey = $state<string | null>(null);
	let copyFailedKey = $state<string | null>(null);

	const rows = $derived(
		interrupted.map((item) => ({
			item,
			state: entryRetryState(item),
			selectable: isEntrySelectable(item),
			replayable: isEntryReplayable(item),
			shortUuid: shortPromptUuid(item.prompt_uuid),
			meta: formatUpcomingMetaLabel(item),
			snippet: formatPromptSnippet(item)
		}))
	);

	$effect(() => {
		const next = reconcileInterruptedUiState(uiState, interrupted);
		if (
			next.pendingRowDismissId !== uiState.pendingRowDismissId ||
			next.pendingBatchDismissMode !== uiState.pendingBatchDismissMode ||
			next.pendingBatchRetry !== uiState.pendingBatchRetry ||
			next.retryModelOverride !== uiState.retryModelOverride ||
			next.expandedIds.length !== uiState.expandedIds.length ||
			next.expandedIds.some((id, i) => id !== uiState.expandedIds[i]) ||
			next.selectedIds.length !== uiState.selectedIds.length ||
			next.selectedIds.some((id, i) => id !== uiState.selectedIds[i])
		) {
			uiState = next;
		}
	});

	const selectableIds = $derived(selectableInterruptedIds(interrupted));
	const incompleteIds = $derived(selectInterruptedByState(interrupted, 'incomplete'));
	const completeIds = $derived(selectInterruptedByState(interrupted, 'complete'));
	const selectedSet = $derived(new Set(uiState.selectedIds));
	const expandedSet = $derived(new Set(uiState.expandedIds));
	const modelOptions = $derived(
		buildRetryModelOptions(gatewayStore.queue?.models, gatewayStore.queue?.pools)
	);
	const toolbarModelOverride = $derived(normalizeRetryModelOverride(uiState.retryModelOverride));
	const selectedReplayableIds = $derived(resolveBatchRetryIds(interrupted, uiState.selectedIds));
	const allChecked = $derived(
		selectableIds.length > 0 && selectableIds.every((id) => selectedSet.has(id))
	);
	const isIndeterminate = $derived(
		uiState.selectedIds.length > 0 && !allChecked && selectableIds.length > 0
	);
	const batchDismissSummary = $derived(
		uiState.pendingBatchDismissMode
			? resolveBatchDismissSummary(interrupted, uiState.selectedIds, uiState.pendingBatchDismissMode)
			: null
	);

	function syncIndeterminate(node: HTMLInputElement, ind: boolean) {
		node.indeterminate = ind;
		return {
			update(nextInd: boolean) {
				node.indeterminate = nextInd;
			}
		};
	}

	function toggleRowSelection(reqId: string): void {
		const nextIds = selectedSet.has(reqId)
			? uiState.selectedIds.filter((id) => id !== reqId)
			: [...uiState.selectedIds, reqId];
		uiState = {
			...uiState,
			selectedIds: nextIds,
			pendingRowDismissId: null,
			pendingBatchDismissMode: null,
			pendingBatchRetry: false
		};
	}

	function handleSelectAll(): void {
		uiState = {
			...uiState,
			selectedIds: toggleSelectAllInterrupted(interrupted, uiState.selectedIds),
			pendingRowDismissId: null,
			pendingBatchDismissMode: null,
			pendingBatchRetry: false
		};
	}

	function selectByState(target: 'incomplete' | 'complete'): void {
		uiState = {
			...uiState,
			selectedIds: selectInterruptedByState(interrupted, target),
			pendingRowDismissId: null,
			pendingBatchDismissMode: null,
			pendingBatchRetry: false
		};
	}

	function openRowDismissConfirm(reqId: string): void {
		uiState = {
			...uiState,
			pendingRowDismissId: reqId,
			pendingBatchDismissMode: null,
			pendingBatchRetry: false
		};
	}

	function openBatchDismissConfirm(mode: 'selected' | 'all'): void {
		uiState = {
			...uiState,
			pendingRowDismissId: null,
			pendingBatchDismissMode: mode,
			pendingBatchRetry: false
		};
	}

	function openBatchRetryConfirm(): void {
		uiState = {
			...uiState,
			pendingRowDismissId: null,
			pendingBatchDismissMode: null,
			pendingBatchRetry: true
		};
	}

	function clearConfirmations(): void {
		uiState = {
			...uiState,
			pendingRowDismissId: null,
			pendingBatchDismissMode: null,
			pendingBatchRetry: false
		};
	}

	function toggleRowExpanded(reqId: string): void {
		uiState = {
			...uiState,
			expandedIds: toggleInterruptedExpanded(uiState.expandedIds, reqId)
		};
	}

	function handleModelOverrideChange(ev: Event): void {
		const val = (ev.currentTarget as HTMLSelectElement).value;
		uiState = {
			...uiState,
			retryModelOverride: val
		};
	}

	async function confirmSingleDismiss(reqId: string): Promise<void> {
		if (!reqId || busyAction) return;
		onBusyChange(true);
		const res = await apiPost<{ dismissed?: boolean }>(
			`/admin/queue/${encodeURIComponent(reqId)}/dismiss`,
			{}
		);
		onBusyChange(false);
		clearConfirmations();
		if (res.ok) onStatus('Dismissed interrupted prompt.');
		else if (res.status === 409) onStatus('Prompt is currently retrying and cannot be dismissed.');
		else onStatus(res.message || `Dismiss failed (HTTP ${res.status}).`);
		await gatewayStore.refreshCore();
	}

	async function confirmBatchDismiss(): Promise<void> {
		const mode = uiState.pendingBatchDismissMode;
		const summary = batchDismissSummary;
		if (!mode || !summary || summary.ids.length === 0 || busyAction) return;
		onBusyChange(true);
		const payload = mode === 'all' ? { all: true } : { request_ids: summary.ids };
		const res = await apiPost<{ dismissed?: number; skipped_retrying?: number }>(
			'/admin/queue/dismiss',
			payload
		);
		onBusyChange(false);
		uiState = {
			...uiState,
			selectedIds: [],
			pendingRowDismissId: null,
			pendingBatchDismissMode: null,
			pendingBatchRetry: false
		};
		if (res.ok) {
			const count = res.data?.dismissed ?? summary.ids.length;
			const skipped = res.data?.skipped_retrying ?? 0;
			const suffix = skipped > 0 ? ` (${skipped} retrying skipped)` : '';
			onStatus(`Dismissed ${count} interrupted prompt${count === 1 ? '' : 's'}${suffix}.`);
		} else {
			onStatus(res.message || `Batch dismiss failed (HTTP ${res.status}).`);
		}
		await gatewayStore.refreshCore();
	}

	async function triggerSingleRetry(
		reqId: string,
		explicitOverride?: string | null
	): Promise<void> {
		if (!reqId || busyAction) return;
		const modelOverride =
			explicitOverride !== undefined ? explicitOverride : toolbarModelOverride;
		const payload = modelOverride ? { model: modelOverride } : {};
		onBusyChange(true);
		clearConfirmations();
		const res = await apiPost<{ retrying?: boolean; model?: string }>(
			`/admin/queue/${encodeURIComponent(reqId)}/retry`,
			payload
		);
		onBusyChange(false);
		if (res.ok) {
			const suffix = modelOverride ? ` with model ${modelOverride}` : '';
			onStatus(`Started retrying interrupted prompt${suffix}.`);
		} else {
			onStatus(res.message || `Retry failed (HTTP ${res.status}).`);
		}
		await gatewayStore.refreshCore();
	}

	async function confirmBatchRetry(): Promise<void> {
		const ids = selectedReplayableIds;
		if (ids.length === 0 || busyAction) return;
		const payload: { request_ids: string[]; model?: string } = { request_ids: ids };
		if (toolbarModelOverride) payload.model = toolbarModelOverride;
		onBusyChange(true);
		const res = await apiPost<{ retrying?: number; skipped?: number }>(
			'/admin/queue/retry',
			payload
		);
		onBusyChange(false);
		uiState = {
			...uiState,
			selectedIds: [],
			pendingRowDismissId: null,
			pendingBatchDismissMode: null,
			pendingBatchRetry: false
		};
		if (res.ok) {
			const count = res.data?.retrying ?? ids.length;
			const suffix = toolbarModelOverride ? ` with model ${toolbarModelOverride}` : '';
			onStatus(`Started retrying ${count} interrupted prompt${count === 1 ? '' : 's'}${suffix}.`);
		} else {
			onStatus(res.message || `Batch retry failed (HTTP ${res.status}).`);
		}
		await gatewayStore.refreshCore();
	}

	async function copyText(text: string, key: string): Promise<void> {
		let ok = false;
		try {
			if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
				await navigator.clipboard.writeText(text);
				ok = true;
			}
		} catch {
			ok = false;
		}
		if (!ok && typeof document !== 'undefined') {
			const ta = document.createElement('textarea');
			ta.value = text;
			ta.setAttribute('readonly', '');
			ta.style.position = 'fixed';
			ta.style.opacity = '0';
			document.body.appendChild(ta);
			ta.select();
			try {
				ok = document.execCommand('copy');
			} catch {
				ok = false;
			}
			document.body.removeChild(ta);
		}
		copiedKey = ok ? key : null;
		copyFailedKey = ok ? null : key;
		setTimeout(() => {
			if (copiedKey === key) copiedKey = null;
			if (copyFailedKey === key) copyFailedKey = null;
		}, 1_200);
	}
</script>

{#if rows.length > 0}
	<div class="live-interrupted min-w-0 border-t border-base-300/80 pt-2.5">
		<div class="live-int-header mb-2 flex min-w-0 flex-wrap items-center justify-between gap-2">
			<label class="inline-flex min-w-0 cursor-pointer flex-wrap items-center gap-2">
				<input
					id="live-int-select-all"
					type="checkbox"
					checked={allChecked}
					disabled={selectableIds.length === 0 || busyAction}
					use:syncIndeterminate={isIndeterminate}
					aria-label="Select all interrupted prompts"
					class="checkbox checkbox-xs border-base-content/45 disabled:opacity-35"
					onchange={handleSelectAll}
				/>
				<span class="live-int-title text-xs font-semibold text-warning [overflow-wrap:anywhere]">
					Interrupted (crash recovered)
				</span>
				{#if uiState.selectedIds.length > 0}
					<span class="badge badge-xs border-base-300 bg-base-200 font-mono text-[10px]">
						{uiState.selectedIds.length} selected
					</span>
				{/if}
			</label>

			<div class="live-int-toolbar flex min-w-0 flex-wrap items-center gap-1.5">
				{#if incompleteIds.length > 0}
					<select
						id="live-int-model-override"
						aria-label="Model override for interrupted prompt retries"
						disabled={busyAction}
						value={uiState.retryModelOverride}
						onchange={handleModelOverrideChange}
						class="select select-bordered select-xs max-w-44 min-w-0 font-mono text-[11px]"
					>
						<option value="">Retry: original model</option>
						{#each modelOptions as opt (opt)}
							<option value={opt}>Retry: {opt === 'auto' ? 'auto (router)' : opt}</option>
						{/each}
					</select>
					<button
						id="live-int-select-incomplete"
						type="button"
						disabled={busyAction}
						class="btn btn-ghost btn-xs"
						onclick={() => selectByState('incomplete')}
					>
						Select incomplete ({incompleteIds.length})
					</button>
				{/if}
				{#if completeIds.length > 0}
					<button
						id="live-int-select-complete"
						type="button"
						disabled={busyAction}
						class="btn btn-ghost btn-xs"
						onclick={() => selectByState('complete')}
					>
						Select complete ({completeIds.length})
					</button>
				{/if}
				{#if selectedReplayableIds.length > 0}
					<button
						id="live-int-retry-selected"
						type="button"
						disabled={busyAction}
						class="btn btn-outline btn-info btn-xs"
						onclick={openBatchRetryConfirm}
					>
						Retry selected ({selectedReplayableIds.length})
					</button>
				{/if}
				{#if uiState.selectedIds.length > 0}
					<button
						id="live-int-dismiss-selected"
						type="button"
						disabled={busyAction}
						class="btn btn-outline btn-warning btn-xs"
						onclick={() => openBatchDismissConfirm('selected')}
					>
						Dismiss selected ({uiState.selectedIds.length})
					</button>
				{/if}
				<button
					id="live-int-dismiss-all"
					type="button"
					disabled={selectableIds.length === 0 || busyAction}
					class="btn btn-outline btn-error btn-xs"
					onclick={() => openBatchDismissConfirm('all')}
				>
					Dismiss all
				</button>
			</div>
		</div>

		{#if uiState.pendingBatchRetry && selectedReplayableIds.length > 0}
			<div
				id="live-int-batch-retry-confirm-bar"
				class="mb-2 flex min-w-0 flex-wrap items-center gap-2 rounded-md border border-info/50 bg-info/15 px-3 py-2 text-xs text-info"
				role="alert"
			>
				<span class="min-w-0 flex-1 [overflow-wrap:anywhere]">
					{formatBatchRetryPrompt(selectedReplayableIds.length, uiState.retryModelOverride)}
				</span>
				<button
					id="live-int-batch-retry-confirm"
					type="button"
					disabled={busyAction}
					class="btn btn-info btn-xs"
					onclick={confirmBatchRetry}
				>
					Confirm retry
				</button>
				<button
					id="live-int-batch-retry-keep"
					type="button"
					disabled={busyAction}
					class="btn btn-ghost btn-xs text-base-content"
					onclick={clearConfirmations}
				>
					Keep
				</button>
			</div>
		{/if}

		{#if uiState.pendingBatchDismissMode && batchDismissSummary && batchDismissSummary.ids.length > 0}
			<div
				id="live-int-batch-confirm-bar"
				class="mb-2 flex min-w-0 flex-wrap items-center gap-2 rounded-md border border-warning/50 bg-warning/15 px-3 py-2 text-xs text-warning"
				role="alert"
			>
				<span class="min-w-0 flex-1 [overflow-wrap:anywhere]">
					{formatBatchDismissPrompt(uiState.pendingBatchDismissMode, batchDismissSummary)}
				</span>
				<button
					id="live-int-batch-confirm"
					type="button"
					disabled={busyAction}
					class="btn btn-warning btn-xs"
					onclick={confirmBatchDismiss}
				>
					Confirm dismiss
				</button>
				<button
					id="live-int-batch-keep"
					type="button"
					disabled={busyAction}
					class="btn btn-ghost btn-xs text-base-content"
					onclick={clearConfirmations}
				>
					Keep
				</button>
			</div>
		{/if}

		<ul class="live-int-list m-0 flex list-none flex-col gap-2 p-0">
			{#each rows as { item, state, selectable, replayable, shortUuid, meta, snippet } (item.request_id)}
				<li
					data-req-id={item.request_id}
					class="live-int-item flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-md border border-base-300 bg-base-100/80 px-2.5 py-2"
				>
					<div class="flex min-w-0 basis-60 flex-1 items-start gap-2">
						<input
							type="checkbox"
							data-req-id={item.request_id}
							checked={selectedSet.has(item.request_id)}
							disabled={!selectable || busyAction}
							aria-label="Select interrupted prompt {item.request_id}"
							class="live-int-checkbox checkbox checkbox-xs mt-0.5 shrink-0 border-base-content/45 disabled:opacity-35"
							onchange={() => toggleRowSelection(item.request_id)}
						/>

						<div class="live-int-info flex min-w-0 flex-1 flex-col gap-0.5">
							<div class="flex min-w-0 flex-wrap items-center gap-1.5">
								{#if state === 'complete'}
									<span
										data-retry-state="complete"
										class="live-int-status-pill pill badge badge-sm border-success/45 bg-success/15 font-mono text-[11px] font-semibold text-success"
									>
										complete
									</span>
								{:else if state === 'retrying'}
									<span
										data-retry-state="retrying"
										class="live-int-status-pill pill badge badge-sm inline-flex items-center gap-1 border-info/45 bg-info/15 font-mono text-[11px] font-semibold text-info"
									>
										<span class="h-1.5 w-1.5 animate-pulse rounded-full bg-info" aria-hidden="true"></span>
										retrying
									</span>
								{:else}
									<span
										data-retry-state="incomplete"
										class="live-int-status-pill pill badge badge-sm border-error/45 bg-error/15 font-mono text-[11px] font-semibold text-error"
									>
										incomplete
									</span>
								{/if}

								{#if shortUuid}
									<span
										title="Prompt UUID: {item.prompt_uuid}"
										class="live-int-uuid pill badge badge-sm border-base-300 bg-base-200/70 font-mono text-[10px] text-base-content/65"
									>
										{shortUuid}
									</span>
								{/if}

								{#if (item.retry_count ?? 0) > 0}
									<span
										class="live-int-retries pill badge badge-sm whitespace-nowrap border-base-300 bg-base-200/70 font-mono text-[10px] text-base-content/70"
									>
										retried {item.retry_count}x
									</span>
								{/if}

								<span class="live-int-meta min-w-0 font-mono text-[11px] text-base-content/60 [overflow-wrap:anywhere]">
									{item.model || '?'}{meta ? ` | ${meta}` : ''}
								</span>
								<ModeBadges
									mode={item.execution_mode}
									runtime={item.runtime}
									urgency={item.urgency}
								/>
							</div>
							<span class="live-int-preview text-xs text-base-content [overflow-wrap:anywhere]">
								{snippet}
							</span>
						</div>
					</div>

					<div class="live-int-btns flex min-w-0 flex-wrap items-center gap-1.5">
						{#if uiState.pendingRowDismissId === item.request_id}
							<span class="text-xs text-warning [overflow-wrap:anywhere]">
								{state === 'incomplete' ? 'Dismiss incomplete prompt?' : 'Dismiss completed prompt?'}
							</span>
							<button
								type="button"
								data-req-id={item.request_id}
								disabled={busyAction}
								class="live-int-confirm btn btn-warning btn-xs"
								onclick={() => confirmSingleDismiss(item.request_id)}
							>
								Confirm dismiss
							</button>
							<button
								type="button"
								data-req-id={item.request_id}
								disabled={busyAction}
								class="live-int-keep btn btn-ghost btn-xs text-base-content"
								onclick={clearConfirmations}
							>
								Keep
							</button>
						{:else}
							<button
								type="button"
								data-req-id={item.request_id}
								aria-expanded={expandedSet.has(item.request_id)}
								class="live-int-inspect btn btn-ghost btn-xs"
								onclick={() => toggleRowExpanded(item.request_id)}
							>
								{expandedSet.has(item.request_id) ? 'Hide details' : 'Inspect'}
							</button>
							<button
								type="button"
								data-req-id={item.request_id}
								class="live-int-copy btn btn-outline btn-xs"
								onclick={() =>
									copyText(
										String(item.prompt || item.prompt_preview || ''),
										`prompt:${item.request_id}`
									)}
							>
								{copiedKey === `prompt:${item.request_id}`
									? 'Copied'
									: copyFailedKey === `prompt:${item.request_id}`
										? 'Copy failed'
										: 'Copy prompt'}
							</button>
							{#if state === 'complete' && item.retry_output}
								<button
									type="button"
									data-req-id={item.request_id}
									class="live-int-copy-output btn btn-outline btn-success btn-xs"
									onclick={() =>
										copyText(String(item.retry_output || ''), `out:${item.request_id}`)}
								>
									{copiedKey === `out:${item.request_id}`
										? 'Copied output'
										: copyFailedKey === `out:${item.request_id}`
											? 'Copy failed'
											: 'Copy output'}
								</button>
							{/if}
							{#if state !== 'complete'}
								<button
									type="button"
									data-req-id={item.request_id}
									disabled={!replayable || busyAction}
									title={!replayable && state === 'incomplete'
										? 'Binary upload prompt cannot be replayed without original file'
										: undefined}
									class="live-int-retry btn btn-outline btn-info btn-xs"
									onclick={() => triggerSingleRetry(item.request_id)}
								>
									Retry
								</button>
							{/if}
							<button
								type="button"
								data-req-id={item.request_id}
								disabled={state === 'retrying' || busyAction}
								class="live-int-dismiss btn btn-ghost btn-xs text-warning disabled:text-base-content/35 disabled:opacity-45"
								onclick={() => openRowDismissConfirm(item.request_id)}
							>
								Dismiss
							</button>
						{/if}
					</div>

					{#if expandedSet.has(item.request_id)}
						<InterruptedPromptInspector
							{item}
							retryState={state}
							{replayable}
							{modelOptions}
							defaultModelOverride={uiState.retryModelOverride}
							{busyAction}
							{copiedKey}
							{copyFailedKey}
							onCopy={copyText}
							onRetryWithModel={(id, override) => triggerSingleRetry(id, override)}
						/>
					{/if}
				</li>
			{/each}
		</ul>
	</div>
{/if}
