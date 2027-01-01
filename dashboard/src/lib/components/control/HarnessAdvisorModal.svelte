<!-- dashboard/src/lib/components/control/HarnessAdvisorModal.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';

	export interface AdvisorRecommendCandidate {
		id: string;
		name: string;
		tier: string;
		score: number;
		walk_away_score: number;
		installed: boolean;
		prereqs_satisfied: boolean;
		missing_prereqs: string[];
		edit_format: string;
		rationale: string;
	}

	interface RecommendPayload {
		recommendation?: AdvisorRecommendCandidate | null;
		alternatives?: AdvisorRecommendCandidate[];
		complementary_auto_pair?: { tool_loop_id: string; edit_diff_id: string; rationale: string } | null;
		avoid?: Array<{ id: string; status: string; reason: string; replacement_id?: string | null }>;
		hardware_summary?: string;
	}

	interface ComparePayload {
		rows?: Array<{
			id: string;
			name: string;
			tier: string;
			protocol: string;
			installed: boolean;
			prereqs_satisfied: boolean;
			walk_away_score: number;
			edit_format: string;
			rubric?: Record<string, string>;
		}>;
		axis_leaders?: Record<string, string>;
		graveyard_warnings?: Array<{ id: string; status: string; reason: string; replacement_id?: string | null }>;
	}

	interface InstallPreviewPayload {
		ok?: boolean;
		harness?: string;
		requires_sudo?: boolean;
		missing_prereqs?: string[];
		prereq_steps?: Array<{ id: string; cmd: string; requires_sudo: boolean; method: string }>;
		install_cmd?: string;
		cli_fallback_cmd?: string;
		requires_explicit_consent?: boolean;
		consent_recorded?: boolean;
		licensing?: {
			spdx_id: string;
			copyright_owner: string;
			license_url?: string | null;
			tos_notice?: string | null;
		} | null;
	}

	let {
		open = false,
		initialTab = 'advisor',
		installTarget = '',
		onClose,
		onSelectHarness,
		onInstalled
	}: {
		open: boolean;
		initialTab?: 'advisor' | 'install';
		installTarget?: string;
		onClose: () => void;
		onSelectHarness: (id: string) => void;
		onInstalled: () => void;
	} = $props();

	let activeTab = $state<'advisor' | 'install'>('advisor');
	let needText = $state('');
	let minAutonomy = $state('');
	let openSourceOnly = $state(true);
	let lowRam = $state(false);
	let requireHooks = $state(false);
	let compareIds = $state('opencode, cecli, aider, codewhale');

	let recLoading = $state(false);
	let recData = $state<RecommendPayload | null>(null);
	let cmpData = $state<ComparePayload | null>(null);
	let errText = $state('');

	let targetHarness = $state('');
	let installPreview = $state<InstallPreviewPayload | null>(null);
	let stage1Approved = $state(false);
	let stage2Approved = $state(false);
	let licenseApproved = $state(false);
	let installBusy = $state(false);
	let installNotice = $state('');
	const topRec = $derived(recData?.recommendation ?? null);
	const autoPair = $derived(recData?.complementary_auto_pair ?? null);
	const needsHarnessLicenseConsent = $derived(
		Boolean(installPreview?.requires_explicit_consent && !installPreview?.consent_recorded)
	);

	$effect(() => {
		if (open) {
			activeTab = initialTab;
			errText = '';
			installNotice = '';
			if (installTarget) {
				targetHarness = installTarget;
				void loadInstallPreview(installTarget);
			} else if (initialTab === 'advisor' && !recData) {
				void runRecommend();
			}
		}
	});

	async function runRecommend(): Promise<void> {
		recLoading = true;
		errText = '';
		const res = await apiPost<RecommendPayload>('/admin/control/system', {
			action: 'harness_recommend',
			need: needText.trim() || undefined,
			min_autonomy: minAutonomy || undefined,
			open_source_only: openSourceOnly,
			low_ram: lowRam,
			require_full_hooks: requireHooks,
			dry_run: true
		});
		recLoading = false;
		if (res.ok) recData = res.data;
		else errText = res.message;
	}

	async function runCompare(): Promise<void> {
		const ids = compareIds
			.split(',')
			.map((s) => s.trim())
			.filter(Boolean);
		if (ids.length < 2) {
			errText = 'Enter at least 2 comma-separated harness IDs to compare.';
			return;
		}
		recLoading = true;
		errText = '';
		const res = await apiPost<ComparePayload>('/admin/control/system', {
			action: 'harness_compare',
			harnesses: ids,
			dry_run: true
		});
		recLoading = false;
		if (res.ok) cmpData = res.data;
		else errText = res.message;
	}

	async function loadInstallPreview(id: string): Promise<void> {
		if (!id) return;
		installBusy = true;
		errText = '';
		installNotice = '';
		stage1Approved = false;
		stage2Approved = false;
		licenseApproved = false;
		const res = await apiPost<InstallPreviewPayload>('/admin/control/system', {
			action: 'harness_install',
			harness: id,
			dry_run: true
		});
		installBusy = false;
		if (res.ok) installPreview = res.data;
		else errText = res.message;
	}

	async function executeInstall(): Promise<void> {
		if (!targetHarness || !installPreview || installPreview.requires_sudo) return;
		installBusy = true;
		errText = '';
		const res = await apiPost<Record<string, unknown>>('/admin/control/system', {
			action: 'harness_install',
			harness: targetHarness,
			install_prereqs: stage1Approved,
			accept_license: licenseApproved || undefined,
			dry_run: false
		});
		installBusy = false;
		if (res.ok && res.data.ok !== false) {
			installNotice = `Installed and wired '${targetHarness}' cleanly.`;
			onInstalled();
		} else {
			errText = res.ok ? JSON.stringify(res.data) : res.message;
		}
	}
