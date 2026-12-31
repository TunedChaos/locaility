<!-- dashboard/src/lib/components/control/TagListField.svelte -->
<script lang="ts">
	import FieldTierBadge from '$lib/components/control/FieldTierBadge.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { parseTagList } from '$lib/utils/control_helpers';

	let {
		path,
		label,
		placeholder = '',
		addLabel = 'Add',
		emptyText = 'None configured',
		fallback = []
	}: {
		path: string;
		label: string;
		placeholder?: string;
		addLabel?: string;
		emptyText?: string;
		fallback?: string[];
	} = $props();

	let rawInput = $state('');
	const items = $derived(controlStore.getEffective<string[]>(path, fallback));

	function handleAdd(): void {
		const incoming = parseTagList(rawInput);
		if (incoming.length === 0) return;
		const merged = Array.from(new Set([...items, ...incoming]));
		controlStore.setPatch(path, merged, fallback);
		rawInput = '';
	}

	function handleRemove(target: string): void {
		controlStore.setPatch(
			path,
			items.filter((x) => x !== target),
			fallback
		);
	}
</script>

<div class="flex flex-col gap-2 rounded-lg border border-base-300 bg-base-100 p-3 text-xs">
	<div class="flex flex-wrap items-center justify-between gap-1">
		<span class="font-medium text-base-content/85">{label}</span>
		<FieldTierBadge {path} />
	</div>
	<div class="flex gap-1.5">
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
			class="input input-bordered input-xs flex-1 font-mono text-xs"
		/>
		<button type="button" class="btn btn-outline btn-xs" onclick={handleAdd}>
			{addLabel}
		</button>
	</div>
	<div class="flex flex-wrap gap-1.5">
		{#if items.length === 0}
			<span class="text-[11px] text-base-content/55">{emptyText}</span>
		{:else}
			{#each items as item (item)}
				<span class="badge badge-sm gap-1 border-base-300 bg-base-200 font-mono text-[11px]">
					{item}
					<button
						type="button"
						aria-label="Remove {item}"
						class="text-error hover:opacity-80"
						onclick={() => handleRemove(item)}
					>
						x
					</button>
				</span>
			{/each}
		{/if}
	</div>
</div>
