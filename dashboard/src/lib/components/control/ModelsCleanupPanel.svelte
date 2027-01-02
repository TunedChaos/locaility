<!-- dashboard/src/lib/components/control/ModelsCleanupPanel.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';
	import FieldTierBadge from '$lib/components/control/FieldTierBadge.svelte';
	import CoordinatorSlotsShardingCard from '$lib/components/control/CoordinatorSlotsShardingCard.svelte';
	import StorageEnginesControlPanel from '$lib/components/control/StorageEnginesControlPanel.svelte';
	import WorkerSlotsHardwareCard from '$lib/components/control/WorkerSlotsHardwareCard.svelte';
	import ModelPrunePanel, {
		type PruneReport
	} from '$lib/components/models/ModelPrunePanel.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { controlApiPathsForTarget } from '$lib/utils/control_helpers';

	let syncBusy = $state(false);
	let syncMsg = $state<{ text: string; isError: boolean } | null>(null);
	let pruneLoading = $state(false);
	let pruneBusy = $state(false);
	let pruneReport = $state<PruneReport | null>(null);
	let pruneOpen = $state(false);
	let pruneMsg = $state<{ text: string; isError: boolean } | null>(null);

	const OPTIONAL_RUNTIME_NUMS: ReadonlyArray<{
		path: string;
		label: string;
		placeholder: string;
		min: number;
		max?: number;
		integer: boolean;
	}> = [
		{ path: 'threads', label: 'CPU Threads (threads)', placeholder: 'Auto (respects reserve)', min: 1, integer: true },
		{ path: 'nice', label: 'Process Nice Priority (nice)', placeholder: 'Default (0)', min: -20, max: 19, integer: true },
		{ path: 'load_timeout', label: 'Backend Load Timeout (s)', placeholder: 'Default', min: 1, integer: false },
		{ path: 'busy_timeout', label: 'Backend Busy Timeout (s)', placeholder: 'Default', min: 1, integer: true }
	];

	const configuredModelNames = $derived.by(() => {
		const rawModels = controlStore.serverState?.config?.models;
		if (Array.isArray(rawModels)) {
			return rawModels
				.map((m) => (m && typeof m === 'object' ? String((m as Record<string, unknown>).name ?? '') : ''))
				.filter(Boolean)
				.sort();
		}
		if (rawModels && typeof rawModels === 'object') return Object.keys(rawModels).sort();
		return Object.keys(gatewayStore.queue?.models ?? {}).sort();
	});

	const defaultModel = $derived(controlStore.getEffective<string | null>('default_model', null) ?? '');
	const runtime = $derived(controlStore.getEffective<string>('runtime', 'llama.cpp'));
	const noGpuPinning = $derived(Boolean(controlStore.getEffective('no_gpu_pinning', false)));
	const posture = $derived(controlStore.getEffective<string>('profile_posture', 'balanced'));
	const pruneUnused = $derived(Boolean(controlStore.getEffective('models_cleanup.prune_unused', true)));
	const windowDays = $derived(controlStore.getEffective<number>('models_cleanup.window_days', 30));
	const minRequests = $derived(controlStore.getEffective<number>('models_cleanup.min_requests', 1));

	function setOptionalNum(path: string, raw: string, integer = true): void {
		const trimmed = raw.trim();
		if (!trimmed) {
			controlStore.setPatch(path, null, null);
			return;
		}
		const n = Number(trimmed);
		if (Number.isFinite(n)) controlStore.setPatch(path, integer ? Math.round(n) : n, null);
	}

	async function runProfileSync(dryRun: boolean): Promise<void> {
		syncBusy = true;
		syncMsg = null;
		const res = await apiPost<{ outcome?: string }>('/admin/control/models', {
			action: 'profile_sync',
			dry_run: dryRun,
			force: true
		});
		syncBusy = false;
		if (res.ok) {
			syncMsg = {
				text: dryRun
					? 'Profile sync dry-run check succeeded (ready to sync SHA-256 verified bundle).'
					: `Synced remote profile registry (${res.data.outcome ?? 'ok'}).`,
				isError: false
			};
			if (!dryRun) await Promise.all([gatewayStore.fetchProfiles(true), controlStore.loadState()]);
		} else {
			syncMsg = { text: res.message, isError: true };
		}
	}

	async function runPruneDryRun(): Promise<void> {
		const modelsPath = controlApiPathsForTarget(controlStore.targetNode).models;
		pruneOpen = true;
		pruneLoading = true;
		pruneMsg = null;
		const res = await apiPost<{ report?: PruneReport }>(modelsPath, {
			action: 'prune',
			dry_run: true,
			window_days: Number(windowDays) || 30,
			min_requests: Number(minRequests) || 1
		});
		pruneLoading = false;
		if (res.ok) pruneReport = res.data.report ?? null;
		else pruneMsg = { text: res.message, isError: true };
	}

	async function applyPrune(mode: 'immediate' | 'stage_when_idle'): Promise<void> {
		if (pruneBusy) return;
		const target = controlStore.targetNode;
		const modelsPath = controlApiPathsForTarget(target).models;
		pruneBusy = true;
		pruneMsg = null;
		const res = await apiPost<{ removed?: string[]; staged?: { id: string } }>(modelsPath, {
			action: 'prune',
			dry_run: false,
			mode,
			window_days: Number(windowDays) || 30,
			min_requests: Number(minRequests) || 1
		});
		pruneBusy = false;
		if (res.ok) {
			const removed = res.data.removed ?? [];
			pruneMsg = {
				text: res.data.staged
					? 'Staged unused model prune for idle window.'
					: removed.length > 0
						? `Pruned unused model(s): ${removed.join(', ')}.`
						: 'No removable unused models found.',
				isError: false
			};
			await Promise.all([
				controlStore.loadState(target),
				gatewayStore.refreshCore(),
				gatewayStore.fetchProfiles(true),
				runPruneDryRun()
			]);
		} else {
			pruneMsg = { text: res.message, isError: true };
		}
	}
