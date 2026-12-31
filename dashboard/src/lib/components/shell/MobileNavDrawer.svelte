<!-- dashboard/src/lib/components/shell/MobileNavDrawer.svelte -->
<script lang="ts">
	import { tick } from 'svelte';
	import { version as kitVersion } from '$app/env';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import NavIcon from '$lib/components/shell/NavIcon.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';
	import { cleanVersion } from '$lib/utils/format';
	import { badgeToneClasses, derivePrimaryNavItems } from '$lib/utils/nav_badges';
	import { trapFocusKeydown } from '$lib/utils/section_jump';

	let {
		open = false,
		onClose,
		onOpenQuickJump
	}: {
		open: boolean;
		onClose: () => void;
		onOpenQuickJump: () => void;
	} = $props();

	let openedAtPath = $state<string | null>(null);
	let drawerPanelEl = $state<HTMLElement | null>(null);
	let closeBtnEl = $state<HTMLButtonElement | null>(null);
	let previouslyFocused: HTMLElement | null = null;

	$effect(() => {
		const currentPath = page.url.pathname;
		if (!open) {
			openedAtPath = null;
			return;
		}
		if (openedAtPath === null) {
			openedAtPath = currentPath;
		} else if (currentPath !== openedAtPath) {
			onClose();
		}
	});

	$effect(() => {
		if (typeof document === 'undefined') return;
		if (!open) return;
		previouslyFocused =
			document.activeElement instanceof HTMLElement ? document.activeElement : null;
		const prevOverflow = document.body.style.overflow;
		document.body.style.overflow = 'hidden';
		void tick().then(() => {
			closeBtnEl?.focus();
		});
		return () => {
			document.body.style.overflow = prevOverflow;
		};
	});

	const displayVersion = $derived(
		cleanVersion(gatewayStore.health?.version) || cleanVersion(kitVersion) || '0.16.0'
	);
	const stagedCount = $derived(gatewayStore.control.staged.length);
	const upsActive = $derived(Boolean(gatewayStore.energy?.ups?.on_battery_active));

	const navItems = $derived(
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
			stagedCount,
			restartRequired: gatewayStore.control.restart_required
		})
	);

	function dismissAndRestoreFocus(): void {
		const toFocus = previouslyFocused;
		previouslyFocused = null;
		onClose();
		void tick().then(() => {
			if (toFocus && toFocus.isConnected) {
				toFocus.focus();
			}
		});
	}

	$effect(() => {
		if (!open || typeof window === 'undefined') return;
		window.addEventListener('keydown', handleKeydown, true);
		return () => {
			window.removeEventListener('keydown', handleKeydown, true);
		};
	});

	function handleKeydown(e: KeyboardEvent): void {
		if (!open) return;
		if (e.key === 'Escape') {
			e.preventDefault();
			e.stopPropagation();
			e.stopImmediatePropagation();
			dismissAndRestoreFocus();
			return;
		}
		trapFocusKeydown(e, drawerPanelEl);
	}
</script>

