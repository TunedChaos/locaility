<!-- dashboard/src/lib/components/control/SystemRulesServicesPanel.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { apiGet, apiPost } from '$lib/api/client';
	import ServicesDoctorSection, {
		type DoctorCheckRow,
		type ServiceUnitStatus
	} from '$lib/components/control/ServicesDoctorSection.svelte';
	import WebhooksControlCard from '$lib/components/control/WebhooksControlCard.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { isHostForbiddenError } from '$lib/utils/control_helpers';

	interface SystemSnapshot {
		rules?: {
			platforms?: Array<{ id: string; name: string; detected: boolean; target: string; format: string }>;
			drift?: { checked?: string[]; stale?: string[]; clean?: boolean; error?: string };
		};
		hooks?: Array<{
			platform: string;
			detected: boolean;
			check?: { status?: string; path?: string; error?: string };
		}>;
		harnesses?: {
			active?: string | null;
			detected?: Array<{ id: string; installed: boolean; binary?: string | null }>;
		};
		services?: {
			scope?: string;
			linger?: string;
			units?: ServiceUnitStatus[];
			error?: string;
		};
		doctor?: {
			status?: string;
			checks?: DoctorCheckRow[];
		};
	}

	let snapshot = $state<SystemSnapshot | null>(null);
	let loading = $state(false);
	let busy = $state(false);
	let hostForbidden = $state(false);
	let selectedHarness = $state('');
	let actionResult = $state<{ title: string; isError: boolean; payload: unknown } | null>(null);

	const globalLocks = $derived(gatewayStore.control.locks.filter((l) => l.scope === 'global'));
	const platformRows = $derived.by(() => {
		const stale = new Set(snapshot?.rules?.drift?.stale ?? []);
		return (snapshot?.rules?.platforms ?? []).map((p) => ({
			...p,
			isStale: stale.has(p.id)
		}));
	});

	async function loadSystem(): Promise<void> {
		loading = true;
		const res = await apiGet<SystemSnapshot>('/admin/control/system');
		loading = false;
		if (res.ok) {
			hostForbidden = false;
			snapshot = res.data;
			if (!selectedHarness) {
				selectedHarness =
					res.data.harnesses?.active ??
					res.data.harnesses?.detected?.find((h) => h.installed)?.id ??
					res.data.harnesses?.detected?.[0]?.id ??
					'';
			}
		} else if (isHostForbiddenError(res)) {
			hostForbidden = true;
		} else {
			actionResult = { title: 'System snapshot failed', isError: true, payload: res.message };
		}
	}

	async function runSystemAction(
		title: string,
		body: Record<string, unknown>,
		refreshAfter = true
	): Promise<void> {
		busy = true;
		const res = await apiPost<Record<string, unknown>>('/admin/control/system', body);
		busy = false;
		if (res.ok) {
			hostForbidden = false;
			actionResult = { title, isError: false, payload: res.data };
			if (refreshAfter && body.dry_run === false) {
				await Promise.all([loadSystem(), gatewayStore.refreshCore()]);
			}
		} else {
			if (isHostForbiddenError(res)) hostForbidden = true;
			actionResult = { title, isError: true, payload: res.message };
		}
	}

	onMount(() => {
		void loadSystem();
	});
</script>

