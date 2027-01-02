<!-- dashboard/src/lib/components/control/NodesDiscoveryCard.svelte -->
<script lang="ts">
	import FieldTierBadge from '$lib/components/control/FieldTierBadge.svelte';
	import TagListField from '$lib/components/control/TagListField.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { validateEnvVarName } from '$lib/utils/control_helpers';

	let envError = $state<string | null>(null);

	const discMode = $derived(controlStore.getEffective<string>('discovery.mode', 'static'));
	const discFile = $derived(controlStore.getEffective<string>('discovery.file', ''));
	const discEnvVar = $derived(controlStore.getEffective<string>('discovery.env_var', ''));
	const discRefresh = $derived(controlStore.getEffective<number>('discovery.refresh_s', 0));
	const healthInterval = $derived(controlStore.getEffective<number>('gateway.node_health_interval_s', 5));
	const healthTimeout = $derived(controlStore.getEffective<number>('gateway.node_health_timeout_s', 3));
	const failThreshold = $derived(controlStore.getEffective<number>('gateway.node_failure_threshold', 3));
	const lanEnabled = $derived(controlStore.getEffective<boolean>('gateway.lan.enabled', false));
	const lanAdvertise = $derived(controlStore.getEffective<boolean>('gateway.lan.advertise', false));
	const lanPort = $derived(controlStore.getEffective<number>('gateway.lan.port', 18769));
	const lanDisplayName = $derived(controlStore.getEffective<string>('gateway.lan.display_name', ''));
	const lanAdvertiseHost = $derived(controlStore.getEffective<string>('gateway.lan.advertise_host', ''));

	function handleDiscoveryEnv(raw: string): void {
		const trimmed = raw.trim();
		const check = validateEnvVarName(trimmed);
		envError = check.error;
		if (check.ok) controlStore.setPatch('discovery.env_var', trimmed || null, null);
	}
</script>

