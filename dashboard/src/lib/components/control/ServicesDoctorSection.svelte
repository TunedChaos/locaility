<!-- dashboard/src/lib/components/control/ServicesDoctorSection.svelte -->
<script lang="ts">
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import type { ExecutionLock } from '$lib/types/control';

	export interface ServiceUnitStatus {
		target: string;
		path: string;
		installed: boolean;
		active: boolean;
	}

	export interface DoctorCheckRow {
		id: string;
		status: string;
		detail: string;
	}

	let {
		linger = 'unknown',
		units = [],
		doctorStatus = 'idle',
		doctorChecks = [],
		globalLocks = [],
		loading = false,
		busy = false,
		remoteWorkerName = null,
		hasSshTarget = false,
		onRunAction,
		onRerunDoctor,
		onRestartRemoteWorker
	}: {
		linger?: string;
		units?: readonly ServiceUnitStatus[];
		doctorStatus?: string;
		doctorChecks?: readonly DoctorCheckRow[];
		globalLocks?: readonly ExecutionLock[];
		loading?: boolean;
		busy?: boolean;
		remoteWorkerName?: string | null;
		hasSshTarget?: boolean;
		onRunAction: (title: string, body: Record<string, unknown>) => void;
		onRerunDoctor: () => void;
		onRestartRemoteWorker?: (mode: 'immediate' | 'stage_when_idle') => void;
	} = $props();

	let selectedScope = $state<'user' | 'system'>('user');
	let enableLinger = $state(false);

	const serviceCards = $derived(
		(remoteWorkerName ? (['node'] as const) : (['gateway', 'node'] as const)).map((target) => ({
			target,
			unit: units.find((u) => u.target === target) ?? null,
			lockedForStop: (target === 'gateway' || Boolean(remoteWorkerName)) && globalLocks.length > 0
		}))
	);

	function doctorPillClass(st: string): string {
		if (st === 'ok' || st === 'pass') return 'border-success/40 bg-success/15 text-success';
		if (st === 'warn' || st === 'warning') return 'border-warning/45 bg-warning/15 text-warning';
		return 'border-error/45 bg-error/15 text-error';
	}
</script>

<CollapsibleCard
	id="ctrl-sys-services"
	title="Background Services (systemd / launchd)"
	countBadge={`linger: ${linger}`}
