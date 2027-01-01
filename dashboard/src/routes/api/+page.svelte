<!-- dashboard/src/routes/api/+page.svelte -->
<script lang="ts">
	import { replaceState } from '$app/navigation';
	import { page } from '$app/state';
	import {
		ALL_API_ENDPOINTS,
		filterApiEndpoints,
		findApiEndpointById,
		type ApiEndpointDef,
		type MethodFilter
	} from '$lib/api_docs';
	import ApiCodeConsole from '$lib/components/api/ApiCodeConsole.svelte';
	import ApiEndpointSpec from '$lib/components/api/ApiEndpointSpec.svelte';
	import ApiSidebar from '$lib/components/api/ApiSidebar.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { copyTextToClipboard } from '$lib/utils/slot_order';

	let searchQuery = $state('');
	let methodFilter = $state<MethodFilter>('ALL');
	let selectedId = $state(ALL_API_ENDPOINTS[0].id);
	let showHeadersOverview = $state(false);
	let copiedBase = $state(false);
	let copiedLlms = $state(false);
	let copyingLlms = $state(false);

	const origin = $derived(
		typeof window !== 'undefined' && window.location?.origin
			? window.location.origin
			: gatewayStore.host?.url || 'http://127.0.0.1:18765'
	);

	const filteredEndpoints = $derived(filterApiEndpoints(searchQuery, methodFilter));
	const activeEndpoint = $derived(
		findApiEndpointById(selectedId) ?? filteredEndpoints[0] ?? ALL_API_ENDPOINTS[0]
	);

	$effect(() => {
		const rawHash = page.url.hash.replace(/^#/, '').trim();
		if (!rawHash) return;
		if (rawHash === 'headers' || rawHash === 'auth') {
			showHeadersOverview = true;
			return;
		}
		const found = findApiEndpointById(rawHash);
		if (found) {
			showHeadersOverview = false;
			selectedId = found.id;
		}
	});

	function selectEndpoint(ep: ApiEndpointDef): void {
		showHeadersOverview = false;
		selectedId = ep.id;
		if (typeof window !== 'undefined') {
			replaceState(`${page.url.pathname}#${ep.id}`, {});
		}
	}

	function selectHeadersGuide(): void {
		showHeadersOverview = true;
		if (typeof window !== 'undefined') {
			replaceState(`${page.url.pathname}#headers`, {});
		}
	}

	async function copyBaseUrl(): Promise<void> {
		if (await copyTextToClipboard(origin)) {
			copiedBase = true;
			setTimeout(() => (copiedBase = false), 1500);
		}
	}

	async function copyLlmsTxt(): Promise<void> {
		if (copyingLlms) return;
		copyingLlms = true;
		try {
			const resp = await fetch('/llms.txt');
			const text = resp.ok ? await resp.text() : `${origin}/llms.txt`;
			if (await copyTextToClipboard(text)) {
				copiedLlms = true;
				setTimeout(() => (copiedLlms = false), 1800);
			}
		} catch {
			if (await copyTextToClipboard(`${origin}/llms.txt`)) {
				copiedLlms = true;
				setTimeout(() => (copiedLlms = false), 1800);
			}
		} finally {
			copyingLlms = false;
		}
	}
</script>

<div class="flex min-w-0 flex-col gap-3" data-testid="api-reference-page">
	<div class="flex w-full min-w-0 flex-wrap items-center justify-between gap-2 rounded-xl border border-base-300 bg-base-200/75 px-3.5 py-2.5 text-xs">
		<div class="flex min-w-0 flex-wrap items-center gap-2">
			<span class="font-semibold text-base-content">Gateway HTTP API Reference</span>
			<span class="badge badge-outline badge-xs font-mono text-[10px]">
				Contract v1 (X-LOCAILITY-API-Version: 1)
			</span>
			<span class="badge badge-ghost badge-xs font-mono text-[10px] tabular-nums">
				{ALL_API_ENDPOINTS.length} endpoints
			</span>
		</div>

		<div class="flex min-w-0 flex-wrap items-center gap-1.5">
			<button
				type="button"
				onclick={() => void copyBaseUrl()}
				title="Copy gateway base origin"
				class="btn btn-ghost btn-xs h-auto max-w-full min-w-0 border border-base-300 py-1 font-mono text-[11px]"
			>
				<span class="min-w-0 [overflow-wrap:anywhere]">{origin}</span>
				<span class="shrink-0 text-primary">{copiedBase ? 'Copied' : 'Copy'}</span>
			</button>
			<button
				type="button"
				data-testid="api-copy-llms-txt"
				onclick={() => void copyLlmsTxt()}
				disabled={copyingLlms}
				title="Fetch and copy the complete unified llms.txt Markdown API spec"
				class="btn btn-outline btn-xs font-mono text-[11px]"
			>
				{copiedLlms ? 'Copied llms.txt' : copyingLlms ? 'Copying...' : 'Copy llms.txt'}
			</button>
			<a
				href="/llms.txt"
				target="_blank"
				rel="noreferrer"
				data-testid="api-llms-txt-link"
				title="Open unified single-file LLM Markdown API spec (/llms.txt and /LLM.txt)"
				class="btn btn-outline btn-secondary btn-xs font-mono text-[11px] no-underline"
			>
				llms.txt
			</a>
			<a
				href="/openapi.json"
				target="_blank"
				rel="noreferrer"
				data-testid="api-openapi-link"
				class="btn btn-outline btn-primary btn-xs font-mono text-[11px] no-underline"
			>
				OpenAPI 3.1 JSON
			</a>
		</div>
	</div>

	<div class="grid w-full min-w-0 grid-cols-1 items-start gap-3 xl:grid-cols-[248px_minmax(0,1fr)_372px]">
		<ApiSidebar
			endpoints={filteredEndpoints}
			selectedId={activeEndpoint.id}
			bind:searchQuery
			bind:methodFilter
			{showHeadersOverview}
			onSelectEndpoint={selectEndpoint}
			onSelectHeadersOverview={selectHeadersGuide}
		/>

		<ApiEndpointSpec
			endpoint={activeEndpoint}
			{origin}
			{showHeadersOverview}
			onSelectFirstEndpoint={() => selectEndpoint(filteredEndpoints[0] ?? ALL_API_ENDPOINTS[0])}
		/>

		<ApiCodeConsole endpoint={activeEndpoint} {origin} />
	</div>
</div>
