<!-- dashboard/src/lib/components/live/InterruptedPromptInspector.svelte -->
<script lang="ts">
	import type { InterruptedEntry } from '$lib/types/gateway';
	import {
		formatInspectorTimestamp,
		normalizeRetryModelOverride,
		type InterruptedRetryState
	} from '$lib/utils/interrupted_helpers';

	let {
		item,
		retryState,
		replayable,
		modelOptions,
		defaultModelOverride,
		busyAction,
		copiedKey,
		copyFailedKey,
		onCopy,
		onRetryWithModel
	}: {
		item: InterruptedEntry;
		retryState: InterruptedRetryState;
		replayable: boolean;
		modelOptions: string[];
		defaultModelOverride: string;
		busyAction: boolean;
		copiedKey: string | null;
		copyFailedKey: string | null;
		onCopy: (text: string, key: string) => void;
		onRetryWithModel: (requestId: string, modelOverride: string | null) => void;
	} = $props();

	let selectedOverride = $state('');
	let syncedFromParent = $state<string | null>(null);

	$effect(() => {
		if (syncedFromParent !== defaultModelOverride) {
			syncedFromParent = defaultModelOverride;
			selectedOverride = defaultModelOverride;
		}
	});

	const resolvedOverride = $derived(normalizeRetryModelOverride(selectedOverride));
	const fullPrompt = $derived(String(item.prompt || item.prompt_preview || ''));
	const retryCount = $derived(item.retry_count ?? 0);
	const attemptsText = $derived(
		retryCount > 0 ? `1 initial, ${retryCount} retry` : '1 initial, 0 retries'
	);
	const placementText = $derived.by(() => {
		if (!item.slot && !item.node) return null;
		if (item.slot && item.node) return `${item.slot}@${item.node}`;
		return item.slot || item.node || null;
	});
	const taskText = $derived.by(() => {
		if (!item.task) return null;
		if (item.step != null) {
			const total = item.steps_declared != null ? `/${item.steps_declared}` : '';
			return `${item.task} (step ${item.step}${total})`;
		}
		return item.task;
	});
</script>

<div
	data-req-id={item.request_id}
	class="live-int-inspector @container/inspector mt-1.5 flex w-full min-w-0 basis-full flex-col gap-2 border-t border-base-300/70 pt-2 text-xs"
