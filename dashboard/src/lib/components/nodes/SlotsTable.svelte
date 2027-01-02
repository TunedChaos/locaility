<!-- dashboard/src/lib/components/nodes/SlotsTable.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import ModelCell from '$lib/components/shell/ModelCell.svelte';
	import NodeBadge from '$lib/components/shell/NodeBadge.svelte';
	import UuidCopyPill from '$lib/components/shell/UuidCopyPill.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { SlotEntry } from '$lib/types/gateway';
	import { shortUuid, sortSlotsPriority } from '$lib/utils/slot_order';
	import { formatTierBadge, locksForSlot } from '$lib/utils/view_helpers';

	let selectedModel = $state('');
	let targetSlot = $state('');
	let busySlotOp = $state<string | null>(null);
	let confirmForceSlot = $state<string | null>(null);
	let statusMsg = $state<{ text: string; isError: boolean } | null>(null);

	const slots = $derived(sortSlotsPriority(gatewayStore.slots?.slots ?? []));
	const slotRows = $derived(
		slots.map((s) => ({
			s,
			tierBadge: formatTierBadge(s.execution_mode || s.device),
			slotLocks: locksForSlot(s.name, s.node, s.model, gatewayStore.control.locks)
		}))
	);
	const resources = $derived(gatewayStore.resources);
	const reserveWaiting = $derived(gatewayStore.queue?.reserve_waiting ?? []);

	const knownModels = $derived.by(() => {
		const set = new Set<string>();
		for (const p of gatewayStore.profiles?.local ?? []) {
			if (p?.name) set.add(p.name);
		}
		for (const k of Object.keys(gatewayStore.queue?.models ?? {})) {
			if (k) set.add(k);
		}
		for (const s of slots) {
			if (s?.model) set.add(s.model);
		}
		return Array.from(set).sort((a, b) => a.localeCompare(b));
	});

	$effect(() => {
		if (!selectedModel && knownModels.length > 0) {
			selectedModel = knownModels[0];
		}
	});

	const reserveNote = $derived.by(() => {
		if (!resources) return null;
		const ag = resources.app_assessment ?? {};
		const preset = resources.preset || 'shared';
		if (ag.reason) {
			let extra = '';
			if (ag.defer_heavy_jobs) extra = ' (deferring heavy jobs)';
			else if (ag.max_slots_cap !== null && ag.max_slots_cap !== undefined) {
				extra = ` (max ${ag.max_slots_cap} slot)`;
			}
			return {
				active: true,
				text: `preset ${preset} | ${ag.reason}${extra}`
			};
		}
		if (resources.preset) {
			return {
				active: false,
				text: `reserve preset: ${preset} (no heavy apps detected)`
			};
		}
		return null;
	});

	async function loadModel(): Promise<void> {
		const model = selectedModel.trim();
		if (!model || busySlotOp) return;
		busySlotOp = 'load';
		statusMsg = null;
		const body: Record<string, unknown> = { model };
		if (targetSlot.trim()) body.slot = targetSlot.trim();
		const res = await apiPost<Record<string, unknown>>('/admin/load', body);
		busySlotOp = null;
		if (res.ok) {
			statusMsg = { text: `Loaded ${model}.`, isError: false };
			await gatewayStore.refreshCore();
		} else {
			statusMsg = { text: res.message, isError: true };
		}
	}

	async function unloadSlot(slot: SlotEntry, cooperative: boolean): Promise<void> {
		if (busySlotOp) return;
		busySlotOp = slot.name;
		statusMsg = null;
		const res = await apiPost<{ kept?: string[] }>('/admin/unload', {
			slot: slot.name,
			cooperative
		});
		busySlotOp = null;
		confirmForceSlot = null;
		if (res.ok) {
			const kept = res.data?.kept ?? [];
			statusMsg = {
				text:
					kept.length > 0
						? `Slot ${slot.name} kept (${kept.join(', ')}) due to active hold.`
						: `Unloaded slot ${slot.name}.`,
				isError: false
			};
			await gatewayStore.refreshCore();
		} else {
			statusMsg = { text: res.message, isError: true };
		}
	}

	async function unloadAllCooperative(): Promise<void> {
		if (busySlotOp) return;
		busySlotOp = 'unload-all';
		statusMsg = null;
		const res = await apiPost<{ kept?: string[] }>('/admin/unload', {
			all: true,
			cooperative: true
		});
		busySlotOp = null;
		if (res.ok) {
			const kept = res.data?.kept ?? [];
			statusMsg = {
				text:
					kept.length > 0
						? `Unloaded idle slots (kept held: ${kept.join(', ')}).`
						: 'Unloaded all idle slots.',
				isError: false
			};
			await gatewayStore.refreshCore();
		} else {
			statusMsg = { text: res.message, isError: true };
		}
	}
