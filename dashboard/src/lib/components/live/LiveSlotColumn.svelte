<!-- dashboard/src/lib/components/live/LiveSlotColumn.svelte -->
<script lang="ts">
	import { untrack } from 'svelte';
	import ModelCell from '$lib/components/shell/ModelCell.svelte';
	import NodeBadge from '$lib/components/shell/NodeBadge.svelte';
	import type { LiveSlotEntry } from '$lib/types/gateway';
	import { formatRuntimeLabel, formatUrgencyBadge } from '$lib/utils/mode_helpers';
	import {
		computeStreamDelta,
		formatTierBadge,
		isScrolledAboveBottom,
		parseBatchTaskId,
		trimTextLines
	} from '$lib/utils/view_helpers';

	let {
		slot,
		maxLines = 500
	}: {
		slot: LiveSlotEntry;
		maxLines?: number;
	} = $props();

	let promptExpanded = $state(false);
	let promptPinned = $state(true);
	let outputPinned = $state(true);

	let promptPaneEl: HTMLDivElement | undefined = $state();
	let outputPaneEl: HTMLDivElement | undefined = $state();
	let outputPreEl: HTMLPreElement | undefined = $state();

	let renderedPrompt = '';
	let renderedOutput = '';

	const tierBadge = $derived(formatTierBadge(slot.execution_mode || slot.device));
	const runtimeBadge = $derived(formatRuntimeLabel(slot.runtime));
	const urgencyBadge = $derived(formatUrgencyBadge(slot.urgency));
	const isProcessing = $derived(slot.phase === 'processing');
	const parsedTask = $derived(parseBatchTaskId(slot.task));
	const stepLabel = $derived(
		slot.step !== null && slot.step !== undefined
			? `step ${slot.step}${slot.steps_declared ? `/${slot.steps_declared}` : ''}`
			: ''
	);
	const roundLabel = $derived((slot.round ?? 0) > 0 ? `round ${slot.round}` : '');
	const elapsedLabel = $derived(`${((slot.elapsed_ms ?? 0) / 1000).toFixed(1)}s`);
	const rateLabel = $derived(
		isProcessing ? 'processing prompt...' : `${(slot.tok_per_s ?? 0).toFixed(1)} tok/s`
	);

	const rawPrompt = $derived(
		promptExpanded
			? String(slot.prompt || slot.prompt_preview || '')
			: String(slot.prompt_preview || '')
	);
	const trimmedPrompt = $derived(trimTextLines(rawPrompt, maxLines).text);

	const rawOutput = $derived(
		!slot.output && isProcessing ? '' : String(slot.output || '')
	);
	const trimmedOutput = $derived(trimTextLines(rawOutput, maxLines).text);

	function applyStreamText(
		pane: HTMLElement,
		target: HTMLElement,
		prev: string,
		next: string,
		pinned: boolean
	): string {
		const delta = computeStreamDelta(prev, next);
		if (delta.mode === 'append') {
			target.appendChild(document.createTextNode(delta.suffix));
		} else if (delta.mode === 'replace') {
			const beforeHeight = pane.scrollHeight;
			target.textContent = next;
			if (!pinned) {
				const removed = beforeHeight - pane.scrollHeight;
				if (removed > 0) {
					pane.scrollTop = Math.max(0, pane.scrollTop - removed);
				}
			}
		}
		if (pinned) {
			pane.scrollTop = pane.scrollHeight;
		}
		return next;
	}

	function handlePromptScroll(): void {
		if (!promptPaneEl) return;
		promptPinned = !isScrolledAboveBottom(
			promptPaneEl.scrollHeight,
			promptPaneEl.scrollTop,
			promptPaneEl.clientHeight,
			24
		);
	}

	function handleOutputScroll(): void {
		if (!outputPaneEl) return;
		outputPinned = !isScrolledAboveBottom(
			outputPaneEl.scrollHeight,
			outputPaneEl.scrollTop,
			outputPaneEl.clientHeight,
			24
		);
	}

	function jumpPromptLatest(): void {
		promptPinned = true;
		if (promptPaneEl) {
			promptPaneEl.scrollTop = promptPaneEl.scrollHeight;
		}
	}

	function jumpOutputLatest(): void {
		outputPinned = true;
		if (outputPaneEl) {
			outputPaneEl.scrollTop = outputPaneEl.scrollHeight;
		}
	}

	function togglePromptExpanded(): void {
		promptExpanded = !promptExpanded;
	}

	$effect(() => {
		const next = trimmedPrompt;
		const pane = promptPaneEl;
		if (!pane) return;
		const pinned = untrack(() => promptPinned);
		renderedPrompt = applyStreamText(pane, pane, renderedPrompt, next, pinned);
	});

	$effect(() => {
		const next = trimmedOutput;
		const pane = outputPaneEl;
		const pre = outputPreEl;
		if (!pane || !pre) return;
		const pinned = untrack(() => outputPinned);
		renderedOutput = applyStreamText(pane, pre, renderedOutput, next, pinned);
	});
</script>

<article
	class="live-col @container/slot flex min-w-0 flex-col gap-2.5 rounded-lg border border-base-300 bg-base-100/90 p-3"
	data-slot={slot.slot}
