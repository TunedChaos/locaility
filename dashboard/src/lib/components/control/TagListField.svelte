<!-- dashboard/src/lib/components/control/TagListField.svelte -->
<script lang="ts">
	import FieldTierBadge from '$lib/components/control/FieldTierBadge.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { parseTagList, valuesEqual } from '$lib/utils/control_helpers';

	let {
		path,
		label,
		placeholder = '',
		addLabel = 'Add',
		emptyText = 'None configured',
		fallback = [],
		resetLabel = ''
	}: {
		path: string;
		label: string;
		placeholder?: string;
		addLabel?: string;
		emptyText?: string;
		fallback?: readonly string[];
		resetLabel?: string;
	} = $props();

	let rawInput = $state('');
	const fallbackArr = $derived([...fallback]);
	const items = $derived(controlStore.getEffective<string[]>(path, fallbackArr));
	const canReset = $derived(Boolean(resetLabel) && !valuesEqual(items, fallbackArr));

	function handleAdd(): void {
		const incoming = parseTagList(rawInput);
		if (incoming.length === 0) return;
		const merged = Array.from(new Set([...items, ...incoming]));
		controlStore.setPatch(path, merged, fallbackArr);
		rawInput = '';
	}

	function handleRemove(target: string): void {
		controlStore.setPatch(
			path,
			items.filter((x) => x !== target),
			fallbackArr
		);
	}

	function handleReset(): void {
		controlStore.setPatch(path, [...fallbackArr], fallbackArr);
	}
</script>

<div class="flex min-w-0 flex-col gap-2 rounded-lg border border-base-300 bg-base-100 p-3 text-xs">
	<div class="flex flex-wrap items-center justify-between gap-1">
		<span class="min-w-0 font-medium text-base-content/85 [overflow-wrap:anywhere]">{label}</span>
		<div class="flex flex-wrap items-center gap-1.5">
			{#if canReset}
				<button type="button" class="btn btn-ghost btn-xs" onclick={handleReset}>
					{resetLabel}
				</button>
			{/if}
			<FieldTierBadge {path} />
		</div>
	</div>
	<div class="flex min-w-0 flex-wrap gap-1.5">
		<input
			type="text"
			bind:value={rawInput}
			{placeholder}
			onkeydown={(e) => {
				if (e.key === 'Enter') {
					e.preventDefault();
					handleAdd();
				}
			}}
			class="input input-bordered input-xs min-w-0 flex-1 font-mono text-xs"
		/>
		<button type="button" class="btn btn-outline btn-xs shrink-0" onclick={handleAdd}>
			{addLabel}
		</button>
	</div>
	<div class="flex min-w-0 flex-wrap gap-1.5">
		{#if items.length === 0}
			<span class="text-[11px] text-base-content/55">{emptyText}</span>
		{:else}
			{#each items as item (item)}
				<span
					class="badge badge-sm h-auto max-w-full gap-1 border-base-300 bg-base-200 py-0.5 font-mono text-[11px] whitespace-normal [overflow-wrap:anywhere]"
				>
					<span class="min-w-0 [overflow-wrap:anywhere]">{item}</span>
					<button
						type="button"
						aria-label="Remove {item}"
						class="shrink-0 text-error hover:opacity-80"
						onclick={() => handleRemove(item)}
					>
						x
					</button>
				</span>
			{/each}
		{/if}
	</div>
</div>
