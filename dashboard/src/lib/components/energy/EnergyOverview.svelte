<!-- dashboard/src/lib/components/energy/EnergyOverview.svelte -->
<script lang="ts">
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import NodeBadge from '$lib/components/shell/NodeBadge.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { EnergyRange } from '$lib/types/energy';
	import { ALL_ENERGY_RANGES, fmtFixed, fmtKwh } from '$lib/utils/format';

	const energy = $derived(gatewayStore.energy);
	const latest = $derived(energy?.latest ?? null);
	const summary = $derived(energy?.summary ?? null);
	const cfg = $derived(energy?.config ?? null);
	const ups = $derived(energy?.ups ?? null);
	const hintObj = $derived(energy?.hint ?? null);
	const fleet = $derived(energy?.fleet ?? null);
	const nodeEntries = $derived(energy?.nodes ?? []);
	const nodeRows = $derived(
		nodeEntries.map((ne) => ({
			ne,
			nodeName: ne.node || ne.name || 'worker',
			nodeUpsState: ne.ups_state ?? ne.ups?.reading?.state ?? null,
			nodeCost: ne.wall_cost ?? ne.summary?.cost ?? null
		}))
	);

	const currency = $derived(summary?.currency || cfg?.currency || 'USD');
	const rangeLabel = $derived(summary?.range || gatewayStore.energyRange);
	const fleetReportingNodes = $derived(
		fleet?.reporting_nodes ??
			fleet?.nodes_reporting ??
			(nodeEntries.length > 0 ? 1 + nodeEntries.length : 1)
	);
	const hasFleetEnergy = $derived(Boolean(fleetReportingNodes > 1 || nodeEntries.length > 0));
	const showScopeBadge = $derived(
		fleetReportingNodes > 1 || (gatewayStore.hasRemoteNodes && !hasFleetEnergy)
	);
	const scopeBadgeLabel = $derived(
		fleetReportingNodes > 1 ? `fleet (${fleetReportingNodes})` : 'local'
	);

	const wallNow = $derived(
		latest?.wall_w !== null && latest?.wall_w !== undefined
			? latest.wall_w
			: (ups?.reading?.wall_w ?? null)
	);
	const showWallNow = $derived(
		Boolean(ups?.enabled || (wallNow !== null && wallNow !== undefined))
	);
	const hasTare = $derived((cfg?.ups?.tare_w ?? 0) > 0);
	const hostWallNow = $derived(
		hasTare && ups?.reading?.host_wall_w != null ? ups.reading.host_wall_w : null
	);
	const effectiveWallKwh = $derived(
		hasTare && summary?.host_wall_kwh != null ? summary.host_wall_kwh : (summary?.wall_kwh ?? null)
	);

	const combinedHint = $derived.by(() => {
		if (!energy) return '';
		let text = hintObj?.hint || '';
		if (ups?.block_reason) {
			text = ups.block_reason + (text ? ` | ${text}` : '');
		}
		if (hintObj?.defer_heavy_jobs) {
			text += ' (app guard: defer heavy jobs)';
		}
		return text;
	});

	function selectRange(r: string): void {
		gatewayStore.setEnergyRange(r as EnergyRange);
	}
</script>

<CollapsibleCard
	id="energy"
	title="Power Draw, Generation & Cumulative Energy"
	scopeId="energy-scope"
	scopeLabel={scopeBadgeLabel}
	showScope={showScopeBadge}
	scopeTitle={fleetReportingNodes > 1
		? `Aggregated across ${fleetReportingNodes} reporting nodes`
		: 'Host-local power sensors (remote worker energy not aggregated)'}
