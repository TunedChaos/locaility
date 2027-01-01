<!-- dashboard/src/lib/components/live/QueueAndHoldsCard.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import ModeBadges from '$lib/components/shell/ModeBadges.svelte';
	import ModelCell from '$lib/components/shell/ModelCell.svelte';
	import NodeBadge from '$lib/components/shell/NodeBadge.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { resolveQueueModelModes } from '$lib/utils/mode_helpers';
	import { batchHoldCounts, parseBatchTaskId } from '$lib/utils/view_helpers';

	let releasingTask = $state<string | null>(null);
	let releasingBatch = $state<string | null>(null);
	let confirmReleaseAll = $state(false);
	let releasingAll = $state(false);
	let actionMsg = $state<string | null>(null);

	const queue = $derived(gatewayStore.queue);
	const holds = $derived(gatewayStore.holds);
	const taskQueue = $derived(gatewayStore.taskQueue);
	const reserveWaiting = $derived(queue?.reserve_waiting ?? []);
	const lb = $derived(queue?.load_balancing ?? null);
	const pools = $derived(queue?.pools ?? {});
	const poolEntries = $derived(Object.entries(pools));
	const slotByName = $derived.by(() => {
		const map: Record<string, { execution_mode?: string | null; device?: string; runtime?: string | null }> = {};
		for (const s of gatewayStore.slots?.slots ?? []) {
			if (s?.name) map[s.name] = s;
		}
		return map;
	});
	const modelEntries = $derived(
		Object.entries(queue?.models ?? {}).map(([modelName, entry]) => ({
			modelName,
			entry,
			placement: gatewayStore.modelPlacement(modelName),
			modesInfo: resolveQueueModelModes(entry)
		}))
	);
	const holdBatchMap = $derived(batchHoldCounts(holds));
	const holdRows = $derived(
		holds.map((h) => {
			const slotInfo = slotByName[h.slot];
			return {
				h,
				holdNode: h.node || gatewayStore.slotNodeMap[h.slot] || 'local',
				holdMode: h.execution_mode || slotInfo?.execution_mode || slotInfo?.device || null,
				holdRuntime: h.runtime || slotInfo?.runtime || null,
				parsedTask: parseBatchTaskId(h.task)
			};
		})
	);

	const lbAffinity = $derived.by(() => {
		if (!lb) return null;
		const hits = lb.affinity_hits ?? 0;
		const misses = lb.affinity_misses ?? 0;
		const spills = lb.affinity_spills ?? 0;
		const total = hits + misses + spills;
		const pct = total > 0 ? Math.round((hits * 100) / total) : null;
		return { hits, spills, total, pct };
	});

	const hasAnyContent = $derived(
		Boolean(
			lb ||
				poolEntries.length > 0 ||
				reserveWaiting.length > 0 ||
				holds.length > 0 ||
				taskQueue.length > 0 ||
				modelEntries.length > 0
		)
	);

	async function releaseSingleHold(taskId: string): Promise<void> {
		if (!taskId || releasingTask) return;
		releasingTask = taskId;
		actionMsg = null;
		const res = await apiPost<{ task: string }>(
			`/admin/tasks/${encodeURIComponent(taskId)}/release`,
			{}
		);
		releasingTask = null;
		actionMsg = res.ok ? `Released hold for ${taskId}.` : res.message;
		await gatewayStore.refreshCore();
	}

	async function releaseBatchHolds(batchId: string): Promise<void> {
		if (!batchId || releasingBatch) return;
		releasingBatch = batchId;
		actionMsg = null;
		const res = await apiPost<{ released_count?: number; holds_cleared?: number }>(
			`/admin/plan/${encodeURIComponent(batchId)}/release`,
			{}
		);
		releasingBatch = null;
		actionMsg = res.ok
			? `Released batch ${batchId} (${res.data.holds_cleared ?? 0} hold(s) cleared).`
			: res.message;
		await gatewayStore.refreshCore();
	}

	async function releaseAllHolds(): Promise<void> {
		if (releasingAll) return;
		releasingAll = true;
		actionMsg = null;
		const res = await apiPost<{ released: number }>('/admin/tasks/release-all', {});
		releasingAll = false;
		confirmReleaseAll = false;
		actionMsg = res.ok
			? `Released all task holds (${res.data.released ?? 0} freed).`
			: res.message;
		await gatewayStore.refreshCore();
	}
