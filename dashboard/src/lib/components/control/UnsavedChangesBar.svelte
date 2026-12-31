<!-- dashboard/src/lib/components/control/UnsavedChangesBar.svelte -->
<script lang="ts">
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';

	let {
		unsavedBarHeight = $bindable(0)
	}: {
		unsavedBarHeight?: number;
	} = $props();

	let measuredHeight = $state(0);

	const dirtyCount = $derived(controlStore.dirtyCount);
	const otherDirtyCount = $derived(controlStore.otherDevicesDirtyCount);
	const tiers = $derived(controlStore.tierCounts);
	const stagedCount = $derived(controlStore.activeStaged.length);
	const conflictLocks = $derived(controlStore.conflictLocks);
	const liveBlockingLocks = $derived(controlStore.activeBlockingLocks);
	const restartRequired = $derived(controlStore.activeRestartRequired);

	const visible = $derived(
		dirtyCount > 0 ||
			otherDirtyCount > 0 ||
			stagedCount > 0 ||
			conflictLocks.length > 0 ||
			restartRequired
	);

	$effect(() => {
		unsavedBarHeight = visible ? measuredHeight : 0;
	});

	const applyBlockedByLiveLock = $derived(liveBlockingLocks.length > 0);
	const applyDisabled = $derived(
		controlStore.submitting || dirtyCount === 0 || applyBlockedByLiveLock
	);
	const stageDisabled = $derived(
		controlStore.submitting || (dirtyCount === 0 && !controlStore.conflictRestoreName)
	);

	function handleOpenPreviewOrQueue(): void {
		if (dirtyCount > 0) {
			void controlStore.previewDryRun(true);
		} else if (stagedCount > 0) {
			controlStore.openDrawer('staged');
		} else {
			controlStore.openDrawer('backups');
		}
	}
</script>

{#if visible}
	<aside
		bind:offsetHeight={measuredHeight}
		aria-label="Configuration change controls"
		class="sticky bottom-0 z-40 border-t border-base-300 bg-base-200/95 px-4 py-2.5 shadow-lg backdrop-blur-xs"
	>
		<div class="mx-auto flex max-w-[1600px] flex-col gap-2">
			{#if conflictLocks.length > 0}
				<div
					role="alert"
					class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-warning/50 bg-warning/15 px-3 py-2 text-xs"
				>
					<div class="flex min-w-0 flex-wrap items-center gap-2">
						<span class="font-semibold text-warning">
							409 Execution Lock Conflict:
						</span>
						<LockBadge locks={conflictLocks} />
						<span class="text-base-content/80">
							{#if controlStore.conflictRestoreName}
								Restore of {controlStore.conflictRestoreName} was blocked by active locks.
							{:else}
								Activity started before immediate apply completed. Your draft changes are intact.
							{/if}
						</span>
					</div>
					<div class="flex flex-wrap items-center gap-1.5">
						<button
							type="button"
							disabled={controlStore.submitting}
							class="btn btn-warning btn-xs font-medium"
							onclick={() => void controlStore.stageConflictWhenIdle()}
						>
							Stage &amp; apply automatically when idle
						</button>
						<button
							type="button"
							class="btn btn-ghost btn-xs"
							onclick={() => controlStore.clearConflict()}
						>
							Dismiss
						</button>
					</div>
				</div>
			{/if}

			<div class="flex flex-wrap items-center justify-between gap-2.5 text-xs">
				<div class="flex flex-wrap items-center gap-1.5">
					{#if gatewayStore.hasRemoteNodes || controlStore.isRemoteTarget}
						<span
							data-testid="unsaved-target-badge"
							class="badge badge-sm font-mono {controlStore.isRemoteTarget
								? 'border-secondary/45 bg-secondary/15 font-semibold text-secondary'
								: 'border-info/40 bg-info/15 text-info'}"
						>
							Target: {controlStore.targetNode}
						</span>
					{/if}
					{#if otherDirtyCount > 0}
						<span class="badge badge-warning badge-sm font-mono tabular-nums">
							+{otherDirtyCount} unsaved on other device(s)
						</span>
					{/if}
					{#if dirtyCount > 0}
						<span class="font-semibold text-base-content">
							{dirtyCount} unsaved {dirtyCount === 1 ? 'edit' : 'edits'}:
						</span>
						<span class="badge badge-sm border-success/40 bg-success/15 font-mono text-success tabular-nums">
							{tiers.hotReload} hot-reload
						</span>
						<span class="badge badge-sm border-info/40 bg-info/15 font-mono text-info tabular-nums">
							{tiers.executionLocked} execution-locked
						</span>
						<span class="badge badge-sm border-secondary/45 bg-secondary/15 font-mono text-secondary tabular-nums">
							{tiers.restartRequired} restart required
						</span>
					{/if}

					{#if stagedCount > 0}
						<button
							type="button"
							class="badge badge-sm cursor-pointer border-warning/45 bg-warning/15 font-mono text-warning tabular-nums hover:bg-warning/25"
							onclick={() => controlStore.openDrawer('staged')}
						>
							{stagedCount} staged waiting for idle
						</button>
					{:else if dirtyCount > 0}
						<span class="badge badge-ghost badge-sm font-mono text-base-content/65 tabular-nums">
							0 staged waiting for idle
						</span>
					{/if}

					{#if applyBlockedByLiveLock}
						<LockBadge locks={liveBlockingLocks} />
					{/if}

					{#if restartRequired}
						<span
							class="badge badge-sm border-error/45 bg-error/15 font-mono font-semibold text-error"
							title="A previously applied change requires restarting the target service to take full effect"
						>
							{controlStore.isRemoteTarget
								? `${controlStore.targetNode} restart required`
								: 'Gateway restart required'}
						</span>
					{/if}
				</div>

				<div class="ml-auto flex flex-wrap items-center gap-1.5">
					<button
						id="control-open-diff"
						type="button"
						disabled={controlStore.submitting}
						class="btn btn-outline btn-xs"
						onclick={handleOpenPreviewOrQueue}
					>
						{dirtyCount > 0 ? 'Preview Dry-Run / Backups' : 'Staged Queue / Backups'}
					</button>

					{#if dirtyCount > 0}
						<button
							id="control-discard"
							type="button"
							disabled={controlStore.submitting}
							class="btn btn-ghost btn-xs text-base-content/75"
							onclick={() => controlStore.discardAll()}
						>
							Discard
						</button>

						<button
							id="control-stage-idle"
							type="button"
							disabled={stageDisabled}
							class="btn btn-warning btn-outline btn-xs"
							onclick={() => void controlStore.stageWhenIdle()}
						>
							Stage for Idle
						</button>

						<button
							id="control-apply-now"
							type="button"
							disabled={applyDisabled}
							title={applyBlockedByLiveLock
								? `Blocked by live lock: ${liveBlockingLocks.map((l) => l.reason).join('; ')}`
								: 'Validate, back up config.json, write, and hot-reload immediately'}
							class="btn btn-primary btn-xs"
							onclick={() => void controlStore.applyImmediate()}
						>
							{controlStore.submitting ? 'Applying...' : 'Apply Now'}
						</button>
					{/if}
				</div>
			</div>
		</div>
	</aside>
{/if}
