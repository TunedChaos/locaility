<!-- dashboard/src/lib/components/shell/UuidCopyPill.svelte -->
<script lang="ts">
	import { copyTextToClipboard, shortUuid } from '$lib/utils/slot_order';

	let {
		uuid,
		mode = 'compact',
		label = '',
		testId = 'uuid-copy-pill'
	}: {
		uuid?: string | null;
		mode?: 'compact' | 'full';
		label?: string;
		testId?: string;
	} = $props();

	let copied = $state(false);
	let copyTimer: ReturnType<typeof setTimeout> | null = null;

	const cleanUuid = $derived((uuid ?? '').trim());
	const displayUuid = $derived(mode === 'full' ? cleanUuid : shortUuid(cleanUuid));

	async function handleCopy(): Promise<void> {
		if (!cleanUuid) return;
		const ok = await copyTextToClipboard(cleanUuid);
		if (!ok) return;
		copied = true;
		if (copyTimer !== null) clearTimeout(copyTimer);
		copyTimer = setTimeout(() => {
			copied = false;
			copyTimer = null;
		}, 1600);
	}
</script>

{#if cleanUuid}
	<button
		type="button"
		data-testid={testId}
		data-uuid={cleanUuid}
		title={`Copy full UUID: ${cleanUuid}`}
		aria-label={`Copy UUID ${cleanUuid}`}
		onclick={() => void handleCopy()}
		class="inline-flex max-w-full min-w-0 items-center gap-1 rounded-md border px-1.5 py-0.5 text-left font-mono text-[10px] leading-tight transition-colors {copied
			? 'border-success/50 bg-success/15 text-success'
			: 'border-base-300 bg-base-200/80 text-base-content/70 hover:border-primary/45 hover:text-base-content'}"
	>
		{#if label}
			<span class="shrink-0 text-[9px] tracking-wide text-base-content/50 uppercase">{label}</span>
		{/if}
		<span class="min-w-0 [overflow-wrap:anywhere]">{displayUuid}</span>
		{#if copied}
			<span class="shrink-0 font-sans text-[10px] font-medium text-success">Copied</span>
		{:else}
			<svg
				class="h-2.5 w-2.5 shrink-0 opacity-70"
				viewBox="0 0 16 16"
				fill="none"
				stroke="currentColor"
				stroke-width="1.5"
				aria-hidden="true"
			>
				<rect x="5.2" y="5.2" width="8.3" height="8.3" rx="1.4" />
				<path d="M10.5 5.2V3.6A1.4 1.4 0 0 0 9.1 2.2H3.6A1.4 1.4 0 0 0 2.2 3.6v5.5a1.4 1.4 0 0 0 1.4 1.4h1.6" />
			</svg>
		{/if}
	</button>
{/if}