</script>

<CollapsibleCard
	id="queue"
	title="Queue, Load Balancer & Task Holds"
	countBadge={holds.length > 0 ? `${holds.length} hold${holds.length === 1 ? '' : 's'}` : null}
>
	{#snippet headerActions()}
		{#if holds.length > 0}
			{#if confirmReleaseAll}
				<span class="text-xs text-warning">Release all {holds.length} hold(s)?</span>
				<button
					type="button"
					disabled={releasingAll}
					class="btn btn-warning btn-xs"
					onclick={releaseAllHolds}
				>
					Confirm release all
				</button>
				<button
					type="button"
					disabled={releasingAll}
					class="btn btn-ghost btn-xs"
					onclick={() => (confirmReleaseAll = false)}
				>
					Keep
				</button>
			{:else}
				<button
					type="button"
					class="btn btn-outline btn-warning btn-xs"
					onclick={() => (confirmReleaseAll = true)}
				>
					Release all holds
				</button>
			{/if}
		{/if}
	{/snippet}

	{#if actionMsg}
		<div class="mb-2.5 rounded-md border border-info/35 bg-info/10 px-2.5 py-1.5 text-xs text-info">
			{actionMsg}
		</div>
	{/if}

	<div id="queue" class="@container/queue flex min-w-0 flex-col gap-3">
		{#if !queue && gatewayStore.authRequired}
			<span class="text-xs text-warning">Admin token required to view queue state.</span>
		{:else if !hasAnyContent}
			<span class="text-xs text-base-content/55">no models</span>
		{:else}
			{#if lb}
				<div class="lb-bar flex flex-wrap items-center gap-1.5">
					<span class="pill badge badge-sm border-accent/40 bg-accent/15 font-mono text-[11px] text-accent">
						LB: {lb.mode || 'adaptive'}
					</span>
					{#if lb.default_urgency}
						<ModeBadges urgency={lb.default_urgency} showUrgencyPrefix={true} size="sm" />
					{/if}
					{#if lb.cost_profile}
						<span class="pill badge badge-sm border-base-300 bg-base-100 font-mono text-[11px] text-base-content/75">
							profile: {lb.cost_profile}
						</span>
					{/if}
					{#if lbAffinity && lbAffinity.pct !== null}
						<span class="pill badge badge-sm border-success/40 bg-success/15 font-mono text-[11px] text-success">
							affinity {lbAffinity.pct}% ({lbAffinity.hits}/{lbAffinity.total})
						</span>
					{/if}
					{#if (lb.affinity_spills ?? 0) > 0}
						<span class="pill badge badge-sm border-warning/40 bg-warning/15 font-mono text-[11px] text-warning">
							spills {lb.affinity_spills}
						</span>
					{/if}
					{#if (lb.pool_overflows ?? 0) > 0}
						<span class="pill badge badge-sm border-warning/40 bg-warning/15 font-mono text-[11px] text-warning">
							overflows {lb.pool_overflows}
						</span>
					{/if}
					{#if (lb.scale_out_skips ?? 0) > 0}
						<span class="pill badge badge-sm border-base-300 bg-base-100 font-mono text-[11px] text-base-content/65">
							scale-out skips {lb.scale_out_skips}
						</span>
					{/if}
				</div>
			{/if}

			{#if poolEntries.length > 0}
				<div class="flex min-w-0 flex-col gap-1.5">
					<div class="text-xs text-base-content/60">model pools</div>
					<div
						class="pool-list grid min-w-0 grid-cols-[repeat(auto-fit,minmax(min(100%,360px),1fr))] gap-2"
					>
						{#each poolEntries as [poolName, pool] (poolName)}
							<div
								class="pool-item min-w-0 rounded-md border border-base-300 bg-base-100/80 px-2.5 py-1.5 text-xs"
							>
								<div class="cell-nodes flex flex-wrap items-center gap-1.5">
									<strong class="font-mono font-semibold">{poolName}</strong>
									<span class="pill badge badge-sm border-accent/40 bg-accent/15 font-mono text-[11px] text-accent">
										{pool.strategy || 'quality_first'}
									</span>
									{#each pool.members ?? [] as m (m.model)}
										<span
											class="inline-flex min-w-0 flex-wrap items-center gap-1 rounded-md border px-1.5 py-0.5 font-mono text-[11px] {m.ready
												? 'border-success/40 bg-success/15 text-success'
												: m.healthy
													? 'border-base-300 bg-base-200 text-base-content/65'
													: 'border-error/40 bg-error/15 text-error'}"
										>
											<span>
												{m.model}{m.est_wait_ms && m.est_wait_ms > 0
													? ` ${m.est_wait_ms}ms`
													: ''}
											</span>
											<ModeBadges mode={m.execution_mode} runtime={m.runtime} />
										</span>
									{/each}
								</div>
							</div>
						{/each}
					</div>
				</div>
			{/if}

			{#if reserveWaiting.length > 0 || taskQueue.length > 0}
				<div
					class="queue-compact-tables grid min-w-0 grid-cols-[repeat(auto-fit,minmax(min(100%,460px),1fr))] items-start gap-3"
				>
					{#if reserveWaiting.length > 0}
						<div class="flex min-w-0 flex-col gap-1">
							<div class="text-xs text-base-content/60">waiting for resource reserve</div>
							<div class="overflow-x-auto">
								<table class="table table-xs w-full">
									<thead>
										<tr>
											<th>model</th>
											<th>mode</th>
											<th class="text-right">waited</th>
											<th>last check</th>
										</tr>
									</thead>
									<tbody>
										{#each reserveWaiting as r, idx (`${r.model}-${idx}`)}
											<tr>
												<td><ModelCell alias={r.model} /></td>
												<td>
													<ModeBadges mode={r.execution_mode || r.device} runtime={r.runtime} />
												</td>
												<td class="text-right font-mono tabular-nums">
													{Math.round(r.waited_s ?? 0)}s
												</td>
												<td class="text-xs text-base-content/70 [overflow-wrap:anywhere]">
													{r.reason || '-'}
												</td>
											</tr>
										{/each}
									</tbody>
								</table>
							</div>
						</div>
					{/if}

					{#if taskQueue.length > 0}
						<div class="flex min-w-0 flex-col gap-1">
							<div class="text-xs text-base-content/60">queued tasks</div>
							<div class="overflow-x-auto">
								<table class="table table-xs w-full">
									<thead>
										<tr>
											<th>task</th>
											<th>model</th>
											<th>mode</th>
											<th class="text-right">waiting</th>
										</tr>
									</thead>
									<tbody>
										{#each taskQueue as t, idx (`${t.task}-${idx}`)}
											<tr>
												<td class="font-mono text-xs [overflow-wrap:anywhere]">{t.task}</td>
												<td><ModelCell alias={t.model} /></td>
												<td>
													{#if t.execution_mode}
														<ModeBadges mode={t.execution_mode} runtime={t.runtime} />
													{:else}
														<span class="text-xs text-base-content/45">-</span>
													{/if}
												</td>
												<td class="text-right font-mono tabular-nums">
													{Math.round(t.wait_s ?? 0)}s
												</td>
											</tr>
										{/each}
									</tbody>
								</table>
							</div>
						</div>
					{/if}
				</div>
			{/if}

			{#if holds.length > 0}
				<div class="flex min-w-0 flex-col gap-1">
					<div class="text-xs text-base-content/60">task holds</div>
					<div class="overflow-x-auto">
						<table class="table table-xs w-full">
							<thead>
								<tr>
									<th>task</th>
									<th>slot</th>
									<th>mode</th>
									<th>model</th>
									<th class="text-right">rounds</th>
									<th class="text-right">steps</th>
									<th class="text-right">age</th>
									<th class="text-right">action</th>
								</tr>
							</thead>
							<tbody>
								{#each holdRows as { h, holdNode, holdMode, holdRuntime, parsedTask } (`${h.task}-${h.slot}`)}
									<tr>
										<td class="font-mono text-xs">
											{#if parsedTask?.batchId}
												<div class="flex flex-wrap items-center gap-1">
													<span
														class="pill badge badge-sm border-accent/40 bg-accent/15 font-mono text-[11px] text-accent"
													>
														batch {parsedTask.batchId}
													</span>
													<span>{parsedTask.subtaskId}</span>
												</div>
											{:else}
												{h.task}
											{/if}
										</td>
										<td>
											<div class="cell-nodes flex flex-wrap items-center gap-1.5">
												<span class="font-mono text-xs">{h.slot || '-'}</span>
												<NodeBadge node={holdNode} />
											</div>
										</td>
										<td>
											{#if holdMode}
												<ModeBadges mode={holdMode} runtime={holdRuntime} />
											{:else}
												<span class="text-xs text-base-content/45">-</span>
											{/if}
										</td>
										<td><ModelCell alias={h.model} /></td>
										<td class="text-right font-mono tabular-nums">{h.rounds ?? 0}</td>
										<td class="text-right font-mono tabular-nums">
											{h.steps_declared
												? `${h.steps_done ?? 0}/${h.steps_declared}`
												: (h.steps_done ?? 0)}
										</td>
										<td class="text-right font-mono tabular-nums">
											{Math.round(h.age_s ?? 0)}s
										</td>
										<td class="text-right">
											<div class="flex flex-wrap items-center justify-end gap-1">
												{#if parsedTask?.batchId && (holdBatchMap[parsedTask.batchId] ?? 0) >= 1}
													<button
														type="button"
														disabled={releasingBatch === parsedTask.batchId}
														class="btn btn-ghost btn-xs text-accent"
														onclick={() => releaseBatchHolds(parsedTask.batchId!)}
													>
														Release batch
													</button>
												{/if}
												<button
													type="button"
													disabled={releasingTask === h.task}
													class="btn btn-ghost btn-xs text-warning"
													onclick={() => releaseSingleHold(h.task)}
												>
													Release
												</button>
											</div>
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				</div>
			{/if}

			{#if modelEntries.length > 0}
				<div class="overflow-x-auto">
					<table class="table table-xs w-full">
						<thead>
							<tr>
								<th>model</th>
								<th>node</th>
								<th>mode</th>
								<th class="text-right">waiting</th>
								<th class="text-right">in-flight</th>
								<th class="text-right">oldest</th>
							</tr>
						</thead>
						<tbody>
							{#each modelEntries as { modelName, entry, placement, modesInfo } (modelName)}
								<tr>
									<td><ModelCell alias={modelName} /></td>
									<td>
										{#if placement.nodes.length > 0}
											<div class="cell-nodes flex flex-wrap items-center gap-1">
												{#each placement.nodes as n (n)}
													<NodeBadge node={n} muted={placement.muted} />
												{/each}
											</div>
										{:else}
											<span class="text-base-content/45">-</span>
										{/if}
									</td>
									<td>
										{#if modesInfo.modes.length > 0 || modesInfo.runtime}
											<ModeBadges
												modes={modesInfo.modes}
												muted={modesInfo.muted}
												runtime={modesInfo.runtime}
											/>
										{:else}
											<span class="text-base-content/45">-</span>
										{/if}
									</td>
									<td class="text-right font-mono tabular-nums">
										{entry.waiting ?? 0}
									</td>
									<td class="text-right font-mono tabular-nums">
										{entry.in_flight ?? 0}
									</td>
									<td class="text-right font-mono tabular-nums">
										{entry.oldest_wait_ms ?? 0}ms
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
		{/if}
	</div>
</CollapsibleCard>
