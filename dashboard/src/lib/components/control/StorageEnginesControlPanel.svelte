<!-- dashboard/src/lib/components/control/StorageEnginesControlPanel.svelte -->
<script lang="ts">
	import FieldTierBadge from '$lib/components/control/FieldTierBadge.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { controlStore } from '$lib/stores/control.svelte';

	interface StoragePoolSpec {
		path: string;
		allow_rotational?: boolean;
		max_concurrent_streams?: number;
		min_read_mb_s?: number;
	}

	type PoolMap = Record<string, StoragePoolSpec>;

	let editingKey = $state<string | null>(null);
	let poolName = $state('');
	let poolPath = $state('');
	let poolMinRead = $state('');
	let poolStreams = $state('1');
	let poolRotational = $state(false);
	let formNote = $state<{ text: string; isError: boolean } | null>(null);

	const cgroupSandbox = $derived(
		Boolean(controlStore.getEffective('resources.cgroup_sandbox', true))
	);
	const maxSwapDelta = $derived(
		controlStore.getEffective<number>('resources.max_swap_delta_gib', 2.0)
	);
	const pools = $derived(controlStore.getEffective<PoolMap>('storage_pools', {}) ?? {});
	const poolEntries = $derived(
		Object.entries(pools).sort(([a], [b]) => a.localeCompare(b))
	);

	const formValid = $derived(
		/^[A-Za-z0-9._-]{1,48}$/.test(poolName.trim()) &&
			poolPath.trim().startsWith('/') &&
			(poolMinRead.trim() === '' ||
				(Number.isFinite(Number(poolMinRead)) && Number(poolMinRead) >= 0)) &&
			Number.isFinite(Number(poolStreams)) &&
			Number(poolStreams) >= 1
	);

	function handleSwapInput(raw: string): void {
		const trimmed = raw.trim();
		const parsed = Number(trimmed);
		if (!trimmed || !Number.isFinite(parsed) || parsed < 0.25) return;
		controlStore.setPatch('resources.max_swap_delta_gib', parsed, 2.0);
	}

	function startEdit(key: string): void {
		const pool = pools[key];
		if (!pool) return;
		editingKey = key;
		poolName = key;
		poolPath = pool.path ?? '';
		poolMinRead = pool.min_read_mb_s !== undefined ? String(pool.min_read_mb_s) : '';
		poolStreams = String(pool.max_concurrent_streams ?? 1);
		poolRotational = Boolean(pool.allow_rotational);
		formNote = null;
	}

	function resetForm(): void {
		editingKey = null;
		poolName = '';
		poolPath = '';
		poolMinRead = '';
		poolStreams = '1';
		poolRotational = false;
		formNote = null;
	}

	function savePool(): void {
		if (!formValid) {
			formNote = {
				text: 'Enter an alphanumeric pool name, absolute path, and valid stream limits.',
				isError: true
			};
			return;
		}
		const key = poolName.trim();
		const next: PoolMap = { ...pools };
		if (editingKey && editingKey !== key) {
			delete next[editingKey];
		}
		const spec: StoragePoolSpec = {
			path: poolPath.trim(),
			allow_rotational: poolRotational,
			max_concurrent_streams: Math.max(1, Math.round(Number(poolStreams)))
		};
		if (poolMinRead.trim() !== '') {
			spec.min_read_mb_s = Number(poolMinRead);
		}
		next[key] = spec;
		controlStore.setPatch('storage_pools', next, {});
		resetForm();
		formNote = {
			text: `Staged storage pool '${key}' in draft configuration.`,
			isError: false
		};
	}

	function removePool(key: string): void {
		const next: PoolMap = { ...pools };
		delete next[key];
		controlStore.setPatch('storage_pools', next, {});
		if (editingKey === key) resetForm();
		formNote = {
			text: `Removed storage pool '${key}' in draft configuration.`,
			isError: false
		};
	}
</script>

<CollapsibleCard
	id="ctrl-models-storage-engines"
	title="4-Tier Thrash Guard, NVMe Storage Pools &amp; Specialized Engines"
	countBadge={poolEntries.length > 0 ? `${poolEntries.length} pool${poolEntries.length === 1 ? '' : 's'}` : null}
