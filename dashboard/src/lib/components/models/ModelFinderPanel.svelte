<!-- dashboard/src/lib/components/models/ModelFinderPanel.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';
	import ModelDownloadPlanCard, {
		type DownloadPlan
	} from '$lib/components/models/ModelDownloadPlanCard.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import {
		extractBlockedDownloadPlan,
		extractRoleChallengers
	} from '$lib/utils/view_helpers';

	let { onDownloaded }: { onDownloaded?: () => void } = $props();

	interface NeedCandidate {
		id: string;
		capability: string;
		size_gib: number;
		est_gib?: number | null;
		quant?: string | null;
		fit?: {
			fits?: string;
			slot?: string | null;
		} | null;
	}

	interface NeedResponse {
		candidates?: Record<string, NeedCandidate[]>;
	}

	interface ChallengerEntry {
		id: string;
		hf_repo?: string | null;
		quant?: string | null;
		download_gib: number;
		est_memory_gib: number;
		external_score: number;
		benchmark_label: string;
		already_installed: boolean;
	}

	interface ChallengerResponse {
		roles?: Array<{
			role: string;
			candidates?: ChallengerEntry[];
			challengers?: ChallengerEntry[];
		}>;
	}

	let searchMode = $state<'need' | 'challengers'>('need');
	let workload = $state('');
	let role = $state('code');
	let targetNode = $state('local');
	let busySearch = $state(false);
	let searchError = $state<string | null>(null);

	let needResult = $state<NeedResponse | null>(null);
	let challengerResult = $state<ChallengerResponse | null>(null);

	let planRepo = $state('');
	let planCapability = $state('code');
	let planQuant = $state('');
	let planRevision = $state('');
	let allowUnverifiedOrg = $state(false);
	let planBusy = $state(false);
	let activePlan = $state<DownloadPlan | null>(null);
	let downloadBusy = $state(false);
	let downloadMsg = $state<{ text: string; isError: boolean } | null>(null);

	const selectableNodes = $derived(['local', ...gatewayStore.nodes.map((n) => n.name)]);
	const challengerGroups = $derived(
		(challengerResult?.roles ?? []).map((rg) => ({
			role: rg.role,
			items: extractRoleChallengers(rg)
		}))
	);

	async function runSearch(): Promise<void> {
		searchError = null;
		activePlan = null;
		downloadMsg = null;
		busySearch = true;

		if (searchMode === 'need') {
			const q = workload.trim();
			if (!q) {
				busySearch = false;
				searchError = 'Enter a workload description (for example: rust code review or fast triage).';
				return;
			}
			const res = await apiPost<NeedResponse>('/admin/control/models', {
				action: 'need',
				workload: q,
				all: true,
				node: targetNode !== 'local' ? targetNode : undefined
			});
			busySearch = false;
			if (res.ok) needResult = res.data;
			else searchError = res.message;
			return;
		}

		const res = await apiPost<ChallengerResponse>('/admin/control/models', {
			action: 'challengers',
			role,
			node: targetNode !== 'local' ? targetNode : undefined,
			limit: 5
		});
		busySearch = false;
		if (res.ok) challengerResult = res.data;
		else searchError = res.message;
	}

	async function runDryRunFitCheck(
		repoInput?: string,
		capInput?: string,
		quantInput?: string | null
	): Promise<void> {
		const repo = (repoInput ?? planRepo).trim();
		const capability = (capInput ?? planCapability).trim() || 'code';
		const quant = (quantInput ?? planQuant).trim();
		if (!repo) {
			downloadMsg = { text: 'Repository ID (org/repo) is required for dry-run check.', isError: true };
			return;
		}
		planRepo = repo;
		planCapability = capability;
		planQuant = quant;
		activePlan = null;
		downloadMsg = null;
		planBusy = true;

		const revision = planRevision.trim() || undefined;
		const allow_unverified_org = allowUnverifiedOrg || undefined;
		const isRemote = targetNode !== 'local';
		const endpoint = isRemote
			? `/admin/nodes/${encodeURIComponent(targetNode)}/download/plan`
			: '/admin/control/models';
		const body: Record<string, unknown> = isRemote
			? { repo, capability, quant: quant || undefined, revision, allow_unverified_org }
			: {
					action: 'download_plan',
					repo,
					capability,
					quant: quant || undefined,
					revision,
					allow_unverified_org
				};

		const res = await apiPost<DownloadPlan>(endpoint, body);
		planBusy = false;
		if (res.ok) {
			activePlan = { ...res.data, node: res.data.node || targetNode };
		} else {
			const blockedPlan = extractBlockedDownloadPlan<DownloadPlan>(res.raw);
			if (blockedPlan) {
				activePlan = {
					...blockedPlan,
					repo: blockedPlan.repo || repo,
					capability: blockedPlan.capability || capability,
					fits: blockedPlan.fits ?? false,
					node: blockedPlan.node || targetNode
				};
			} else {
				downloadMsg = { text: res.message, isError: true };
			}
		}
	}

	async function confirmDownload(acceptLicense = false): Promise<void> {
		if (!activePlan || downloadBusy) return;
		downloadBusy = true;
		downloadMsg = null;
		const node = activePlan.node || targetNode;
		const isRemote = node !== 'local';
		const endpoint = isRemote
			? `/admin/nodes/${encodeURIComponent(node)}/download`
			: '/admin/control/models';
		const revision = planRevision.trim() || undefined;
		const allow_unverified_org = allowUnverifiedOrg || undefined;
		const accept_license = acceptLicense || undefined;
		const body: Record<string, unknown> = isRemote
			? {
					repo: activePlan.repo,
					capability: activePlan.capability,
					quant: activePlan.quant || undefined,
					revision,
					allow_unverified_org,
					accept_license,
					confirmed: true
				}
			: {
					action: 'download',
					repo: activePlan.repo,
					capability: activePlan.capability,
					quant: activePlan.quant || undefined,
					revision,
					allow_unverified_org,
					accept_license,
					confirmed: true
				};

		const res = await apiPost<Record<string, unknown>>(endpoint, body);
		downloadBusy = false;
		if (res.ok) {
			downloadMsg = {
				text: `Confirmed download complete/scheduled for ${activePlan.repo} on ${node}.`,
				isError: false
			};
			activePlan = null;
			onDownloaded?.();
			await gatewayStore.refreshAll();
		} else {
			downloadMsg = { text: res.message, isError: true };
		}
	}
