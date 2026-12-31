<!-- dashboard/src/lib/components/control/DiffBackupDrawer.svelte -->
<script lang="ts">
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { MutabilityTier } from '$lib/types/control';
	import {
		formatBackupTimestamp,
		formatBytes,
		formatJsonCompact,
		type ControlDrawerTab
	} from '$lib/utils/control_helpers';

	const open = $derived(controlStore.drawerOpen);
	const activeTab = $derived(controlStore.drawerTab);
	const preview = $derived(controlStore.diffPreview);
	const staged = $derived(controlStore.activeStaged);
	const recent = $derived(controlStore.activeRecent);
	const backups = $derived(controlStore.serverState?.backups ?? []);

	const previewBackupName = $derived(
		typeof preview?.name === 'string' && preview.name ? preview.name : null
	);
	const previewLocks = $derived(preview?.blocking_locks ?? []);

	const reloadSummary = $derived.by(() => {
		const rd = preview?.reload_diff;
		if (!rd || typeof rd !== 'object') return null;
		const asArr = (v: unknown): string[] =>
			Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
		return {
			added: asArr(rd.added),
			removed: asArr(rd.removed),
			changed: asArr(rd.changed),
			profilesChanged: Boolean(rd.profiles_changed),
			restartNeeded: Boolean(rd.restart_needed || preview?.restart_needed)
		};
	});

	function tierPillClass(tier: MutabilityTier): string {
		if (tier === 'hot_reload') return 'border-success/40 bg-success/15 text-success';
		if (tier === 'restart_required') return 'border-secondary/45 bg-secondary/15 text-secondary';
		return 'border-info/40 bg-info/15 text-info';
	}

	function msgClasses(kind: 'info' | 'success' | 'warning' | 'error'): string {
		if (kind === 'success') return 'border-success/45 bg-success/15 text-success';
		if (kind === 'warning') return 'border-warning/50 bg-warning/15 text-warning';
		if (kind === 'error') return 'border-error/45 bg-error/15 text-error';
		return 'border-info/45 bg-info/15 text-info';
	}

	async function handleStageConflict(): Promise<void> {
		const res = await controlStore.stageConflictWhenIdle();
		if (res?.ok) controlStore.drawerTab = 'staged';
	}

	function selectTab(tab: ControlDrawerTab): void {
		controlStore.drawerTab = tab;
	}

	function handleKeydown(ev: KeyboardEvent): void {
		if (open && ev.key === 'Escape') controlStore.closeDrawer();
	}

	async function confirmPreviewApply(mode: 'immediate' | 'stage_when_idle'): Promise<void> {
		if (previewBackupName) {
			const res = await controlStore.restoreBackup(previewBackupName, mode);
			if (res.ok) controlStore.closeDrawer();
			return;
		}
		const res =
			mode === 'immediate' ? await controlStore.applyImmediate() : await controlStore.stageWhenIdle();
		if (res.ok) controlStore.closeDrawer();
	}
</script>

<svelte:window onkeydown={handleKeydown} />

