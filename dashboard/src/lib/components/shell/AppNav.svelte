<!-- dashboard/src/lib/components/shell/AppNav.svelte -->
<script lang="ts">
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { effectiveQueuedCount } from '$lib/utils/format';

	interface NavItem {
		key: string;
		label: string;
		href: string;
		exact?: boolean;
		badge?: string | number | null;
		badgeTone?: 'neutral' | 'info' | 'warning' | 'error';
	}

	const items = $derived.by((): NavItem[] => {
		const liveActive = gatewayStore.activeLiveCount;
		const queuedCount = effectiveQueuedCount(
			gatewayStore.health?.queued,
			gatewayStore.live?.upcoming?.length
		);
		const liveBadge = liveActive > 0 ? liveActive : queuedCount > 0 ? `${queuedCount}q` : null;

		const downNodes = gatewayStore.downNodesCount;
		const nodesBadge =
			downNodes > 0
				? `${downNodes} down`
				: gatewayStore.hasRemoteNodes
					? gatewayStore.totalNodesCount
					: null;

		const localProfilesCount = gatewayStore.profiles?.local?.length ?? 0;
		const controlCount = controlStore.dirtyCount + gatewayStore.control.staged.length;
		const controlBadge =
			controlCount > 0
				? controlCount
				: gatewayStore.control.restart_required
					? 'restart'
					: null;

		const rootHref = resolve('/');
		return [
			{
				key: 'overview',
				label: 'Overview',
				href: rootHref,
				exact: true,
				badge: null
			},
			{
				key: 'live',
				label: 'Live & Queue',
				href: resolve('/live'),
				badge: liveBadge,
				badgeTone: liveActive > 0 ? 'info' : 'neutral'
			},
			{
				key: 'nodes',
				label: 'Nodes & Slots',
				href: resolve('/nodes'),
				badge: nodesBadge,
				badgeTone: downNodes > 0 ? 'error' : 'neutral'
			},
			{
				key: 'models',
				label: 'Models & Profiles',
				href: resolve('/models'),
				badge: localProfilesCount > 0 ? localProfilesCount : null,
				badgeTone: 'neutral'
			},
			{
				key: 'energy',
				label: 'Energy & UPS',
				href: resolve('/energy'),
				badge: gatewayStore.upsOnBattery ? 'OB' : null,
				badgeTone: gatewayStore.upsOnBattery ? 'error' : 'neutral'
			},
			{
				key: 'control',
				label: 'Control Panel',
				href: resolve('/control'),
				badge: controlBadge,
				badgeTone: controlBadge ? 'warning' : 'neutral'
			}
		];
	});

	function isActive(item: NavItem, pathname: string): boolean {
		const normPath = pathname.endsWith('/') && pathname.length > 1 ? pathname.slice(0, -1) : pathname;
		const normHref = item.href.endsWith('/') && item.href.length > 1 ? item.href.slice(0, -1) : item.href;
		if (item.exact) {
			return normPath === normHref || normPath === '';
		}
		return normPath === normHref || normPath.startsWith(`${normHref}/`);
	}

	function badgeClasses(tone: NavItem['badgeTone']): string {
		switch (tone) {
			case 'error':
				return 'border-error/45 bg-error/15 text-error';
			case 'warning':
				return 'border-warning/45 bg-warning/15 text-warning';
			case 'info':
				return 'border-info/40 bg-info/15 text-info';
			default:
				return 'border-base-300 bg-base-300/50 text-base-content/70';
		}
	}
	const activeItems = $derived(
		items.map((item) => ({
			...item,
			active: isActive(item, page.url.pathname)
		}))
	);
</script>

<nav
	aria-label="Dashboard sections"
	class="w-full shrink-0 border-b border-base-300 bg-base-200/50 lg:w-52 lg:border-r lg:border-b-0 lg:bg-transparent"
