<!-- dashboard/src/lib/components/nodes/ShardedModelsCard.svelte -->
<script lang="ts">
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import NodeBadge from '$lib/components/shell/NodeBadge.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { extractShardedModels } from '$lib/utils/sharding_helpers';

	const shardedModels = $derived(
		extractShardedModels(gatewayStore.slots?.slots, gatewayStore.health, gatewayStore.nodes)
	);
</script>

{#if shardedModels.length > 0}
	<CollapsibleCard
		id="sharded-models"
		title="Cross-Node Sharded Models"
		countBadge={`${shardedModels.length} slot${shardedModels.length === 1 ? '' : 's'}`}
	>
		<div id="sharded-models-list" class="flex min-w-0 flex-col gap-3">
			{#each shardedModels as card (card.slot)}
				<div
					data-testid="sharded-model-row"
					class="flex min-w-0 flex-col gap-2 rounded-lg border border-base-300 bg-base-100/85 p-3 text-xs"
				>
					<div class="flex min-w-0 flex-wrap items-center gap-1.5">
						<span
							class="pill badge badge-xs font-mono text-[10px] {card.state === 'ready'
								? 'border-success/45 bg-success/15 text-success'
								: card.state === 'loading'
									? 'border-warning/45 bg-warning/15 text-warning'
									: 'border-base-300 bg-base-200 text-base-content/55'}"
						>
							{card.state}
						</span>
						<strong class="font-mono text-xs font-semibold [overflow-wrap:anywhere]">
							{card.slot}
						</strong>
						<span
							class="pill badge badge-xs dev-sharded border-primary/45 bg-primary/15 font-mono text-[10px] text-primary"
						>
							SHARDED
						</span>
						{#if card.model}
							<span class="font-mono text-xs text-base-content [overflow-wrap:anywhere]">
								{card.model}
							</span>
						{:else}
							<span class="font-mono text-xs text-base-content/50">unloaded</span>
						{/if}
						{#if card.runtime}
							<span
								class="pill badge badge-xs border-base-300 bg-base-200 font-mono text-[10px] text-base-content/75"
							>
								{card.runtime}
							</span>
						{/if}
						{#if card.experimental}
							<span
								data-testid="sharded-experimental-chip"
								class="pill warn badge badge-xs border-warning/45 bg-warning/15 font-mono text-[10px] font-semibold text-warning"
							>
								experimental
							</span>
						{/if}
						{#if card.totalLayers !== null}
							<span
								class="pill badge badge-xs border-base-300 bg-base-200 font-mono text-[10px] text-base-content/70 tabular-nums"
							>
								{card.totalLayers} layers
							</span>
						{/if}
						{#if card.linkBadge}
							<span
								data-testid="sharded-link-badge"
								class="pill badge badge-xs font-mono text-[10px] {card.linkWarning
									? 'border-warning/45 bg-warning/15 text-warning'
									: 'border-success/40 bg-success/15 text-success'}"
							>
								{card.linkBadge}
							</span>
						{/if}
					</div>

					<div
						data-testid="sharded-layer-bar"
						class="flex h-6 w-full min-w-0 overflow-hidden rounded-md border border-base-300 bg-base-300/40"
					>
						{#each card.slices as sl (sl.node)}
							<div
								style="width: {sl.widthPct}%"
								title="{sl.node}: {sl.layerLabel} ({sl.sharePct.toFixed(1)}%)"
								class="flex min-w-0 items-center justify-center overflow-hidden border-r border-base-300/70 px-1.5 font-mono text-[10px] last:border-r-0 {sl.state ===
								'down'
									? 'bg-error/25 text-error'
									: sl.node === 'local'
										? 'bg-info/20 text-info'
										: 'bg-secondary/20 text-secondary'}"
							>
								<span class="min-w-0 truncate">{sl.node}: {sl.layerLabel}</span>
							</div>
						{/each}
					</div>

					<div class="flex min-w-0 flex-wrap items-center gap-1.5">
						{#each card.slices as sl (sl.node)}
							<div
								data-testid="sharded-slice-pill"
								class="inline-flex min-w-0 max-w-full flex-wrap items-center gap-1 rounded-md border px-2 py-1 font-mono text-[11px] [overflow-wrap:anywhere] {sl.state ===
								'down'
									? 'border-error/45 bg-error/10 text-error'
									: 'border-base-300 bg-base-200/60 text-base-content/80'}"
							>
								<NodeBadge node={sl.node} />
								<span>{sl.layerLabel}{!sl.layerLabel.endsWith('%') ? ` (${sl.sharePct.toFixed(1)}%)` : ''}</span>
								{#if sl.allocatedGib !== null}
									<span class="text-base-content/65 tabular-nums">
										{sl.allocatedGib.toFixed(1)} GiB
									</span>
								{/if}
								{#if sl.cacheEnabled}
									<span
										class="pill badge badge-xs border-accent/40 bg-accent/15 font-mono text-[10px] text-accent"
									>
										cached
									</span>
								{/if}
								<span
									class="pill badge badge-xs font-mono text-[10px] {sl.state === 'down'
										? 'border-error/45 bg-error/15 text-error'
										: 'border-success/40 bg-success/15 text-success'}"
								>
									{sl.state}
								</span>
							</div>
						{/each}
					</div>

					{#if card.linkWarning}
						<div
							data-testid="sharded-link-warning"
							class="rounded-md border border-warning/40 bg-warning/10 px-2.5 py-1.5 text-[11px] text-warning [overflow-wrap:anywhere]"
						>
							{card.linkWarning}
						</div>
					{/if}
				</div>
			{/each}
		</div>
	</CollapsibleCard>
{/if}
