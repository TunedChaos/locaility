<!-- dashboard/src/lib/components/nodes/CoordinatorSelectionCard.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { apiGet, apiPost } from '$lib/api/client';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';

	interface CoordinatorRow {
		id: string;
		name: string;
		url: string;
		version: string;
		role: string;
		source: string;
		health: string;
		rtt_ms: number | null;
		fingerprint: string | null;
		trust_status: string;
		trusted: boolean;
		is_local: boolean;
		protocol_compatible: boolean;
		queued: number;
		running: number;
		nearest_healthy: boolean;
	}

	interface TrustedPinRow {
		id: string;
		name: string;
		url: string;
		fingerprint: string;
		trust_status: string;
		allow_plaintext: boolean;
		source: string;
	}

	interface CoordinatorsPayload {
		advertising?: {
			coordinator_id?: string;
			fingerprint?: string;
			lan_listener_enabled?: boolean;
			lan_bind?: string;
			advertise_configured?: boolean;
			networked_nodes_enabled?: boolean;
			advertising_active?: boolean;
		};
		selection?: {
			mode?: string;
			selected_id?: string | null;
			selected_url?: string | null;
			effective_url?: string | null;
			effective_source?: string | null;
			error?: string | null;
			fallback_order?: string[];
			failback_cooldown_s?: number;
			sticky_target_id?: string | null;
			dns_domain?: string | null;
			it_config_url?: string | null;
			require_pinned?: boolean;
		};
		nearest_healthy_id?: string | null;
		trusted?: TrustedPinRow[];
		coordinators?: CoordinatorRow[];
	}

	let loading = $state(false);
	let busyAction = $state(false);
	let payload = $state<CoordinatorsPayload | null>(null);
	let statusMsg = $state<{ text: string; isError: boolean } | null>(null);

	let manualUrl = $state('');
	let manualFingerprint = $state('');
	let dnsDomain = $state('');
	let itConfigUrl = $state('');
	let pendingTofu = $state<{ target: string; name: string; fingerprint: string } | null>(null);
	let needLanConfirm = $state(false);

	const adv = $derived(payload?.advertising);
	const sel = $derived(payload?.selection);
	const coordinators = $derived(payload?.coordinators ?? []);
	const trusted = $derived(payload?.trusted ?? []);
	const fallbacks = $derived(sel?.fallback_order ?? []);

	function applyPayload(data: CoordinatorsPayload): void {
		payload = data;
		dnsDomain = data.selection?.dns_domain ?? '';
		itConfigUrl = data.selection?.it_config_url ?? '';
	}

	async function refresh(): Promise<void> {
		if (loading) return;
		loading = true;
		const res = await apiGet<CoordinatorsPayload>('/admin/coordinators');
		loading = false;
		if (res.ok) {
			applyPayload(res.data);
		} else if (res.status !== 401) {
			statusMsg = { text: `Coordinator discovery unavailable (${res.message})`, isError: true };
		}
	}

	onMount(() => {
		void refresh();
	});

	async function postAction(
		body: Record<string, unknown>,
		okText: string
	): Promise<boolean> {
		busyAction = true;
		statusMsg = null;
		const res = await apiPost<CoordinatorsPayload>('/admin/coordinators', body);
		busyAction = false;
		if (res.ok) {
			pendingTofu = null;
			needLanConfirm = false;
			applyPayload(res.data);
			statusMsg = { text: okText, isError: false };
			return true;
		}
		if (res.code === 'tofu_confirmation_required') {
			const rawObj = res.raw && typeof res.raw === 'object' ? (res.raw as Record<string, unknown>) : null;
			const errObj = rawObj?.error && typeof rawObj.error === 'object' ? (rawObj.error as Record<string, unknown>) : null;
			const fp = typeof errObj?.fingerprint === 'string' ? errObj.fingerprint : '';
			const tgt = typeof body.target === 'string' ? body.target : '';
			pendingTofu = { target: tgt, name: tgt, fingerprint: fp };
			statusMsg = {
				text: 'First-use fingerprint confirmation required before trusting this coordinator.',
				isError: false
			};
			return false;
		}
		if (res.code === 'lan_listener_confirmation_required') {
			needLanConfirm = true;
			statusMsg = {
				text: 'Confirm opening the authenticated encrypted LAN listener (local admin stays on loopback).',
				isError: false
			};
			return false;
		}
		statusMsg = { text: res.message, isError: true };
		return false;
	}

	async function toggleAdvertise(wantOn: boolean, confirmListener = false): Promise<void> {
		await postAction(
			{
				action: 'advertise',
				advertise: wantOn,
				enable_lan_listener: confirmListener
			},
			wantOn ? 'Coordinator LAN mDNS advertisement enabled.' : 'Coordinator LAN mDNS advertisement disabled.'
		);
	}

	async function selectTarget(
		target: string,
		opts: { fingerprint?: string; confirmTofu?: boolean } = {}
	): Promise<void> {
		await postAction(
			{
				action: 'select',
				target,
				fingerprint: opts.fingerprint?.trim() || undefined,
				confirm_tofu: opts.confirmTofu ?? false,
				dns_domain: dnsDomain.trim(),
				it_config_url: itConfigUrl.trim()
			},
			`Selected coordinator mode/target: ${target}`
		);
	}

	async function addFallback(id: string): Promise<void> {
		if (fallbacks.includes(id)) return;
		await postAction(
			{ action: 'set_fallbacks', fallback_order: [...fallbacks, id] },
			`Added ${id} to fallback order.`
		);
	}

	async function moveFallback(idx: number, delta: number): Promise<void> {
		const nextIdx = idx + delta;
		if (nextIdx < 0 || nextIdx >= fallbacks.length) return;
		const copy = [...fallbacks];
		const [item] = copy.splice(idx, 1);
		copy.splice(nextIdx, 0, item);
		await postAction(
			{ action: 'set_fallbacks', fallback_order: copy },
			'Updated trusted fallback order.'
		);
	}

	async function removeFallback(id: string): Promise<void> {
		await postAction(
			{ action: 'set_fallbacks', fallback_order: fallbacks.filter((f) => f !== id) },
			`Removed ${id} from fallback order.`
		);
	}

	async function forgetPin(id: string): Promise<void> {
		await postAction({ action: 'forget', target: id }, `Forgot coordinator pin ${id}.`);
	}

	async function reconnect(): Promise<void> {
		await postAction(
			{ action: 'reconnect' },
			'Re-probed coordinator identity and cleared failover cooldown.'
		);
	}

	function trustBadgeClass(badge: string): string {
		switch (badge) {
			case 'pinned':
			case 'it_policy':
			case 'local':
				return 'badge-success';
			case 'tofu':
				return 'badge-info';
			case 'key-changed':
			case 'plaintext-insecure':
				return 'badge-error';
			default:
				return 'badge-ghost';
		}
	}
