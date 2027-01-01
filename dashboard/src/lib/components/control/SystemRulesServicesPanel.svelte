<!-- dashboard/src/lib/components/control/SystemRulesServicesPanel.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { apiGet, apiPost } from '$lib/api/client';
	import HarnessControlCard, {
		type HarnessesSnapshot
	} from '$lib/components/control/HarnessControlCard.svelte';
	import CompanionBridgesCard, {
		type CompanionBridgeRow
	} from '$lib/components/control/CompanionBridgesCard.svelte';
	import SecretsVaultCard from '$lib/components/control/SecretsVaultCard.svelte';
	import HooksMcpControlCard, {
		type HooksMcpAuditReport,
		type PlatformCheckRow
	} from '$lib/components/control/HooksMcpControlCard.svelte';
	import ServicesDoctorSection, {
		type DoctorCheckRow,
		type ServiceUnitStatus
	} from '$lib/components/control/ServicesDoctorSection.svelte';
	import WebhooksControlCard from '$lib/components/control/WebhooksControlCard.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import {
		controlApiPathsForTarget,
		isHostForbiddenError
	} from '$lib/utils/control_helpers';

	interface SystemSnapshot {
		rules?: {
			platforms?: Array<{ id: string; name: string; detected: boolean; target: string; format: string }>;
			drift?: { checked?: string[]; stale?: string[]; clean?: boolean; error?: string };
		};
		hooks?: PlatformCheckRow[];
		mcp_clients?: PlatformCheckRow[];
		hooks_mcp_audit?: HooksMcpAuditReport;
		companion_bridges?: CompanionBridgeRow[];
		harnesses?: HarnessesSnapshot;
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
	let actionResult = $state<{ title: string; isError: boolean; payload: unknown } | null>(null);

	const globalLocks = $derived(
		controlStore.isRemoteTarget
			? controlStore.activeLocks
			: gatewayStore.control.locks.filter((l) => l.scope === 'global')
	);
	const platformRows = $derived.by(() => {
		const stale = new Set(snapshot?.rules?.drift?.stale ?? []);
		return (snapshot?.rules?.platforms ?? []).map((p) => ({
			...p,
			isStale: stale.has(p.id)
		}));
	});

	async function loadSystem(forNode = controlStore.targetNode): Promise<void> {
		const sysPath = controlApiPathsForTarget(forNode).system;
		loading = true;
		const res = await apiGet<SystemSnapshot>(sysPath);
		loading = false;
		if (forNode !== controlStore.targetNode) return;
		if (res.ok) {
			hostForbidden = false;
			snapshot = res.data;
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

	let lastLoadedNode = '';
	$effect(() => {
		const target = controlStore.targetNode;
		if (target !== lastLoadedNode) {
			lastLoadedNode = target;
			snapshot = null;
			actionResult = null;
			void loadSystem(target);
		}
	});

	onMount(() => {
		if (!lastLoadedNode) {
			lastLoadedNode = controlStore.targetNode;
			void loadSystem(lastLoadedNode);
		}
	});
</script>

<div class="flex min-w-0 flex-col gap-4 text-xs">
	{#if !controlStore.isRemoteTarget}
		<WebhooksControlCard />
	{/if}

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
					<div class="[overflow-wrap:anywhere]">{actionResult.payload}</div>
				{:else}
					<pre class="m-0 max-h-48 overflow-auto font-mono text-[11px] whitespace-pre-wrap [overflow-wrap:anywhere]">{JSON.stringify(actionResult.payload, null, 2)}</pre>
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
			busy={busy || controlStore.submitting}
			remoteWorkerName={controlStore.isRemoteTarget ? controlStore.targetNode : null}
			hasSshTarget={Boolean(controlStore.serverState?.node_meta?.has_ssh_target)}
			onRunAction={(title, body) => void runSystemAction(title, body)}
			onRerunDoctor={() => void loadSystem(controlStore.targetNode)}
			onRestartRemoteWorker={(mode) => void controlStore.restartRemoteService(mode)}
		/>

		{#if !controlStore.isRemoteTarget}
			<HooksMcpControlCard
				hooks={snapshot?.hooks ?? []}
				mcpClients={snapshot?.mcp_clients ?? []}
				audit={snapshot?.hooks_mcp_audit ?? null}
				companionBridgeCount={(snapshot?.companion_bridges ?? []).length}
				{busy}
				onRunAction={(title, body, refreshAfter = true) =>
					void runSystemAction(title, body, refreshAfter)}
			/>

			<CompanionBridgesCard
				bridges={snapshot?.companion_bridges ?? []}
				mcpHarnesses={(snapshot?.harnesses?.catalog ?? [])
					.filter((h) => h.capabilities?.mcp)
					.map((h) => ({ id: h.id, name: h.name, installed: h.installed }))}
				{busy}
				onRunAction={(title, body, refreshAfter = true) =>
					void runSystemAction(title, body, refreshAfter)}
			/>

			<HarnessControlCard
				harnesses={snapshot?.harnesses ?? null}
				{busy}
				onRunAction={(title, body, refreshAfter = true) =>
					void runSystemAction(title, body, refreshAfter)}
				onRefresh={() => void Promise.all([loadSystem(), gatewayStore.refreshCore()])}
			/>

			<SecretsVaultCard
				secrets={snapshot?.harnesses?.secrets ?? null}
				onChanged={() => void loadSystem()}
			/>

			<CollapsibleCard
				id="ctrl-sys-rules-hooks"
				title="Agent Platform Rules (33 Targets)"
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

				<div class="overflow-x-auto rounded-lg border border-base-300 bg-base-100">
					<table class="table table-xs w-full">
						<thead><tr><th>rule platform</th><th>detected</th><th>drift</th><th>target</th></tr></thead>
						<tbody>
							{#each platformRows as p (p.id)}
								<tr>
									<td class="font-medium [overflow-wrap:anywhere]">{p.name} <span class="font-mono text-base-content/55">({p.id})</span></td>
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
			</CollapsibleCard>
		{/if}
	{/if}
</div>
