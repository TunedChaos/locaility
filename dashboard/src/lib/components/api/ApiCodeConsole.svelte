<!-- dashboard/src/lib/components/api/ApiCodeConsole.svelte -->
<script lang="ts">
	import { apiDelete, apiGet, apiPost } from '$lib/api/client';
	import {
		buildCurlSnippet,
		buildFetchSnippet,
		buildSdkSnippet,
		resolveEndpointPath,
		type ApiEndpointDef
	} from '$lib/api_docs';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { copyTextToClipboard } from '$lib/utils/slot_order';

	let {
		endpoint,
		origin
	}: {
		endpoint: ApiEndpointDef;
		origin: string;
	} = $props();

	type CodeLang = 'curl' | 'fetch' | 'sdk';
	type PaneMode = 'examples' | 'try';

	let lang = $state<CodeLang>('curl');
	let paneMode = $state<PaneMode>('examples');
	let copiedCode = $state(false);
	let copiedResp = $state(false);

	let pathInputs = $state<Record<string, string>>({});
	let queryInputs = $state<Record<string, string>>({});
	let bodyText = $state('');
	let confirmMutating = $state(false);
	let running = $state(false);
	let liveResult = $state<{
		status: number;
		ok: boolean;
		durationMs: number;
		payload: string;
	} | null>(null);
	let bodyParseError = $state<string | null>(null);

	$effect(() => {
		const ep = endpoint;
		const pMap: Record<string, string> = {};
		const qMap: Record<string, string> = {};
		for (const p of ep.params ?? []) {
			if (p.in === 'path') pMap[p.name] = p.sampleVal ?? '';
			if (p.in === 'query') qMap[p.name] = p.sampleVal ?? '';
		}
		pathInputs = pMap;
		queryInputs = qMap;
		bodyText = ep.sampleBody !== undefined ? JSON.stringify(ep.sampleBody, null, 2) : '{}';
		confirmMutating = false;
		bodyParseError = null;
		liveResult = null;
	});

	const isMutating = $derived(endpoint.method === 'POST' || endpoint.method === 'DELETE');
	const isStreamOnly = $derived(endpoint.transport === 'sse' || endpoint.transport === 'ws');

	const sdkVariant = $derived(buildSdkSnippet(endpoint, origin, pathInputs, queryInputs));
	const activeSnippet = $derived.by(() => {
		if (lang === 'fetch') {
			return buildFetchSnippet(endpoint, origin, pathInputs, queryInputs, bodyText);
		}
		if (lang === 'sdk') {
			return sdkVariant.code;
		}
		return buildCurlSnippet(endpoint, origin, pathInputs, queryInputs, bodyText);
	});

	const sampleResponseJson = $derived.by(() => {
		const firstWithEx = endpoint.responses.find((r) => r.example !== undefined);
		if (firstWithEx) {
			return typeof firstWithEx.example === 'string'
				? firstWithEx.example
				: JSON.stringify(firstWithEx.example, null, 2);
		}
		return JSON.stringify({ status: 'ok' }, null, 2);
	});

	const pathParams = $derived((endpoint.params ?? []).filter((p) => p.in === 'path'));
	const queryParams = $derived((endpoint.params ?? []).filter((p) => p.in === 'query'));

	async function copyActiveSnippet(): Promise<void> {
		if (await copyTextToClipboard(activeSnippet)) {
			copiedCode = true;
			setTimeout(() => (copiedCode = false), 1500);
		}
	}

	async function copyResponseText(txt: string): Promise<void> {
		if (await copyTextToClipboard(txt)) {
			copiedResp = true;
			setTimeout(() => (copiedResp = false), 1500);
		}
	}

	async function executeLiveRequest(): Promise<void> {
		if (running || isStreamOnly) return;
		if (isMutating && !confirmMutating) return;

		bodyParseError = null;
		let parsedBody: unknown = undefined;
		if (endpoint.method === 'POST') {
			try {
				parsedBody = bodyText.trim() ? JSON.parse(bodyText) : {};
			} catch (err) {
				bodyParseError = err instanceof Error ? err.message : 'Invalid JSON body';
				return;
			}
		}

		const relPath = resolveEndpointPath(endpoint, pathInputs, queryInputs);
		running = true;
		const t0 = performance.now();
		const res =
			endpoint.method === 'GET'
				? await apiGet<unknown>(relPath)
				: endpoint.method === 'DELETE'
					? await apiDelete<unknown>(relPath)
					: await apiPost<unknown>(relPath, parsedBody);
		const durationMs = Math.round(performance.now() - t0);
		running = false;

		if (res.ok) {
			liveResult = {
				status: res.status,
				ok: true,
				durationMs,
				payload:
					typeof res.data === 'string' ? res.data : JSON.stringify(res.data, null, 2)
			};
		} else {
			liveResult = {
				status: res.status,
				ok: false,
				durationMs,
				payload: JSON.stringify(
					res.raw ?? { error: { code: res.code, message: res.message } },
					null,
					2
				)
			};
		}
	}