<div class="flex min-w-0 flex-col gap-4 text-xs">
	<WebhooksControlCard />

	{#if hostForbidden}
		<div role="alert" class="rounded-xl border border-warning/50 bg-warning/15 p-4 text-xs text-warning">
			<div class="mb-1 font-semibold">Host Privilege Guard Active (403 control_host_forbidden)</div>
			<p class="text-base-content/80">
				Host OS background services, agent rule file installation, lifecycle hooks, and local doctor inspection require either loopback client access (127.0.0.1 / ::1) or a valid admin bearer token in the header.
			</p>
		</div>
	{:else}
		{#if actionResult}
			<div class="rounded-lg border p-3 {actionResult.isError ? 'border-error/45 bg-error/15 text-error' : 'border-info/40 bg-base-100 text-base-content'}">
				<div class="mb-1 flex items-center justify-between">
					<span class="font-semibold {actionResult.isError ? 'text-error' : 'text-info'}">{actionResult.title}</span>
					<button type="button" class="btn btn-ghost btn-xs" onclick={() => (actionResult = null)}>Dismiss</button>
				</div>
				{#if typeof actionResult.payload === 'string'}
					<div>{actionResult.payload}</div>
				{:else}
					<pre class="m-0 max-h-48 overflow-auto font-mono text-[11px] whitespace-pre-wrap">{JSON.stringify(actionResult.payload, null, 2)}</pre>
				{/if}
			</div>
		{/if}

		<ServicesDoctorSection
			linger={snapshot?.services?.linger ?? 'unknown'}
			units={snapshot?.services?.units ?? []}
			doctorStatus={snapshot?.doctor?.status ?? (loading ? 'checking...' : 'idle')}
			doctorChecks={snapshot?.doctor?.checks ?? []}
			{globalLocks}
			{loading}
			{busy}
			onRunAction={(title, body) => void runSystemAction(title, body)}
			onRerunDoctor={() => void loadSystem()}
		/>

		<CollapsibleCard
			id="ctrl-sys-rules-hooks"
			title="Agent Rules, Lifecycle Hooks &amp; Coding Harnesses"
			countBadge={snapshot?.rules?.drift?.clean ? 'rules clean' : 'drift check'}
		>
			{#snippet headerActions()}
				<button type="button" disabled={busy} class="btn btn-outline btn-xs" onclick={() => void runSystemAction('Audit Agent Rules', { action: 'rules_audit', dry_run: true }, false)}>
					Audit Rules
				</button>
				<button type="button" disabled={busy} class="btn btn-outline btn-xs" onclick={() => void runSystemAction('Dry-Run Rules Sync', { action: 'rules_install', dry_run: true }, false)}>
					Dry-Run Rules
				</button>
				<button type="button" disabled={busy} class="btn btn-primary btn-xs" onclick={() => void runSystemAction('Sync Agent Rules', { action: 'rules_install', dry_run: false })}>
					Sync Rules
				</button>
			{/snippet}

			<div class="grid grid-cols-1 gap-4 lg:grid-cols-2">
				<div class="overflow-x-auto rounded-lg border border-base-300 bg-base-100">
					<table class="table table-xs w-full">
						<thead><tr><th>rule platform</th><th>detected</th><th>drift</th><th>target</th></tr></thead>
						<tbody>
							{#each platformRows as p (p.id)}
								<tr>
									<td class="font-medium">{p.name} <span class="font-mono text-base-content/55">({p.id})</span></td>
									<td>{p.detected ? 'yes' : 'no'}</td>
									<td>
										<span class="badge badge-xs border font-mono {p.isStale ? 'border-warning/45 bg-warning/15 text-warning' : 'border-success/40 bg-success/15 text-success'}">
											{p.isStale ? 'stale' : 'clean'}
										</span>
									</td>
									<td class="font-mono text-[11px] break-all text-base-content/65">{p.target}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>

				<div class="flex flex-col gap-3">
					<div class="rounded-lg border border-base-300 bg-base-100 p-3">
						<div class="mb-2 font-semibold text-base-content">Lifecycle Hooks (claude, antigravity, cursor)</div>
						<div class="flex flex-col gap-2">
							{#each snapshot?.hooks ?? [] as h (h.platform)}
								<div class="flex flex-wrap items-center justify-between gap-2 border-b border-base-300/60 pb-1.5 last:border-b-0 last:pb-0">
									<div class="flex items-center gap-1.5">
										<span class="font-mono font-medium">{h.platform}</span>
										<span class="badge badge-ghost badge-xs font-mono">{h.check?.status ?? (h.detected ? 'detected' : 'not_detected')}</span>
									</div>
									<div class="flex items-center gap-1">
										<button type="button" disabled={busy} class="btn btn-outline btn-xs" onclick={() => void runSystemAction(`Check ${h.platform} hooks`, { action: 'hooks_install', platform: h.platform, dry_run: true }, false)}>
											Check
										</button>
										<button type="button" disabled={busy} class="btn btn-primary btn-xs" onclick={() => void runSystemAction(`Install ${h.platform} hooks`, { action: 'hooks_install', platform: h.platform, dry_run: false })}>
											Install
										</button>
									</div>
								</div>
							{/each}
						</div>
					</div>

					<div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-3">
						<div class="flex flex-col gap-0.5">
							<span class="font-semibold text-base-content">Coding Harness &amp; Model Sync</span>
							<span class="font-mono text-[11px] text-base-content/60">active: {snapshot?.harnesses?.active ?? 'unset'}</span>
						</div>
						<div class="flex flex-wrap items-center gap-1.5">
							<select aria-label="Select coding harness" bind:value={selectedHarness} class="select select-bordered select-xs font-mono text-xs">
								{#each snapshot?.harnesses?.detected ?? [] as h (h.id)}
									<option value={h.id}>{h.id}{h.installed ? ' (installed)' : ''}</option>
								{/each}
							</select>
							<button type="button" disabled={busy || !selectedHarness} class="btn btn-outline btn-xs" onclick={() => void runSystemAction(`Dry-Run harness ${selectedHarness}`, { action: 'harness_select', harness: selectedHarness, dry_run: true }, false)}>
								Dry-Run
							</button>
							<button type="button" disabled={busy || !selectedHarness} class="btn btn-primary btn-xs" onclick={() => void runSystemAction(`Select harness ${selectedHarness}`, { action: 'harness_select', harness: selectedHarness, dry_run: false })}>
								Select
							</button>
							<button type="button" disabled={busy || !selectedHarness} class="btn btn-outline btn-xs" onclick={() => void runSystemAction(`Sync models to ${selectedHarness}`, { action: 'harness_sync_models', harness: selectedHarness, dry_run: false })}>
								Sync Models
							</button>
						</div>
					</div>
				</div>
			</div>
		</CollapsibleCard>
	{/if}
</div>
