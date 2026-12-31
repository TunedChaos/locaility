<!-- dashboard/src/lib/components/shell/ModeBadges.svelte -->
<script lang="ts">
	import { formatRuntimeLabel, formatTierBadge, formatUrgencyBadge } from '$lib/utils/mode_helpers';

	let {
		mode = null,
		modes = null,
		muted = false,
		runtime = null,
		urgency = null,
		showUrgencyPrefix = false,
		size = 'xs'
	}: {
		mode?: string | null;
		modes?: readonly string[] | null;
		muted?: boolean;
		runtime?: string | null;
		urgency?: string | null;
		showUrgencyPrefix?: boolean;
		size?: 'xs' | 'sm';
	} = $props();

	const tierBadges = $derived.by(() => {
		if (modes && modes.length > 0) {
			const seen = new Set<string>();
			const out: Array<{ label: string; classes: string }> = [];
			for (const m of modes) {
				if (typeof m !== 'string' || !m.trim()) continue;
				const tb = formatTierBadge(m);
				if (seen.has(tb.label)) continue;
				seen.add(tb.label);
				out.push(tb);
			}
			return out;
		}
		if (mode && mode.trim()) {
			return [formatTierBadge(mode)];
		}
		return [];
	});

	const runtimeLabel = $derived(formatRuntimeLabel(runtime));
	const urgBadge = $derived(formatUrgencyBadge(urgency));
	const hasAny = $derived(tierBadges.length > 0 || Boolean(runtimeLabel) || Boolean(urgBadge));
</script>

{#if hasAny}
	<span class="mode-badges inline-flex min-w-0 flex-wrap items-center gap-1">
		{#each tierBadges as tb (tb.label)}
			<span
				class="pill badge {size === 'sm' ? 'badge-sm text-[11px]' : 'badge-xs text-[10px]'} font-mono whitespace-nowrap {muted
					? 'border-base-300 bg-base-200/70 text-base-content/55'
					: tb.classes}"
			>
				{tb.label}
			</span>
		{/each}
		{#if runtimeLabel}
			<span
				class="pill badge {size === 'sm' ? 'badge-sm text-[11px]' : 'badge-xs text-[10px]'} border-base-300 bg-base-200 font-mono whitespace-nowrap text-base-content/75"
			>
				{runtimeLabel}
			</span>
		{/if}
		{#if urgBadge}
			<span
				class="pill badge {size === 'sm' ? 'badge-sm text-[11px]' : 'badge-xs text-[10px]'} font-mono whitespace-nowrap {urgBadge.classes}"
			>
				{showUrgencyPrefix ? `urgency: ${urgBadge.label}` : urgBadge.label}
			</span>
		{/if}
	</span>
{/if}
