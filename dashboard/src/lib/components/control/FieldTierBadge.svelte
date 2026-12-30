<!-- dashboard/src/lib/components/control/FieldTierBadge.svelte -->
<script lang="ts">
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import { controlStore } from '$lib/stores/control.svelte';

	let {
		path,
		compactLock = true
	}: {
		path: string;
		compactLock?: boolean;
	} = $props();

	const tier = $derived(controlStore.tierForPath(path));
	const activeLocks = $derived(controlStore.locksForPath(path));
	const isDirty = $derived(controlStore.isDirtyPath(path));

	const tierMeta = $derived.by(() => {
		if (tier === 'hot_reload') {
			return {
				label: 'Hot-reload',
				cls: 'border-success/35 bg-success/10 text-success'
			};
		}
		if (tier === 'restart_required') {
			return {
				label: 'Restart required',
				cls: 'border-secondary/45 bg-secondary/15 text-secondary'
			};
		}
		return {
			label: 'Locked while active',
			cls: 'border-info/35 bg-info/10 text-info'
		};
	});
</script>

<span class="inline-flex flex-wrap items-center gap-1">
	{#if isDirty}
		<span
			class="badge badge-xs border-primary/50 bg-primary/15 font-mono text-[10px] text-primary"
			title="Unsaved draft change for {path}"
		>
			edited
		</span>
	{/if}
	<span
		class="badge badge-xs border font-mono text-[10px] whitespace-nowrap {tierMeta.cls}"
		title="Config path: {path}"
	>
		{tierMeta.label}
	</span>
	{#if activeLocks.length > 0}
		<LockBadge locks={activeLocks} compact={compactLock} />
	{/if}
</span>
