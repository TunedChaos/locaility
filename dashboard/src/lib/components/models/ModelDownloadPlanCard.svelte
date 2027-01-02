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
		fit_mode?: string | null;
		fit_slot?: string | null;
		blocked?: Array<{ code?: number | string; message?: string; reason?: string }>;
		files?: string[];
		licensing?: {
			license_id: string;
			display_name: string;
			official_url: string;
			commercial_use: string;
			redistribution: string;
			required_ui_badge?: string | null;
			requires_explicit_consent: boolean;
			summary: string;
		} | null;
		harness_hints?: {
			recommended_harnesses?: string[];
		} | null;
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
		onConfirm: (acceptLicense: boolean) => void;
	} = $props();

	let licenseAccepted = $state(false);
	const needsLicenseConsent = $derived(Boolean(plan.licensing?.requires_explicit_consent));
</script>

<div class="mt-2.5 min-w-0 rounded-lg border border-info/45 bg-info/10 p-3">
	<div class="mb-1.5 flex min-w-0 flex-wrap items-center justify-between gap-2">
		<span class="min-w-0 font-semibold text-info [overflow-wrap:anywhere]">Dry-Run Fit Check: {plan.repo}</span>
		<div class="flex flex-wrap items-center gap-1.5">
			{#if plan.licensing}
				<span class="badge badge-sm border border-base-300 font-mono [overflow-wrap:anywhere]">
					{plan.licensing.display_name}
				</span>
			{/if}
			{#if plan.fit_mode === 'sharded'}
				<span
					data-testid="download-plan-sharded-badge"
					class="badge badge-sm h-auto border border-primary/45 bg-primary/15 py-0.5 font-mono whitespace-normal text-primary [overflow-wrap:anywhere]"
				>
					Mode B Sharded ({plan.fit_slot || 'cluster-sharded'})
				</span>
			{/if}
			<span
				class="badge badge-sm font-mono {plan.fits !== false
					? 'border-success/45 bg-success/15 text-success'
					: 'border-error/45 bg-error/15 text-error'}"
			>
				{plan.fits !== false ? 'Fits hardware budget' : 'Blocked'}
			</span>
		</div>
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

	{#if plan.licensing}
		<div class="mt-2 rounded border border-base-300 bg-base-100/75 p-2 text-[11px] [overflow-wrap:anywhere]">
			<div>
				<strong>Upstream License:</strong> {plan.licensing.display_name} (<span class="font-mono">{plan.licensing.license_id}</span>, commercial: <span class="font-mono">{plan.licensing.commercial_use}</span>, redistribution: <span class="font-mono">{plan.licensing.redistribution}</span>)
			</div>
			<div class="mt-0.5 text-base-content/75">{plan.licensing.summary}</div>
			{#if (plan.harness_hints?.recommended_harnesses?.length ?? 0) > 0}
				<div class="mt-0.5 text-info">
					Recommended harnesses: <span class="font-mono">{plan.harness_hints?.recommended_harnesses?.join(', ')}</span>
				</div>
			{/if}
			{#if needsLicenseConsent}
				<label class="mt-1.5 flex min-w-0 items-start gap-2 font-medium text-warning">
					<input type="checkbox" bind:checked={licenseAccepted} class="checkbox checkbox-xs mt-0.5" />
					<span class="[overflow-wrap:anywhere]">
						I acknowledge the upstream {plan.licensing.display_name} terms ({plan.licensing.official_url}) and understand Tuned Chaos LLC does not distribute weights or grant third-party model licenses.
					</span>
				</label>
			{/if}
		</div>
	{/if}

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
			disabled={busy || plan.fits === false || (needsLicenseConsent && !licenseAccepted)}
			class="btn btn-primary btn-xs"
			onclick={() => onConfirm(licenseAccepted)}
		>
			{busy ? 'Downloading...' : 'Confirm Download'}
		</button>
	</div>
</div>
