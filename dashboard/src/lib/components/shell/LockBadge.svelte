<!-- dashboard/src/lib/components/shell/LockBadge.svelte -->
<script lang="ts">
	import type { ExecutionLock } from '$lib/types/control';

	let {
		lock = undefined,
		locks = undefined,
		compact = false
	}: {
		lock?: ExecutionLock | null;
		locks?: readonly ExecutionLock[];
		compact?: boolean;
	} = $props();

	const resolvedLocks = $derived.by(() => {
		if (locks && locks.length > 0) return locks;
		if (lock) return [lock];
		return [];
	});

	const primaryReason = $derived(resolvedLocks.map((l) => l.reason).join('; '));
</script>

{#if resolvedLocks.length > 0}
	<span
		class="inline-flex max-w-full items-center gap-1 rounded-md border border-warning/45 bg-warning/15 px-2 py-0.5 text-xs font-medium text-warning"
		title={primaryReason}
	>
		<svg
			class="h-3.5 w-3.5 shrink-0"
			viewBox="0 0 16 16"
			fill="none"
			stroke="currentColor"
			stroke-width="1.6"
			aria-hidden="true"
		>
			<rect x="3.5" y="7" width="9" height="6.5" rx="1.2" />
			<path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2" />
		</svg>
		<span class="truncate">
			{#if compact}
				Locked ({resolvedLocks.length})
			{:else}
				{resolvedLocks[0].reason}
			{/if}
		</span>
	</span>
{/if}