</script>

<CollapsibleCard
	id="slots"
	title="Configured Slots"
	countBadge={slots.length > 0 ? `${slots.length} slot${slots.length === 1 ? '' : 's'}` : null}
>
	<!-- Manual Load / Cooperative Unload Toolbar -->
	<div class="mb-3 flex flex-wrap items-end gap-2 rounded-lg border border-base-300/80 bg-base-100/70 p-2.5 text-xs">
		<label class="flex min-w-[160px] flex-1 flex-col gap-1">
			<span class="text-[11px] text-base-content/60">Model to Load</span>
			{#if knownModels.length > 0}
				<select
					bind:value={selectedModel}
					class="select select-bordered select-xs font-mono text-xs"
				>
					{#each knownModels as m (m)}
						<option value={m}>{m}</option>
					{/each}
				</select>
			{:else}
				<input
					type="text"
					bind:value={selectedModel}
					placeholder="model alias"
					class="input input-bordered input-xs font-mono text-xs"
				/>
			{/if}
		</label>

		<label class="flex min-w-[130px] flex-col gap-1">
			<span class="text-[11px] text-base-content/60">Target Slot</span>
			<select
				bind:value={targetSlot}
				class="select select-bordered select-xs font-mono text-xs"
			>
				<option value="">Auto placement</option>
				{#each slots as s (s.uuid || s.name)}
					<option value={s.name}
						>{s.name}{s.uuid ? ` [${shortUuid(s.uuid)}]` : ''} ({s.shard_nodes && s.shard_nodes.length > 0 ? s.shard_nodes.join('+') : s.node || 'local'})</option
					>
				{/each}
			</select>
		</label>

		<button
			type="button"
			disabled={busySlotOp !== null || !selectedModel.trim()}
			class="btn btn-primary btn-xs"
			onclick={loadModel}
		>
			{busySlotOp === 'load' ? 'Loading...' : 'Load Model'}
		</button>

		<button
			type="button"
			disabled={busySlotOp !== null || slots.every((s) => !s.model)}
			class="btn btn-outline btn-xs ml-auto"
			onclick={unloadAllCooperative}
		>
			Unload Idle Slots
		</button>
	</div>

	{#if statusMsg}
		<div
			class="mb-2.5 rounded-md border px-2.5 py-1.5 text-xs {statusMsg.isError
				? 'border-error/45 bg-error/15 text-error'
				: 'border-info/40 bg-info/10 text-info'}"
		>
			{statusMsg.text}
		</div>
	{/if}

	<div id="slots" class="min-w-0">
		{#if reserveNote}
			<div class="mb-2 flex flex-wrap items-center gap-1.5 text-xs text-base-content/65">
				{#if reserveNote.active}
					<span class="pill loading badge badge-xs border-warning/45 bg-warning/15 font-mono text-warning">
						reserve
					</span>
				{/if}
				<span>{reserveNote.text}</span>
			</div>
		{/if}

		{#if reserveWaiting.length > 0}
			<div class="mb-2 text-xs text-warning">
				{reserveWaiting.length} load(s) waiting for the resource reserve
			</div>
		{/if}

		{#if !gatewayStore.slots && gatewayStore.authRequired}
			<span class="text-xs text-warning">Admin token required to view slots.</span>
		{:else if slots.length === 0}
			<span class="text-xs text-base-content/55">no slots</span>
		{:else}
			<div class="overflow-x-auto">
				<table class="table table-xs w-full">
					<thead>
						<tr>
							<th>slot</th>
							<th>node</th>
							<th>model</th>
							<th>state</th>
							<th class="text-right">in-flight</th>
							<th class="text-right">idle</th>
							<th class="text-right">actions</th>
						</tr>
					</thead>
					<tbody>
						{#each slotRows as { s, tierBadge, slotLocks } (s.uuid || s.name)}
							<tr>
								<td>
									<div class="cell-nodes flex min-w-0 flex-wrap items-center gap-1.5">
										<span class="font-mono text-xs font-medium [overflow-wrap:anywhere]">{s.name}</span>
										{#if s.uuid}
											<UuidCopyPill
												uuid={s.uuid}
												mode="compact"
												testId={`slot-uuid-${s.name}`}
											/>
										{/if}
										<span
											class="pill badge badge-xs font-mono text-[10px] {tierBadge.classes}"
										>
											{tierBadge.label}
										</span>
										{#if s.runtime && s.runtime !== 'llamacpp' && s.runtime !== 'llama.cpp'}
											<span class="pill badge badge-xs border-base-300 bg-base-200 font-mono text-[10px] text-base-content/70">
												{s.runtime}
											</span>
										{/if}
										{#if s.shard_plan?.experimental}
											<span class="pill warn badge badge-xs border-warning/45 bg-warning/15 font-mono text-[10px] font-semibold text-warning">
												experimental
											</span>
										{/if}
									</div>
								</td>
								<td>
									{#if s.shard_nodes && s.shard_nodes.length > 0}
										<div class="flex min-w-0 flex-wrap items-center gap-1">
											{#each s.shard_nodes as shardNode (shardNode)}
												<NodeBadge node={shardNode} />
											{/each}
										</div>
									{:else}
										<NodeBadge node={s.node || 'local'} />
									{/if}
								</td>
								<td>
									<ModelCell alias={s.model} detail={s.model_detail} />
								</td>
								<td>
									<div class="cell-nodes flex flex-wrap items-center gap-1">
										<span
											class="pill badge badge-sm font-mono text-[11px] {s.state ===
											'ready'
												? 'ready border-success/45 bg-success/15 text-success'
												: s.state === 'loading'
													? 'loading border-warning/45 bg-warning/15 text-warning'
													: 'empty border-base-300 bg-base-200 text-base-content/60'}"
										>
											{s.state}
										</span>

										{#if s.ewma_tok_s !== null && s.ewma_tok_s !== undefined}
											<span class="pill sec badge badge-sm border-accent/40 bg-accent/15 font-mono text-[11px] text-accent tabular-nums">
												{Number(s.ewma_tok_s).toFixed(1)} tok/s
											</span>
										{/if}

										{#if (s.est_wait_ms ?? 0) > 0}
											<span class="pill empty badge badge-sm border-base-300 bg-base-200 font-mono text-[11px] text-base-content/65 tabular-nums">
												wait {s.est_wait_ms}ms
											</span>
										{/if}

										{#if (s.consecutive_errors ?? 0) > 0}
											<span class="pill down badge badge-sm border-error/45 bg-error/15 font-mono text-[11px] text-error tabular-nums">
												{s.consecutive_errors} err
											</span>
										{/if}
									</div>
								</td>
								<td class="text-right font-mono tabular-nums">{s.in_flight ?? 0}</td>
								<td class="text-right font-mono tabular-nums">{s.idle_for_s ?? 0}s</td>
								<td class="text-right">
									{#if s.model}
										<div class="inline-flex flex-wrap items-center justify-end gap-1.5">
											{#if slotLocks.length > 0}
												<LockBadge locks={slotLocks} compact={true} />
											{/if}

											<button
												type="button"
												disabled={busySlotOp !== null || (s.in_flight ?? 0) > 0}
												class="btn btn-outline btn-xs"
												title="Cooperative unload (respects active task holds)"
												onclick={() => unloadSlot(s, true)}
											>
												Unload
											</button>

											{#if slotLocks.length > 0 && (s.in_flight ?? 0) === 0}
												{#if confirmForceSlot === s.name}
													<button
														type="button"
														disabled={busySlotOp !== null}
														class="btn btn-warning btn-xs"
														onclick={() => unloadSlot(s, false)}
													>
														Force
													</button>
													<button
														type="button"
														class="btn btn-ghost btn-xs"
														onclick={() => (confirmForceSlot = null)}
													>
														Keep
													</button>
												{:else}
													<button
														type="button"
														class="btn btn-ghost btn-xs text-warning"
														onclick={() => (confirmForceSlot = s.name)}
													>
														Force?
													</button>
												{/if}
											{/if}
										</div>
									{:else}
										<span class="text-xs text-base-content/40">-</span>
									{/if}
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	</div>
</CollapsibleCard>