{#if open}
	<div
		class="fixed inset-0 z-[55] flex sm:hidden"
		role="dialog"
		aria-modal="true"
		aria-label="Mobile navigation"
	>
		<button
			type="button"
			tabindex="-1"
			aria-label="Close navigation drawer"
			data-testid="mobile-nav-backdrop"
			class="fixed inset-0 cursor-default bg-black/55 backdrop-blur-[1px]"
			onclick={dismissAndRestoreFocus}
		></button>

		<div
			bind:this={drawerPanelEl}
			class="relative z-10 flex h-full w-76 max-w-[85vw] min-w-0 flex-col border-r border-base-300 bg-base-200 shadow-2xl"
		>
			<div class="flex items-center justify-between gap-2 border-b border-base-300 px-3.5 py-3">
				<div class="flex min-w-0 items-center gap-2">
					<span class="truncate text-sm font-semibold text-base-content">locaility gateway</span>
					<span class="badge badge-ghost badge-xs font-mono text-[10px] text-base-content/70">
						v{displayVersion}
					</span>
				</div>
				<button
					bind:this={closeBtnEl}
					type="button"
					data-testid="mobile-nav-close"
					aria-label="Close navigation menu"
					class="btn btn-ghost btn-xs px-1.5"
					onclick={dismissAndRestoreFocus}
				>
					<NavIcon name="close" class="h-4 w-4" />
				</button>
			</div>

			<div class="border-b border-base-300/80 px-3 py-2.5">
				<button
					type="button"
					data-testid="mobile-quick-jump-btn"
					class="btn btn-outline btn-sm w-full justify-start gap-2 border-base-300 bg-base-100/80 text-xs font-normal text-base-content/75"
					onclick={() => {
						previouslyFocused = null;
						onClose();
						onOpenQuickJump();
					}}
				>
					<NavIcon name="search" class="h-3.5 w-3.5 text-base-content/60" />
					<span>Jump to page or setting...</span>
				</button>
			</div>

			<nav aria-label="Mobile dashboard sections" class="flex-1 overflow-y-auto px-2.5 py-2.5">
				<ul class="flex flex-col gap-1">
					{#each navItems as item (item.key)}
						<li>
							<a
								href={item.href}
								data-testid="mobile-nav-link-{item.key}"
								aria-current={item.active ? 'page' : undefined}
								onclick={() => {
									previouslyFocused = null;
									onClose();
								}}
								class="flex items-center justify-between gap-2 rounded-lg px-3 py-2.5 text-xs font-medium no-underline transition-colors {item.active
									? 'bg-primary/15 text-primary ring-1 ring-primary/35'
									: 'text-base-content/80 hover:bg-base-300/60 hover:text-base-content'}"
							>
								<span class="flex min-w-0 items-center gap-2.5">
									<NavIcon name={item.key} class="h-4 w-4 shrink-0" />
									<span class="truncate">{item.label}</span>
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

				<div class="mt-4 rounded-lg border border-base-300/80 bg-base-100/60 p-2.5">
					<div class="mb-2 text-[10px] font-semibold tracking-wider text-base-content/60 uppercase">
						Live Fleet Telemetry
					</div>
					<div class="flex flex-wrap gap-1.5 text-xs">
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
							<span
								class="badge badge-sm border tabular-nums {gatewayStore.downNodesCount > 0
									? 'border-error/45 bg-error/15 text-error'
									: 'border-base-300 bg-base-300/40 text-base-content/80'}"
							>
								{gatewayStore.healthyNodesCount}/{gatewayStore.totalNodesCount} nodes online
							</span>
						{/if}

						{#if upsActive}
							<span class="badge badge-sm border border-error/50 bg-error/20 font-semibold text-error">
								UPS ON BATTERY
							</span>
						{/if}

						{#if stagedCount > 0}
							<span class="badge badge-sm border border-warning/45 bg-warning/15 text-warning">
								{stagedCount} staged
							</span>
						{/if}

						{#if gatewayStore.control.restart_required}
							<span class="badge badge-sm border border-warning/45 bg-warning/15 font-medium text-warning">
								Restart needed
							</span>
						{/if}
					</div>
				</div>
			</nav>

			<div class="border-t border-base-300 p-3">
				<label class="flex items-center justify-between gap-2 text-xs text-base-content/75">
					<span class="flex items-center gap-1.5 font-medium">
						<NavIcon name="sun" class="h-3.5 w-3.5 text-base-content/60" />
						<span>Theme</span>
					</span>
					<select
						data-testid="mobile-theme-picker"
						aria-label="Mobile Theme"
						class="select select-bordered select-xs max-w-44 bg-base-100 text-xs"
						value={themeStore.current}
						onchange={(e) => themeStore.setTheme(e.currentTarget.value)}
					>
						{#each themeStore.themes as th (th)}
							<option value={th}>{th}</option>
						{/each}
					</select>
				</label>
			</div>
		</div>
	</div>
{/if}
