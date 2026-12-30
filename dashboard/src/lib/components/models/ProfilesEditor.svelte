<!-- dashboard/src/lib/components/models/ProfilesEditor.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';
	import ProfileOverrideModal from '$lib/components/models/ProfileOverrideModal.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import ModelCell from '$lib/components/shell/ModelCell.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { ProfileRow } from '$lib/types/gateway';
	import { formatProfilePrice, formatProfileTokens } from '$lib/utils/view_helpers';

	const POSTURES = ['eco', 'balanced', 'quality'] as const;

	let postureBusy = $state(false);
	let syncBusy = $state(false);
	let statusMsg = $state<{ text: string; isError: boolean } | null>(null);
	let editingRow = $state<ProfileRow | null>(null);

	const profiles = $derived(gatewayStore.profiles);
	const posture = $derived(profiles?.posture || 'balanced');

	function formatNotes(row: ProfileRow, isCloud: boolean): string {
		if (isCloud) {
			if (row.avoid_tasks && row.avoid_tasks.length > 0) {
				return `avoid: ${row.avoid_tasks.join(', ')}`;
			}
			return row.notes || '';
		}
		const warn =
			row.avoid_tasks && row.avoid_tasks.length > 0
				? `Avoid: ${row.avoid_tasks.join(', ')}. `
				: '';
		return `${warn}${row.notes || ''}`;
	}

	const localRows = $derived(
		(profiles?.local ?? []).map((r) => ({
			r,
			pol: r.policy || 'fill_missing',
			note: formatNotes(r, false)
		}))
	);

	const cloudRows = $derived(
		(profiles?.cloud ?? []).map((r) => ({
			r,
			note: formatNotes(r, true)
		}))
	);

	async function switchPosture(nextPosture: string): Promise<void> {
		if (postureBusy || nextPosture === posture) return;
		postureBusy = true;
		statusMsg = null;
		const res = await apiPost('/admin/control/config', {
			dry_run: false,
			mode: 'immediate',
			patch: { profile_posture: nextPosture }
		});
		postureBusy = false;
		if (res.ok) {
			statusMsg = { text: `Active posture updated to ${nextPosture}.`, isError: false };
			await Promise.all([gatewayStore.fetchProfiles(true), controlStore.loadState()]);
		} else {
			statusMsg = { text: res.message, isError: true };
		}
	}

	async function syncRegistry(): Promise<void> {
		if (syncBusy) return;
		syncBusy = true;
		statusMsg = null;
		const res = await apiPost<{ outcome?: string }>('/admin/control/models', {
			action: 'profile_sync',
			dry_run: false,
			force: true
		});
		syncBusy = false;
		if (res.ok) {
			statusMsg = { text: 'Synced community profile registry.', isError: false };
			await gatewayStore.fetchProfiles(true);
		} else {
			statusMsg = { text: res.message, isError: true };
		}
	}
</script>