{#if open}
	<div
		class="fixed inset-0 z-50 flex justify-end bg-black/60"
		role="dialog"
		aria-modal="true"
		aria-labelledby="diff-backup-drawer-title"
	>
		<button
			type="button"
			aria-label="Close drawer backdrop"
			class="h-full flex-1 cursor-default"
			onclick={() => controlStore.closeDrawer()}
		></button>

		<div class="flex h-full w-full max-w-3xl flex-col border-l border-base-300 bg-base-200 shadow-2xl">
			<div class="flex flex-wrap items-center justify-between gap-2 border-b border-base-300 px-4 py-3">
				<div class="min-w-0">
					<div class="flex flex-wrap items-center gap-2">
						<h2 id="diff-backup-drawer-title" class="text-sm font-semibold text-base-content">
							Configuration Diff, Staged Queue &amp; Backups
						</h2>
						{#if gatewayStore.hasRemoteNodes || controlStore.isRemoteTarget}
							<span
								data-testid="drawer-target-badge"
								class="badge badge-sm font-mono {controlStore.isRemoteTarget
									? 'border-secondary/45 bg-secondary/15 font-semibold text-secondary'
									: 'border-info/40 bg-info/15 text-info'}"
							>
								Target: {controlStore.targetNode}
							</span>
						{/if}
					</div>
					<p class="text-[11px] text-base-content/65">
						Every mutation writes an automatic timestamped backup before atomic write and reload.
					</p>
				</div>
				<button type="button" class="btn btn-ghost btn-xs" onclick={() => controlStore.closeDrawer()}>
					Close
				</button>
			</div>

			<div role="tablist" aria-label="Diff and backup views" class="flex border-b border-base-300 bg-base-100/70 px-4 pt-2">
				<button
					type="button"
					role="tab"
					aria-selected={activeTab === 'diff'}
					class="border-b-2 px-3 py-2 text-xs font-medium {activeTab === 'diff' ? 'border-primary text-primary' : 'border-transparent text-base-content/70 hover:text-base-content'}"
					onclick={() => selectTab('diff')}
				>
					Dry-Run Diff Preview
					{#if (preview?.changes?.length ?? 0) > 0}
						<span class="badge badge-xs ml-1 font-mono">{preview?.changes.length}</span>
					{/if}
				</button>
				<button
					type="button"
					role="tab"
					aria-selected={activeTab === 'staged'}
					class="border-b-2 px-3 py-2 text-xs font-medium {activeTab === 'staged' ? 'border-primary text-primary' : 'border-transparent text-base-content/70 hover:text-base-content'}"
					onclick={() => selectTab('staged')}
				>
					Staged Queue &amp; Activity
					{#if staged.length > 0}
						<span class="badge badge-warning badge-xs ml-1 font-mono">{staged.length}</span>
					{/if}
				</button>
				<button
					type="button"
					role="tab"
					aria-selected={activeTab === 'backups'}
					class="border-b-2 px-3 py-2 text-xs font-medium {activeTab === 'backups' ? 'border-primary text-primary' : 'border-transparent text-base-content/70 hover:text-base-content'}"
					onclick={() => selectTab('backups')}
				>
					Config Backups ({backups.length})
				</button>
			</div>

			<div class="flex-1 overflow-y-auto p-4 text-xs">
				{#if controlStore.conflictLocks.length > 0}
					<div role="alert" class="mb-3 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-warning/50 bg-warning/15 px-3 py-2">
						<div class="flex min-w-0 flex-wrap items-center gap-2">
							<span class="font-semibold text-warning">409 Execution Lock Conflict:</span>
							<LockBadge locks={controlStore.conflictLocks} />
							<span class="text-base-content/85">
								{controlStore.conflictRestoreName
									? `Restore of ${controlStore.conflictRestoreName} blocked while active.`
									: controlStore.lastMessage?.text || 'Activity started before immediate apply completed.'}
							</span>
						</div>
						<div class="flex flex-wrap items-center gap-1.5">
							<button type="button" disabled={controlStore.submitting} class="btn btn-warning btn-xs font-medium" onclick={() => void handleStageConflict()}>
								Stage &amp; apply automatically when idle
							</button>
							<button type="button" class="btn btn-ghost btn-xs" onclick={() => controlStore.clearConflict()}>Dismiss</button>
						</div>
					</div>
				{:else if controlStore.lastMessage}
					<div role="status" class="mb-3 flex items-center justify-between gap-2 rounded-lg border px-3 py-2 {msgClasses(controlStore.lastMessage.kind)}">
						<span>{controlStore.lastMessage.text}</span>
						<button type="button" class="btn btn-ghost btn-xs" onclick={() => (controlStore.lastMessage = null)}>Dismiss</button>
					</div>
				{/if}

				{#if activeTab === 'diff'}
					<div class="flex flex-col gap-3">
						<div class="flex flex-wrap items-center justify-between gap-2">
							{#if previewBackupName}
								<span class="badge badge-sm border-info/40 bg-info/15 font-mono text-info">
									Restore preview: {previewBackupName}
								</span>
							{:else}
								<span class="text-base-content/70">
									{controlStore.dirtyCount} pending draft {controlStore.dirtyCount === 1 ? 'field' : 'fields'}
								</span>
							{/if}
							{#if controlStore.dirtyCount > 0}
								<button
									type="button"
									disabled={controlStore.submitting}
									class="btn btn-outline btn-xs"
									onclick={() => void controlStore.previewDryRun(false)}
								>
									Refresh Draft Dry-Run
								</button>
							{/if}
						</div>

						{#if previewLocks.length > 0}
							<div class="flex flex-wrap items-center gap-2 rounded-md border border-warning/45 bg-warning/15 p-2.5">
								<LockBadge locks={previewLocks} />
								<span class="text-warning">
									Immediate apply is blocked while active locks hold touched scopes. Stage for Idle auto-applies when drained.
								</span>
							</div>
						{/if}

						{#if reloadSummary}
							<div class="grid grid-cols-2 gap-2 rounded-lg border border-base-300 bg-base-100 p-3 sm:grid-cols-5">
								<div class="min-w-0"><div class="text-[11px] text-base-content/60">Added</div><div class="font-mono font-semibold [overflow-wrap:anywhere]">{reloadSummary.added.join(', ') || '0'}</div></div>
								<div class="min-w-0"><div class="text-[11px] text-base-content/60">Removed</div><div class="font-mono font-semibold [overflow-wrap:anywhere]">{reloadSummary.removed.join(', ') || '0'}</div></div>
								<div class="min-w-0"><div class="text-[11px] text-base-content/60">Changed</div><div class="font-mono font-semibold [overflow-wrap:anywhere]">{reloadSummary.changed.join(', ') || '0'}</div></div>
								<div class="min-w-0"><div class="text-[11px] text-base-content/60">Profiles</div><div class="font-mono font-semibold">{reloadSummary.profilesChanged ? 'changed' : 'same'}</div></div>
								<div class="min-w-0"><div class="text-[11px] text-base-content/60">Restart</div><div class="font-mono font-semibold {reloadSummary.restartNeeded ? 'text-secondary' : ''}">{reloadSummary.restartNeeded ? 'needed' : 'no'}</div></div>
							</div>
						{/if}

						{#if !preview}
							<div class="rounded-lg border border-base-300 bg-base-100 p-4 text-base-content/65">
								No dry-run preview loaded yet. Edit fields in the Control Panel and click Preview Dry-Run, or preview a backup restore.
							</div>
						{:else if preview.changes.length === 0}
							<div class="rounded-lg border border-base-300 bg-base-100 p-4 text-base-content/65">
								Dry-run produced 0 leaf differences against the current on-disk config.json.
							</div>
						{:else}
							<div class="overflow-x-auto rounded-lg border border-base-300 bg-base-100">
								<table class="table table-xs w-full">
									<thead><tr><th>path</th><th>before</th><th>after</th><th>tier</th><th>locked_by</th></tr></thead>
									<tbody>
										{#each preview.changes as ch (ch.path)}
											<tr>
												<td class="font-mono font-medium">{ch.path}</td>
												<td class="max-w-44 break-all font-mono text-[11px] text-base-content/65">{formatJsonCompact(ch.before)}</td>
												<td class="max-w-44 break-all font-mono text-[11px] text-primary">{formatJsonCompact(ch.after)}</td>
												<td><span class="badge badge-xs border font-mono {tierPillClass(ch.tier)}">{ch.tier}</span></td>
												<td class="text-[11px] text-warning">{ch.locked_by?.length ? ch.locked_by.join('; ') : '-'}</td>
											</tr>
										{/each}
									</tbody>
								</table>
							</div>
							<div class="flex flex-wrap items-center justify-end gap-2 pt-1">
								<button type="button" disabled={controlStore.submitting} class="btn btn-warning btn-outline btn-sm" onclick={() => void confirmPreviewApply('stage_when_idle')}>
									{previewBackupName ? 'Stage Restore for Idle' : 'Stage for Idle'}
								</button>
								<button type="button" disabled={controlStore.submitting || previewLocks.length > 0} class="btn btn-primary btn-sm" onclick={() => void confirmPreviewApply('immediate')}>
									{previewBackupName ? 'Restore Now' : 'Apply Now'}
								</button>
							</div>
						{/if}
					</div>
				{:else if activeTab === 'staged'}
					<div class="flex flex-col gap-4">
						<div>
							<h3 class="mb-2 text-xs font-semibold tracking-wider text-base-content/75 uppercase">Staged for Idle Queue ({staged.length})</h3>
							{#if staged.length === 0}
								<div class="rounded-lg border border-base-300 bg-base-100 p-3 text-base-content/60">No staged mutations waiting for idle locks.</div>
							{:else}
								<div class="flex flex-col gap-2">
									{#each staged as item (item.id)}
										<div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-warning/40 bg-base-100 p-3">
											<div class="flex flex-col gap-0.5">
												<div class="flex flex-wrap items-center gap-1.5">
													<span class="font-mono font-semibold">{item.summary}</span>
													<span class="badge badge-ghost badge-xs font-mono">{item.kind}</span>
													{#if item.restart_needed}
														<span class="badge badge-xs border-secondary/45 bg-secondary/15 font-mono text-secondary">restart_needed</span>
													{/if}
												</div>
												<div class="font-mono text-[11px] text-base-content/60">
													id: {item.id} | queued: {item.created_at} | waiting on: {item.scopes.map((s) => ('target' in s && s.target ? `${s.scope}:${s.target}` : s.scope)).join(', ') || 'idle'}
												</div>
											</div>
											<button type="button" disabled={controlStore.submitting} class="btn btn-outline btn-error btn-xs" onclick={() => void controlStore.cancelStaged(item.id)}>
												Cancel
											</button>
										</div>
									{/each}
								</div>
							{/if}
						</div>

						<div>
							<h3 class="mb-2 text-xs font-semibold tracking-wider text-base-content/75 uppercase">Recent Staged Activity ({recent.length})</h3>
							{#if recent.length === 0}
								<div class="rounded-lg border border-base-300 bg-base-100 p-3 text-base-content/60">No staged items have executed in this gateway session yet.</div>
							{:else}
								<div class="flex flex-col gap-2">
									{#each recent as rec (rec.id)}
										<div class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-3">
											<div class="flex flex-wrap items-center gap-2">
												<span class="badge badge-xs border font-mono {rec.ok ? 'border-success/45 bg-success/15 text-success' : 'border-error/45 bg-error/15 text-error'}">
													{rec.ok ? 'ok' : 'error'}
												</span>
												<span class="font-medium">{rec.summary}</span>
												{#if rec.restart_needed}
													<span class="badge badge-xs border-secondary/45 bg-secondary/15 font-mono text-secondary">restart_needed</span>
												{/if}
												<span class="ml-auto font-mono text-[11px] text-base-content/60">{rec.finished_at}</span>
											</div>
											{#if rec.error}<div class="font-mono text-[11px] text-error [overflow-wrap:anywhere]">{rec.error}</div>{/if}
										</div>
									{/each}
								</div>
							{/if}
						</div>
					</div>
				{:else}
					<div class="flex flex-col gap-3">
						<div class="flex items-center justify-between">
							<span class="text-base-content/70">Automatic snapshots matching <code class="font-mono">config.json.locaility-bak-*</code></span>
							<button type="button" disabled={controlStore.loading} class="btn btn-ghost btn-xs" onclick={() => void controlStore.loadState()}>Refresh List</button>
						</div>
						{#if backups.length === 0}
							<div class="rounded-lg border border-base-300 bg-base-100 p-4 text-base-content/60">No config backups found in state directory yet.</div>
						{:else}
							<div class="overflow-x-auto rounded-lg border border-base-300 bg-base-100">
								<table class="table table-xs w-full">
									<thead><tr><th>backup filename</th><th>modified</th><th class="text-right">size</th><th class="text-right">actions</th></tr></thead>
									<tbody>
										{#each backups as b (b.name)}
											<tr>
												<td class="font-mono text-[11px]">{b.name}</td>
												<td class="font-mono text-[11px] text-base-content/70">{formatBackupTimestamp(b.modified_ts)}</td>
												<td class="text-right font-mono text-[11px] tabular-nums">{formatBytes(b.size_bytes)}</td>
												<td class="text-right">
													<div class="inline-flex flex-wrap justify-end gap-1">
														<button type="button" disabled={controlStore.submitting} class="btn btn-outline btn-xs" onclick={() => void controlStore.restoreBackup(b.name, 'dry_run')}>Preview Restore Diff</button>
														<button type="button" disabled={controlStore.submitting} class="btn btn-warning btn-outline btn-xs" onclick={() => void controlStore.restoreBackup(b.name, 'stage_when_idle')}>Stage Restore for Idle</button>
														<button type="button" disabled={controlStore.submitting} class="btn btn-primary btn-xs" onclick={() => void controlStore.restoreBackup(b.name, 'immediate')}>Restore Now</button>
													</div>
												</td>
											</tr>
										{/each}
									</tbody>
								</table>
							</div>
						{/if}
					</div>
				{/if}
			</div>
		</div>
	</div>
{/if}
