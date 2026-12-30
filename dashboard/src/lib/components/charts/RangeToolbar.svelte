<!-- dashboard/src/lib/components/charts/RangeToolbar.svelte -->
<script lang="ts">
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { HistoryRange } from '$lib/types/gateway';
	import { ALL_HISTORY_RANGES } from '$lib/utils/format';

	function handleCheckboxChange(range: HistoryRange, ev: Event & { currentTarget: HTMLInputElement }): void {
		const allowed = gatewayStore.toggleVisibleRange(range, ev.currentTarget.checked);
		if (!allowed) {
			ev.currentTarget.checked = true;
		}
	}
</script>

<div class="flex flex-wrap items-center gap-2">
	<span class="text-xs font-medium text-base-content/65">History range</span>

	<div
		id="ranges"
		role="group"
		aria-label="Time range"
		class="inline-flex flex-wrap items-center overflow-hidden rounded-md border border-base-300 bg-base-100"
	>
		{#each gatewayStore.visibleRanges as r (r)}
			<button
				type="button"
				aria-pressed={r === gatewayStore.historyRange ? 'true' : 'false'}
				onclick={() => gatewayStore.setHistoryRange(r)}
				class="border-r border-base-300 px-2.5 py-1 font-mono text-xs transition-colors last:border-r-0 {r ===
				gatewayStore.historyRange
					? 'bg-primary/20 font-semibold text-primary'
					: 'text-base-content/70 hover:bg-base-200 hover:text-base-content'}"
			>
				{r}
			</button>
		{/each}
	</div>

	<details id="rangepop" class="relative">
		<summary
			title="Choose which ranges are shown"
			class="btn btn-ghost btn-xs list-none border border-base-300 bg-base-100 font-normal text-base-content/75"
		>
			ranges
		</summary>
		<div
			id="rangeopts"
			class="absolute right-0 z-30 mt-1.5 grid w-44 grid-cols-2 gap-1.5 rounded-lg border border-base-300 bg-base-200 p-2.5 shadow-lg sm:left-0 sm:right-auto"
		>
			{#each ALL_HISTORY_RANGES as r (r)}
				<label class="flex cursor-pointer items-center gap-1.5 font-mono text-xs text-base-content/85">
					<input
						type="checkbox"
						class="checkbox checkbox-xs checkbox-primary"
						checked={gatewayStore.visibleRanges.includes(r)}
						onchange={(e) => handleCheckboxChange(r, e)}
					/>
					<span>{r}</span>
				</label>
			{/each}
		</div>
	</details>
</div>
