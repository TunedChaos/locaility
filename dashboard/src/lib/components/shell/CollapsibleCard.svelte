<!-- dashboard/src/lib/components/shell/CollapsibleCard.svelte -->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import { collapseStore } from '$lib/stores/collapse.svelte';

	let {
		id,
		title,
		defaultOpen = true,
		scopeId = '',
		scopeLabel = 'local',
		showScope = false,
		scopeTitle = '',
		countBadge = null,
		class: extraClass = '',
		bodyClass = '',
		headerActions,
		children
	}: {
		id: string;
		title: string;
		defaultOpen?: boolean;
		scopeId?: string;
		scopeLabel?: string;
		showScope?: boolean;
		scopeTitle?: string;
		countBadge?: string | number | null;
		class?: string;
		bodyClass?: string;
		headerActions?: Snippet;
		children: Snippet;
	} = $props();

	const collapsed = $derived(collapseStore.isCollapsed(id, defaultOpen));
</script>

<section
	id="card-{id}"
	data-section-id={id}
	class="card scroll-mt-sticky w-full min-w-0 border border-base-300 bg-base-200/90 shadow-xs {collapsed
		? 'collapsed self-start !h-auto'
		: ''} {extraClass}"
>
	<div
		class="card-head flex min-w-0 flex-wrap items-center gap-2 border-b border-base-300/80 px-3.5 py-2.5 {collapsed
			? 'border-b-0'
			: ''}"
	>
		<h2 class="min-w-0 text-xs font-semibold tracking-wider text-base-content/80 uppercase [overflow-wrap:anywhere]">
			{title}
		</h2>

		{#if scopeId}
			<span
				id={scopeId}
				hidden={!showScope}
				title={scopeTitle || undefined}
				class="badge badge-sm host-scope border-info/35 bg-info/15 font-mono text-[11px] text-info"
			>
				{scopeLabel}
			</span>
		{:else if showScope}
			<span
				title={scopeTitle || undefined}
				class="badge badge-sm host-scope border-info/35 bg-info/15 font-mono text-[11px] text-info"
			>
				{scopeLabel}
			</span>
		{/if}

		{#if countBadge !== null && countBadge !== undefined}
			<span class="badge badge-ghost badge-sm font-mono text-[11px] text-base-content/70">
				{countBadge}
			</span>
		{/if}

		<div class="ml-auto flex flex-wrap items-center gap-1.5">
			{#if headerActions}
				{@render headerActions()}
			{/if}
			<button
				type="button"
				class="btn btn-ghost btn-xs gap-1 text-xs font-normal text-base-content/70 hover:text-base-content"
				aria-expanded={!collapsed}
				aria-controls="body-{id}"
				onclick={() => collapseStore.toggleCollapse(id, defaultOpen)}
			>
				<svg
					class="h-3.5 w-3.5 transition-transform duration-150 {collapsed ? '-rotate-90' : ''}"
					viewBox="0 0 16 16"
					fill="none"
					stroke="currentColor"
					stroke-width="1.8"
					aria-hidden="true"
				>
					<path d="M4 6l4 4 4-4" stroke-linecap="round" stroke-linejoin="round" />
				</svg>
				<span class="collapse-label">{collapsed ? 'Expand' : 'Collapse'}</span>
			</button>
		</div>
	</div>

	<div
		id="body-{id}"
		hidden={collapsed}
		class="card-body min-w-0 overflow-x-auto p-3.5 {collapsed ? 'hidden' : ''} {bodyClass}"
	>
		{@render children()}
	</div>
</section>
