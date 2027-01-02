<!-- dashboard/src/lib/components/nodes/PendingWorkerPairingCard.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { apiGet, apiPost } from '$lib/api/client';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';

	interface PendingWorkerRow {
		request_id: string;
		worker_id: string;
		fingerprint: string;
		proposed_name: string;
		assigned_name?: string | null;
		worker_url: string;
		version: string;
		source_ip: string;
		hardware_summary?: {
			profile?: string;
			gpu_count?: number;
			vram_gib?: number;
			ram_gib?: number;
			cpu_count?: number;
			os?: string;
			arch?: string;
		};
		name_conflict: boolean;
		conflict_source?: string | null;
		previously_revoked?: boolean;
		expires_in_s: number;
		failed_attempts: number;
		state: string;
	}

	interface PairedNodeSummary {
		name: string;
		worker_id: string;
		fingerprint: string;
		url: string;
		approved_at: string;
		slot_count: number;
	}

	interface RevokedNodeSummary {
		fingerprint: string;
		worker_id: string;
		last_name: string;
		revoked_at: string;
		actor: string;
		reason?: string | null;
	}

	interface PairingAuditRow {
		ts: string;
		event: string;
		actor: string;
		peer_id?: string | null;
		peer_name?: string | null;
		fingerprint?: string | null;
		source_ip?: string | null;
		reason?: string | null;
	}

	interface PairingPayload {
		pending?: PendingWorkerRow[];
		paired_nodes?: PairedNodeSummary[];
		revoked_nodes?: RevokedNodeSummary[];
		audit?: PairingAuditRow[];
	}

	let loading = $state(false);
	let busyId = $state<string | null>(null);
	let pending = $state<PendingWorkerRow[]>([]);
	let pairedNodes = $state<PairedNodeSummary[]>([]);
	let revokedNodes = $state<RevokedNodeSummary[]>([]);
	let auditRows = $state<PairingAuditRow[]>([]);
	let statusMsg = $state<{ text: string; isError: boolean } | null>(null);

	let sasCodes = $state<Record<string, string>>({});
	let renameOverrides = $state<Record<string, string>>({});
	let rejectReasons = $state<Record<string, string>>({});

	async function refresh(): Promise<void> {
		if (loading) return;
		loading = true;
		const res = await apiGet<PairingPayload>('/admin/nodes/pairing');
		loading = false;
		if (res.ok) {
			pending = res.data.pending ?? [];
			pairedNodes = res.data.paired_nodes ?? [];
			revokedNodes = res.data.revoked_nodes ?? [];
			auditRows = (res.data.audit ?? []).slice().reverse().slice(0, 8);
		} else if (res.status !== 401) {
			statusMsg = { text: `Worker pairing unavailable (${res.message})`, isError: true };
		}
	}

	onMount(() => {
		void refresh();
	});

	function formatHwSummary(hw: PendingWorkerRow['hardware_summary']): string {
		if (!hw) return 'unreported';
		const parts: string[] = [];
		if (hw.profile) parts.push(hw.profile);
		if ((hw.gpu_count ?? 0) > 0) {
			parts.push(`${hw.gpu_count} GPU${hw.vram_gib ? ` (${hw.vram_gib} GiB)` : ''}`);
		}
		if (hw.ram_gib) parts.push(`${hw.ram_gib} GiB RAM`);
		if (hw.cpu_count) parts.push(`${hw.cpu_count} threads`);
		return parts.length > 0 ? parts.join(' · ') : 'unreported';
	}

	async function approveRequest(row: PendingWorkerRow): Promise<void> {
		const code = (sasCodes[row.request_id] ?? '').trim();
		const asName = (renameOverrides[row.request_id] ?? '').trim();
		if (!code) {
			statusMsg = {
				text: `Enter the 6-digit SAS pairing code displayed on worker '${row.proposed_name}'.`,
				isError: true
			};
			return;
		}
		if (row.name_conflict && !asName) {
			statusMsg = {
				text: `'${row.proposed_name}' collides with an existing ${row.conflict_source ?? 'configured'} node; enter a distinct node name first.`,
				isError: true
			};
			return;
		}
		busyId = row.request_id;
		statusMsg = null;
		const res = await apiPost<{ node?: { name?: string } }>(
			`/admin/nodes/pairing/${encodeURIComponent(row.request_id)}/approve`,
			{
				code,
				as_name: asName || undefined
			}
		);
		busyId = null;
		if (res.ok) {
			const finalName = res.data.node?.name ?? (asName || row.proposed_name);
			statusMsg = {
				text: `Approved and paired worker '${finalName}' with unique 0600 credentials.`,
				isError: false
			};
			delete sasCodes[row.request_id];
			delete renameOverrides[row.request_id];
			await Promise.all([refresh(), gatewayStore.refreshCore()]);
		} else {
			statusMsg = { text: res.message, isError: true };
			await refresh();
		}
	}

	async function rejectRequest(row: PendingWorkerRow): Promise<void> {
		busyId = row.request_id;
		statusMsg = null;
		const reason = (rejectReasons[row.request_id] ?? '').trim();
		const res = await apiPost(
			`/admin/nodes/pairing/${encodeURIComponent(row.request_id)}/reject`,
			{ reason: reason || undefined }
		);
		busyId = null;
		if (res.ok) {
			statusMsg = {
				text: `Rejected pending join request from '${row.proposed_name}'.`,
				isError: false
			};
			delete rejectReasons[row.request_id];
			await refresh();
		} else {
			statusMsg = { text: res.message, isError: true };
		}
	}
