<!-- dashboard/src/lib/components/models/ChallengerRadarBanner.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { apiGet, apiPost } from '$lib/api/client';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { shouldSkipBackgroundAuxFetch } from '$lib/utils/format';

	type LastProbe = {
		ts: string;
		model: string;
		role: string;
		target_tier: string;
		cases_run: number;
		cases_passed: number;
		tok_s: number;
		quiet_hours_boost: boolean;
	} | null;

	type PainSignal = { kind: string; tier: string; role: string; summary: string };

	type Recommendation = {
		name: string;
		role: string;
		source: string;
		challenger_kind?: string;
		memory_savings_pct?: number | null;
		external_score: number;
		download_gib: number;
		est_memory_gib: number;
		dry_run_command: string;
	};

	type RadarResponse = {
		effective_profile: string;
		auto_eco_active: boolean;
		quiet_hours_active: boolean;
		auto_probe_idle: boolean;
		calibrated_arms: number;
		total_installed_arms: number;
		uncalibrated_arms: string[];
		last_auto_probe?: LastProbe;
		pain_signals: PainSignal[];
		recommendations: Recommendation[];
	};

	let radar = $state<RadarResponse | null>(null);
	let loading = $state(false);
	let probing = $state(false);
	let error = $state('');
	let notice = $state('');

	const coveragePct = $derived(
		radar && radar.total_installed_arms > 0
			? Math.round((radar.calibrated_arms / radar.total_installed_arms) * 100)
			: 100
	);

	const profileTone = $derived.by(() => {
		const p = (radar?.effective_profile ?? '').toLowerCase();
		if (p === 'eco' || p === 'cost') return 'badge-success';
		if (p === 'speed') return 'badge-info';
		if (p === 'accuracy') return 'badge-primary';
		return 'border-base-content/40 text-base-content/90';
	});

	const coverageTone = $derived(
		coveragePct >= 90 ? 'badge-success' : coveragePct >= 50 ? 'badge-warning' : 'badge-error'
	);

	async function loadRadar(): Promise<void> {
		if (loading) return;
		loading = true;
		error = '';
		const res = await apiGet<RadarResponse>('/admin/router/radar');
		if (res.ok) radar = res.data;
		else error = res.message;
		loading = false;
	}

	async function runProbe(): Promise<void> {
		if (probing) return;
		probing = true;
		error = '';
		notice = '';
		const res = await apiPost<{
			probed?: {
				model: string;
				role: string;
				cases_passed: number;
				cases_run: number;
				tok_s: number;
			} | null;
			radar: RadarResponse;
		}>('/admin/router/radar/probe', {});
		if (res.ok) {
			radar = res.data.radar;
			const p = res.data.probed;
			notice = p
				? `Probe complete for ${p.model} (${p.role}): ${p.cases_passed}/${p.cases_run} cases passed at ${p.tok_s.toFixed(1)} tok/s.`
				: 'Probe check finished; no idle arm required immediate micro-calibration.';
			await gatewayStore.refreshCore();
		} else {
			error = res.message;
		}
		probing = false;
	}

	onMount(() => {
		if (shouldSkipBackgroundAuxFetch(false, gatewayStore.authRequired)) return;
		void loadRadar();
	});
</script>

<CollapsibleCard
	id="models-challenger-radar"
	title="Automated Challenger Radar &amp; Idle Micro-Calibration"