>
	{#snippet headerActions()}
		{#if globalLocks.length > 0}
			<LockBadge locks={globalLocks} compact={true} />
		{/if}
		{#if !remoteWorkerName}
			<select
				aria-label="Service scope"
				bind:value={selectedScope}
				class="select select-bordered select-xs font-mono text-xs"
			>
				<option value="user">scope: user</option>
				<option value="system">scope: system</option>
			</select>
			<button
				type="button"
				disabled={busy}
				class="btn btn-outline btn-xs"
				onclick={() =>
					onRunAction('Enable loginctl linger (Dry-Run)', {
						action: 'service',
						service_action: 'linger',
						enable_linger: true,
						dry_run: true
					})}
			>
				Dry-Run Linger
			</button>
			<button
				type="button"
				disabled={busy}
				class="btn btn-outline btn-xs"
				onclick={() =>
					onRunAction('Enable loginctl linger', {
						action: 'service',
						service_action: 'linger',
						enable_linger: true,
						dry_run: false
					})}
			>
				Enable Linger
			</button>
		{/if}
	{/snippet}

	{#if !remoteWorkerName}
		<div class="mb-2.5 flex items-center gap-3 text-xs">
			<label class="inline-flex items-center gap-1.5">
				<input type="checkbox" bind:checked={enableLinger} class="checkbox checkbox-xs" />
				<span>Enable user linger on install</span>
			</label>
		</div>
	{/if}

	<div class="grid grid-cols-1 gap-3 text-xs md:grid-cols-2">
		{#each serviceCards as card (card.target)}
			<div class="flex flex-col justify-between gap-2.5 rounded-lg border border-base-300 bg-base-100 p-3">
				<div class="flex flex-col gap-1">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<span class="font-mono text-xs font-semibold uppercase">{card.target} unit</span>
						<div class="flex items-center gap-1.5">
							<span class="badge badge-xs border font-mono {card.unit?.installed ? 'border-info/40 bg-info/15 text-info' : 'border-base-300 bg-base-200 text-base-content/60'}">
								{card.unit?.installed ? 'installed' : 'not installed'}
							</span>
							<span class="badge badge-xs border font-mono {card.unit?.active ? 'border-success/40 bg-success/15 text-success' : 'border-base-300 bg-base-200 text-base-content/60'}">
								{card.unit?.active ? 'active' : 'inactive'}
							</span>
						</div>
					</div>
					<span class="font-mono text-[11px] break-all text-base-content/60">
						{card.unit?.path ?? 'unit path pending inspection'}
					</span>
				</div>

				<div class="flex flex-wrap items-center gap-1.5 pt-1">
					{#if remoteWorkerName}
						{#if hasSshTarget}
							<button
								type="button"
								disabled={busy}
								class="btn btn-outline btn-warning btn-xs"
								onclick={() =>
									onRestartRemoteWorker?.(
										card.lockedForStop ? 'stage_when_idle' : 'immediate'
									)}
							>
								{card.lockedForStop
									? 'Stage SSH Restart for Idle'
									: 'Restart locaility-node via SSH'}
							</button>
						{:else}
							<span class="text-[11px] text-base-content/60">
								Configure ssh_target on {remoteWorkerName} under Nodes &amp; SSH for 1-click remote service restarts.
							</span>
						{/if}
					{:else}
						<button
							type="button"
							disabled={busy}
							class="btn btn-outline btn-xs"
							onclick={() =>
								onRunAction(`Dry-Run install ${card.target}`, {
									action: 'service',
									service_action: 'install',
									target: card.target,
									scope: selectedScope,
									enable_linger: enableLinger,
									dry_run: true
								})}
						>
							Dry-Run Install
						</button>
						<button
							type="button"
							disabled={busy}
							class="btn btn-primary btn-xs"
							onclick={() =>
								onRunAction(`Install ${card.target} service`, {
									action: 'service',
									service_action: 'install',
									target: card.target,
									scope: selectedScope,
									enable_linger: enableLinger,
									dry_run: false
								})}
						>
							Install
						</button>
						<button
							type="button"
							disabled={busy || card.lockedForStop || !card.unit?.installed}
							title={card.lockedForStop ? 'Blocked while Global execution lock is active' : undefined}
							class="btn btn-outline btn-warning btn-xs"
							onclick={() =>
								onRunAction(`Restart ${card.target} service`, {
									action: 'service',
									service_action: 'restart',
									target: card.target,
									scope: selectedScope,
									dry_run: false
								})}
						>
							Restart
						</button>
						<button
							type="button"
							disabled={busy || card.lockedForStop}
							title={card.lockedForStop ? 'Blocked while Global execution lock is active' : undefined}
							class="btn btn-outline btn-error btn-xs"
							onclick={() =>
								onRunAction(`Remove ${card.target} service`, {
									action: 'service',
									service_action: 'remove',
									target: card.target,
									scope: selectedScope,
									dry_run: false
								})}
						>
							Remove
						</button>
					{/if}
				</div>
			</div>
		{/each}
	</div>
</CollapsibleCard>

<CollapsibleCard
	id="ctrl-sys-doctor"
	title="Doctor Diagnostics (locaility doctor)"
	countBadge={doctorStatus}
>
	{#snippet headerActions()}
		<button type="button" disabled={loading} class="btn btn-outline btn-xs" onclick={onRerunDoctor}>
			{loading ? 'Running...' : 'Re-run Doctor'}
		</button>
	{/snippet}

	{#if doctorChecks.length === 0}
		<p class="text-xs text-base-content/60">
			{loading ? 'Running deterministic health checks...' : 'No doctor checks loaded.'}
		</p>
	{:else}
		<div class="overflow-x-auto rounded-lg border border-base-300 bg-base-100 text-xs">
			<table class="table table-xs w-full">
				<thead>
					<tr><th>check</th><th>status</th><th>detail</th></tr>
				</thead>
				<tbody>
					{#each doctorChecks as chk (chk.id)}
						<tr>
							<td class="font-mono font-medium">{chk.id}</td>
							<td><span class="badge badge-xs border font-mono {doctorPillClass(chk.status)}">{chk.status}</span></td>
							<td class="font-mono text-[11px] text-base-content/80 [overflow-wrap:anywhere]">{chk.detail}</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
	{/if}
</CollapsibleCard>
