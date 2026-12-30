<!-- dashboard/src/lib/components/models/ProfileOverrideModal.svelte -->
<script lang="ts">
	import { apiPost } from '$lib/api/client';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import type { ProfileRow } from '$lib/types/gateway';

	let {
		row,
		onClose,
		onSaved
	}: {
		row: ProfileRow | null;
		onClose: () => void;
		onSaved?: (msg: string) => void;
	} = $props();

	let editPolicy = $state('fill_missing');
	let editMaxTokens = $state('');
	let editTemperature = $state('');
	let editTopP = $state('');
	let editEffort = $state('');
	let editMaxRounds = $state('');
	let editInPrice = $state('');
	let editOutPrice = $state('');
	let saveBusy = $state(false);
	let modalError = $state<string | null>(null);

	$effect(() => {
		if (!row) return;
		modalError = null;
		editPolicy = row.policy || 'fill_missing';
		editMaxTokens = row.max_tokens != null ? String(row.max_tokens) : '';
		editTemperature = row.temperature != null ? String(row.temperature) : '';
		editTopP = row.top_p != null ? String(row.top_p) : '';
		editEffort = row.reasoning_effort ?? '';
		editMaxRounds = row.max_rounds != null ? String(row.max_rounds) : '';
		editInPrice = row.pricing?.input_usd_per_1m != null ? String(row.pricing.input_usd_per_1m) : '';
		editOutPrice =
			row.pricing?.output_usd_per_1m != null ? String(row.pricing.output_usd_per_1m) : '';
	});

	async function saveOverride(): Promise<void> {
		if (!row || saveBusy) return;
		modalError = null;
		const body: Record<string, unknown> = {
			model: row.name,
			policy: editPolicy
		};
		if (editMaxTokens.trim()) {
			const v = Number(editMaxTokens);
			if (!Number.isInteger(v) || v <= 0) {
				modalError = 'max_tokens must be a positive integer.';
				return;
			}
			body.max_tokens = v;
		}
		if (editTemperature.trim()) {
			const v = Number(editTemperature);
			if (!Number.isFinite(v) || v < 0 || v > 2) {
				modalError = 'temperature must be between 0.0 and 2.0.';
				return;
			}
			body.temperature = v;
		}
		if (editTopP.trim()) {
			const v = Number(editTopP);
			if (!Number.isFinite(v) || v <= 0 || v > 1) {
				modalError = 'top_p must be between 0.0 and 1.0.';
				return;
			}
			body.top_p = v;
		}
		if (editEffort.trim()) body.reasoning_effort = editEffort.trim();
		if (editMaxRounds.trim()) {
			const v = Number(editMaxRounds);
			if (!Number.isInteger(v) || v < 0) {
				modalError = 'max_rounds must be a non-negative integer.';
				return;
			}
			body.max_rounds = v;
		}
		if (editInPrice.trim() || editOutPrice.trim()) {
			const inVal = editInPrice.trim() ? Number(editInPrice) : null;
			const outVal = editOutPrice.trim() ? Number(editOutPrice) : null;
			if (
				(inVal !== null && (!Number.isFinite(inVal) || inVal < 0)) ||
				(outVal !== null && (!Number.isFinite(outVal) || outVal < 0))
			) {
				modalError = 'Pricing $/1M values must be non-negative numbers.';
				return;
			}
			body.pricing = { input_usd_per_1m: inVal, output_usd_per_1m: outVal };
		}

		saveBusy = true;
		const res = await apiPost('/admin/profiles', body);
		saveBusy = false;
		if (res.ok) {
			const modelName = row.name;
			await Promise.all([gatewayStore.fetchProfiles(true), controlStore.loadState()]);
			onSaved?.(`Saved profile override for ${modelName}.`);
			onClose();
		} else {
			modalError = res.message;
		}
	}

	async function resetOverride(): Promise<void> {
		if (!row || saveBusy) return;
		saveBusy = true;
		modalError = null;
		const res = await apiPost('/admin/control/models', {
			action: 'profile_unset',
			pattern: row.name,
			dry_run: false
		});
		saveBusy = false;
		if (res.ok) {
			const modelName = row.name;
			await Promise.all([gatewayStore.fetchProfiles(true), controlStore.loadState()]);
			onSaved?.(`Reset user override for ${modelName}.`);
			onClose();
		} else {
			modalError = res.message;
		}
	}
