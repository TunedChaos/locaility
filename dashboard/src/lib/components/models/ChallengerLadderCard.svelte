<!-- dashboard/src/lib/components/models/ChallengerLadderCard.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { apiGet, apiPost } from '$lib/api/client';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { shouldSkipBackgroundAuxFetch } from '$lib/utils/format';

	interface DecideArm {
		model: string;
		node: string;
		slot: string | null;
		model_tier: string;
		active_compute_gib: number;
		est_memory_gib: number;
		qualifies: boolean;
		qualify_note: string;
		posterior_mean: number;
		posterior_lcb: number;
		total_runs: number;
		est_tok_s: number;
		t_swap_s: number;
		expected_cost_usd: number;
		selected: boolean;
	}

	interface DecideResult {
		effective_profile?: string;
		inferred_task: string;
		inferred_tier: string;
		input_tokens: number;
		signals: string[];
		quality_floor: number;
		selected_model: string | null;
		routing_source: string;
		expected_cost_usd: number | null;
		direct_cloud_cost_usd: number | null;
		reason: string;
		arms: DecideArm[];
	}

	interface Challenger {
		name: string;
		source: string;
		hf_repo?: string | null;
		challenger_kind?: string;
		target_tier?: string;
		memory_savings_pct?: number | null;
		external_score: number;
		download_gib: number;
		est_memory_gib: number;
		fits_memory: boolean;
		fits_disk: boolean;
		fits_slot?: string | null;
		dry_run_command: string;
	}

	interface ChallengerRole {
		role: string;
		candidates: Challenger[];
	}

	interface ChallengersResult {
		target_node: string;
		memory_budget_gib: number;
		usable_disk_gib: number;
		roles: ChallengerRole[];
	}

	interface BenchRun {
		model: string;
		model_tier: string;
		active_compute_gib: number;
		pass_rate: number;
		tok_s: number;
		cases_passed: number;
		cases_run: number;
	}

	interface BenchRole {
		role: string;
		target_tier: string;
		ordered_models: string[];
		minimal_sufficient_winner?: string | null;
		promoted: boolean;
		runs: BenchRun[];
	}

	interface BenchResult {
		dry_run: boolean;
		quality_floor: number;
		roles: BenchRole[];
	}

	const ROLE_OPTIONS = ['all', 'triage', 'writing', 'code', 'reasoning'] as const;

	let prompt = $state('');
	let task = $state('');
	let urgency = $state('normal');
	let optimize = $state('');
	let allowSwap = $state(true);
	let decide = $state<DecideResult | null>(null);
	let decideBusy = $state(false);
	let decideError = $state('');

	let role = $state('all');
	let cases = $state(2);
	let autoPromote = $state(false);
	let challengers = $state<ChallengersResult | null>(null);
	let challengersBusy = $state(false);
	let challengersError = $state('');

	let bench = $state<BenchResult | null>(null);
	let benchBusy = $state(false);
	let benchError = $state('');

	const num = (v: number | null | undefined, d = 2): string =>
		v === null || v === undefined || Number.isNaN(v) ? '-' : v.toFixed(d);
	const pct = (v: number): string => `${(v * 100).toFixed(1)}%`;

	function kindBadgeClass(kind?: string): string {
		if (kind === 'tier_gap_fill') return 'border-info/45 bg-info/15 text-info';
		if (kind === 'efficiency_pareto') return 'border-success/45 bg-success/15 text-success';
		if (kind === 'quality_upgrade') return 'border-primary/45 bg-primary/15 text-primary';
		return 'border-base-300 bg-base-200 text-base-content/70';
	}

	async function runDecide(): Promise<void> {
		if (decideBusy) return;
		decideBusy = true;
		decideError = '';
		const res = await apiPost<DecideResult>('/admin/router/decide', {
			prompt,
			task: task.trim() || undefined,
			urgency,
			optimize: optimize || undefined,
			allow_swap: allowSwap
		});
		decideBusy = false;
		if (res.ok) decide = res.data;
		else decideError = res.message;
	}

	async function loadChallengers(): Promise<void> {
		if (challengersBusy) return;
		challengersBusy = true;
		challengersError = '';
		const res = await apiGet<ChallengersResult>(
			`/admin/find/challengers?role=${encodeURIComponent(role)}&source=leaderboard`
		);
		challengersBusy = false;
		if (res.ok) challengers = res.data;
		else challengersError = res.message;
	}

	async function runChallenge(dryRun: boolean): Promise<void> {
		if (benchBusy) return;
		benchBusy = true;
		benchError = '';
		const res = await apiPost<BenchResult>('/admin/bench/challenge', {
			role,
			cases,
			dry_run: dryRun,
			promote: !dryRun && autoPromote,
			full: false
		});
		benchBusy = false;
		if (res.ok) {
			bench = res.data;
			if (!dryRun) await gatewayStore.refreshCore();
		} else {
			benchError = res.message;
		}
	}

	onMount(() => {
		if (shouldSkipBackgroundAuxFetch(false, gatewayStore.authRequired)) return;
		void runChallenge(true);
	});
