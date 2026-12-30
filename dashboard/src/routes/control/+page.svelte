<!-- dashboard/src/routes/control/+page.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import EnergyUpsControlPanel from '$lib/components/control/EnergyUpsControlPanel.svelte';
	import GatewaySecurityPanel from '$lib/components/control/GatewaySecurityPanel.svelte';
	import ModelsCleanupPanel from '$lib/components/control/ModelsCleanupPanel.svelte';
	import NodesControlPanel from '$lib/components/control/NodesControlPanel.svelte';
	import PreferencesPanel from '$lib/components/control/PreferencesPanel.svelte';
	import SystemRulesServicesPanel from '$lib/components/control/SystemRulesServicesPanel.svelte';
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';

	type ControlTabId = 'preferences' | 'gateway' | 'nodes' | 'models' | 'energy' | 'system';

	const TABS: ReadonlyArray<{ id: ControlTabId; label: string }> = [
		{ id: 'preferences', label: 'Preferences & Setup' },
		{ id: 'gateway', label: 'Gateway, Routing & Reserves' },
		{ id: 'nodes', label: 'Nodes, Discovery & SSH' },
		{ id: 'models', label: 'Models, Runtime & Cleanup' },
		{ id: 'energy', label: 'Energy & UPS Protection' },
		{ id: 'system', label: 'Rules, Webhooks, Services & Doctor' }
	];

	let activeTab = $state<ControlTabId>('preferences');

	const unseenOptionsCount = $derived(
		(controlStore.serverState?.setup_options ?? []).filter((o) => !o.seen).length +
			(controlStore.serverState?.preferences ?? []).filter((p) => p.status !== 'answered').length
	);
	const stagedCount = $derived(gatewayStore.control.staged.length);
	const backupsCount = $derived(controlStore.serverState?.backups?.length ?? 0);

	onMount(() => {
		void controlStore.loadState();
	});

	function openBackupsAndStaged(): void {
		controlStore.openDrawer(stagedCount > 0 ? 'staged' : 'backups');
	}

	function msgClasses(kind: 'info' | 'success' | 'warning' | 'error'): string {
		switch (kind) {
			case 'success':
				return 'border-success/45 bg-success/15 text-success';
			case 'warning':
				return 'border-warning/50 bg-warning/15 text-warning';
			case 'error':
				return 'border-error/45 bg-error/15 text-error';
			default:
				return 'border-info/45 bg-info/15 text-info';
		}
	}
</script>

<div class="flex min-w-0 flex-col gap-4">
	<section class="card border border-base-300 bg-base-200/90 shadow-xs">
		<div class="flex flex-wrap items-center justify-between gap-2.5 border-b border-base-300/80 px-4 py-3">
			<div class="flex min-w-0 flex-wrap items-center gap-2">
				<h2 class="text-xs font-semibold tracking-wider text-base-content/85 uppercase">
					Control Panel
				</h2>
				{#if gatewayStore.control.locks.length > 0}
					<LockBadge locks={gatewayStore.control.locks} compact={true} />
				{:else}
					<span class="badge badge-sm border-success/35 bg-success/10 font-mono text-[11px] text-success">
						all scopes idle
					</span>
				{/if}
				{#if gatewayStore.control.restart_required}
					<span class="badge badge-sm border-error/45 bg-error/15 font-mono text-[11px] font-semibold text-error">
						restart required
					</span>
				{/if}
			</div>

			<div class="flex flex-wrap items-center gap-1.5">
				<button
					type="button"
					disabled={controlStore.loading}
					class="btn btn-outline btn-xs"
					onclick={() => void controlStore.loadState()}
				>
					{controlStore.loading ? 'Refreshing...' : 'Refresh State'}
				</button>
				<button
					type="button"
					class="btn btn-outline btn-xs"
					onclick={openBackupsAndStaged}
				>
					Backups &amp; Staged Queue
					{#if stagedCount > 0}
						<span class="badge badge-warning badge-xs font-mono">{stagedCount} staged</span>
					{:else if backupsCount > 0}
						<span class="badge badge-ghost badge-xs font-mono">{backupsCount}</span>
					{/if}
				</button>
			</div>
		</div>

		<div
			role="tablist"
			aria-label="Control Panel domains"
			class="tabs tabs-border flex-wrap gap-1 px-3 pt-2"
		>
			{#each TABS as tab (tab.id)}
				<button
					type="button"
					role="tab"
					data-control-tab={tab.id}
					aria-selected={activeTab === tab.id}
					class="tab text-xs font-medium {activeTab === tab.id
						? 'tab-active font-semibold text-primary'
						: 'text-base-content/70 hover:text-base-content'}"
					onclick={() => (activeTab = tab.id)}
				>
					<span>{tab.label}</span>
					{#if tab.id === 'preferences' && unseenOptionsCount > 0}
						<span class="badge badge-accent badge-xs ml-1.5 font-mono">{unseenOptionsCount}</span>
					{/if}
				</button>
			{/each}
		</div>
	</section>

	{#if controlStore.lastMessage}
		<div
			role="status"
			class="flex items-center justify-between gap-2 rounded-lg border px-3.5 py-2 text-xs {msgClasses(
				controlStore.lastMessage.kind
			)}"
		>
			<span>{controlStore.lastMessage.text}</span>
			<button
				type="button"
				class="btn btn-ghost btn-xs"
				onclick={() => (controlStore.lastMessage = null)}
			>
				Dismiss
			</button>
		</div>
	{/if}

	{#if gatewayStore.authRequired}
		<div class="rounded-lg border border-warning/45 bg-warning/15 p-3.5 text-xs text-warning">
			Enter your admin bearer token in the top navigation bar to load and modify gateway configuration.
		</div>
	{/if}

	{#if activeTab === 'preferences'}
		<PreferencesPanel />
	{:else if activeTab === 'gateway'}
		<GatewaySecurityPanel />
	{:else if activeTab === 'nodes'}
		<NodesControlPanel />
	{:else if activeTab === 'models'}
		<ModelsCleanupPanel />
	{:else if activeTab === 'energy'}
		<EnergyUpsControlPanel />
	{:else}
		<SystemRulesServicesPanel />
	{/if}
</div>
