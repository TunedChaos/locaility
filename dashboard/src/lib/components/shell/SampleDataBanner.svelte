<!-- dashboard/src/lib/components/shell/SampleDataBanner.svelte -->
<script lang="ts">
	import { gatewayStore } from '$lib/stores/gateway.svelte';

	const isSample = $derived(gatewayStore.speedBench?.source === 'sample');
</script>

<div
	id="sample-data-banner"
	role="status"
	hidden={!isSample}
	class="border-b border-warning/35 bg-warning/15 px-4 py-2 text-xs font-medium text-warning"
>
	<div class="mx-auto flex max-w-[1600px] items-center gap-2">
		<svg
			class="h-4 w-4 shrink-0"
			viewBox="0 0 16 16"
			fill="none"
			stroke="currentColor"
			stroke-width="1.6"
			aria-hidden="true"
		>
			<path d="M8 2.2L14.2 13H1.8L8 2.2z" stroke-linejoin="round" />
			<path d="M8 6.2v3.3M8 11.4h.01" stroke-linecap="round" />
		</svg>
		<span>
			Sample data: throughput and dashboard figures shown below are synthetic placeholders, not
			live measurements.
		</span>
	</div>
</div>
