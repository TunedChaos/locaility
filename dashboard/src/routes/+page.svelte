<!-- dashboard/src/routes/+page.svelte -->
<script lang="ts">
	import { resolve } from '$app/paths';
	import HistorySection from '$lib/components/overview/HistorySection.svelte';
	import MonitorForensicsCard from '$lib/components/overview/MonitorForensicsCard.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import ModeBadges from '$lib/components/shell/ModeBadges.svelte';
	import ModelCell from '$lib/components/shell/ModelCell.svelte';
	import NodeBadge from '$lib/components/shell/NodeBadge.svelte';
	import PageSectionsBar from '$lib/components/shell/PageSectionsBar.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { cleanVersion, effectiveQueuedCount, fmtFixed, fmtNum, fmtUsd } from '$lib/utils/format';
	import { PAGE_SECTIONS } from '$lib/utils/nav_catalog';

	const health = $derived(gatewayStore.health);
	const usage = $derived(gatewayStore.usage);
	const liveSlots = $derived(gatewayStore.live?.slots ?? []);
	const upcomingCount = $derived(
		effectiveQueuedCount(health?.queued, gatewayStore.live?.upcoming?.length)
	);

	const nodesDegraded = $derived(gatewayStore.downNodesCount > 0);
	const hostNode = $derived(gatewayStore.host);
	const hostVersion = $derived(cleanVersion(gatewayStore.host?.version ?? health?.version));
	const workerRows = $derived(
		gatewayStore.nodes.map((worker) => {
			const wVer = cleanVersion(worker.version);
			return {
				worker,
				wVer,
				verSkew: Boolean(hostVersion && wVer && wVer !== hostVersion)
			};
		})
	);

	const usageDerived = $derived.by(() => {
		if (!usage) return null;
		const localSharePct = ((usage.local_ratio ?? 0) * 100).toFixed(1);
		const retryTokens =
			(usage.retry_prompt_tokens ?? 0) + (usage.retry_completion_tokens ?? 0);
		const escTokens =
			(usage.escalation_tokens_in ?? 0) + (usage.escalation_tokens_out ?? 0);
		const cloudTokens = (usage.cloud_tokens_in ?? 0) + (usage.cloud_tokens_out ?? 0);
		const parentActor = usage.actor_breakdown?.parent ?? {
			local_requests: 0,
			skipped: 0,
			local_ratio: 0,
			prompt_tokens: 0,
			completion_tokens: 0
		};
		const subagentActor = usage.actor_breakdown?.subagent ?? {
			local_requests: 0,
			skipped: 0,
			local_ratio: 0,
			prompt_tokens: 0,
			completion_tokens: 0
		};
		const subagentTotal = subagentActor.local_requests + subagentActor.skipped;
		const subagentSharePct = ((subagentActor.local_ratio ?? 0) * 100).toFixed(1);
		return {
			localSharePct,
			retryTokens,
			escTokens,
			cloudTokens,
			parentActor,
			subagentActor,
			subagentTotal,
			subagentSharePct
		};
	});

	const energyLatest = $derived(gatewayStore.energy?.latest ?? null);
	const upsPayload = $derived(gatewayStore.energy?.ups ?? null);
	const upsReading = $derived(upsPayload?.reading ?? null);
	const wallWatts = $derived(
		energyLatest?.wall_w ?? upsReading?.wall_w ?? null
	);
</script>