</script>

<div class="mt-3 rounded-lg border border-base-300 bg-base-100/80 p-3 text-xs">
	<div class="mb-2.5 flex flex-wrap items-center justify-between gap-2">
		<div class="font-semibold text-base-content">Model Finder & Challengers</div>
		<div class="inline-flex overflow-hidden rounded-md border border-base-300 bg-base-200">
			<button
				type="button"
				aria-pressed={searchMode === 'need'}
				class="px-2.5 py-1 text-xs font-medium {searchMode === 'need' ? 'bg-primary text-primary-content' : 'text-base-content/75 hover:bg-base-300/60'}"
				onclick={() => (searchMode = 'need')}
			>
				Search by Workload
			</button>
			<button
				type="button"
				aria-pressed={searchMode === 'challengers'}
				class="border-l border-base-300 px-2.5 py-1 text-xs font-medium {searchMode === 'challengers' ? 'bg-primary text-primary-content' : 'text-base-content/75 hover:bg-base-300/60'}"
				onclick={() => (searchMode = 'challengers')}
			>
				Role Challengers
			</button>
		</div>
	</div>

	<div class="flex flex-wrap items-end gap-2">
		{#if searchMode === 'need'}
			<label class="flex min-w-[200px] flex-1 flex-col gap-1">
				<span class="text-[11px] text-base-content/60">Workload Description</span>
				<input type="text" bind:value={workload} placeholder="code review, reasoning, triage..." class="input input-bordered input-xs font-mono text-xs" />
			</label>
		{:else}
			<label class="flex min-w-[160px] flex-col gap-1">
				<span class="text-[11px] text-base-content/60">Role</span>
				<select bind:value={role} class="select select-bordered select-xs font-mono text-xs">
					<option value="code">code</option>
					<option value="reasoning">reasoning</option>
					<option value="triage">triage</option>
					<option value="writing">writing</option>
				</select>
			</label>
		{/if}

		<label class="flex min-w-[130px] flex-col gap-1">
			<span class="text-[11px] text-base-content/60">Target Node</span>
			<select bind:value={targetNode} onchange={() => (activePlan = null)} class="select select-bordered select-xs font-mono text-xs">
				{#each selectableNodes as n (n)}
					<option value={n}>{n}</option>
				{/each}
			</select>
		</label>

		<button type="button" disabled={busySearch} class="btn btn-outline btn-xs" onclick={runSearch}>
			{busySearch ? 'Searching...' : searchMode === 'need' ? 'Find Candidates' : 'Discover Challengers'}
		</button>
	</div>

	{#if searchError}
		<div class="mt-2 min-w-0 rounded-md border border-error/45 bg-error/15 px-2.5 py-1.5 text-error [overflow-wrap:anywhere]">{searchError}</div>
	{/if}

	{#if searchMode === 'need' && needResult?.candidates}
		<div class="mt-2.5 flex flex-col gap-2">
			{#each Object.entries(needResult.candidates) as [cap, rows] (cap)}
				{#if rows.length > 0}
					<div class="overflow-x-auto">
						<div class="mb-1 font-mono text-[11px] text-base-content/65">capability: {cap}</div>
						<table class="table table-xs w-full">
							<thead>
								<tr>
									<th>Hugging Face repo</th>
									<th>quant</th>
									<th class="text-right">download</th>
									<th class="text-right">est. mem</th>
									<th class="text-right">fit check</th>
								</tr>
							</thead>
							<tbody>
								{#each rows as c (`${cap}-${c.id}-${c.quant ?? ''}`)}
									<tr>
										<td class="min-w-0 font-mono text-xs [overflow-wrap:anywhere]">
											<div class="flex min-w-0 flex-wrap items-center gap-1.5">
												<span class="min-w-0 [overflow-wrap:anywhere]">{c.id}</span>
												{#if c.fit?.fits === 'sharded'}
													<span
														class="badge badge-xs h-auto border-primary/45 bg-primary/15 py-0.5 font-mono whitespace-normal text-primary [overflow-wrap:anywhere]"
													>
														SHARDED{c.fit?.slot ? ` (${c.fit.slot})` : ''}
													</span>
												{/if}
											</div>
										</td>
										<td class="font-mono text-xs">{c.quant || '-'}</td>
										<td class="text-right font-mono tabular-nums">{(c.size_gib ?? 0).toFixed(1)} GiB</td>
										<td class="text-right font-mono tabular-nums">{c.est_gib != null ? `${c.est_gib.toFixed(1)} GiB` : '-'}</td>
										<td class="text-right">
											<button type="button" disabled={planBusy} class="btn btn-outline btn-xs" onclick={() => runDryRunFitCheck(c.id, cap, c.quant)}>
												Dry-Run Fit Check
											</button>
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{/if}
			{/each}
		</div>
	{/if}

	{#if searchMode === 'challengers' && challengerGroups.length > 0}
		<div class="mt-2.5 flex flex-col gap-2">
			{#each challengerGroups as roleGroup (roleGroup.role)}
				{#if roleGroup.items.length > 0}
					<div class="overflow-x-auto">
						<div class="mb-1 font-mono text-[11px] text-base-content/65">role: {roleGroup.role}</div>
						<table class="table table-xs w-full">
							<thead>
								<tr>
									<th>challenger</th>
									<th>benchmark</th>
									<th class="text-right">download</th>
									<th class="text-right">est. mem</th>
									<th class="text-right">fit check</th>
								</tr>
							</thead>
							<tbody>
								{#each roleGroup.items as ch (ch.id)}
									<tr>
										<td class="font-mono text-xs [overflow-wrap:anywhere]">{ch.hf_repo || ch.id}</td>
										<td class="text-xs">{ch.benchmark_label}: {ch.external_score.toFixed(1)}</td>
										<td class="text-right font-mono tabular-nums">{ch.download_gib.toFixed(1)} GiB</td>
										<td class="text-right font-mono tabular-nums">{ch.est_memory_gib.toFixed(1)} GiB</td>
										<td class="text-right">
											{#if ch.already_installed}
												<span class="badge badge-ghost badge-xs">installed</span>
											{:else if ch.hf_repo}
												<button type="button" disabled={planBusy} class="btn btn-outline btn-xs" onclick={() => runDryRunFitCheck(ch.hf_repo!, roleGroup.role, ch.quant)}>
													Dry-Run Fit Check
												</button>
											{/if}
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				{/if}
			{/each}
		</div>
	{/if}

	<div class="mt-3 flex min-w-0 flex-wrap items-end gap-2 border-t border-base-300/70 pt-2.5">
		<label class="flex min-w-[170px] flex-1 flex-col gap-1">
			<span class="text-[11px] text-base-content/60">Direct Hugging Face Repo</span>
			<input type="text" bind:value={planRepo} placeholder="org/model-GGUF" class="input input-bordered input-xs min-w-0 font-mono text-xs" />
		</label>
		<label class="flex min-w-[100px] flex-col gap-1">
			<span class="text-[11px] text-base-content/60">Capability</span>
			<input type="text" bind:value={planCapability} placeholder="code" class="input input-bordered input-xs min-w-0 font-mono text-xs" />
		</label>
		<label class="flex min-w-[95px] flex-col gap-1">
			<span class="text-[11px] text-base-content/60">Quant (opt)</span>
			<input type="text" bind:value={planQuant} placeholder="Q4_K_M" class="input input-bordered input-xs min-w-0 font-mono text-xs" />
		</label>
		<label class="flex min-w-[130px] flex-col gap-1">
			<span class="text-[11px] text-base-content/60">Pinned Revision (opt)</span>
			<input type="text" bind:value={planRevision} placeholder="commit SHA / tag" class="input input-bordered input-xs min-w-0 font-mono text-xs" />
		</label>
		<label class="inline-flex items-center gap-1.5 pb-1 text-[11px] text-base-content/75">
			<input type="checkbox" bind:checked={allowUnverifiedOrg} class="checkbox checkbox-xs" />
			<span>Allow unverified org</span>
		</label>
		<button type="button" disabled={planBusy || !planRepo.trim()} class="btn btn-outline btn-info btn-xs" onclick={() => runDryRunFitCheck()}>
			{planBusy ? 'Checking...' : 'Dry-Run Fit Check'}
		</button>
	</div>

	{#if activePlan}
		<ModelDownloadPlanCard
			plan={activePlan}
			{targetNode}
			busy={downloadBusy}
			onCancel={() => (activePlan = null)}
			onConfirm={confirmDownload}
		/>
	{/if}

	{#if downloadMsg}
		<div class="mt-2 min-w-0 rounded-md border px-2.5 py-1.5 [overflow-wrap:anywhere] {downloadMsg.isError ? 'border-error/45 bg-error/15 text-error' : 'border-success/40 bg-success/10 text-success'}">
			{downloadMsg.text}
		</div>
	{/if}
</div>
