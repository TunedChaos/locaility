<!-- dashboard/src/lib/components/control/HarnessControlCard.svelte -->
<script lang="ts">
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import HarnessAdvisorModal from '$lib/components/control/HarnessAdvisorModal.svelte';
	import HarnessPtyDrawer from '$lib/components/control/HarnessPtyDrawer.svelte';
	import type { SecretsSnapshot } from '$lib/components/control/SecretsVaultCard.svelte';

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
		third_party_score?: number | null;
		edit_format: string;
		capabilities?: {
			mcp?: boolean;
			multi_model?: boolean;
			non_interactive?: boolean;
			read_only_agent?: boolean;
		};
		requires_explicit_consent?: boolean;
		consent_recorded?: boolean;
		licensing?: {
			spdx_id: string;
			copyright_owner: string;
			tos_notice?: string | null;
		} | null;
	}

	export interface GraveyardRow {
		id: string;
		status: string;
		reason: string;
		replacement_id?: string | null;
	}

	export interface RecommendedInstallPrompt {
		id: string;
		name: string;
		score: number;
		score_delta: number;
		trigger: string;
		rationale: string;
		third_party_score?: number | null;
	}

	export interface HarnessesSnapshot {
		active?: string | null;
		mode?: 'auto' | 'pinned';
		exclude?: string[];
		dismissed_recommendations?: string[];
		recommended_install?: RecommendedInstallPrompt | null;
		secrets?: SecretsSnapshot | null;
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

	const AUTO_TOOLTIP =
		'Finds the ideal harness for each task at hand by combining local empirical scorecards with verified cloud and third-party intelligence.';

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
	let ptyTarget = $state<CatalogHarnessRow | null>(null);

	const catalogRows = $derived(harnesses?.catalog ?? []);
	const installedRows = $derived(catalogRows.filter((h) => h.installed));
	const autoPool = $derived(harnesses?.auto_pool ?? []);
	const excludedList = $derived(harnesses?.exclude ?? []);
	const activeSelector = $derived((harnesses?.active ?? 'auto') || 'auto');
	const isAutoMode = $derived((harnesses?.mode ?? 'auto') === 'auto');
	const recInstall = $derived(harnesses?.recommended_install ?? null);
	const topChallenger = $derived(harnesses?.intel?.top_model_challenger ?? null);

	const availableFiltered = $derived.by(() => {
		const q = search.trim().toLowerCase();
		return catalogRows.filter((h) => {
			if (h.installed) return false;
			if (tierFilter !== 'all' && tierFilter !== 'graveyard' && h.tier !== tierFilter) {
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

	function selectDefaultHarness(val: string): void {
		onRunAction(`Set Default Harness (${val})`, {
			action: 'harness_select',
			harness: val,
			dry_run: false
		});
	}

	function toggleAutoPoolMember(id: string, currentlyExcluded: boolean): void {
		const nextExclude = currentlyExcluded
			? excludedList.filter((x) => x !== id)
			: [...excludedList, id];
		onRunAction(`Update Auto Pool (${id})`, {
			action: 'harness_select',
			harness: activeSelector,
			exclude: nextExclude,
			dry_run: false
		});
	}

	function startInlineInstall(row: CatalogHarnessRow): void {
		ptyTarget = row;
	}

	function startInlineInstallById(id: string): void {
		const found = catalogRows.find((h) => h.id === id);
		if (found) ptyTarget = found;
	}
</script>

<CollapsibleCard
	id="ctrl-sys-harnesses"
	title="Local Coding Harnesses &amp; Dynamic Auto-Pool"
	countBadge={isAutoMode ? `auto (${autoPool.length} wired)` : `pinned: ${activeSelector}`}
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
		<div class="flex min-w-0 flex-wrap items-center justify-between gap-3 rounded-lg border border-base-300 bg-base-100 p-3">
			<div class="flex min-w-0 flex-col gap-1">
				<div class="flex min-w-0 flex-wrap items-center gap-2">
					<span class="font-semibold text-base-content">Dynamic Joint Router Mode</span>
					<span
						title={AUTO_TOOLTIP}
						class="badge badge-xs cursor-help border font-mono {isAutoMode ? 'border-success/45 bg-success/15 text-success' : 'border-info/45 bg-info/15 text-info'}"
					>
						{isAutoMode ? 'auto active' : `pinned (${activeSelector})`}
					</span>
					<span class="badge badge-ghost badge-xs font-mono [overflow-wrap:anywhere]">
						intel: {harnesses?.intel?.harness_meta ? 'weekly SHA-256 verified' : 'built-in priors'}
					</span>
				</div>
				<div class="text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
					{#if autoPool.length > 0}
						Hands-off pool ({autoPool.length}): <span class="font-mono">{autoPool.join(', ')}</span>
					{:else}
						Install or wire at least one harness below so hands-off Auto routing can dispatch locally.
					{/if}
				</div>
			</div>

			<label class="flex w-full min-w-0 flex-col gap-1 sm:w-auto sm:min-w-96">
				<span class="flex items-center gap-1.5 text-[11px] font-medium text-base-content/80">
					<span>Default Harness</span>
					<span title={AUTO_TOOLTIP} class="badge badge-ghost badge-xs cursor-help font-mono">?</span>
				</span>
				<select
					data-testid="default-harness-select"
					title={AUTO_TOOLTIP}
					disabled={busy}
					value={activeSelector}
					onchange={(e) => selectDefaultHarness(e.currentTarget.value)}
					class="select select-bordered select-xs w-full min-w-0 font-mono text-xs"
				>
					<option value="auto" title={AUTO_TOOLTIP}>
						Auto (finds the ideal harness for each task at hand)
					</option>
					<option value="auto:edit">Auto: Surgical Edit / Diff</option>
					<option value="auto:build">Auto: Multi-File Build</option>
					<option value="auto:review">Auto: Read-Only Review</option>
					<option value="auto:unattended">Auto: Unattended Headless</option>
					{#each installedRows as h (h.id)}
						<option value={h.id}>{h.name} ({h.id})</option>
					{/each}
					{#if !isAutoMode && !installedRows.some((h) => h.id === activeSelector)}
						<option value={activeSelector}>{activeSelector} (not installed)</option>
					{/if}
				</select>
			</label>
		</div>

		{#if (harnesses?.sidelined_graveyard?.length ?? 0) > 0}
			<div role="alert" class="rounded-lg border border-warning/50 bg-warning/15 p-2.5 text-[11px] text-warning [overflow-wrap:anywhere]">
				<strong>Sidelined from Auto Pool (Graveyard Flag):</strong> {harnesses?.sidelined_graveyard?.join(', ')}
			</div>
		{/if}

		{#if recInstall}
			<div
				data-testid="harness-upgrade-banner"
				class="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-info/45 bg-info/10 p-2.5 text-[11px]"
			>
				<div class="min-w-0 flex-1 [overflow-wrap:anywhere]">
					<strong>Recommended Harness Download:</strong> {recInstall.name} (<span class="font-mono">{recInstall.id}</span>, +{recInstall.score_delta.toFixed(1)} pts) fits your models and third-party benchmarks ({recInstall.rationale}).
				</div>
				<div class="flex flex-wrap items-center gap-1.5">
					<button
						type="button"
						disabled={busy}
						class="btn btn-primary btn-xs"
						onclick={() => startInlineInstallById(recInstall.id)}
					>
						Install {recInstall.name}
					</button>
					<button
						type="button"
						disabled={busy}
						class="btn btn-ghost btn-xs"
						onclick={() =>
							onRunAction(`Dismiss ${recInstall.id} recommendation`, {
								action: 'harness_dismiss_recommendation',
								harness: recInstall.id,
								dry_run: false
							})}
					>
						Don't Ask Again
					</button>
				</div>
			</div>
		{/if}

		{#if topChallenger}
			<div class="rounded-lg border border-base-300 bg-base-100 p-2.5 text-[11px] [overflow-wrap:anywhere]">
				<strong>Weekly Model Radar:</strong> <span class="font-mono">{topChallenger.candidate_id}</span> ({topChallenger.role}, score {topChallenger.candidate_score.toFixed(1)}) fits local/fleet memory (<code class="font-mono">{topChallenger.dry_run_cmd}</code>).
			</div>
		{/if}

		<HarnessPtyDrawer
			target={ptyTarget}
			storedSecrets={harnesses?.secrets?.items ?? []}
			onClose={() => (ptyTarget = null)}
			onInstalled={() => onRefresh()}
		/>

		<!-- Section 1: Installed Harnesses -->
		<div data-testid="installed-harnesses-section" class="flex min-w-0 flex-col gap-1.5">
			<div class="flex min-w-0 flex-wrap items-center justify-between gap-2">
				<span class="font-semibold text-base-content">Installed Harnesses ({installedRows.length})</span>
				<span class="text-[11px] text-base-content/60">Toggle wired harnesses in or out of hands-off Auto routing</span>
			</div>
			{#if installedRows.length === 0}
				<div class="rounded-lg border border-base-300 bg-base-100 p-3 text-[11px] text-base-content/65">
					No local coding harnesses detected yet. Click <strong>Install</strong> on any vetted harness below to install and auto-wire it.
				</div>
			{:else}
				<div class="overflow-x-auto rounded-lg border border-base-300 bg-base-100">
					<table class="table table-xs w-full">
						<thead>
							<tr>
								<th>harness</th>
								<th>status &amp; score</th>
								<th>auto pool</th>
								<th>actions</th>
							</tr>
						</thead>
						<tbody>
							{#each installedRows as h (h.id)}
								<tr>
									<td class="min-w-0">
										<div class="flex min-w-0 flex-wrap items-center gap-1.5">
											<span class="font-semibold [overflow-wrap:anywhere]">{h.name}</span>
											{#if h.licensing?.spdx_id}
												<span
													class="badge badge-xs border font-mono [overflow-wrap:anywhere] {h.requires_explicit_consent
														? 'border-warning/45 bg-warning/15 text-warning'
														: 'border-base-300 bg-base-200 text-base-content/70'}"
													title={h.licensing.tos_notice || h.licensing.copyright_owner}
												>
													{h.licensing.spdx_id}
												</span>
											{/if}
										</div>
										<div class="font-mono text-[11px] text-base-content/60 [overflow-wrap:anywhere]">
											{h.id} ({h.edit_format}, {h.walk_away_score}/100)
										</div>
									</td>
									<td>
										<div class="flex flex-wrap gap-1">
											<span class="badge badge-xs border border-success/40 bg-success/15 font-mono text-success">installed</span>
											{#if h.wired}
												<span class="badge badge-xs border border-info/40 bg-info/15 font-mono text-info">wired</span>
											{:else}
												<span class="badge badge-xs border border-warning/40 bg-warning/15 font-mono text-warning">unwired</span>
											{/if}
											{#if h.third_party_score != null}
												<span class="badge badge-ghost badge-xs font-mono">intel {h.third_party_score.toFixed(0)}</span>
											{/if}
										</div>
									</td>
									<td>
										<input
											type="checkbox"
											aria-label="Include {h.id} in Auto Pool"
											title={!h.wired ? 'Click Wire first to add to Auto Pool' : 'Include in Auto Pool'}
											data-testid="auto-pool-toggle-{h.id}"
											disabled={busy || !h.wired}
											checked={h.in_auto_pool}
											onchange={() => toggleAutoPoolMember(h.id, h.excluded)}
											class="toggle toggle-success toggle-xs"
										/>
									</td>
									<td>
										<div class="flex flex-wrap gap-1">
											<button
												type="button"
												disabled={busy}
												class="btn btn-outline btn-xs"
												onclick={() => onRunAction(`Wire ${h.id}`, { action: 'harness_sync_models', harness: h.id, dry_run: false })}
											>
												{h.wired ? 'Re-Wire' : 'Wire'}
											</button>
											<button
												type="button"
												disabled={busy || activeSelector === h.id}
												class="btn btn-ghost btn-xs"
												onclick={() => selectDefaultHarness(h.id)}
											>
												{activeSelector === h.id ? 'Default' : 'Set Default'}
											</button>
										</div>
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
		</div>

		<!-- Section 2: Available to Install -->
		<div data-testid="available-harnesses-section" class="flex min-w-0 flex-col gap-2">
			<div class="flex min-w-0 flex-wrap items-center justify-between gap-2">
				<span class="font-semibold text-base-content">Available to Install ({availableFiltered.length})</span>
				<input
					type="text"
					bind:value={search}
					placeholder="Search available harnesses..."
					class="input input-bordered input-xs min-w-0 flex-1 sm:max-w-xs"
				/>
			</div>

			<div class="flex min-w-0 flex-wrap items-center gap-1.5">
				{#each ['all', 'recommended', 'verified', 'community', 'utility', 'graveyard'] as t (t)}
					<button
						type="button"
						class="btn btn-xs {tierFilter === t ? 'btn-primary' : 'btn-outline'}"
						onclick={() => (tierFilter = t)}
					>
						{t}
					</button>
				{/each}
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
				<div class="max-h-80 overflow-x-auto overflow-y-auto rounded-lg border border-base-300 bg-base-100">
					<table class="table table-xs w-full">
						<thead>
							<tr>
								<th>harness</th>
								<th>tier &amp; fit</th>
								<th>prerequisites</th>
								<th>install</th>
							</tr>
						</thead>
						<tbody>
							{#each availableFiltered as h (h.id)}
								<tr>
									<td class="min-w-0">
										<div class="flex min-w-0 flex-wrap items-center gap-1.5">
											<span class="font-semibold [overflow-wrap:anywhere]">{h.name}</span>
											{#if h.licensing?.spdx_id}
												<span
													class="badge badge-xs border font-mono [overflow-wrap:anywhere] {h.requires_explicit_consent
														? 'border-warning/45 bg-warning/15 text-warning'
														: 'border-base-300 bg-base-200 text-base-content/70'}"
													title={h.licensing.tos_notice || h.licensing.copyright_owner}
												>
													{h.licensing.spdx_id}
												</span>
											{/if}
										</div>
										<div class="flex flex-wrap items-center gap-x-1.5 font-mono text-[11px] text-base-content/60">
											<span class="[overflow-wrap:anywhere]">{h.id}</span>
											<span>({h.edit_format})</span>
											{#if h.third_party_score != null}
												<span class="badge badge-ghost badge-xs">intel {h.third_party_score.toFixed(0)}</span>
											{/if}
										</div>
									</td>
									<td class="min-w-0">
										<span class="badge badge-ghost badge-xs font-mono">{h.tier}</span>
										<div class="mt-0.5 text-[11px] text-base-content/70 [overflow-wrap:anywhere]">{h.fit}</div>
									</td>
									<td class="min-w-0">
										{#if h.missing_prereqs.length === 0}
											<span class="badge badge-xs border border-success/40 bg-success/15 font-mono text-success">ready</span>
										{:else}
											<span class="badge badge-xs border border-warning/45 bg-warning/15 font-mono text-warning [overflow-wrap:anywhere]">
												needs: {h.missing_prereqs.join(', ')}
											</span>
										{/if}
									</td>
									<td>
										{#if h.install_cmd}
											<button
												type="button"
												data-testid="install-harness-btn-{h.id}"
												disabled={busy}
												class="btn btn-primary btn-xs"
												onclick={() => startInlineInstall(h)}
											>
												Install
											</button>
										{:else}
											<span class="text-[11px] text-base-content/50">manual</span>
										{/if}
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
		</div>
	</div>
</CollapsibleCard>

<HarnessAdvisorModal
	open={modalOpen}
	initialTab={modalTab}
	installTarget={modalInstallId}
	onClose={() => (modalOpen = false)}
	onSelectHarness={(id) => {
		modalOpen = false;
		selectDefaultHarness(id);
	}}
	onInstalled={() => onRefresh()}
/>
