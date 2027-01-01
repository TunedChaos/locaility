<!-- dashboard/src/lib/components/shell/LicensesModal.svelte -->
<script lang="ts">
	export interface LicensesReport {
		version?: string;
		project?: {
			name?: string;
			copyright?: string;
			code_license?: string;
			docs_and_rules_license?: string;
			commercial_contact?: string;
			commercial_license_scope?: string;
			non_distributor_notice?: string;
			informational_disclaimer?: string;
		};
		active_required_notices?: string[];
		configured_models?: Array<{
			name: string;
			downloaded?: boolean;
			sidecar_present?: boolean;
			consent_recorded?: boolean;
			licensing?: {
				license_id: string;
				display_name: string;
				official_url: string;
				commercial_use: string;
				redistribution: string;
				required_ui_badge?: string | null;
				summary?: string;
			};
			harness_hints?: {
				preferred_edit_format?: string | null;
				recommended_harnesses?: string[];
			} | null;
		}>;
		installed_harnesses?: Array<{
			id: string;
			name: string;
			tier: string;
			installed: boolean;
			wired: boolean;
			consent_recorded?: boolean;
			licensing?: {
				spdx_id: string;
				copyright_owner: string;
				license_url?: string | null;
				tos_notice?: string | null;
			} | null;
		}>;
		catalog_harness_count?: number;
		datasets_and_feeds?: Array<{
			id: string;
			title: string;
			author: string;
			source_url: string;
			license: string;
			license_url: string;
			boundary: string;
		}>;
		supported_external_runtimes?: Array<{
			name: string;
			repo: string;
			license: string;
			bundled: boolean;
		}>;
		third_party_summary?: {
			permissive_only_verified_by_cargo_deny?: boolean;
			multi_license_election?: string;
			bundled_c_libraries?: string[];
			embedded_dashboard_runtime_packages?: string[];
		};
		documents?: {
			notice?: string;
			attributions_markdown?: string;
			disclaimer_markdown?: string;
			third_party_notices_markdown?: string;
		};
	}

	let {
		open = false,
		report = null,
		loading = false,
		onClose
	}: {
		open: boolean;
		report: LicensesReport | null;
		loading?: boolean;
		onClose: () => void;
	} = $props();

	let activeTab = $state<'overview' | 'models' | 'datasets' | 'third_party'>('overview');
</script>