</script>

<CollapsibleCard
	id="worker-pairing"
	title="Pending Worker Pairing Requests"
	countBadge={`${pending.length} pending · ${pairedNodes.length} paired${revokedNodes.length > 0 ? ` · ${revokedNodes.length} revoked` : ''}`}
>
	{#snippet headerActions()}
		<button
			type="button"
			disabled={loading || busyId !== null}
			class="btn btn-outline btn-xs"
			onclick={refresh}
		>
			{loading ? 'Refreshing...' : 'Refresh Pairing'}
		</button>
	{/snippet}

	<div class="flex w-full min-w-0 flex-col gap-3 text-xs">
		{#if statusMsg}
			<div
				class="w-full min-w-0 rounded-md border px-3 py-2 [overflow-wrap:anywhere] {statusMsg.isError
					? 'border-error/45 bg-error/15 text-error'
					: 'border-success/40 bg-success/10 text-success'}"
			>
				{statusMsg.text}
			</div>
		{/if}

		{#if pending.length === 0}
			<div
				class="flex w-full min-w-0 flex-col gap-1 rounded-lg border border-base-300 bg-base-100/70 p-3 text-base-content/70 [overflow-wrap:anywhere]"
			>
				<span>No pending LAN worker join requests.</span>
				<span class="font-mono text-[11px] text-base-content/55">
					Run `locaility node join` on a worker host to submit a signed join request. Unapproved workers never enter routing or receive credentials.
				</span>
			</div>
		{:else}
			<div class="flex w-full min-w-0 flex-col gap-2.5">
				{#each pending as row (row.request_id)}
					<div
						data-testid="pending-worker-row-{row.request_id}"
						class="flex w-full min-w-0 flex-col gap-2.5 rounded-lg border p-3 {row.name_conflict
							? 'border-warning/50 bg-warning/10'
							: 'border-base-300 bg-base-100/85'}"
					>
						<div class="flex min-w-0 flex-wrap items-center gap-1.5">
							<strong class="min-w-0 font-mono text-xs font-semibold [overflow-wrap:anywhere]">
								{row.proposed_name}
							</strong>
							<span class="badge badge-xs h-auto py-0.5 leading-tight whitespace-normal [overflow-wrap:anywhere] border-warning/45 bg-warning/15 font-mono text-warning">
								pending approval
							</span>
							<span class="badge badge-xs h-auto py-0.5 leading-tight whitespace-normal [overflow-wrap:anywhere] border-base-300 bg-base-200 font-mono">
								v{row.version}
							</span>
							<span class="badge badge-xs h-auto py-0.5 leading-tight whitespace-normal [overflow-wrap:anywhere] border-info/40 bg-info/15 font-mono text-info tabular-nums">
								TTL {row.expires_in_s}s
							</span>
							{#if row.failed_attempts > 0}
								<span class="badge badge-xs h-auto py-0.5 leading-tight whitespace-normal [overflow-wrap:anywhere] border-error/45 bg-error/15 font-mono text-error">
									attempts {row.failed_attempts}/3
								</span>
							{/if}
							{#if row.name_conflict}
								<span
									data-testid="pending-name-conflict"
									class="badge badge-xs h-auto py-0.5 leading-tight whitespace-normal [overflow-wrap:anywhere] border-error/50 bg-error/15 font-mono font-semibold text-error"
								>
									name collides with {row.conflict_source ?? 'existing'} node (rename required)
								</span>
							{/if}
							{#if row.previously_revoked}
								<span
									data-testid="pending-previously-revoked"
									class="badge badge-xs h-auto py-0.5 leading-tight whitespace-normal [overflow-wrap:anywhere] border-error/50 bg-error/15 font-mono font-semibold text-error"
								>
									previously revoked key (explicit re-approval required)
								</span>
							{/if}
						</div>

						<div class="grid w-full min-w-0 grid-cols-1 gap-1 text-[11px] text-base-content/75 sm:grid-cols-2">
							<div class="min-w-0 font-mono [overflow-wrap:anywhere]">
								endpoint: {row.worker_url} (peer {row.source_ip})
							</div>
							<div class="min-w-0 [overflow-wrap:anywhere]">
								hardware: {formatHwSummary(row.hardware_summary)}
							</div>
							<div class="min-w-0 font-mono text-base-content/60 [overflow-wrap:anywhere] sm:col-span-2">
								fingerprint: {row.fingerprint}
							</div>
							<div class="min-w-0 font-mono text-base-content/55 [overflow-wrap:anywhere] sm:col-span-2">
								request_id: {row.request_id}
							</div>
						</div>

						<div class="grid w-full min-w-0 grid-cols-1 gap-2 pt-1 md:grid-cols-12">
							<label class="flex min-w-0 flex-col gap-1 md:col-span-3">
								<span class="text-[11px] font-medium text-base-content/75">
									6-digit SAS code (from worker)
								</span>
								<input
									type="text"
									inputmode="numeric"
									maxlength="7"
									placeholder="123-456"
									class="input input-bordered input-xs w-full min-w-0 font-mono"
									value={sasCodes[row.request_id] ?? ''}
									oninput={(e) =>
										(sasCodes[row.request_id] = (e.currentTarget as HTMLInputElement).value)}
								/>
							</label>

							<label class="flex min-w-0 flex-col gap-1 md:col-span-4">
								<span class="text-[11px] font-medium text-base-content/75">
									{row.name_conflict ? 'Approve as distinct name (required)' : 'Override node name (optional)'}
								</span>
								<input
									type="text"
									maxlength="64"
									placeholder={row.name_conflict ? `${row.proposed_name}-lan` : row.proposed_name}
									class="input input-bordered input-xs w-full min-w-0 font-mono {row.name_conflict
										? 'input-warning'
										: ''}"
									value={renameOverrides[row.request_id] ?? ''}
									oninput={(e) =>
										(renameOverrides[row.request_id] = (
											e.currentTarget as HTMLInputElement
										).value)}
								/>
							</label>

							<label class="flex min-w-0 flex-col gap-1 md:col-span-3">
								<span class="text-[11px] font-medium text-base-content/75">
									Reject reason (optional)
								</span>
								<input
									type="text"
									maxlength="120"
									placeholder="unrecognized host"
									class="input input-bordered input-xs w-full min-w-0"
									value={rejectReasons[row.request_id] ?? ''}
									oninput={(e) =>
										(rejectReasons[row.request_id] = (
											e.currentTarget as HTMLInputElement
										).value)}
								/>
							</label>

							<div class="flex min-w-0 flex-wrap items-end gap-1.5 md:col-span-2">
								<button
									type="button"
									disabled={busyId !== null}
									class="btn btn-primary btn-xs"
									onclick={() => approveRequest(row)}
								>
									Approve
								</button>
								<button
									type="button"
									disabled={busyId !== null}
									class="btn btn-outline btn-error btn-xs"
									onclick={() => rejectRequest(row)}
								>
									Reject
								</button>
							</div>
						</div>
					</div>
				{/each}
			</div>
		{/if}

		{#if pairedNodes.length > 0}
			<div class="flex w-full min-w-0 flex-col gap-1.5 rounded-lg border border-base-300 bg-base-100/60 p-2.5">
				<span class="text-[11px] font-semibold text-base-content/70">
					Approved Paired Workers ({pairedNodes.length})
				</span>
				<div class="flex min-w-0 flex-wrap gap-1.5">
					{#each pairedNodes as pn (pn.name)}
						<span
							class="badge badge-sm h-auto max-w-full py-0.5 leading-tight whitespace-normal [overflow-wrap:anywhere] border-primary/40 bg-primary/12 font-mono text-[11px] text-primary"
							title={pn.fingerprint}
						>
							{pn.name} · {pn.url} · {pn.slot_count} slot(s)
						</span>
					{/each}
				</div>
			</div>
		{/if}

		{#if revokedNodes.length > 0}
			<div
				data-testid="revoked-workers-section"
				class="flex w-full min-w-0 flex-col gap-1.5 rounded-lg border border-error/35 bg-error/5 p-2.5"
			>
				<span class="text-[11px] font-semibold text-error/90">
					Revoked Worker Tombstones ({revokedNodes.length})
				</span>
				<div class="flex min-w-0 flex-wrap gap-1.5">
					{#each revokedNodes as rn (rn.fingerprint)}
						<span
							class="badge badge-sm h-auto max-w-full py-0.5 leading-tight whitespace-normal [overflow-wrap:anywhere] border-error/40 bg-error/10 font-mono text-[11px] text-error"
							title={rn.fingerprint}
						>
							{rn.last_name}{rn.reason ? ` (${rn.reason})` : ''} · {rn.fingerprint.slice(0, 19)}...
						</span>
					{/each}
				</div>
			</div>
		{/if}

		{#if auditRows.length > 0}
			<div
				data-testid="pairing-audit-section"
				class="flex w-full min-w-0 flex-col gap-1.5 rounded-lg border border-base-300 bg-base-100/60 p-2.5"
			>
				<span class="text-[11px] font-semibold text-base-content/70">
					Recent Pairing &amp; Trust Audit ({auditRows.length})
				</span>
				<div class="flex w-full min-w-0 flex-col gap-1">
					{#each auditRows as entry, idx (`${entry.ts}-${entry.event}-${idx}`)}
						<div class="flex w-full min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 font-mono text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
							<span class="badge badge-xs h-auto py-0.5 leading-tight whitespace-normal [overflow-wrap:anywhere] border-base-300 bg-base-200 font-mono">
								{entry.event}
							</span>
							{#if entry.peer_name}
								<span class="min-w-0 font-semibold text-base-content/85">{entry.peer_name}</span>
							{/if}
							<span class="min-w-0 text-base-content/55">by {entry.actor}</span>
							{#if entry.reason}
								<span class="min-w-0 text-base-content/65">({entry.reason})</span>
							{/if}
							<span class="ml-auto min-w-0 text-[10px] text-base-content/50">{entry.ts}</span>
						</div>
					{/each}
				</div>
			</div>
		{/if}
	</div>
</CollapsibleCard>
