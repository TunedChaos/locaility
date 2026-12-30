<!-- dashboard/src/routes/+layout.svelte -->
<script lang="ts">
	import '../app.css';
	import { base } from '$app/paths';
	import type { Snippet } from 'svelte';

	let { children }: { children: Snippet } = $props();
</script>

<div class="min-h-screen bg-base-100 text-base-content">
	<header class="navbar border-b border-base-300 bg-base-200 px-4">
		<div class="flex flex-1 items-center gap-3">
			<span class="inline-block h-2.5 w-2.5 rounded-full bg-success" aria-hidden="true"></span>
			<h1 class="text-base font-semibold tracking-tight">locaility gateway</h1>
		</div>
		<nav aria-label="Dashboard sections" class="flex items-center gap-1">
			<a href="{base}/" class="btn btn-ghost btn-sm">Overview</a>
			<a href="{base}/live" class="btn btn-ghost btn-sm">Live</a>
			<a href="{base}/nodes" class="btn btn-ghost btn-sm">Nodes</a>
			<a href="{base}/models" class="btn btn-ghost btn-sm">Models</a>
			<a href="{base}/energy" class="btn btn-ghost btn-sm">Energy</a>
			<a href="{base}/control" class="btn btn-ghost btn-sm">Control</a>
		</nav>
	</header>

	<main class="mx-auto max-w-7xl p-4">
		{@render children()}
	</main>
</div>
