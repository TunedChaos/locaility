<!-- dashboard/src/lib/components/nodes/NodeCard.svelte -->
<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { apiPost } from '$lib/api/client';
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import UuidCopyPill from '$lib/components/shell/UuidCopyPill.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { HostNodeSummary, WorkerNodeEntry } from '$lib/types/gateway';
	import { cleanVersion, fmtFixed } from '$lib/utils/format';
	import {
		posteriorMeanPct,
		shortFingerprint,
		type TierScorecardSummary
	} from '$lib/utils/scorecard_helpers';
	import { formatActiveNodeShardLabel } from '$lib/utils/sharding_helpers';
	import {
		dedupeSlots,
		formatHardwareSummary,
		locksForNode,
		summarizeCpuSimd,
		summarizeStorageVolumes
	} from '$lib/utils/view_helpers';

	let {
		kind,
		host = null,
		worker = null,
		hostVersion = '',
		onEditWorker,
		onStatusMessage
	}: {
		kind: 'host' | 'worker';
		host?: HostNodeSummary | null;
		worker?: WorkerNodeEntry | null;
		hostVersion?: string;
		onEditWorker?: (worker: WorkerNodeEntry) => void;
		onStatusMessage?: (msg: string, isError?: boolean) => void;
	} = $props();

	let pendingOp = $state<'remove' | 'revoke' | 'rotate_token' | 'update' | null>(null);
	let purgeRemote = $state(false);
	let fromSource = $state(false);
	let revokeInFlight = $state<'cancel' | 'drain'>('cancel');
	let revokeReason = $state('');
	let busy = $state(false);

	const name = $derived(kind === 'host' ? host?.name || 'local' : worker?.name || 'worker');
	const nodeUuid = $derived((kind === 'host' ? host?.uuid : worker?.uuid) || '');
	const rawState = $derived(kind === 'host' ? host?.state || 'healthy' : worker?.state || 'healthy');
	const isDown = $derived(rawState === 'down');
	const nodeVer = $derived(cleanVersion(kind === 'host' ? host?.version : worker?.version));
	const cleanHostVer = $derived(cleanVersion(hostVersion));
	const versionSkew = $derived(
		Boolean(kind === 'worker' && nodeVer && cleanHostVer && nodeVer !== cleanHostVer)
	);
	const slots = $derived(dedupeSlots(kind === 'host' ? host?.slots : worker?.slots));
	const models = $derived(kind === 'host' ? (host?.models ?? []) : (worker?.models ?? []));
	const hw = $derived(formatHardwareSummary(kind === 'host' ? host?.hardware : worker?.hardware));
	const simdChips = $derived(
		summarizeCpuSimd(kind === 'host' ? host?.cpu_caps : worker?.cpu_caps)
	);
	const storageChips = $derived(
		summarizeStorageVolumes(kind === 'host' ? host?.storage : worker?.storage)
	);
	const driveLeases = $derived(
		kind === 'host' ? Object.entries(host?.active_drive_leases ?? {}) : []
	);
	const activeShards = $derived(
		(kind === 'host' ? host?.active_shards : worker?.active_shards) ?? []
	);
	const tierSlotSummary = $derived.by(() => {
		const src = kind === 'host' ? host : worker;
		if (!src) return '';
		const parts: string[] = [];
		if ((src.gpu_slots ?? 0) > 0) parts.push(`${src.gpu_slots} GPU`);
		if ((src.hybrid_slots ?? 0) > 0) parts.push(`${src.hybrid_slots} Hybrid`);
		if ((src.cpu_slots ?? 0) > 0) parts.push(`${src.cpu_slots} CPU`);
		if ((src.nvme_slots ?? 0) > 0) parts.push(`${src.nvme_slots} NVMe`);
		return parts.length > 1 || (src.hybrid_slots ?? 0) > 0 || (src.nvme_slots ?? 0) > 0
			? parts.join(' + ')
			: '';
	});
	const memGib = $derived(kind === 'host' ? (host?.memory_gib ?? 0) : (worker?.memory_gib ?? 0));
	const inFlight = $derived(kind === 'host' ? (host?.in_flight ?? 0) : (worker?.in_flight ?? 0));
	const maxConcurrency = $derived(
		kind === 'host' ? (host?.max_concurrency ?? 0) : (worker?.max_concurrency ?? 0)
	);
	const nodeUrl = $derived(kind === 'host' ? host?.url || '' : worker?.url || '');

	const nodeEnergySlice = $derived.by(() => {
		const fromEnergyNodes = gatewayStore.energy?.nodes?.find(
			(e) => (e.node || e.name) === name
		);
		const en = kind === 'host' ? host?.energy : worker?.energy;
		if (kind === 'host') {
			const wallW =
				en?.wall_w ??
				host?.wall_w ??
				fromEnergyNodes?.wall_w ??
				fromEnergyNodes?.latest?.wall_w ??
				gatewayStore.energy?.latest?.wall_w ??
				gatewayStore.energy?.ups?.reading?.wall_w ??
				null;
			const totalW =
				en?.total_w ??
				fromEnergyNodes?.total_w ??
				gatewayStore.energy?.latest?.total_w ??
				null;
			const upsState =
				en?.ups_state ??
				host?.ups?.state ??
				host?.ups_state ??
				fromEnergyNodes?.ups_state ??
				fromEnergyNodes?.ups?.reading?.state ??
				(gatewayStore.energy?.ups?.enabled
					? (gatewayStore.energy?.ups?.reading?.state ?? null)
					: null);
			const batteryPct =
				en?.battery_pct ??
				host?.ups?.battery_pct ??
				fromEnergyNodes?.battery_pct ??
				(gatewayStore.energy?.ups?.enabled
					? (gatewayStore.energy?.ups?.reading?.battery_pct ?? null)
					: null);
			const onBattery = Boolean(
				en?.on_battery_active ||
					host?.ups?.on_battery_active ||
					gatewayStore.energy?.ups?.on_battery_active
			);
			return { wallW, totalW, upsState, batteryPct, onBattery };
		}
		return {
			wallW:
				en?.wall_w ??
				worker?.wall_w ??
				worker?.ups?.wall_w ??
				fromEnergyNodes?.wall_w ??
				fromEnergyNodes?.latest?.wall_w ??
				fromEnergyNodes?.ups?.reading?.wall_w ??
				null,
			totalW: en?.total_w ?? fromEnergyNodes?.total_w ?? null,
			upsState:
				en?.ups_state ??
				worker?.ups?.state ??
				worker?.ups_state ??
				fromEnergyNodes?.ups_state ??
				fromEnergyNodes?.ups?.reading?.state ??
				null,
			batteryPct:
				en?.battery_pct ??
				worker?.ups?.battery_pct ??
				fromEnergyNodes?.battery_pct ??
				fromEnergyNodes?.ups?.reading?.battery_pct ??
				null,
			onBattery: Boolean(en?.on_battery_active || worker?.ups?.on_battery_active)
		};
	});

	const activeNodeLocks = $derived(
		kind === 'worker' ? locksForNode(name, gatewayStore.control.locks) : []
	);
	const weightVal = $derived(worker?.weight ?? 1);
	const priorityVal = $derived(worker?.priority ?? 0);
	const fails = $derived(worker?.consecutive_failures ?? 0);

	const fullFp = $derived(
		(kind === 'host' ? host?.hardware_fingerprint : worker?.hardware_fingerprint) || ''
	);
	const shortFp = $derived(shortFingerprint(fullFp));
	const topTierSummaries = $derived.by((): TierScorecardSummary[] => {
		const summaries = kind === 'host' ? host?.scorecard_summaries : worker?.scorecard_summaries;
		if (!summaries || summaries.length === 0) return [];
		const out: TierScorecardSummary[] = [];
		for (const tier of ['large', 'medium', 'small']) {
			const sc = summaries.find((s) => s.task_tier === tier);
			if (sc) out.push(sc);
		}
		return out;
	});

	async function runWorkerAction(
		action: 'edit' | 'remove' | 'rotate_token' | 'update',
		mode: 'immediate' | 'stage_when_idle' = 'immediate',
		extra: Record<string, unknown> = {}
	): Promise<void> {
		if (!worker || busy) return;
		busy = true;
		const res = await apiPost<{ staged?: { id: string } }>('/admin/control/nodes', {
			action,
			name: worker.name,
			dry_run: false,
			mode,
			...extra
		});
		busy = false;
		pendingOp = null;
		if (res.ok) {
			onStatusMessage?.(
				res.data?.staged
					? `Staged ${action} on ${worker.name} for idle window.`
					: `Completed ${action} on ${worker.name}.`,
				false
			);
			await Promise.all([gatewayStore.refreshCore(), controlStore.loadState()]);
		} else {
			onStatusMessage?.(res.message, true);
		}
	}

	function toggleEnabled(mode: 'immediate' | 'stage_when_idle'): void {
		if (!worker) return;
		void runWorkerAction('edit', mode, { enabled: worker.enabled === false });
	}

	function confirmOpArgs(): Record<string, unknown> {
		if (pendingOp === 'remove') return { purge_remote: purgeRemote };
		if (pendingOp === 'update') return { from_source: fromSource };
		return {};
	}

	async function runRevokePairedWorker(): Promise<void> {
		if (!worker || busy) return;
		busy = true;
		const res = await apiPost<{ node?: { cancelled_requests?: number; in_flight_policy?: string } }>(
			`/admin/nodes/pairing/${encodeURIComponent(worker.name)}/revoke`,
			{
				in_flight: revokeInFlight,
				reason: revokeReason.trim() || undefined
			}
		);
		busy = false;
		pendingOp = null;
		if (res.ok) {
			const cancelled = res.data?.node?.cancelled_requests ?? 0;
			revokeReason = '';
			onStatusMessage?.(
				`Revoked paired worker '${worker.name}' (${revokeInFlight}; cancelled ${cancelled} active request(s)).`,
				false
			);
			await Promise.all([gatewayStore.refreshCore(), controlStore.loadState()]);
		} else {
			onStatusMessage?.(res.message, true);
		}
	}