</script>

<CollapsibleCard
	id="coordinators"
	title="Coordinator Discovery &amp; Client Selection"
	countBadge={sel?.mode ? `mode: ${sel.mode}` : 'mode: local'}
>
	{#snippet headerActions()}
		<button
			type="button"
			data-testid="coordinators-reconnect"
			disabled={busyAction || loading}
			class="btn btn-outline btn-xs"
			onclick={reconnect}
		>
			Reconnect
		</button>
		<button
			type="button"
			data-testid="coordinators-refresh"
			disabled={loading}
			class="btn btn-ghost btn-xs"
			onclick={refresh}
		>
			{loading ? 'Scanning...' : 'Refresh'}
		</button>
	{/snippet}

	{#if !payload && gatewayStore.authRequired}
		<div class="text-xs text-warning">Admin token required to inspect or switch coordinators.</div>
	{:else}
		<div class="flex w-full min-w-0 flex-col gap-3 text-xs">
			{#if statusMsg}
				<div
					class="w-full min-w-0 rounded-md border px-3 py-2 [overflow-wrap:anywhere] {statusMsg.isError
						? 'border-error/45 bg-error/15 text-error'
						: 'border-info/40 bg-info/10 text-base-content'}"
				>
					{statusMsg.text}
				</div>
			{/if}

			{#if needLanConfirm}
				<div class="flex w-full min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-warning/50 bg-warning/10 p-3">
					<span class="min-w-0 flex-1 [overflow-wrap:anywhere]">
						Gateway admin is bound to loopback. Open the authenticated encrypted LAN listener (default 0.0.0.0:18769) while keeping /admin and /dashboard loopback-only?
					</span>
					<div class="flex flex-wrap gap-1.5">
						<button
							type="button"
							class="btn btn-warning btn-xs"
							disabled={busyAction}
							onclick={() => toggleAdvertise(true, true)}
						>
							Confirm &amp; Advertise
						</button>
						<button
							type="button"
							class="btn btn-ghost btn-xs"
							onclick={() => (needLanConfirm = false)}
						>
							Cancel
						</button>
					</div>
				</div>
			{/if}

			{#if pendingTofu}
				<div class="flex w-full min-w-0 flex-col gap-2 rounded-lg border border-warning/50 bg-warning/10 p-3">
					<div class="font-semibold text-warning">Trust-on-First-Use (TOFU) Fingerprint Confirmation</div>
					<p class="min-w-0 [overflow-wrap:anywhere]">
						Coordinator <span class="font-mono">{pendingTofu.name}</span> presented Ed25519 fingerprint:
						<code class="block mt-1 rounded bg-base-200 px-2 py-1 font-mono text-[11px] [overflow-wrap:anywhere]">{pendingTofu.fingerprint}</code>
					</p>
					<p class="text-base-content/75">
						Trust-on-first-use pins the key seen on this first connection. Compare it against <code>locaility coordinator identity</code> on the coordinator machine for out-of-band verification.
					</p>
					<div class="flex flex-wrap gap-2">
						<button
							type="button"
							data-testid="coordinator-confirm-tofu"
							class="btn btn-primary btn-xs"
							disabled={busyAction}
							onclick={() =>
								pendingTofu &&
								selectTarget(pendingTofu.target, {
									fingerprint: pendingTofu.fingerprint,
									confirmTofu: true
								})}
						>
							Trust &amp; Pin Fingerprint
						</button>
						<button
							type="button"
							class="btn btn-ghost btn-xs"
							onclick={() => (pendingTofu = null)}
						>
							Cancel
						</button>
					</div>
				</div>
			{/if}

			<div class="grid w-full min-w-0 grid-cols-1 gap-3 lg:grid-cols-2">
				<div class="flex min-w-0 flex-col gap-2 rounded-lg border border-base-300 bg-base-100 p-3">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<span class="font-semibold">Local Coordinator Advertising</span>
						<span
							class="badge h-auto py-0.5 leading-tight badge-xs whitespace-normal {adv?.advertising_active
								? 'badge-success'
								: 'badge-ghost'}"
						>
							{adv?.advertising_active ? 'mDNS active' : 'mDNS off'}
						</span>
					</div>
					<div class="min-w-0 font-mono text-[11px] text-base-content/75 [overflow-wrap:anywhere]">
						ID: {adv?.coordinator_id ?? '-'} | LAN: {adv?.lan_bind ?? '0.0.0.0:18769'}
					</div>
					<div class="min-w-0 font-mono text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
						Fingerprint: {adv?.fingerprint ?? '-'}
					</div>
					<div class="mt-1 flex flex-wrap gap-2">
						{#if adv?.advertising_active || adv?.advertise_configured}
							<button
								type="button"
								data-testid="coordinator-advertise-off"
								class="btn btn-outline btn-xs"
								disabled={busyAction}
								onclick={() => toggleAdvertise(false)}
							>
								Disable LAN Advertising
							</button>
						{:else}
							<button
								type="button"
								data-testid="coordinator-advertise-on"
								class="btn btn-outline btn-xs"
								disabled={busyAction}
								onclick={() => toggleAdvertise(true, false)}
							>
								Enable LAN Advertising
							</button>
						{/if}
					</div>
				</div>

				<div class="flex min-w-0 flex-col gap-2 rounded-lg border border-base-300 bg-base-100 p-3">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<span class="font-semibold">Active Client Target</span>
						<div class="flex flex-wrap gap-1.5">
							<button
								type="button"
								data-testid="coordinator-select-local"
								class="btn btn-xs {sel?.mode === 'local' ? 'btn-primary' : 'btn-outline'}"
								disabled={busyAction}
								onclick={() => selectTarget('local')}
							>
								Use Local
							</button>
							<button
								type="button"
								data-testid="coordinator-select-auto"
								class="btn btn-xs {sel?.mode === 'auto' ? 'btn-primary' : 'btn-outline'}"
								disabled={busyAction}
								onclick={() => selectTarget('auto')}
							>
								Auto (Nearest Healthy)
							</button>
						</div>
					</div>
					<div class="min-w-0 font-mono text-[11px] text-base-content/80 [overflow-wrap:anywhere]">
						Effective: {sel?.effective_url ?? 'http://127.0.0.1:18765'} ({sel?.effective_source ?? 'local'})
					</div>
					{#if sel?.error}
						<div class="min-w-0 text-[11px] text-error [overflow-wrap:anywhere]">{sel.error}</div>
					{/if}
					<div class="grid min-w-0 grid-cols-1 gap-2 sm:grid-cols-2">
						<input
							type="text"
							placeholder="DNS SRV domain (example.com)"
							bind:value={dnsDomain}
							class="input input-bordered input-xs min-w-0 font-mono text-xs"
						/>
						<input
							type="text"
							placeholder="IT HTTPS config URL"
							bind:value={itConfigUrl}
							class="input input-bordered input-xs min-w-0 font-mono text-xs"
						/>
					</div>
					<div class="grid min-w-0 grid-cols-1 gap-2 sm:grid-cols-[1fr_1fr_auto]">
						<input
							type="text"
							placeholder="lan://coordinator.example.local:18769"
							bind:value={manualUrl}
							class="input input-bordered input-xs min-w-0 font-mono text-xs"
						/>
						<input
							type="text"
							placeholder="sha256:<64-hex> (optional pre-pin)"
							bind:value={manualFingerprint}
							class="input input-bordered input-xs min-w-0 font-mono text-xs"
						/>
						<button
							type="button"
							data-testid="coordinator-select-manual"
							class="btn btn-secondary btn-xs"
							disabled={busyAction || !manualUrl.trim()}
							onclick={() => selectTarget(manualUrl.trim(), { fingerprint: manualFingerprint })}
						>
							Pin &amp; Select
						</button>
					</div>
				</div>
			</div>

			{#if fallbacks.length > 0 || trusted.length > 0}
				<div class="flex w-full min-w-0 flex-col gap-2 rounded-lg border border-base-300 bg-base-100 p-3">
					<div class="font-semibold">Trusted Pins &amp; Failover Order (60s Sticky Cooldown)</div>
					{#if fallbacks.length === 0}
						<div class="text-base-content/60">No fallback order configured; add trusted coordinators below.</div>
					{:else}
						<div class="flex flex-wrap gap-2">
							{#each fallbacks as fbId, idx (fbId)}
								<div class="flex min-w-0 flex-wrap items-center gap-1 rounded border border-base-300 bg-base-200/60 px-2 py-1 font-mono text-[11px] [overflow-wrap:anywhere]">
									<span>#{idx + 1} {fbId}</span>
									<button
										type="button"
										class="btn btn-ghost btn-xs px-1"
										disabled={busyAction || idx === 0}
										onclick={() => moveFallback(idx, -1)}
									>
										Up
									</button>
									<button
										type="button"
										class="btn btn-ghost btn-xs px-1"
										disabled={busyAction || idx + 1 >= fallbacks.length}
										onclick={() => moveFallback(idx, 1)}
									>
										Down
									</button>
									<button
										type="button"
										class="btn btn-ghost btn-xs px-1 text-error"
										disabled={busyAction}
										onclick={() => removeFallback(fbId)}
									>
										Remove
									</button>
								</div>
							{/each}
						</div>
					{/if}
				</div>
			{/if}

			<div class="w-full min-w-0 overflow-x-auto">
				<table class="table table-xs w-full min-w-0">
					<thead>
						<tr>
							<th>Name / ID</th>
							<th>Endpoint</th>
							<th>Source / Version</th>
							<th>Health / RTT</th>
							<th>Trust / Fingerprint</th>
							<th>Actions</th>
						</tr>
					</thead>
					<tbody>
						{#each coordinators as c (c.id)}
							<tr>
								<td class="min-w-0 [overflow-wrap:anywhere]">
									<div class="font-medium">{c.name}</div>
									<div class="font-mono text-[11px] text-base-content/60">{c.id}</div>
									{#if c.nearest_healthy}
										<span class="badge h-auto py-0.5 leading-tight badge-info badge-xs whitespace-normal">nearest-healthy</span>
									{/if}
								</td>
								<td class="min-w-0 font-mono text-[11px] [overflow-wrap:anywhere]">{c.url}</td>
								<td class="min-w-0 [overflow-wrap:anywhere]">
									<span class="badge h-auto py-0.5 leading-tight badge-outline badge-xs whitespace-normal">{c.source}</span>
									<span class="ml-1 font-mono text-[11px]">{c.version || '-'} ({c.role})</span>
								</td>
								<td class="min-w-0 [overflow-wrap:anywhere]">
									<span
										class="badge h-auto py-0.5 leading-tight badge-xs whitespace-normal {c.health === 'healthy'
											? 'badge-success'
											: c.health === 'draining'
												? 'badge-warning'
												: 'badge-error'}"
									>
										{c.health}
									</span>
									{#if c.rtt_ms !== null}
										<span class="ml-1 font-mono text-[11px] tabular-nums">{c.rtt_ms}ms</span>
									{/if}
								</td>
								<td class="min-w-0 [overflow-wrap:anywhere]">
									<span class="badge h-auto py-0.5 leading-tight badge-xs whitespace-normal {trustBadgeClass(c.trust_status)}">
										{c.trust_status}
									</span>
									{#if c.fingerprint}
										<div class="mt-0.5 font-mono text-[10px] text-base-content/65 [overflow-wrap:anywhere]">
											{c.fingerprint}
										</div>
									{/if}
								</td>
								<td class="min-w-0">
									<div class="flex flex-wrap gap-1">
										<button
											type="button"
											class="btn btn-outline btn-xs"
											disabled={busyAction || !c.protocol_compatible}
											onclick={() => selectTarget(c.is_local ? 'local' : c.id)}
										>
											Select
										</button>
										{#if !c.is_local && c.trusted && !fallbacks.includes(c.id)}
											<button
												type="button"
												class="btn btn-ghost btn-xs"
												disabled={busyAction}
												onclick={() => addFallback(c.id)}
											>
												+ Fallback
											</button>
										{/if}
										{#if !c.is_local && c.trusted}
											<button
												type="button"
												class="btn btn-ghost btn-xs text-error"
												disabled={busyAction}
												onclick={() => forgetPin(c.id)}
											>
												Forget
											</button>
										{/if}
									</div>
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		</div>
	{/if}
</CollapsibleCard>
