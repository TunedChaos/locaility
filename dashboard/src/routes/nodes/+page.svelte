<!-- dashboard/src/routes/nodes/+page.svelte -->
<script lang="ts">
	import { resolve } from '$app/paths';
	import { apiPost } from '$lib/api/client';
	import CoordinatorSelectionCard from '$lib/components/nodes/CoordinatorSelectionCard.svelte';
	import NodeCard from '$lib/components/nodes/NodeCard.svelte';
	import NodeWizardModal from '$lib/components/nodes/NodeWizardModal.svelte';
	import PendingWorkerPairingCard from '$lib/components/nodes/PendingWorkerPairingCard.svelte';
	import ShardedModelsCard from '$lib/components/nodes/ShardedModelsCard.svelte';
	import SlotsTable from '$lib/components/nodes/SlotsTable.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import PageSectionsBar from '$lib/components/shell/PageSectionsBar.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { WorkerNodeEntry } from '$lib/types/gateway';
	import { PAGE_SECTIONS } from '$lib/utils/nav_catalog';
	import { extractShardedModels } from '$lib/utils/sharding_helpers';
	import { sortNodesPriority } from '$lib/utils/slot_order';

	interface DiscoverResponse {
		discovery?: {
			added?: string[];
			paired_added?: string[];
			overridden?: string[];
		};
		seeds?: Array<{ seed?: string; ok?: boolean; error?: string | null }>;
		pending_pairing_count?: number;
	}

	let discovering = $state(false);
	let discoverMsg = $state('');
	let discoverErr = $state(false);

	let wizardOpen = $state(false);
	let editTarget = $state<WorkerNodeEntry | null>(null);
	let bannerMsg = $state<{ text: string; isError: boolean } | null>(null);

	const host = $derived(gatewayStore.host);
	const workers = $derived(sortNodesPriority(gatewayStore.nodes));
	const hostVersion = $derived(host?.version ?? gatewayStore.health?.version ?? '');
	const hasShardedModels = $derived(
		extractShardedModels(gatewayStore.slots?.slots, gatewayStore.health, gatewayStore.nodes)
			.length > 0
	);
	const nodeSections = $derived(
		hasShardedModels
			? PAGE_SECTIONS.nodes
			: PAGE_SECTIONS.nodes.filter((s) => s.id !== 'sharded-models')
	);

	async function runDiscover(): Promise<void> {
		if (discovering) return;
		discovering = true;
		discoverErr = false;
		discoverMsg = 'discovering...';
		const res = await apiPost<DiscoverResponse>('/admin/nodes/discover', {});
		discovering = false;
		if (!res.ok) {
			discoverErr = true;
			discoverMsg = `discovery failed (${res.message})`;
		} else {
			const added = res.data.discovery?.added?.length ?? 0;
			const paired = res.data.discovery?.paired_added?.length ?? 0;
			const overridden = res.data.discovery?.overridden?.length ?? 0;
			const pendingCount = res.data.pending_pairing_count ?? 0;
			const failedSeeds = (res.data.seeds ?? []).filter((s) => s.ok === false).length;
			discoverMsg =
				`added ${added}, overridden ${overridden}` +
				(paired > 0 ? `, paired ${paired}` : '') +
				(pendingCount > 0 ? `, ${pendingCount} pending join(s)` : '') +
				(failedSeeds > 0 ? `, ${failedSeeds} probe(s) failed` : '');
		}
		await gatewayStore.refreshCore();
	}

	function openAddWizard(): void {
		editTarget = null;
		wizardOpen = true;
	}

	function openEditWizard(worker: WorkerNodeEntry): void {
		editTarget = worker;
		wizardOpen = true;
	}
</script>

<div class="flex min-w-0 flex-col gap-4">
	<PageSectionsBar sections={nodeSections} />

	<CollapsibleCard
		id="nodes"
		title="Fleet Topology & Worker Nodes"
		countBadge={`${gatewayStore.healthyNodesCount}/${gatewayStore.totalNodesCount} online`}
	>
		{#snippet headerActions()}
			<a
				href="{resolve('/control')}?tab=nodes#ctrl-nodes-discovery"
				class="btn btn-ghost btn-xs text-xs text-info no-underline"
			>
				Discovery &amp; SSH Settings
			</a>

			<span
				id="nodes-discover-msg"
				class="text-xs {discoverErr ? 'err text-error' : 'text-base-content/65'}"
			>
				{discoverMsg}
			</span>

			<button
				id="nodes-discover"
				type="button"
				disabled={discovering}
				class="head-action btn btn-outline btn-xs"
				onclick={runDiscover}
			>
				{discovering ? 'Discovering...' : 'Discover'}
			</button>

			<button
				type="button"
				class="btn btn-primary btn-xs"
				onclick={openAddWizard}
			>
				+ Add / Provision Node
			</button>
		{/snippet}

		{#if bannerMsg}
			<div
				class="mb-3 rounded-md border px-3 py-2 text-xs {bannerMsg.isError
					? 'border-error/45 bg-error/15 text-error'
					: 'border-success/40 bg-success/10 text-success'}"
			>
				{bannerMsg.text}
			</div>
		{/if}

		<div id="nodes" class="@container/nodes min-w-0">
			{#if !host && workers.length === 0 && gatewayStore.authRequired}
				<span class="text-xs text-warning">Admin token required to view nodes.</span>
			{:else if !host && workers.length === 0}
				<span class="text-xs text-base-content/55">unavailable</span>
			{:else}
				<div
					class="node-list grid min-w-0 grid-cols-[repeat(auto-fit,minmax(min(100%,540px),1fr))] items-start gap-3"
				>
					{#if host}
						<NodeCard kind="host" {host} {hostVersion} />
					{/if}

					{#each workers as worker (worker.uuid || worker.name)}
						<NodeCard
							kind="worker"
							{worker}
							{hostVersion}
							onEditWorker={openEditWizard}
							onStatusMessage={(text, isError = false) =>
								(bannerMsg = { text, isError })}
						/>
					{/each}
				</div>

				{#if workers.length === 0}
					<div class="mt-2.5 text-xs text-base-content/55">
						no remote nodes configured
					</div>
				{/if}
			{/if}
		</div>
	</CollapsibleCard>

	<PendingWorkerPairingCard />

	<ShardedModelsCard />

	<CoordinatorSelectionCard />

	<SlotsTable />

	<NodeWizardModal
		open={wizardOpen}
		{editTarget}
		onClose={() => (wizardOpen = false)}
		onSaved={(text) => (bannerMsg = { text, isError: false })}
	/>
</div>
