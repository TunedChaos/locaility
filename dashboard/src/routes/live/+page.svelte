<!-- dashboard/src/routes/live/+page.svelte -->
<script lang="ts">
	import { resolve } from '$app/paths';
	import LiveNodeFilterBar from '$lib/components/live/LiveNodeFilterBar.svelte';
	import LiveSlotColumn from '$lib/components/live/LiveSlotColumn.svelte';
	import QueueAndHoldsCard from '$lib/components/live/QueueAndHoldsCard.svelte';
	import UpcomingQueuePanel from '$lib/components/live/UpcomingQueuePanel.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import NodeBadge from '$lib/components/shell/NodeBadge.svelte';
	import PageSectionsBar from '$lib/components/shell/PageSectionsBar.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { PAGE_SECTIONS } from '$lib/utils/nav_catalog';
	import { groupLiveSlotsByNode } from '$lib/utils/view_helpers';

	const live = $derived(gatewayStore.live);
	const maxLines = $derived(live?.max_lines ?? 500);
	const slots = $derived(live?.slots ?? []);
	const grouped = $derived(groupLiveSlotsByNode(slots, gatewayStore.liveNodeFilter));
	const sectionedNodes = $derived(
		grouped.feedNodes.map((node) => ({
			node,
			nodeSlots: grouped.byNode.get(node) ?? []
		}))
	);
	const totalSectionSlots = $derived(
		sectionedNodes.reduce((sum, entry) => sum + entry.nodeSlots.length, 0)
	);

	function sectionSpanClass(slotCount: number): string {
		if (slotCount >= 3) {
			return '@min-[936px]/live-grid:col-span-2 @min-[1412px]/live-grid:col-span-3';
		}
		if (slotCount === 2) {
			return '@min-[936px]/live-grid:col-span-2';
		}
		return '';
	}
</script>

<div class="flex min-w-0 flex-col gap-4">
	<PageSectionsBar sections={PAGE_SECTIONS.live} />

	<CollapsibleCard
		id="live"
		title="Live Streams"
		countBadge={gatewayStore.activeLiveCount > 0
			? `${gatewayStore.activeLiveCount} active`
			: null}
	>
		{#snippet headerActions()}
			<a
				href="{resolve('/control')}?tab=gateway#ctrl-gw-tunables"
				class="btn btn-ghost btn-xs text-xs text-info no-underline"
			>
				Queue &amp; Loop Settings
			</a>
		{/snippet}
		<LiveNodeFilterBar />

		<div id="live-grid" class="@container/live-grid min-w-0">
			{#if gatewayStore.liveRestricted || live?.enabled === false}
				<div class="live-note py-6 text-center text-xs text-base-content/60">
					Live content disabled or restricted.
				</div>
			{:else if gatewayStore.authRequired && !live}
				<div class="live-note py-6 text-center text-xs text-warning">
					Admin token required to view live slot streams.
				</div>
			{:else if !live}
				<div class="live-note py-6 text-center text-xs text-base-content/55">
					Live view loading...
				</div>
			{:else if grouped.sectioned}
				<div
					class="live-node-sections grid min-w-0 grid-flow-row-dense grid-cols-1 items-start gap-4 @min-[936px]/live-grid:grid-cols-2 {totalSectionSlots >=
					3
						? '@min-[1412px]/live-grid:grid-cols-3'
						: ''}"
				>
					{#each sectionedNodes as { node, nodeSlots } (node)}
						<div
							class="live-node-section min-w-0 {sectionSpanClass(nodeSlots.length)}"
							data-node={node}
						>
							<div class="live-node-heading mb-2 flex flex-wrap items-center gap-2 text-xs">
								<NodeBadge {node} />
								<span class="font-medium text-base-content/80">
									{node === 'local' ? 'Local host' : 'Worker node'}
								</span>
								<span class="text-base-content/55">
									{nodeSlots.length} {nodeSlots.length === 1 ? 'feed' : 'feeds'}
								</span>
							</div>
							<div
								class="live-node-grid grid min-w-0 grid-cols-[repeat(auto-fit,minmax(min(100%,460px),1fr))] gap-3"
							>
								{#each nodeSlots as slot (slot.slot)}
									<LiveSlotColumn {slot} {maxLines} />
								{/each}
							</div>
						</div>
					{/each}
				</div>
			{:else}
				{#if grouped.flatSlots.length > 0}
					<div
						class="live-grid grid min-w-0 grid-cols-[repeat(auto-fit,minmax(min(100%,460px),1fr))] gap-3"
					>
						{#each grouped.flatSlots as slot (slot.slot)}
							<LiveSlotColumn {slot} {maxLines} />
						{/each}
					</div>
				{/if}

				{#if grouped.emptyMessage}
					<div class="live-note py-6 text-center text-xs text-base-content/60">
						{grouped.emptyMessage}
					</div>
				{/if}
			{/if}
		</div>

		<UpcomingQueuePanel />
	</CollapsibleCard>

	<QueueAndHoldsCard />
</div>
