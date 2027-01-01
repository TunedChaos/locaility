<!-- dashboard/src/lib/components/api/ApiEndpointSpec.svelte -->
<script lang="ts">
	import {
		API_GROUPS,
		methodBadgeClasses,
		X_LOCAILITY_HEADERS,
		type ApiEndpointDef
	} from '$lib/api_docs';
	import { copyTextToClipboard } from '$lib/utils/slot_order';

	let {
		endpoint,
		origin,
		showHeadersOverview = false,
		onSelectFirstEndpoint
	}: {
		endpoint: ApiEndpointDef;
		origin: string;
		showHeadersOverview?: boolean;
		onSelectFirstEndpoint?: () => void;
	} = $props();

	let copiedUrl = $state(false);
	let copyTimer: ReturnType<typeof setTimeout> | null = null;

	const groupMeta = $derived(API_GROUPS.find((g) => g.id === endpoint.group) ?? API_GROUPS[0]);
	const fullUrl = $derived(`${origin.replace(/\/+$/, '')}${endpoint.path}`);

	const pathParams = $derived((endpoint.params ?? []).filter((p) => p.in === 'path'));
	const queryParams = $derived((endpoint.params ?? []).filter((p) => p.in === 'query'));
	const headerParams = $derived((endpoint.params ?? []).filter((p) => p.in === 'header'));

	async function copyEndpointUrl(): Promise<void> {
		const ok = await copyTextToClipboard(fullUrl);
		if (!ok) return;
		copiedUrl = true;
		if (copyTimer !== null) clearTimeout(copyTimer);
		copyTimer = setTimeout(() => {
			copiedUrl = false;
			copyTimer = null;
		}, 1500);
	}
</script>

<section
	data-testid="api-docs-spec"
	class="flex w-full min-w-0 flex-col gap-4 rounded-xl border border-base-300 bg-base-200/60 p-4"
