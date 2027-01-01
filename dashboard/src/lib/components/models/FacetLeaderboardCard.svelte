<!-- dashboard/src/lib/components/models/FacetLeaderboardCard.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import ModelCell from '$lib/components/shell/ModelCell.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { fmtNum } from '$lib/utils/format';
	import {
		escalationTone,
		facetLeaderSourceBadge,
		filterFacetLeaderRows,
		posteriorCredibleBandPct,
		type FacetDomainBucket
	} from '$lib/utils/scorecard_helpers';

	interface HarvestDiffRow {
		name: string;
		source?: string | null;
		gguf_inspected: boolean;
		has_mmproj_on_disk: boolean;
		sources_used: string[];
		facets: string[];
		added_facets: string[];
		modalities: string[];
		added_modalities: string[];
		base_model?: string | null;
		adapter_of?: string | null;
		quant_quality?: string | null;
		changed: boolean;
	}

	interface HarvestResponse {
		dry_run: boolean;
		remote_queried: boolean;
		total_models: number;
		changed_models: number;
		gguf_headers_scanned: number;
		models: HarvestDiffRow[];
	}

	const scorecards = $derived(gatewayStore.scorecards);
	const leaders = $derived(scorecards?.facet_leaders ?? []);

	let domainFilter = $state<FacetDomainBucket>('all');
	let sourceFilter = $state<'all' | 'empirical' | 'configured'>('all');
	let includeRemoteCards = $state(false);
	let harvestBusy = $state(false);
	let harvestReport = $state<HarvestResponse | null>(null);
	let harvestBanner = $state<{ text: string; isError: boolean } | null>(null);

	const domainOptions: readonly { id: FacetDomainBucket; label: string }[] = [
		{ id: 'all', label: 'all' },
		{ id: 'spatial-3d', label: '3d, dcc & shaders' },
		{ id: 'engineering', label: 'cad, bim & eda' },
		{ id: 'code', label: 'code & systems' },
		{ id: 'game', label: 'game engines' },
		{ id: 'security', label: 'security & re' },
		{ id: 'vision-2d', label: 'vision & 2d art' },
		{ id: 'media', label: 'audio, dsp & video' },
		{ id: 'control', label: 'gui, robotics & iot' },
		{ id: 'science-data', label: 'science, gis & data' },
		{ id: 'office', label: 'office & docs' },
		{ id: 'business', label: 'business & legal' },
		{ id: 'writing', label: 'writing & triage' }
	];

	const filteredLeaders = $derived(
		filterFacetLeaderRows(leaders, domainFilter, sourceFilter).map((row) => ({
			row,
			band: posteriorCredibleBandPct(row.alpha, row.beta),
			badge: facetLeaderSourceBadge(row.source)
		}))
	);

	const toneClass: Record<'success' | 'info' | 'warning' | 'neutral', string> = {
		success: 'ready border-success/45 bg-success/15 text-success',
		info: 'sec border-info/40 bg-info/15 text-info',
		warning: 'warn border-warning/45 bg-warning/15 text-warning',
		neutral: 'empty border-base-300 bg-base-200 text-base-content/70'
	};
	const escClass: Record<'success' | 'warning' | 'error' | 'neutral', string> = {
		success: 'text-success',
		warning: 'text-warning',
		error: 'text-error',
		neutral: 'text-base-content/60'
	};

	async function runHarvest(dryRun: boolean): Promise<void> {
		if (harvestBusy) return;
		harvestBusy = true;
		harvestBanner = null;
		const res = await apiPost<HarvestResponse>('/admin/control/models', {
			action: 'harvest',
			dry_run: dryRun,
			remote: includeRemoteCards
		});
		harvestBusy = false;
		if (!res.ok) {
			harvestBanner = { text: res.message, isError: true };
			return;
		}
		harvestReport = res.data;
		if (dryRun) {
			harvestBanner = {
				text: `Scanned ${res.data.total_models} model(s) (${res.data.gguf_headers_scanned} local GGUF header(s)): ${res.data.changed_models} model(s) have new facets or modalities ready to backfill.`,
				isError: false
			};
		} else {
			harvestBanner = {
				text: `Backfilled specialty facets and modalities for ${res.data.changed_models} model(s) into config.json.`,
				isError: false
			};
			await gatewayStore.refreshCore();
		}
	}