>
	<div
		class="live-int-inspector-meta flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] text-base-content/70"
	>
		{#if item.prompt_uuid}
			<span class="min-w-0 [overflow-wrap:anywhere]">
				<strong class="font-semibold text-base-content/85">UUID:</strong>
				{item.prompt_uuid}
			</span>
		{/if}
		<span class="min-w-0 [overflow-wrap:anywhere]">
			<strong class="font-semibold text-base-content/85">Request:</strong>
			{item.request_id}
		</span>
		<span class="min-w-0 [overflow-wrap:anywhere]">
			<strong class="font-semibold text-base-content/85">Endpoint:</strong>
			{item.endpoint || '/v1/chat/completions'}
		</span>
		<span class="min-w-0 [overflow-wrap:anywhere]">
			<strong class="font-semibold text-base-content/85">Attempts:</strong>
			{attemptsText}
		</span>
		<span class="min-w-0 [overflow-wrap:anywhere]">
			<strong class="font-semibold text-base-content/85">Enqueued:</strong>
			{formatInspectorTimestamp(item.enqueued_at_ms)}
		</span>
		<span class="min-w-0 [overflow-wrap:anywhere]">
			<strong class="font-semibold text-base-content/85">Updated:</strong>
			{formatInspectorTimestamp(item.updated_at_ms)}
		</span>
		{#if placementText}
			<span class="min-w-0 [overflow-wrap:anywhere]">
				<strong class="font-semibold text-base-content/85">Placement:</strong>
				{placementText}
			</span>
		{/if}
		{#if taskText}
			<span class="min-w-0 [overflow-wrap:anywhere]">
				<strong class="font-semibold text-base-content/85">Task:</strong>
				{taskText}
			</span>
		{/if}
	</div>

	{#if retryState !== 'complete' && replayable}
		<div class="flex min-w-0 flex-wrap items-center gap-2">
			<label
				for="live-int-row-model-{item.request_id}"
				class="text-[11px] font-medium text-base-content/75"
			>
				Retry model:
			</label>
			<select
				id="live-int-row-model-{item.request_id}"
				data-req-id={item.request_id}
				disabled={busyAction || retryState === 'retrying'}
				bind:value={selectedOverride}
				class="live-int-inspector-model select select-bordered select-xs max-w-full min-w-0 font-mono text-[11px]"
			>
				<option value="">Original ({item.model || 'auto'})</option>
				{#each modelOptions as opt (opt)}
					<option value={opt}>{opt === 'auto' ? 'auto (router)' : opt}</option>
				{/each}
			</select>
			<button
				type="button"
				data-req-id={item.request_id}
				disabled={busyAction || retryState === 'retrying'}
				class="live-int-inspector-retry btn btn-outline btn-info btn-xs"
				onclick={() => onRetryWithModel(item.request_id, resolvedOverride)}
			>
				{resolvedOverride ? `Retry with ${resolvedOverride}` : 'Retry original'}
			</button>
		</div>
	{/if}

	<div
		class="grid min-w-0 grid-cols-1 items-start gap-2.5 {item.retry_output
			? '@min-[880px]/inspector:grid-cols-2'
			: ''}"
	>
		<div class="flex min-w-0 flex-col gap-1">
			<div class="flex min-h-6 min-w-0 flex-wrap items-center justify-between gap-2">
				<span class="text-[11px] font-semibold text-base-content/80">Full prompt</span>
				<button
					type="button"
					data-req-id={item.request_id}
					class="btn btn-ghost btn-xs"
					onclick={() => onCopy(fullPrompt, `insp-prompt:${item.request_id}`)}
				>
					{copiedKey === `insp-prompt:${item.request_id}`
						? 'Copied'
						: copyFailedKey === `insp-prompt:${item.request_id}`
							? 'Copy failed'
							: 'Copy prompt'}
				</button>
			</div>
			<pre
				data-req-id={item.request_id}
				class="live-int-full-prompt m-0 max-h-48 min-w-0 overflow-y-auto rounded border border-base-300 bg-base-200/60 p-2 font-mono text-[11px] whitespace-pre-wrap break-words [overflow-wrap:anywhere]">{fullPrompt || '(empty prompt)'}</pre>
		</div>

		{#if item.retry_output}
			<div class="flex min-w-0 flex-col gap-1">
				<div class="flex min-h-6 min-w-0 flex-wrap items-center justify-between gap-2">
					<span class="text-[11px] font-semibold text-success">Retry output</span>
					<button
						type="button"
						data-req-id={item.request_id}
						class="btn btn-ghost btn-xs text-success"
						onclick={() => onCopy(String(item.retry_output || ''), `insp-out:${item.request_id}`)}
					>
						{copiedKey === `insp-out:${item.request_id}`
							? 'Copied output'
							: copyFailedKey === `insp-out:${item.request_id}`
								? 'Copy failed'
								: 'Copy output'}
					</button>
				</div>
				<pre
					data-req-id={item.request_id}
					class="live-int-full-output m-0 max-h-48 min-w-0 overflow-y-auto rounded border border-success/35 bg-success/5 p-2 font-mono text-[11px] whitespace-pre-wrap break-words [overflow-wrap:anywhere]">{item.retry_output}</pre>
			</div>
		{:else if retryState === 'retrying'}
			<div class="font-mono text-[11px] text-info [overflow-wrap:anywhere]">
				Retry currently running on the gateway...
			</div>
		{/if}
	</div>
</div>