>
	{#if showHeadersOverview}
		<div class="flex min-w-0 flex-col gap-3">
			<div class="flex flex-wrap items-center justify-between gap-2">
				<div>
					<div class="text-[11px] font-semibold tracking-wider text-primary uppercase">
						Gateway Protocol Guide
					</div>
					<h2 class="text-base font-semibold text-base-content sm:text-lg">
						Authentication, CSRF Hardening &amp; X-LOCAILITY Headers
					</h2>
				</div>
				{#if onSelectFirstEndpoint}
					<button
						type="button"
						class="btn btn-primary btn-xs"
						onclick={onSelectFirstEndpoint}
					>
						Browse Endpoints
					</button>
				{/if}
			</div>

			<p class="text-xs leading-relaxed text-base-content/75">
				LocAIlity serves OpenAI, Anthropic, Responses, Event Bus, and Fleet Admin APIs from one
				gateway port. Loopback binds allow zero-config local use; networked binds or configured
				<code class="rounded bg-base-300/70 px-1 py-0.5 font-mono">gateway.admin_token_env</code>
				tokens require <code class="rounded bg-base-300/70 px-1 py-0.5 font-mono">Authorization: Bearer &lt;token&gt;</code>
				on <code class="rounded bg-base-300/70 px-1 py-0.5 font-mono">/admin/*</code> and
				<code class="rounded bg-base-300/70 px-1 py-0.5 font-mono">/events*</code>. Every mutating
				request also passes Host allowlist, Origin/Sec-Fetch-Site CSRF, and
				<code class="rounded bg-base-300/70 px-1 py-0.5 font-mono">application/json</code> checks.
			</p>

			<div class="flex min-w-0 flex-col gap-2">
				<h3 class="text-xs font-semibold tracking-wide text-base-content/80 uppercase">
					Request &amp; Response Routing Headers
				</h3>
				<div class="flex min-w-0 flex-col divide-y divide-base-300/70 rounded-lg border border-base-300 bg-base-100/80">
					{#each X_LOCAILITY_HEADERS as h (h.name)}
						<div class="flex min-w-0 flex-col gap-1 p-3 text-xs">
							<div class="flex flex-wrap items-center gap-2">
								<code class="font-mono text-xs font-semibold text-primary [overflow-wrap:anywhere]">
									{h.name}
								</code>
								<span class="badge badge-ghost badge-xs font-mono text-[10px]">
									{h.direction}
								</span>
								<span class="font-mono text-[11px] text-base-content/60 [overflow-wrap:anywhere]">
									e.g. {h.example}
								</span>
							</div>
							<p class="text-xs text-base-content/75 [overflow-wrap:anywhere]">
								{h.description}
							</p>
						</div>
					{/each}
				</div>
			</div>
		</div>
	{:else}
		<div class="flex min-w-0 flex-col gap-2.5 border-b border-base-300/70 pb-3">
			<div class="flex flex-wrap items-center gap-2 text-[11px]">
				<span class="font-semibold tracking-wider text-primary uppercase">{groupMeta.title}</span>
				<span class="text-base-content/40">/</span>
				<span
					class="badge badge-xs border font-mono text-[10px] {endpoint.auth === 'admin_bearer'
						? 'border-warning/45 bg-warning/15 text-warning'
						: 'border-success/45 bg-success/15 text-success'}"
				>
					{endpoint.auth === 'admin_bearer' ? 'Admin Bearer Token' : 'Public / Inference'}
				</span>
				{#if endpoint.method !== 'GET'}
					<span class="badge badge-ghost badge-xs font-mono text-[10px]">
						Host &amp; CSRF Guard
					</span>
				{/if}
			</div>

			<h2 class="text-base font-semibold text-base-content sm:text-lg [overflow-wrap:anywhere]">
				{endpoint.summary}
			</h2>

			<div class="flex min-w-0 flex-wrap items-center gap-2 rounded-lg border border-base-300 bg-base-100 px-3 py-2">
				<span
					class="badge badge-sm shrink-0 border font-mono text-xs font-bold {methodBadgeClasses(
						endpoint.method,
						endpoint.transport
					)}"
				>
					{endpoint.transport ? endpoint.transport.toUpperCase() : endpoint.method}
				</span>
				<code
					data-testid="api-endpoint-full-url"
					class="min-w-0 flex-1 font-mono text-xs text-base-content [overflow-wrap:anywhere]"
				>
					{fullUrl}
				</code>
				<button
					type="button"
					data-testid="api-copy-endpoint-url"
					onclick={() => void copyEndpointUrl()}
					class="btn btn-ghost btn-xs shrink-0 font-mono text-[11px]"
				>
					{copiedUrl ? 'Copied' : 'Copy URL'}
				</button>
			</div>

			<p class="text-xs leading-relaxed text-base-content/80 [overflow-wrap:anywhere]">
				{endpoint.description}
			</p>
		</div>

		{#if pathParams.length > 0}
			<div class="flex min-w-0 flex-col gap-1.5">
				<h3 class="text-xs font-semibold tracking-wide text-base-content/75 uppercase">
					Path Parameters
				</h3>
				<div class="flex min-w-0 flex-col divide-y divide-base-300/70 rounded-lg border border-base-300 bg-base-100/75">
					{#each pathParams as p (p.name)}
						<div class="flex min-w-0 flex-col gap-1 p-2.5 text-xs">
							<div class="flex flex-wrap items-center gap-2">
								<code class="font-mono font-semibold text-base-content">{p.name}</code>
								<span class="font-mono text-[11px] text-info">{p.type}</span>
								<span class="badge badge-xs border-error/40 bg-error/15 font-mono text-[9px] text-error">
									required
								</span>
							</div>
							<p class="text-base-content/70 [overflow-wrap:anywhere]">{p.description}</p>
						</div>
					{/each}
				</div>
			</div>
		{/if}

		{#if queryParams.length > 0}
			<div class="flex min-w-0 flex-col gap-1.5">
				<h3 class="text-xs font-semibold tracking-wide text-base-content/75 uppercase">
					Query Parameters
				</h3>
				<div class="flex min-w-0 flex-col divide-y divide-base-300/70 rounded-lg border border-base-300 bg-base-100/75">
					{#each queryParams as p (p.name)}
						<div class="flex min-w-0 flex-col gap-1 p-2.5 text-xs">
							<div class="flex flex-wrap items-center gap-2">
								<code class="font-mono font-semibold text-base-content">{p.name}</code>
								<span class="font-mono text-[11px] text-info">{p.type}</span>
								{#if p.defaultVal}
									<span class="font-mono text-[10px] text-base-content/55">
										default: {p.defaultVal}
									</span>
								{/if}
							</div>
							<p class="text-base-content/70 [overflow-wrap:anywhere]">{p.description}</p>
						</div>
					{/each}
				</div>
			</div>
		{/if}

		{#if headerParams.length > 0}
			<div class="flex min-w-0 flex-col gap-1.5">
				<h3 class="text-xs font-semibold tracking-wide text-base-content/75 uppercase">
					Request Headers
				</h3>
				<div class="flex min-w-0 flex-col divide-y divide-base-300/70 rounded-lg border border-base-300 bg-base-100/75">
					{#each headerParams as p (p.name)}
						<div class="flex min-w-0 flex-col gap-1 p-2.5 text-xs">
							<div class="flex flex-wrap items-center gap-2">
								<code class="font-mono font-semibold text-primary [overflow-wrap:anywhere]">
									{p.name}
								</code>
								<span class="font-mono text-[11px] text-info">{p.type}</span>
								{#if p.defaultVal}
									<span class="font-mono text-[10px] text-base-content/55">
										default: {p.defaultVal}
									</span>
								{/if}
							</div>
							<p class="text-base-content/70 [overflow-wrap:anywhere]">{p.description}</p>
						</div>
					{/each}
				</div>
			</div>
		{/if}

		{#if (endpoint.bodyFields ?? []).length > 0}
			<div class="flex min-w-0 flex-col gap-1.5">
				<h3 class="text-xs font-semibold tracking-wide text-base-content/75 uppercase">
					Request Body Schema (application/json)
				</h3>
				<div class="flex min-w-0 flex-col divide-y divide-base-300/70 rounded-lg border border-base-300 bg-base-100/75">
					{#each endpoint.bodyFields ?? [] as field (field.name)}
						<div class="flex min-w-0 flex-col gap-1 p-2.5 text-xs">
							<div class="flex flex-wrap items-center gap-2">
								<code class="font-mono font-semibold text-base-content [overflow-wrap:anywhere]">
									{field.name}
								</code>
								<span class="font-mono text-[11px] text-info [overflow-wrap:anywhere]">
									{field.type}
								</span>
								{#if field.required}
									<span class="badge badge-xs border-error/40 bg-error/15 font-mono text-[9px] text-error">
										required
									</span>
								{/if}
							</div>
							<p class="text-base-content/70 [overflow-wrap:anywhere]">{field.description}</p>
						</div>
					{/each}
				</div>
			</div>
		{/if}

		<div class="flex min-w-0 flex-col gap-1.5">
			<h3 class="text-xs font-semibold tracking-wide text-base-content/75 uppercase">
				Responses
			</h3>
			<div class="flex min-w-0 flex-col divide-y divide-base-300/70 rounded-lg border border-base-300 bg-base-100/75">
				{#each endpoint.responses as r (r.status)}
					<div class="flex min-w-0 flex-col gap-1 p-2.5 text-xs">
						<div class="flex flex-wrap items-center gap-2">
							<span
								class="badge badge-xs font-mono text-[10px] {r.status >= 200 && r.status < 300
									? 'border-success/45 bg-success/15 text-success'
									: r.status < 400
										? 'border-info/45 bg-info/15 text-info'
										: 'border-warning/45 bg-warning/15 text-warning'}"
							>
								HTTP {r.status}
							</span>
							<span class="font-medium text-base-content">{r.label}</span>
						</div>
						<p class="text-base-content/70 [overflow-wrap:anywhere]">{r.description}</p>
					</div>
				{/each}
			</div>
		</div>
	{/if}
</section>
