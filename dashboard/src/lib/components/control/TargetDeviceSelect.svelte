<!-- dashboard/src/lib/components/control/TargetDeviceSelect.svelte -->
<script lang="ts">
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { cleanVersion } from '$lib/utils/format';

	let {
		onSelectTarget
	}: {
		onSelectTarget: (targetNode: string) => void;
	} = $props();

	const dirtyMap = $derived(controlStore.dirtyCountsByDevice);
	const otherDirty = $derived(controlStore.otherDevicesDirtyCount);
	const canSshRestart = $derived(
		controlStore.isRemoteTarget &&
			controlStore.activeRestartRequired &&
			Boolean(controlStore.serverState?.node_meta?.has_ssh_target)
	);
	const workerBusyLocked = $derived(
		controlStore.isRemoteTarget && controlStore.activeLocks.length > 0
	);

	function localOptionLabel(): string {
		const d = dirtyMap.local ?? 0;
		return d > 0 ? `local (coordinator) (${d} unsaved)` : 'local (coordinator)';
	}

	function workerOptionLabel(
		name: string,
		state: string | null | undefined,
		enabled: boolean | null | undefined,
		version: string | null | undefined
	): string {
		const status = enabled === false ? 'drained' : state || 'ready';
		const ver = version ? `, v${cleanVersion(version)}` : '';
		const d = dirtyMap[name] ?? 0;
		const dirtySuffix = d > 0 ? ` (${d} unsaved)` : '';
		return `${name} (${status}${ver})${dirtySuffix}`;
	}
</script>

{#if gatewayStore.hasRemoteNodes || controlStore.isRemoteTarget}
	<div class="flex min-w-0 flex-wrap items-center gap-1.5">
		<label class="flex min-w-0 items-center gap-1.5 text-xs">
			<span class="shrink-0 text-[11px] font-semibold tracking-wide text-base-content/65 uppercase">
				Target
			</span>
			<select
				data-testid="control-target-device"
				aria-label="Target device"
				value={controlStore.targetNode}
				onchange={(e) => onSelectTarget(e.currentTarget.value)}
				class="select select-bordered select-xs max-w-[17rem] min-w-0 bg-base-100 font-mono text-xs font-medium"
			>
				<option value="local">{localOptionLabel()}</option>
				{#each gatewayStore.nodes as w (w.name)}
					<option value={w.name}>
						{workerOptionLabel(w.name, w.state, w.enabled, w.version)}
					</option>
				{/each}
				{#if controlStore.isRemoteTarget && !gatewayStore.nodes.some((n) => n.name === controlStore.targetNode)}
					<option value={controlStore.targetNode}>{controlStore.targetNode}</option>
				{/if}
			</select>
		</label>

		{#if otherDirty > 0}
			<span
				data-testid="control-other-device-dirty"
				title="Unsaved draft edits are preserved separately on other device(s)"
				class="badge badge-warning badge-xs font-mono tabular-nums"
			>
				+{otherDirty} other device
			</span>
		{/if}

		{#if canSshRestart}
			<button
				type="button"
				data-testid="control-restart-worker-ssh"
				disabled={controlStore.submitting}
				class="btn btn-warning btn-xs"
				onclick={() =>
					void controlStore.restartRemoteService(
						workerBusyLocked ? 'stage_when_idle' : 'immediate'
					)}
			>
				{workerBusyLocked ? 'Stage SSH Restart' : 'Restart Worker via SSH'}
			</button>
		{/if}
	</div>
{/if}
