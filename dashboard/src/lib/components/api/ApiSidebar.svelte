<!-- dashboard/src/lib/components/api/ApiSidebar.svelte -->
<script lang="ts">
	import {
		API_GROUPS,
		methodBadgeClasses,
		type ApiEndpointDef,
		type ApiGroupId,
		type MethodFilter
	} from '$lib/api_docs';

	let {
		endpoints,
		selectedId,
		searchQuery = $bindable(''),
		methodFilter = $bindable<MethodFilter>('ALL'),
		showHeadersOverview = false,
		onSelectEndpoint,
		onSelectHeadersOverview
	}: {
		endpoints: readonly ApiEndpointDef[];
		selectedId: string;
		searchQuery: string;
		methodFilter: MethodFilter;
		showHeadersOverview?: boolean;
		onSelectEndpoint: (ep: ApiEndpointDef) => void;
		onSelectHeadersOverview: () => void;
	} = $props();

	let collapsedGroups = $state<Record<string, boolean>>({});

	const METHOD_FILTERS: readonly { key: MethodFilter; label: string }[] = [
		{ key: 'ALL', label: 'All' },
		{ key: 'GET', label: 'GET' },
		{ key: 'POST', label: 'POST' },
		{ key: 'DELETE', label: 'DEL' },
		{ key: 'STREAM', label: 'Stream' }
	];

	const grouped = $derived.by(() => {
		const map = new Map<ApiGroupId, ApiEndpointDef[]>();
		for (const g of API_GROUPS) map.set(g.id, []);
		for (const ep of endpoints) {
			map.get(ep.group)?.push(ep);
		}
		const hasQuery = Boolean(searchQuery.trim());
		return API_GROUPS.map((group) => {
			const rawItems = map.get(group.id) ?? [];
			return {
				group,
				isCollapsed: Boolean(collapsedGroups[group.id]) && !hasQuery,
				items: rawItems.map((ep) => ({
					ep,
					active: !showHeadersOverview && selectedId === ep.id
				}))
			};
		}).filter((entry) => entry.items.length > 0);
	});

	function toggleGroup(id: ApiGroupId): void {
		collapsedGroups = {
			...collapsedGroups,
			[id]: !collapsedGroups[id]
		};
	}

	function badgeText(ep: ApiEndpointDef): string {
		if (ep.transport === 'sse') return 'SSE';
		if (ep.transport === 'ws') return 'WS';
		return ep.method === 'DELETE' ? 'DEL' : ep.method;
	}
</script>

<aside
	aria-label="API endpoint navigation"
	data-testid="api-docs-sidebar"
	class="flex w-full min-w-0 flex-col gap-2.5 rounded-xl border border-base-300 bg-base-200/75 p-2.5 xl:sticky xl:max-h-[calc(100vh-var(--sticky-top-offset,48px)-1.5rem)] xl:overflow-y-auto"
	style="top: calc(var(--sticky-top-offset, 48px) + 0.75rem);"
>
	<div class="flex min-w-0 flex-col gap-2">
		<input
			type="search"
			bind:value={searchQuery}
			data-testid="api-docs-search"
			aria-label="Filter API endpoints"
			placeholder="Filter endpoints (/v1, slots, uuid)..."
			class="input input-bordered input-xs w-full bg-base-100 font-mono text-xs"
		/>

		<div class="flex flex-wrap items-center gap-1" role="group" aria-label="Filter by HTTP method">
			{#each METHOD_FILTERS as f (f.key)}
				<button
					type="button"
					data-testid={`api-filter-${f.key.toLowerCase()}`}
					onclick={() => (methodFilter = f.key)}
					class="btn btn-xs px-2 font-mono text-[10px] {methodFilter === f.key
						? 'btn-primary'
						: 'btn-ghost border border-base-300'}"
				>
					{f.label}
				</button>
			{/each}
		</div>
	</div>

	<button
		type="button"
		data-testid="api-nav-headers-overview"
		onclick={onSelectHeadersOverview}
		class="flex w-full min-w-0 items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5 text-left text-xs font-medium transition-colors {showHeadersOverview
			? 'border-primary/45 bg-primary/15 text-primary'
			: 'border-base-300/80 bg-base-100/70 text-base-content/80 hover:bg-base-100 hover:text-base-content'}"
	>
		<span class="min-w-0 [overflow-wrap:anywhere]">Auth &amp; X-LOCAILITY Headers</span>
		<span class="badge badge-ghost badge-xs shrink-0 font-mono text-[10px]">Guide</span>
	</button>

	{#if grouped.length === 0}
		<div class="rounded-lg border border-base-300/70 bg-base-100/60 px-3 py-4 text-center text-xs text-base-content/60">
			No endpoints match "{searchQuery}".
		</div>
	{:else}
		<div class="flex min-w-0 flex-col gap-2">
			{#each grouped as { group, isCollapsed, items } (group.id)}
				<div class="flex w-full min-w-0 flex-col rounded-lg border border-base-300/80 bg-base-100/60">
					<button
						type="button"
						aria-expanded={!isCollapsed}
						onclick={() => toggleGroup(group.id)}
						class="flex w-full min-w-0 items-center justify-between gap-2 px-2.5 py-1.5 text-left text-[11px] font-semibold tracking-wide text-base-content/80 uppercase hover:text-base-content"
					>
						<span class="min-w-0 [overflow-wrap:anywhere]">{group.shortTitle}</span>
						<span class="badge badge-ghost badge-xs shrink-0 font-mono text-[10px] tabular-nums">
							{items.length}
						</span>
					</button>

					{#if !isCollapsed}
						<ul class="flex min-w-0 flex-col gap-0.5 border-t border-base-300/60 p-1">
							{#each items as { ep, active } (ep.id)}
								<li class="min-w-0">
									<button
										type="button"
										data-testid={`api-nav-item-${ep.id}`}
										onclick={() => onSelectEndpoint(ep)}
										class="flex w-full min-w-0 items-start gap-1.5 rounded-md px-2 py-1.5 text-left text-xs transition-colors {active
											? 'bg-primary/15 text-primary ring-1 ring-primary/35'
											: 'text-base-content/75 hover:bg-base-200/80 hover:text-base-content'}"
									>
										<span
											class="badge badge-xs mt-0.5 shrink-0 border font-mono text-[9px] font-semibold {methodBadgeClasses(
												ep.method,
												ep.transport
											)}"
										>
											{badgeText(ep)}
										</span>
										<span class="flex min-w-0 flex-1 flex-col">
											<span class="font-mono text-[11px] leading-snug [overflow-wrap:anywhere]">
												{ep.path}
											</span>
											<span class="text-[10px] leading-tight text-base-content/55 [overflow-wrap:anywhere]">
												{ep.summary}
											</span>
										</span>
									</button>
								</li>
							{/each}
						</ul>
					{/if}
				</div>
			{/each}
		</div>
	{/if}
</aside>