</script>

<CollapsibleCard
	id="facet-leaderboard"
	title="Specialty Facet Leaderboard & GGUF Harvester"
	countBadge={leaders.length > 0 ? `${leaders.length} specialties` : null}
>
	{#snippet headerActions()}
		<label class="flex cursor-pointer items-center gap-1.5 text-xs text-base-content/75">
			<input
				type="checkbox"
				class="checkbox checkbox-xs"
				bind:checked={includeRemoteCards}
				disabled={harvestBusy}
			/>
			<span class="font-mono text-[11px]">HF cards</span>
		</label>
		<button
			type="button"
			disabled={harvestBusy}
			class="btn btn-outline btn-xs"
			data-testid="facet-harvest-preview-btn"
			onclick={() => void runHarvest(true)}
		>
			Preview GGUF Harvest
		</button>
		<button
			type="button"
			disabled={harvestBusy}
			class="btn btn-primary btn-xs"
			data-testid="facet-harvest-apply-btn"
			onclick={() => void runHarvest(false)}
		>
			Apply Local Backfill
		</button>
	{/snippet}

	{#if harvestBanner}
		<div
			class="mb-2.5 min-w-0 rounded-md border px-3 py-2 text-xs [overflow-wrap:anywhere] {harvestBanner.isError
				? 'border-error/45 bg-error/15 text-error'
				: 'border-info/40 bg-info/10 text-info'}"
		>
			{harvestBanner.text}
		</div>
	{/if}

	{#if harvestReport && harvestReport.models.length > 0}
		<div
			data-testid="facet-harvest-preview"
			class="mb-3 min-w-0 rounded-lg border border-base-300 bg-base-200/45 p-2.5 text-xs"
		>
			<div class="mb-1.5 flex min-w-0 flex-wrap items-center justify-between gap-2">
				<span class="font-semibold">
					{harvestReport.dry_run ? 'Local GGUF & Spec Harvest Preview' : 'Applied Harvest Summary'}
				</span>
				<button
					type="button"
					class="btn btn-ghost btn-xs"
					onclick={() => {
						harvestReport = null;
						harvestBanner = null;
					}}
				>
					Dismiss
				</button>
			</div>
			<div class="flex min-w-0 flex-col gap-1.5">
				{#each harvestReport.models as m (m.name)}
					<div
						class="flex min-w-0 flex-wrap items-center gap-1.5 rounded border border-base-300/80 bg-base-100/70 px-2 py-1.5"
					>
						<span class="font-mono font-semibold [overflow-wrap:anywhere]">{m.name}</span>
						<span
							class="badge badge-xs font-mono {m.gguf_inspected
								? 'border-success/40 bg-success/15 text-success'
								: 'border-base-300 bg-base-200 text-base-content/65'}"
						>
							{m.gguf_inspected ? 'gguf header' : 'config spec'}
						</span>
						{#if m.quant_quality}
							<span class="badge badge-xs border-info/40 bg-info/15 font-mono text-info">
								{m.quant_quality}
							</span>
						{/if}
						{#each m.modalities.filter((x) => x !== 'text') as mod (mod)}
							<span
								class="badge badge-outline badge-xs whitespace-normal font-mono [overflow-wrap:anywhere]"
							>
								{mod}
							</span>
						{/each}
						{#each m.facets as facet (facet)}
							<span
								class="badge badge-xs whitespace-normal font-mono [overflow-wrap:anywhere] {m.added_facets.includes(
									facet
								)
									? 'border-primary/45 bg-primary/15 text-primary'
									: 'badge-ghost'}"
							>
								{m.added_facets.includes(facet) ? `+${facet}` : facet}
							</span>
						{/each}
					</div>
				{/each}
			</div>
		</div>
	{/if}

	<div class="mb-2.5 flex min-w-0 flex-wrap items-center gap-1 text-xs">
		{#each domainOptions as opt (opt.id)}
			<button
				type="button"
				class="btn btn-ghost btn-xs font-mono text-[11px] {domainFilter === opt.id ? 'btn-active' : ''}"
				aria-pressed={domainFilter === opt.id}
				onclick={() => (domainFilter = opt.id)}
			>
				{opt.label}
			</button>
		{/each}
		<span class="mx-0.5 h-3 w-px bg-base-300" aria-hidden="true"></span>
		{#each ['all', 'empirical', 'configured'] as const as sf (sf)}
			<button
				type="button"
				class="btn btn-ghost btn-xs font-mono text-[11px] {sourceFilter === sf ? 'btn-active' : ''}"
				aria-pressed={sourceFilter === sf}
				onclick={() => (sourceFilter = sf)}
			>
				{sf}
			</button>
		{/each}
	</div>

	<div class="max-h-[400px] min-w-0 overflow-x-auto overflow-y-auto">
		{#if !scorecards}
			<span class="text-xs text-base-content/55">loading specialty facets...</span>
		{:else if leaders.length === 0}
			<span class="text-xs text-base-content/55">
				no specialty facets detected yet (click Preview GGUF Harvest to inspect installed models)
			</span>
		{:else if filteredLeaders.length === 0}
			<span class="text-xs text-base-content/55">no specialty facets match active filter</span>
		{:else}
			<table class="table table-xs w-full">
				<thead>
					<tr>
						<th class="sticky top-0 z-10 bg-base-200 py-2">specialty facet</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">leader model</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">modalities</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">posterior</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">escalations</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">tok/s</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2 text-right">runs</th>
						<th class="sticky top-0 z-10 bg-base-200 py-2">coverage & source</th>
					</tr>
				</thead>
				<tbody>
					{#each filteredLeaders as { row, band, badge } (row.facet)}
						<tr>
							<td class="min-w-0 py-2">
								<div class="flex min-w-0 flex-wrap items-center gap-1.5">
									<span class="font-mono text-xs font-medium [overflow-wrap:anywhere]">
										{row.facet}
									</span>
									{#if row.high_escalation}
										<span
											class="badge badge-xs border-error/45 bg-error/15 font-mono text-error"
											title="High cloud escalation rate on this specialty; consider a domain challenger"
										>
											needs challenger
										</span>
									{/if}
								</div>
							</td>
							<td class="min-w-0 py-2">
								<ModelCell alias={row.leader_model} detail={`${row.node_id} / ${row.task_tier}`} />
							</td>
							<td class="min-w-0 py-2">
								<div class="flex min-w-0 flex-wrap gap-1">
									{#each row.leader_modalities ?? ['text'] as mod (mod)}
										<span
											class="badge badge-ghost badge-xs whitespace-normal font-mono text-[10px] [overflow-wrap:anywhere]"
										>
											{mod}
										</span>
									{/each}
								</div>
							</td>
							<td class="py-2">
								<div class="flex min-w-0 flex-wrap items-center gap-1.5">
									<span class="font-mono text-xs tabular-nums">{band.meanPct}%</span>
									<span
										class="h-1.5 w-14 rounded bg-base-300"
										title={`credible band ${band.lowPct}% - ${band.highPct}%`}
									>
										<span
											class="block h-1.5 rounded bg-primary"
											style="width: {band.meanPct}%"
										></span>
									</span>
								</div>
							</td>
							<td
								class="py-2 text-right font-mono text-xs tabular-nums {escClass[
									escalationTone(row.escalations, row.total_runs)
								]}"
							>
								{row.total_runs > 0 ? `${row.escalations}/${row.total_runs}` : '-'}
							</td>
							<td class="py-2 text-right font-mono text-xs tabular-nums">
								{row.ewma_tok_s > 0 ? fmtNum(row.ewma_tok_s) : '-'}
							</td>
							<td class="py-2 text-right font-mono text-xs tabular-nums">{row.total_runs}</td>
							<td class="min-w-0 py-2">
								<div class="flex min-w-0 flex-wrap items-center gap-1">
									<span
										class="pill badge badge-sm whitespace-normal font-mono text-[11px] [overflow-wrap:anywhere] {toneClass[
											badge.tone
										]}"
									>
										{badge.label}
									</span>
									{#if row.covered_models.length > 1}
										<span
											class="font-mono text-[11px] text-base-content/60"
											title={row.covered_models.join(', ')}
										>
											+{row.covered_models.length - 1} alt
										</span>
									{/if}
								</div>
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		{/if}
	</div>
</CollapsibleCard>
