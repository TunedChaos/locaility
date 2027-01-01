<!-- dashboard/src/lib/components/shell/NavIcon.svelte -->
<script lang="ts">
	import type { PrimaryRouteKey } from '$lib/utils/nav_catalog';

	export type IconName =
		| PrimaryRouteKey
		| 'menu'
		| 'close'
		| 'search'
		| 'arrow-up'
		| 'sun'
		| 'key';

	let {
		name,
		class: className = 'h-3.5 w-3.5 shrink-0'
	}: {
		name: IconName;
		class?: string;
	} = $props();
</script>

{#if name === 'overview'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
		<rect x="2" y="2" width="5" height="5" rx="1" />
		<rect x="9" y="2" width="5" height="5" rx="1" />
		<rect x="2" y="9" width="5" height="5" rx="1" />
		<rect x="9" y="9" width="5" height="5" rx="1" />
	</svg>
{:else if name === 'live'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
		<path d="M2 8h2.5l1.8-4.2 3.2 8.4 2-4.2H14" stroke-linecap="round" stroke-linejoin="round" />
	</svg>
{:else if name === 'nodes'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
		<rect x="2.2" y="2.5" width="11.6" height="4.2" rx="1" />
		<rect x="2.2" y="9.3" width="11.6" height="4.2" rx="1" />
		<circle cx="4.6" cy="4.6" r="0.7" fill="currentColor" />
		<circle cx="4.6" cy="11.4" r="0.7" fill="currentColor" />
	</svg>
{:else if name === 'models'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
		<path d="M8 2L13.5 5v6L8 14 2.5 11V5L8 2z" stroke-linejoin="round" />
		<path d="M2.5 5L8 8l5.5-3M8 8v6" />
	</svg>
{:else if name === 'energy'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
		<path d="M9 1.8L3.8 8.8H8l-1 5.4 5.2-7H8L9 1.8z" stroke-linejoin="round" />
	</svg>
{:else if name === 'control'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
		<path d="M2.5 4.5h11M2.5 8h11M2.5 11.5h11" stroke-linecap="round" />
		<circle cx="5.5" cy="4.5" r="1.4" fill="currentColor" />
		<circle cx="10.5" cy="8" r="1.4" fill="currentColor" />
		<circle cx="6.5" cy="11.5" r="1.4" fill="currentColor" />
	</svg>
{:else if name === 'api'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
		<path d="M5.4 4.5L2.2 8l3.2 3.5M10.6 4.5L13.8 8l-3.2 3.5M9 3l-2 10" stroke-linecap="round" stroke-linejoin="round" />
	</svg>
{:else if name === 'menu'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.7" aria-hidden="true">
		<path d="M2.5 4h11M2.5 8h11M2.5 12h11" stroke-linecap="round" />
	</svg>
{:else if name === 'close'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.7" aria-hidden="true">
		<path d="M3.5 3.5l9 9M12.5 3.5l-9 9" stroke-linecap="round" />
	</svg>
{:else if name === 'search'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
		<circle cx="7" cy="7" r="4.3" />
		<path d="M10.3 10.3L13.5 13.5" stroke-linecap="round" />
	</svg>
{:else if name === 'arrow-up'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true">
		<path d="M8 12.5V3.5M4 7.5l4-4 4 4" stroke-linecap="round" stroke-linejoin="round" />
	</svg>
{:else if name === 'sun'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true">
		<circle cx="8" cy="8" r="3.2" />
		<path
			d="M8 1.5v1.6M8 12.9v1.6M1.5 8h1.6M12.9 8h1.6M3.4 3.4l1.1 1.1M11.5 11.5l1.1 1.1M12.6 3.4l-1.1 1.1M4.5 11.5l-1.1 1.1"
			stroke-linecap="round"
		/>
	</svg>
{:else if name === 'key'}
	<svg class={className} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
		<circle cx="5.5" cy="8.5" r="2.8" />
		<path d="M8 8.5h6M11.5 8.5v2.2M13.5 8.5v1.6" stroke-linecap="round" />
	</svg>
{/if}
