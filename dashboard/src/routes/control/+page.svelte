<!-- dashboard/src/routes/control/+page.svelte -->
<script lang="ts">
	import { onMount, tick, untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { apiPost } from '$lib/api/client';
	import EnergyUpsControlPanel from '$lib/components/control/EnergyUpsControlPanel.svelte';
	import GatewaySecurityPanel from '$lib/components/control/GatewaySecurityPanel.svelte';
	import ModelsCleanupPanel from '$lib/components/control/ModelsCleanupPanel.svelte';
	import NodesControlPanel from '$lib/components/control/NodesControlPanel.svelte';
	import PreferencesPanel from '$lib/components/control/PreferencesPanel.svelte';
	import SystemRulesServicesPanel from '$lib/components/control/SystemRulesServicesPanel.svelte';
	import TargetDeviceSelect from '$lib/components/control/TargetDeviceSelect.svelte';
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import PageSectionsBar from '$lib/components/shell/PageSectionsBar.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import {
		adaptTabForTargetSwitch,
		buildControlUrlSearch,
		isCoordinatorOnlyTab,
		isNodesLoadedForTargetResolution,
		resolveLegacyWorkerUpdateMode,
		resolveTargetNodeFromUrl
	} from '$lib/utils/control_helpers';
	import { cleanVersion } from '$lib/utils/format';
	import {
		CONTROL_TABS,
		CONTROL_TAB_SECTIONS,
		countDirtyByControlTab,
		resolveControlTabFromUrl,
		type ControlTabDef,
		type ControlTabId,
		type SectionEntry
	} from '$lib/utils/nav_catalog';
	import { focusAndScrollSection } from '$lib/utils/section_jump';

	const initialResolved = resolveControlTabFromUrl(page.url.search, page.url.hash);
	let activeTab = $state<ControlTabId>(initialResolved.tab);
	let ctrlBarHeight = $state(88);
	let updatingLegacyWorker = $state(false);
	let lastHandledTargetKey = '';
	let initialMountLoaded = false;

	const nodesLoaded = $derived(isNodesLoadedForTargetResolution(gatewayStore.host));
	const knownWorkerNames = $derived(gatewayStore.nodes.map((n) => n.name));
	const targetWorkerVersion = $derived.by((): string => {
		if (!controlStore.isRemoteTarget) return 'local';
		const raw = gatewayStore.nodes.find((n) => n.name === controlStore.targetNode)?.version;
		return raw ? `v${cleanVersion(raw)}` : 'legacy';
	});
	const legacyUpdateMode = $derived(resolveLegacyWorkerUpdateMode(controlStore.activeLocks));

	const unseenOptionsCount = $derived(
		controlStore.isRemoteTarget
			? 0
			: (controlStore.serverState?.setup_options ?? []).filter((o) => !o.seen).length +
					(controlStore.serverState?.preferences ?? []).filter((p) => p.status !== 'answered')
						.length
	);
	const stagedCount = $derived(controlStore.activeStaged.length);
	const backupsCount = $derived(controlStore.serverState?.backups?.length ?? 0);
	const dirtyByTab = $derived(
		countDirtyByControlTab(
			controlStore.dirtyPaths,
			controlStore.draftSetup,
			controlStore.draftPrefs
		)
	);

	const visibleTabSections = $derived.by((): readonly SectionEntry[] => {
		if (controlStore.isRemoteTarget) {
			if (isCoordinatorOnlyTab(activeTab) || controlStore.targetError?.status === 404) {
				return [];
			}
			if (activeTab === 'nodes') {
				const connEntry: SectionEntry = {
					id: 'ctrl-worker-connection',
					label: 'Worker Node Connection & Transport',
					shortLabel: 'Connection',
					route: '/control',
					controlTab: 'nodes',
					keywords: ['connection', 'url', 'ssh_target', 'weight']
				};
				return [
					connEntry,
					...CONTROL_TAB_SECTIONS.nodes.filter((s) => s.id === 'ctrl-nodes-fleet')
				];
			}
			if (activeTab === 'models') {
				const workerSlotsEntry: SectionEntry = {
					id: 'ctrl-worker-slots',
					label: 'Worker Slots & Host Security Boundary',
					shortLabel: 'Worker Slots',
					route: '/control',
					controlTab: 'models',
					keywords: ['slots', 'worker', 'memory_gib', 'concurrency']
				};
				return [
					workerSlotsEntry,
					...CONTROL_TAB_SECTIONS.models.filter((s) => s.id !== 'ctrl-models-slots-sharding')
				];
			}
			if (activeTab === 'system') {
				return CONTROL_TAB_SECTIONS.system.filter(
					(s) => s.id === 'ctrl-sys-services' || s.id === 'ctrl-sys-doctor'
				);
			}
		}
		return CONTROL_TAB_SECTIONS[activeTab];
	});

	onMount(() => {
		const targetRes = resolveTargetNodeFromUrl(
			page.url.search,
			knownWorkerNames,
			nodesLoaded
		);
		const hasExplicitTab = new URLSearchParams(page.url.search).has('tab');
		if (targetRes.targetNode !== 'local' && !hasExplicitTab && isCoordinatorOnlyTab(activeTab)) {
			activeTab = 'models';
		}
		initialMountLoaded = true;
		void controlStore.selectTargetNode(targetRes.targetNode);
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
		const workers = knownWorkerNames;
		const ready = nodesLoaded;
		const targetRes = resolveTargetNodeFromUrl(search, workers, ready);

		if (targetRes.unknownRequested !== null) {
			const staleNode = targetRes.unknownRequested;
			untrack(() => {
				controlStore.discardAll(staleNode);
				void controlStore.selectTargetNode('local');
				void goto(`${resolve('/control')}${buildControlUrlSearch(activeTab, 'local')}`, {
					replace: true,
					reset: false
				});
			});
			return;
		}

		if (initialMountLoaded && targetRes.targetNode !== controlStore.targetNode) {
			const nextNode = targetRes.targetNode;
			untrack(() => {
				void controlStore.selectTargetNode(nextNode);
			});
		}

		const resolved = resolveControlTabFromUrl(search, hash);
		const hasExplicitTab = new URLSearchParams(search).has('tab');
		if (
			targetRes.targetNode !== 'local' &&
			!hasExplicitTab &&
			!resolved.sectionId &&
			isCoordinatorOnlyTab(resolved.tab)
		) {
			activeTab = 'models';
		} else {
			activeTab = resolved.tab;
		}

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

	function handleSelectTarget(nextTarget: string): void {
		const norm = nextTarget.trim() || 'local';
		const nextTab = adaptTabForTargetSwitch(activeTab, controlStore.targetNode, norm, false);
		activeTab = nextTab;
		lastHandledTargetKey = '';
		void controlStore.selectTargetNode(norm);
		void goto(`${resolve('/control')}${buildControlUrlSearch(nextTab, norm)}`, {
			replace: true,
			reset: false
		});
	}

	function selectTab(nextTab: ControlTabId, focusButton = false): void {
		activeTab = nextTab;
		lastHandledTargetKey = '';
		void goto(
			`${resolve('/control')}${buildControlUrlSearch(nextTab, controlStore.targetNode)}`,
			{
				replace: true,
				reset: false
			}
		);
		if (focusButton && typeof document !== 'undefined') {
			void tick().then(() => {
				const btn = document.getElementById(`control-tab-${nextTab}`);
				if (btn instanceof HTMLElement) {
					btn.focus();
				}
			});
		}
	}

	async function updateLegacyWorkerViaSsh(): Promise<void> {
		const target = controlStore.targetNode;
		if (!target || target === 'local' || updatingLegacyWorker) return;
		const mode = resolveLegacyWorkerUpdateMode(controlStore.activeLocks);
		updatingLegacyWorker = true;
		const res = await apiPost<{ staged?: { id: string } }>('/admin/control/nodes', {
			action: 'update',
			name: target,
			dry_run: false,
			mode
		});
		updatingLegacyWorker = false;
		if (res.ok) {
			controlStore.lastMessage = {
				kind: 'success',
				text: res.data.staged
					? `Staged update of ${target} for idle window.`
					: `Updated ${target} via SSH. Reloading worker control state...`
			};
			await Promise.all([gatewayStore.refreshCore(), controlStore.loadState(target)]);
		} else {
			controlStore.lastMessage = { kind: 'error', text: res.message };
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

	function isRemoteCoordTab(tabId: ControlTabId): boolean {
		return controlStore.isRemoteTarget && isCoordinatorOnlyTab(tabId);
	}

	function mobileOptionLabel(tab: ControlTabDef): string {
		const coordSuffix =
			controlStore.isRemoteTarget && isCoordinatorOnlyTab(tab.id) ? ' [Coordinator]' : '';
		const dirty = dirtyByTab[tab.id];
		if (dirty > 0) {
			return `${tab.label}${coordSuffix} (${dirty} unsaved)`;
		}
		if (tab.id === 'preferences' && unseenOptionsCount > 0) {
			return `${tab.label}${coordSuffix} (${unseenOptionsCount} new)`;
		}
		return `${tab.label}${coordSuffix}`;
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
				<TargetDeviceSelect onSelectTarget={handleSelectTarget} />
				{#if controlStore.activeLocks.length > 0}
					<LockBadge locks={controlStore.activeLocks} compact={true} />
				{:else}
					<span class="badge badge-sm border-success/35 bg-success/10 font-mono text-[11px] text-success">
						{controlStore.isRemoteTarget ? `${controlStore.targetNode} idle` : 'all scopes idle'}
					</span>
				{/if}
				{#if controlStore.activeRestartRequired}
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
						: isRemoteCoordTab(tab.id)
							? 'text-base-content/55 hover:bg-base-300/50 hover:text-base-content/80'
							: 'text-base-content/75 hover:bg-base-300/60 hover:text-base-content'}"
					onclick={() => selectTab(tab.id)}
				>
					<span class="xl:hidden">{tab.shortLabel}</span>
					<span class="hidden xl:inline">{tab.label}</span>
					{#if isRemoteCoordTab(tab.id)}
						<span
							data-testid="control-tab-coord-{tab.id}"
							class="badge badge-ghost badge-xs font-mono text-[10px]"
						>
							Coordinator
						</span>
					{/if}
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

	{#if visibleTabSections.length > 0}
		<PageSectionsBar sections={visibleTabSections} label="Cards" />
	{/if}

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
		{#if controlStore.isRemoteTarget && isCoordinatorOnlyTab(activeTab)}
			<div
				data-testid="control-coordinator-only-callout"
				class="flex min-w-0 flex-col gap-3 rounded-xl border border-info/40 bg-base-200 p-4 text-xs"
			>
				<div class="flex flex-wrap items-center justify-between gap-2">
					<div class="flex flex-wrap items-center gap-2">
						<span class="badge badge-sm border-info/40 bg-info/15 font-mono text-info">
							Coordinator Scope
						</span>
						<h3 class="text-sm font-semibold text-base-content">
							{activeTab === 'preferences'
								? 'Operator Preferences & Progressive Setup Live on local (coordinator)'
								: 'Gateway Routing, Queue Store & Reserves Live on local (coordinator)'}
						</h3>
					</div>
					<button
						type="button"
						data-testid="control-switch-to-local"
						class="btn btn-primary btn-xs"
						onclick={() => handleSelectTarget('local')}
					>
						Switch to local (coordinator)
					</button>
				</div>
				<p class="text-base-content/75 [overflow-wrap:anywhere]">
					You are currently targeting remote worker <strong class="font-mono">{controlStore.targetNode}</strong>.
					Bandit routing, virtual pools, load balancing, durable queue storage, and saved operator preferences execute on the coordinator gateway, while worker slots, runtime defaults, model pruning, energy/UPS battery protection, and doctor/service diagnostics can be configured directly on <strong class="font-mono">{controlStore.targetNode}</strong>.
				</p>
			</div>
		{:else if controlStore.isRemoteTarget && controlStore.targetError?.status === 404}
			<div
				data-testid="control-worker-upgrade-card"
				class="flex min-w-0 flex-col gap-3 rounded-xl border border-warning/50 bg-warning/10 p-4 text-xs"
			>
				<div class="flex flex-wrap items-center justify-between gap-2">
					<div class="flex flex-wrap items-center gap-2">
						<span class="badge badge-sm border-warning/45 bg-warning/15 font-mono text-warning">
							Upgrade Required
						</span>
						<span
							data-testid="control-worker-upgrade-version"
							class="badge badge-outline badge-sm font-mono text-base-content/75"
						>
							{targetWorkerVersion}
						</span>
						<h3 class="text-sm font-semibold text-base-content">
							Worker {controlStore.targetNode} does not expose signed /control/* endpoints yet
						</h3>
					</div>
					<div class="flex flex-wrap items-center gap-1.5">
						<button
							type="button"
							data-testid="control-update-legacy-worker"
							disabled={updatingLegacyWorker}
							class="btn btn-warning btn-xs"
							onclick={() => void updateLegacyWorkerViaSsh()}
						>
							{updatingLegacyWorker
								? 'Updating Worker...'
								: legacyUpdateMode === 'stage_when_idle'
									? `Stage ${controlStore.targetNode} Update for Idle`
									: `Update ${controlStore.targetNode} via SSH`}
						</button>
						<button
							type="button"
							class="btn btn-outline btn-xs"
							onclick={() => handleSelectTarget('local')}
						>
							Back to local
						</button>
					</div>
				</div>
				<p class="text-base-content/80 [overflow-wrap:anywhere]">
					{controlStore.targetError.message}
				</p>
			</div>
		{:else}
			{#if controlStore.isRemoteTarget && controlStore.targetError}
				<div
					data-testid="control-worker-unreachable-card"
					class="mb-4 flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-xl border border-error/45 bg-error/10 p-3.5 text-xs"
				>
					<div class="min-w-0 flex-1 [overflow-wrap:anywhere]">
						<span class="font-semibold text-error">Worker {controlStore.targetNode} unreachable:</span>
						<span class="ml-1 text-base-content/80">{controlStore.targetError.message}</span>
					</div>
					<button
						type="button"
						disabled={controlStore.loading}
						class="btn btn-outline btn-xs shrink-0"
						onclick={() => void controlStore.loadState(controlStore.targetNode)}
					>
						Retry Connection
					</button>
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
		{/if}
	</div>
</div>