</script>

<div
	class="node-item flex min-w-0 flex-col gap-2 rounded-lg border p-3 text-xs {kind === 'host'
		? 'node-host border-base-300 bg-base-100/85'
		: isDown
			? 'node-worker node-down border-error/50 bg-error/10'
			: 'node-worker border-base-300 bg-base-100/85'}"
>
	<div class="node-top flex min-w-0 flex-wrap items-center gap-2">
		<span
			class="pill badge badge-sm font-mono text-[11px] {isDown
				? 'down border-error/45 bg-error/15 text-error'
				: 'ready border-success/45 bg-success/15 text-success'}"
		>
			{isDown ? 'down' : 'ready'}
		</span>
		<strong class="font-mono text-xs font-semibold text-base-content">{name}</strong>
		<span
			class="pill badge badge-sm font-mono text-[11px] {kind === 'host'
				? 'host border-info/40 bg-info/15 text-info'
				: 'worker border-secondary/40 bg-secondary/15 text-secondary'}"
		>
			{kind}
		</span>

		{#if nodeVer}
			<span
				class="pill badge badge-sm node-ver font-mono text-[11px] {versionSkew
					? 'warn border-warning/45 bg-warning/15 font-semibold text-warning'
					: 'empty border-base-300 bg-base-200 text-base-content/70'}"
				title={versionSkew ? `version mismatch (host v${cleanHostVer})` : 'LocAIlity version'}
			>
				v{nodeVer}
			</span>
		{/if}

		{#if kind === 'worker' && worker?.enabled === false}
			<span class="pill empty badge badge-sm border-base-300 bg-base-200 font-mono text-[11px] text-base-content/60">
				disabled
			</span>
		{/if}
		{#if nodeUrl}
			<span class="node-url min-w-0 font-mono text-[11px] break-all text-base-content/60">{nodeUrl}</span>
		{/if}
		{#if nodeEnergySlice.wallW != null}
			<span class="pill badge badge-sm border-accent/35 bg-accent/10 font-mono text-[11px] text-accent tabular-nums">
				wall {fmtFixed(nodeEnergySlice.wallW, 0, ' W')}
			</span>
		{:else if nodeEnergySlice.totalW != null}
			<span class="pill badge badge-sm border-base-300 bg-base-200 font-mono text-[11px] text-base-content/75 tabular-nums">
				pwr {fmtFixed(nodeEnergySlice.totalW, 0, ' W')}
			</span>
		{/if}
		{#if nodeEnergySlice.upsState}
			<span
				class="pill badge badge-sm font-mono text-[11px] tabular-nums {nodeEnergySlice.upsState ===
					'OB' || nodeEnergySlice.onBattery
					? 'down border-error/45 bg-error/15 font-semibold text-error'
					: 'ready border-success/40 bg-success/15 text-success'}"
			>
				UPS {nodeEnergySlice.upsState}{nodeEnergySlice.batteryPct != null
					? ` ${Math.round(nodeEnergySlice.batteryPct)}%`
					: ''}
			</span>
		{/if}

		<div class="ml-auto flex flex-wrap items-center gap-1.5">
			{#if kind === 'worker' && activeNodeLocks.length > 0}
				<LockBadge locks={activeNodeLocks} compact={true} />
			{/if}
			<button
				type="button"
				data-live-node={kind === 'host' ? 'local' : name}
				class="head-action node-live-jump btn btn-outline btn-xs text-xs"
				onclick={() => gatewayStore.selectLiveNodeAndNavigate(kind === 'host' ? 'local' : name)}
			>
				Live feed
			</button>

			{#if kind === 'worker' && worker}
				<button
					type="button"
					data-testid="configure-node-{worker.name}"
					class="btn btn-outline btn-primary btn-xs"
					onclick={() =>
						void goto(
							`${resolve('/control')}?node=${encodeURIComponent(worker.name)}&tab=models`
						)}
				>
					Configure Node
				</button>
				{#if worker.enabled === false}
					<button type="button" disabled={busy} class="btn btn-outline btn-success btn-xs" onclick={() => toggleEnabled('immediate')}>Enable</button>
				{:else if activeNodeLocks.length > 0}
					<button type="button" disabled={busy} class="btn btn-outline btn-warning btn-xs" onclick={() => toggleEnabled('stage_when_idle')}>Stage Drain</button>
				{:else}
					<button type="button" disabled={busy} class="btn btn-outline btn-xs" onclick={() => toggleEnabled('immediate')}>Drain</button>
				{/if}
				<button type="button" disabled={busy} class="btn btn-ghost btn-xs" onclick={() => onEditWorker?.(worker)}>Edit</button>
				<button type="button" disabled={busy} class="btn btn-ghost btn-xs" onclick={() => (pendingOp = pendingOp === 'rotate_token' ? null : 'rotate_token')}>Rotate Token</button>
				<button type="button" disabled={busy} class="btn btn-ghost btn-xs" onclick={() => (pendingOp = pendingOp === 'update' ? null : 'update')}>Update</button>
				{#if worker.source === 'paired'}
					<button
						type="button"
						disabled={busy}
						data-testid="revoke-paired-node-{worker.name}"
						class="btn btn-ghost btn-xs text-error"
						onclick={() => (pendingOp = pendingOp === 'revoke' ? null : 'revoke')}
					>
						Revoke
					</button>
				{:else}
					<button type="button" disabled={busy} class="btn btn-ghost btn-xs text-error" onclick={() => (pendingOp = pendingOp === 'remove' ? null : 'remove')}>Remove</button>
				{/if}
			{/if}
		</div>
	</div>

	<div class="node-metrics flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
		<span class="node-metric font-mono text-xs tabular-nums">{memGib} GiB, {inFlight}/{maxConcurrency} active</span>
		{#if slots.length > 0}
			<span class="node-metric min-w-0 [overflow-wrap:anywhere] text-base-content/65">
				slots: {slots.join(', ')}{tierSlotSummary ? ` (${tierSlotSummary})` : ''}
			</span>
		{/if}
		{#if hw.text}
			<span class="node-metric inline-flex flex-wrap items-center gap-1.5 text-base-content/65">
				<span>hw: {hw.text}</span>
				{#if hw.unverified}
					<span class="pill warn badge badge-xs border-warning/45 bg-warning/15 text-warning">unverified</span>
				{/if}
			</span>
		{/if}
		<span class="node-metric {models.length > 0 ? 'text-base-content/65' : 'text-base-content/50'}">
			{models.length > 0 ? `models: ${models.join(', ')}` : 'idle'}
		</span>
		{#if nodeUuid}
			<UuidCopyPill
				uuid={nodeUuid}
				mode="full"
				label="uuid"
				testId={`node-uuid-${name}`}
			/>
		{/if}
	</div>

	<div class="node-meta node-badges flex min-w-0 flex-wrap items-center gap-1.5">
		{#if kind === 'host'}
			<span
				class="pill badge badge-sm font-mono text-[11px] {host?.admin_auth
					? 'ready border-success/40 bg-success/15 text-success'
					: 'empty border-base-300 bg-base-200 text-base-content/65'}"
			>
				{host?.admin_auth ? 'admin auth' : 'open (localhost)'}
			</span>
			{#if host?.discovery_mode}
				<span class="pill sec badge badge-sm border-accent/40 bg-accent/15 font-mono text-[11px] text-accent">
					discovery: {host.discovery_mode}
				</span>
			{/if}
		{:else if worker}
			<span
				class="pill badge badge-sm font-mono text-[11px] {worker.transport === 'https' ||
				worker.transport === 'lan-aead'
					? 'ready border-success/40 bg-success/15 text-success'
					: worker.transport === 'http'
						? 'warn border-warning/45 bg-warning/15 text-warning'
						: 'empty border-base-300 bg-base-200 text-base-content/65'}"
			>
				{worker.transport || 'unknown'}
			</span>
			{#if worker.ca_verified}
				<span class="pill sec badge badge-sm border-accent/40 bg-accent/15 font-mono text-[11px] text-accent">
					{worker.transport === 'lan-aead' ? 'AEAD' : 'CA'}
				</span>
			{/if}
			{#if worker.signed}
				<span class="pill sec badge badge-sm border-accent/40 bg-accent/15 font-mono text-[11px] text-accent">signed</span>
			{:else}
				<span class="text-[11px] text-base-content/55">unsigned</span>
			{/if}
			{#if worker.identity_pinned}
				<span class="pill sec badge badge-sm border-accent/40 bg-accent/15 font-mono text-[11px] text-accent">pinned</span>
			{/if}
			<span
				class="pill badge badge-sm font-mono text-[11px] {worker.source === 'paired'
					? 'border-primary/45 bg-primary/15 text-primary'
					: worker.source === 'discovered'
						? 'ready border-success/40 bg-success/15 text-success'
						: 'empty border-base-300 bg-base-200 text-base-content/65'}"
			>
				{worker.source || 'static'}
			</span>
			{#each worker.tags ?? [] as tag (tag)}
				<span class="pill empty badge badge-sm border-base-300 bg-base-200 font-mono text-[11px] text-base-content/75">{tag}</span>
			{/each}
			{#if weightVal !== 1 || priorityVal !== 0}
				<span class="font-mono text-[11px] text-base-content/60">w{weightVal} p{priorityVal}</span>
			{/if}
			{#if fails > 0 || isDown}
				<span class="err node-err font-mono text-[11px] break-words text-error">
					{fails} failure(s){worker.last_error ? `: ${worker.last_error}` : ''}
				</span>
			{/if}
		{/if}
		{#if shortFp}
			<span
				data-testid="node-hw-fp"
				title={`Hardware fingerprint: ${fullFp}`}
				class="pill empty badge badge-sm border-base-300 bg-base-200 font-mono text-[11px] text-base-content/75"
			>
				{shortFp}
			</span>
		{/if}
		{#each simdChips as chip (chip)}
			<span
				data-testid="node-simd-chip"
				class="pill badge badge-sm whitespace-normal [overflow-wrap:anywhere] border-info/35 bg-info/10 font-mono text-[11px] text-info"
			>
				{chip}
			</span>
		{/each}
		{#each storageChips as vol (vol.key)}
			<span
				data-testid="node-storage-chip"
				class="pill badge badge-sm whitespace-normal [overflow-wrap:anywhere] font-mono text-[11px] {vol.isSlow
					? 'border-warning/45 bg-warning/15 text-warning'
					: 'border-secondary/40 bg-secondary/12 text-secondary'}"
			>
				{vol.label}
			</span>
		{/each}
		{#each driveLeases as [driveId, holder] (driveId)}
			<span
				data-testid="node-drive-lease"
				class="pill badge badge-sm whitespace-normal [overflow-wrap:anywhere] border-warning/50 bg-warning/15 font-mono text-[11px] font-semibold text-warning"
			>
				IO lane {driveId}: {holder}
			</span>
		{/each}
		{#each activeShards as sh (`${sh.slot}:${sh.model}`)}
			<span
				data-testid="node-active-shard"
				class="pill badge badge-sm h-auto max-w-full py-0.5 whitespace-normal [overflow-wrap:anywhere] border-primary/45 bg-primary/15 font-mono text-[11px] text-primary"
			>
				{formatActiveNodeShardLabel(sh)}
			</span>
		{/each}
		{#each topTierSummaries as sc (sc.task_tier)}
			<span
				data-testid="node-tier-scorecard"
				class="pill sec badge badge-sm max-w-full break-words border-accent/40 bg-accent/15 font-mono text-[11px] text-accent"
			>
				{sc.task_tier}: {sc.model_id} {posteriorMeanPct(sc.alpha, sc.beta)}%
			</span>
		{/each}
	</div>

	{#if kind === 'worker' && worker && pendingOp}
		<div class="mt-1 flex min-w-0 flex-wrap items-center gap-2 rounded-md border border-warning/40 bg-warning/10 px-3 py-2 text-xs [overflow-wrap:anywhere]" role="alert">
			{#if pendingOp === 'revoke'}
				<span class="min-w-0 font-medium text-error">
					Revoke paired worker {worker.name} and record tombstone?
				</span>
				<label class="inline-flex min-w-0 flex-wrap items-center gap-1.5 text-xs text-base-content/80">
					<span class="shrink-0 whitespace-nowrap">In-flight:</span>
					<select
						bind:value={revokeInFlight}
						data-testid="revoke-inflight-select-{worker.name}"
						class="select select-bordered select-xs max-w-full min-w-0 font-mono"
					>
						<option value="cancel">cancel (abort immediately)</option>
						<option value="drain">drain (finish active)</option>
					</select>
				</label>
				<input
					type="text"
					maxlength="120"
					placeholder="Reason (optional)"
					bind:value={revokeReason}
					class="input input-bordered input-xs min-w-0 flex-1 basis-36"
				/>
			{:else if pendingOp === 'remove'}
				<span class="font-medium text-error">Remove worker {worker.name}?</span>
				<label class="inline-flex items-center gap-1.5 text-xs text-base-content/80">
					<input type="checkbox" bind:checked={purgeRemote} class="checkbox checkbox-xs" />
					<span>Purge remote worker service via SSH</span>
				</label>
			{:else if pendingOp === 'rotate_token'}
				<span class="font-medium text-warning">Rotate worker token for {worker.name} via SSH?</span>
			{:else if pendingOp === 'update'}
				<span class="font-medium text-info">Update LocAIlity binary on {worker.name}?</span>
				<label class="inline-flex items-center gap-1.5 text-xs text-base-content/80">
					<input type="checkbox" bind:checked={fromSource} class="checkbox checkbox-xs" />
					<span>Build from source</span>
				</label>
			{/if}
			<div class="ml-auto flex flex-wrap items-center gap-1.5">
				{#if pendingOp === 'revoke'}
					<button
						type="button"
						disabled={busy}
						data-testid="confirm-revoke-paired-node-{worker.name}"
						class="btn btn-error btn-xs"
						onclick={() => void runRevokePairedWorker()}
					>
						Confirm revoke
					</button>
				{:else if activeNodeLocks.length > 0}
					<button type="button" disabled={busy} class="btn btn-warning btn-xs" onclick={() => runWorkerAction(pendingOp as 'remove' | 'rotate_token' | 'update', 'stage_when_idle', confirmOpArgs())}>
						Stage for idle
					</button>
				{:else}
					<button type="button" disabled={busy} class="btn btn-xs {pendingOp === 'remove' ? 'btn-error' : 'btn-primary'}" onclick={() => runWorkerAction(pendingOp as 'remove' | 'rotate_token' | 'update', 'immediate', confirmOpArgs())}>
						Confirm {pendingOp}
					</button>
				{/if}
				<button type="button" disabled={busy} class="btn btn-ghost btn-xs" onclick={() => (pendingOp = null)}>Cancel</button>
			</div>
		</div>
	{/if}
</div>