</script>

<aside
	aria-label="Request examples and live API tester"
	data-testid="api-docs-console"
	class="flex w-full min-w-0 flex-col gap-3 rounded-xl border border-base-300 bg-base-200/80 p-3 xl:sticky xl:max-h-[calc(100vh-var(--sticky-top-offset,48px)-1.5rem)] xl:overflow-y-auto"
	style="top: calc(var(--sticky-top-offset, 48px) + 0.75rem);"
>
	<div class="flex flex-wrap items-center justify-between gap-1.5 border-b border-base-300/80 pb-2">
		<div class="flex items-center gap-1" role="tablist" aria-label="Console mode">
			<button
				type="button"
				role="tab"
				data-testid="api-mode-examples"
				aria-selected={paneMode === 'examples'}
				onclick={() => (paneMode = 'examples')}
				class="btn btn-xs {paneMode === 'examples' ? 'btn-primary' : 'btn-ghost'}"
			>
				Code Examples
			</button>
			<button
				type="button"
				role="tab"
				data-testid="api-mode-try"
				aria-selected={paneMode === 'try'}
				onclick={() => (paneMode = 'try')}
				class="btn btn-xs {paneMode === 'try' ? 'btn-primary' : 'btn-ghost'}"
			>
				Try It Live
			</button>
		</div>

		<div class="flex flex-wrap items-center gap-1">
			<a
				href="/llms.txt"
				target="_blank"
				rel="noreferrer"
				class="btn btn-outline btn-xs font-mono text-[10px] no-underline"
			>
				/llms.txt
			</a>
			<a
				href="/openapi.json"
				target="_blank"
				rel="noreferrer"
				class="btn btn-outline btn-xs font-mono text-[10px] no-underline"
			>
				/openapi.json
			</a>
		</div>
	</div>

	{#if paneMode === 'examples'}
		<div class="flex min-w-0 flex-col gap-2">
			<div class="flex flex-wrap items-center justify-between gap-1.5">
				<div class="flex flex-wrap items-center gap-1" role="tablist" aria-label="Snippet language">
					<button
						type="button"
						role="tab"
						aria-selected={lang === 'curl'}
						onclick={() => (lang = 'curl')}
						class="btn btn-xs font-mono text-[10px] {lang === 'curl'
							? 'btn-neutral'
							: 'btn-ghost border border-base-300'}"
					>
						cURL
					</button>
					<button
						type="button"
						role="tab"
						aria-selected={lang === 'fetch'}
						onclick={() => (lang = 'fetch')}
						class="btn btn-xs font-mono text-[10px] {lang === 'fetch'
							? 'btn-neutral'
							: 'btn-ghost border border-base-300'}"
					>
						fetch (TS)
					</button>
					<button
						type="button"
						role="tab"
						aria-selected={lang === 'sdk'}
						onclick={() => (lang = 'sdk')}
						class="btn btn-xs font-mono text-[10px] {lang === 'sdk'
							? 'btn-neutral'
							: 'btn-ghost border border-base-300'}"
					>
						{sdkVariant.label}
					</button>
				</div>

				<button
					type="button"
					data-testid="api-copy-snippet"
					onclick={() => void copyActiveSnippet()}
					class="btn btn-ghost btn-xs font-mono text-[11px]"
				>
					{copiedCode ? 'Copied' : 'Copy'}
				</button>
			</div>

			<pre
				data-testid="api-code-snippet"
				class="max-h-72 min-w-0 overflow-auto rounded-lg border border-base-300 bg-base-100 p-3 font-mono text-[11px] leading-relaxed whitespace-pre-wrap [overflow-wrap:anywhere] text-base-content"
			><code>{activeSnippet}</code></pre>
		</div>

		<div class="flex min-w-0 flex-col gap-1.5">
			<div class="flex items-center justify-between">
				<span class="text-[11px] font-semibold tracking-wide text-base-content/70 uppercase">
					Example Response
				</span>
				<button
					type="button"
					onclick={() => void copyResponseText(sampleResponseJson)}
					class="btn btn-ghost btn-xs font-mono text-[11px]"
				>
					{copiedResp ? 'Copied' : 'Copy'}
				</button>
			</div>
			<pre
				class="max-h-64 min-w-0 overflow-auto rounded-lg border border-base-300 bg-base-100 p-3 font-mono text-[11px] leading-relaxed whitespace-pre-wrap [overflow-wrap:anywhere] text-base-content/85"
			><code>{sampleResponseJson}</code></pre>
		</div>
	{:else}
		<div class="flex min-w-0 flex-col gap-2.5 text-xs">
			{#if endpoint.auth === 'admin_bearer'}
				<div class="rounded-md border border-base-300 bg-base-100/80 px-2.5 py-1.5 text-[11px] text-base-content/75">
					{#if gatewayStore.hasAdminToken}
						Using active Admin Token from the Gateway header.
					{:else if gatewayStore.authRequired}
						<span class="text-warning">
							Admin token required: click "Admin token required" in the top Gateway header first.
						</span>
					{:else}
						Loopback gateway (no admin token currently required).
					{/if}
				</div>
			{/if}

			{#if isStreamOnly}
				<div class="rounded-md border border-info/40 bg-info/10 p-2.5 text-xs text-info [overflow-wrap:anywhere]">
					This endpoint upgrades to a continuous {endpoint.transport?.toUpperCase()} stream. Copy the
					cURL or WebSocket snippet under Code Examples to subscribe from a terminal or client.
				</div>
			{:else}
				{#each pathParams as p (p.name)}
					<label class="flex min-w-0 flex-col gap-1">
						<span class="font-mono text-[11px] text-base-content/70">Path: {p.name}</span>
						<input
							type="text"
							bind:value={pathInputs[p.name]}
							class="input input-bordered input-xs w-full bg-base-100 font-mono text-xs"
						/>
					</label>
				{/each}

				{#each queryParams as p (p.name)}
					<label class="flex min-w-0 flex-col gap-1">
						<span class="font-mono text-[11px] text-base-content/70">Query: ?{p.name}=</span>
						<input
							type="text"
							bind:value={queryInputs[p.name]}
							placeholder={p.defaultVal ?? ''}
							class="input input-bordered input-xs w-full bg-base-100 font-mono text-xs"
						/>
					</label>
				{/each}

				{#if endpoint.method === 'POST'}
					<label class="flex min-w-0 flex-col gap-1">
						<span class="font-mono text-[11px] text-base-content/70">JSON Body</span>
						<textarea
							rows="6"
							bind:value={bodyText}
							class="textarea textarea-bordered w-full bg-base-100 font-mono text-[11px] leading-snug"
						></textarea>
					</label>
					{#if bodyParseError}
						<div class="rounded border border-error/45 bg-error/15 px-2.5 py-1.5 text-[11px] text-error">
							JSON syntax error: {bodyParseError}
						</div>
					{/if}
				{/if}

				{#if isMutating}
					<label
						data-testid="api-try-mutation-guard"
						class="flex items-start gap-2 rounded-md border border-warning/45 bg-warning/10 p-2 text-[11px] text-warning"
					>
						<input
							type="checkbox"
							data-testid="api-try-confirm-checkbox"
							bind:checked={confirmMutating}
							class="checkbox checkbox-warning checkbox-xs mt-0.5 shrink-0"
						/>
						<span class="min-w-0 [overflow-wrap:anywhere]">
							Confirm executing live {endpoint.method} request against {endpoint.path}
						</span>
					</label>
				{/if}

				<button
					type="button"
					data-testid="api-try-send"
					disabled={running || (isMutating && !confirmMutating)}
					onclick={() => void executeLiveRequest()}
					class="btn btn-primary btn-xs w-full"
				>
					{running ? 'Sending...' : `Send ${endpoint.method} Request`}
				</button>

				{#if liveResult}
					<div class="flex min-w-0 flex-col gap-1.5 pt-1">
						<div class="flex flex-wrap items-center justify-between gap-2">
							<span
								class="badge badge-xs font-mono text-[10px] {liveResult.ok
									? 'border-success/45 bg-success/15 text-success'
									: 'border-error/45 bg-error/15 text-error'}"
							>
								HTTP {liveResult.status || 'ERR'} ({liveResult.durationMs}ms)
							</span>
							<button
								type="button"
								onclick={() => void copyResponseText(liveResult?.payload ?? '')}
								class="btn btn-ghost btn-xs font-mono text-[11px]"
							>
								{copiedResp ? 'Copied' : 'Copy'}
							</button>
						</div>
						<pre
							data-testid="api-try-response"
							class="max-h-72 min-w-0 overflow-auto rounded-lg border border-base-300 bg-base-100 p-2.5 font-mono text-[11px] leading-relaxed whitespace-pre-wrap [overflow-wrap:anywhere]"
						><code>{liveResult.payload}</code></pre>
					</div>
				{/if}
			{/if}
		</div>
	{/if}
</aside>
