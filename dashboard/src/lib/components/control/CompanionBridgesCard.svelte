<!-- dashboard/src/lib/components/control/CompanionBridgesCard.svelte -->
<script lang="ts">
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';

	export interface CompanionBridgeRow {
		id: string;
		name: string;
		domain: string;
		facets: string[];
		host_installed: boolean;
		host_binary?: string | null;
		mcp_wired_harnesses: string[];
		mode: 'wired_mcp' | 'headless_batch_cli' | 'gui_computer_use' | 'offline_authoring' | string;
		has_mcp_server?: boolean;
		batch_cli_hint?: string | null;
		install_cmd?: string | null;
		prereqs?: string[];
		missing_prereqs?: string[];
		any_requires_sudo?: boolean;
		commercial_addon_notice: boolean;
		addon_setup_note?: string | null;
		prefers_vlm_critic: boolean;
		dismissed: boolean;
	}

	let {
		bridges = [],
		mcpHarnesses = [],
		busy = false,
		onRunAction
	}: {
		bridges?: readonly CompanionBridgeRow[];
		mcpHarnesses?: readonly { id: string; name: string; installed: boolean }[];
		busy?: boolean;
		onRunAction: (title: string, body: Record<string, unknown>, refreshAfter?: boolean) => void;
	} = $props();

	let domainFilter = $state<string>('all');
	let targetHarness = $state<string>('');
	let commercialConsentByBridge = $state<Record<string, boolean>>({});

	const domainPills: readonly { id: string; label: string }[] = [
		{ id: 'all', label: 'all' },
		{ id: 'spatial-3d', label: '3d & dcc' },
		{ id: 'engineering', label: 'cad & eda' },
		{ id: 'game', label: 'game engines' },
		{ id: 'security', label: 'security & re' },
		{ id: 'science', label: 'science & gis' },
		{ id: 'control', label: 'desktop & web' }
	];

	const filteredBridges = $derived(
		bridges.filter((b) => (domainFilter === 'all' ? true : b.domain === domainFilter))
	);

	const enrichedBridges = $derived(
		filteredBridges.map((b) => ({
			b,
			badge: modeBadge(b.mode),
			needsConsent: b.commercial_addon_notice && !commercialConsentByBridge[b.id]
		}))
	);

	const activeCount = $derived(
		bridges.filter((b) => b.mode === 'wired_mcp' || b.host_installed).length
	);

	function modeBadge(mode: string): { label: string; cls: string } {
		switch (mode) {
			case 'wired_mcp':
				return {
					label: '1. MCP Wired',
					cls: 'border-success/45 bg-success/15 text-success'
				};
			case 'headless_batch_cli':
				return {
					label: '2. Headless Batch CLI',
					cls: 'border-info/45 bg-info/15 text-info'
				};
			case 'gui_computer_use':
				return {
					label: '3. GUI Computer-Use',
					cls: 'border-warning/45 bg-warning/15 text-warning'
				};
			default:
				return {
					label: '4. Offline Script',
					cls: 'border-base-300 bg-base-200 text-base-content/65'
				};
		}
	}

	function buildBridgePayload(
		action: string,
		bridge: CompanionBridgeRow,
		dryRun: boolean
	): Record<string, unknown> {
		const payload: Record<string, unknown> = {
			action,
			bridge: bridge.id,
			dry_run: dryRun
		};
		if (targetHarness.trim()) {
			payload.harness = targetHarness.trim();
		}
		if (bridge.commercial_addon_notice && commercialConsentByBridge[bridge.id]) {
			payload.allow_commercial_addon = true;
		}
		if (action === 'bridge_install') {
			payload.install_prereqs = true;
		}
		return payload;
	}
</script>

<CollapsibleCard
	id="ctrl-sys-companion-bridges"
	title="Companion DCC, CAD, Game &amp; Specialty Tool-Bridges (4-Mode Adaptive Ladder)"
	countBadge={bridges.length > 0 ? `${activeCount}/${bridges.length} detected` : '14 bridges'}