{#if open}
	<div
		class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-3"
		role="dialog"
		aria-modal="true"
		aria-labelledby="licenses-modal-title"
		data-testid="licenses-modal"
		tabindex="-1"
		onkeydown={(e) => e.key === 'Escape' && onClose()}
	>
		<div class="flex max-h-[90vh] w-full max-w-4xl min-w-0 flex-col rounded-xl border border-base-300 bg-base-100 shadow-xl">
			<div class="flex min-w-0 flex-wrap items-center justify-between gap-2 border-b border-base-300 px-4 py-3">
				<div class="min-w-0">
					<h3 id="licenses-modal-title" class="min-w-0 text-sm font-semibold [overflow-wrap:anywhere]">
						Licenses, Third-Party Attributions &amp; Disclaimers
					</h3>
					<p class="m-0 text-[11px] text-base-content/60 [overflow-wrap:anywhere]">
						{report?.project?.copyright ?? 'Copyright 2026 Tuned Chaos LLC'} (v{report?.version ?? '0.0.0'})
					</p>
				</div>
				<div class="flex min-w-0 flex-wrap items-center gap-1.5">
					<button
						type="button"
						class="btn btn-xs {activeTab === 'overview' ? 'btn-primary' : 'btn-ghost'}"
						onclick={() => (activeTab = 'overview')}
					>
						Overview &amp; Shield
					</button>
					<button
						type="button"
						class="btn btn-xs {activeTab === 'models' ? 'btn-primary' : 'btn-ghost'}"
						onclick={() => (activeTab = 'models')}
					>
						Models &amp; Harnesses
					</button>
					<button
						type="button"
						class="btn btn-xs {activeTab === 'datasets' ? 'btn-primary' : 'btn-ghost'}"
						onclick={() => (activeTab = 'datasets')}
					>
						Datasets &amp; Feeds
					</button>
					<button
						type="button"
						class="btn btn-xs {activeTab === 'third_party' ? 'btn-primary' : 'btn-ghost'}"
						onclick={() => (activeTab = 'third_party')}
					>
						Compiled Notices
					</button>
					<button type="button" data-testid="licenses-modal-close" class="btn btn-ghost btn-xs" onclick={onClose}>
						Close
					</button>
				</div>
			</div>

			<div class="flex min-w-0 flex-1 flex-col gap-3 overflow-y-auto p-4 text-xs">
				{#if loading && !report}
					<div class="text-base-content/60">Loading embedded license and attribution report...</div>
				{:else if activeTab === 'overview'}
					{#if (report?.active_required_notices?.length ?? 0) > 0}
						<div class="flex min-w-0 flex-wrap items-center gap-2 rounded-lg border border-info/45 bg-info/10 p-3">
							<span class="font-semibold text-info">Active Required Model Attributions:</span>
							{#each report?.active_required_notices ?? [] as notice (notice)}
								<span class="badge badge-sm border border-info/50 bg-info/15 font-mono text-info [overflow-wrap:anywhere]">
									{notice}
								</span>
							{/each}
						</div>
					{/if}

					<div class="grid min-w-0 grid-cols-1 gap-2.5 sm:grid-cols-2">
						<div class="min-w-0 rounded-lg border border-base-300 bg-base-200/50 p-3">
							<div class="font-semibold text-base-content">LocAIlity Dual-License Split</div>
							<div class="mt-1 flex flex-wrap gap-1.5">
								<span class="badge badge-xs border border-primary/40 bg-primary/15 font-mono text-primary">
									Code: {report?.project?.code_license ?? 'AGPL-3.0-or-later'}
								</span>
								<span class="badge badge-xs border border-success/40 bg-success/15 font-mono text-success">
									Rules &amp; Docs: {report?.project?.docs_and_rules_license ?? 'Apache-2.0'}
								</span>
							</div>
							<p class="mt-1.5 mb-0 text-[11px] text-base-content/75 [overflow-wrap:anywhere]">
								{report?.project?.commercial_license_scope ?? ''}
							</p>
						</div>
						<div class="min-w-0 rounded-lg border border-warning/40 bg-warning/10 p-3">
							<div class="font-semibold text-warning">Non-Distributor &amp; Compliance Boundary</div>
							<p class="mt-1 mb-0 text-[11px] text-base-content/80 [overflow-wrap:anywhere]">
								{report?.project?.non_distributor_notice ?? ''}
							</p>
						</div>
					</div>

					<div class="min-w-0 rounded-lg border border-base-300 bg-base-200/40 p-3">
						<div class="mb-1.5 font-semibold text-base-content">Warranty Disclaimer &amp; Risk Allocation (DISCLAIMER.md)</div>
						<pre class="m-0 max-h-72 overflow-y-auto rounded bg-base-300/60 p-2.5 font-mono text-[11px] whitespace-pre-wrap [overflow-wrap:anywhere]">{report?.documents?.disclaimer_markdown ?? report?.project?.informational_disclaimer ?? ''}</pre>
					</div>
				{:else if activeTab === 'models'}
					<div class="min-w-0 rounded-lg border border-base-300 bg-base-200/40 p-3">
						<div class="mb-2 font-semibold text-base-content">
							Configured Models ({report?.configured_models?.length ?? 0})
						</div>
						{#if (report?.configured_models?.length ?? 0) === 0}
							<div class="text-base-content/60">No models configured yet.</div>
						{:else}
							<div class="flex min-w-0 flex-col gap-2">
								{#each report?.configured_models ?? [] as m (m.name)}
									<div class="flex min-w-0 flex-col gap-1 rounded border border-base-300 bg-base-100 p-2.5">
										<div class="flex min-w-0 flex-wrap items-center justify-between gap-1.5">
											<span class="font-mono font-semibold [overflow-wrap:anywhere]">{m.name}</span>
											<div class="flex flex-wrap items-center gap-1">
												<span class="badge badge-xs border border-base-300 font-mono [overflow-wrap:anywhere]">
													{m.licensing?.display_name ?? m.licensing?.license_id ?? 'unlisted'}
												</span>
												<span class="badge badge-xs font-mono {m.licensing?.commercial_use === 'non_commercial' ? 'border-error/45 bg-error/15 text-error' : m.licensing?.commercial_use === 'allowed' ? 'border-success/45 bg-success/15 text-success' : 'border-warning/45 bg-warning/15 text-warning'}">
													commercial: {m.licensing?.commercial_use ?? 'custom_review'}
												</span>
												{#if m.sidecar_present}
													<span class="badge badge-ghost badge-xs font-mono">.license.json</span>
												{/if}
											</div>
										</div>
										{#if m.licensing?.summary}
											<div class="text-[11px] text-base-content/70 [overflow-wrap:anywhere]">{m.licensing.summary}</div>
										{/if}
										{#if (m.harness_hints?.recommended_harnesses?.length ?? 0) > 0}
											<div class="text-[11px] text-info [overflow-wrap:anywhere]">
												Recommended harnesses: <span class="font-mono">{m.harness_hints?.recommended_harnesses?.join(', ')}</span>
											</div>
										{/if}
									</div>
								{/each}
							</div>
						{/if}
					</div>

					<div class="min-w-0 rounded-lg border border-base-300 bg-base-200/40 p-3">
						<div class="mb-2 font-semibold text-base-content">
							Detected / Wired User-Space Coding Harnesses ({report?.installed_harnesses?.length ?? 0} of {report?.catalog_harness_count ?? 44} cataloged)
						</div>
						{#if (report?.installed_harnesses?.length ?? 0) === 0}
							<div class="text-base-content/60">No external harnesses detected or wired yet.</div>
						{:else}
							<div class="grid min-w-0 grid-cols-1 gap-2 sm:grid-cols-2">
								{#each report?.installed_harnesses ?? [] as h (h.id)}
									<div class="flex min-w-0 flex-col gap-1 rounded border border-base-300 bg-base-100 p-2.5">
										<div class="flex min-w-0 flex-wrap items-center justify-between gap-1">
											<span class="font-semibold [overflow-wrap:anywhere]">{h.name} (<span class="font-mono">{h.id}</span>)</span>
											<span class="badge badge-ghost badge-xs font-mono">{h.licensing?.spdx_id ?? 'Unknown'}</span>
										</div>
										<div class="text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
											Publisher: {h.licensing?.copyright_owner ?? '-'} (user-fetched subprocess)
										</div>
										{#if h.licensing?.tos_notice}
											<div class="text-[11px] text-warning [overflow-wrap:anywhere]">{h.licensing.tos_notice}</div>
										{/if}
									</div>
								{/each}
							</div>
						{/if}
					</div>
				{:else if activeTab === 'datasets'}
					<div class="flex min-w-0 flex-col gap-2">
						{#each report?.datasets_and_feeds ?? [] as f (f.id)}
							<div class="flex min-w-0 flex-col gap-1 rounded-lg border border-base-300 bg-base-200/50 p-3">
								<div class="flex min-w-0 flex-wrap items-center justify-between gap-1.5">
									<span class="font-semibold text-base-content [overflow-wrap:anywhere]">{f.title}</span>
									<span class="badge badge-xs border border-info/45 bg-info/15 font-mono text-info [overflow-wrap:anywhere]">
										{f.license}
									</span>
								</div>
								<div class="text-[11px] text-base-content/70 [overflow-wrap:anywhere]">
									Author: {f.author} · Source: <span class="font-mono">{f.source_url}</span>
								</div>
								<div class="text-[11px] text-base-content/80 [overflow-wrap:anywhere]">{f.boundary}</div>
							</div>
						{/each}
					</div>
				{:else}
					<div class="min-w-0 rounded-lg border border-base-300 bg-base-200/50 p-3">
						<div class="font-semibold text-base-content">Permissive Binary Supply-Chain Summary</div>
						<p class="mt-1 mb-2 text-[11px] text-base-content/75 [overflow-wrap:anywhere]">
							{report?.third_party_summary?.multi_license_election ?? ''}
						</p>
						<div class="flex min-w-0 flex-wrap gap-1.5">
							{#each report?.third_party_summary?.bundled_c_libraries ?? [] as cLib (cLib)}
								<span class="badge badge-ghost badge-xs font-mono [overflow-wrap:anywhere]">{cLib}</span>
							{/each}
							{#each report?.third_party_summary?.embedded_dashboard_runtime_packages ?? [] as pkg (pkg)}
								<span class="badge badge-ghost badge-xs font-mono [overflow-wrap:anywhere]">{pkg}</span>
							{/each}
						</div>
					</div>
					<pre class="m-0 max-h-80 overflow-y-auto rounded-lg border border-base-300 bg-base-300/60 p-3 font-mono text-[11px] whitespace-pre-wrap [overflow-wrap:anywhere]">{report?.documents?.third_party_notices_markdown ?? ''}</pre>
				{/if}
			</div>
		</div>
	</div>
{/if}
