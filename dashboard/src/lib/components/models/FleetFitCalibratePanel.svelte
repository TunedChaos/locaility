<!-- dashboard/src/lib/components/models/FleetFitCalibratePanel.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { apiGet, apiPost } from '$lib/api/client';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import NodeBadge from '$lib/components/shell/NodeBadge.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { CpuCapsSummary, NodeStorageVolume } from '$lib/types/gateway';
	import { shouldSkipBackgroundAuxFetch } from '$lib/utils/format';
	import {
		formatTierBadge,
		summarizeCpuSimd,
		summarizeStorageVolumes
	} from '$lib/utils/view_helpers';

	interface CatalogItem {
		id: string;
		repo: string;
		tier_focus: string;
		engine: string;
		weight_gib: number;
		params_b: number;
		active_params_b: number;
		experts?: [number, number];
		ternary?: boolean;
		summary: string;
	}

	interface TierFit {
		mode: string;
		fits: boolean;
		vram_need_gib: number;
		ram_need_gib: number;
		disk_need_gib?: number;
		est_tok_s: number;
		recommended_runtime: string;
		preset?: Record<string, unknown>;
		rationale: string;
	}

	interface MatrixRow {
		node: string;
		model: string;
		weight_gib: number;
		is_moe: boolean;
		storage_tier: string;
		storage_read_mb_s: number;
		vram_budget_gib: number;
		ram_budget_gib: number;
		tiers: TierFit[];
	}

	interface FitResponse {
		local_cpu_caps?: CpuCapsSummary | null;
		local_storage?: NodeStorageVolume[];
		curated_catalog: CatalogItem[];
		matrix: MatrixRow[];
	}

	interface CalibCell {
		node: string;
		model: string;
		mode: string;
		runtime: string;
		arm_fingerprint: string;
		fits: boolean;
		installed: boolean;
		vram_need_gib: number;
		ram_need_gib: number;
		est_tok_s: number;
		skip_reason?: string | null;
	}

	interface CalibResponse {
		dry_run: boolean;
		seeded_priors?: number;
		cells: CalibCell[];
	}

	const BASE_TIER_ORDER = ['gpu', 'hybrid', 'cpu', 'nvme'] as const;
	const SHARDED_TIER_ORDER = ['gpu', 'sharded', 'hybrid', 'cpu', 'nvme'] as const;

	let fit = $state<FitResponse | null>(null);
	let calib = $state<CalibResponse | null>(null);
	let loading = $state(false);
	let error = $state('');
	let busy = $state(false);
	let calibBusy = $state(false);
	let calibNote = $state('');

	let targetModel = $state('');
	let weightGib = $state('');
	let expertCount = $state('');
	let expertUsedCount = $state('');

	const catalog = $derived(fit?.curated_catalog ?? []);
	const matrix = $derived(fit?.matrix ?? []);
	const visibleTiers = $derived(
		matrix.some((r) => r.tiers.some((t) => t.mode === 'sharded'))
			? SHARDED_TIER_ORDER
			: BASE_TIER_ORDER
	);
	const simdChips = $derived(summarizeCpuSimd(fit?.local_cpu_caps));
	const storageChips = $derived(summarizeStorageVolumes(fit?.local_storage));
	const calibCells = $derived(calib?.cells ?? []);
	const calibFitsCount = $derived(calibCells.filter((c) => c.fits).length);
	const calibInstalledFits = $derived(calibCells.filter((c) => c.fits && c.installed).length);

	function tierFor(row: MatrixRow, mode: string): TierFit | undefined {
		return row.tiers.find((t) => t.mode === mode);
	}

	function shardNodesLabel(cell?: TierFit): string | null {
		const raw = cell?.preset?.shard_nodes;
		if (!Array.isArray(raw) || raw.length === 0) return null;
		return (raw as string[]).join(' + ');
	}

	function parsePositiveNumber(v: string): number | undefined {
		const trimmed = v.trim();
		if (!trimmed) return undefined;
		const n = Number(trimmed);
		return Number.isFinite(n) && n > 0 ? n : undefined;
	}

	async function loadInitial(force = false): Promise<void> {
		if (shouldSkipBackgroundAuxFetch(force, gatewayStore.authRequired)) return;
		loading = true;
		error = '';
		const [fitRes, calRes] = await Promise.all([
			apiGet<FitResponse>('/admin/find/fit'),
			apiGet<CalibResponse>('/admin/bench/calibrate')
		]);
		loading = false;
		if (fitRes.ok) fit = fitRes.data;
		else error = fitRes.message;
		if (calRes.ok) calib = calRes.data;
	}

	async function evaluateCustomFit(): Promise<void> {
		busy = true;
		error = '';
		const body: Record<string, unknown> = {};
		if (targetModel.trim()) body.target = targetModel.trim();
		const w = parsePositiveNumber(weightGib);
		if (w !== undefined) body.weight_gib = w;
		const ec = parsePositiveNumber(expertCount);
		const eu = parsePositiveNumber(expertUsedCount);
		if (ec !== undefined && eu !== undefined) {
			body.expert_count = Math.round(ec);
			body.expert_used_count = Math.round(eu);
		}
		const res = await apiPost<FitResponse>('/admin/find/fit', body);
		busy = false;
		if (res.ok) fit = res.data;
		else error = res.message;
	}

	function resetProbe(): void {
		targetModel = '';
		weightGib = '';
		expertCount = '';
		expertUsedCount = '';
		void loadInitial(true);
	}

	function probeCatalogItem(item: CatalogItem): void {
		targetModel = item.repo;
		weightGib = String(item.weight_gib);
		expertCount = item.experts ? String(item.experts[0]) : '';
		expertUsedCount = item.experts ? String(item.experts[1]) : '';
		void evaluateCustomFit();
	}

	async function runCalibrate(seedPriors: boolean): Promise<void> {
		calibBusy = true;
		error = '';
		calibNote = '';
		const res = await apiPost<CalibResponse>('/admin/bench/calibrate', {
			seed_priors: seedPriors
		});
		calibBusy = false;
		if (res.ok) {
			calib = res.data;
			const total = res.data.cells.length;
			const fits = res.data.cells.filter((c) => c.fits).length;
			const ready = res.data.cells.filter((c) => c.fits && c.installed).length;
			calibNote = seedPriors
				? `Seeded ${res.data.seeded_priors ?? 0} cold-start physics scorecards (${ready} installed fit arm(s) across ${total} fleet cell(s)).`
				: `Dry-run matrix refreshed: ${fits} fitting cell(s) (${ready} installed locally) across ${total} node x mode arm(s).`;
			if (seedPriors) await gatewayStore.refreshCore();
		} else {
			error = res.message;
		}
	}

	onMount(() => {
		void loadInitial(false);
	});
