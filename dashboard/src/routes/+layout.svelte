<!-- dashboard/src/routes/+layout.svelte -->
<script lang="ts">
	import '../app.css';
	import { onMount, untrack, type Snippet } from 'svelte';
	import { page } from '$app/state';
	import DiffBackupDrawer from '$lib/components/control/DiffBackupDrawer.svelte';
	import UnsavedChangesBar from '$lib/components/control/UnsavedChangesBar.svelte';
	import AppHeader from '$lib/components/shell/AppHeader.svelte';
	import AppNav from '$lib/components/shell/AppNav.svelte';
	import BackToTopButton from '$lib/components/shell/BackToTopButton.svelte';
	import MobileNavDrawer from '$lib/components/shell/MobileNavDrawer.svelte';
	import QuickJumpModal from '$lib/components/shell/QuickJumpModal.svelte';
	import SampleDataBanner from '$lib/components/shell/SampleDataBanner.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';
	import { isKnownSectionId } from '$lib/utils/nav_catalog';
	import { focusAndScrollSection } from '$lib/utils/section_jump';

	let { children }: { children: Snippet } = $props();

	let headerHeight = $state(48);
	let navHeight = $state(0);
	let unsavedBarHeight = $state(0);
	let isMediumViewport = $state(false);
	let mobileNavOpen = $state(false);
	let quickJumpOpen = $state(false);
	let lastHandledHashKey = '';

	const stickyTopOffset = $derived(
		isMediumViewport ? headerHeight + navHeight : headerHeight
	);

	onMount(() => {
		themeStore.init();
		const stop = gatewayStore.start();

		const smMql = window.matchMedia('(min-width: 40rem)');
		const medMql = window.matchMedia('(min-width: 40rem) and (max-width: 63.999rem)');
		const syncMedia = (): void => {
			isMediumViewport = medMql.matches;
			if (smMql.matches && mobileNavOpen) {
				mobileNavOpen = false;
			}
		};
		syncMedia();
		smMql.addEventListener('change', syncMedia);
		medMql.addEventListener('change', syncMedia);

		return () => {
			smMql.removeEventListener('change', syncMedia);
			medMql.removeEventListener('change', syncMedia);
			stop();
		};
	});

	$effect(() => {
		if (typeof document === 'undefined') return;
		const rootStyle = document.documentElement.style;
		rootStyle.setProperty('--app-header-h', `${headerHeight}px`);
		rootStyle.setProperty('--app-nav-h', `${navHeight}px`);
		rootStyle.setProperty('--sticky-top-offset', `${stickyTopOffset}px`);
		rootStyle.setProperty('--unsaved-bar-h', `${unsavedBarHeight}px`);
	});

	$effect(() => {
		const rawHash = page.url.hash;
		const normPath = page.url.pathname.replace(/\/+$/, '');
		if (!rawHash || normPath.endsWith('/control')) {
			lastHandledHashKey = '';
			return;
		}
		const clean = rawHash.startsWith('#card-')
			? rawHash.slice(6)
			: rawHash.startsWith('#')
				? rawHash.slice(1)
				: rawHash;
		if (isKnownSectionId(clean)) {
			const hashKey = `${normPath}|${clean}`;
			if (hashKey !== lastHandledHashKey) {
				lastHandledHashKey = hashKey;
				untrack(() => {
					void focusAndScrollSection(clean);
				});
			}
		}
	});

	function handleGlobalKeydown(e: KeyboardEvent): void {
		if (
			(e.ctrlKey || e.metaKey) &&
			!e.shiftKey &&
			!e.altKey &&
			!e.isComposing &&
			e.key.toLowerCase() === 'k'
		) {
			e.preventDefault();
			if (e.repeat) return;
			mobileNavOpen = false;
			quickJumpOpen = !quickJumpOpen;
		}
	}
</script>

<svelte:window onkeydown={handleGlobalKeydown} />

<div
	style="--app-header-h: {headerHeight}px; --app-nav-h: {navHeight}px; --sticky-top-offset: {stickyTopOffset}px; --unsaved-bar-h: {unsavedBarHeight}px;"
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

	<BackToTopButton />
	<UnsavedChangesBar bind:unsavedBarHeight />
	<DiffBackupDrawer />

	<MobileNavDrawer
		open={mobileNavOpen}
		onClose={() => (mobileNavOpen = false)}
		onOpenQuickJump={() => (quickJumpOpen = true)}
	/>
	<QuickJumpModal open={quickJumpOpen} onClose={() => (quickJumpOpen = false)} />

	<footer class="border-t border-base-300/70 px-4 py-3 text-center text-xs text-base-content/55">
		live updates over WebSocket (/dashboard/ws), falling back to polling every 2s
	</footer>
</div>