>
	{#snippet headerActions()}
		<div
			id="energy-ranges"
			class="seg inline-flex overflow-hidden rounded-md border border-base-300 bg-base-100"
			role="group"
			aria-label="Energy summary range"
		>
			{#each ALL_ENERGY_RANGES as r (r)}
				<button
					type="button"
					aria-pressed={gatewayStore.energyRange === r}
					class="border-r border-base-300 px-2.5 py-1 font-mono text-xs last:border-r-0 {gatewayStore.energyRange ===
					r
						? 'bg-primary text-primary-content'
						: 'text-base-content/75 hover:bg-base-300/60'}"
					onclick={() => selectRange(r)}
				>
					{r}
				</button>
			{/each}
		</div>
	{/snippet}

	<div class="flex min-w-0 flex-col gap-3">
		<div id="energy-stats">
			{#if !energy && gatewayStore.authRequired}
				<span class="text-xs text-warning">Admin token required to view energy telemetry.</span>
			{:else if !energy && gatewayStore.energyError}
				<span class="text-xs text-base-content/55">unavailable</span>
			{:else if !energy}
				<span class="text-xs text-base-content/55">loading</span>
			{:else}
				<div class="grid grid-cols-2 gap-2.5 sm:grid-cols-3 lg:grid-cols-5">
					<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
						<div class="v font-mono text-base font-semibold tabular-nums">
							{fmtFixed(latest?.gpu_w, 0, ' W')}
						</div>
						<div class="l text-[11px] text-base-content/60">gpu now</div>
					</div>

					<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
						<div class="v font-mono text-base font-semibold tabular-nums">
							{fmtFixed(latest?.cpu_w, 0, ' W')}
						</div>
						<div class="l text-[11px] text-base-content/60">
							{latest?.cpu_estimated ? 'cpu now (estimated)' : 'cpu now'}
						</div>
					</div>

					<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
						<div class="v font-mono text-base font-semibold tabular-nums">
							{fmtFixed(latest?.total_w, 0, ' W')}
						</div>
						<div class="l text-[11px] text-base-content/60">total now</div>
					</div>

					{#if showWallNow}
						<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
							<div class="v font-mono text-base font-semibold text-accent tabular-nums">
								{fmtFixed(wallNow, 0, ' W')}
							</div>
							<div class="l text-[11px] text-base-content/60">wall now (UPS)</div>
						</div>
					{/if}

					{#if hostWallNow !== null}
						<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
							<div class="v font-mono text-base font-semibold text-accent tabular-nums">
								{fmtFixed(hostWallNow, 0, ' W')}
							</div>
							<div class="l text-[11px] text-base-content/60">host wall (tared)</div>
						</div>
					{/if}

					{#if fleetReportingNodes > 1 && fleet?.wall_w != null}
						<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
							<div class="v font-mono text-base font-semibold text-info tabular-nums">
								{fmtFixed(fleet.wall_w, 0, ' W')}
							</div>
							<div class="l text-[11px] text-base-content/60">fleet wall now</div>
						</div>
					{/if}

					{#if fleetReportingNodes > 1 && fleet?.wall_kwh != null}
						<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
							<div class="v font-mono text-base font-semibold text-info tabular-nums">
								{fmtKwh(fleet.wall_kwh)}
							</div>
							<div class="l text-[11px] text-base-content/60">fleet wall kWh {rangeLabel}</div>
						</div>
					{/if}

					{#if fleetReportingNodes > 1 && fleet?.wall_cost != null}
						<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
							<div class="v font-mono text-base font-semibold text-info tabular-nums">
								{Number(fleet.wall_cost).toFixed(2)} {currency}
							</div>
							<div class="l text-[11px] text-base-content/60">fleet wall cost {rangeLabel}</div>
						</div>
					{/if}

					<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
						<div class="v font-mono text-base font-semibold tabular-nums">
							{fmtFixed(latest?.generation_w, 0, ' W')}
						</div>
						<div class="l text-[11px] text-base-content/60">generation now</div>
					</div>

					<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
						<div class="v font-mono text-base font-semibold tabular-nums">
							{fmtFixed(latest?.net_w, 0, ' W')}
						</div>
						<div class="l text-[11px] text-base-content/60">net now</div>
					</div>

					<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
						<div class="v font-mono text-base font-semibold tabular-nums">
							{fmtKwh(summary?.total_kwh)}
						</div>
						<div class="l text-[11px] text-base-content/60">kWh {rangeLabel}</div>
					</div>

					{#if effectiveWallKwh !== null}
						<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
							<div class="v font-mono text-base font-semibold text-accent tabular-nums">
								{fmtKwh(effectiveWallKwh)}
							</div>
							<div class="l text-[11px] text-base-content/60">wall kWh {rangeLabel}</div>
						</div>
					{/if}

					<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
						<div class="v font-mono text-base font-semibold tabular-nums">
							{summary?.cost !== null && summary?.cost !== undefined
								? `${Number(summary.cost).toFixed(2)} ${currency}`
								: '-'}
						</div>
						<div class="l text-[11px] text-base-content/60">cost {rangeLabel}</div>
					</div>

					{#if summary?.wall_cost !== null && summary?.wall_cost !== undefined}
						<div class="rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
							<div class="v font-mono text-base font-semibold text-accent tabular-nums">
								{Number(summary.wall_cost).toFixed(2)} {currency}
							</div>
							<div class="l text-[11px] text-base-content/60">wall cost {rangeLabel}</div>
						</div>
					{/if}
				</div>
			{/if}
		</div>

		<div
			id="energy-hint"
			class="min-w-0 text-xs [overflow-wrap:anywhere] {hintObj?.defer_heavy_jobs || ups?.block_reason
				? 'rounded-md border border-warning/45 bg-warning/10 px-3 py-2 font-medium text-warning'
				: 'text-base-content/70'}"
		>
			{combinedHint}
		</div>

		{#if hasFleetEnergy}
			<div class="mt-1 flex flex-col gap-2 border-t border-base-300/80 pt-3">
				<div class="flex flex-wrap items-center justify-between gap-2 text-xs">
					<span class="font-semibold text-base-content">Fleet Energy Rollup</span>
					{#if fleet}
						<span class="font-mono text-base-content/70 tabular-nums">
							{fmtFixed(fleet.total_w, 0, ' W')} total
							{#if fleet.wall_w != null}
								| {fmtFixed(fleet.wall_w, 0, ' W')} wall
							{/if}
							| {fmtKwh(fleet.total_kwh)}
							{#if fleet.cost != null}
								| {Number(fleet.cost).toFixed(2)} {fleet.currency || currency}
							{/if}
							{#if fleet.nodes_reporting != null && fleet.nodes_total != null}
								({fleet.nodes_reporting}/{fleet.nodes_total} nodes)
							{/if}
						</span>
					{/if}
				</div>

				{#if nodeEntries.length > 0}
					<div class="overflow-x-auto">
						<table class="table table-xs w-full">
							<thead>
								<tr>
									<th>node</th>
									<th>role</th>
									<th class="text-right">gpu</th>
									<th class="text-right">cpu</th>
									<th class="text-right">wall</th>
									<th class="text-right">kWh {rangeLabel}</th>
									<th class="text-right">cost</th>
									<th>UPS</th>
								</tr>
							</thead>
							<tbody>
								{#each nodeRows as row (row.nodeName)}
									<tr>
										<td><NodeBadge node={row.nodeName} /></td>
										<td class="font-mono text-xs">{row.ne.role || 'worker'}</td>
										<td class="text-right font-mono tabular-nums">
											{fmtFixed(row.ne.latest?.gpu_w, 0, ' W')}
										</td>
										<td class="text-right font-mono tabular-nums">
											{fmtFixed(row.ne.latest?.cpu_w, 0, ' W')}
										</td>
										<td class="text-right font-mono tabular-nums">
											{fmtFixed(
												row.ne.wall_w ?? row.ne.latest?.wall_w ?? row.ne.ups?.reading?.wall_w,
												0,
												' W'
											)}
										</td>
										<td class="text-right font-mono tabular-nums">
											{fmtKwh(
												row.ne.host_wall_kwh ??
													row.ne.wall_kwh ??
													row.ne.total_kwh ??
													row.ne.summary?.total_kwh
											)}
										</td>
										<td class="text-right font-mono tabular-nums">
											{row.nodeCost != null
												? `${Number(row.nodeCost).toFixed(2)} ${row.ne.summary?.currency || currency}`
												: '-'}
										</td>
										<td>
											{#if row.nodeUpsState}
												<span
													class="badge badge-xs font-mono {row.nodeUpsState === 'OB'
														? 'border-error/45 bg-error/15 text-error'
														: 'border-success/40 bg-success/15 text-success'}"
												>
													{row.nodeUpsState}{row.ne.battery_pct != null
														? ` ${Math.round(row.ne.battery_pct)}%`
														: ''}
												</span>
											{:else if row.ne.error}
												<span class="text-xs text-error">{row.ne.error}</span>
											{:else}
												<span class="text-xs text-base-content/45">-</span>
											{/if}
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{/if}
			</div>
		{/if}
	</div>
</CollapsibleCard>