>
	<div data-testid="challenger-radar-banner" class="w-full min-w-0 space-y-2.5 text-xs">
		<div class="flex min-w-0 flex-wrap items-center gap-1.5">
			<span
				data-testid="radar-profile-badge"
				class="badge badge-sm {profileTone} badge-outline min-w-0 whitespace-normal font-mono [overflow-wrap:anywhere]"
			>
				profile={radar?.effective_profile ?? 'balanced'}
			</span>
			<span
				data-testid="radar-coverage-badge"
				class="badge badge-sm {coverageTone} badge-outline min-w-0 whitespace-normal font-mono [overflow-wrap:anywhere]"
			>
				calibrated={radar?.calibrated_arms ?? 0}/{radar?.total_installed_arms ?? 0} ({coveragePct}%)
			</span>
			{#if radar?.auto_eco_active}
				<span class="badge badge-warning badge-sm whitespace-normal font-mono [overflow-wrap:anywhere]">
					ups auto-eco
				</span>
			{/if}
			{#if radar?.quiet_hours_active}
				<span class="badge badge-info badge-sm whitespace-normal font-mono [overflow-wrap:anywhere]">
					quiet-hours boost
				</span>
			{/if}
			<span class="badge badge-ghost badge-sm whitespace-normal font-mono [overflow-wrap:anywhere]">
				idle probe: {radar?.auto_probe_idle ? 'on' : 'off'}
			</span>
			<button
				data-testid="radar-probe-btn"
				type="button"
				class="btn btn-primary btn-xs min-w-0 whitespace-normal [overflow-wrap:anywhere]"
				disabled={probing || loading}
				onclick={runProbe}
			>
				{probing ? 'Probing...' : 'Probe Next Arm'}
			</button>
			<button
				type="button"
				class="btn btn-ghost btn-xs min-w-0 whitespace-normal [overflow-wrap:anywhere]"
				disabled={loading || probing}
				onclick={loadRadar}
			>
				Refresh
			</button>
		</div>

		{#if error}
			<div class="rounded border border-error/45 bg-error/15 px-2.5 py-1.5 text-error [overflow-wrap:anywhere]">
				{error}
			</div>
		{/if}
		{#if notice}
			<div class="rounded border border-success/45 bg-success/15 px-2.5 py-1.5 text-success [overflow-wrap:anywhere]">
				{notice}
			</div>
		{/if}

		{#if radar?.last_auto_probe}
			<div class="w-full min-w-0 text-[11px] text-base-content/75 whitespace-normal [overflow-wrap:anywhere]">
				Last auto-probe: <span class="font-mono">{radar.last_auto_probe.model}</span>
				({radar.last_auto_probe.role}, {radar.last_auto_probe.target_tier}) at {radar.last_auto_probe.ts}:
				{radar.last_auto_probe.cases_passed}/{radar.last_auto_probe.cases_run} cases passed at
				{radar.last_auto_probe.tok_s.toFixed(1)} tok/s{radar.last_auto_probe.quiet_hours_boost
					? ' (quiet-hours boost)'
					: ''}.
			</div>
		{/if}

		{#if radar?.uncalibrated_arms?.length}
			<div class="w-full min-w-0 space-y-1">
				<div class="text-[11px] font-semibold text-base-content/70">Pending idle micro-calibration</div>
				<div class="flex min-w-0 flex-wrap gap-1">
					{#each radar.uncalibrated_arms as arm (arm)}
						<span class="badge badge-outline badge-xs min-w-0 whitespace-normal font-mono [overflow-wrap:anywhere]">
							{arm}
						</span>
					{/each}
				</div>
			</div>
		{/if}

		<div data-testid="radar-pain-signals" class="w-full min-w-0 space-y-1">
			<div class="text-[11px] font-semibold text-base-content/70">Fleet routing pain signals</div>
			{#if radar?.pain_signals?.length}
				{#each radar.pain_signals as sig, i (`${sig.kind}:${sig.role}:${i}`)}
					<div class="w-full min-w-0 rounded border border-base-300 bg-base-200/45 p-2 whitespace-normal [overflow-wrap:anywhere]">
						<span class="badge badge-outline badge-xs mr-1 whitespace-normal font-mono [overflow-wrap:anywhere]">
							{sig.kind}
						</span>
						<span class="badge badge-ghost badge-xs mr-1 whitespace-normal font-mono [overflow-wrap:anywhere]">
							{sig.tier}/{sig.role}
						</span>
						<span>{sig.summary}</span>
					</div>
				{/each}
			{:else}
				<div class="text-[11px] text-base-content/60 whitespace-normal [overflow-wrap:anywhere]">
					No tier gaps or elevated escalation pain signals detected.
				</div>
			{/if}
		</div>

		{#if radar?.recommendations?.length}
			<div class="w-full min-w-0 space-y-1.5">
				<div class="text-[11px] font-semibold text-base-content/70">
					Proactive Pareto challenger recommendations (dry-run only; never auto-downloaded)
				</div>
				<div class="grid min-w-0 grid-cols-1 gap-2 md:grid-cols-2">
					{#each radar.recommendations as rec, i (`${rec.role}:${rec.name}:${i}`)}
						<div class="flex w-full min-w-0 flex-col gap-1 rounded border border-base-300 bg-base-200/50 p-2">
							<div class="flex min-w-0 flex-wrap items-center gap-1">
								<span class="min-w-0 font-mono font-semibold whitespace-normal [overflow-wrap:anywhere]">
									{rec.name}
								</span>
								<span class="badge badge-outline badge-xs whitespace-normal font-mono [overflow-wrap:anywhere]">
									{rec.role}
								</span>
								{#if rec.challenger_kind}
									<span class="badge badge-ghost badge-xs whitespace-normal font-mono [overflow-wrap:anywhere]">
										{rec.challenger_kind}
									</span>
								{/if}
							</div>
							<div class="text-[11px] text-base-content/70 whitespace-normal [overflow-wrap:anywhere]">
								score {rec.external_score.toFixed(1)} | dl {rec.download_gib.toFixed(1)} GiB | mem {rec.est_memory_gib.toFixed(1)} GiB{#if typeof rec.memory_savings_pct === 'number'}
									| -{rec.memory_savings_pct.toFixed(0)}% GiB
								{/if}
							</div>
							<code class="block w-full min-w-0 rounded bg-base-300/60 px-1.5 py-0.5 font-mono text-[11px] whitespace-normal [overflow-wrap:anywhere]">
								{rec.dry_run_command}
							</code>
						</div>
					{/each}
				</div>
			</div>
		{/if}
	</div>
</CollapsibleCard>
