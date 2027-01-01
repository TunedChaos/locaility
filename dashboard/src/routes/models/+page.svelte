<!-- dashboard/src/routes/models/+page.svelte -->
<script lang="ts">
	import ChallengerLadderCard from '$lib/components/models/ChallengerLadderCard.svelte';
	import ChallengerRadarBanner from '$lib/components/models/ChallengerRadarBanner.svelte';
	import FacetLeaderboardCard from '$lib/components/models/FacetLeaderboardCard.svelte';
	import FleetFitCalibratePanel from '$lib/components/models/FleetFitCalibratePanel.svelte';
	import ModelsInventory from '$lib/components/models/ModelsInventory.svelte';
	import ProfilesEditor from '$lib/components/models/ProfilesEditor.svelte';
	import ScorecardsTable from '$lib/components/models/ScorecardsTable.svelte';
	import SpeedBenchTable from '$lib/components/models/SpeedBenchTable.svelte';
	import PageSectionsBar from '$lib/components/shell/PageSectionsBar.svelte';
	import { PAGE_SECTIONS } from '$lib/utils/nav_catalog';
</script>

<div class="flex min-w-0 flex-col gap-4">
	<PageSectionsBar sections={PAGE_SECTIONS.models} />
	<ChallengerRadarBanner />
	<ChallengerLadderCard />
	<FleetFitCalibratePanel />
	<ModelsInventory />
	<ScorecardsTable />
	<FacetLeaderboardCard />
	<ProfilesEditor />
	<SpeedBenchTable />
</div>
