<!-- dashboard/src/lib/components/control/EnergyUpsControlPanel.svelte -->
<script lang="ts">
	import FieldTierBadge from '$lib/components/control/FieldTierBadge.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import LockBadge from '$lib/components/shell/LockBadge.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { locksForNode } from '$lib/utils/view_helpers';

	let currencyErr = $state<string | null>(null);

	const HOT_TOGGLES: ReadonlyArray<{ path: string; label: string; fallback: boolean }> = [
		{ path: 'energy.enabled', label: 'Energy Sampler Enabled', fallback: true },
		{ path: 'energy.prefer_surplus_windows', label: 'Prefer Surplus Windows', fallback: true },
		{ path: 'energy.cpu_estimate', label: 'CPU Utilization Estimate', fallback: true }
	];

	const OPTIONAL_WATTS: ReadonlyArray<{
		path: string;
		label: string;
		placeholder: string;
		min: number;
		max?: number;
		step: string;
	}> = [
		{ path: 'energy.cost_per_kwh', label: 'Electricity Rate ($/kWh)', placeholder: '0.145', min: 0, max: 10, step: '0.001' },
		{ path: 'energy.cpu_tdp_w', label: 'CPU Package TDP (W)', placeholder: 'Auto-detect (RAPL)', min: 1, step: '1' },
		{ path: 'energy.ups.tare_w', label: 'UPS Tare Offset (W)', placeholder: 'Non-host load (e.g. 18)', min: 0, max: 10000, step: '1' },
		{ path: 'energy.ups.nominal_watts', label: 'UPS Nominal Power (W)', placeholder: 'Fallback full-load W (e.g. 900)', min: 1, max: 20000, step: '1' }
	];

	const currency = $derived(controlStore.getEffective<string>('energy.currency', 'USD'));
	const intervalS = $derived(controlStore.getEffective<number>('energy.interval_s', 10));
	const retentionDays = $derived(controlStore.getEffective<number>('energy.retention_days', 31));
	const surplusThresholdW = $derived(controlStore.getEffective<number>('energy.surplus_threshold_w', 0));

	const upsEnabled = $derived(Boolean(controlStore.getEffective('energy.ups.enabled', false)));
	const upsProvider = $derived(controlStore.getEffective<string>('energy.ups.provider', 'auto'));
	const upsTarget = $derived(controlStore.getEffective<string | null>('energy.ups.target', null) ?? '');
	const unloadOnBattery = $derived(Boolean(controlStore.getEffective('energy.ups.unload_on_battery', true)));
	const graceS = $derived(controlStore.getEffective<number>('energy.ups.on_battery_grace_s', 8));
	const lowBatteryPct = $derived(controlStore.getEffective<number>('energy.ups.low_battery_pct', 20));
	const resumeMinPct = $derived(controlStore.getEffective<number | null>('energy.ups.resume_min_battery_pct', null));

	const localHostLocks = $derived(locksForNode('local', gatewayStore.control.locks));

	function setOptionalFloat(path: string, raw: string): void {
		const trimmed = raw.trim();
		if (!trimmed) {
			controlStore.setPatch(path, null, null);
			return;
		}
		const n = Number(trimmed);
		if (Number.isFinite(n)) controlStore.setPatch(path, n, null);
	}

	function setCurrency(raw: string): void {
		const clean = raw.trim().toUpperCase();
		if (!clean) {
			currencyErr = null;
			return;
		}
		if (!/^[A-Z]{3}$/.test(clean)) {
			currencyErr = 'Use a 3-letter ISO code (USD, CAD, EUR, GBP).';
			return;
		}
		currencyErr = null;
		controlStore.setPatch('energy.currency', clean, 'USD');
	}
</script>