</script>

{#if open}
	<div
		class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-3"
		role="dialog"
		aria-modal="true"
		aria-labelledby="harness-advisor-title"
		tabindex="-1"
		onkeydown={(e) => e.key === 'Escape' && onClose()}
	>
		<div class="flex max-h-[90vh] w-full max-w-3xl min-w-0 flex-col rounded-xl border border-base-300 bg-base-100 shadow-xl">
			<div class="flex min-w-0 flex-wrap items-center justify-between gap-2 border-b border-base-300 px-4 py-3">
				<h3 id="harness-advisor-title" class="min-w-0 text-sm font-semibold [overflow-wrap:anywhere]">
					Harness Selection Advisor &amp; Two-Stage Installer
				</h3>
				<div class="flex flex-wrap items-center gap-1.5">
					<button
						type="button"
						class="btn btn-xs {activeTab === 'advisor' ? 'btn-primary' : 'btn-ghost'}"
						onclick={() => (activeTab = 'advisor')}
					>
						Recommend &amp; Compare
					</button>
					<button
						type="button"
						class="btn btn-xs {activeTab === 'install' ? 'btn-primary' : 'btn-ghost'}"
						onclick={() => (activeTab = 'install')}
					>
						Two-Stage Install
					</button>
					<button type="button" class="btn btn-ghost btn-xs" onclick={onClose}>Close</button>
				</div>
			</div>

			<div class="flex min-w-0 flex-1 flex-col gap-3 overflow-y-auto p-4 text-xs">
				{#if errText}
					<div role="alert" class="rounded-lg border border-error/45 bg-error/15 p-2.5 text-error [overflow-wrap:anywhere]">
						{errText}
					</div>
				{/if}

				{#if activeTab === 'advisor'}
					<div class="flex min-w-0 flex-col gap-2 rounded-lg border border-base-300 bg-base-200/60 p-3">
						<div class="grid min-w-0 grid-cols-1 gap-2 sm:grid-cols-2">
							<input
								type="text"
								bind:value={needText}
								placeholder="Task need (e.g. unattended terminal coding agent)"
								class="input input-bordered input-xs w-full min-w-0"
							/>
							<select bind:value={minAutonomy} class="select select-bordered select-xs w-full min-w-0">
								<option value="">Any autonomy tier</option>
								<option value="bounded">Bounded autonomy or higher</option>
								<option value="headless">Unattended headless capable</option>
							</select>
						</div>
						<div class="flex min-w-0 flex-wrap items-center gap-3">
							<label class="flex items-center gap-1.5"><input type="checkbox" bind:checked={openSourceOnly} class="checkbox checkbox-xs" /> Open-source only</label>
							<label class="flex items-center gap-1.5"><input type="checkbox" bind:checked={lowRam} class="checkbox checkbox-xs" /> CPU / 4B-12B edit-diff fit</label>
							<label class="flex items-center gap-1.5"><input type="checkbox" bind:checked={requireHooks} class="checkbox checkbox-xs" /> Full lifecycle hooks</label>
							<button type="button" disabled={recLoading} class="btn btn-primary btn-xs ml-auto" onclick={() => void runRecommend()}>
								Run Advisor
							</button>
						</div>
					</div>

					{#if topRec}
						<div class="flex min-w-0 flex-col gap-1.5 rounded-lg border border-success/40 bg-success/10 p-3">
							<div class="flex min-w-0 flex-wrap items-center justify-between gap-2">
								<span class="font-semibold text-base-content [overflow-wrap:anywhere]">
									Top Pick: {topRec.name} ({topRec.id}) · score {topRec.score.toFixed(1)} · walk-away {topRec.walk_away_score}/100
								</span>
								<div class="flex flex-wrap gap-1.5">
									{#if topRec.installed}
										<button type="button" class="btn btn-primary btn-xs" onclick={() => onSelectHarness(topRec.id)}>Wire &amp; Select</button>
									{:else}
										<button type="button" class="btn btn-outline btn-xs" onclick={() => { targetHarness = topRec.id; activeTab = 'install'; void loadInstallPreview(topRec.id); }}>
											Preview Install
										</button>
									{/if}
								</div>
							</div>
							<p class="m-0 text-base-content/80 [overflow-wrap:anywhere]">{topRec.rationale}</p>
							{#if autoPair}
								<div class="mt-1 rounded border border-info/35 bg-info/10 p-2 text-[11px] [overflow-wrap:anywhere]">
									<strong>Hands-Off Auto Pair:</strong> {autoPair.tool_loop_id} + {autoPair.edit_diff_id} ({autoPair.rationale})
								</div>
							{/if}
						</div>
					{/if}

					<div class="flex min-w-0 flex-col gap-2 rounded-lg border border-base-300 bg-base-200/60 p-3">
						<div class="flex min-w-0 flex-wrap items-center gap-2">
							<input type="text" bind:value={compareIds} class="input input-bordered input-xs min-w-0 flex-1 font-mono" aria-label="Harnesses to compare" />
							<button type="button" disabled={recLoading} class="btn btn-outline btn-xs" onclick={() => void runCompare()}>Compare</button>
						</div>
						{#if cmpData}
							{#each cmpData.graveyard_warnings ?? [] as g (g.id)}
								<div class="rounded border border-warning/50 bg-warning/15 p-2 text-[11px] text-warning [overflow-wrap:anywhere]">
									<strong>Graveyard Warning ({g.status}):</strong> {g.id}: {g.reason} (use {g.replacement_id ?? 'opencode'})
								</div>
							{/each}
							<div class="overflow-x-auto">
								<table class="table table-xs w-full">
									<thead><tr><th>harness</th><th>tier</th><th>edit</th><th>walk-away</th><th>hooks</th><th>license</th></tr></thead>
									<tbody>
										{#each cmpData.rows ?? [] as r (r.id)}
											<tr>
												<td class="font-mono">{r.id}</td>
												<td>{r.tier}</td>
												<td class="font-mono">{r.edit_format}</td>
												<td class="font-mono">{r.walk_away_score}/100</td>
												<td>{r.rubric?.lifecycle_hooks ?? '-'}</td>
												<td>{r.rubric?.license_class ?? '-'}</td>
											</tr>
										{/each}
									</tbody>
								</table>
							</div>
						{/if}
					</div>
				{:else}
					<div class="flex min-w-0 flex-col gap-2.5">
						<div class="flex min-w-0 flex-wrap items-center gap-2">
							<input
								type="text"
								bind:value={targetHarness}
								placeholder="Harness ID (e.g. aider, opencode, cecli)"
								class="input input-bordered input-xs min-w-0 flex-1 font-mono"
							/>
							<button type="button" disabled={installBusy || !targetHarness} class="btn btn-outline btn-xs" onclick={() => void loadInstallPreview(targetHarness)}>
								Check Prerequisites
							</button>
						</div>

						{#if installNotice}
							<div class="rounded-lg border border-success/45 bg-success/15 p-2.5 text-success [overflow-wrap:anywhere]">{installNotice}</div>
						{/if}

						{#if installPreview}
							<div class="flex min-w-0 flex-col gap-2 rounded-lg border border-base-300 bg-base-200/60 p-3">
								<div class="font-semibold">Stage 1: Runtime Prerequisites</div>
								{#if (installPreview.missing_prereqs?.length ?? 0) === 0}
									<div class="text-success">All required prerequisites are already installed.</div>
								{:else}
									<div class="text-warning [overflow-wrap:anywhere]">Missing: {installPreview.missing_prereqs?.join(', ')}</div>
									{#each installPreview.prereq_steps ?? [] as step (step.id)}
										<pre class="m-0 rounded bg-base-300/70 p-2 font-mono text-[11px] whitespace-pre-wrap [overflow-wrap:anywhere]">{step.cmd}</pre>
									{/each}
								{/if}

								<div class="mt-1 font-semibold">Stage 2: Harness Installer Command</div>
								<pre class="m-0 rounded bg-base-300/70 p-2 font-mono text-[11px] whitespace-pre-wrap [overflow-wrap:anywhere]">{installPreview.install_cmd ?? 'manual install'}</pre>
								{#if installPreview.licensing}
									<div class="rounded border border-base-300 bg-base-100 p-2 text-[11px] [overflow-wrap:anywhere]">
										<strong>Upstream License:</strong> <span class="font-mono">{installPreview.licensing.spdx_id}</span> ({installPreview.licensing.copyright_owner}; user-fetched subprocess, not bundled by Tuned Chaos LLC)
										{#if installPreview.licensing.tos_notice}
											<div class="mt-0.5 text-warning">{installPreview.licensing.tos_notice}</div>
										{/if}
									</div>
								{/if}

								{#if installPreview.requires_sudo}
									<div role="alert" class="mt-1 rounded border border-warning/50 bg-warning/15 p-2.5 text-warning [overflow-wrap:anywhere]">
										<div class="font-semibold">Root / sudo required: run in an interactive terminal</div>
										<p class="my-1 text-base-content/80">The headless gateway daemon never prompts for sudo passwords. Run this command in your terminal:</p>
										<code class="block rounded bg-base-300 p-1.5 font-mono text-[11px] [overflow-wrap:anywhere]">{installPreview.cli_fallback_cmd}</code>
									</div>
								{:else}
									{#if (installPreview.missing_prereqs?.length ?? 0) > 0}
										<label class="mt-1 flex min-w-0 items-start gap-2">
											<input type="checkbox" bind:checked={stage1Approved} class="checkbox checkbox-xs mt-0.5" />
											<span class="[overflow-wrap:anywhere]">Stage 1 consent: install missing user-space prerequisites ({installPreview.missing_prereqs?.join(', ')})</span>
										</label>
									{/if}
									<label class="flex min-w-0 items-start gap-2">
										<input type="checkbox" bind:checked={stage2Approved} class="checkbox checkbox-xs mt-0.5" />
										<span class="[overflow-wrap:anywhere]">Stage 2 consent: run the installer for {installPreview.harness} and wire it to LocAIlity</span>
									</label>
									{#if needsHarnessLicenseConsent}
										<label class="flex min-w-0 items-start gap-2 text-warning">
											<input type="checkbox" bind:checked={licenseApproved} class="checkbox checkbox-xs mt-0.5" />
											<span class="[overflow-wrap:anywhere]">Upstream license &amp; Terms of Service consent: I acknowledge {installPreview.licensing?.spdx_id ?? 'upstream'} terms ({installPreview.licensing?.copyright_owner ?? 'publisher'}) and sole user compliance responsibility.</span>
										</label>
									{/if}
									<button
										type="button"
										disabled={installBusy || !stage2Approved || ((installPreview.missing_prereqs?.length ?? 0) > 0 && !stage1Approved) || (needsHarnessLicenseConsent && !licenseApproved)}
										class="btn btn-primary btn-xs self-end"
										onclick={() => void executeInstall()}
									>
										Confirm &amp; Install
									</button>
								{/if}
							</div>
						{/if}
					</div>
				{/if}
			</div>
		</div>
	</div>
{/if}
