<!-- dashboard/src/lib/components/models/ModelsInventory.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { apiGet, apiPost } from '$lib/api/client';
	import ModelFinderPanel from '$lib/components/models/ModelFinderPanel.svelte';
	import ModelPrunePanel, {
		type PruneReport
	} from '$lib/components/models/ModelPrunePanel.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import ModeBadges from '$lib/components/shell/ModeBadges.svelte';
	import ModelCell from '$lib/components/shell/ModelCell.svelte';
	import NodeBadge from '$lib/components/shell/NodeBadge.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { resolveQueueModelModes } from '$lib/utils/mode_helpers';
	import { locksForModel } from '$lib/utils/view_helpers';

	interface InventoryModelRow {
		name: string;
		model_detail?: string | null;
		source?: string | null;
		memory_gib?: number | null;
		size_gib?: number | null;
		downloaded?: boolean;
		installed?: boolean;
		capabilities?: string[];
		facets?: string[];
		modalities?: string[];
		quant_quality?: string | null;
		loaded?: boolean;
		slot?: string | null;
		execution_mode?: string | null;
		runtime?: string | null;
		sidecar_present?: boolean;
		licensing?: {
			license_id: string;
			display_name: string;
			commercial_use: string;
			required_ui_badge?: string | null;
		} | null;
	}

	interface RemoteModelsResponse {
		node?: string;
		allow_downloads?: boolean;
		memory_budget_gib?: number;
		disk_free_gib?: number;
		models: InventoryModelRow[];
	}

	let inspectNode = $state('local');
	let loadingInventory = $state(false);
	let inventoryError = $state<string | null>(null);
	let localModels = $state<InventoryModelRow[]>([]);
	let remoteInfo = $state<RemoteModelsResponse | null>(null);

	let confirmRemoveName = $state<string | null>(null);
	let busyRemove = $state(false);
	let statusBanner = $state<{ text: string; isError: boolean } | null>(null);

	let pruneOpen = $state(false);
	let pruneLoading = $state(false);
	let pruneReport = $state<PruneReport | null>(null);
	let pruneBusy = $state(false);

	const selectableNodes = $derived(['local', ...gatewayStore.nodes.map((n) => n.name)]);
	const displayedModels = $derived(
		inspectNode === 'local' ? localModels : (remoteInfo?.models ?? [])
	);
	const modelRows = $derived(
		displayedModels.map((m) => {
			const qModes = resolveQueueModelModes(gatewayStore.queue?.models?.[m.name]);
			return {
				m,
				placement: gatewayStore.modelPlacement(m.name),
				qModes,
				downloaded: Boolean(m.downloaded ?? m.installed),
				modelLocks: locksForModel(m.name, gatewayStore.control.locks)
			};
		})
	);

	async function loadInventory(): Promise<void> {
		loadingInventory = true;
		inventoryError = null;
		if (inspectNode === 'local') {
			const res = await apiGet<{ models: InventoryModelRow[] }>('/admin/control/models');
			loadingInventory = false;
			if (res.ok) localModels = res.data.models ?? [];
			else inventoryError = res.message;
		} else {
			const res = await apiGet<RemoteModelsResponse>(
				`/admin/nodes/${encodeURIComponent(inspectNode)}/models`
			);
			loadingInventory = false;
			if (res.ok) remoteInfo = res.data;
			else inventoryError = res.message;
		}
	}

	async function loadPrunePreview(): Promise<void> {
		pruneOpen = true;
		pruneLoading = true;
		const res = await apiGet<{ report: PruneReport }>('/admin/control/models?view=prune');
		pruneLoading = false;
		if (res.ok) pruneReport = res.data.report;
		else statusBanner = { text: res.message, isError: true };
	}

	async function applyPrune(mode: 'immediate' | 'stage_when_idle'): Promise<void> {
		if (pruneBusy) return;
		pruneBusy = true;
		const res = await apiPost<{ removed?: string[]; staged?: { id: string } }>(
			'/admin/control/models',
			{ action: 'prune', dry_run: false, mode }
		);
		pruneBusy = false;
		if (res.ok) {
			const removed = res.data.removed ?? [];
			statusBanner = {
				text: res.data.staged
					? 'Staged unused model prune for idle window.'
					: removed.length > 0
						? `Pruned unused model(s): ${removed.join(', ')}.`
						: 'No removable unused models found.',
				isError: false
			};
			pruneOpen = false;
			await Promise.all([
				loadInventory(),
				gatewayStore.refreshCore(),
				gatewayStore.fetchProfiles(true),
				controlStore.loadState()
			]);
		} else {
			statusBanner = { text: res.message, isError: true };
		}
	}

	async function removeModel(
		modelName: string,
		mode: 'immediate' | 'stage_when_idle'
	): Promise<void> {
		if (busyRemove) return;
		busyRemove = true;
		const res = await apiPost<{ staged?: { id: string } }>('/admin/control/models', {
			action: 'remove',
			name: modelName,
			dry_run: false,
			mode
		});
		busyRemove = false;
		confirmRemoveName = null;
		if (res.ok) {
			statusBanner = {
				text: res.data.staged
					? `Staged removal of ${modelName} for idle window.`
					: `Removed model ${modelName} from configuration.`,
				isError: false
			};
			await Promise.all([
				loadInventory(),
				gatewayStore.refreshCore(),
				gatewayStore.fetchProfiles(true),
				controlStore.loadState()
			]);
		} else {
			statusBanner = { text: res.message, isError: true };
		}
	}

	onMount(() => {
		void loadInventory();
	});
