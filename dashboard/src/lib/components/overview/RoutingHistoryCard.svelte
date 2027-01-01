<!-- dashboard/src/lib/components/overview/RoutingHistoryCard.svelte -->
<script lang="ts">
	import TimeSeriesChart from '$lib/components/charts/TimeSeriesChart.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { fmtNum } from '$lib/utils/format';

	const COLORS = {
		bandit: '#3fb950',
		fallback: '#58a6ff',
		bypass: '#f0883e',
		pinned: '#d2a8ff'
	} as const;

	const hist = $derived(gatewayStore.currentHistory);
	const histErr = $derived(gatewayStore.currentHistoryError);
	const unavailable = $derived(Boolean(histErr && !hist));
	const notEnough = $derived(!unavailable && (!hist || !hist.enough));
	const routing = $derived(hist?.routing ?? null);

	const chartEmptyMsg = $derived(
		unavailable ? 'history unavailable' : notEnough ? 'not enough data yet' : ''
	);

	const legend = [
		{ label: 'bandit primary', color: COLORS.bandit },
		{ label: 'fallback', color: COLORS.fallback },
		{ label: 'cloud bypass', color: COLORS.bypass },
		{ label: 'pinned', color: COLORS.pinned }
	] as const;

	const series = $derived([
		{ kind: 'stack' as const, color: COLORS.bandit, values: routing?.bandit_primary ?? [] },
		{ kind: 'stack' as const, color: COLORS.fallback, values: routing?.fallback ?? [] },
		{
			kind: 'stack' as const,
			color: COLORS.bypass,
			values: routing?.bandit_cloud_bypass ?? []
		},
		{ kind: 'stack' as const, color: COLORS.pinned, values: routing?.pinned ?? [] }
	]);

	const totals = $derived(routing?.totals ?? null);

	const tiles = $derived(
		totals
			? [
					{
						label: 'bandit share %',
						value: `${totals.bandit_share_pct.toFixed(1)}%`,
						accent: 'text-success'
					},
					{ label: 'bandit primary', value: fmtNum(totals.bandit_primary), accent: '' },
					{ label: 'fallback', value: fmtNum(totals.fallback), accent: '' },
					{
						label: 'cloud bypass',
						value: fmtNum(totals.bandit_cloud_bypass),
						accent: 'text-warning'
					},
					{ label: 'pinned', value: fmtNum(totals.pinned), accent: '' },
					{ label: 'auto routed', value: fmtNum(totals.auto_routed), accent: '' }
				]
			: []
	);

	const sourcePills = $derived(
		Object.entries(routing?.by_source ?? {})
			.sort((a, b) => b[1] - a[1])
			.map(([source, count]) => ({ source, count }))
	);
</script>

<CollapsibleCard
	id="routing-sources"
	title="Bandit &amp; failover routing"
	class="@min-[900px]/history:col-span-12"
>
	<div class="@container/routing min-w-0">
		<div class="grid grid-cols-1 gap-4 @min-[860px]/routing:grid-cols-12">
			<div class="min-w-0 @min-[860px]/routing:col-span-7">
			<div
				id="lg-routing"
				class="mb-2 flex flex-wrap items-center gap-3 text-xs text-base-content/75"
			>
				{#each legend as item (item.label)}
					<span class="inline-flex items-center gap-1.5">
						<i class="inline-block h-2.5 w-2.5 rounded-xs" style="background:{item.color}"></i>
						{item.label}
					</span>
				{/each}
			</div>
			<TimeSeriesChart
				id="ch-routing"
				timestamps={hist?.t ?? []}
				range={hist?.range ?? gatewayStore.historyRange}
				emptyMessage={chartEmptyMsg}
				series={series}
			/>
		</div>

		<div class="min-w-0 @min-[860px]/routing:col-span-5">
			{#if chartEmptyMsg || !routing}
				<div
					class="flex min-h-36 items-center justify-center rounded-md border border-dashed border-base-300/80 px-4 py-6 text-center text-xs text-base-content/55"
				>
					{chartEmptyMsg || 'not enough data yet'}
				</div>
			{:else}
				<div class="grid grid-cols-2 gap-2.5 sm:grid-cols-3">
					{#each tiles as tile (tile.label)}
						<div
							class="min-w-0 rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2 [overflow-wrap:anywhere]"
						>
							<div class="v font-mono text-sm font-semibold tabular-nums {tile.accent}">
								{tile.value}
							</div>
							<div class="l text-[11px] text-base-content/60">{tile.label}</div>
						</div>
					{/each}
				</div>

				<div class="mt-3 min-w-0">
					<div class="mb-1.5 text-[11px] text-base-content/60">routing sources</div>
					{#if sourcePills.length === 0}
						<div class="text-xs text-base-content/55 [overflow-wrap:anywhere]">
							no auto-routed bandit or failover events in this window
						</div>
					{:else}
						<div class="flex flex-wrap gap-1.5">
							{#each sourcePills as pill (pill.source)}
								<span
									class="inline-flex max-w-full min-w-0 items-center gap-1.5 rounded-full border border-base-300/70 bg-base-100/70 px-2 py-0.5 text-[11px] [overflow-wrap:anywhere]"
								>
									<span class="font-mono text-base-content/80">{pill.source}</span>
									<span class="font-mono font-semibold text-base-content tabular-nums">
										{fmtNum(pill.count)}
									</span>
								</span>
							{/each}
						</div>
					{/if}
				</div>
			{/if}
		</div>
		</div>
	</div>
</CollapsibleCard>
