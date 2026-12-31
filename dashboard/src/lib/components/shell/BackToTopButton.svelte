<!-- dashboard/src/lib/components/shell/BackToTopButton.svelte -->
<script lang="ts">
	import NavIcon from '$lib/components/shell/NavIcon.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';

	let scrollY = $state(0);

	const visible = $derived(scrollY > 360);
	const unsavedBarVisible = $derived(
		controlStore.dirtyCount > 0 ||
			gatewayStore.control.staged.length > 0 ||
			controlStore.conflictLocks.length > 0 ||
			gatewayStore.control.restart_required
	);

	function scrollToTop(): void {
		if (typeof window === 'undefined') return;
		window.scrollTo({ top: 0, behavior: 'smooth' });
	}
</script>

<svelte:window bind:scrollY />

{#if visible}
	<button
		type="button"
		data-testid="back-to-top"
		aria-label="Scroll back to top"
		onclick={scrollToTop}
		class="btn btn-neutral btn-xs fixed right-4 z-30 gap-1 rounded-full border border-base-300 px-3 py-1.5 shadow-lg transition-all hover:border-primary/50 {unsavedBarVisible
			? 'bottom-24 sm:bottom-16'
			: 'bottom-5'}"
	>
		<NavIcon name="arrow-up" class="h-3.5 w-3.5" />
		<span>Top</span>
	</button>
{/if}
