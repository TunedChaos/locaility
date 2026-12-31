<!-- dashboard/src/lib/components/energy/UpsStatusCard.svelte -->
<script lang="ts">
	import { resolve } from '$app/paths';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { gatewayStore } from '$lib/stores/gateway.svelte';
	import { fmtDurationS, fmtFixed } from '$lib/utils/format';

	const ups = $derived(gatewayStore.energy?.ups ?? null);
	const upsCfg = $derived(gatewayStore.energy?.config?.ups ?? null);
	const reading = $derived(ups?.reading ?? null);
	const enabled = $derived(Boolean(ups?.enabled ?? upsCfg?.enabled));
	const powerState = $derived(reading?.state || 'UNKNOWN');
	const onBattery = $derived(Boolean(ups?.on_battery_active || powerState === 'OB'));
</script>

<CollapsibleCard id="ups-status" title="USB HID UPS Telemetry & Protection" class="h-full">
	{#snippet headerActions()}
		<a
			href="{resolve('/control')}?tab=energy#ctrl-energy-ups-policy"
			data-testid="configure-ups-policy-link"
			class="btn btn-ghost btn-xs text-xs text-info no-underline"
		>
			UPS Policy
		</a>
		{#if enabled}
			<span
				class="pill badge badge-sm font-mono text-[11px] font-semibold {onBattery
					? 'border-error/50 bg-error/15 text-error'
					: powerState === 'OL'
						? 'border-success/45 bg-success/15 text-success'
						: 'border-base-300 bg-base-200 text-base-content/70'}"
			>
				{powerState}
			</span>
		{:else}
			<span class="badge badge-ghost badge-sm font-mono text-[11px] text-base-content/55">
				disabled
			</span>
		{/if}
	{/snippet}

	{#if !gatewayStore.energy}
		<span class="text-xs text-base-content/55">loading</span>
	{:else if !enabled}
		<div class="flex flex-col gap-2 text-xs text-base-content/70">
			<p class="m-0">
				USB HID UPS monitoring is currently disabled. Enable NUT or UPower integration to
				track true wall wattage and automatically unload heavy local models during utility
				power outages.
			</p>
			<div class="rounded-md border border-base-300 bg-base-100/80 px-3 py-2 font-mono text-[11px] text-info">
				locaility energy ups
			</div>
		</div>
	{:else}
		<div class="flex min-w-0 flex-col gap-3">
			{#if ups?.block_reason}
				<div
					class="min-w-0 rounded-md border border-error/50 bg-error/15 px-3 py-2 text-xs font-medium text-error [overflow-wrap:anywhere]"
					role="alert"
				>
					UPS Protection Active: {ups.block_reason}
				</div>
			{/if}

			<div class="grid grid-cols-2 gap-2.5 sm:grid-cols-3">
				<div class="min-w-0 rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
					<div
						class="font-mono text-base font-semibold tabular-nums [overflow-wrap:anywhere] {onBattery
							? 'text-error'
							: 'text-success'}"
					>
						{powerState}{reading?.low_battery ? ' (LOW)' : ''}
					</div>
					<div class="text-[11px] text-base-content/60">line state</div>
				</div>

				<div class="min-w-0 rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
					<div class="font-mono text-base font-semibold tabular-nums">
						{reading?.battery_pct != null ? `${Math.round(reading.battery_pct)}%` : '-'}
					</div>
					<div class="text-[11px] text-base-content/60">battery charge</div>
				</div>

				<div class="min-w-0 rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
					<div class="font-mono text-base font-semibold tabular-nums">
						{reading?.load_pct != null ? `${Math.round(reading.load_pct)}%` : '-'}
					</div>
					<div class="text-[11px] text-base-content/60">UPS load</div>
				</div>

				<div class="min-w-0 rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
					<div class="font-mono text-base font-semibold tabular-nums">
						{fmtDurationS(reading?.runtime_s)}
					</div>
					<div class="text-[11px] text-base-content/60">runtime remaining</div>
				</div>

				<div class="min-w-0 rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
					<div class="font-mono text-base font-semibold text-accent tabular-nums">
						{fmtFixed(reading?.wall_w, 0, ' W')}
					</div>
					<div class="text-[11px] text-base-content/60">net host wall draw</div>
				</div>

				<div class="min-w-0 rounded-lg border border-base-300/70 bg-base-100/75 px-3 py-2">
					<div class="font-mono text-xs font-semibold [overflow-wrap:anywhere]">
						{reading?.provider || upsCfg?.provider || 'auto'}{reading?.target
							? ` (${reading.target})`
							: ''}
					</div>
					<div class="text-[11px] text-base-content/60">UPS provider</div>
				</div>
			</div>

			{#if upsCfg}
				<div class="flex flex-wrap items-center gap-2 text-[11px] text-base-content/60">
					<span>
						unload on battery: {upsCfg.unload_on_battery ? 'enabled' : 'disabled'}
					</span>
					<span>|</span>
					<span>grace: {upsCfg.on_battery_grace_s}s</span>
					<span>|</span>
					<span>low battery cutoff: {upsCfg.low_battery_pct}%</span>
				</div>
			{/if}
		</div>
	{/if}
</CollapsibleCard>