>
	{#snippet headerActions()}
		<select
			aria-label="Target MCP harness"
			class="select select-bordered select-xs w-auto max-w-full min-w-0 bg-base-100 pr-7 font-mono text-[11px]"
			bind:value={targetHarness}
		>
			<option value="">All installed MCP harnesses</option>
			{#each mcpHarnesses as h (h.id)}
				<option value={h.id}>{h.name} ({h.id}){h.installed ? '' : ' [not installed]'}</option>
			{/each}
		</select>
		<button
			type="button"
			disabled={busy}
			class="btn btn-outline btn-xs"
			onclick={() =>
				onRunAction('Detect Companion Tool-Bridges', { action: 'bridge_detect', dry_run: true }, false)}
		>
			Re-Scan Host Apps
		</button>
	{/snippet}

	<div class="flex min-w-0 flex-col gap-3 text-xs">
		<div class="min-w-0 rounded-lg border border-base-300 bg-base-200/45 px-3 py-2 text-[11px] text-base-content/75 [overflow-wrap:anywhere]">
			Adaptive execution ladder per specialty request: <span class="font-mono font-semibold text-success">1. Wired MCP</span>
			-&gt; <span class="font-mono font-semibold text-info">2. Headless Batch CLI + VLM Render Critic</span>
			-&gt; <span class="font-mono font-semibold text-warning">3. VLM GUI Computer-Use</span>
			-&gt; <span class="font-mono">4. Offline Script/Scene Authoring</span>. Commercial DCC installs (Maya, 3ds Max, Houdini, Unity, Unreal) are detected read-only and never modified automatically.
		</div>

		<div class="flex min-w-0 flex-wrap items-center gap-1">
			{#each domainPills as opt (opt.id)}
				<button
					type="button"
					class="btn btn-ghost btn-xs font-mono text-[11px] {domainFilter === opt.id ? 'btn-active' : ''}"
					aria-pressed={domainFilter === opt.id}
					onclick={() => (domainFilter = opt.id)}
				>
					{opt.label}
				</button>
			{/each}
		</div>

		{#if filteredBridges.length === 0}
			<div class="text-xs text-base-content/55">No companion bridges match the active domain filter.</div>
		{:else}
			<div class="grid grid-cols-1 gap-2.5 lg:grid-cols-2">
				{#each enrichedBridges as { b, badge, needsConsent } (b.id)}
					<div class="flex min-w-0 flex-col justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-3">
						<div class="flex min-w-0 flex-col gap-1.5">
							<div class="flex min-w-0 flex-wrap items-center justify-between gap-1.5">
								<div class="flex min-w-0 flex-wrap items-center gap-1.5">
									<span class="font-semibold text-base-content [overflow-wrap:anywhere]">{b.name}</span>
									<span class="font-mono text-[11px] text-base-content/55">({b.id})</span>
								</div>
								<span class="badge badge-xs whitespace-normal border font-mono [overflow-wrap:anywhere] {badge.cls}">
									{badge.label}
								</span>
							</div>

							<div class="flex min-w-0 flex-wrap gap-1">
								{#each b.facets as facet (facet)}
									<span class="badge badge-ghost badge-xs whitespace-normal font-mono text-[10px] [overflow-wrap:anywhere]">
										{facet}
									</span>
								{/each}
								{#if b.prefers_vlm_critic}
									<span class="badge badge-xs whitespace-normal border-primary/40 bg-primary/10 font-mono text-[10px] text-primary">
										+VLM render critic
									</span>
								{/if}
							</div>

							<div class="min-w-0 font-mono text-[11px] text-base-content/65 [overflow-wrap:anywhere]">
								{#if b.host_installed && b.host_binary}
									Host binary: {b.host_binary}
								{:else if b.batch_cli_hint}
									Host app not detected (batch template: {b.batch_cli_hint})
								{:else}
									Host app not detected (offline script authoring active)
								{/if}
							</div>

							{#if b.mcp_wired_harnesses.length > 0}
								<div class="min-w-0 font-mono text-[11px] text-success [overflow-wrap:anywhere]">
									Wired in: {b.mcp_wired_harnesses.join(', ')}
								</div>
							{/if}

							{#if b.commercial_addon_notice}
								<label class="mt-0.5 flex min-w-0 cursor-pointer items-start gap-1.5 rounded border border-warning/40 bg-warning/10 px-2 py-1.5 text-[11px] text-base-content/85">
									<input
										type="checkbox"
										class="checkbox checkbox-warning checkbox-xs mt-0.5 shrink-0"
										checked={Boolean(commercialConsentByBridge[b.id])}
										onchange={(e) => {
											commercialConsentByBridge = {
												...commercialConsentByBridge,
												[b.id]: e.currentTarget.checked
											};
										}}
									/>
									<span class="min-w-0 [overflow-wrap:anywhere]">
										Acknowledge manual commercial host listener setup ({b.addon_setup_note ??
											'no host plugin files are modified by LocAIlity'})
									</span>
								</label>
							{/if}
						</div>

						{#if b.has_mcp_server !== false}
							<div class="flex min-w-0 flex-wrap items-center justify-end gap-1 border-t border-base-300/60 pt-2">
								<button
									type="button"
									disabled={busy || needsConsent}
									class="btn btn-outline btn-xs"
									onclick={() =>
										onRunAction(
											`Preview wiring ${b.id}`,
											buildBridgePayload('bridge_wire', b, true),
											false
										)}
								>
									Dry-Run
								</button>
								<button
									type="button"
									disabled={busy || needsConsent}
									class="btn btn-primary btn-xs"
									onclick={() =>
										onRunAction(`Wire ${b.id} MCP`, buildBridgePayload('bridge_wire', b, false))}
								>
									Wire MCP
								</button>
								{#if b.install_cmd && !b.any_requires_sudo}
									<button
										type="button"
										disabled={busy || needsConsent}
										class="btn btn-secondary btn-xs"
										onclick={() =>
											onRunAction(
												`Install & Wire ${b.id}`,
												buildBridgePayload('bridge_install', b, false)
											)}
									>
										Install &amp; Wire
									</button>
								{/if}
								{#if b.mcp_wired_harnesses.length > 0}
									<button
										type="button"
										disabled={busy}
										class="btn btn-ghost btn-xs text-error"
										onclick={() =>
											onRunAction(
												`Remove ${b.id} MCP`,
												buildBridgePayload('bridge_remove', b, false)
											)}
									>
										Remove
									</button>
								{/if}
							</div>
						{/if}
					</div>
				{/each}
			</div>
		{/if}
	</div>
</CollapsibleCard>
