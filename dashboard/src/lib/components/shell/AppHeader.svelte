<!-- dashboard/src/lib/components/shell/AppHeader.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { version as kitVersion } from '$app/env';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { getAdminToken } from '$lib/api/client';
	import NavIcon from '$lib/components/shell/NavIcon.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';
	import { cleanVersion } from '$lib/utils/format';
	import { findActivePrimaryRoute } from '$lib/utils/nav_catalog';

	let {
		headerHeight = $bindable(48),
		onOpenMobileNav,
		onOpenQuickJump
	}: {
		headerHeight?: number;
		onOpenMobileNav?: () => void;
		onOpenQuickJump?: () => void;
	} = $props();

	let tokenInput = $state('');
	let tokenOpen = $state(false);

	onMount(() => {
		tokenInput = getAdminToken();
	});

	$effect(() => {
		if (gatewayStore.authRequired) {
			tokenOpen = true;
		}
	});

	const displayVersion = $derived(
		cleanVersion(gatewayStore.health?.version) || cleanVersion(kitVersion) || '0.16.0'
	);

	const activeRoute = $derived(findActivePrimaryRoute(page.url.pathname, resolve('/')));

	const statusMeta = $derived.by(() => {
		switch (gatewayStore.connectionState) {
			case 'ws_live':
				return {
					label: 'WS Live',
					dot: 'bg-success',
					pill: 'border-success/40 bg-success/15 text-success'
				};
			case 'polling':
				return {
					label: 'Polling (2s)',
					dot: 'bg-info',
					pill: 'border-info/40 bg-info/15 text-info'
				};
			case 'auth_required':
				return {
					label: 'Admin token required',
					dot: 'bg-warning',
					pill: 'border-warning/45 bg-warning/15 text-warning'
				};
			case 'unreachable':
				return {
					label: 'Offline',
					dot: 'bg-error',
					pill: 'border-error/45 bg-error/15 text-error'
				};
			default:
				return {
					label: 'Connecting',
					dot: 'bg-base-content/40',
					pill: 'border-base-300 bg-base-300/50 text-base-content/70'
				};
		}
	});

	const stagedCount = $derived(gatewayStore.control.staged.length);
	const upsActive = $derived(Boolean(gatewayStore.energy?.ups?.on_battery_active));

	function saveToken(): void {
		gatewayStore.updateAdminToken(tokenInput);
		tokenInput = getAdminToken();
		if (!gatewayStore.authRequired) {
			tokenOpen = false;
		}
	}

	function clearToken(): void {
		tokenInput = '';
		gatewayStore.updateAdminToken('');
	}
</script>

<header
	bind:clientHeight={headerHeight}
	class="sticky top-0 z-30 border-b border-base-300 bg-base-200/95 backdrop-blur-xs"