<CollapsibleCard id="ctrl-nodes-discovery" title="Coordinator Discovery &amp; Health Polling">
	<div class="grid grid-cols-1 gap-3 text-xs sm:grid-cols-2 lg:grid-cols-4">
		<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
			<span class="flex flex-wrap items-center justify-between gap-1">
				<span class="font-medium text-base-content/85">Discovery Mode</span>
				<FieldTierBadge path="discovery.mode" />
			</span>
			<select
				value={discMode}
				onchange={(e) => controlStore.setPatch('discovery.mode', e.currentTarget.value, 'static')}
				class="select select-bordered select-xs font-mono text-xs"
			>
				<option value="static">static (config.json nodes only)</option>
				<option value="file">file (JSON node registry file)</option>
				<option value="env">env (JSON from environment variable)</option>
			</select>
		</label>

		<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
			<span class="flex flex-wrap items-center justify-between gap-1">
				<span class="font-medium text-base-content/85">Discovery File</span>
				<FieldTierBadge path="discovery.file" />
			</span>
			<input
				type="text"
				placeholder="nodes.json"
				value={discFile}
				oninput={(e) => controlStore.setPatch('discovery.file', e.currentTarget.value.trim() || null, null)}
				class="input input-bordered input-xs font-mono text-xs"
			/>
		</label>

		<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
			<span class="flex flex-wrap items-center justify-between gap-1">
				<span class="font-medium text-base-content/85">Discovery Env Var</span>
				<FieldTierBadge path="discovery.env_var" />
			</span>
			<input
				type="text"
				placeholder="LOCAILITY_DISCOVERY_NODES"
				value={discEnvVar}
				oninput={(e) => handleDiscoveryEnv(e.currentTarget.value)}
				class="input input-bordered input-xs font-mono text-xs"
			/>
			{#if envError}<span class="text-[11px] text-error">{envError}</span>{/if}
		</label>

		<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
			<span class="flex flex-wrap items-center justify-between gap-1">
				<span class="font-medium text-base-content/85">Refresh Interval (s)</span>
				<FieldTierBadge path="discovery.refresh_s" />
			</span>
			<input
				type="number"
				min="0"
				step="1"
				value={discRefresh}
				oninput={(e) => {
					const v = Number(e.currentTarget.value);
					if (Number.isFinite(v)) controlStore.setPatch('discovery.refresh_s', v, 0);
				}}
				class="input input-bordered input-xs font-mono text-xs tabular-nums"
			/>
		</label>

		<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
			<span class="flex flex-wrap items-center justify-between gap-1">
				<span class="font-medium text-base-content/85">Health Poll Interval (s)</span>
				<FieldTierBadge path="gateway.node_health_interval_s" />
			</span>
			<input
				type="number"
				min="0"
				step="0.5"
				value={healthInterval}
				oninput={(e) => {
					const v = Number(e.currentTarget.value);
					if (Number.isFinite(v)) controlStore.setPatch('gateway.node_health_interval_s', v, 5);
				}}
				class="input input-bordered input-xs font-mono text-xs tabular-nums"
			/>
		</label>

		<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
			<span class="flex flex-wrap items-center justify-between gap-1">
				<span class="font-medium text-base-content/85">Health Probe Timeout (s)</span>
				<FieldTierBadge path="gateway.node_health_timeout_s" />
			</span>
			<input
				type="number"
				min="0.5"
				step="0.5"
				value={healthTimeout}
				oninput={(e) => {
					const v = Number(e.currentTarget.value);
					if (Number.isFinite(v)) controlStore.setPatch('gateway.node_health_timeout_s', v, 3);
				}}
				class="input input-bordered input-xs font-mono text-xs tabular-nums"
			/>
		</label>

		<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5 sm:col-span-2">
			<span class="flex flex-wrap items-center justify-between gap-1">
				<span class="font-medium text-base-content/85">Consecutive Failures Before Down</span>
				<FieldTierBadge path="gateway.node_failure_threshold" />
			</span>
			<input
				type="number"
				min="1"
				step="1"
				value={failThreshold}
				oninput={(e) => {
					const v = Number(e.currentTarget.value);
					if (Number.isFinite(v) && v >= 1)
						controlStore.setPatch('gateway.node_failure_threshold', Math.round(v), 3);
				}}
				class="input input-bordered input-xs font-mono text-xs tabular-nums"
			/>
		</label>
	</div>

	<div class="mt-3">
		<TagListField
			path="discovery.seeds"
			label="Discovery Seed URLs (discovery.seeds)"
			placeholder="https://worker-a.lan:18770, https://worker-b.lan:18770"
			addLabel="Add Seed"
			emptyText="No seed URLs configured"
		/>
	</div>

	<div class="mt-4 border-t border-base-300 pt-3">
		<div class="mb-2 text-xs font-semibold text-base-content/85">
			Opt-In LAN Coordinator Listener &amp; mDNS Advertisement (_locaility._tcp.local.)
		</div>
		<div class="grid min-w-0 grid-cols-1 gap-3 text-xs sm:grid-cols-2 lg:grid-cols-5">
			<label class="flex min-w-0 items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5 [overflow-wrap:anywhere]">
				<span class="min-w-0 font-medium text-base-content/85">Encrypted LAN Listener</span>
				<input
					type="checkbox"
					class="toggle toggle-primary toggle-xs"
					checked={lanEnabled}
					onchange={(e) => controlStore.setPatch('gateway.lan.enabled', e.currentTarget.checked, false)}
				/>
			</label>

			<label class="flex min-w-0 items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5 [overflow-wrap:anywhere]">
				<span class="min-w-0 font-medium text-base-content/85">mDNS Advertise</span>
				<input
					type="checkbox"
					class="toggle toggle-primary toggle-xs"
					checked={lanAdvertise}
					onchange={(e) => controlStore.setPatch('gateway.lan.advertise', e.currentTarget.checked, false)}
				/>
			</label>

			<label class="flex min-w-0 flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="font-medium text-base-content/85">LAN TCP Port</span>
				<input
					type="number"
					min="1"
					max="65535"
					value={lanPort}
					oninput={(e) => {
						const v = Number(e.currentTarget.value);
						if (Number.isFinite(v) && v >= 1 && v <= 65535)
							controlStore.setPatch('gateway.lan.port', Math.round(v), 18769);
					}}
					class="input input-bordered input-xs min-w-0 font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex min-w-0 flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="font-medium text-base-content/85">Display Name</span>
				<input
					type="text"
					placeholder="studio-coordinator"
					value={lanDisplayName}
					oninput={(e) =>
						controlStore.setPatch('gateway.lan.display_name', e.currentTarget.value.trim() || null, null)}
					class="input input-bordered input-xs min-w-0 font-mono text-xs"
				/>
			</label>

			<label class="flex min-w-0 flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="font-medium text-base-content/85">SRV Target Host</span>
				<input
					type="text"
					placeholder="coordinator.example.local"
					value={lanAdvertiseHost}
					oninput={(e) =>
						controlStore.setPatch('gateway.lan.advertise_host', e.currentTarget.value.trim() || null, null)}
					class="input input-bordered input-xs min-w-0 font-mono text-xs"
				/>
			</label>
		</div>
	</div>
</CollapsibleCard>
