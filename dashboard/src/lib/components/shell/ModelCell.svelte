<!-- dashboard/src/lib/components/shell/ModelCell.svelte -->
<script lang="ts">
	import { gatewayStore } from '$lib/stores/gateway.svelte';

	let {
		alias,
		detail = null
	}: {
		alias: string | null | undefined;
		detail?: string | null;
	} = $props();

	const subtitle = $derived(gatewayStore.resolveModelDetail(alias, detail));
</script>

{#if !alias}
	<span class="text-base-content/50">-</span>
{:else if !subtitle}
	<span class="font-medium text-base-content">{alias}</span>
{:else}
	<div class="model-cell flex min-w-0 flex-col leading-tight">
		<span class="model-alias truncate font-medium text-base-content">{alias}</span>
		<span
			class="model-detail truncate font-mono text-[11px] text-base-content/60"
			title={subtitle}
		>
			{subtitle}
		</span>
	</div>
{/if}
