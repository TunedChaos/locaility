<!-- dashboard/src/lib/components/models/ModelPrunePanel.svelte -->
<script lang="ts">
	export interface PruneCandidate {
		name: string;
		size_gib: number;
		requests: number;
		last_used?: string | null;
		sole_provider: boolean;
		removable: boolean;
		reason: string;
	}

	export interface PruneReport {
		window_days: number;
		min_requests: number;
		candidates: PruneCandidate[];
		reclaimable_gib: number;
	}

	let {
		loading = false,
		busy = false,
		report = null,
		onApply
	}: {
		loading?: boolean;
		busy?: boolean;
		report?: PruneReport | null;
		onApply: (mode: 'immediate' | 'stage_when_idle') => void;
	} = $props();
</script>

<div class="mb-3 rounded-lg border border-warning/40 bg-warning/10 p-3 text-xs">
	<div class="mb-2 flex flex-wrap items-center justify-between gap-2">
		<span class="font-semibold text-warning">
			Unused Model Prune Preview ({report?.window_days ?? 30}d window, reclaimable {(
				report?.reclaimable_gib ?? 0
			).toFixed(1)} GiB)
		</span>
		{#if report && report.candidates.some((c) => c.removable)}
			<div class="flex items-center gap-1.5">
				<button
					type="button"
					disabled={busy}
					class="btn btn-warning btn-xs"
					onclick={() => onApply('immediate')}
				>
					Apply Prune
				</button>
				<button
					type="button"
					disabled={busy}
					class="btn btn-outline btn-xs"
					onclick={() => onApply('stage_when_idle')}
				>
					Stage Prune for Idle
				</button>
			</div>
		{/if}
	</div>

	{#if loading}
		<span class="text-base-content/60">Scanning model usage history...</span>
	{:else if !report || report.candidates.length === 0}
		<span class="text-base-content/70">
			No unused models eligible for pruning (active, default, and sole-capability models are
			preserved).
		</span>
	{:else}
		<div class="overflow-x-auto">
			<table class="table table-xs w-full">
				<thead>
					<tr>
						<th>model</th>
						<th class="text-right">size</th>
						<th class="text-right">requests</th>
						<th>status</th>
						<th>reason</th>
					</tr>
				</thead>
				<tbody>
					{#each report.candidates as c (c.name)}
						<tr>
							<td class="font-mono [overflow-wrap:anywhere]">{c.name}</td>
							<td class="text-right font-mono tabular-nums">{c.size_gib.toFixed(1)} GiB</td>
							<td class="text-right font-mono tabular-nums">{c.requests}</td>
							<td>
								<span
									class="badge badge-xs font-mono {c.removable
										? 'border-warning/45 bg-warning/15 text-warning'
										: 'border-base-300 bg-base-200 text-base-content/65'}"
								>
									{c.removable ? 'removable' : 'protected'}
								</span>
							</td>
							<td class="text-base-content/70 [overflow-wrap:anywhere]">{c.reason}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</div>
