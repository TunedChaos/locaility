<!-- dashboard/src/lib/components/energy/UtilityRateCard.svelte -->
<script lang="ts">
	import { onMount } from 'svelte';
	import { apiPost } from '$lib/api/client';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import {
		normalizeUtilityRateInput,
		resolveUtilityRateDefaults
	} from '$lib/utils/view_helpers';

	let costPerKwh = $state('');
	let currency = $state('USD');
	let tareW = $state('');
	let nominalWatts = $state('');
	let dirty = $state(false);
	let saving = $state(false);
	let statusMsg = $state<{ text: string; isError: boolean } | null>(null);

	const energyCfg = $derived(gatewayStore.energy?.config ?? null);
	const serverCfg = $derived(controlStore.serverState?.config ?? null);

	onMount(() => {
		if (!controlStore.serverState && !controlStore.loading) {
			void controlStore.loadState();
		}
	});

	$effect(() => {
		const cfg = energyCfg;
		const rawCfg = serverCfg;
		if ((!cfg && !rawCfg) || dirty) return;
		const resolved = resolveUtilityRateDefaults(cfg, rawCfg);
		costPerKwh = resolved.costPerKwh;
		currency = resolved.currency;
		tareW = resolved.tareW;
		nominalWatts = resolved.nominalWatts;
	});

	function markDirty(): void {
		dirty = true;
		statusMsg = null;
	}

	async function handleSave(ev: SubmitEvent): Promise<void> {
		ev.preventDefault();
		if (saving) return;
		statusMsg = null;

		const parsed = normalizeUtilityRateInput({
			costPerKwh,
			currency,
			tareW,
			nominalWatts
		});
		if (!parsed.ok) {
			statusMsg = { text: parsed.error, isError: true };
			return;
		}

		saving = true;
		const res = await apiPost<Record<string, unknown>>('/admin/control/config', {
			dry_run: false,
			mode: 'immediate',
			patch: parsed.configPatch
		});

		if (res.ok) {
			await Promise.all([
				controlStore.loadState(),
				gatewayStore.fetchEnergy(gatewayStore.energyRange, true),
				gatewayStore.refreshCore()
			]);
			saving = false;
			dirty = false;
			currency = parsed.directPayload.currency;
			statusMsg = {
				text: `Saved electricity pricing (${parsed.directPayload.cost_per_kwh} ${parsed.directPayload.currency}/kWh).`,
				isError: false
			};
		} else {
			saving = false;
			statusMsg = { text: res.message, isError: true };
		}
	}
</script>

<CollapsibleCard id="utility-rate" title="Utility Rate & UPS Calibration ($/kWh)" class="h-full">
	<form
		data-testid="utility-rate-form"
		onsubmit={handleSave}
		class="flex flex-col gap-3 text-xs"
	>
		<div class="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
			<label class="flex flex-col gap-1">
				<span class="font-medium text-base-content/80">Electricity Price ($/kWh)</span>
				<input
					id="energy-rate-input"
					type="number"
					name="cost_per_kwh"
					min="0"
					max="10"
					step="0.001"
					required
					bind:value={costPerKwh}
					oninput={markDirty}
					placeholder="0.145"
					class="input input-bordered input-sm font-mono text-xs tabular-nums"
				/>
				<span class="text-[11px] text-base-content/55">
					Range 0.000 to 10.000 per kWh
				</span>
			</label>

			<label class="flex flex-col gap-1">
				<span class="font-medium text-base-content/80">Currency</span>
				<input
					id="energy-currency-input"
					type="text"
					name="currency"
					maxlength="3"
					required
					bind:value={currency}
					oninput={markDirty}
					placeholder="USD"
					class="input input-bordered input-sm font-mono text-xs uppercase"
				/>
				<span class="text-[11px] text-base-content/55">
					3-letter ISO code (USD, CAD, EUR, GBP)
				</span>
			</label>

			<label class="flex flex-col gap-1">
				<span class="font-medium text-base-content/80">UPS Tare Offset (W)</span>
				<input
					id="energy-tare-input"
					type="number"
					name="tare_w"
					min="0"
					max="10000"
					step="1"
					bind:value={tareW}
					oninput={markDirty}
					placeholder="Optional (e.g. 18)"
					class="input input-bordered input-sm font-mono text-xs tabular-nums"
				/>
				<span class="text-[11px] text-base-content/55">
					Non-host load sharing the UPS (router, switch, monitor)
				</span>
			</label>

			<label class="flex flex-col gap-1">
				<span class="font-medium text-base-content/80">UPS Nominal Power (W)</span>
				<input
					id="energy-nominal-input"
					type="number"
					name="nominal_watts"
					min="1"
					max="20000"
					step="1"
					bind:value={nominalWatts}
					oninput={markDirty}
					placeholder="Optional (e.g. 900)"
					class="input input-bordered input-sm font-mono text-xs tabular-nums"
				/>
				<span class="text-[11px] text-base-content/55">
					Fallback full-load wattage when HID reports only load %
				</span>
			</label>
		</div>

		{#if statusMsg}
			<div
				id="energy-rate-msg"
				role="status"
				class="rounded-md border px-2.5 py-1.5 {statusMsg.isError
					? 'border-error/45 bg-error/15 text-error'
					: 'border-success/40 bg-success/10 text-success'}"
			>
				{statusMsg.text}
			</div>
		{/if}

		<div class="flex flex-wrap items-center justify-end gap-2 pt-1">
			{#if dirty}
				<button
					type="button"
					disabled={saving}
					class="btn btn-ghost btn-xs"
					onclick={() => {
						dirty = false;
						statusMsg = null;
					}}
				>
					Reset
				</button>
			{/if}
			<button id="energy-rate-save" type="submit" disabled={saving} class="btn btn-primary btn-sm">
				{saving ? 'Saving...' : 'Save Utility Rate'}
			</button>
		</div>
	</form>
</CollapsibleCard>
