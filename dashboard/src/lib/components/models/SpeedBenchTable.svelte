<!-- dashboard/src/lib/components/models/SpeedBenchTable.svelte -->
<script lang="ts">
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import ModelCell from '$lib/components/shell/ModelCell.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { SpeedBenchRow } from '$lib/types/gateway';
	import { fmtNum } from '$lib/utils/format';
	import { extractSpeedEnergyMetrics } from '$lib/utils/view_helpers';

	const speedBench = $derived(gatewayStore.speedBench);
	const payloadSource = $derived(speedBench?.source || 'empty');
	const rows = $derived(speedBench?.results ?? []);

	const enrichedRows = $derived(
		rows.map((row) => {
			const repoTail = row.hf_repo
				? String(row.hf_repo).split(/[\\/]/).pop() || ''
				: '';
			const energy = extractSpeedEnergyMetrics(row.details);
			const day = dayOf(row.measured_at);
			return { row, repoTail, energy, day };
		})
	);

	const showEnergyCols = $derived(
		enrichedRows.some((r) => r.energy.wallW !== null || r.energy.jPerTok !== null)
	);

	function dayOf(iso: string | null | undefined): string | null {
		if (!iso || typeof iso !== 'string') return null;
		const m = iso.match(/^(\d{4})-(\d{2})-(\d{2})/);
		return m ? m[0] : null;
	}

	function isSampleRow(row: SpeedBenchRow): boolean {
		return payloadSource === 'sample' || row.source === 'sample';
	}
</script>

<CollapsibleCard
	id="speed"
	title="Speed & Throughput Benchmarks"
	countBadge={rows.length > 0 ? `${rows.length} runs` : null}
>
	{#snippet headerActions()}
		<button
			type="button"
			class="btn btn-ghost btn-xs"
			onclick={() => void gatewayStore.fetchSpeedBench(true)}
		>
			Refresh
		</button>
	{/snippet}

	<div id="speed-bench" class="max-h-[420px] overflow-x-auto overflow-y-auto">
		{#if !speedBench && gatewayStore.speedBenchError}
			<span class="text-xs text-base-content/55">unavailable</span>
		{:else if !speedBench}
			<span class="text-xs text-base-content/55">loading</span>
		{:else if enrichedRows.length === 0}
			<span class="text-xs text-base-content/55">
				no throughput benchmarks recorded yet (run locaility bench speed)
			</span>
		{:else}
			<table class="table table-xs w-full">
				<thead>
					<tr>
						<th class="sticky top-0 z-10 bg-base-200 py-2">model</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">mode</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">quant</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">backend</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">pp tok/s</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">tg tok/s</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">ttft ms</th>
						{#if showEnergyCols}
							<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">wall W</th>
							<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">J/tok</th>
						{/if}
						<th class="sticky top-0 z-10 bg-base-200 py-2">source</th>
					</tr>
				</thead>
				<tbody>
					{#each enrichedRows as item, idx (`${item.row.model}-${item.row.mode ?? ''}-${idx}`)}
						<tr>
							<td class="py-2">
								<ModelCell alias={item.row.model} detail={item.repoTail || null} />
							</td>
							<td class="py-2 font-mono text-xs">{item.row.mode || '-'}</td>
							<td class="py-2 font-mono text-xs">{item.row.quant || '-'}</td>
							<td class="py-2 font-mono text-xs">{item.row.backend || '-'}</td>
							<td class="py-2 text-right font-mono text-xs tabular-nums">
								{item.row.pp_tok_s == null ? '-' : fmtNum(item.row.pp_tok_s)}
							</td>
							<td class="py-2 text-right font-mono text-xs tabular-nums">
								{item.row.tg_tok_s == null ? '-' : fmtNum(item.row.tg_tok_s)}
							</td>
							<td class="py-2 text-right font-mono text-xs tabular-nums">
								{item.row.ttft_ms == null ? '-' : fmtNum(item.row.ttft_ms)}
							</td>
							{#if showEnergyCols}
								<td class="py-2 text-right font-mono text-xs tabular-nums">
									{item.energy.wallW != null
										? `${item.energy.wallW.toFixed(0)} W`
										: '-'}
								</td>
								<td class="py-2 text-right font-mono text-xs tabular-nums">
									{item.energy.jPerTok != null
										? item.energy.jPerTok.toFixed(2)
										: '-'}
								</td>
							{/if}
							<td class="py-2">
								{#if isSampleRow(item.row)}
									<span class="pill warn badge badge-sm border-warning/45 bg-warning/15 font-mono text-[11px] whitespace-nowrap text-warning">
										Sample data
									</span>
								{:else}
									<span class="pill ready badge badge-sm border-success/45 bg-success/15 font-mono text-[11px] whitespace-nowrap text-success">
										{item.day ? `measured ${item.day}` : 'measured'}
									</span>
								{/if}
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		{/if}
	</div>
</CollapsibleCard>