</script>

{#if row}
	<div
		class="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
		role="dialog"
		aria-modal="true"
		aria-labelledby="profile-modal-title"
	>
		<div class="w-full max-w-lg rounded-xl border border-base-300 bg-base-200 p-4 shadow-xl">
			<div class="mb-3 flex items-center justify-between">
				<h3 id="profile-modal-title" class="text-sm font-semibold">
					Edit Profile Override: {row.name}
				</h3>
				<button type="button" class="btn btn-ghost btn-xs" onclick={onClose}>Close</button>
			</div>

			<div class="grid grid-cols-1 gap-2.5 text-xs sm:grid-cols-2">
				<label class="flex flex-col gap-1">
					<span class="text-base-content/75">Policy</span>
					<select bind:value={editPolicy} class="select select-bordered select-sm font-mono text-xs">
						<option value="fill_missing">fill_missing</option>
						<option value="clamp">clamp</option>
						<option value="enforce">enforce</option>
					</select>
				</label>
				<label class="flex flex-col gap-1">
					<span class="text-base-content/75">Max Tokens</span>
					<input type="number" min="1" bind:value={editMaxTokens} placeholder="32768" class="input input-bordered input-sm font-mono text-xs" />
				</label>
				<label class="flex flex-col gap-1">
					<span class="text-base-content/75">Temperature</span>
					<input type="number" step="0.05" min="0" max="2" bind:value={editTemperature} placeholder="0.2" class="input input-bordered input-sm font-mono text-xs" />
				</label>
				<label class="flex flex-col gap-1">
					<span class="text-base-content/75">Top P</span>
					<input type="number" step="0.05" min="0.05" max="1" bind:value={editTopP} placeholder="0.95" class="input input-bordered input-sm font-mono text-xs" />
				</label>
				<label class="flex flex-col gap-1">
					<span class="text-base-content/75">Reasoning Effort</span>
					<select bind:value={editEffort} class="select select-bordered select-sm font-mono text-xs">
						<option value="">(default)</option>
						<option value="none">none</option>
						<option value="low">low</option>
						<option value="medium">medium</option>
						<option value="high">high</option>
					</select>
				</label>
				<label class="flex flex-col gap-1">
					<span class="text-base-content/75">Max Fix Rounds</span>
					<input type="number" min="0" max="20" bind:value={editMaxRounds} placeholder="5" class="input input-bordered input-sm font-mono text-xs" />
				</label>
				<label class="flex flex-col gap-1">
					<span class="text-base-content/75">Input $/1M (optional)</span>
					<input type="number" step="0.01" min="0" bind:value={editInPrice} placeholder="0.00" class="input input-bordered input-sm font-mono text-xs" />
				</label>
				<label class="flex flex-col gap-1">
					<span class="text-base-content/75">Output $/1M (optional)</span>
					<input type="number" step="0.01" min="0" bind:value={editOutPrice} placeholder="0.00" class="input input-bordered input-sm font-mono text-xs" />
				</label>
			</div>

			{#if modalError}
				<div class="mt-2.5 rounded-md border border-error/45 bg-error/15 px-2.5 py-1.5 text-xs text-error">
					{modalError}
				</div>
			{/if}

			<div class="mt-4 flex flex-wrap items-center justify-between gap-2">
				<button type="button" disabled={saveBusy} class="btn btn-outline btn-warning btn-xs" onclick={resetOverride}>
					Reset Override
				</button>
				<div class="flex items-center gap-2">
					<button type="button" disabled={saveBusy} class="btn btn-ghost btn-sm" onclick={onClose}>
						Cancel
					</button>
					<button type="button" disabled={saveBusy} class="btn btn-primary btn-sm" onclick={saveOverride}>
						Save Override
					</button>
				</div>
			</div>
		</div>
	</div>
{/if}
