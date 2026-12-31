<!-- dashboard/src/routes/control/+page.svelte -->
<script lang="ts">
	import { onMount, tick, untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import EnergyUpsControlPanel from '$lib/components/control/EnergyUpsControlPanel.svelte';
	import GatewaySecurityPanel from '$lib/components/control/GatewaySecurityPanel.svelte';
	import ModelsCleanupPanel from '$lib/components/control/ModelsCleanupPanel.svelte';
	import NodesControlPanel from '$lib/components/control/NodesControlPanel.svelte';
	import PreferencesPanel from '$lib/components/control/PreferencesPanel.svelte';
	import SystemRulesServicesPanel from '$lib/components/control/SystemRulesServicesPanel.svelte';
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import PageSectionsBar from '$lib/components/shell/PageSectionsBar.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import {
		CONTROL_TABS,
		CONTROL_TAB_SECTIONS,
		countDirtyByControlTab,
		resolveControlTabFromUrl,
		type ControlTabDef,
		type ControlTabId
	} from '$lib/utils/nav_catalog';
	import { focusAndScrollSection } from '$lib/utils/section_jump';

	const initialResolved = resolveControlTabFromUrl(page.url.search, page.url.hash);
	let activeTab = $state<ControlTabId>(initialResolved.tab);
	let ctrlBarHeight = $state(88);
	let lastHandledTargetKey = '';

	const unseenOptionsCount = $derived(
		(controlStore.serverState?.setup_options ?? []).filter((o) => !o.seen).length +
			(controlStore.serverState?.preferences ?? []).filter((p) => p.status !== 'answered').length
	);
	const stagedCount = $derived(gatewayStore.control.staged.length);
	const backupsCount = $derived(controlStore.serverState?.backups?.length ?? 0);
	const dirtyByTab = $derived(
		countDirtyByControlTab(
			controlStore.dirtyPaths,
			controlStore.draftSetup,
			controlStore.draftPrefs
		)
	);

	onMount(() => {
		void controlStore.loadState();
		return () => {
			if (typeof document !== 'undefined') {
				document.documentElement.style.setProperty('--ctrl-bar-h', '0px');
			}
		};
	});

	$effect(() => {
		if (typeof document === 'undefined') return;
		document.documentElement.style.setProperty('--ctrl-bar-h', `${ctrlBarHeight}px`);
	});

	$effect(() => {
		const search = page.url.search;
		const hash = page.url.hash;
		const resolved = resolveControlTabFromUrl(search, hash);
		activeTab = resolved.tab;
		if (resolved.sectionId) {
			const targetSectionId = resolved.sectionId;
			const targetKey = `${search}|${hash}`;
			if (targetKey !== lastHandledTargetKey) {
				lastHandledTargetKey = targetKey;
				untrack(() => {
					void focusAndScrollSection(targetSectionId);
				});
			}
		}
	});

	function selectTab(nextTab: ControlTabId, focusButton = false): void {
		activeTab = nextTab;
		lastHandledTargetKey = '';
		void goto(`${resolve('/control')}?tab=${encodeURIComponent(nextTab)}`, {
			replace: true,
			reset: false
		});
		if (focusButton && typeof document !== 'undefined') {
			void tick().then(() => {
				const btn = document.getElementById(`control-tab-${nextTab}`);
				if (btn instanceof HTMLElement) {
					btn.focus();
				}
			});
		}
	}

	function handleTabKeydown(e: KeyboardEvent, idx: number): void {
		const len = CONTROL_TABS.length;
		let nextIdx: number | null = null;
		if (e.key === 'ArrowRight') {
			nextIdx = (idx + 1) % len;
		} else if (e.key === 'ArrowLeft') {
			nextIdx = (idx - 1 + len) % len;
		} else if (e.key === 'Home') {
			nextIdx = 0;
		} else if (e.key === 'End') {
			nextIdx = len - 1;
		}
		if (nextIdx !== null) {
			e.preventDefault();
			selectTab(CONTROL_TABS[nextIdx].id, true);
		}
	}

	function mobileOptionLabel(tab: ControlTabDef): string {
		const dirty = dirtyByTab[tab.id];
		if (dirty > 0) {
			return `${tab.label} (${dirty} unsaved)`;
		}
		if (tab.id === 'preferences' && unseenOptionsCount > 0) {
			return `${tab.label} (${unseenOptionsCount} new)`;
		}
		return tab.label;
	}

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