>
	<div class="mx-auto flex max-w-[1600px] items-center gap-1.5 px-3 py-2 sm:flex-wrap sm:gap-2.5 sm:px-4 sm:py-2.5">
		<div class="flex min-w-0 items-center gap-1.5 sm:gap-2.5">
			<button
				type="button"
				data-testid="mobile-nav-toggle"
				aria-label="Open navigation menu"
				class="btn btn-ghost btn-xs shrink-0 px-1.5 sm:hidden"
				onclick={() => onOpenMobileNav?.()}
			>
				<NavIcon name="menu" class="h-4 w-4" />
			</button>

			<a
				href={resolve('/')}
				class="flex min-w-0 items-center gap-1.5 text-base-content no-underline hover:opacity-90 sm:gap-2"
			>
				<span
					id="dot"
					class="inline-block h-2.5 w-2.5 shrink-0 rounded-full {statusMeta.dot}"
					aria-hidden="true"
				></span>
				<h1 class="truncate text-sm font-semibold tracking-tight sm:text-base">
					<span class="sm:hidden">locaility</span>
					<span class="hidden sm:inline">locaility gateway</span>
				</h1>
			</a>

			<span
				data-testid="mobile-active-page"
				class="badge badge-xs shrink-0 border border-primary/35 bg-primary/15 font-medium text-primary sm:hidden"
			>
				{activeRoute.shortLabel}
			</span>

			<span class="badge badge-ghost badge-sm hidden font-mono text-[11px] text-base-content/70 sm:inline-flex">
				v{displayVersion}
			</span>

			<span
				id="status"
				class="badge badge-xs sm:badge-sm shrink-0 border font-medium whitespace-nowrap {statusMeta.pill}"
				title="v{displayVersion} ({gatewayStore.health?.status ?? statusMeta.label})"
			>
				{statusMeta.label}
			</span>

			{#if upsActive}
				<a
					href={resolve('/energy')}
					class="badge badge-xs border border-error/50 bg-error/20 font-semibold text-error no-underline md:hidden"
				>
					OB
				</a>
			{/if}
		</div>

		<div class="hidden flex-wrap items-center gap-1.5 text-xs md:flex">
			{#if gatewayStore.health}
				<span class="badge badge-ghost badge-sm tabular-nums">
					{gatewayStore.health.running} running
				</span>
				<span class="badge badge-ghost badge-sm tabular-nums">
					{gatewayStore.health.queued} queued
				</span>
				<span class="badge badge-ghost badge-sm tabular-nums">
					{gatewayStore.health.slots} slots
				</span>
			{/if}

			{#if gatewayStore.hasRemoteNodes}
				<a
					href={resolve('/nodes')}
					class="badge badge-sm border tabular-nums no-underline {gatewayStore.downNodesCount >
					0
						? 'border-error/45 bg-error/15 text-error'
						: 'border-base-300 bg-base-300/40 text-base-content/80'}"
				>
					{gatewayStore.healthyNodesCount}/{gatewayStore.totalNodesCount} nodes online
				</a>
			{/if}

			{#if upsActive}
				<a
					href={resolve('/energy')}
					class="badge badge-sm border border-error/50 bg-error/20 font-semibold text-error no-underline"
				>
					UPS ON BATTERY
				</a>
			{/if}

			{#if stagedCount > 0}
				<a
					href={resolve('/control')}
					class="badge badge-sm border border-warning/45 bg-warning/15 text-warning no-underline"
				>
					{stagedCount} staged
				</a>
			{/if}

			{#if gatewayStore.control.restart_required}
				<a
					href={resolve('/control')}
					class="badge badge-sm border border-warning/45 bg-warning/15 font-medium text-warning no-underline"
				>
					Restart needed
				</a>
			{/if}
		</div>

		<div class="ml-auto flex shrink-0 items-center gap-1.5 sm:flex-wrap sm:gap-2">
			<button
				type="button"
				data-testid="quick-jump-trigger"
				aria-label="Quick jump and search settings (Ctrl+K)"
				title="Quick jump to pages, tabs, and settings (Ctrl+K)"
				class="btn btn-ghost btn-xs gap-1.5 border border-base-300 px-2 text-xs text-base-content/75 hover:text-base-content"
				onclick={() => onOpenQuickJump?.()}
			>
				<NavIcon name="search" class="h-3.5 w-3.5 shrink-0" />
				<span class="hidden md:inline">Jump</span>
				<kbd class="kbd kbd-xs hidden font-mono text-[10px] lg:inline-flex">Ctrl+K</kbd>
			</button>

			<label class="hidden items-center gap-1.5 text-xs text-base-content/70 sm:flex">
				<span class="sr-only">Theme</span>
				<NavIcon name="sun" class="h-3.5 w-3.5 shrink-0 text-base-content/60" />
				<select
					data-testid="theme-picker"
					aria-label="Theme"
					class="select select-bordered select-xs bg-base-100 text-xs"
					value={themeStore.current}
					onchange={(e) => themeStore.setTheme(e.currentTarget.value)}
				>
					{#each themeStore.themes as th (th)}
						<option value={th}>{th}</option>
					{/each}
				</select>
			</label>

			<div class="relative">
				<button
					type="button"
					data-testid="token-toggle"
					aria-expanded={tokenOpen}
					class="btn btn-xs gap-1 px-2 sm:gap-1.5 {gatewayStore.authRequired
						? 'btn-warning'
						: gatewayStore.hasAdminToken
							? 'btn-outline border-success/40 text-success'
							: 'btn-ghost border border-base-300'}"
					onclick={() => (tokenOpen = !tokenOpen)}
				>
					<NavIcon name="key" class="h-3.5 w-3.5 shrink-0" />
					<span class="hidden sm:inline">
						{#if gatewayStore.authRequired}
							Admin token required
						{:else if gatewayStore.hasAdminToken}
							Token set
						{:else}
							Token
						{/if}
					</span>
					<span class="sm:hidden">
						{gatewayStore.authRequired ? 'Auth' : 'Token'}
					</span>
				</button>

				{#if tokenOpen}
					<div
						class="absolute right-0 z-40 mt-1.5 w-72 max-w-[calc(100vw-1.5rem)] rounded-lg border border-base-300 bg-base-200 p-3 shadow-lg"
					>
						<div class="mb-2 flex items-center justify-between">
							<span class="text-xs font-semibold text-base-content">Admin bearer token</span>
							<button
								type="button"
								class="btn btn-ghost btn-xs"
								aria-label="Close token dialog"
								onclick={() => (tokenOpen = false)}
							>
								Close
							</button>
						</div>
						<p class="mb-2 text-[11px] text-base-content/65">
							Stored locally in browser storage and sent on admin requests and WebSocket
							authentication.
						</p>
						<form
							class="flex flex-col gap-2"
							onsubmit={(e) => {
								e.preventDefault();
								saveToken();
							}}
						>
							<input
								id="token"
								type="password"
								autocomplete="off"
								placeholder="admin token (optional)"
								bind:value={tokenInput}
								class="input input-bordered input-xs w-full bg-base-100 font-mono text-xs"
							/>
							<div class="flex items-center justify-end gap-1.5">
								<button type="button" class="btn btn-ghost btn-xs" onclick={clearToken}>
									Clear
								</button>
								<button id="save" type="submit" class="btn btn-primary btn-xs">Save</button>
							</div>
						</form>
					</div>
				{/if}
			</div>
		</div>
	</div>
</header>