>
	<div class="flex min-w-0 flex-col gap-3.5 text-xs">
		<div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
			<label class="flex min-w-0 items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex min-w-0 flex-col gap-0.5">
					<span class="font-medium text-base-content/85 [overflow-wrap:anywhere]">
						Linux User Cgroup v2 Thrash Sandbox
					</span>
					<span class="text-[11px] text-base-content/60 [overflow-wrap:anywhere]">
						Wraps Tier 4 NVMe loads in MemoryHigh + MemorySwapMax=0 + ionice idle-best-effort.
					</span>
					<FieldTierBadge path="resources.cgroup_sandbox" />
				</div>
				<input
					type="checkbox"
					data-testid="cgroup-sandbox-toggle"
					class="toggle toggle-primary toggle-xs shrink-0"
					checked={cgroupSandbox}
					onchange={(e) =>
						controlStore.setPatch('resources.cgroup_sandbox', e.currentTarget.checked, true)}
				/>
			</label>

			<label class="flex min-w-0 flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Max Swap Spike Circuit Breaker (GiB)</span>
					<FieldTierBadge path="resources.max_swap_delta_gib" />
				</span>
				<input
					type="number"
					data-testid="max-swap-delta-input"
					min="0.25"
					step="0.25"
					value={maxSwapDelta}
					oninput={(e) => handleSwapInput(e.currentTarget.value)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
				<span class="text-[11px] text-base-content/60 [overflow-wrap:anywhere]">
					Monitor automatically evicts active NVMe streaming slots if swap grows past this delta.
				</span>
			</label>
		</div>

		<div class="flex min-w-0 flex-col gap-2.5 rounded-lg border border-base-300 bg-base-100 p-3">
			<div class="flex min-w-0 flex-wrap items-center justify-between gap-2">
				<div class="flex min-w-0 flex-wrap items-center gap-2">
					<span class="font-semibold text-base-content">Named Fast-Storage Pools (storage_pools)</span>
					<FieldTierBadge path="storage_pools" />
				</div>
				<span class="text-[11px] text-base-content/60">
					1 active streamer per physical drive by default; rotational HDDs refused unless overridden.
				</span>
			</div>

			{#if poolEntries.length === 0}
				<div class="rounded-md border border-base-300/70 bg-base-200/50 px-3 py-2 text-base-content/65">
					No explicit storage_pools configured. NVMe tier loads inspect the default model cache volume.
				</div>
			{:else}
				<div class="flex min-w-0 flex-col gap-1.5">
					{#each poolEntries as [key, pool] (key)}
						<div
							data-testid="storage-pool-row"
							class="flex min-w-0 flex-wrap items-center gap-2 rounded-md border border-base-300/80 bg-base-200/60 px-2.5 py-2"
						>
							<span class="font-mono font-semibold text-base-content [overflow-wrap:anywhere]">
								{key}
							</span>
							<span class="min-w-0 flex-1 font-mono text-[11px] text-base-content/75 [overflow-wrap:anywhere]">
								{pool.path}
							</span>
							<span class="badge badge-sm whitespace-normal border-base-300 bg-base-100 font-mono text-[11px]">
								max {pool.max_concurrent_streams ?? 1} stream(s)
							</span>
							{#if pool.min_read_mb_s !== undefined}
								<span class="badge badge-sm whitespace-normal border-info/40 bg-info/10 font-mono text-[11px] text-info">
									min {pool.min_read_mb_s} MB/s
								</span>
							{/if}
							<span
								class="badge badge-sm whitespace-normal font-mono text-[11px] {pool.allow_rotational
									? 'border-warning/45 bg-warning/15 text-warning'
									: 'border-success/40 bg-success/15 text-success'}"
							>
								{pool.allow_rotational ? 'rotational allowed' : 'non-rotational only'}
							</span>
							<div class="ml-auto flex items-center gap-1">
								<button type="button" class="btn btn-ghost btn-xs" onclick={() => startEdit(key)}>
									Edit
								</button>
								<button
									type="button"
									class="btn btn-ghost btn-xs text-error"
									onclick={() => removePool(key)}
								>
									Remove
								</button>
							</div>
						</div>
					{/each}
				</div>
			{/if}

			<form
				class="grid min-w-0 grid-cols-1 gap-2.5 pt-1 sm:grid-cols-2 lg:grid-cols-4"
				onsubmit={(e) => {
					e.preventDefault();
					savePool();
				}}
			>
				<label class="flex min-w-0 flex-col gap-1">
					<span class="text-[11px] text-base-content/65">Pool Name</span>
					<input
						type="text"
						placeholder="nvme-fast"
						bind:value={poolName}
						class="input input-bordered input-xs font-mono text-xs"
					/>
				</label>
				<label class="flex min-w-0 flex-col gap-1 sm:col-span-1 lg:col-span-2">
					<span class="text-[11px] text-base-content/65">Absolute Mount / Directory Path</span>
					<input
						type="text"
						placeholder="/mnt/nvme0/locaility-models"
						bind:value={poolPath}
						class="input input-bordered input-xs font-mono text-xs"
					/>
				</label>
				<label class="flex min-w-0 flex-col gap-1">
					<span class="text-[11px] text-base-content/65">Min Read Floor (MB/s)</span>
					<input
						type="number"
						min="0"
						step="50"
						placeholder="1500 (optional)"
						bind:value={poolMinRead}
						class="input input-bordered input-xs font-mono text-xs tabular-nums"
					/>
				</label>
				<label class="flex min-w-0 flex-col gap-1">
					<span class="text-[11px] text-base-content/65">Max Concurrent Streams</span>
					<input
						type="number"
						min="1"
						max="8"
						step="1"
						bind:value={poolStreams}
						class="input input-bordered input-xs font-mono text-xs tabular-nums"
					/>
				</label>
				<label class="flex min-w-0 items-center gap-2 pt-3">
					<input
						type="checkbox"
						bind:checked={poolRotational}
						class="checkbox checkbox-warning checkbox-xs"
					/>
					<span class="text-[11px] text-base-content/75 [overflow-wrap:anywhere]">
						Allow rotational disk override (not recommended)
					</span>
				</label>
				<div class="flex flex-wrap items-center gap-1.5 pt-2 sm:col-span-2">
					<button type="submit" disabled={!formValid} class="btn btn-primary btn-xs">
						{editingKey ? 'Update Storage Pool' : 'Add Storage Pool'}
					</button>
					{#if editingKey}
						<button type="button" class="btn btn-ghost btn-xs" onclick={resetForm}>
							Cancel
						</button>
					{/if}
				</div>
			</form>

			{#if formNote}
				<div
					class="rounded-md border px-2.5 py-1.5 text-xs [overflow-wrap:anywhere] {formNote.isError
						? 'border-error/45 bg-error/15 text-error'
						: 'border-info/40 bg-info/10 text-info'}"
				>
					{formNote.text}
				</div>
			{/if}
		</div>

		<div class="grid min-w-0 grid-cols-1 gap-2 rounded-lg border border-base-300/80 bg-base-200/50 p-3 sm:grid-cols-2 lg:grid-cols-5">
			<div class="min-w-0 rounded border border-base-300 bg-base-100 p-2">
				<div class="font-mono font-semibold text-success">llamacpp</div>
				<p class="mt-0.5 text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
					Tier 1-4 universal GGUF engine (VRAM, MoE CPU expert offload, RAM, or mmap NVMe).
				</p>
			</div>
			<div class="min-w-0 rounded border border-base-300 bg-base-100 p-2">
				<div class="font-mono font-semibold text-info">ik_llamacpp</div>
				<p class="mt-0.5 text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
					Tier 2-3 SIMD-tuned GGUF fork for IQ4_NL CPU quantization and fast MoE CPU splits.
				</p>
			</div>
			<div class="min-w-0 rounded border border-base-300 bg-base-100 p-2">
				<div class="font-mono font-semibold text-warning">bitnet</div>
				<p class="mt-0.5 text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
					Tier 3 1.58-bit ternary CPU runtime for ultra-compact RAM footprints and laptops.
				</p>
			</div>
			<div class="min-w-0 rounded border border-base-300 bg-base-100 p-2">
				<div class="font-mono font-semibold text-info">ktransformers</div>
				<p class="mt-0.5 text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
					Tier 2 AMX/AVX-512 MoE CPU-expert + GPU-attention engine (&lt;state_dir&gt;/tools/ktransformers).
				</p>
			</div>
			<div class="min-w-0 rounded border border-base-300 bg-base-100 p-2">
				<div class="font-mono font-semibold text-secondary">airllm</div>
				<p class="mt-0.5 text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
					Tier 4 layer-by-layer NVMe shard streamer (&lt;state_dir&gt;/tools/airllm) for 70B+ models.
				</p>
			</div>
		</div>
	</div>
</CollapsibleCard>
