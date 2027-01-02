<!-- dashboard/src/lib/components/overview/HistorySection.svelte -->
<script lang="ts">
	import RangeToolbar from '$lib/components/charts/RangeToolbar.svelte';
	import TimeSeriesChart from '$lib/components/charts/TimeSeriesChart.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import ModelCell from '$lib/components/shell/ModelCell.svelte';
	import NodeBadge from '$lib/components/shell/NodeBadge.svelte';
	import RoutingHistoryCard from '$lib/components/overview/RoutingHistoryCard.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { fmtNum, fmtUsd } from '$lib/utils/format';

	const CHART_COLORS = {
		green: '#3fb950',
		orange: '#f0883e',
		blue: '#58a6ff',
		purple: '#d2a8ff',
		red: '#f85149'
	} as const;

	const hist = $derived(gatewayStore.currentHistory);
	const histErr = $derived(gatewayStore.currentHistoryError);
	const unavailable = $derived(Boolean(histErr && !hist));
	const notEnough = $derived(!unavailable && (!hist || !hist.enough));

	const chartEmptyMsg = $derived(
		unavailable ? 'history unavailable' : notEnough ? 'not enough data yet' : ''
	);

	const loadLegendSuffix = $derived(gatewayStore.hasRemoteNodes ? ' (local)' : '');

	const loadLegend = $derived([
		{ label: 'queue depth', color: CHART_COLORS.blue },
		{ label: `RAM used GiB${loadLegendSuffix}`, color: CHART_COLORS.green },
		{ label: `VRAM used GiB${loadLegendSuffix}`, color: CHART_COLORS.purple },
		{ label: `RAM ceiling (total - reserve)${loadLegendSuffix}`, color: CHART_COLORS.red }
	]);

	const shareLegend = [
		{ label: 'local requests', color: CHART_COLORS.green },
		{ label: 'cloud (skipped) requests', color: CHART_COLORS.orange }
	];

	const savingsRollup = $derived.by(() => {
		if (!hist || !hist.enough) return null;
		const sv = hist.savings ?? {};
		const savedTokens = sv.cloud_tokens_avoided ?? 0;
		const rates = hist.rates ?? {};
		const grossUsd =
			sv.est_cloud_saved_usd !== null && sv.est_cloud_saved_usd !== undefined
				? sv.est_cloud_saved_usd
				: (savedTokens * ((rates.input_usd_per_1m ?? 0) + (rates.output_usd_per_1m ?? 0))) /
					2 /
					1e6;
		return {
			savedTokens,
			grossUsd,
			cloudSpendUsd: sv.est_cloud_spend_usd ?? 0,
			retryPct: sv.retry_pct ?? 0,
			retryTokens: sv.retry_tokens ?? 0,
			newPrompt: sv.new_prompt_tokens ?? 0,
			cachedPrompt: sv.cached_prompt_tokens ?? 0,
			cloudTokens: (sv.cloud_tokens_in ?? 0) + (sv.cloud_tokens_out ?? 0),
			escalations: sv.escalation_requests ?? 0
		};
	});

	const effortRollup = $derived(hist?.effort ?? null);
	const modelsList = $derived(hist?.enough ? (hist.models ?? []) : []);
	const modelRows = $derived(
		modelsList.map((m) => ({
			...m,
			placement: gatewayStore.modelPlacement(m.model),
			loopAborted: gatewayStore.usage?.loop_aborted_by_model?.[m.model] ?? 0
		}))
	);
	const maxModelRequests = $derived(
		modelsList.length > 0 ? Math.max(...modelsList.map((m) => m.requests), 1) : 1
	);
</script>

