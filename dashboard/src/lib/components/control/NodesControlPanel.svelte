<!-- dashboard/src/lib/components/control/NodesControlPanel.svelte -->
<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { apiPost } from '$lib/api/client';
	import NodesDiscoveryCard from '$lib/components/control/NodesDiscoveryCard.svelte';
	import NodeWizardModal from '$lib/components/nodes/NodeWizardModal.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { WorkerNodeEntry } from '$lib/types/gateway';
	import { isHostForbiddenError } from '$lib/utils/control_helpers';
	import { cleanVersion } from '$lib/utils/format';
	import { locksForNode } from '$lib/utils/view_helpers';

	let wizardOpen = $state(false);
	let editTarget = $state<WorkerNodeEntry | null>(null);
	let activeOp = $state<{
		action: 'rotate_token' | 'update' | 'remove' | 'update_all' | 'authorize_sharding';
		node: string;
	} | null>(null);
	let purgeRemote = $state(false);
	let fromSource = $state(false);
	let nodeBusy = $state(false);
	let hostForbidden = $state(false);
	let actionMsg = $state<{ text: string; isError: boolean } | null>(null);
	let dryRunOutput = $state<{ title: string; payload: unknown } | null>(null);

	const workerRows = $derived(
		gatewayStore.nodes.map((w) => ({
			w,
			locks: locksForNode(w.name, gatewayStore.control.locks)
		}))
	);
	const anyWorkerLocked = $derived(workerRows.some((r) => r.locks.length > 0));
	const activeOpLocks = $derived.by(() => {
		if (!activeOp) return [];
		if (activeOp.action === 'update_all') return workerRows.flatMap((r) => r.locks);
		return locksForNode(activeOp.node, gatewayStore.control.locks);
	});

	function buildOpPayload(
		op: NonNullable<typeof activeOp>,
		dryRun: boolean,
		mode: 'immediate' | 'stage_when_idle'
	): Record<string, unknown> {
		if (op.action === 'update_all') {
			return { action: 'update', from_source: fromSource, dry_run: dryRun, mode };
		}
		const base: Record<string, unknown> = {
			action: op.action,
			name: op.node,
			dry_run: dryRun,
			mode
		};
		if (op.action === 'remove') base.purge_remote = purgeRemote;
		if (op.action === 'update') base.from_source = fromSource;
		return base;
	}

	async function executeNodeRequest(
		title: string,
		body: Record<string, unknown>,
		dryRun: boolean
	): Promise<void> {
		nodeBusy = true;
		actionMsg = null;
		const res = await apiPost<Record<string, unknown>>('/admin/control/nodes', body);
		nodeBusy = false;
		if (res.ok) {
			hostForbidden = false;
			if (dryRun) {
				dryRunOutput = { title, payload: res.data };
			} else {
				activeOp = null;
				dryRunOutput = null;
				actionMsg = {
					text: res.data.staged ? `Staged ${title} for idle window.` : `Completed ${title}.`,
					isError: false
				};
				await Promise.all([gatewayStore.refreshCore(), controlStore.loadState()]);
			}
		} else {
			if (isHostForbiddenError(res)) hostForbidden = true;
			actionMsg = { text: res.message, isError: true };
		}
	}

	function toggleDrain(worker: WorkerNodeEntry, dryRun: boolean, stage: boolean): void {
		const nextEnabled = worker.enabled === false;
		void executeNodeRequest(
			`${nextEnabled ? 'enable' : 'drain'} ${worker.name}`,
			{
				action: 'edit',
				name: worker.name,
				enabled: nextEnabled,
				dry_run: dryRun,
				mode: stage ? 'stage_when_idle' : 'immediate'
			},
			dryRun
		);
	}
</script>