</script>

<CollapsibleCard
	id="models-challenger-ladder"
	title="Efficiency Challengers, Decision Tester &amp; Ascending Quick-Bench"
>
	<div data-testid="challenger-ladder-card" class="flex w-full min-w-0 flex-col gap-4 text-xs">
		<section class="flex min-w-0 flex-col gap-2 rounded-lg border border-base-300/80 bg-base-100/75 p-2.5">
			<div class="font-semibold text-base-content/85">Prompt &amp; Task Routing Decision Tester</div>
			<div class="flex min-w-0 flex-wrap items-end gap-2">
				<label class="flex min-w-[200px] flex-1 flex-col gap-1">
					<span class="text-[11px] text-base-content/60">Sample prompt (dry-run signal &amp; cost preview)</span>
					<textarea
						data-testid="decide-prompt-input"
						class="textarea textarea-bordered w-full font-mono text-xs"
						rows="2"
						placeholder="Extract status and latency fields from ```json ... ```"
						bind:value={prompt}
					></textarea>
				</label>
				<label class="flex w-32 min-w-0 flex-col gap-1">
					<span class="text-[11px] text-base-content/60">Task hint</span>
					<input
						type="text"
						class="input input-bordered input-xs font-mono text-xs"
						placeholder="auto"
						bind:value={task}
					/>
				</label>
				<label class="flex w-32 min-w-0 flex-col gap-1">
					<span class="text-[11px] text-base-content/60">Urgency</span>
					<select class="select select-bordered select-xs font-mono text-xs" bind:value={urgency}>
						<option value="interactive">interactive</option>
						<option value="normal">normal</option>
						<option value="background">background</option>
					</select>
				</label>
				<label class="flex w-36 min-w-0 flex-col gap-1">
					<span class="text-[11px] text-base-content/60">Optimize</span>
					<select
						data-testid="decide-optimize-select"
						class="select select-bordered select-xs font-mono text-xs"
						bind:value={optimize}
					>
						<option value="">auto (config)</option>
						<option value="balanced">balanced</option>
						<option value="accuracy">accuracy</option>
						<option value="speed">speed</option>
						<option value="cost">cost</option>
						<option value="eco">eco</option>
					</select>
				</label>
				<label class="flex cursor-pointer items-center gap-1.5 pb-1">
					<input type="checkbox" class="toggle toggle-xs" bind:checked={allowSwap} />
					<span class="text-[11px] text-base-content/75">allow swap</span>
				</label>
				<button
					type="button"
					data-testid="router-decide-btn"
					class="btn btn-primary btn-xs"
					disabled={decideBusy}
					onclick={runDecide}
				>
					{decideBusy ? 'Evaluating...' : 'Test Decision'}
				</button>
			</div>

			{#if decideError}
				<div class="rounded border border-error/45 bg-error/15 px-2.5 py-1.5 text-error [overflow-wrap:anywhere]">
					{decideError}
				</div>
			{/if}

			{#if decide}
				<div class="flex min-w-0 flex-wrap items-center gap-1.5">
					{#if decide.effective_profile}
						<span
							data-testid="decide-profile-badge"
							class="badge badge-sm whitespace-normal [overflow-wrap:anywhere] badge-primary badge-outline font-mono"
						>
							profile={decide.effective_profile}
						</span>
					{/if}
					<span class="badge badge-sm whitespace-normal [overflow-wrap:anywhere] badge-outline font-mono">
						tier={decide.inferred_tier}
					</span>
					<span class="badge badge-sm whitespace-normal [overflow-wrap:anywhere] badge-outline font-mono">
						task={decide.inferred_task}
					</span>
					<span class="badge badge-sm whitespace-normal [overflow-wrap:anywhere] badge-outline font-mono">
						floor={pct(decide.quality_floor)}
					</span>
					<span class="badge badge-sm whitespace-normal [overflow-wrap:anywhere] badge-outline font-mono">
						source={decide.routing_source}
					</span>
					{#each decide.signals as sig (sig)}
						<span class="badge badge-xs whitespace-normal [overflow-wrap:anywhere] badge-ghost font-mono">
							{sig}
						</span>
					{/each}
				</div>
				<div class="text-[11px] text-base-content/70 [overflow-wrap:anywhere]">{decide.reason}</div>
				<div data-testid="decide-arms-table" class="min-w-0 overflow-x-auto">
					<table class="table table-xs w-full">
						<thead>
							<tr>
								<th>Model</th>
								<th>Node / Slot</th>
								<th>Tier</th>
								<th>Act GiB</th>
								<th>Qualifies</th>
								<th>Mean / LCB</th>
								<th>tok/s</th>
								<th>Swap</th>
								<th>E[Cost]</th>
							</tr>
						</thead>
						<tbody>
							{#each decide.arms as arm (`${arm.node}:${arm.model}`)}
								<tr class={!arm.qualifies ? 'opacity-55' : ''}>
									<td class="font-mono [overflow-wrap:anywhere]">
										{arm.model}
										{#if arm.selected}
											<span class="badge badge-primary badge-xs ml-1 whitespace-normal">winner</span>
										{/if}
									</td>
									<td class="font-mono [overflow-wrap:anywhere]">
										{arm.node}{arm.slot ? `/${arm.slot}` : ''}
									</td>
									<td class="font-mono">{arm.model_tier}</td>
									<td class="font-mono tabular-nums">{num(arm.active_compute_gib, 1)}</td>
									<td>
										<span
											class="badge badge-xs whitespace-normal [overflow-wrap:anywhere] {arm.qualifies
												? 'badge-success'
												: 'badge-warning'}"
										>
											{arm.qualify_note}
										</span>
									</td>
									<td class="font-mono tabular-nums">
										{pct(arm.posterior_mean)} / {pct(arm.posterior_lcb)}
									</td>
									<td class="font-mono tabular-nums">{num(arm.est_tok_s, 1)}</td>
									<td class="font-mono tabular-nums">{num(arm.t_swap_s, 1)}s</td>
									<td class="font-mono tabular-nums">${num(arm.expected_cost_usd, 4)}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
		</section>

		<section class="flex min-w-0 flex-col gap-2 rounded-lg border border-base-300/80 bg-base-100/75 p-2.5">
			<div class="font-semibold text-base-content/85">Ascending Quick-Bench &amp; Efficiency Challengers</div>
			<div class="flex min-w-0 flex-wrap items-end gap-2">
				<label class="flex w-32 min-w-0 flex-col gap-1">
					<span class="text-[11px] text-base-content/60">Role</span>
					<select
						data-testid="challenge-role-select"
						class="select select-bordered select-xs font-mono text-xs"
						bind:value={role}
					>
						{#each ROLE_OPTIONS as opt (opt)}
							<option value={opt}>{opt}</option>
						{/each}
					</select>
				</label>
				<label class="flex w-20 min-w-0 flex-col gap-1">
					<span class="text-[11px] text-base-content/60">Cases</span>
					<input
						type="number"
						min="1"
						max="8"
						class="input input-bordered input-xs font-mono text-xs tabular-nums"
						bind:value={cases}
					/>
				</label>
				<label class="flex cursor-pointer items-center gap-1.5 pb-1">
					<input type="checkbox" class="toggle toggle-xs" bind:checked={autoPromote} />
					<span class="text-[11px] text-base-content/75">promote minimal winner</span>
				</label>
				<button
					type="button"
					data-testid="query-challengers-btn"
					class="btn btn-outline btn-xs"
					disabled={challengersBusy}
					onclick={loadChallengers}
				>
					{challengersBusy ? 'Querying...' : 'Query Repo Challengers'}
				</button>
				<button
					type="button"
					data-testid="run-challenge-dry-btn"
					class="btn btn-ghost btn-xs"
					disabled={benchBusy}
					onclick={() => runChallenge(true)}
				>
					Preview Ladder
				</button>
				<button
					type="button"
					data-testid="run-challenge-live-btn"
					class="btn btn-secondary btn-xs"
					disabled={benchBusy}
					onclick={() => runChallenge(false)}
				>
					{benchBusy ? 'Running...' : 'Run Quick-Bench Ladder'}
				</button>
			</div>

			{#if challengersError || benchError}
				<div class="rounded border border-error/45 bg-error/15 px-2.5 py-1.5 text-error [overflow-wrap:anywhere]">
					{challengersError || benchError}
				</div>
			{/if}

			<div data-testid="challengers-results" class="flex min-w-0 flex-col gap-2.5">
				{#if bench}
					<div class="flex min-w-0 flex-col gap-1.5">
						{#each bench.roles as row (row.role)}
							<div class="flex min-w-0 flex-wrap items-center gap-1.5 rounded border border-base-300/70 bg-base-200/40 px-2 py-1.5">
								<span class="font-mono font-semibold">{row.role}</span>
								<span class="badge badge-ghost badge-xs whitespace-normal font-mono">{row.target_tier}</span>
								<span class="text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
									ascending: {row.ordered_models.join(' -> ') || 'none'}
								</span>
								{#if row.minimal_sufficient_winner}
									<span class="badge badge-success badge-xs whitespace-normal [overflow-wrap:anywhere] font-mono">
										minimal winner: {row.minimal_sufficient_winner}
									</span>
								{/if}
							</div>
						{/each}
					</div>
				{/if}

				{#if challengers}
					<div class="grid min-w-0 grid-cols-1 gap-2 md:grid-cols-2">
						{#each challengers.roles as grp (grp.role)}
							{#each grp.candidates as cand (`${grp.role}:${cand.name}`)}
								<div class="flex min-w-0 flex-col gap-1 rounded border border-base-300 bg-base-200/50 p-2">
									<div class="flex min-w-0 flex-wrap items-center gap-1">
										<span class="font-mono font-semibold [overflow-wrap:anywhere]">{cand.name}</span>
										<span class="badge badge-outline badge-xs whitespace-normal font-mono">{grp.role}</span>
										{#if cand.challenger_kind}
											<span class="badge badge-xs whitespace-normal [overflow-wrap:anywhere] font-mono {kindBadgeClass(cand.challenger_kind)}">
												{cand.challenger_kind}
											</span>
										{/if}
										{#if cand.memory_savings_pct}
											<span class="badge badge-success badge-xs whitespace-normal font-mono">
												-{num(cand.memory_savings_pct, 0)}% GiB
											</span>
										{/if}
									</div>
									<div class="text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
										score {num(cand.external_score, 1)} | dl {num(cand.download_gib, 1)} GiB | mem {num(cand.est_memory_gib, 1)} GiB
									</div>
									<code class="rounded bg-base-300/60 px-1.5 py-0.5 font-mono text-[11px] [overflow-wrap:anywhere]">
										{cand.dry_run_command}
									</code>
								</div>
							{/each}
						{/each}
					</div>
				{/if}
			</div>
		</section>
	</div>
</CollapsibleCard>
