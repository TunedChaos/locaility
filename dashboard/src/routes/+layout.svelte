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
	import LicensesModal, {
		type LicensesReport
	} from '$lib/components/shell/LicensesModal.svelte';
	import MobileNavDrawer from '$lib/components/shell/MobileNavDrawer.svelte';
	import QuickJumpModal from '$lib/components/shell/QuickJumpModal.svelte';
	import SampleDataBanner from '$lib/components/shell/SampleDataBanner.svelte';
	import { apiGet } from '$lib/api/client';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';
	import {
		computeConfiguredModelsSignature,
		latestRecentOutcomeId
	} from '$lib/utils/control_helpers';
	import { isKnownSectionId } from '$lib/utils/nav_catalog';
	import { focusAndScrollSection } from '$lib/utils/section_jump';

	let { children }: { children: Snippet } = $props();

	let headerHeight = $state(48);
	let navHeight = $state(0);
	let unsavedBarHeight = $state(0);
	let isMediumViewport = $state(false);
	let mobileNavOpen = $state(false);
	let quickJumpOpen = $state(false);
	let licensesOpen = $state(false);
	let licensesLoading = $state(false);
	let licensesReport = $state<LicensesReport | null>(null);
	let lastHandledHashKey = '';
	let lastModelsSignature: string | null = null;

	const configuredModelsSignature = $derived(
		computeConfiguredModelsSignature(
			gatewayStore.host?.models,
			gatewayStore.queue?.models,
			latestRecentOutcomeId(gatewayStore.control.recent)
		)
	);

	async function loadLicenses(full = false): Promise<void> {
		licensesLoading = true;
		const res = await apiGet<LicensesReport>(`/admin/licenses?full=${full ? 'true' : 'false'}`);
		licensesLoading = false;
		if (res.ok) {
			licensesReport = res.data;
		}
	}

	async function openLicensesModal(): Promise<void> {
		licensesOpen = true;
		if (!licensesReport?.documents) {
			await loadLicenses(true);
		}
	}

	const stickyTopOffset = $derived(
		isMediumViewport ? headerHeight + navHeight : headerHeight
	);

	onMount(() => {
		themeStore.init();
		const stop = gatewayStore.start();
		void loadLicenses(false);
		const onModelsChanged = (): void => {
			void loadLicenses(Boolean(licensesReport?.documents));
		};
		window.addEventListener('locaility:models-changed', onModelsChanged);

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
			window.removeEventListener('locaility:models-changed', onModelsChanged);
			smMql.removeEventListener('change', syncMedia);
			medMql.removeEventListener('change', syncMedia);
			stop();
		};
	});

	$effect(() => {
		const sig = configuredModelsSignature;
		if (lastModelsSignature === null) {
			lastModelsSignature = sig;
			return;
		}
		if (sig !== lastModelsSignature) {
			lastModelsSignature = sig;
			untrack(() => {
				void loadLicenses(Boolean(licensesReport?.documents));
			});
		}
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
		if (!rawHash || normPath.endsWith('/control') || normPath.endsWith('/api')) {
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
	<LicensesModal
		open={licensesOpen}
		report={licensesReport}
		loading={licensesLoading}
		onClose={() => (licensesOpen = false)}
	/>

	<footer class="border-t border-base-300/70 px-4 py-3 text-xs text-base-content/60">
		<div class="mx-auto flex w-full max-w-[1600px] min-w-0 flex-wrap items-center justify-center gap-x-3 gap-y-1.5 sm:justify-between">
			<span class="min-w-0 [overflow-wrap:anywhere]">
				live updates over WebSocket (/dashboard/ws), falling back to polling every 2s
			</span>
			<div class="flex min-w-0 flex-wrap items-center justify-center gap-2">
				{#each licensesReport?.active_required_notices ?? [] as notice (notice)}
					<span
						data-testid="footer-required-attribution"
						class="badge badge-xs border border-info/45 bg-info/15 font-mono text-info [overflow-wrap:anywhere]"
					>
						{notice}
					</span>
				{/each}
				<span class="text-base-content/50">Tuned Chaos LLC</span>
				<button
					type="button"
					data-testid="open-licenses-modal"
					class="btn btn-ghost btn-xs h-auto min-h-0 px-1.5 py-0.5 text-xs underline"
					onclick={() => void openLicensesModal()}
				>
					Licenses, Attributions &amp; Disclaimers
				</button>
			</div>
		</div>
	</footer>
</div>