<div style="--ctrl-bar-h: {ctrlBarHeight}px;" class="flex min-w-0 flex-col gap-4">
	<section
		bind:offsetHeight={ctrlBarHeight}
		data-testid="control-sticky-bar"
		style="top: var(--sticky-top-offset, 48px);"
		class="card sticky z-20 border border-base-300 bg-base-200/95 shadow-sm backdrop-blur-xs"
	>
		<div class="flex flex-wrap items-center justify-between gap-2 border-b border-base-300/80 px-3 py-2 sm:px-4 sm:py-2.5">
			<div class="flex min-w-0 flex-wrap items-center gap-1.5 sm:gap-2">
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
					<span class="sm:hidden">{controlStore.loading ? '...' : 'Refresh'}</span>
					<span class="hidden sm:inline">{controlStore.loading ? 'Refreshing...' : 'Refresh State'}</span>
				</button>
				<button
					type="button"
					class="btn btn-outline btn-xs"
					onclick={openBackupsAndStaged}
				>
					<span class="sm:hidden">Backups</span>
					<span class="hidden sm:inline">Backups &amp; Staged Queue</span>
					{#if stagedCount > 0}
						<span class="badge badge-warning badge-xs font-mono">{stagedCount} staged</span>
					{:else if backupsCount > 0}
						<span class="badge badge-ghost badge-xs font-mono">{backupsCount}</span>
					{/if}
				</button>
			</div>
		</div>

		<div class="px-3 py-2 sm:hidden">
			<label class="flex items-center gap-2 text-xs">
				<span class="shrink-0 text-[11px] font-semibold text-base-content/65 uppercase">Domain</span>
				<select
					data-testid="control-domain-select"
					aria-label="Control Panel domain"
					class="select select-bordered select-xs min-w-0 flex-1 bg-base-100 text-xs font-medium"
					value={activeTab}
					onchange={(e) => selectTab(e.currentTarget.value as ControlTabId)}
				>
					{#each CONTROL_TABS as tab (tab.id)}
						<option value={tab.id}>{mobileOptionLabel(tab)}</option>
					{/each}
				</select>
			</label>
		</div>

		<div
			role="tablist"
			aria-label="Control Panel domains"
			class="no-scrollbar hidden items-center gap-1 overflow-x-auto px-3 py-1.5 sm:flex"
		>
			{#each CONTROL_TABS as tab, idx (tab.id)}
				<button
					id="control-tab-{tab.id}"
					type="button"
					role="tab"
					tabindex={activeTab === tab.id ? 0 : -1}
					aria-controls="control-tabpanel"
					data-control-tab={tab.id}
					aria-selected={activeTab === tab.id}
					onkeydown={(e) => handleTabKeydown(e, idx)}
					class="flex shrink-0 items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-medium whitespace-nowrap transition-colors {activeTab ===
					tab.id
						? 'bg-primary/15 font-semibold text-primary ring-1 ring-primary/35'
						: 'text-base-content/75 hover:bg-base-300/60 hover:text-base-content'}"
					onclick={() => selectTab(tab.id)}
				>
					<span class="xl:hidden">{tab.shortLabel}</span>
					<span class="hidden xl:inline">{tab.label}</span>
					{#if dirtyByTab[tab.id] > 0}
						<span
							data-testid="control-tab-dirty-{tab.id}"
							title="{dirtyByTab[tab.id]} unsaved draft edit(s)"
							class="badge badge-warning badge-xs font-mono tabular-nums"
						>
							{dirtyByTab[tab.id]}
						</span>
					{/if}
					{#if tab.id === 'preferences' && unseenOptionsCount > 0}
						<span class="badge badge-accent badge-xs font-mono tabular-nums">
							{unseenOptionsCount}
						</span>
					{/if}
				</button>
			{/each}
		</div>
	</section>

	<PageSectionsBar sections={CONTROL_TAB_SECTIONS[activeTab]} label="Cards" />

	{#if controlStore.lastMessage}
		<div
			role="status"
			class="flex min-w-0 items-center justify-between gap-2 rounded-lg border px-3.5 py-2 text-xs {msgClasses(
				controlStore.lastMessage.kind
			)}"
		>
			<span class="min-w-0 [overflow-wrap:anywhere]">{controlStore.lastMessage.text}</span>
			<button
				type="button"
				class="btn btn-ghost btn-xs shrink-0"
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

	<div
		id="control-tabpanel"
		role="tabpanel"
		aria-labelledby="control-tab-{activeTab}"
		class="min-w-0"
	>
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
</div>
