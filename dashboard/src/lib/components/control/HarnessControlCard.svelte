<!-- dashboard/src/lib/components/control/HarnessControlCard.svelte -->
<script lang="ts">
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import HarnessAdvisorModal from '$lib/components/control/HarnessAdvisorModal.svelte';

	export interface CatalogHarnessRow {
		id: string;
		name: string;
		tier: string;
		protocol: string;
		installed: boolean;
		binary?: string | null;
		wired: boolean;
		in_auto_pool: boolean;
		excluded: boolean;
		prereqs: string[];
		missing_prereqs: string[];
		any_requires_sudo: boolean;
		install_cmd?: string | null;
		fit: string;
		walk_away_score: number;
		edit_format: string;
	}

	export interface GraveyardRow {
		id: string;
		status: string;
		reason: string;
		replacement_id?: string | null;
	}

	export interface HarnessesSnapshot {
		active?: string | null;
		mode?: 'auto' | 'pinned';
		exclude?: string[];
		auto_pool?: string[];
		sidelined_graveyard?: string[];
		detected?: Array<{ id: string; installed: boolean; binary?: string | null }>;
		catalog?: CatalogHarnessRow[];
		graveyard?: GraveyardRow[];
		intel?: {
			harness_meta?: { synced_at_epoch?: number; entry_count?: number } | null;
			model_meta?: { synced_at_epoch?: number; entry_count?: number } | null;
			newly_graveyard_installed?: string[] | null;
			top_uninstalled_upgrade?: { id: string; name: string; score: number; preview_cmd: string } | null;
			top_model_challenger?: { candidate_id: string; role: string; candidate_score: number; dry_run_cmd: string } | null;
		};
	}

	let {
		harnesses = null,
		busy = false,
		onRunAction,
		onRefresh
	}: {
		harnesses: HarnessesSnapshot | null;
		busy: boolean;
		onRunAction: (title: string, body: Record<string, unknown>, refreshAfter?: boolean) => void;
		onRefresh: () => void;
	} = $props();

	let tierFilter = $state('all');
	let search = $state('');
	let modalOpen = $state(false);
	let modalTab = $state<'advisor' | 'install'>('advisor');
	let modalInstallId = $state('');

	const catalogRows = $derived(harnesses?.catalog ?? []);
	const autoPool = $derived(harnesses?.auto_pool ?? []);
	const excludedList = $derived(harnesses?.exclude ?? []);
	const isAutoMode = $derived((harnesses?.mode ?? 'auto') === 'auto');
	const topUpgrade = $derived(harnesses?.intel?.top_uninstalled_upgrade ?? null);
	const topChallenger = $derived(harnesses?.intel?.top_model_challenger ?? null);

	const filteredRows = $derived.by(() => {
		const q = search.trim().toLowerCase();
		return catalogRows.filter((h) => {
			if (tierFilter === 'installed' && !h.installed) return false;
			if (
				tierFilter !== 'all' &&
				tierFilter !== 'installed' &&
				tierFilter !== 'graveyard' &&
				h.tier !== tierFilter
			) {
				return false;
			}
			if (!q) return true;
			return (
				h.id.toLowerCase().includes(q) ||
				h.name.toLowerCase().includes(q) ||
				h.fit.toLowerCase().includes(q)
			);
		});
	});

	function toggleAutoPoolMember(id: string, currentlyExcluded: boolean): void {
		const nextExclude = currentlyExcluded
			? excludedList.filter((x) => x !== id)
			: [...excludedList, id];
		const activeTarget = harnesses?.active || 'auto';
		onRunAction(`Update Auto Pool (${id})`, {
			action: 'harness_select',
			harness: activeTarget,
			exclude: nextExclude,
			dry_run: false
		});
	}

	function openInstallModal(id: string): void {
		modalInstallId = id;
		modalTab = 'install';
		modalOpen = true;
	}
</script>

<CollapsibleCard
	id="ctrl-sys-harnesses"
	title="Local Coding Harnesses &amp; Dynamic Auto-Pool"
	countBadge={isAutoMode ? `auto (${autoPool.length} wired)` : `pinned: ${harnesses?.active ?? 'unset'}`}