>
	<div class="live-head flex min-w-0 flex-wrap items-center gap-2 text-xs">
		<NodeBadge node={slot.node || 'local'} />
		<span
			class="pill badge badge-sm live-device font-mono text-[11px] font-semibold {tierBadge.classes}"
		>
			{tierBadge.label}
		</span>
		{#if runtimeBadge}
			<span
				class="pill badge badge-sm live-runtime border-base-300 bg-base-200 font-mono text-[11px] text-base-content/75"
			>
				{runtimeBadge}
			</span>
		{/if}
		{#if urgencyBadge}
			<span
				class="pill badge badge-sm live-urgency font-mono text-[11px] {urgencyBadge.classes}"
			>
				{urgencyBadge.label}
			</span>
		{/if}
		<div class="live-model min-w-0">
			<ModelCell alias={slot.model} detail={slot.model_detail} />
		</div>
		<span class="live-slot font-mono text-xs font-medium text-info [overflow-wrap:anywhere]">{slot.slot}</span>
		<span class="live-meta live-task flex min-w-0 flex-wrap items-center gap-1 text-xs text-base-content/60 [overflow-wrap:anywhere]">
			{#if parsedTask?.batchId}
				<span
					class="pill badge badge-sm live-batch border-accent/40 bg-accent/15 font-mono text-[11px] text-accent"
				>
					batch {parsedTask.batchId}
				</span>
				<span class="font-mono text-xs text-base-content/80">{parsedTask.subtaskId}</span>
			{:else}
				{slot.task ? `task ${slot.task}` : 'no task'}
			{/if}
		</span>
		{#if stepLabel}
			<span class="live-meta live-step font-mono text-xs text-base-content/60">{stepLabel}</span>
		{/if}
		{#if roundLabel}
			<span class="live-meta live-round font-mono text-xs text-base-content/60">{roundLabel}</span>
		{/if}
		<span class="live-meta live-elapsed font-mono text-xs text-base-content/65 tabular-nums">
			{elapsedLabel}
		</span>
		<span
			class="live-meta live-rate font-mono text-xs font-medium tabular-nums {isProcessing
				? 'text-warning'
				: 'text-success'}"
		>
			{rateLabel}
		</span>
		<span
			class="live-meta live-done badge badge-sm border-success/40 bg-success/15 font-mono text-[11px] text-success"
			hidden={!slot.done}
		>
			done
		</span>
	</div>

	<div class="live-panes grid min-w-0 grid-cols-1 gap-2.5 @min-[880px]/slot:grid-cols-2">
		<div class="live-pane relative flex min-w-0 flex-col">
			<div
				class="live-pane-head flex min-h-8 flex-wrap items-center gap-2 rounded-t-md border border-b-0 border-base-300 bg-base-200/80 px-2.5 py-1 text-xs"
			>
				<span class="live-pane-title font-semibold text-base-content">Prompt</span>
				<span class="live-pane-sub text-base-content/60">
					{promptExpanded ? 'full prompt' : 'latest message'}
				</span>
				<button
					type="button"
					class="live-expand btn btn-ghost btn-xs ml-auto h-6 min-h-0 px-2 text-xs"
					aria-expanded={promptExpanded}
					onclick={togglePromptExpanded}
				>
					{promptExpanded ? 'Show latest message' : 'Show full prompt'}
				</button>
			</div>
			<div
				bind:this={promptPaneEl}
				onscroll={handlePromptScroll}
				class="live-prompt overflow-y-auto rounded-b-md border border-base-300 bg-base-200/40 p-2.5 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap [overflow-wrap:anywhere] {promptExpanded
					? 'expanded h-72'
					: 'h-28 @min-[880px]/slot:h-52'}"
			></div>
			<button
				type="button"
				hidden={promptPinned}
				class="live-jump btn btn-primary btn-xs absolute right-3 bottom-2 z-10 rounded-full px-2.5 shadow-sm"
				onclick={jumpPromptLatest}
			>
				Jump to latest
			</button>
		</div>

		<div class="live-pane relative flex min-w-0 flex-col">
			<div
				class="live-pane-head flex min-h-8 items-center gap-2 rounded-t-md border border-b-0 border-base-300 bg-base-200/80 px-2.5 py-1 text-xs"
			>
				<span class="live-pane-title font-semibold text-base-content">Output</span>
			</div>
			<div
				bind:this={outputPaneEl}
				onscroll={handleOutputScroll}
				class="live-output overflow-y-auto rounded-b-md border border-base-300 bg-base-300/35 p-2.5 {promptExpanded
					? 'h-52 @min-[880px]/slot:h-72'
					: 'h-52'}"
			>
				<pre
					bind:this={outputPreEl}
					class="m-0 min-w-0 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap [overflow-wrap:anywhere]"
				></pre>
				{#if !trimmedOutput && isProcessing}
					<div class="live-wait py-1 font-mono text-xs text-base-content/55">
						processing prompt...
					</div>
				{/if}
			</div>
			<button
				type="button"
				hidden={outputPinned}
				class="live-jump btn btn-primary btn-xs absolute right-3 bottom-2 z-10 rounded-full px-2.5 shadow-sm"
				onclick={jumpOutputLatest}
			>
				Jump to latest
			</button>
		</div>
	</div>
</article>
