<!-- dashboard/src/lib/components/shell/PageSectionsBar.svelte -->
<script lang="ts">
	import { collapseStore } from '$lib/stores/collapse.svelte';
	import type { SectionEntry } from '$lib/utils/nav_catalog';
	import { focusAndScrollSection } from '$lib/utils/section_jump';

	let {
		sections,
		label = 'Jump'
	}: {
		sections: readonly SectionEntry[];
		label?: string;
	} = $props();

	const sectionIds = $derived(sections.map((s) => s.id));
	const allCollapsed = $derived(collapseStore.areAllCollapsed(sectionIds));

	function toggleAll(): void {
		collapseStore.setManyCollapsed(sectionIds, !allCollapsed);
	}
</script>

{#if sections.length > 1}
	<div
		data-testid="page-sections-bar"
		role="navigation"
		aria-label="Page section shortcuts"
		class="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-base-300/80 bg-base-200/60 px-3 py-1.5 text-xs"
	>
		<div class="flex min-w-0 flex-wrap items-center gap-1.5">
			<span class="text-[10px] font-semibold tracking-wider text-base-content/55 uppercase">
				{label}:
			</span>
			{#each sections as sec (sec.id)}
				<button
					type="button"
					data-jump-section={sec.id}
					class="btn btn-ghost btn-xs h-6 min-h-0 rounded-md border border-base-300/70 bg-base-100/75 px-2 text-[11px] font-medium text-base-content/80 hover:border-primary/45 hover:text-primary"
					onclick={() => void focusAndScrollSection(sec.id)}
				>
					{sec.shortLabel}
				</button>
			{/each}
		</div>

		<button
			type="button"
			data-testid="sections-collapse-all"
			class="btn btn-ghost btn-xs h-6 min-h-0 px-2 text-[11px] font-normal text-base-content/65 hover:text-base-content"
			onclick={toggleAll}
		>
			{allCollapsed ? 'Expand all' : 'Collapse all'}
		</button>
	</div>
{/if}