</script>

<CollapsibleCard
	id="models-4tier-fit"
	title="4-Tier Fleet Fit Planner &amp; Calibration Matrix"
	countBadge={matrix.length > 0 ? `${matrix.length} target${matrix.length === 1 ? '' : 's'}` : null}
>
	<div class="flex min-w-0 flex-col gap-3.5 text-xs">
		{#if simdChips.length > 0 || storageChips.length > 0}
			<div class="flex min-w-0 flex-wrap items-center gap-1.5">
				<span class="text-[11px] font-medium text-base-content/65">Local host capabilities:</span>
				{#each simdChips as chip (chip)}
					<span class="badge badge-sm whitespace-normal [overflow-wrap:anywhere] border-info/35 bg-info/10 font-mono text-[11px] text-info">
						{chip}
					</span>
				{/each}
				{#each storageChips as vol (vol.key)}
					<span
						class="badge badge-sm whitespace-normal [overflow-wrap:anywhere] font-mono text-[11px] {vol.isSlow
							? 'border-warning/45 bg-warning/15 text-warning'
							: 'border-secondary/40 bg-secondary/12 text-secondary'}"
					>
						{vol.label}
					</span>
				{/each}
			</div>
		{/if}

		{#if error}
			<div class="rounded-md border border-error/45 bg-error/15 px-3 py-2 text-error [overflow-wrap:anywhere]" role="alert">
				{error}
			</div>
		{/if}

		<form
			class="flex min-w-0 flex-wrap items-end gap-2 rounded-lg border border-base-300/80 bg-base-100/75 p-2.5"
			onsubmit={(e) => {
				e.preventDefault();
				void evaluateCustomFit();
			}}
		>
			<label class="flex min-w-[180px] flex-1 flex-col gap-1">
				<span class="text-[11px] text-base-content/60">Model Alias or HF Repo (dry-run fit check, no download)</span>
				<input
					type="text"
					data-testid="fit-target-input"
					placeholder="unsloth/Qwen3-30B-A3B-GGUF:IQ4_NL"
					bind:value={targetModel}
					class="input input-bordered input-xs font-mono text-xs"
				/>
			</label>
			<label class="flex w-28 min-w-0 flex-col gap-1">
				<span class="text-[11px] text-base-content/60">Weight (GiB)</span>
				<input
					type="number"
					min="0.1"
					step="0.1"
					placeholder="16.2"
					bind:value={weightGib}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>
			<label class="flex w-24 min-w-0 flex-col gap-1">
				<span class="text-[11px] text-base-content/60">MoE Total</span>
				<input
					type="number"
					min="2"
					step="1"
					placeholder="128"
					bind:value={expertCount}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>
			<label class="flex w-24 min-w-0 flex-col gap-1">
				<span class="text-[11px] text-base-content/60">MoE Active</span>
				<input
					type="number"
					min="1"
					step="1"
					placeholder="8"
					bind:value={expertUsedCount}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>
			<div class="flex flex-wrap items-center gap-1.5">
				<button type="submit" disabled={busy || loading} class="btn btn-primary btn-xs">
					{busy ? 'Evaluating...' : 'Evaluate 4-Tier Fit'}
				</button>
				<button type="button" disabled={busy || loading} class="btn btn-ghost btn-xs" onclick={resetProbe}>
					Reset
				</button>
			</div>
		</form>

		<div class="overflow-x-auto rounded-lg border border-base-300 bg-base-100/80">
			<table class="table table-xs w-full">
				<thead>
					<tr>
						<th>node</th>
						<th>model</th>
						{#each visibleTiers as mode (mode)}
							<th>{formatTierBadge(mode).label}</th>
						{/each}
					</tr>
				</thead>
				<tbody>
					{#if loading && matrix.length === 0}
						<tr>
							<td colspan={visibleTiers.length + 2} class="py-4 text-center text-base-content/60">
								Evaluating 4-tier fleet fit...
							</td>
						</tr>
					{:else if matrix.length === 0}
						<tr>
							<td colspan={visibleTiers.length + 2} class="py-4 text-center text-base-content/60">
								{gatewayStore.authRequired
									? 'Admin token required to inspect fleet fit matrix.'
									: 'No configured or probed targets yet.'}
							</td>
						</tr>
					{:else}
						{#each matrix as row (`${row.node}:${row.model}`)}
							<tr>
								<td class="align-top">
									<NodeBadge node={row.node} />
									<div class="mt-1 font-mono text-[10px] text-base-content/60 [overflow-wrap:anywhere]">
										VRAM {row.vram_budget_gib}G / RAM {row.ram_budget_gib}G
									</div>
								</td>
								<td class="max-w-56 min-w-0 align-top">
									<div class="font-mono font-semibold text-base-content [overflow-wrap:anywhere]">
										{row.model}
									</div>
									<div class="mt-0.5 font-mono text-[11px] text-base-content/65">
										{row.weight_gib} GiB{row.is_moe ? ' | MoE' : ''}
									</div>
									<div class="font-mono text-[10px] text-base-content/55 [overflow-wrap:anywhere]">
										{row.storage_tier} ({Math.round(row.storage_read_mb_s)} MB/s)
									</div>
								</td>
								{#each visibleTiers as mode (mode)}
									<td class="min-w-[140px] align-top">
										{#if tierFor(row, mode)}
											<div class="flex min-w-0 flex-col gap-0.5">
												<div class="flex flex-wrap items-center gap-1">
													<span
														class="badge badge-xs font-mono {tierFor(row, mode)?.fits
															? 'border-success/45 bg-success/15 text-success'
															: 'border-base-300 bg-base-200 text-base-content/55'}"
													>
														{tierFor(row, mode)?.fits ? 'FIT' : 'SKIP'}
													</span>
													<span class="font-mono text-[11px] text-base-content/80 [overflow-wrap:anywhere]">
														{tierFor(row, mode)?.recommended_runtime}
													</span>
												</div>
												<div class="font-mono text-[10px] text-base-content/65 tabular-nums">
													V {tierFor(row, mode)?.vram_need_gib}G | R {tierFor(row, mode)?.ram_need_gib}G
												</div>
												{#if shardNodesLabel(tierFor(row, mode))}
													<div class="font-mono text-[10px] text-primary [overflow-wrap:anywhere]">
														nodes: {shardNodesLabel(tierFor(row, mode))}
													</div>
												{/if}
												{#if tierFor(row, mode)?.fits}
													<div class="font-mono text-[11px] font-medium text-accent tabular-nums">
														~{tierFor(row, mode)?.est_tok_s} tok/s
													</div>
												{/if}
												<div class="text-[10px] leading-snug text-base-content/55 [overflow-wrap:anywhere]">
													{tierFor(row, mode)?.rationale}
												</div>
											</div>
										{:else}
											<span class="text-base-content/40">-</span>
										{/if}
									</td>
								{/each}
							</tr>
						{/each}
					{/if}
				</tbody>
			</table>
		</div>

		{#if catalog.length > 0}
			<div class="flex min-w-0 flex-col gap-2">
				<span class="font-semibold text-base-content/85">
					Curated Non-GPU, Sparse MoE, 1.58-Bit Ternary &amp; NVMe Reference Catalog
				</span>
				<div class="grid min-w-0 grid-cols-1 gap-2.5 md:grid-cols-2 xl:grid-cols-4">
					{#each catalog as item (item.id)}
						<div class="flex min-w-0 flex-col justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
							<div class="flex min-w-0 flex-col gap-1">
								<div class="flex min-w-0 flex-wrap items-center justify-between gap-1.5">
									<span class="pill badge badge-xs font-mono {formatTierBadge(item.tier_focus).classes}">
										{formatTierBadge(item.tier_focus).label}
									</span>
									<span class="badge badge-xs border-base-300 bg-base-200 font-mono text-[10px]">
										{item.engine}
									</span>
								</div>
								<div class="font-mono text-xs font-semibold text-base-content [overflow-wrap:anywhere]">
									{item.repo}
								</div>
								<div class="font-mono text-[11px] text-base-content/65">
									{item.weight_gib} GiB | {item.params_b}B total ({item.active_params_b}B active)
								</div>
								<p class="text-[11px] leading-snug text-base-content/70 [overflow-wrap:anywhere]">
									{item.summary}
								</p>
							</div>
							<button
								type="button"
								disabled={busy}
								class="btn btn-outline btn-xs w-full"
								onclick={() => probeCatalogItem(item)}
							>
								Probe Fit Across Fleet
							</button>
						</div>
					{/each}
				</div>
			</div>
		{/if}

		<div class="flex min-w-0 flex-wrap items-center justify-between gap-2.5 rounded-lg border border-base-300 bg-base-100/80 p-3">
			<div class="flex min-w-0 flex-col gap-0.5">
				<span class="font-semibold text-base-content">
					Multi-Node x 4-Tier Calibration Matrix &amp; Physics Prior Seeding
				</span>
				<span class="text-[11px] text-base-content/65 [overflow-wrap:anywhere]">
					{calibCells.length > 0
						? `${calibCells.length} node x mode cell(s): ${calibFitsCount} hardware-feasible, ${calibInstalledFits} installed and ready to seed.`
						: 'Preview feasible (node, model, mode) arms or seed physics-based cold-start tok/s priors into bandit scorecards.'}
				</span>
			</div>
			<div class="flex flex-wrap items-center gap-1.5">
				<button
					type="button"
					disabled={calibBusy}
					class="btn btn-outline btn-xs"
					onclick={() => void runCalibrate(false)}
				>
					{calibBusy ? 'Working...' : 'Preview Calibration Matrix'}
				</button>
				<button
					type="button"
					data-testid="seed-physics-priors-btn"
					disabled={calibBusy}
					class="btn btn-primary btn-xs"
					onclick={() => void runCalibrate(true)}
				>
					Seed Physics Scorecards
				</button>
			</div>
		</div>

		{#if calibNote}
			<div class="rounded-md border border-success/40 bg-success/10 px-3 py-2 text-success [overflow-wrap:anywhere]">
				{calibNote}
			</div>
		{/if}
	</div>
</CollapsibleCard>
