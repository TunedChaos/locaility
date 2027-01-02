<!-- dashboard/src/lib/components/control/WorkerSlotsHardwareCard.svelte -->
<script lang="ts">
	import FieldTierBadge from '$lib/components/control/FieldTierBadge.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import UuidCopyPill from '$lib/components/shell/UuidCopyPill.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { fmtShardBytes } from '$lib/utils/sharding_helpers';

	interface EditableWorkerSlot {
		name: string;
		role: string;
		device: string;
		memory_gib: number;
		max_concurrency: number;
		keep_warm: boolean;
		extra: Record<string, unknown>;
	}

	const allowDownloads = $derived(Boolean(controlStore.serverState?.allow_downloads));
	const allowRemoteHostPriv = $derived(Boolean(controlStore.serverState?.allow_remote_host_priv));
	const sharding = $derived(controlStore.serverState?.sharding ?? null);

	const effectiveSlots = $derived.by((): EditableWorkerSlot[] => {
		const raw = controlStore.getEffective<unknown[]>('slots', []);
		if (!Array.isArray(raw)) return [];
		return raw
			.filter((item): item is Record<string, unknown> => Boolean(item && typeof item === 'object'))
			.map((obj, idx) => {
				const {
					name,
					role,
					device,
					memory_gib,
					max_concurrency,
					keep_warm,
					...rest
				} = obj;
				return {
					name: typeof name === 'string' && name.trim() ? name : `slot${idx + 1}`,
					role: typeof role === 'string' && role.trim() ? role : 'general',
					device: typeof device === 'string' && device.trim() ? device : 'gpu',
					memory_gib: Number.isFinite(Number(memory_gib)) ? Number(memory_gib) : 8,
					max_concurrency: Number.isFinite(Number(max_concurrency))
						? Math.max(1, Math.round(Number(max_concurrency)))
						: 1,
					keep_warm: Boolean(keep_warm),
					extra: rest
				};
			});
	});

	function serializeSlots(rows: EditableWorkerSlot[]): Array<Record<string, unknown>> {
		return rows.map((r) => ({
			...r.extra,
			name: r.name.trim() || 'slot1',
			role: r.role.trim() || 'general',
			device: r.device,
			memory_gib: r.memory_gib,
			max_concurrency: r.max_concurrency,
			keep_warm: r.keep_warm
		}));
	}

	function updateSlotField<K extends keyof EditableWorkerSlot>(
		idx: number,
		field: K,
		value: EditableWorkerSlot[K]
	): void {
		const next = effectiveSlots.map((row, i) => (i === idx ? { ...row, [field]: value } : row));
		controlStore.setPatch('slots', serializeSlots(next));
	}

	function addSlot(): void {
		const nextNum = effectiveSlots.length + 1;
		const next: EditableWorkerSlot[] = [
			...effectiveSlots,
			{
				name: `slot${nextNum}`,
				role: 'general',
				device: 'gpu',
				memory_gib: 8,
				max_concurrency: 1,
				keep_warm: false,
				extra: {}
			}
		];
		controlStore.setPatch('slots', serializeSlots(next));
	}

	function removeSlot(idx: number): void {
		const next = effectiveSlots.filter((_, i) => i !== idx);
		controlStore.setPatch('slots', serializeSlots(next));
	}
</script>

<CollapsibleCard
	id="ctrl-worker-slots"
	title="Worker Slots &amp; Host Security Boundary ({controlStore.targetNode})"
	countBadge={`${effectiveSlots.length} slot${effectiveSlots.length === 1 ? '' : 's'}`}
