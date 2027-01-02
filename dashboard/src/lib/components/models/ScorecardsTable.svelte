<!-- dashboard/src/lib/components/models/ScorecardsTable.svelte -->
<script lang="ts">
	import { resolve } from '$app/paths';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import ModeBadges from '$lib/components/shell/ModeBadges.svelte';
	import ModelCell from '$lib/components/shell/ModelCell.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { fmtNum } from '$lib/utils/format';
	import { normalizeExecutionTier } from '$lib/utils/mode_helpers';
	import {
		escalationTone,
		filterScorecardRows,
		posteriorCredibleBandPct,
		scorecardSourceBadge,
		shortFingerprint
	} from '$lib/utils/scorecard_helpers';

	const scorecards = $derived(gatewayStore.scorecards);
	const router = $derived(scorecards?.router ?? null);
	const rows = $derived(scorecards?.rows ?? []);

	let tierFilter = $state('all');
	let nodeFilter = $state('all');
	let modeFilter = $state('all');

	const tierOptions = ['all', 'large', 'medium', 'small'] as const;
	const modeOptions = ['all', 'gpu', 'sharded', 'hybrid', 'cpu', 'nvme'] as const;

	const uniqueNodes = $derived(Array.from(new Set(rows.map((r) => r.node_id))).sort());
	const showNodeFilter = $derived(uniqueNodes.length > 1);
	const uniqueModes = $derived(
		Array.from(new Set(rows.map((r) => normalizeExecutionTier(r.execution_mode))))
	);
	const showModeFilter = $derived(uniqueModes.length > 1 || modeFilter !== 'all');

	const filteredRows = $derived(filterScorecardRows(rows, nodeFilter, tierFilter, modeFilter));
	const enrichedRows = $derived(
		filteredRows.map((row) => ({
			row,
			band: posteriorCredibleBandPct(row.alpha, row.beta),
			src: scorecardSourceBadge(row)
		}))
	);

	const sourceToneClass: Record<'success' | 'info' | 'warning' | 'neutral', string> = {
		success: 'ready border-success/45 bg-success/15 text-success',
		info: 'sec border-info/40 bg-info/15 text-info',
		warning: 'warn border-warning/45 bg-warning/15 text-warning',
		neutral: 'empty border-base-300 bg-base-200 text-base-content/70'
	};
	const escalationToneClass: Record<'success' | 'warning' | 'error' | 'neutral', string> = {
		success: 'text-success',
		warning: 'text-warning',
		error: 'text-error',
		neutral: 'text-base-content/60'
	};
</script>

<CollapsibleCard
	id="scorecards"
	title="Empirical Bandit Scorecards & Posteriors"
	countBadge={rows.length > 0 ? `${rows.length} posteriors` : null}
