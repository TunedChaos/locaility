<!-- dashboard/src/routes/+layout.svelte -->
<script lang="ts">
	import '../app.css';
	import { onMount, type Snippet } from 'svelte';
	import DiffBackupDrawer from '$lib/components/control/DiffBackupDrawer.svelte';
	import UnsavedChangesBar from '$lib/components/control/UnsavedChangesBar.svelte';
	import AppHeader from '$lib/components/shell/AppHeader.svelte';
	import AppNav from '$lib/components/shell/AppNav.svelte';
	import SampleDataBanner from '$lib/components/shell/SampleDataBanner.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';

	let { children }: { children: Snippet } = $props();

	onMount(() => {
		themeStore.init();
		const stop = gatewayStore.start();
		return stop;
	});
</script>

<div class="flex min-h-screen flex-col bg-base-100 text-base-content">
	<AppHeader />
	<SampleDataBanner />

	<div class="mx-auto flex w-full max-w-[1600px] flex-1 flex-col gap-4 lg:flex-row lg:px-4 lg:py-4">
		<AppNav />
		<main class="min-w-0 flex-1 px-4 py-3 lg:p-0">
			{@render children()}
		</main>
	</div>

	<UnsavedChangesBar />
	<DiffBackupDrawer />

	<footer class="border-t border-base-300/70 px-4 py-3 text-center text-xs text-base-content/55">
		live updates over WebSocket (/dashboard/ws), falling back to polling every 2s
	</footer>
</div>