>
	<ul
		class="mx-auto flex max-w-[1600px] items-center gap-1 overflow-x-auto px-3 py-2 lg:sticky lg:top-16 lg:flex-col lg:items-stretch lg:overflow-x-visible lg:px-0 lg:py-0"
	>
		{#each activeItems as item (item.key)}
			<li class="shrink-0">
				<a
					href={item.href}
					aria-current={item.active ? 'page' : undefined}
					class="flex items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-xs font-medium whitespace-nowrap transition-colors no-underline {item.active
						? 'bg-primary/15 text-primary ring-1 ring-primary/35'
						: 'text-base-content/75 hover:bg-base-200 hover:text-base-content'}"
				>
					<span class="flex items-center gap-2">
						{#if item.key === 'overview'}
							<svg
								class="h-3.5 w-3.5 shrink-0"
								viewBox="0 0 16 16"
								fill="none"
								stroke="currentColor"
								stroke-width="1.6"
								aria-hidden="true"
							>
								<rect x="2" y="2" width="5" height="5" rx="1" />
								<rect x="9" y="2" width="5" height="5" rx="1" />
								<rect x="2" y="9" width="5" height="5" rx="1" />
								<rect x="9" y="9" width="5" height="5" rx="1" />
							</svg>
						{:else if item.key === 'live'}
							<svg
								class="h-3.5 w-3.5 shrink-0"
								viewBox="0 0 16 16"
								fill="none"
								stroke="currentColor"
								stroke-width="1.6"
								aria-hidden="true"
							>
								<path d="M2 8h2.5l1.8-4.2 3.2 8.4 2-4.2H14" stroke-linecap="round" stroke-linejoin="round" />
							</svg>
						{:else if item.key === 'nodes'}
							<svg
								class="h-3.5 w-3.5 shrink-0"
								viewBox="0 0 16 16"
								fill="none"
								stroke="currentColor"
								stroke-width="1.6"
								aria-hidden="true"
							>
								<rect x="2.2" y="2.5" width="11.6" height="4.2" rx="1" />
								<rect x="2.2" y="9.3" width="11.6" height="4.2" rx="1" />
								<circle cx="4.6" cy="4.6" r="0.7" fill="currentColor" />
								<circle cx="4.6" cy="11.4" r="0.7" fill="currentColor" />
							</svg>
						{:else if item.key === 'models'}
							<svg
								class="h-3.5 w-3.5 shrink-0"
								viewBox="0 0 16 16"
								fill="none"
								stroke="currentColor"
								stroke-width="1.6"
								aria-hidden="true"
							>
								<path d="M8 2L13.5 5v6L8 14 2.5 11V5L8 2z" stroke-linejoin="round" />
								<path d="M2.5 5L8 8l5.5-3M8 8v6" />
							</svg>
						{:else if item.key === 'energy'}
							<svg
								class="h-3.5 w-3.5 shrink-0"
								viewBox="0 0 16 16"
								fill="none"
								stroke="currentColor"
								stroke-width="1.6"
								aria-hidden="true"
							>
								<path d="M9 1.8L3.8 8.8H8l-1 5.4 5.2-7H8L9 1.8z" stroke-linejoin="round" />
							</svg>
						{:else}
							<svg
								class="h-3.5 w-3.5 shrink-0"
								viewBox="0 0 16 16"
								fill="none"
								stroke="currentColor"
								stroke-width="1.6"
								aria-hidden="true"
							>
								<path d="M2.5 4.5h11M2.5 8h11M2.5 11.5h11" stroke-linecap="round" />
								<circle cx="5.5" cy="4.5" r="1.4" fill="currentColor" />
								<circle cx="10.5" cy="8" r="1.4" fill="currentColor" />
								<circle cx="6.5" cy="11.5" r="1.4" fill="currentColor" />
							</svg>
						{/if}
						<span>{item.label}</span>
					</span>

					{#if item.badge !== null && item.badge !== undefined}
						<span
							class="badge badge-xs border font-mono text-[10px] tabular-nums {badgeClasses(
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