</script>

<div class="flex min-w-0 flex-col gap-4 text-xs">
	{#if controlStore.isRemoteTarget}
		<WorkerSlotsHardwareCard />
	{:else}
		<CoordinatorSlotsShardingCard />
	{/if}
	<CollapsibleCard
		id="ctrl-models-runtime"
		title={controlStore.isRemoteTarget ? `Worker Runtime & Process Defaults (${controlStore.targetNode})` : 'Local Runtime & Process Defaults'}
	>
		<div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="flex items-center gap-1.5 font-medium text-base-content/85">
						<span>Default Model</span>
						<span
							title="Auto finds the ideal model for each task at hand using empirical local scorecards, hardware fit, and third-party benchmarks."
							class="badge badge-ghost badge-xs cursor-help font-mono"
						>
							?
						</span>
					</span>
					<FieldTierBadge path="default_model" />
				</span>
				<select
					data-testid="default-model-select"
					title="Auto finds the ideal model for each task at hand using empirical local scorecards, hardware fit, and third-party benchmarks."
					value={defaultModel}
					onchange={(e) => controlStore.setPatch('default_model', e.currentTarget.value || null, null)}
					class="select select-bordered select-xs w-full min-w-0 font-mono text-xs"
				>
					<option
						value="auto"
						title="Finds the ideal model for each task at hand using empirical local scorecards, hardware fit, and third-party benchmarks."
					>
						Auto (finds the ideal model for each task at hand)
					</option>
					<option value="">(none)</option>
					{#each configuredModelNames as mName (mName)}
						{#if mName !== 'auto'}
							<option value={mName}>{mName}</option>
						{/if}
					{/each}
					{#if defaultModel && defaultModel !== 'auto' && !configuredModelNames.includes(defaultModel)}
						<option value={defaultModel}>{defaultModel}</option>
					{/if}
				</select>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Inference Runtime</span>
					<FieldTierBadge path="runtime" />
				</span>
				<select
					value={runtime}
					onchange={(e) => controlStore.setPatch('runtime', e.currentTarget.value, 'llama.cpp')}
					class="select select-bordered select-xs font-mono text-xs"
				>
					<option value="llama.cpp">llama.cpp</option>
					<option value="ik_llamacpp">ik_llamacpp (SIMD / MoE fork)</option>
					<option value="bitnet">bitnet (1.58-bit ternary CPU)</option>
					<option value="ktransformers">ktransformers (Hybrid MoE)</option>
					<option value="airllm">airllm (NVMe layer streamer)</option>
					<option value="vllm">vllm</option>
					<option value="sglang">sglang</option>
					<option value="mlx">mlx</option>
					<option value="static">static</option>
				</select>
			</label>

			{#each OPTIONAL_RUNTIME_NUMS as f (f.path)}
				<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
					<span class="flex flex-wrap items-center justify-between gap-1">
						<span class="font-medium text-base-content/85">{f.label}</span>
						<FieldTierBadge path={f.path} />
					</span>
					<input
						type="number"
						min={f.min}
						max={f.max}
						step="1"
						placeholder={f.placeholder}
						value={controlStore.getEffective<number | null>(f.path, null) ?? ''}
						oninput={(e) => setOptionalNum(f.path, e.currentTarget.value, f.integer)}
						class="input input-bordered input-xs font-mono text-xs tabular-nums"
					/>
				</label>
			{/each}

			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5 sm:col-span-2 lg:col-span-3">
				<div class="flex flex-col gap-0.5">
					<span class="font-medium text-base-content/85">Disable Automatic GPU Pinning (no_gpu_pinning)</span>
					<span class="text-[11px] text-base-content/60">Skips per-slot CUDA_VISIBLE_DEVICES / HIP_VISIBLE_DEVICES pinning when enabled.</span>
				</div>
				<div class="flex items-center gap-2">
					<FieldTierBadge path="no_gpu_pinning" />
					<input
						type="checkbox"
						class="toggle toggle-primary toggle-xs"
						checked={noGpuPinning}
						onchange={(e) => controlStore.setPatch('no_gpu_pinning', e.currentTarget.checked, false)}
					/>
				</div>
			</label>
		</div>
	</CollapsibleCard>

	<CollapsibleCard id="ctrl-models-posture" title="Profile Posture &amp; Remote Profile Registry">
		<div class="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-base-300 bg-base-100 p-3">
			<div class="flex flex-col gap-1">
				<div class="flex flex-wrap items-center gap-2">
					<span class="font-semibold text-base-content">Active Profile Optimization Posture</span>
					<FieldTierBadge path="profile_posture" />
				</div>
				<span class="text-[11px] text-base-content/65">Controls token budgets, reasoning effort, and temperature presets across configured model profiles.</span>
			</div>

			<div class="flex flex-wrap items-center gap-2">
				<div class="inline-flex overflow-hidden rounded-md border border-base-300 bg-base-200">
					{#each ['eco', 'balanced', 'quality'] as opt (opt)}
						<button
							type="button"
							aria-pressed={posture === opt}
							class="px-3 py-1 font-mono text-xs {posture === opt ? 'bg-primary font-medium text-primary-content' : 'text-base-content/75 hover:bg-base-300/60'}"
							onclick={() => controlStore.setPatch('profile_posture', opt, 'balanced')}
						>
							{opt}
						</button>
					{/each}
				</div>
				{#if !controlStore.isRemoteTarget}
					<button type="button" disabled={syncBusy} class="btn btn-outline btn-xs" onclick={() => void runProfileSync(true)}>Dry-Run Sync</button>
					<button type="button" disabled={syncBusy} class="btn btn-primary btn-xs" onclick={() => void runProfileSync(false)}>
						{syncBusy ? 'Syncing...' : 'Sync Remote Profile Registry'}
					</button>
				{/if}
			</div>
		</div>
		{#if syncMsg}
			<div class="mt-2.5 rounded-md border px-3 py-2 {syncMsg.isError ? 'border-error/45 bg-error/15 text-error' : 'border-success/40 bg-success/10 text-success'}">{syncMsg.text}</div>
		{/if}
	</CollapsibleCard>

	<CollapsibleCard id="ctrl-models-cleanup" title="Unused Model Cleanup &amp; Prune Dry-Run">
		{#snippet headerActions()}
			<button type="button" disabled={pruneLoading || pruneBusy} class="btn btn-outline btn-warning btn-xs" onclick={() => void runPruneDryRun()}>
				{pruneLoading ? 'Planning...' : 'Preview Unused Model Prune (Dry-Run)'}
			</button>
		{/snippet}

		<div class="mb-3 grid grid-cols-1 gap-3 sm:grid-cols-3">
			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex flex-col gap-0.5">
					<span class="font-medium text-base-content/85">Enable Unused Pruning</span>
					<FieldTierBadge path="models_cleanup.prune_unused" />
				</div>
				<input
					type="checkbox"
					class="toggle toggle-primary toggle-xs"
					checked={pruneUnused}
					onchange={(e) => controlStore.setPatch('models_cleanup.prune_unused', e.currentTarget.checked, true)}
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Lookback Window (days)</span>
					<FieldTierBadge path="models_cleanup.window_days" />
				</span>
				<input
					type="number"
					min="1"
					step="1"
					value={windowDays}
					oninput={(e) => {
						const v = Number(e.currentTarget.value);
						if (Number.isFinite(v) && v >= 1) controlStore.setPatch('models_cleanup.window_days', Math.round(v), 30);
					}}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Min Requests to Keep</span>
					<FieldTierBadge path="models_cleanup.min_requests" />
				</span>
				<input
					type="number"
					min="1"
					step="1"
					value={minRequests}
					oninput={(e) => {
						const v = Number(e.currentTarget.value);
						if (Number.isFinite(v) && v >= 1) controlStore.setPatch('models_cleanup.min_requests', Math.round(v), 1);
					}}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>
		</div>

		{#if pruneMsg}
			<div class="mb-3 rounded-md border px-3 py-2 {pruneMsg.isError ? 'border-error/45 bg-error/15 text-error' : 'border-success/40 bg-success/10 text-success'}">{pruneMsg.text}</div>
		{/if}

		{#if pruneOpen}
			<ModelPrunePanel loading={pruneLoading} busy={pruneBusy} report={pruneReport} onApply={(mode) => void applyPrune(mode)} />
		{/if}
	</CollapsibleCard>

	<StorageEnginesControlPanel />
</div>
