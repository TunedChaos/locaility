<!-- dashboard/src/lib/components/shell/AppNav.svelte -->
<script lang="ts">
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import NavIcon from '$lib/components/shell/NavIcon.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { badgeToneClasses, derivePrimaryNavItems } from '$lib/utils/nav_badges';

	let {
		navHeight = $bindable(0)
	}: {
		navHeight?: number;
	} = $props();

	const activeItems = $derived(
		derivePrimaryNavItems({
			pathname: page.url.pathname,
			resolveHref: (p) => resolve(p),
			liveActive: gatewayStore.activeLiveCount,
			healthQueued: gatewayStore.health?.queued,
			liveUpcomingCount: gatewayStore.live?.upcoming?.length,
			downNodesCount: gatewayStore.downNodesCount,
			hasRemoteNodes: gatewayStore.hasRemoteNodes,
			totalNodesCount: gatewayStore.totalNodesCount,
			localProfilesCount: gatewayStore.profiles?.local?.length ?? 0,
			upsOnBattery: gatewayStore.upsOnBattery,
			dirtyCount: controlStore.dirtyCount,
			stagedCount: gatewayStore.control.staged.length,
			restartRequired: gatewayStore.control.restart_required
		})
	);
</script>

<nav
	bind:offsetHeight={navHeight}
	aria-label="Dashboard sections"
	style="top: var(--app-header-h, 48px);"
	class="hidden sm:block w-full shrink-0 border-b border-base-300 bg-base-200/95 backdrop-blur-xs sm:sticky sm:z-20 lg:static lg:z-auto lg:w-52 lg:border-r lg:border-b-0 lg:bg-transparent lg:backdrop-blur-none"
>
	<ul
		style="top: calc(var(--app-header-h, 48px) + 1rem);"
		class="no-scrollbar mx-auto flex max-w-[1600px] items-center gap-1 overflow-x-auto px-3 py-1.5 lg:sticky lg:flex-col lg:items-stretch lg:overflow-x-visible lg:px-0 lg:py-0"
	>
		{#each activeItems as item (item.key)}
			<li class="shrink-0">
				<a
					href={item.href}
					aria-current={item.active ? 'page' : undefined}
					class="flex items-center justify-between gap-2 rounded-lg px-2 py-1.5 text-xs font-medium whitespace-nowrap no-underline transition-colors lg:px-2.5 lg:py-2 {item.active
						? 'bg-primary/15 text-primary ring-1 ring-primary/35'
						: 'text-base-content/75 hover:bg-base-200 hover:text-base-content'}"
				>
					<span class="flex items-center gap-1.5 lg:gap-2">
						<NavIcon name={item.key} class="h-3.5 w-3.5 shrink-0" />
						<span>{item.label}</span>
					</span>

					{#if item.badge !== null && item.badge !== undefined}
						<span
							class="badge badge-xs border font-mono text-[10px] tabular-nums {badgeToneClasses(
								item.badgeTone
							)}"
						>
							{item.badge}
						</span>
					{/if}
				</a>
			</li>
		{/each}
	</ul>
</nav>