<CollapsibleCard id="history" title="History Analytics" countBadge={gatewayStore.historyRange}>
	<div class="@container/history flex min-w-0 flex-col gap-4">
		<RangeToolbar />

		<div class="grid grid-cols-1 gap-4 @min-[900px]/history:grid-cols-12">
			<CollapsibleCard id="share" title="Local vs cloud share" class="@min-[900px]/history:col-span-7">
				<div id="lg-share" class="mb-2 flex flex-wrap items-center gap-3 text-xs text-base-content/75">
					{#each shareLegend as item (item.label)}
						<span class="inline-flex items-center gap-1.5">
							<i
								class="inline-block h-2.5 w-2.5 rounded-xs"
								style="background:{item.color}"
							></i>
							{item.label}
						</span>
					{/each}
				</div>
				<TimeSeriesChart
					id="ch-share"
					timestamps={hist?.t ?? []}
					range={hist?.range ?? gatewayStore.historyRange}
					emptyMessage={chartEmptyMsg}
					series={[
						{
							kind: 'stack',
							color: CHART_COLORS.green,
							values: hist?.cloud_share?.local_requests ?? []
						},
						{
							kind: 'stack',
							color: CHART_COLORS.orange,
							values: hist?.cloud_share?.cloud_requests ?? []
						}
					]}
				/>
			</CollapsibleCard>

			<CollapsibleCard id="savings" title="Savings" class="@min-[900px]/history:col-span-5">
				<div id="ch-savings">
					{#if chartEmptyMsg || !savingsRollup}
						<div
							class="flex min-h-36 items-center justify-center rounded-md border border-dashed border-base-300/80 px-4 py-6 text-center text-xs text-base-content/55"
						>
							{chartEmptyMsg || 'not enough data yet'}
						</div>
					{:else}
						<div class="grid grid-cols-2 gap-2.5">
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-sm font-semibold tabular-nums">
									{fmtNum(savingsRollup.savedTokens)}
								</div>
								<div class="l text-[11px] text-base-content/60">first-pass tokens local</div>
							</div>
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-sm font-semibold text-success tabular-nums">
									{fmtUsd(savingsRollup.grossUsd)}
								</div>
								<div class="l text-[11px] text-base-content/60">
									est. gross avoided (upper bound)
								</div>
							</div>
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-sm font-semibold tabular-nums">
									{fmtUsd(savingsRollup.cloudSpendUsd)}
								</div>
								<div class="l text-[11px] text-base-content/60">est. cloud spend</div>
							</div>
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-sm font-semibold tabular-nums">
									{savingsRollup.retryPct.toFixed(1)}% ({fmtNum(savingsRollup.retryTokens)} tok)
								</div>
								<div class="l text-[11px] text-base-content/60">retry churn</div>
							</div>
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-xs font-semibold tabular-nums">
									benchmarks: {hist?.savings?.benchmark_requests ?? 0} requests, {fmtUsd(
										hist?.savings?.est_benchmark_usd ?? 0
									)} at cloud rates (not counted)
								</div>
								<div class="l text-[11px] text-base-content/60">
									benchmark traffic, left out of savings and retries
								</div>
							</div>
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-xs font-semibold tabular-nums">
									{fmtNum(savingsRollup.newPrompt)} new / {fmtNum(savingsRollup.cachedPrompt)} cached
								</div>
								<div class="l text-[11px] text-base-content/60">prompt tokens</div>
							</div>
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-xs font-semibold tabular-nums">
									{fmtNum(savingsRollup.cloudTokens)} ({savingsRollup.escalations} esc)
								</div>
								<div class="l text-[11px] text-base-content/60">recorded cloud tokens</div>
							</div>
						</div>
					{/if}
				</div>
			</CollapsibleCard>

			<CollapsibleCard
				id="load"
				title="Queue and load"
				scopeId="load-scope"
				showScope={gatewayStore.hasRemoteNodes}
				scopeTitle="RAM and VRAM metrics from the local coordinator host"
				class="@min-[900px]/history:col-span-7"
			>
				<div id="lg-load" class="mb-2 flex flex-wrap items-center gap-3 text-xs text-base-content/75">
					{#each loadLegend as item (item.label)}
						<span class="inline-flex items-center gap-1.5">
							<i
								class="inline-block h-2.5 w-2.5 rounded-xs"
								style="background:{item.color}"
							></i>
							{item.label}
						</span>
					{/each}
				</div>
				<TimeSeriesChart
					id="ch-load"
					timestamps={hist?.t ?? []}
					range={hist?.range ?? gatewayStore.historyRange}
					emptyMessage={chartEmptyMsg}
					series={[
						{ color: CHART_COLORS.blue, values: hist?.queue?.depth ?? [] },
						{ color: CHART_COLORS.green, values: hist?.resources?.ram_used_gib ?? [] },
						{ color: CHART_COLORS.purple, values: hist?.resources?.vram_used_gib ?? [] }
					]}
					dashed={[
						{
							value: hist?.resources?.ram_reserve_gib ?? null,
							total: hist?.resources?.ram_total_gib ?? null,
							color: CHART_COLORS.red
						}
					]}
				/>
			</CollapsibleCard>

			<CollapsibleCard id="effort" title="Effort" class="@min-[900px]/history:col-span-5">
				<div id="ch-effort">
					{#if unavailable}
						<div
							class="flex min-h-36 items-center justify-center rounded-md border border-dashed border-base-300/80 px-4 py-6 text-center text-xs text-base-content/55"
						>
							history unavailable
						</div>
					{:else if !effortRollup || !effortRollup.tasks}
						<div
							class="flex min-h-36 items-center justify-center rounded-md border border-dashed border-base-300/80 px-4 py-6 text-center text-xs text-base-content/55"
						>
							not enough data yet (no task effort recorded)
						</div>
					{:else}
						<div class="grid grid-cols-2 gap-2.5 sm:grid-cols-3">
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-sm font-semibold tabular-nums">
									{effortRollup.tasks}
								</div>
								<div class="l text-[11px] text-base-content/60">tasks</div>
							</div>
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-sm font-semibold tabular-nums">
									{fmtNum(effortRollup.avg_rounds)}
								</div>
								<div class="l text-[11px] text-base-content/60">avg rounds</div>
							</div>
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-sm font-semibold tabular-nums">
									{effortRollup.clean_first_pass_pct === null ||
									effortRollup.clean_first_pass_pct === undefined
										? '-'
										: `${fmtNum(effortRollup.clean_first_pass_pct)}%`}
								</div>
								<div class="l text-[11px] text-base-content/60">clean first pass</div>
							</div>
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-sm font-semibold tabular-nums">
									{fmtNum(effortRollup.avg_tokens)}
								</div>
								<div class="l text-[11px] text-base-content/60">avg tokens</div>
							</div>
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-sm font-semibold tabular-nums">
									{effortRollup.avg_wall_ms === null ||
									effortRollup.avg_wall_ms === undefined
										? '-'
										: `${fmtNum(effortRollup.avg_wall_ms / 1000)}s`}
								</div>
								<div class="l text-[11px] text-base-content/60">avg wall time</div>
							</div>
						</div>
					{/if}
				</div>
			</CollapsibleCard>

			<CollapsibleCard id="models" title="Model performance" class="@min-[900px]/history:col-span-12">
				<div id="ch-models" class="min-w-0 overflow-x-auto">
					{#if unavailable}
						<div
							class="flex min-h-28 items-center justify-center rounded-md border border-dashed border-base-300/80 px-4 py-6 text-center text-xs text-base-content/55"
						>
							history unavailable
						</div>
					{:else if modelsList.length === 0}
						<div
							class="flex min-h-28 items-center justify-center rounded-md border border-dashed border-base-300/80 px-4 py-6 text-center text-xs text-base-content/55"
						>
							not enough data yet
						</div>
					{:else}
						<table class="table table-xs w-full">
							<thead>
								<tr class="text-[11px] text-base-content/60 uppercase">
									<th>model</th>
									<th>node</th>
									<th class="text-right">requests</th>
									<th class="text-right">tok/s</th>
									<th class="text-right">first token</th>
									<th class="w-32">use</th>
								</tr>
							</thead>
							<tbody>
								{#each modelRows as m (m.model)}
									<tr>
										<td>
											<div class="flex min-w-0 flex-wrap items-center gap-1.5 [overflow-wrap:anywhere]">
												<ModelCell alias={m.model} />
												{#if m.loopAborted > 0}
													<span
														class="badge badge-xs border-warning/40 bg-warning/15 font-mono text-[10px] whitespace-normal text-warning [overflow-wrap:anywhere]"
														title="Mid-stream loops or stalls aborted by gateway.loop_guard"
													>
														{m.loopAborted} loop
													</span>
												{/if}
											</div>
										</td>
										<td>
											{#if m.placement.nodes.length > 0}
												<div class="flex flex-wrap items-center gap-1">
													{#each m.placement.nodes as n (n)}
														<NodeBadge node={n} muted={m.placement.muted} />
													{/each}
												</div>
											{:else}
												<span class="text-xs text-base-content/50">-</span>
											{/if}
										</td>
										<td class="text-right font-mono text-xs tabular-nums">
											{m.requests}
										</td>
										<td class="text-right font-mono text-xs tabular-nums">
											{fmtNum(m.tok_s)}
										</td>
										<td class="text-right font-mono text-xs tabular-nums">
											{m.ttft_ms === null || m.ttft_ms === undefined
												? '-'
												: `${fmtNum(m.ttft_ms)} ms`}
										</td>
										<td>
											<div class="h-2 w-full rounded-full bg-base-300/70">
												<div
													class="h-2 rounded-full bg-info"
													style="width:{Math.round((100 * m.requests) / maxModelRequests)}%"
												></div>
											</div>
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					{/if}
				</div>
			</CollapsibleCard>

			<RoutingHistoryCard />
		</div>
	</div>
</CollapsibleCard>
