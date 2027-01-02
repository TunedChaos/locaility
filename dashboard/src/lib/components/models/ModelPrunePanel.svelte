<!-- dashboard/src/lib/components/models/ModelPrunePanel.svelte -->
<script lang="ts">
	import { fmtShardBytes } from '$lib/utils/sharding_helpers';

	export interface PruneCandidate {
		name: string;
		size_gib: number;
		requests: number;
		last_used?: string | null;
		sole_provider: boolean;
		removable: boolean;
		reason: string;
		empirical_pass_rate?: number | null;
		escalation_rate?: number | null;
		avg_wh?: number | null;
		dominated?: boolean;
	}

	export interface PruneReport {
		window_days: number;
		min_requests: number;
		kept?: PruneCandidate[];
		candidates: PruneCandidate[];
		reclaimable_gib: number;
		rpc_cache_reclaimable_bytes?: number;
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

<div class="mb-3 min-w-0 rounded-lg border border-warning/40 bg-warning/10 p-3 text-xs">
	<div class="mb-2 flex min-w-0 flex-wrap items-center justify-between gap-2">
		<span class="font-semibold text-warning [overflow-wrap:anywhere]">
			Unused Model Prune Preview ({report?.window_days ?? 30}d window, reclaimable {(
				report?.reclaimable_gib ?? 0
			).toFixed(1)} GiB{(report?.rpc_cache_reclaimable_bytes ?? 0) > 0
				? `, +${fmtShardBytes(report?.rpc_cache_reclaimable_bytes)} RPC shard cache`
				: ''})
		</span>
		{#if report && report.candidates.some((c) => c.removable)}
			<div class="flex flex-wrap items-center gap-1.5">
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
		<span class="text-base-content/60">Scanning model usage and empirical scorecards...</span>
	{:else if !report || report.candidates.length === 0}
		<span class="text-base-content/70 [overflow-wrap:anywhere]">
			No unused or dominated models eligible for pruning (active, default, tier/specialty leaders,
			and sole-capability models are preserved).
		</span>
	{:else}
		<div class="min-w-0 overflow-x-auto">
			<table class="table table-xs w-full">
				<thead>
					<tr>
						<th>model</th>
						<th class="text-right">size</th>
						<th class="text-right">requests</th>
						<th>status</th>
						<th>empirical</th>
						<th>reason</th>
					</tr>
				</thead>
				<tbody>
					{#each report.candidates as c (c.name)}
						<tr>
							<td class="min-w-0 font-mono [overflow-wrap:anywhere]">{c.name}</td>
							<td class="text-right font-mono tabular-nums">{c.size_gib.toFixed(1)} GiB</td>
							<td class="text-right font-mono tabular-nums">{c.requests}</td>
							<td class="min-w-0">
								<div class="flex min-w-0 flex-wrap items-center gap-1">
									<span
										class="badge badge-xs whitespace-normal font-mono [overflow-wrap:anywhere] {c.removable
											? 'border-warning/45 bg-warning/15 text-warning'
											: 'border-base-300 bg-base-200 text-base-content/65'}"
									>
										{c.removable ? 'removable' : 'protected'}
									</span>
									{#if c.dominated}
										<span
											class="badge badge-xs border-error/45 bg-error/15 whitespace-normal font-mono text-error [overflow-wrap:anywhere]"
										>
											dominated
										</span>
									{/if}
								</div>
							</td>
							<td class="min-w-0 font-mono text-[11px] tabular-nums [overflow-wrap:anywhere]">
								{#if c.empirical_pass_rate != null}
									pass {Math.round(c.empirical_pass_rate * 100)}%, esc {Math.round(
										(c.escalation_rate ?? 0) * 100
									)}%{c.avg_wh != null && c.avg_wh > 0 ? `, ${c.avg_wh.toFixed(3)} Wh` : ''}
								{:else}
									-
								{/if}
							</td>
							<td class="min-w-0 text-base-content/70 [overflow-wrap:anywhere]">{c.reason}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</div>
