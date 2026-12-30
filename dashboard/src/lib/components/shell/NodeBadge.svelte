<!-- dashboard/src/lib/components/shell/NodeBadge.svelte -->
<script lang="ts">
	let {
		node = 'local',
		muted = false
	}: {
		node?: string | null;
		muted?: boolean;
	} = $props();

	const name = $derived(node && node.trim() ? node.trim() : 'local');
	const isWorker = $derived(name !== 'local');
</script>

<span
	class="badge badge-sm live-node font-mono text-[11px] font-medium whitespace-nowrap {isWorker
		? 'live-node-worker'
		: ''} {muted
		? 'live-node-muted border-base-300 bg-base-300/40 text-base-content/55'
		: isWorker
			? 'border-secondary/40 bg-secondary/15 text-secondary'
			: 'border-info/40 bg-info/15 text-info'}"
>
	{name}
</span>