<CollapsibleCard id="profiles" title="Parameter Profiles & Posture">
	{#snippet headerActions()}
		<span
			id="profiles-posture"
			hidden={!profiles}
			class="pill badge badge-sm border-info/40 bg-info/15 font-mono text-[11px] text-info"
		>
			posture: {posture}
		</span>

		<div
			class="seg inline-flex overflow-hidden rounded-md border border-base-300 bg-base-100"
			role="group"
			aria-label="Profile posture"
		>
			{#each POSTURES as p (p)}
				<button
					type="button"
					disabled={postureBusy}
					aria-pressed={posture === p}
					class="border-r border-base-300 px-2 py-0.5 font-mono text-[11px] last:border-r-0 {posture ===
					p
						? 'bg-primary text-primary-content'
						: 'text-base-content/75 hover:bg-base-300/60'}"
					onclick={() => switchPosture(p)}
				>
					{p}
				</button>
			{/each}
		</div>

		<button type="button" disabled={syncBusy} class="btn btn-outline btn-xs" onclick={syncRegistry}>
			{syncBusy ? 'Syncing...' : 'Sync Registry'}
		</button>
	{/snippet}

	{#if statusMsg}
		<div
			class="mb-2.5 rounded-md border px-2.5 py-1.5 text-xs {statusMsg.isError
				? 'border-error/45 bg-error/15 text-error'
				: 'border-success/40 bg-success/10 text-success'}"
		>
			{statusMsg.text}
		</div>
	{/if}

	<div id="profiles-view" class="max-h-[380px] overflow-x-auto overflow-y-auto">
		{#if !profiles && gatewayStore.profilesError}
			<span class="text-xs text-base-content/55">unavailable</span>
		{:else if !profiles}
			<span class="text-xs text-base-content/55">loading</span>
		{:else}
			{#if localRows.length > 0}
				<table class="table table-xs w-full">
					<thead>
						<tr>
							<th class="sticky top-0 z-10 bg-base-200">local model</th>
							<th class="sticky top-0 z-10 bg-base-200">policy</th>
							<th class="sticky top-0 z-10 bg-base-200 text-right">max_tok</th>
							<th class="sticky top-0 z-10 bg-base-200 text-right">temp</th>
							<th class="sticky top-0 z-10 bg-base-200">effort</th>
							<th class="sticky top-0 z-10 bg-base-200 text-right">rounds</th>
							<th class="sticky top-0 z-10 bg-base-200">notes</th>
							<th class="sticky top-0 z-10 bg-base-200 text-right">override</th>
						</tr>
					</thead>
					<tbody>
						{#each localRows as { r, pol, note } (r.name)}
							<tr>
								<td><ModelCell alias={r.name} detail={r.model_detail} /></td>
								<td>
									<span
										class="pill badge badge-sm font-mono text-[11px] {pol === 'enforce'
											? 'warn border-warning/45 bg-warning/15 text-warning'
											: pol === 'clamp'
												? 'ready border-success/45 bg-success/15 text-success'
												: 'empty border-base-300 bg-base-200 text-base-content/65'}"
									>
										{pol}
									</span>
								</td>
								<td class="text-right font-mono tabular-nums">
									{formatProfileTokens(r.max_tokens)}
								</td>
								<td class="text-right font-mono tabular-nums">
									{r.temperature == null ? '-' : Number(r.temperature).toFixed(2)}
								</td>
								<td class="font-mono text-xs">{r.reasoning_effort || '-'}</td>
								<td class="text-right font-mono tabular-nums">
									{r.max_rounds == null ? '-' : String(r.max_rounds)}
								</td>
								<td
									class="prof-note max-w-[260px] text-xs break-words whitespace-normal text-base-content/65"
									title={note}
								>
									{note.slice(0, 96)}
								</td>
								<td class="text-right">
									<button type="button" class="btn btn-ghost btn-xs" onclick={() => (editingRow = r)}>
										Edit Override
									</button>
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			{:else}
				<div class="text-xs text-base-content/55">No local models configured yet.</div>
			{/if}

			{#if cloudRows.length > 0}
				<details class="mt-3">
					<summary class="cursor-pointer text-xs font-medium text-base-content/70">
						Cloud catalog profiles ({cloudRows.length} models, $/1M in/out)
					</summary>
					<div class="mt-2 overflow-x-auto">
						<table class="table table-xs w-full">
							<thead>
								<tr>
									<th>cloud model</th>
									<th>provider</th>
									<th>effort</th>
									<th class="text-right">max_tok</th>
									<th class="text-right">$/1M</th>
									<th>avoid / notes</th>
								</tr>
							</thead>
							<tbody>
								{#each cloudRows as { r, note } (r.name)}
									<tr>
										<td class="font-mono text-xs">{r.name || '-'}</td>
										<td class="text-xs">{r.provider || '-'}</td>
										<td class="font-mono text-xs">{r.reasoning_effort || '-'}</td>
										<td class="text-right font-mono tabular-nums">
											{formatProfileTokens(r.max_tokens)}
										</td>
										<td class="text-right font-mono tabular-nums">
											{formatProfilePrice(r.pricing)}
										</td>
										<td
											class="prof-note max-w-[240px] text-xs break-words whitespace-normal text-base-content/65"
											title={note}
										>
											{note.slice(0, 72)}
										</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				</details>
			{/if}
		{/if}
	</div>

	<ProfileOverrideModal
		row={editingRow}
		onClose={() => (editingRow = null)}
		onSaved={(text) => (statusMsg = { text, isError: false })}
	/>
</CollapsibleCard>
