<!-- dashboard/src/lib/components/live/UpcomingQueuePanel.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';
	import ModeBadges from '$lib/components/shell/ModeBadges.svelte';
	import NodeBadge from '$lib/components/shell/NodeBadge.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { InterruptedEntry } from '$lib/types/gateway';
	import {
		batchQueuedRequestIds,
		formatPromptSnippet,
		formatUpcomingHeaderLabel,
		formatUpcomingMetaLabel,
		formatUpcomingOptionLabel,
		formatUpcomingWait,
		INITIAL_UPCOMING_STATE,
		parseBatchTaskId,
		reconcileUpcomingState,
		type UpcomingUiState
	} from '$lib/utils/view_helpers';

	let uiState = $state<UpcomingUiState>({ ...INITIAL_UPCOMING_STATE });
	let busyAction = $state(false);
	let statusMsg = $state('');
	let copiedId = $state<string | null>(null);
	let copyFailedId = $state<string | null>(null);
	let statusTimer: ReturnType<typeof setTimeout> | null = null;

	const liveAllowed = $derived(
		!gatewayStore.liveRestricted &&
			gatewayStore.live !== null &&
			gatewayStore.live.enabled !== false
	);
	const upcoming = $derived(liveAllowed ? (gatewayStore.live?.upcoming ?? []) : []);
	const interrupted = $derived(liveAllowed ? (gatewayStore.live?.interrupted ?? []) : []);
	const interruptedRows = $derived(
		interrupted.map((item) => ({
			item,
			meta: formatUpcomingMetaLabel(item),
			snippet: formatPromptSnippet(item)
		}))
	);

	$effect(() => {
		const ids = upcoming.map((u) => u.request_id);
		const next = reconcileUpcomingState(uiState, ids, interrupted.length, liveAllowed);
		if (
			next.expanded !== uiState.expanded ||
			next.userCollapsed !== uiState.userCollapsed ||
			next.prevTotal !== uiState.prevTotal ||
			next.selectedRequestId !== uiState.selectedRequestId ||
			next.pendingCancelId !== uiState.pendingCancelId ||
			next.promptExpanded !== uiState.promptExpanded
		) {
			uiState = next;
		}
	});

	const selectedIndex = $derived(
		uiState.selectedRequestId
			? upcoming.findIndex((u) => u.request_id === uiState.selectedRequestId)
			: -1
	);
	const selectedEntry = $derived(selectedIndex >= 0 ? upcoming[selectedIndex] : null);
	const selectedBatch = $derived(parseBatchTaskId(selectedEntry?.task));
	const siblingQueuedIds = $derived(
		batchQueuedRequestIds(upcoming, selectedBatch?.batchId ?? null)
	);
	const headerLabel = $derived(formatUpcomingHeaderLabel(upcoming.length, interrupted.length));

	function showStatus(msg: string): void {
		statusMsg = msg;
		if (statusTimer) clearTimeout(statusTimer);
		statusTimer = setTimeout(() => {
			statusMsg = '';
		}, 6_000);
	}

	function togglePanel(): void {
		const nextExpanded = !uiState.expanded;
		uiState = {
			...uiState,
			expanded: nextExpanded,
			userCollapsed: !nextExpanded && upcoming.length + interrupted.length > 0
		};
	}

	function selectByIndex(idx: number): void {
		const target = upcoming[idx];
		if (!target || target.request_id === uiState.selectedRequestId) return;
		uiState = {
			...uiState,
			selectedRequestId: target.request_id,
			pendingCancelId: null,
			promptExpanded: false
		};
	}

	function handleSelectChange(ev: Event): void {
		const val = (ev.currentTarget as HTMLSelectElement).value;
		uiState = {
			...uiState,
			selectedRequestId: val,
			pendingCancelId: null,
			promptExpanded: false
		};
	}

	async function confirmCancel(): Promise<void> {
		const reqId = uiState.pendingCancelId;
		if (!reqId || busyAction) return;
		busyAction = true;
		const res = await apiPost<{ cancelled?: boolean }>(
			`/admin/queue/${encodeURIComponent(reqId)}/cancel`,
			{}
		);
		busyAction = false;
		uiState = { ...uiState, pendingCancelId: null };
		if (res.ok) showStatus('Cancelled queued prompt.');
		else if (res.status === 409) showStatus('Prompt already started running.');
		else showStatus(res.message || `Cancel failed (HTTP ${res.status}).`);
		await gatewayStore.refreshCore();
	}

	async function cancelBatchQueued(reqIds: readonly string[]): Promise<void> {
		if (reqIds.length === 0 || busyAction) return;
		busyAction = true;
		let cancelledCount = 0;
		for (const reqId of reqIds) {
			const res = await apiPost<{ cancelled?: boolean }>(
				`/admin/queue/${encodeURIComponent(reqId)}/cancel`,
				{}
			);
			if (res.ok) cancelledCount += 1;
		}
		busyAction = false;
		uiState = { ...uiState, pendingCancelId: null };
		showStatus(`Cancelled ${cancelledCount}/${reqIds.length} queued batch prompt(s).`);
		await gatewayStore.refreshCore();
	}

	async function dismissInterrupted(reqId: string): Promise<void> {
		if (!reqId || busyAction) return;
		busyAction = true;
		const res = await apiPost<{ dismissed?: boolean }>(
			`/admin/queue/${encodeURIComponent(reqId)}/dismiss`,
			{}
		);
		busyAction = false;
		showStatus(res.ok ? 'Dismissed interrupted prompt.' : res.message || `Dismiss failed (HTTP ${res.status}).`);
		await gatewayStore.refreshCore();
	}

	async function copyInterruptedPrompt(entry: InterruptedEntry): Promise<void> {
		const text = String(entry.prompt || entry.prompt_preview || '');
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
		copiedId = ok ? entry.request_id : null;
		copyFailedId = ok ? null : entry.request_id;
		setTimeout(() => {
			if (copiedId === entry.request_id) copiedId = null;
			if (copyFailedId === entry.request_id) copyFailedId = null;
		}, 1_200);
	}
