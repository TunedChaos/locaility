<!-- dashboard/src/lib/components/control/CoordinatorSlotsShardingCard.svelte -->
<script lang="ts">
	import FieldTierBadge from '$lib/components/control/FieldTierBadge.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import UuidCopyPill from '$lib/components/shell/UuidCopyPill.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import {
		buildPooledShardedSlotDraft,
		computePooledShardMemoryGib,
		fmtShardBytes,
		parseEditableCoordinatorSlots,
		serializeCoordinatorSlots,
		type EditableCoordinatorSlot
	} from '$lib/utils/sharding_helpers';
	import { formatTierBadge } from '$lib/utils/view_helpers';

	const ROLE_OPTIONS = [
		'general',
		'reasoning',
		'code',
		'small',
		'medium',
		'large',
		'embedding'
	] as const;

	const shardingPlan = $derived(controlStore.serverState?.sharding_plan ?? null);
	const workerNames = $derived(
		gatewayStore.nodes.map((n) => n.name.trim()).filter((n) => n && n !== 'local')
	);
	const candidateNodes = $derived.by(() => {
		const set = new Set<string>(['local', ...workerNames]);
		for (const n of shardingPlan?.shard_nodes ?? []) {
			if (n && n.trim()) set.add(n.trim());
		}
		for (const n of Object.keys(shardingPlan?.per_node_vram_gib ?? {})) {
			if (n && n.trim()) set.add(n.trim());
		}
		return Array.from(set);
	});
	const canPoolShard = $derived(candidateNodes.length >= 2);
	const effectiveSlots = $derived(
		parseEditableCoordinatorSlots(controlStore.getEffective<unknown[]>('slots', []))
	);
	const shardedCount = $derived(effectiveSlots.filter((s) => s.sharded).length);
	const shardedBadge = formatTierBadge('sharded');

	function commitSlots(next: EditableCoordinatorSlot[]): void {
		controlStore.setPatch('slots', serializeCoordinatorSlots(next));
	}

	function updateSlotField<K extends keyof EditableCoordinatorSlot>(
		idx: number,
		field: K,
		value: EditableCoordinatorSlot[K]
	): void {
		const next = effectiveSlots.map((row, i) => (i === idx ? { ...row, [field]: value } : row));
		commitSlots(next);
	}

	function addSingleSlot(): void {
		const nextNum = effectiveSlots.length + 1;
		const localVram = shardingPlan?.per_node_vram_gib?.local;
		const mem =
			typeof localVram === 'number' && Number.isFinite(localVram) && localVram > 0
				? Number(localVram.toFixed(1))
				: 8;
		commitSlots([
			...effectiveSlots,
			{
				name: `slot${nextNum}`,
				node: 'local',
				role: 'general',
				device: 'gpu',
				memory_gib: mem,
				max_concurrency: 1,
				keep_warm: false,
				sharded: false,
				shard_nodes: [],
				allow_cpu_shards: false,
				extra: {}
			}
		]);
	}

	function addPooledShardedSlot(): void {
		if (!canPoolShard) return;
		const draft = buildPooledShardedSlotDraft(effectiveSlots, shardingPlan, workerNames);
		commitSlots([...effectiveSlots, draft]);
	}

	function toggleSlotSharded(idx: number, enabled: boolean): void {
		const next = effectiveSlots.map((row, i) => {
			if (i !== idx) return row;
			if (!enabled) {
				const singleMem =
					shardingPlan?.per_node_vram_gib?.[row.node] ?? row.memory_gib;
				return {
					...row,
					sharded: false,
					shard_nodes: [],
					allow_cpu_shards: false,
					memory_gib:
						typeof singleMem === 'number' && singleMem > 0
							? Number(singleMem.toFixed(1))
							: row.memory_gib
				};
			}
			const defaultNodes =
				(shardingPlan?.shard_nodes?.length ?? 0) >= 2
					? [...(shardingPlan?.shard_nodes ?? [])]
					: [...candidateNodes];
			if (defaultNodes.length < 2) return row;
			const pooled = computePooledShardMemoryGib(
				defaultNodes,
				shardingPlan?.per_node_vram_gib,
				row.memory_gib
			);
			return {
				...row,
				sharded: true,
				shard_nodes: defaultNodes,
				memory_gib: pooled
			};
		});
		commitSlots(next);
	}

	function toggleShardNode(idx: number, nodeName: string, checked: boolean): void {
		const next = effectiveSlots.map((row, i) => {
			if (i !== idx) return row;
			const current = new Set(row.shard_nodes);
			if (checked) {
				current.add(nodeName);
			} else {
				if (current.size <= 2) return row;
				current.delete(nodeName);
			}
			const nextNodes = Array.from(current);
			const pooled = computePooledShardMemoryGib(
				nextNodes,
				shardingPlan?.per_node_vram_gib,
				row.memory_gib
			);
			return {
				...row,
				shard_nodes: nextNodes,
				memory_gib: pooled
			};
		});
		commitSlots(next);
	}

	function removeSlot(idx: number): void {
		commitSlots(effectiveSlots.filter((_, i) => i !== idx));
	}

	function nodesForSlot(slot: EditableCoordinatorSlot): Array<{
		name: string;
		checked: boolean;
		gibLabel: string;
	}> {
		const names = Array.from(new Set([...candidateNodes, ...slot.shard_nodes]));
		return names.map((name) => {
			const nodeGib = shardingPlan?.per_node_vram_gib?.[name];
			return {
				name,
				checked: slot.shard_nodes.includes(name),
				gibLabel:
					typeof nodeGib === 'number' && nodeGib > 0 ? ` (${nodeGib.toFixed(1)}G)` : ''
			};
		});
	}