<div class="flex min-w-0 flex-col gap-4 text-xs">
	<CollapsibleCard id="ctrl-energy-sensors" title="Hot-Reloadable Tariff, Sensor &amp; Solar Surplus Settings">
		<div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
			{#each HOT_TOGGLES as t (t.path)}
				<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
					<div class="flex flex-col gap-0.5">
						<span class="font-medium text-base-content/85">{t.label}</span>
						<FieldTierBadge path={t.path} />
					</div>
					<input
						type="checkbox"
						class="toggle toggle-primary toggle-xs"
						checked={Boolean(controlStore.getEffective(t.path, t.fallback))}
						onchange={(e) => controlStore.setPatch(t.path, e.currentTarget.checked, t.fallback)}
					/>
				</label>
			{/each}

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Currency</span>
					<FieldTierBadge path="energy.currency" />
				</span>
				<input
					type="text"
					maxlength="3"
					placeholder="USD"
					value={currency}
					oninput={(e) => setCurrency(e.currentTarget.value)}
					class="input input-bordered input-xs font-mono text-xs uppercase"
				/>
				{#if currencyErr}<span class="text-[11px] text-error">{currencyErr}</span>{/if}
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Sample Interval (s)</span>
					<FieldTierBadge path="energy.interval_s" />
				</span>
				<input
					type="number"
					min="1"
					step="1"
					value={intervalS}
					oninput={(e) => {
						const v = Number(e.currentTarget.value);
						if (Number.isFinite(v) && v >= 1) controlStore.setPatch('energy.interval_s', Math.round(v), 10);
					}}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Sample Retention (days)</span>
					<FieldTierBadge path="energy.retention_days" />
				</span>
				<input
					type="number"
					min="1"
					step="1"
					value={retentionDays}
					oninput={(e) => {
						const v = Number(e.currentTarget.value);
						if (Number.isFinite(v) && v >= 1) controlStore.setPatch('energy.retention_days', Math.round(v), 31);
					}}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Surplus Threshold (W)</span>
					<FieldTierBadge path="energy.surplus_threshold_w" />
				</span>
				<input
					type="number"
					step="1"
					value={surplusThresholdW}
					oninput={(e) => {
						const v = Number(e.currentTarget.value);
						if (Number.isFinite(v)) controlStore.setPatch('energy.surplus_threshold_w', v, 0);
					}}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			{#each OPTIONAL_WATTS as f (f.path)}
				<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
					<span class="flex flex-wrap items-center justify-between gap-1">
						<span class="font-medium text-base-content/85">{f.label}</span>
						<FieldTierBadge path={f.path} />
					</span>
					<input
						type="number"
						min={f.min}
						max={f.max}
						step={f.step}
						placeholder={f.placeholder}
						value={controlStore.getEffective<number | null>(f.path, null) ?? ''}
						oninput={(e) => setOptionalFloat(f.path, e.currentTarget.value)}
						class="input input-bordered input-xs font-mono text-xs tabular-nums"
					/>
				</label>
			{/each}
		</div>
	</CollapsibleCard>

	<CollapsibleCard id="ctrl-energy-ups-policy" title="Execution-Locked UPS Battery Protection Policy">
		{#snippet headerActions()}
			{#if localHostLocks.length > 0}<LockBadge locks={localHostLocks} />{/if}
		{/snippet}

		<div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex flex-col gap-0.5">
					<span class="font-medium text-base-content/85">UPS Telemetry &amp; Protection</span>
					<FieldTierBadge path="energy.ups.enabled" />
				</div>
				<input
					type="checkbox"
					class="toggle toggle-primary toggle-xs"
					checked={upsEnabled}
					onchange={(e) => controlStore.setPatch('energy.ups.enabled', e.currentTarget.checked, false)}
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">UPS Provider</span>
					<FieldTierBadge path="energy.ups.provider" />
				</span>
				<select
					value={upsProvider}
					onchange={(e) => controlStore.setPatch('energy.ups.provider', e.currentTarget.value, 'auto')}
					class="select select-bordered select-xs font-mono text-xs"
				>
					<option value="auto">auto (NUT upsc, then upower)</option>
					<option value="nut">nut (Network UPS Tools)</option>
					<option value="upower">upower (USB HID device)</option>
				</select>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">UPS Target Device</span>
					<FieldTierBadge path="energy.ups.target" />
				</span>
				<input
					type="text"
					placeholder="ups@localhost (optional)"
					value={upsTarget}
					oninput={(e) => controlStore.setPatch('energy.ups.target', e.currentTarget.value.trim() || null, null)}
					class="input input-bordered input-xs font-mono text-xs"
				/>
			</label>

			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex flex-col gap-0.5">
					<span class="font-medium text-base-content/85">Auto-Unload Models on Battery</span>
					<FieldTierBadge path="energy.ups.unload_on_battery" />
				</div>
				<input
					type="checkbox"
					class="toggle toggle-warning toggle-xs"
					checked={unloadOnBattery}
					onchange={(e) => controlStore.setPatch('energy.ups.unload_on_battery', e.currentTarget.checked, true)}
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">On-Battery Debounce Grace (s)</span>
					<FieldTierBadge path="energy.ups.on_battery_grace_s" />
				</span>
				<input
					type="number"
					min="0"
					max="3600"
					step="1"
					value={graceS}
					oninput={(e) => {
						const v = Number(e.currentTarget.value);
						if (Number.isFinite(v) && v >= 0 && v <= 3600) controlStore.setPatch('energy.ups.on_battery_grace_s', Math.round(v), 8);
					}}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Immediate Unload Low Battery (%)</span>
					<FieldTierBadge path="energy.ups.low_battery_pct" />
				</span>
				<input
					type="number"
					min="0"
					max="100"
					step="1"
					value={lowBatteryPct}
					oninput={(e) => {
						const v = Number(e.currentTarget.value);
						if (Number.isFinite(v) && v >= 0 && v <= 100) controlStore.setPatch('energy.ups.low_battery_pct', v, 20);
					}}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5 sm:col-span-2 lg:col-span-3">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Minimum Charge Before Resuming GPU Loads (%)</span>
					<FieldTierBadge path="energy.ups.resume_min_battery_pct" />
				</span>
				<input
					type="number"
					min="0"
					max="100"
					step="1"
					placeholder="Optional (resume immediately on OL when empty)"
					value={resumeMinPct ?? ''}
					oninput={(e) => setOptionalFloat('energy.ups.resume_min_battery_pct', e.currentTarget.value)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>
		</div>
	</CollapsibleCard>
</div>