>
	{#snippet headerActions()}
		<FieldTierBadge path="slots" />
		<button
			type="button"
			data-testid="worker-add-slot"
			class="btn btn-outline btn-xs"
			onclick={addSlot}
		>
			+ Add Slot
		</button>
	{/snippet}

	<div class="mb-3 flex min-w-0 flex-wrap items-center gap-2 rounded-lg border border-base-300 bg-base-100 px-3 py-2 text-xs">
		<span class="font-medium text-base-content/80">Worker startup capabilities:</span>
		<span
			class="badge badge-sm h-auto border py-0.5 font-mono text-[11px] whitespace-normal [overflow-wrap:anywhere] {allowDownloads
				? 'border-success/40 bg-success/15 text-success'
				: 'border-base-300 bg-base-200 text-base-content/65'}"
		>
			allow_downloads: {allowDownloads ? 'enabled' : 'disabled'}
		</span>
		<span
			class="badge badge-sm h-auto border py-0.5 font-mono text-[11px] whitespace-normal [overflow-wrap:anywhere] {allowRemoteHostPriv
				? 'border-warning/45 bg-warning/15 text-warning'
				: 'border-info/40 bg-info/15 text-info'}"
			title="Controls whether executable binary paths (server_bin, server_args, python, storage_pools) can be mutated over signed HTTP"
		>
			remote_host_priv: {allowRemoteHostPriv ? 'enabled' : 'locked (RCE guard)'}
		</span>
		{#if sharding}
			<span
				data-testid="worker-sharding-rpc-pill"
				class="badge badge-sm h-auto border py-0.5 font-mono text-[11px] whitespace-normal [overflow-wrap:anywhere] {sharding.rpc_server_available
					? 'border-success/40 bg-success/15 text-success'
					: 'border-warning/45 bg-warning/15 text-warning'}"
			>
				rpc_server: {sharding.rpc_server_available
					? sharding.rpc_server_bin || 'ready'
					: 'not found'}
			</span>
			<span
				data-testid="worker-sharding-allowlist-pill"
				class="badge badge-sm h-auto border py-0.5 font-mono text-[11px] whitespace-normal [overflow-wrap:anywhere] {(sharding.allowed_coordinators?.length ?? 0) > 0
					? 'border-success/40 bg-success/15 text-success'
					: 'border-warning/45 bg-warning/15 text-warning'}"
			>
				allowed_coordinators: {(sharding.allowed_coordinators?.length ?? 0) > 0
					? sharding.allowed_coordinators!.length
					: 'none (Mode B locked)'}
			</span>
			<span
				class="badge badge-sm h-auto border py-0.5 font-mono text-[11px] whitespace-normal [overflow-wrap:anywhere] {sharding.allow_experimental_distributed
					? 'border-info/40 bg-info/15 text-info'
					: 'border-base-300 bg-base-200 text-base-content/65'}"
			>
				experimental_distributed: {sharding.allow_experimental_distributed ? 'enabled' : 'disabled'}
			</span>
			<span
				class="badge badge-sm h-auto border border-base-300 bg-base-200 py-0.5 font-mono text-[11px] whitespace-normal text-base-content/70 [overflow-wrap:anywhere]"
			>
				rpc_cache: {fmtShardBytes(sharding.rpc_cache_bytes)}
			</span>
			{#if (sharding.protected_processes?.length ?? 0) > 0}
				<span
					class="badge badge-sm h-auto border border-info/35 bg-info/10 py-0.5 font-mono text-[11px] whitespace-normal text-info [overflow-wrap:anywhere]"
				>
					protected: {sharding.protected_processes!.join(', ')}
				</span>
			{/if}
			{#each sharding.allowed_coordinators ?? [] as coordUuid (coordUuid)}
				<UuidCopyPill uuid={coordUuid} label="allow" />
			{/each}
		{/if}
		<span class="text-[11px] text-base-content/60 [overflow-wrap:anywhere]">
			Startup privilege flags and Mode B coordinator allowlists are latched on the worker host and cannot be self-escalated over HTTP.
		</span>
	</div>

	{#if effectiveSlots.length === 0}
		<div class="rounded-lg border border-base-300 bg-base-100 p-3 text-base-content/65">
			No slots configured in worker config.json yet. Click + Add Slot to define GPU, Hybrid, CPU, or NVMe capacity.
		</div>
	{:else}
		<div class="flex flex-col gap-2.5">
			{#each effectiveSlots as slot, idx (idx)}
				<div
					data-testid="worker-slot-row-{idx}"
					class="grid min-w-0 grid-cols-1 items-end gap-2.5 rounded-lg border border-base-300 bg-base-100 p-2.5 sm:grid-cols-2 lg:grid-cols-6"
				>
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
							<option value="general">general</option>
							<option value="small">small</option>
							<option value="medium">medium</option>
							<option value="large">large</option>
							<option value="code">code</option>
							<option value="embedding">embedding</option>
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

					<label class="flex min-w-0 flex-col gap-1">
						<span class="text-[11px] font-medium text-base-content/70">Memory Budget (GiB)</span>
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

					<div class="flex flex-wrap items-center justify-between gap-2 pb-0.5">
						<label class="inline-flex items-center gap-1.5 text-xs">
							<input
								type="checkbox"
								class="toggle toggle-primary toggle-xs"
								checked={slot.keep_warm}
								onchange={(e) => updateSlotField(idx, 'keep_warm', e.currentTarget.checked)}
							/>
							<span class="text-[11px]">keep_warm</span>
						</label>
						<button
							type="button"
							class="btn btn-ghost btn-xs text-error"
							onclick={() => removeSlot(idx)}
						>
							Remove
						</button>
					</div>
				</div>
			{/each}
		</div>
	{/if}
</CollapsibleCard>