<div class="flex min-w-0 flex-col gap-4 text-xs">
	{#if hostForbidden}
		<div role="alert" class="rounded-lg border border-warning/50 bg-warning/15 px-3.5 py-2.5 text-warning">
			SSH provisioning and remote worker lifecycle mutations require loopback access or a valid admin bearer token.
		</div>
	{/if}

	{#if !controlStore.isRemoteTarget}
		<NodesDiscoveryCard />
	{:else}
		<CollapsibleCard
			id="ctrl-worker-connection"
			title="Worker Node Connection &amp; Transport ({controlStore.targetNode})"
			countBadge={controlStore.serverState?.node_meta?.enabled === false ? 'drained' : 'active'}
		>
			{#snippet headerActions()}
				<button
					type="button"
					class="btn btn-outline btn-xs"
					onclick={() => {
						void controlStore.selectTargetNode('local');
						void goto(`${resolve('/control')}?tab=nodes`, { replace: true, reset: false });
					}}
				>
					Manage Discovery on local
				</button>
			{/snippet}

			<div class="grid min-w-0 grid-cols-1 gap-2.5 sm:grid-cols-2 lg:grid-cols-4">
				<div class="min-w-0 rounded-lg border border-base-300 bg-base-100 p-2.5">
					<div class="text-[11px] text-base-content/60">Endpoint URL</div>
					<div class="font-mono font-medium [overflow-wrap:anywhere]">
						{controlStore.serverState?.node_meta?.url ?? '-'}
					</div>
				</div>
				<div class="min-w-0 rounded-lg border border-base-300 bg-base-100 p-2.5">
					<div class="text-[11px] text-base-content/60">BatchMode SSH Target</div>
					<div class="font-mono font-medium [overflow-wrap:anywhere]">
						{controlStore.serverState?.node_meta?.ssh_target || 'not configured'}
						{#if controlStore.serverState?.node_meta?.service_scope}
							<span class="text-base-content/60">
								({controlStore.serverState?.node_meta?.service_scope})
							</span>
						{/if}
					</div>
				</div>
				<div class="min-w-0 rounded-lg border border-base-300 bg-base-100 p-2.5">
					<div class="text-[11px] text-base-content/60">Dispatch Weight &amp; Priority</div>
					<div class="font-mono font-medium tabular-nums">
						weight {controlStore.serverState?.node_meta?.weight ?? 1} / priority {controlStore.serverState?.node_meta?.priority ?? 0}
					</div>
				</div>
				<div class="min-w-0 rounded-lg border border-base-300 bg-base-100 p-2.5">
					<div class="text-[11px] text-base-content/60">Worker Tags</div>
					<div class="font-mono font-medium [overflow-wrap:anywhere]">
						{(controlStore.serverState?.node_meta?.tags ?? []).join(', ') || 'none'}
					</div>
				</div>
			</div>
		</CollapsibleCard>
	{/if}

	<CollapsibleCard
		id="ctrl-nodes-fleet"
		title="Distributed Worker Nodes &amp; BatchMode SSH Lifecycle"
		countBadge={`${workerRows.length} workers`}
	>
		{#snippet headerActions()}
			{#if workerRows.length > 0}
				<button
					type="button"
					disabled={nodeBusy}
					class="btn btn-outline btn-xs"
					onclick={() => {
						fromSource = false;
						activeOp = { action: 'update_all', node: 'all' };
					}}
				>
					Update All Idle Nodes
				</button>
			{/if}
			<button
				type="button"
				class="btn btn-primary btn-xs"
				onclick={() => {
					editTarget = null;
					wizardOpen = true;
				}}
			>
				+ Add / Provision Node
			</button>
		{/snippet}

		{#if actionMsg}
			<div class="mb-3 rounded-md border px-3 py-2 {actionMsg.isError ? 'border-error/45 bg-error/15 text-error' : 'border-success/40 bg-success/10 text-success'}">
				{actionMsg.text}
			</div>
		{/if}

		{#if activeOp}
			<div class="mb-3 flex flex-wrap items-center gap-2 rounded-lg border border-warning/45 bg-warning/10 p-3">
				<span class="font-semibold text-base-content [overflow-wrap:anywhere]">
					{activeOp.action === 'update_all'
						? 'Update all configured worker nodes via BatchMode SSH'
						: activeOp.action === 'authorize_sharding'
							? `Authorize coordinator UUID for Mode B sharding on ${activeOp.node} via BatchMode SSH`
							: `${activeOp.action} on ${activeOp.node}`}
				</span>
				{#if activeOpLocks.length > 0}
					<LockBadge locks={activeOpLocks} compact={true} />
				{/if}
				{#if activeOp.action === 'remove'}
					<label class="inline-flex items-center gap-1.5">
						<input type="checkbox" bind:checked={purgeRemote} class="checkbox checkbox-xs" />
						<span>Purge remote worker service via SSH (purge_remote)</span>
					</label>
				{/if}
				{#if activeOp.action === 'update' || activeOp.action === 'update_all'}
					<label class="inline-flex items-center gap-1.5">
						<input type="checkbox" bind:checked={fromSource} class="checkbox checkbox-xs" />
						<span>Compile from source</span>
					</label>
				{/if}
				<div class="ml-auto flex flex-wrap items-center gap-1.5">
					<button
						type="button"
						disabled={nodeBusy}
						class="btn btn-outline btn-xs"
						onclick={() => void executeNodeRequest(`${activeOp!.action} (${activeOp!.node})`, buildOpPayload(activeOp!, true, 'immediate'), true)}
					>
						Dry-Run Preview
					</button>
					{#if activeOpLocks.length > 0 || (activeOp.action === 'update_all' && anyWorkerLocked)}
						<button
							type="button"
							disabled={nodeBusy}
							class="btn btn-warning btn-xs"
							onclick={() => void executeNodeRequest(`${activeOp!.action} (${activeOp!.node})`, buildOpPayload(activeOp!, false, 'stage_when_idle'), false)}
						>
							Stage for idle
						</button>
					{:else}
						<button
							type="button"
							disabled={nodeBusy}
							class="btn btn-xs {activeOp.action === 'remove' ? 'btn-error' : 'btn-primary'}"
							onclick={() => void executeNodeRequest(`${activeOp!.action} (${activeOp!.node})`, buildOpPayload(activeOp!, false, 'immediate'), false)}
						>
							Apply Now
						</button>
					{/if}
					<button type="button" class="btn btn-ghost btn-xs" onclick={() => { activeOp = null; dryRunOutput = null; }}>
						Cancel
					</button>
				</div>
			</div>
		{/if}

		{#if dryRunOutput}
			<div class="mb-3 rounded-lg border border-info/40 bg-base-100 p-3">
				<div class="mb-1 flex items-center justify-between">
					<span class="font-semibold text-info">Dry-Run Preview: {dryRunOutput.title}</span>
					<button type="button" class="btn btn-ghost btn-xs" onclick={() => (dryRunOutput = null)}>Hide</button>
				</div>
				<pre class="m-0 max-h-48 overflow-auto font-mono text-[11px] whitespace-pre-wrap">{JSON.stringify(dryRunOutput.payload, null, 2)}</pre>
			</div>
		{/if}

		{#if workerRows.length === 0}
			<p class="text-base-content/60">
				No remote worker nodes registered. Click + Add / Provision Node to pair an HTTPS worker URL or provision over BatchMode SSH.
			</p>
		{:else}
			<div class="overflow-x-auto rounded-lg border border-base-300 bg-base-100">
				<table class="table table-xs w-full">
					<thead>
						<tr>
							<th>node</th>
							<th>state</th>
							<th>url / transport</th>
							<th>routing</th>
							<th>locks</th>
							<th class="text-right">lifecycle actions</th>
						</tr>
					</thead>
					<tbody>
						{#each workerRows as row (row.w.name)}
							<tr>
								<td class="font-mono font-semibold">
									{row.w.name}
									{#if row.w.version}
										<span class="ml-1 font-normal text-base-content/60">v{cleanVersion(row.w.version)}</span>
									{/if}
								</td>
								<td>
									<span class="badge badge-xs border font-mono {row.w.state === 'down' ? 'border-error/45 bg-error/15 text-error' : row.w.enabled === false ? 'border-base-300 bg-base-200 text-base-content/60' : 'border-success/40 bg-success/15 text-success'}">
										{row.w.enabled === false ? 'drained' : row.w.state || 'ready'}
									</span>
								</td>
								<td class="font-mono text-[11px] text-base-content/75">{row.w.url || '-'} ({row.w.transport || 'https'})</td>
								<td class="font-mono text-[11px] tabular-nums">w{row.w.weight ?? 1} p{row.w.priority ?? 0}</td>
								<td>
									{#if row.locks.length > 0}<LockBadge locks={row.locks} compact={true} />{:else}<span class="text-base-content/50">idle</span>{/if}
								</td>
								<td class="text-right">
									<div class="inline-flex flex-wrap justify-end gap-1">
										<button
											type="button"
											data-testid="fleet-configure-node-{row.w.name}"
											class="btn btn-outline btn-primary btn-xs"
											onclick={() =>
												void goto(
													`${resolve('/control')}?node=${encodeURIComponent(row.w.name)}&tab=models`
												)}
										>
											Configure Node
										</button>
										<button type="button" disabled={nodeBusy} class="btn btn-ghost btn-xs" onclick={() => toggleDrain(row.w, true, false)}>
											Dry-Run {row.w.enabled === false ? 'Enable' : 'Drain'}
										</button>
										{#if row.w.enabled === false}
											<button type="button" disabled={nodeBusy} class="btn btn-outline btn-success btn-xs" onclick={() => toggleDrain(row.w, false, false)}>Enable</button>
										{:else if row.locks.length > 0}
											<button type="button" disabled={nodeBusy} class="btn btn-outline btn-warning btn-xs" onclick={() => toggleDrain(row.w, false, true)}>Stage for idle</button>
										{:else}
											<button type="button" disabled={nodeBusy} class="btn btn-outline btn-xs" onclick={() => toggleDrain(row.w, false, false)}>Drain</button>
										{/if}
										<button type="button" disabled={nodeBusy} class="btn btn-ghost btn-xs" onclick={() => { editTarget = row.w; wizardOpen = true; }}>Edit</button>
										<button
											type="button"
											data-testid="authorize-sharding-{row.w.name}"
											disabled={nodeBusy}
											class="btn btn-ghost btn-xs"
											onclick={() =>
												(activeOp = { action: 'authorize_sharding', node: row.w.name })}
										>
											Authorize Sharding
										</button>
										<button type="button" disabled={nodeBusy} class="btn btn-ghost btn-xs" onclick={() => (activeOp = { action: 'rotate_token', node: row.w.name })}>Rotate Token</button>
										<button type="button" disabled={nodeBusy} class="btn btn-ghost btn-xs" onclick={() => { fromSource = false; activeOp = { action: 'update', node: row.w.name }; }}>Update Node</button>
										<button type="button" disabled={nodeBusy} class="btn btn-ghost btn-xs text-error" onclick={() => { purgeRemote = false; activeOp = { action: 'remove', node: row.w.name }; }}>Remove</button>
									</div>
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	</CollapsibleCard>

	<NodeWizardModal
		open={wizardOpen}
		{editTarget}
		onClose={() => (wizardOpen = false)}
		onSaved={(text) => (actionMsg = { text, isError: false })}
	/>
</div>