</script>

<CollapsibleCard
	id="models-inventory"
	title="Configured Models, Prune & Finder"
	countBadge={displayedModels.length > 0 ? `${displayedModels.length} models` : null}
>
	{#snippet headerActions()}
		<a
			href="{resolve('/control')}?tab=models#ctrl-models-cleanup"
			class="btn btn-ghost btn-xs text-xs text-info no-underline"
		>
			Cleanup Policy
		</a>
		{#if selectableNodes.length > 1}
			<select
				aria-label="Inspect node models"
				bind:value={inspectNode}
				onchange={() => void loadInventory()}
				class="select select-bordered select-xs font-mono text-xs"
			>
				{#each selectableNodes as n (n)}
					<option value={n}>node: {n}</option>
				{/each}
			</select>
		{/if}
		{#if inspectNode === 'local'}
			<button
				type="button"
				disabled={pruneLoading}
				class="btn btn-outline btn-xs"
				onclick={() => (pruneOpen ? (pruneOpen = false) : void loadPrunePreview())}
			>
				{pruneOpen ? 'Hide Prune' : 'Preview Unused Prune'}
			</button>
		{/if}
		<button type="button" disabled={loadingInventory} class="btn btn-ghost btn-xs" onclick={() => void loadInventory()}>
			Refresh
		</button>
	{/snippet}

	{#if statusBanner}
		<div class="mb-3 rounded-md border px-3 py-2 text-xs {statusBanner.isError ? 'border-error/45 bg-error/15 text-error' : 'border-success/40 bg-success/10 text-success'}">
			{statusBanner.text}
		</div>
	{/if}

	{#if inspectNode !== 'local' && remoteInfo}
		<div class="mb-2.5 flex flex-wrap items-center gap-2 text-xs text-base-content/70">
			<NodeBadge node={inspectNode} />
			<span class="font-mono">
				budget {(remoteInfo.memory_budget_gib ?? 0).toFixed(1)} GiB | free disk {(remoteInfo.disk_free_gib ?? 0).toFixed(1)} GiB
			</span>
			<span class="badge badge-xs font-mono {remoteInfo.allow_downloads ? 'border-success/40 bg-success/15 text-success' : 'border-base-300 bg-base-200 text-base-content/60'}">
				{remoteInfo.allow_downloads ? 'downloads enabled' : 'downloads disabled'}
			</span>
		</div>
	{/if}

	{#if pruneOpen && inspectNode === 'local'}
		<ModelPrunePanel loading={pruneLoading} busy={pruneBusy} report={pruneReport} onApply={applyPrune} />
	{/if}

	{#if inventoryError}
		<div class="text-xs text-error">{inventoryError}</div>
	{:else if loadingInventory && modelRows.length === 0}
		<div class="text-xs text-base-content/55">Loading model inventory...</div>
	{:else if modelRows.length === 0}
		<div class="text-xs text-base-content/55">No models configured on {inspectNode}.</div>
	{:else}
		<div class="overflow-x-auto">
			<table class="table table-xs w-full">
				<thead>
					<tr>
						<th>model</th>
						<th>mode</th>
						<th>license</th>
						<th>capabilities</th>
						<th class="text-right">memory</th>
						<th>downloaded</th>
						<th>placement</th>
						{#if inspectNode === 'local'}
							<th class="text-right">actions</th>
						{/if}
					</tr>
				</thead>
				<tbody>
					{#each modelRows as { m, placement, qModes, downloaded, modelLocks } (m.name)}
						<tr>
							<td><ModelCell alias={m.name} detail={m.model_detail} /></td>
							<td>
								{#if m.execution_mode}
									<ModeBadges mode={m.execution_mode} runtime={m.runtime || qModes.runtime} />
								{:else if qModes.modes.length > 0 || qModes.runtime}
									<ModeBadges
										modes={qModes.modes}
										muted={qModes.muted}
										runtime={qModes.runtime}
									/>
								{:else}
									<span class="text-xs text-base-content/45">-</span>
								{/if}
							</td>
							<td>
								{#if m.licensing}
									<div class="flex min-w-0 flex-wrap items-center gap-1">
										<span
											class="badge badge-xs border font-mono [overflow-wrap:anywhere] {m.licensing.commercial_use === 'non_commercial'
												? 'border-error/45 bg-error/15 text-error'
												: m.licensing.commercial_use === 'allowed'
													? 'border-success/40 bg-success/10 text-success'
													: 'border-warning/45 bg-warning/15 text-warning'}"
											title={m.licensing.display_name}
										>
											{m.licensing.license_id}
										</span>
										{#if m.licensing.required_ui_badge && m.licensing.license_id !== 'unlisted'}
											<span class="badge badge-xs border border-info/40 bg-info/15 font-mono text-[10px] text-info [overflow-wrap:anywhere]">
												{m.licensing.required_ui_badge}
											</span>
										{/if}
									</div>
								{:else}
									<span class="text-xs text-base-content/45">-</span>
								{/if}
							</td>
							<td>
								<div class="flex min-w-0 flex-wrap gap-1">
									{#each m.capabilities ?? [] as cap (cap)}
										<span class="badge badge-ghost badge-xs whitespace-normal font-mono text-[10px] [overflow-wrap:anywhere]">{cap}</span>
									{/each}
									{#each (m.modalities ?? []).filter((x) => x !== 'text') as mod (mod)}
										<span class="badge badge-outline badge-xs whitespace-normal font-mono text-[10px] [overflow-wrap:anywhere]">{mod}</span>
									{/each}
									{#each (m.facets ?? []).slice(0, 4) as facet (facet)}
										<span class="badge badge-xs border-primary/35 bg-primary/10 whitespace-normal font-mono text-[10px] text-primary [overflow-wrap:anywhere]">{facet}</span>
									{/each}
									{#if m.quant_quality}
										<span class="badge badge-xs border-info/35 bg-info/10 whitespace-normal font-mono text-[10px] text-info [overflow-wrap:anywhere]">{m.quant_quality}</span>
									{/if}
									{#if (m.capabilities ?? []).length === 0 && (m.facets ?? []).length === 0}
										<span class="text-xs text-base-content/45">-</span>
									{/if}
								</div>
							</td>
							<td class="text-right font-mono text-xs tabular-nums">
								{m.memory_gib != null
									? `${Number(m.memory_gib).toFixed(1)} GiB`
									: m.size_gib != null
										? `${Number(m.size_gib).toFixed(1)} GiB`
										: '-'}
							</td>
							<td>
								<span class="badge badge-xs font-mono {downloaded ? 'border-success/40 bg-success/15 text-success' : 'border-warning/40 bg-warning/15 text-warning'}">
									{downloaded ? 'downloaded' : 'missing'}
								</span>
							</td>
							<td>
								{#if placement.nodes.length > 0}
									<div class="cell-nodes flex flex-wrap items-center gap-1">
										{#each placement.nodes as n (n)}
											<NodeBadge node={n} muted={placement.muted} />
										{/each}
									</div>
								{:else if inspectNode !== 'local'}
									<NodeBadge node={inspectNode} muted={true} />
								{:else}
									<span class="text-xs text-base-content/45">-</span>
								{/if}
							</td>
							{#if inspectNode === 'local'}
								<td class="text-right">
									<div class="inline-flex flex-wrap items-center justify-end gap-1.5">
										{#if modelLocks.length > 0}
											<LockBadge locks={modelLocks} compact={true} />
										{/if}
										{#if confirmRemoveName === m.name}
											{#if modelLocks.length > 0}
												<button type="button" disabled={busyRemove} class="btn btn-warning btn-xs" onclick={() => removeModel(m.name, 'stage_when_idle')}>
													Stage for idle
												</button>
											{:else}
												<button type="button" disabled={busyRemove} class="btn btn-error btn-xs" onclick={() => removeModel(m.name, 'immediate')}>
													Confirm Remove
												</button>
											{/if}
											<button type="button" disabled={busyRemove} class="btn btn-ghost btn-xs" onclick={() => (confirmRemoveName = null)}>
												Keep
											</button>
										{:else}
											<button type="button" class="btn btn-ghost btn-xs text-error" onclick={() => (confirmRemoveName = m.name)}>
												Remove
											</button>
										{/if}
									</div>
								</td>
							{/if}
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}

	<ModelFinderPanel onDownloaded={() => void loadInventory()} />
</CollapsibleCard>