</script>

<CollapsibleCard
	id="ctrl-models-slots-sharding"
	title="Coordinator Slots &amp; Cross-Node Sharding (Mode B)"
	countBadge={`${effectiveSlots.length} slot${effectiveSlots.length === 1 ? '' : 's'}${shardedCount > 0 ? `, ${shardedCount} sharded` : ''}`}
>
	{#snippet headerActions()}
		<FieldTierBadge path="slots" />
		<button
			type="button"
			data-testid="add-pooled-sharded-slot"
			disabled={!canPoolShard}
			title={canPoolShard
				? 'Add a Mode B cross-node sharded slot across pooled cluster VRAM'
				: 'Pair at least 1 worker node in Nodes & SSH to enable cross-node Mode B sharding'}
			class="btn btn-primary btn-xs"
			onclick={addPooledShardedSlot}
		>
			+ Add Pooled Sharded Slot
		</button>
		<button
			type="button"
			data-testid="coord-add-slot"
			class="btn btn-outline btn-xs"
			onclick={addSingleSlot}
		>
			+ Add Slot
		</button>
	{/snippet}

	<div class="mb-3 flex min-w-0 flex-col gap-2 rounded-lg border border-base-300 bg-base-100 p-3 text-xs">
		<div class="flex min-w-0 flex-wrap items-center gap-2">
			<span class="font-medium text-base-content/80">Mode B cluster readiness:</span>
			{#if shardingPlan?.coordinator_uuid}
				<UuidCopyPill
					uuid={shardingPlan.coordinator_uuid}
					label="coord"
					testId="coord-sharding-uuid"
				/>
			{/if}
			{#if shardingPlan?.link_badge}
				<span
					class="badge badge-sm h-auto border py-0.5 font-mono text-[11px] whitespace-normal [overflow-wrap:anywhere] {shardingPlan.link_warning
						? 'border-warning/45 bg-warning/15 text-warning'
						: 'border-success/40 bg-success/15 text-success'}"
				>
					LAN link: {shardingPlan.link_badge}
				</span>
			{/if}
			{#if typeof shardingPlan?.pooled_vram_gib === 'number' && shardingPlan.pooled_vram_gib > 0}
				<span
					class="badge badge-sm h-auto border border-primary/40 bg-primary/12 py-0.5 font-mono text-[11px] whitespace-normal text-primary [overflow-wrap:anywhere]"
				>
					pooled VRAM: {shardingPlan.pooled_vram_gib.toFixed(1)} GiB ({(
						shardingPlan.shard_nodes ?? candidateNodes
					).length} nodes)
				</span>
			{/if}
			{#if (shardingPlan?.rpc_cache_bytes ?? 0) > 0}
				<span
					class="badge badge-sm h-auto border border-base-300 bg-base-200 py-0.5 font-mono text-[11px] whitespace-normal text-base-content/75 [overflow-wrap:anywhere]"
				>
					rpc cache: {fmtShardBytes(shardingPlan?.rpc_cache_bytes)}
				</span>
			{/if}
		</div>

		<div class="text-[11px] text-base-content/65 [overflow-wrap:anywhere]">
			{#if canPoolShard}
				Workers participating in Mode B RPC sharding must list this coordinator UUID in
				<code class="font-mono">node.allowed_coordinators</code> (use Authorize Sharding under Nodes &amp; SSH).
			{:else}
				Single-node mode active. Pair a remote worker under Nodes &amp; SSH to unlock pooled Mode B cross-node model sharding.
			{/if}
		</div>

		{#if shardingPlan?.link_warning}
			<div
				data-testid="coord-sharding-link-warning"
				class="rounded-md border border-warning/40 bg-warning/10 px-2.5 py-1.5 text-[11px] text-warning [overflow-wrap:anywhere]"
			>
				{shardingPlan.link_warning}
			</div>
		{/if}
	</div>

	{#if effectiveSlots.length === 0}
		<div class="rounded-lg border border-base-300 bg-base-100 p-3 text-base-content/65 [overflow-wrap:anywhere]">
			No explicit coordinator slots configured yet (auto-detected single-node layout active). Click + Add Slot or + Add Pooled Sharded Slot to customize slot budgets and Mode B sharding.
		</div>
	{:else}
		<div class="flex min-w-0 flex-col gap-2.5">
			{#each effectiveSlots as slot, idx (idx)}
				<div
					data-testid="coord-slot-row-{idx}"
					class="flex min-w-0 flex-col gap-2.5 rounded-lg border bg-base-100 p-2.5 {slot.sharded
						? 'border-primary/45'
						: 'border-base-300'}"
				>
					<div class="grid min-w-0 grid-cols-1 items-end gap-2.5 sm:grid-cols-2 lg:grid-cols-6">
						<label class="flex min-w-0 flex-col gap-1">
							<span class="text-[11px] font-medium text-base-content/70">Slot Name</span>
							<input
								type="text"
								value={slot.name}
								oninput={(e) => updateSlotField(idx, 'name', e.currentTarget.value)}
								class="input input-bordered input-xs min-w-0 font-mono text-xs"
							/>
						</label>

						<label class="flex min-w-0 flex-col gap-1">
							<span class="text-[11px] font-medium text-base-content/70">Role</span>
							<select
								value={slot.role}
								onchange={(e) => updateSlotField(idx, 'role', e.currentTarget.value)}
								class="select select-bordered select-xs min-w-0 font-mono text-xs"
							>
								{#each ROLE_OPTIONS as rOpt (rOpt)}
									<option value={rOpt}>{rOpt}</option>
								{/each}
								{#if !ROLE_OPTIONS.includes(slot.role as (typeof ROLE_OPTIONS)[number])}
									<option value={slot.role}>{slot.role}</option>
								{/if}
							</select>
						</label>

						<label class="flex min-w-0 flex-col gap-1">
							<span class="text-[11px] font-medium text-base-content/70">Device Tier</span>
							<select
								value={slot.device}
								onchange={(e) => updateSlotField(idx, 'device', e.currentTarget.value)}
								class="select select-bordered select-xs min-w-0 font-mono text-xs"
							>
								<option value="gpu">gpu</option>
								<option value="hybrid">hybrid</option>
								<option value="cpu">cpu</option>
								<option value="nvme">nvme</option>
							</select>
						</label>

						<div class="flex min-w-0 flex-col gap-1">
							<span class="text-[11px] font-medium text-base-content/70">Placement</span>
							{#if slot.sharded}
								<div class="flex min-h-6 min-w-0 items-center">
									<span
										class="pill badge badge-xs h-auto border py-0.5 font-mono whitespace-normal [overflow-wrap:anywhere] {shardedBadge.classes}"
									>
										{shardedBadge.label} ({slot.shard_nodes.length} nodes)
									</span>
								</div>
							{:else}
								<select
									value={slot.node}
									onchange={(e) => updateSlotField(idx, 'node', e.currentTarget.value)}
									class="select select-bordered select-xs min-w-0 font-mono text-xs"
								>
									{#each nodesForSlot(slot) as nOpt (nOpt.name)}
										<option value={nOpt.name}>{nOpt.name}</option>
									{/each}
								</select>
							{/if}
						</div>

						<label class="flex min-w-0 flex-col gap-1">
							<span class="text-[11px] font-medium text-base-content/70">
								{slot.sharded ? 'Pooled Budget (GiB)' : 'Memory Budget (GiB)'}
							</span>
							<input
								type="number"
								min="0.5"
								step="0.5"
								value={slot.memory_gib}
								oninput={(e) => {
									const n = Number(e.currentTarget.value);
									if (Number.isFinite(n) && n >= 0.5) updateSlotField(idx, 'memory_gib', n);
								}}
								class="input input-bordered input-xs min-w-0 font-mono text-xs tabular-nums"
							/>
						</label>

						<label class="flex min-w-0 flex-col gap-1">
							<span class="text-[11px] font-medium text-base-content/70">Max Concurrency</span>
							<input
								type="number"
								min="1"
								max="64"
								step="1"
								value={slot.max_concurrency}
								oninput={(e) => {
									const n = Number(e.currentTarget.value);
									if (Number.isFinite(n) && n >= 1) {
										updateSlotField(idx, 'max_concurrency', Math.round(n));
									}
								}}
								class="input input-bordered input-xs min-w-0 font-mono text-xs tabular-nums"
							/>
						</label>
					</div>

					<div class="flex min-w-0 flex-wrap items-center justify-between gap-2 border-t border-base-300/60 pt-2">
						<div class="flex min-w-0 flex-wrap items-center gap-4">
							<label class="inline-flex min-w-0 items-center gap-1.5 text-xs">
								<input
									type="checkbox"
									class="toggle toggle-primary toggle-xs"
									checked={slot.keep_warm}
									onchange={(e) => updateSlotField(idx, 'keep_warm', e.currentTarget.checked)}
								/>
								<span class="text-[11px] [overflow-wrap:anywhere]">keep_warm</span>
							</label>

							<label class="inline-flex min-w-0 items-center gap-1.5 text-xs">
								<input
									type="checkbox"
									data-testid="coord-slot-sharded-toggle-{idx}"
									class="toggle toggle-primary toggle-xs"
									disabled={!slot.sharded && !canPoolShard}
									checked={slot.sharded}
									onchange={(e) => toggleSlotSharded(idx, e.currentTarget.checked)}
								/>
								<span class="text-[11px] font-medium [overflow-wrap:anywhere]">
									Cross-node sharded (Mode B)
								</span>
							</label>
						</div>

						<button
							type="button"
							class="btn btn-ghost btn-xs text-error"
							onclick={() => removeSlot(idx)}
						>
							Remove
						</button>
					</div>

					{#if slot.sharded}
						<div
							data-testid="coord-slot-shard-config-{idx}"
							class="flex min-w-0 flex-col gap-2 rounded-md border border-primary/30 bg-primary/5 p-2.5"
						>
							<div class="flex min-w-0 flex-wrap items-center justify-between gap-2">
								<span class="text-[11px] font-semibold text-base-content/85 [overflow-wrap:anywhere]">
									Participating shard_nodes (minimum 2 nodes; layer split scales by free VRAM):
								</span>
								<label class="inline-flex min-w-0 items-center gap-1.5 text-[11px]">
									<input
										type="checkbox"
										class="checkbox checkbox-xs"
										checked={slot.allow_cpu_shards}
										onchange={(e) =>
											updateSlotField(idx, 'allow_cpu_shards', e.currentTarget.checked)}
									/>
									<span class="font-mono [overflow-wrap:anywhere]">allow_cpu_shards</span>
								</label>
							</div>

							<div class="flex min-w-0 flex-wrap items-center gap-2">
								{#each nodesForSlot(slot) as nodeItem (nodeItem.name)}
									<label
										class="inline-flex min-w-0 items-center gap-1.5 rounded-md border px-2 py-1 font-mono text-[11px] {nodeItem.checked
											? 'border-primary/45 bg-primary/12 text-base-content'
											: 'border-base-300 bg-base-100 text-base-content/70'}"
									>
										<input
											type="checkbox"
											class="checkbox checkbox-primary checkbox-xs"
											checked={nodeItem.checked}
											disabled={nodeItem.checked && slot.shard_nodes.length <= 2}
											onchange={(e) =>
												toggleShardNode(idx, nodeItem.name, e.currentTarget.checked)}
										/>
										<span class="min-w-0 [overflow-wrap:anywhere]">
											{nodeItem.name}{nodeItem.gibLabel}
										</span>
									</label>
								{/each}
							</div>
						</div>
					{/if}
				</div>
			{/each}
		</div>
	{/if}
</CollapsibleCard>