>
	{#snippet headerActions()}
		<button
			type="button"
			data-testid="open-harness-advisor"
			disabled={busy}
			class="btn btn-outline btn-xs"
			onclick={() => { modalInstallId = ''; modalTab = 'advisor'; modalOpen = true; }}
		>
			Recommend &amp; Compare
		</button>
		<button
			type="button"
			disabled={busy}
			class="btn btn-outline btn-xs"
			onclick={() => onRunAction('Walk-Away Portability Audit', { action: 'harness_audit', dry_run: true }, false)}
		>
			Walk-Away Audit
		</button>
		<button
			type="button"
			disabled={busy}
			class="btn btn-outline btn-xs"
			onclick={() => onRunAction('Sync Gateway Models to Wired Pool', { action: 'harness_sync_models', dry_run: false })}
		>
			Sync Models
		</button>
	{/snippet}

	<div class="flex min-w-0 flex-col gap-3 text-xs">
		<div class="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-3">
			<div class="flex min-w-0 flex-col gap-1">
				<div class="flex min-w-0 flex-wrap items-center gap-2">
					<span class="font-semibold text-base-content">Dynamic Joint Router Mode</span>
					<span class="badge badge-xs border font-mono {isAutoMode ? 'border-success/45 bg-success/15 text-success' : 'border-info/45 bg-info/15 text-info'}">
						{isAutoMode ? 'auto active' : `pinned (${harnesses?.active})`}
					</span>
					<span class="badge badge-ghost badge-xs font-mono [overflow-wrap:anywhere]">
						intel: {harnesses?.intel?.harness_meta ? 'weekly SHA-256 verified' : 'built-in priors'}
					</span>
				</div>
				<div class="text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
					{#if autoPool.length > 0}
						Hands-off pool ({autoPool.length}): <span class="font-mono">{autoPool.join(', ')}</span>
					{:else}
						Wire at least one installed harness below so hands-off auto routing can dispatch locally.
					{/if}
				</div>
			</div>
			<button
				type="button"
				data-testid="harness-mode-auto"
				disabled={busy || isAutoMode}
				class="btn btn-primary btn-xs"
				onclick={() => onRunAction('Enable Dynamic Auto Harness Mode', { action: 'harness_select', harness: 'auto', dry_run: false })}
			>
				{isAutoMode ? 'Auto Enabled' : 'Switch to Auto'}
			</button>
		</div>

		{#if (harnesses?.sidelined_graveyard?.length ?? 0) > 0}
			<div role="alert" class="rounded-lg border border-warning/50 bg-warning/15 p-2.5 text-[11px] text-warning [overflow-wrap:anywhere]">
				<strong>Sidelined from Auto Pool (Graveyard Flag):</strong> {harnesses?.sidelined_graveyard?.join(', ')}
			</div>
		{/if}

		{#if topUpgrade || topChallenger}
			<div class="flex min-w-0 flex-col gap-1 rounded-lg border border-info/35 bg-info/10 p-2.5 text-[11px] [overflow-wrap:anywhere]">
				{#if topUpgrade}
					<div>
						<strong>Weekly Harness Radar:</strong> {topUpgrade.name} (<span class="font-mono">{topUpgrade.id}</span>, score {topUpgrade.score.toFixed(1)}) is top-rated for your hardware.
						<button type="button" class="btn btn-ghost btn-xs underline" onclick={() => openInstallModal(topUpgrade.id)}>Preview Two-Stage Install</button>
					</div>
				{/if}
				{#if topChallenger}
					<div>
						<strong>Weekly Model Radar:</strong> <span class="font-mono">{topChallenger.candidate_id}</span> ({topChallenger.role}, score {topChallenger.candidate_score.toFixed(1)}) fits local/fleet memory (<code class="font-mono">{topChallenger.dry_run_cmd}</code>).
					</div>
				{/if}
			</div>
		{/if}

		<div class="flex min-w-0 flex-wrap items-center gap-1.5">
			{#each ['all', 'recommended', 'verified', 'community', 'utility', 'installed', 'graveyard'] as t (t)}
				<button
					type="button"
					class="btn btn-xs {tierFilter === t ? 'btn-primary' : 'btn-outline'}"
					onclick={() => (tierFilter = t)}
				>
					{t}
				</button>
			{/each}
			<input
				type="text"
				bind:value={search}
				placeholder="Filter 44 harnesses..."
				class="input input-bordered input-xs ml-auto min-w-0 flex-1 sm:max-w-xs"
			/>
		</div>

		{#if tierFilter === 'graveyard'}
			<div class="grid min-w-0 grid-cols-1 gap-2 md:grid-cols-2">
				{#each harnesses?.graveyard ?? [] as g (g.id)}
					<div class="flex min-w-0 flex-col gap-1 rounded-lg border border-warning/40 bg-base-100 p-2.5">
						<div class="flex min-w-0 flex-wrap items-center justify-between gap-1">
							<span class="font-mono font-semibold text-warning [overflow-wrap:anywhere]">{g.id}</span>
							<span class="badge badge-xs border border-warning/45 bg-warning/15 font-mono text-warning">{g.status}</span>
						</div>
						<p class="m-0 text-[11px] text-base-content/75 [overflow-wrap:anywhere]">{g.reason}</p>
						{#if g.replacement_id}
							<span class="font-mono text-[11px] text-info">vetted replacement: {g.replacement_id}</span>
						{/if}
					</div>
				{/each}
			</div>
		{:else}
			<div class="max-h-96 overflow-x-auto overflow-y-auto rounded-lg border border-base-300 bg-base-100">
				<table class="table table-xs w-full">
					<thead>
						<tr>
							<th>harness</th>
							<th>tier &amp; fit</th>
							<th>status</th>
							<th>auto pool</th>
							<th>actions</th>
						</tr>
					</thead>
					<tbody>
						{#each filteredRows as h (h.id)}
							<tr>
								<td class="min-w-0">
									<div class="font-semibold [overflow-wrap:anywhere]">{h.name}</div>
									<div class="flex flex-wrap items-center gap-x-1.5 font-mono text-[11px] text-base-content/60">
										<span class="[overflow-wrap:anywhere]">{h.id}</span>
										<span>·</span>
										<span>{h.edit_format}</span>
										<span>·</span>
										<span>{h.walk_away_score}/100</span>
									</div>
								</td>
								<td class="min-w-0">
									<span class="badge badge-ghost badge-xs font-mono">{h.tier}</span>
									<div class="mt-0.5 text-[11px] text-base-content/70 [overflow-wrap:anywhere]">{h.fit}</div>
								</td>
								<td>
									<div class="flex flex-wrap gap-1">
										<span class="badge badge-xs border font-mono {h.installed ? 'border-success/40 bg-success/15 text-success' : 'border-base-300 text-base-content/55'}">
											{h.installed ? 'installed' : 'not installed'}
										</span>
										{#if h.wired}
											<span class="badge badge-xs border border-info/40 bg-info/15 font-mono text-info">wired</span>
										{/if}
									</div>
								</td>
								<td>
									<input
										type="checkbox"
										aria-label="Include {h.id} in Auto Pool"
										title={!h.installed ? 'Install harness first' : !h.wired ? 'Click Wire first to add to Auto Pool' : 'Include in Auto Pool'}
										data-testid="auto-pool-toggle-{h.id}"
										disabled={busy || !h.installed || !h.wired}
										checked={h.in_auto_pool}
										onchange={() => toggleAutoPoolMember(h.id, h.excluded)}
										class="toggle toggle-success toggle-xs"
									/>
								</td>
								<td>
									<div class="flex flex-wrap gap-1">
										{#if h.installed}
											<button
												type="button"
												disabled={busy}
												class="btn btn-outline btn-xs"
												onclick={() => onRunAction(`Wire ${h.id}`, { action: 'harness_sync_models', harness: h.id, dry_run: false })}
											>
												Wire
											</button>
											<button
												type="button"
												disabled={busy}
												class="btn btn-ghost btn-xs"
												onclick={() => onRunAction(`Pin ${h.id}`, { action: 'harness_select', harness: h.id, dry_run: false })}
											>
												Pin
											</button>
										{:else if h.install_cmd}
											<button
												type="button"
												disabled={busy}
												class="btn btn-outline btn-xs"
												onclick={() => openInstallModal(h.id)}
											>
												Install...
											</button>
										{/if}
									</div>
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	</div>
</CollapsibleCard>

<HarnessAdvisorModal
	open={modalOpen}
	initialTab={modalTab}
	installTarget={modalInstallId}
	onClose={() => (modalOpen = false)}
	onSelectHarness={(id) => {
		modalOpen = false;
		onRunAction(`Select harness ${id}`, { action: 'harness_select', harness: id, dry_run: false });
	}}
	onInstalled={() => onRefresh()}
/>
