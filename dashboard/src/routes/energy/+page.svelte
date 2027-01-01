<!-- dashboard/src/routes/energy/+page.svelte -->
<script lang="ts">
	import EnergyOverview from '$lib/components/energy/EnergyOverview.svelte';
	import UpsStatusCard from '$lib/components/energy/UpsStatusCard.svelte';
	import UtilityRateCard from '$lib/components/energy/UtilityRateCard.svelte';
	import PageSectionsBar from '$lib/components/shell/PageSectionsBar.svelte';
	import { PAGE_SECTIONS } from '$lib/utils/nav_catalog';
</script>

<div class="@container/energy flex min-w-0 flex-col gap-4">
	<PageSectionsBar sections={PAGE_SECTIONS.energy} />

	<EnergyOverview />

	<div class="grid grid-cols-1 gap-4 @min-[860px]/energy:grid-cols-12">
		<div class="min-w-0 @min-[860px]/energy:col-span-6">
			<UpsStatusCard />
		</div>
		<div class="min-w-0 @min-[860px]/energy:col-span-6">
			<UtilityRateCard />
		</div>
	</div>
</div>
