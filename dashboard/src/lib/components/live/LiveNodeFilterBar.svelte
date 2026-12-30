<!-- dashboard/src/lib/components/live/LiveNodeFilterBar.svelte -->
<script lang="ts">
	import { gatewayStore } from '$lib/stores/gateway.svelte';

	const knownNodes = $derived(gatewayStore.knownNodes);
	const activeFilter = $derived(gatewayStore.liveNodeFilter);
	const slots = $derived(gatewayStore.live?.slots ?? []);

	const counts = $derived.by(() => {
		const map = new Map<string, number>();
		let total = 0;
		for (const s of slots) {
			if (!s || !s.slot) continue;
			const node = s.node && s.node.trim() ? s.node.trim() : 'local';
			map.set(node, (map.get(node) ?? 0) + 1);
			total += 1;
		}
		return { map, total };
	});

	$effect(() => {
		if (activeFilter !== 'all' && !knownNodes.includes(activeFilter)) {
			gatewayStore.selectLiveNode('all');
		}
	});
</script>

<div
	id="live-node-bar"
	hidden={knownNodes.length <= 1 || gatewayStore.liveRestricted}
	class="live-node-bar mb-3 flex flex-wrap items-center gap-2"
>
	<span class="text-xs text-base-content/60">node</span>
	<div
		class="seg inline-flex flex-wrap overflow-hidden rounded-md border border-base-300 bg-base-100/80"
		role="group"
		aria-label="Live node filter"
	>
		<button
			type="button"
			data-live-filter="all"
			aria-pressed={activeFilter === 'all'}
			class="inline-flex items-baseline gap-1.5 border-r border-base-300 px-2.5 py-1 text-xs font-medium transition-colors {activeFilter ===
			'all'
				? 'bg-primary text-primary-content'
				: 'text-base-content/80 hover:bg-base-300/60'}"
			onclick={() => gatewayStore.selectLiveNode('all')}
		>
			<span>All</span>
			<span
				class="live-node-count font-mono text-[11px] tabular-nums {activeFilter === 'all'
					? 'text-primary-content/90'
					: 'text-base-content/55'}"
			>
				{counts.total}
			</span>
		</button>

		{#each knownNodes as node (node)}
			<button
				type="button"
				data-live-filter={node}
				aria-pressed={activeFilter === node}
				class="inline-flex items-baseline gap-1.5 border-r border-base-300 px-2.5 py-1 font-mono text-xs font-medium transition-colors last:border-r-0 {activeFilter ===
				node
					? 'bg-primary text-primary-content'
					: 'text-base-content/80 hover:bg-base-300/60'}"
				onclick={() => gatewayStore.selectLiveNode(node)}
			>
				<span>{node}</span>
				<span
					class="live-node-count text-[11px] tabular-nums {activeFilter === node
						? 'text-primary-content/90'
						: 'text-base-content/55'}"
				>
					{counts.map.get(node) ?? 0}
				</span>
			</button>
		{/each}
	</div>
</div>
