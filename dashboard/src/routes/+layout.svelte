<!-- dashboard/src/routes/+layout.svelte -->
<script lang="ts">
	import '../app.css';
	import { onMount, type Snippet } from 'svelte';
	import DiffBackupDrawer from '$lib/components/control/DiffBackupDrawer.svelte';
	import UnsavedChangesBar from '$lib/components/control/UnsavedChangesBar.svelte';
	import AppHeader from '$lib/components/shell/AppHeader.svelte';
	import AppNav from '$lib/components/shell/AppNav.svelte';
	import MobileNavDrawer from '$lib/components/shell/MobileNavDrawer.svelte';
	import SampleDataBanner from '$lib/components/shell/SampleDataBanner.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';

	let { children }: { children: Snippet } = $props();

	let headerHeight = $state(48);
	let navHeight = $state(0);
	let innerWidth = $state(1280);
	let mobileNavOpen = $state(false);
	let quickJumpOpen = $state(false);

	const stickyTopOffset = $derived(
		innerWidth >= 640 && innerWidth < 1024 ? headerHeight + navHeight : headerHeight
	);

	onMount(() => {
		themeStore.init();
		const stop = gatewayStore.start();
		return stop;
	});

	function handleGlobalKeydown(e: KeyboardEvent): void {
		if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
			e.preventDefault();
			mobileNavOpen = false;
			quickJumpOpen = !quickJumpOpen;
		}
	}
</script>

<svelte:window bind:innerWidth onkeydown={handleGlobalKeydown} />

<div
	style="--app-header-h: {headerHeight}px; --app-nav-h: {navHeight}px; --sticky-top-offset: {stickyTopOffset}px;"
	class="flex min-h-screen flex-col bg-base-100 text-base-content"
>
	<AppHeader
		bind:headerHeight
		onOpenMobileNav={() => (mobileNavOpen = true)}
		onOpenQuickJump={() => (quickJumpOpen = true)}
	/>
	<SampleDataBanner />

	<div class="mx-auto flex w-full max-w-[1600px] flex-1 flex-col lg:flex-row lg:gap-4 lg:px-4 lg:py-4">
		<AppNav bind:navHeight />
		<main class="min-w-0 flex-1 px-4 py-3 lg:p-0">
			{@render children()}
		</main>
	</div>

	<MobileNavDrawer
		open={mobileNavOpen}
		onClose={() => (mobileNavOpen = false)}
		onOpenQuickJump={() => (quickJumpOpen = true)}
	/>

	<UnsavedChangesBar />
	<DiffBackupDrawer />

	<footer class="border-t border-base-300/70 px-4 py-3 text-center text-xs text-base-content/55">
		live updates over WebSocket (/dashboard/ws), falling back to polling every 2s
	</footer>
</div>