</script>

<div
	id="live-upcoming"
	hidden={!liveAllowed}
	class="live-upcoming mt-3 min-w-0 border-t border-base-300/80 pt-3"
>
	<div id="live-upcoming-headwrap" class="live-up-head flex flex-wrap items-center gap-2">
		<button
			id="live-upcoming-toggle"
			type="button"
			aria-expanded={uiState.expanded}
			class="live-up-toggle btn btn-sm border-base-300 bg-base-100 text-xs font-semibold"
			onclick={togglePanel}
		>
			<svg
				class="h-3.5 w-3.5 transition-transform duration-150 {uiState.expanded ? '' : '-rotate-90'}"
				viewBox="0 0 16 16"
				fill="none"
				stroke="currentColor"
				stroke-width="1.8"
				aria-hidden="true"
			>
				<path d="M4 6l4 4 4-4" stroke-linecap="round" stroke-linejoin="round" />
			</svg>
			<span>{headerLabel}</span>
		</button>
		{#if statusMsg}
			<span class="live-up-status text-xs font-medium text-info" role="status">{statusMsg}</span>
		{/if}
	</div>

	{#if uiState.expanded}
		<div id="live-upcoming-body" class="live-up-body mt-2.5 flex min-w-0 flex-col gap-2.5">
			{#if selectedEntry}
				<div class="live-up-controls flex min-w-0 flex-wrap items-center gap-2">
					<select
						id="live-upcoming-select"
						aria-label="Select queued prompt"
						value={uiState.selectedRequestId ?? ''}
						onchange={handleSelectChange}
						class="select select-bordered select-sm min-w-0 max-w-full flex-1 font-mono text-xs"
					>
						{#each upcoming as item, idx (item.request_id)}
							<option value={item.request_id}>{formatUpcomingOptionLabel(item, idx)}</option>
						{/each}
					</select>
					<button
						id="live-upcoming-prev"
						type="button"
						disabled={selectedIndex <= 0 || upcoming.length <= 1}
						class="btn btn-outline btn-xs"
						onclick={() => selectByIndex(selectedIndex - 1)}
					>
						Prev
					</button>
					<button
						id="live-upcoming-next"
						type="button"
						disabled={selectedIndex >= upcoming.length - 1 || upcoming.length <= 1}
						class="btn btn-outline btn-xs"
						onclick={() => selectByIndex(selectedIndex + 1)}
					>
						Next
					</button>
				</div>

				<div class="live-up-meta flex flex-wrap items-center gap-1.5">
					<span class="pill badge badge-sm border-base-300 bg-base-100 font-mono text-[11px]">
						<span class="text-base-content/55">model</span>
						<span class="ml-1 font-semibold">{selectedEntry.model || '?'}</span>
					</span>
					<ModeBadges
						mode={selectedEntry.execution_mode}
						runtime={selectedEntry.runtime}
						urgency={selectedEntry.urgency}
						showUrgencyPrefix={true}
						size="sm"
					/>
					{#if selectedEntry.node}
						<NodeBadge node={selectedEntry.node} />
					{/if}
					{#if selectedEntry.slot}
						<span class="pill badge badge-sm border-base-300 bg-base-100 font-mono text-[11px]">
							<span class="text-base-content/55">slot</span>
							<span class="ml-1">{selectedEntry.slot}</span>
						</span>
					{/if}
					<span class="pill badge badge-sm border-base-300 bg-base-100 font-mono text-[11px]">
						<span class="text-base-content/55">wait</span>
						<span class="ml-1">{formatUpcomingWait(selectedEntry.wait_ms)}</span>
					</span>
					{#if selectedEntry.agent}
						<span class="pill badge badge-sm border-base-300 bg-base-100 font-mono text-[11px]">
							<span class="text-base-content/55">agent</span>
							<span class="ml-1">{selectedEntry.agent}</span>
						</span>
					{/if}
					{#if selectedBatch?.batchId}
						<span
							class="pill badge badge-sm border-accent/40 bg-accent/15 font-mono text-[11px] text-accent"
						>
							batch {selectedBatch.batchId}
						</span>
						<span class="pill badge badge-sm border-base-300 bg-base-100 font-mono text-[11px]">
							<span class="text-base-content/55">subtask</span>
							<span class="ml-1">{selectedBatch.subtaskId}</span>
						</span>
					{:else if selectedEntry.task}
						<span class="pill badge badge-sm border-base-300 bg-base-100 font-mono text-[11px]">
							<span class="text-base-content/55">task</span>
							<span class="ml-1">{selectedEntry.task}</span>
						</span>
					{/if}
					{#if selectedEntry.step != null}
						<span class="pill badge badge-sm border-base-300 bg-base-100 font-mono text-[11px]">
							<span class="text-base-content/55">step</span>
							<span class="ml-1">
								{selectedEntry.steps_declared != null
									? `${selectedEntry.step}/${selectedEntry.steps_declared}`
									: String(selectedEntry.step)}
							</span>
						</span>
					{/if}
				</div>

				<div class="live-pane flex min-w-0 flex-col">
					<div
						class="live-pane-head flex flex-wrap items-center gap-2 rounded-t-md border border-b-0 border-base-300 bg-base-200/80 px-2.5 py-1 text-xs"
					>
						<span class="live-pane-title font-semibold text-base-content">Queued prompt</span>
						<button
							id="live-upcoming-expand"
							type="button"
							aria-expanded={uiState.promptExpanded}
							class="live-up-expand btn btn-ghost btn-xs ml-auto h-6 min-h-0 px-2 text-xs"
							onclick={() => (uiState = { ...uiState, promptExpanded: !uiState.promptExpanded })}
						>
							{uiState.promptExpanded ? 'Show latest message' : 'Show full prompt'}
						</button>
					</div>
					<div
						id="live-upcoming-promptbox"
						class="live-prompt overflow-y-auto rounded-b-md border border-base-300 bg-base-100/80 p-2.5 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap {uiState.promptExpanded
							? 'expanded h-64'
							: 'h-28'}"
					>{uiState.promptExpanded
							? String(selectedEntry.prompt || selectedEntry.prompt_preview || '')
							: String(selectedEntry.prompt_preview || selectedEntry.prompt || '')}</div>
				</div>

				{#if uiState.pendingCancelId === selectedEntry.request_id}
					<div
						class="live-up-confirm flex flex-wrap items-center gap-2 rounded-md border border-error/50 bg-error/15 px-3 py-2 text-xs text-error"
						role="alert"
					>
						<span>Cancel this queued prompt? The waiting client receives a non-retryable cancellation.</span>
						<button
							id="live-upcoming-confirm"
							type="button"
							disabled={busyAction}
							class="btn btn-error btn-xs"
							onclick={confirmCancel}
						>
							Confirm cancel
						</button>
						<button
							id="live-upcoming-keep"
							type="button"
							disabled={busyAction}
							class="btn btn-ghost btn-xs text-base-content"
							onclick={() => (uiState = { ...uiState, pendingCancelId: null })}
						>
							Keep
						</button>
					</div>
				{:else}
					<div class="live-up-actions flex flex-wrap items-center gap-2">
						<button
							id="live-upcoming-cancel"
							type="button"
							class="btn btn-outline btn-error btn-xs"
							onclick={() => (uiState = { ...uiState, pendingCancelId: selectedEntry.request_id })}
						>
							Cancel queued prompt
						</button>
						{#if siblingQueuedIds.length > 1}
							<button
								id="live-upcoming-cancel-batch"
								type="button"
								disabled={busyAction}
								class="btn btn-outline btn-warning btn-xs"
								onclick={() => cancelBatchQueued(siblingQueuedIds)}
							>
								Cancel batch ({siblingQueuedIds.length})
							</button>
						{/if}
					</div>
				{/if}
			{:else if interrupted.length === 0}
				<div class="live-up-empty text-xs text-base-content/55">No queued prompts.</div>
			{/if}

			{#if interruptedRows.length > 0}
				<div class="live-interrupted border-t border-base-300/80 pt-2.5">
					<div class="live-int-title mb-2 text-xs font-semibold text-warning">
						Interrupted (crash recovered)
					</div>
					<ul class="live-int-list m-0 flex list-none flex-col gap-2 p-0">
						{#each interruptedRows as { item, meta, snippet } (item.request_id)}
							<li
								class="live-int-item flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-md border border-base-300 bg-base-100/80 px-2.5 py-2"
							>
								<div class="live-int-info flex min-w-0 flex-1 flex-col gap-0.5">
									<div class="flex min-w-0 flex-wrap items-center gap-1.5">
										<span class="live-int-meta font-mono text-[11px] text-base-content/60">
											{item.model || '?'}{meta ? ` | ${meta}` : ''}
										</span>
										<ModeBadges
											mode={item.execution_mode}
											runtime={item.runtime}
											urgency={item.urgency}
										/>
									</div>
									<span class="live-int-preview text-xs break-words text-base-content">
										{snippet}
									</span>
								</div>
								<div class="live-int-btns flex shrink-0 items-center gap-1.5">
									<button
										type="button"
										data-req-id={item.request_id}
										class="live-int-copy btn btn-outline btn-xs"
										onclick={() => copyInterruptedPrompt(item)}
									>
										{copiedId === item.request_id
											? 'Copied'
											: copyFailedId === item.request_id
												? 'Copy failed'
												: 'Copy prompt'}
									</button>
									<button
										type="button"
										data-req-id={item.request_id}
										disabled={busyAction}
										class="live-int-dismiss btn btn-ghost btn-xs text-warning"
										onclick={() => dismissInterrupted(item.request_id)}
									>
										Dismiss
									</button>
								</div>
							</li>
						{/each}
					</ul>
				</div>
			{/if}
		</div>
	{/if}
</div>