<div class="@container/overview flex min-w-0 flex-col gap-4">
	<PageSectionsBar sections={PAGE_SECTIONS.overview} />

	<!-- 1. Top KPI Bento Row: Health & Usage ROI -->
	<div class="grid grid-cols-1 gap-4 @min-[920px]/overview:grid-cols-12">
		<CollapsibleCard id="health" title="Health" class="@min-[920px]/overview:col-span-4">
			<div id="health">
				{#if gatewayStore.connectionState === 'unreachable' && !health}
					<span class="err text-xs font-medium text-error">gateway not responding</span>
				{:else if !health}
					<span class="text-xs text-base-content/55">loading</span>
				{:else}
					<div class="grid grid-cols-2 gap-2.5">
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2.5">
							<div class="v font-mono text-lg font-semibold tabular-nums">
								{health.slots ?? 0}
							</div>
							<div class="l text-[11px] text-base-content/60">slots</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2.5">
							<div class="v font-mono text-lg font-semibold tabular-nums">
								{health.queued ?? 0}
							</div>
							<div class="l text-[11px] text-base-content/60">queued</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2.5">
							<div class="v font-mono text-lg font-semibold tabular-nums">
								{health.running ?? 0}
							</div>
							<div class="l text-[11px] text-base-content/60">running</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2.5">
							<div class="v font-mono text-lg font-semibold tabular-nums">
								{health.idle_timeout_s ?? 0}s
							</div>
							<div class="l text-[11px] text-base-content/60">idle timeout</div>
						</div>

						{#if gatewayStore.hasRemoteNodes}
							<div class="col-span-2 rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2.5">
								{#if gatewayStore.nodes.length > 0}
									<div
										class="v font-mono text-lg font-semibold tabular-nums {nodesDegraded
											? 'err text-error'
											: ''}"
									>
										{gatewayStore.healthyNodesCount}/{gatewayStore.totalNodesCount}
									</div>
									<div class="l text-[11px] text-base-content/60">
										nodes online (1 host + {gatewayStore.nodes.length} worker{gatewayStore.nodes
											.length === 1
											? ''
											: 's'})
									</div>
								{:else}
									<div class="v font-mono text-lg font-semibold tabular-nums">
										{health.nodes ?? 0}
									</div>
									<div class="l text-[11px] text-base-content/60">nodes</div>
								{/if}
							</div>
						{/if}
					</div>
				{/if}
			</div>
		</CollapsibleCard>

		<CollapsibleCard id="usage" title="Usage ROI & Net Savings" class="@min-[920px]/overview:col-span-8">
			<div id="usage">
				{#if gatewayStore.authRequired && !usage}
					<span class="text-xs text-warning">Admin token required to view usage metrics.</span>
				{:else if !usage || !usageDerived}
					<span class="text-xs text-base-content/55">loading</span>
				{:else}
					<div class="grid grid-cols-2 gap-2.5 sm:grid-cols-3 lg:grid-cols-4">
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-base font-semibold text-primary tabular-nums">
								{usageDerived.localSharePct}%
							</div>
							<div class="l text-[11px] text-base-content/60">local share</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-base font-semibold tabular-nums">
								{usage.local_requests ?? 0}
							</div>
							<div class="l text-[11px] text-base-content/60">local requests</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-base font-semibold tabular-nums">
								{usage.skipped ?? 0}
							</div>
							<div class="l text-[11px] text-base-content/60">skipped</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-base font-semibold tabular-nums">
								{(usage.avg_tok_s ?? 0).toFixed(1)}
							</div>
							<div class="l text-[11px] text-base-content/60">avg tok/s</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-base font-semibold tabular-nums">
								{(usage.warm_hit_pct ?? 0).toFixed(0)}%
							</div>
							<div class="l text-[11px] text-base-content/60">warm hit</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-base font-semibold text-success tabular-nums">
								{fmtUsd(usage.est_cloud_saved_usd ?? 0)}
							</div>
							<div class="l text-[11px] text-base-content/60">
								est. gross saved (upper bound)
							</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-base font-semibold tabular-nums">
								{fmtUsd(usage.est_cloud_spend_usd ?? 0)}
							</div>
							<div class="l text-[11px] text-base-content/60">est. cloud spend</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-base font-semibold text-success tabular-nums">
								{fmtUsd(usage.est_net_saved_usd ?? 0)}
							</div>
							<div class="l text-[11px] text-base-content/60">
								est. net saved (upper bound)
							</div>
						</div>

						{#if usage.est_electricity_cost_usd !== null && usage.est_electricity_cost_usd !== undefined}
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-base font-semibold tabular-nums">
									{fmtUsd(usage.est_electricity_cost_usd)}
								</div>
								<div class="l text-[11px] text-base-content/60">est. power cost</div>
							</div>
						{/if}

						{#if usage.est_net_after_power_usd !== null && usage.est_net_after_power_usd !== undefined}
							<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
								<div class="v font-mono text-base font-semibold text-success tabular-nums">
									{fmtUsd(usage.est_net_after_power_usd)}
								</div>
								<div class="l text-[11px] text-base-content/60">est. net after power</div>
							</div>
						{/if}

						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-xs font-semibold tabular-nums">
								{(usage.retry_pct ?? 0).toFixed(1)}% ({usage.retry_requests ?? 0})
							</div>
							<div class="l text-[11px] text-base-content/60">retry ratio</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-xs font-semibold tabular-nums">
								{fmtNum(usageDerived.retryTokens)} ({fmtUsd(usage.est_retry_churn_usd ?? 0)})
							</div>
							<div class="l text-[11px] text-base-content/60">retry churn</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-xs font-semibold tabular-nums">
								benchmarks: {usage.benchmark_requests ?? 0} requests, {fmtUsd(
									usage.est_benchmark_usd ?? 0
								)} at cloud rates (not counted)
							</div>
							<div class="l text-[11px] text-base-content/60">
								benchmark traffic, left out of savings and retries
							</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-xs font-semibold tabular-nums">
								{fmtNum(usage.new_prompt_tokens ?? 0)} new / {fmtNum(
									usage.cached_prompt_tokens ?? 0
								)} cached
							</div>
							<div class="l text-[11px] text-base-content/60">prompt tokens</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-xs font-semibold tabular-nums">
								{fmtNum(usageDerived.cloudTokens)} ({usage.cloud_requests ?? 0} req)
							</div>
							<div class="l text-[11px] text-base-content/60">recorded cloud tokens</div>
						</div>
						<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2">
							<div class="v font-mono text-xs font-semibold tabular-nums">
								{usage.escalation_requests ?? 0} ({fmtNum(usageDerived.escTokens)} tok)
							</div>
							<div class="l text-[11px] text-base-content/60">cloud escalations</div>
						</div>
						<div
							data-testid="overview-loop-aborts"
							class="min-w-0 rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2 [overflow-wrap:anywhere]"
						>
							<div
								class="v font-mono text-xs font-semibold tabular-nums {(usage.loop_aborted ?? 0) >
								0
									? 'text-warning'
									: ''}"
							>
								{usage.loop_aborted ?? 0}
							</div>
							<div class="l text-[11px] text-base-content/60">loop aborts</div>
						</div>
						<div
							data-testid="overview-subagent-usage"
							class="min-w-0 rounded-lg border border-base-300/70 bg-base-100/70 px-3 py-2 [overflow-wrap:anywhere]"
						>
							<div class="v font-mono text-xs font-semibold tabular-nums">
								{#if usageDerived.subagentTotal > 0}
									<span class={usageDerived.subagentActor.skipped > 0 ? 'text-warning' : 'text-success'}>
										{usageDerived.subagentSharePct}%
									</span>
									({usageDerived.subagentActor.local_requests} local / {usageDerived.subagentActor.skipped} skip)
								{:else}
									0 local / 0 skip
								{/if}
							</div>
							<div class="l text-[11px] text-base-content/60 [overflow-wrap:anywhere]">
								subagent local share (parent: {usageDerived.parentActor.local_requests} local / {usageDerived.parentActor.skipped} skip)
							</div>
						</div>
					</div>
				{/if}
			</div>
		</CollapsibleCard>
	</div>

	<!-- 2. Middle Live & Fleet Summary Row -->
	<div class="grid grid-cols-1 gap-4 @min-[920px]/overview:grid-cols-12">
		<CollapsibleCard
			id="overview-live"
			title="Active Live Streams"
			countBadge={liveSlots.length > 0 ? liveSlots.length : null}
			class="@min-[920px]/overview:col-span-6"
		>
			{#snippet headerActions()}
				{#if upcomingCount > 0}
					<span class="badge badge-sm border-warning/40 bg-warning/15 font-mono text-[11px] text-warning">
						{upcomingCount} upcoming
					</span>
				{/if}
				<a href={resolve('/live')} class="btn btn-ghost btn-xs text-xs text-info no-underline">
					Open Live & Queue
				</a>
			{/snippet}

			{#if gatewayStore.liveRestricted}
				<p class="text-xs text-base-content/60">Live content disabled or restricted.</p>
			{:else if liveSlots.length === 0}
				<p class="text-xs text-base-content/60">No models actively serving.</p>
			{:else}
				<div class="flex flex-col gap-2">
					{#each liveSlots as s (s.slot)}
						<div
							class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-base-300/80 bg-base-100/75 px-3 py-2"
						>
							<div class="flex min-w-0 flex-wrap items-center gap-2">
								<NodeBadge node={s.node || 'local'} />
								<span class="badge badge-ghost badge-xs font-mono">{s.slot}</span>
								<ModeBadges
									mode={s.execution_mode || s.device}
									runtime={s.runtime}
									urgency={s.urgency}
								/>
								<ModelCell alias={s.model} detail={s.model_detail} />
							</div>
							<div class="flex items-center gap-2 font-mono text-xs tabular-nums">
								{#if s.phase === 'processing'}
									<span class="text-warning">processing prompt...</span>
								{:else}
									<span class="text-success">{(s.tok_per_s ?? 0).toFixed(1)} tok/s</span>
								{/if}
								<span class="text-base-content/60">
									{((s.elapsed_ms ?? 0) / 1000).toFixed(1)}s
								</span>
							</div>
						</div>
					{/each}
				</div>
			{/if}
		</CollapsibleCard>

		<CollapsibleCard
			id="overview-fleet"
			title="Fleet & Power Snapshot"
			class="@min-[920px]/overview:col-span-6"
		>
			{#snippet headerActions()}
				<a href={resolve('/nodes')} class="btn btn-ghost btn-xs text-xs text-info no-underline">
					Nodes & Slots
				</a>
				<a href={resolve('/energy')} class="btn btn-ghost btn-xs text-xs text-info no-underline">
					Energy & UPS
				</a>
			{/snippet}

			<div class="flex min-w-0 flex-col gap-3">
				<div
					class="overview-fleet-nodes grid min-w-0 grid-cols-[repeat(auto-fit,minmax(min(100%,280px),1fr))] gap-1.5"
				>
					{#if hostNode}
						<div
							class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-base-300/80 bg-base-100/75 px-3 py-2 text-xs"
						>
							<div class="flex flex-wrap items-center gap-2">
								<span
									class="inline-block h-2 w-2 rounded-full {hostNode.state === 'down'
										? 'bg-error'
										: 'bg-success'}"
								></span>
								<NodeBadge node={hostNode.name || 'local'} />
								<span class="badge badge-ghost badge-xs">host</span>
								{#if hostVersion}
									<span class="font-mono text-[11px] text-base-content/60">
										v{hostVersion}
									</span>
								{/if}
								<span class="font-mono text-[11px] text-base-content/70 tabular-nums">
									{hostNode.in_flight ?? 0}/{hostNode.max_concurrency ?? 0} active
								</span>
							</div>
							<button
								type="button"
								class="node-live-jump btn btn-ghost btn-xs text-xs text-info"
								data-live-node="local"
								onclick={() => gatewayStore.selectLiveNodeAndNavigate('local')}
							>
								Live feed
							</button>
						</div>
					{/if}

					{#each workerRows as row (row.worker.name)}
						<div
							class="flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2 text-xs {row
								.worker.state === 'down'
								? 'border-error/45 bg-error/10'
								: 'border-base-300/80 bg-base-100/75'}"
						>
							<div class="flex flex-wrap items-center gap-2">
								<span
									class="inline-block h-2 w-2 rounded-full {row.worker.state === 'down'
										? 'bg-error'
										: 'bg-success'}"
								></span>
								<NodeBadge node={row.worker.name} />
								{#if row.wVer}
									<span
										class="font-mono text-[11px] {row.verSkew
											? 'font-semibold text-warning'
											: 'text-base-content/60'}"
										title={row.verSkew
											? `version mismatch (host v${hostVersion})`
											: 'LocAIlity version'}
									>
										v{row.wVer}
									</span>
								{/if}
								<span class="font-mono text-[11px] text-base-content/70 tabular-nums">
									{row.worker.in_flight ?? 0}/{row.worker.max_concurrency ?? 0} active
								</span>
								{#if row.worker.state === 'down'}
									<span class="text-[11px] font-medium text-error">down</span>
								{/if}
							</div>
							<button
								type="button"
								class="node-live-jump btn btn-ghost btn-xs text-xs text-info"
								data-live-node={row.worker.name}
								onclick={() => gatewayStore.selectLiveNodeAndNavigate(row.worker.name)}
							>
								Live feed
							</button>
						</div>
					{/each}

					{#if !gatewayStore.host && gatewayStore.nodes.length === 0}
						<p class="text-xs text-base-content/60">Host topology loading...</p>
					{/if}
				</div>

				<div class="grid grid-cols-2 gap-2 sm:grid-cols-4">
					<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-2.5 py-1.5">
						<div class="font-mono text-xs font-semibold tabular-nums">
							{fmtFixed(energyLatest?.gpu_w, 0, ' W')}
						</div>
						<div class="text-[11px] text-base-content/60">gpu draw</div>
					</div>
					<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-2.5 py-1.5">
						<div class="font-mono text-xs font-semibold tabular-nums">
							{fmtFixed(energyLatest?.cpu_w, 0, ' W')}
						</div>
						<div class="text-[11px] text-base-content/60">
							{energyLatest?.cpu_estimated ? 'cpu (est.)' : 'cpu draw'}
						</div>
					</div>
					<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-2.5 py-1.5">
						<div class="font-mono text-xs font-semibold tabular-nums">
							{wallWatts !== null && wallWatts !== undefined
								? fmtFixed(wallWatts, 0, ' W')
								: fmtFixed(energyLatest?.total_w, 0, ' W')}
						</div>
						<div class="text-[11px] text-base-content/60">
							{wallWatts !== null && wallWatts !== undefined ? 'wall (UPS)' : 'total draw'}
						</div>
					</div>
					<div class="rounded-lg border border-base-300/70 bg-base-100/70 px-2.5 py-1.5">
						{#if upsPayload?.enabled}
							<div
								class="font-mono text-xs font-semibold tabular-nums {gatewayStore.upsOnBattery
									? 'text-error'
									: ''}"
							>
								{upsReading?.state ?? 'UNKNOWN'}{upsReading?.battery_pct !== null &&
								upsReading?.battery_pct !== undefined
									? ` ${Math.round(upsReading.battery_pct)}%`
									: ''}
							</div>
							<div class="text-[11px] text-base-content/60">UPS state</div>
						{:else}
							<div class="font-mono text-xs text-base-content/50">disabled</div>
							<div class="text-[11px] text-base-content/60">UPS</div>
						{/if}
					</div>
				</div>
			</div>
		</CollapsibleCard>
	</div>

	<!-- 3. Usage Monitor & Forensics Card -->
	<MonitorForensicsCard />

	<!-- 4. History Analytics Section -->
	<HistorySection />
</div>