>
	{#snippet headerActions()}
		<a
			href="{resolve('/control')}?tab=gateway#ctrl-gw-router"
			class="btn btn-ghost btn-xs text-xs text-info no-underline"
		>
			Router Settings
		</a>
		<button type="button" class="btn btn-ghost btn-xs" onclick={() => void gatewayStore.refreshCore()}>
			Refresh
		</button>
	{/snippet}

	{#if router}
		<div
			data-testid="scorecards-router-bar"
			class="mb-2.5 flex min-w-0 flex-wrap items-center gap-1.5 text-xs"
		>
			<span
				class="pill badge badge-sm font-mono text-[11px] whitespace-nowrap {router.enabled
					? 'ready border-success/45 bg-success/15 text-success'
					: 'warn border-warning/45 bg-warning/15 text-warning'}"
			>
				bandit: {router.enabled ? 'enabled' : 'fallback_disabled'}
			</span>
			<span
				class="pill empty badge badge-sm border-base-300 bg-base-200 font-mono text-[11px] text-base-content/75"
			>
				profile: {router.cost_profile}
			</span>
			{#if router.default_urgency}
				<ModeBadges urgency={router.default_urgency} showUrgencyPrefix={true} size="sm" />
			{/if}
			<span
				class="pill empty badge badge-sm border-base-300 bg-base-200 font-mono text-[11px] text-base-content/75"
			>
				bypass >= {router.min_bypass_samples} runs ({router.cloud_bypass_enabled
					? router.proxy_cloud_bypass_action
					: 'off'})
			</span>
			<span class="mx-0.5 h-3 w-px bg-base-300" aria-hidden="true"></span>
			{#each tierOptions as tier (tier)}
				<button
					type="button"
					class="btn btn-ghost btn-xs font-mono text-[11px] {tierFilter === tier ? 'btn-active' : ''}"
					aria-pressed={tierFilter === tier}
					onclick={() => (tierFilter = tier)}
				>
					{tier}
				</button>
			{/each}
			{#if showNodeFilter}
				<span class="mx-0.5 h-3 w-px bg-base-300" aria-hidden="true"></span>
				{#each ['all', ...uniqueNodes] as node (node)}
					<button
						type="button"
						class="btn btn-ghost btn-xs font-mono text-[11px] {nodeFilter === node ? 'btn-active' : ''}"
						aria-pressed={nodeFilter === node}
						onclick={() => (nodeFilter = node)}
					>
						{node}
					</button>
				{/each}
			{/if}
		</div>
	{/if}

	{#if showModeFilter}
		<div
			data-testid="scorecards-mode-filter"
			class="mb-2.5 flex min-w-0 flex-wrap items-center gap-1 text-xs"
		>
			<span class="font-mono text-[11px] text-base-content/60">mode:</span>
			{#each modeOptions as m (m)}
				<button
					type="button"
					class="btn btn-ghost btn-xs font-mono text-[11px] {modeFilter === m ? 'btn-active' : ''}"
					aria-pressed={modeFilter === m}
					onclick={() => (modeFilter = m)}
				>
					{m === 'all' ? 'all' : m.toUpperCase()}
				</button>
			{/each}
		</div>
	{/if}

	<div id="bandit-scorecards" class="max-h-[420px] overflow-x-auto overflow-y-auto">
		{#if !scorecards}
			<span class="text-xs text-base-content/55">loading</span>
		{:else if rows.length === 0}
			<span class="text-xs text-base-content/55">
				no empirical scorecards seeded yet (run locaility bench calibrate or llm-find challengers)
			</span>
		{:else if filteredRows.length === 0}
			<span class="text-xs text-base-content/55">no scorecards match active filter</span>
		{:else}
			<table class="table table-xs w-full">
				<thead>
					<tr>
						<th class="sticky top-0 z-10 bg-base-200 py-2">model</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">node</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">tier</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">mode</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">posterior</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">escalations</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">tok/s</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">latency</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">energy</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">runs</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">source</th>
					</tr>
				</thead>
				<tbody>
					{#each enrichedRows as item (`${item.row.node_id}-${item.row.model_id}-${item.row.task_tier}`)}
						<tr>
							<td class="py-2">
								<ModelCell
									alias={item.row.model_id}
									detail={shortFingerprint(item.row.hardware_fingerprint) || null}
								/>
							</td>
							<td class="py-2 font-mono text-xs">{item.row.node_id}</td>
							<td class="py-2 font-mono text-xs">{item.row.task_tier}</td>
							<td class="py-2">
								<ModeBadges
									mode={item.row.execution_mode || 'gpu'}
									runtime={item.row.runtime}
								/>
							</td>
							<td class="py-2">
								<div class="flex min-w-0 flex-wrap items-center gap-1.5">
									<span class="font-mono text-xs tabular-nums">{item.band.meanPct}%</span>
									<span
										class="h-1.5 w-16 rounded bg-base-300"
										title={`credible band ${item.band.lowPct}% - ${item.band.highPct}%`}
									>
										<span
											class="block h-1.5 rounded bg-primary"
											style="width: {item.band.meanPct}%"
										></span>
									</span>
									<span class="font-mono text-[11px] text-base-content/60">
										a={item.row.alpha.toFixed(1)} b={item.row.beta.toFixed(1)}
									</span>
								</div>
							</td>
							<td
								class="py-2 text-right font-mono text-xs tabular-nums {escalationToneClass[
									escalationTone(item.row.escalations, item.row.total_runs)
								]}"
							>
								{item.row.total_runs > 0 ? `${item.row.escalations}/${item.row.total_runs}` : '-'}
							</td>
							<td class="py-2 text-right font-mono text-xs tabular-nums">
								{item.row.ewma_tok_s > 0 ? fmtNum(item.row.ewma_tok_s) : '-'}
							</td>
							<td class="py-2 text-right font-mono text-xs tabular-nums">
								{item.row.ewma_latency_ms > 0 ? `${Math.round(item.row.ewma_latency_ms)}ms` : '-'}
							</td>
							<td class="py-2 text-right font-mono text-xs tabular-nums">
								{item.row.ewma_wh > 0 ? `${item.row.ewma_wh.toFixed(3)} Wh` : '-'}
							</td>
							<td class="py-2 text-right font-mono text-xs tabular-nums">{item.row.total_runs}</td>
							<td class="py-2">
								<span
									class="pill badge badge-sm font-mono text-[11px] whitespace-nowrap {sourceToneClass[item.src.tone]}"
								>
									{item.src.label}
								</span>
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		{/if}
	</div>
</CollapsibleCard>