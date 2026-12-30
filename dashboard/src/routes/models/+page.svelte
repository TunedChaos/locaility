<!-- dashboard/src/routes/models/+page.svelte -->
<script lang="ts">
	import ModelsInventory from '$lib/components/models/ModelsInventory.svelte';
	import ProfilesEditor from '$lib/components/models/ProfilesEditor.svelte';
	import SpeedBenchTable from '$lib/components/models/SpeedBenchTable.svelte';
</script>

<div class="flex min-w-0 flex-col gap-4">
	<ModelsInventory />
	<ProfilesEditor />
	<SpeedBenchTable />
</div>
