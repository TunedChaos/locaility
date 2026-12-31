<!-- dashboard/src/lib/components/models/ModelDownloadPlanCard.svelte -->
<script lang="ts">
	export interface DownloadPlan {
		repo: string;
		capability: string;
		name?: string | null;
		quant?: string | null;
		node?: string;
		download_size_gib?: number;
		size_gib?: number;
		memory_estimate_gib?: number;
		slot_budget_gib?: number;
		disk_free_before_gib?: number;
		disk_free_after_gib?: number;
		fits?: boolean;
		blocked?: Array<{ code?: number | string; message?: string; reason?: string }>;
		files?: string[];
	}

	let {
		plan,
		targetNode = 'local',
		busy = false,
		onCancel,
		onConfirm
	}: {
		plan: DownloadPlan;
		targetNode?: string;
		busy?: boolean;
		onCancel: () => void;
		onConfirm: () => void;
	} = $props();
</script>

<div class="mt-2.5 min-w-0 rounded-lg border border-info/45 bg-info/10 p-3">
	<div class="mb-1.5 flex min-w-0 flex-wrap items-center justify-between gap-2">
		<span class="min-w-0 font-semibold text-info [overflow-wrap:anywhere]">Dry-Run Fit Check: {plan.repo}</span>
		<span
			class="badge badge-sm font-mono {plan.fits !== false
				? 'border-success/45 bg-success/15 text-success'
				: 'border-error/45 bg-error/15 text-error'}"
		>
			{plan.fits !== false ? 'Fits hardware budget' : 'Blocked'}
		</span>
	</div>

	<div class="grid grid-cols-2 gap-2 font-mono text-xs sm:grid-cols-4">
		<div class="min-w-0">
			<div class="text-[11px] text-base-content/60">target node</div>
			<div class="font-semibold [overflow-wrap:anywhere]">{plan.node || targetNode}</div>
		</div>
		<div class="min-w-0">
			<div class="text-[11px] text-base-content/60">download size</div>
			<div class="font-semibold tabular-nums">
				{(plan.download_size_gib ?? plan.size_gib ?? 0).toFixed(2)} GiB
			</div>
		</div>
		<div class="min-w-0">
			<div class="text-[11px] text-base-content/60">est. mem vs budget</div>
			<div class="font-semibold tabular-nums">
				{(plan.memory_estimate_gib ?? 0).toFixed(2)} / {(plan.slot_budget_gib ?? 0).toFixed(2)} GiB
			</div>
		</div>
		<div class="min-w-0">
			<div class="text-[11px] text-base-content/60">free disk space</div>
			<div class="font-semibold tabular-nums">
				{(plan.disk_free_before_gib ?? 0).toFixed(2)} GiB
			</div>
		</div>
	</div>

	{#if (plan.blocked ?? []).length > 0}
		<ul class="mt-2 list-disc pl-4 text-xs text-error [overflow-wrap:anywhere]">
			{#each plan.blocked ?? [] as b, idx (idx)}
				<li class="[overflow-wrap:anywhere]">{b.message || b.reason || b.code || 'blocked'}</li>
			{/each}
		</ul>
	{/if}

	<div class="mt-3 flex flex-wrap items-center justify-end gap-2">
		<button type="button" class="btn btn-ghost btn-xs" onclick={onCancel}>Cancel</button>
		<button
			type="button"
			disabled={busy || plan.fits === false}
			class="btn btn-primary btn-xs"
			onclick={onConfirm}
		>
			{busy ? 'Downloading...' : 'Confirm Download'}
		</button>
	</div>
</div>
