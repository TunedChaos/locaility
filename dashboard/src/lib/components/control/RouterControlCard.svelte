<!-- dashboard/src/lib/components/control/RouterControlCard.svelte -->
<script lang="ts">
	import FieldTierBadge from '$lib/components/control/FieldTierBadge.svelte';
	import TagListField from '$lib/components/control/TagListField.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { DEFAULT_TRUSTED_HF_ORGS } from '$lib/utils/scorecard_helpers';

	const routerEnabled = $derived(Boolean(controlStore.getEffective('router.enabled', true)));
	const optimizationProfile = $derived(
		controlStore.getEffective<string>('router.optimization_profile', 'balanced')
	);
	const costProfile = $derived(controlStore.getEffective<string>('router.cost_profile', 'balanced'));
	const autoEcoOnBattery = $derived(
		Boolean(controlStore.getEffective('router.auto_eco_on_battery', true))
	);
	const autoStepUpOnRetry = $derived(
		Boolean(controlStore.getEffective('router.auto_step_up_on_retry', true))
	);
	const autoProbeIdle = $derived(
		Boolean(controlStore.getEffective('router.auto_probe_idle', true))
	);
	const defaultUrgency = $derived(
		controlStore.getEffective<string>('router.default_urgency', 'normal')
	);
	const interactiveMaxLatencyS = $derived(
		controlStore.getEffective<number>('router.interactive_max_latency_s', 45.0)
	);
	const cloudBypassEnabled = $derived(Boolean(controlStore.getEffective('router.cloud_bypass_enabled', true)));
	const proxyBypassAction = $derived(controlStore.getEffective<string>('router.proxy_cloud_bypass_action', 'headers_only'));
	const explorationMaxTier = $derived(controlStore.getEffective<string>('router.exploration_max_tier', 'medium'));
	const explorationBudgetRatio = $derived(controlStore.getEffective<number>('router.exploration_budget_ratio', 0.1));
	const minBypassSamples = $derived(controlStore.getEffective<number>('router.min_bypass_samples', 5));
	const priorStrength = $derived(controlStore.getEffective<number>('router.prior_strength', 5.0));
	const maxEffectiveSamples = $derived(controlStore.getEffective<number>('router.max_effective_samples', 100.0));
	const ewmaAlpha = $derived(controlStore.getEffective<number>('router.ewma_alpha', 0.2));
	const minMatureSamples = $derived(controlStore.getEffective<number>('router.min_mature_samples', 10.0));
	const defaultKwhUsd = $derived(controlStore.getEffective<number>('router.default_kwh_usd', 0.16));
	const allowVerifiedDowntier = $derived(
		Boolean(controlStore.getEffective('router.allow_verified_downtier', true))
	);
	const preferMinimalSufficient = $derived(
		Boolean(controlStore.getEffective('router.prefer_minimal_sufficient', true))
	);
	const maxDowntierQualityDrop = $derived(
		controlStore.getEffective<number>('router.max_downtier_quality_drop', 0.02)
	);
	const requirePinnedRevision = $derived(Boolean(controlStore.getEffective('router.discovery.require_pinned_revision', true)));
	const inspectGgufTemplates = $derived(Boolean(controlStore.getEffective('router.discovery.inspect_gguf_templates', true)));
	const strictStageGgufHeader = $derived(Boolean(controlStore.getEffective('router.discovery.strict_stage_gguf_header', false)));

	function setNumeric(path: string, raw: string, fallback: number, integer = true): void {
		const trimmed = raw.trim();
		const parsed = Number(trimmed);
		if (!trimmed || !Number.isFinite(parsed)) return;
		controlStore.setPatch(path, integer ? Math.round(parsed) : parsed, fallback);
	}
</script>

<CollapsibleCard id="ctrl-gw-router" title="Probabilistic Bandit Router &amp; Supply-Chain Trust">
		<div class="grid grid-cols-1 gap-3 md:grid-cols-2 lg:grid-cols-3">
			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex flex-col gap-0.5">
					<span class="font-medium text-base-content/85">Router Enabled</span>
					<FieldTierBadge path="router.enabled" />
				</div>
				<input
					type="checkbox"
					data-testid="router-enabled-toggle"
					class="toggle toggle-primary toggle-xs"
					checked={routerEnabled}
					onchange={(e) => controlStore.setPatch('router.enabled', e.currentTarget.checked, true)}
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85 [overflow-wrap:anywhere]">Optimization Profile</span>
					<FieldTierBadge path="router.optimization_profile" />
				</span>
				<select
					data-testid="router-optimization-profile"
					value={optimizationProfile}
					onchange={(e) =>
						controlStore.setPatch('router.optimization_profile', e.currentTarget.value, 'balanced')}
					class="select select-bordered select-xs font-mono text-xs"
				>
					<option value="balanced">balanced (quality + cost + latency)</option>
					<option value="accuracy">accuracy (strict LCB + no downtier)</option>
					<option value="speed">speed (2.75x latency + warm preference)</option>
					<option value="cost">cost (minimal-sufficient + $-first)</option>
					<option value="eco">eco (watt-penalized + low power)</option>
				</select>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Cost Profile</span>
					<FieldTierBadge path="router.cost_profile" />
				</span>
				<select
					data-testid="router-cost-profile"
					value={costProfile}
					onchange={(e) => controlStore.setPatch('router.cost_profile', e.currentTarget.value, 'balanced')}
					class="select select-bordered select-xs font-mono text-xs"
				>
					<option value="cheapest">cheapest (minimize $/token)</option>
					<option value="balanced">balanced (cost + latency)</option>
					<option value="fastest">fastest (minimize latency)</option>
				</select>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Default 4-Tier Urgency</span>
					<FieldTierBadge path="router.default_urgency" />
				</span>
				<select
					data-testid="router-default-urgency"
					value={defaultUrgency}
					onchange={(e) =>
						controlStore.setPatch('router.default_urgency', e.currentTarget.value, 'normal')}
					class="select select-bordered select-xs font-mono text-xs"
				>
					<option value="interactive">interactive (2.5x latency weight + SLA cap)</option>
					<option value="normal">normal (1.0x balanced latency weight)</option>
					<option value="background">background (0.05x latency weight, unlocks NVMe/CPU)</option>
				</select>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Interactive SLA Cap (s)</span>
					<FieldTierBadge path="router.interactive_max_latency_s" />
				</span>
				<input
					type="number"
					data-testid="router-interactive-sla"
					min="1"
					step="1"
					value={interactiveMaxLatencyS}
					oninput={(e) =>
						setNumeric('router.interactive_max_latency_s', e.currentTarget.value, 45.0, false)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex flex-col gap-0.5">
					<span class="font-medium text-base-content/85">Cloud Bypass Enabled</span>
					<FieldTierBadge path="router.cloud_bypass_enabled" />
				</div>
				<input
					type="checkbox"
					class="toggle toggle-primary toggle-xs"
					checked={cloudBypassEnabled}
					onchange={(e) => controlStore.setPatch('router.cloud_bypass_enabled', e.currentTarget.checked, true)}
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Proxy Bypass Action</span>
					<FieldTierBadge path="router.proxy_cloud_bypass_action" />
				</span>
				<select
					value={proxyBypassAction}
					onchange={(e) => controlStore.setPatch('router.proxy_cloud_bypass_action', e.currentTarget.value, 'headers_only')}
					class="select select-bordered select-xs font-mono text-xs"
				>
					<option value="headers_only">headers_only (annotate, still serve)</option>
					<option value="reject">reject (503 on bypass)</option>
				</select>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Exploration Max Tier</span>
					<FieldTierBadge path="router.exploration_max_tier" />
				</span>
				<select
					value={explorationMaxTier}
					onchange={(e) => controlStore.setPatch('router.exploration_max_tier', e.currentTarget.value, 'medium')}
					class="select select-bordered select-xs font-mono text-xs"
				>
					<option value="small">small</option>
					<option value="medium">medium</option>
					<option value="large">large</option>
				</select>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Exploration Budget Ratio</span>
					<FieldTierBadge path="router.exploration_budget_ratio" />
				</span>
				<input
					type="number"
					min="0"
					max="1"
					step="0.01"
					value={explorationBudgetRatio}
					oninput={(e) => setNumeric('router.exploration_budget_ratio', e.currentTarget.value, 0.1, false)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Min Bypass Samples</span>
					<FieldTierBadge path="router.min_bypass_samples" />
				</span>
				<input
					type="number"
					min="1"
					step="1"
					value={minBypassSamples}
					oninput={(e) => setNumeric('router.min_bypass_samples', e.currentTarget.value, 5, true)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Prior Strength</span>
					<FieldTierBadge path="router.prior_strength" />
				</span>
				<input
					type="number"
					min="1"
					step="0.5"
					value={priorStrength}
					oninput={(e) => setNumeric('router.prior_strength', e.currentTarget.value, 5.0, false)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Max Effective Samples</span>
					<FieldTierBadge path="router.max_effective_samples" />
				</span>
				<input
					type="number"
					min="2"
					step="1"
					value={maxEffectiveSamples}
					oninput={(e) => setNumeric('router.max_effective_samples', e.currentTarget.value, 100.0, true)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Telemetry EWMA Alpha</span>
					<FieldTierBadge path="router.ewma_alpha" />
				</span>
				<input
					type="number"
					min="0.01"
					max="1"
					step="0.01"
					value={ewmaAlpha}
					oninput={(e) => setNumeric('router.ewma_alpha', e.currentTarget.value, 0.2, false)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Min Mature Samples</span>
					<FieldTierBadge path="router.min_mature_samples" />
				</span>
				<input
					type="number"
					min="5"
					max="100"
					step="1"
					value={minMatureSamples}
					oninput={(e) => setNumeric('router.min_mature_samples', e.currentTarget.value, 10.0, false)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Default $/kWh</span>
					<FieldTierBadge path="router.default_kwh_usd" />
				</span>
				<input
					type="number"
					min="0"
					step="0.01"
					value={defaultKwhUsd}
					oninput={(e) => setNumeric('router.default_kwh_usd', e.currentTarget.value, 0.16, false)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex min-w-0 flex-col gap-0.5">
					<span class="font-medium text-base-content/85 [overflow-wrap:anywhere]">Verified Down-Tiering</span>
					<FieldTierBadge path="router.allow_verified_downtier" />
				</div>
				<input
					type="checkbox"
					data-testid="router-allow-downtier-toggle"
					class="toggle toggle-primary toggle-xs"
					checked={allowVerifiedDowntier}
					onchange={(e) =>
						controlStore.setPatch('router.allow_verified_downtier', e.currentTarget.checked, true)}
				/>
			</label>

			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex min-w-0 flex-col gap-0.5">
					<span class="font-medium text-base-content/85 [overflow-wrap:anywhere]">Prefer Minimal-Sufficient</span>
					<FieldTierBadge path="router.prefer_minimal_sufficient" />
				</div>
				<input
					type="checkbox"
					data-testid="router-prefer-minimal-toggle"
					class="toggle toggle-primary toggle-xs"
					checked={preferMinimalSufficient}
					onchange={(e) =>
						controlStore.setPatch('router.prefer_minimal_sufficient', e.currentTarget.checked, true)}
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85 [overflow-wrap:anywhere]">Max Down-Tier Quality Drop</span>
					<FieldTierBadge path="router.max_downtier_quality_drop" />
				</span>
				<input
					type="number"
					min="0"
					max="0.25"
					step="0.01"
					value={maxDowntierQualityDrop}
					oninput={(e) =>
						setNumeric('router.max_downtier_quality_drop', e.currentTarget.value, 0.02, false)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex min-w-0 flex-col gap-0.5">
					<span class="font-medium text-base-content/85 [overflow-wrap:anywhere]">Auto-Eco on UPS Battery</span>
					<FieldTierBadge path="router.auto_eco_on_battery" />
				</div>
				<input
					type="checkbox"
					data-testid="router-auto-eco-toggle"
					class="toggle toggle-primary toggle-xs"
					checked={autoEcoOnBattery}
					onchange={(e) =>
						controlStore.setPatch('router.auto_eco_on_battery', e.currentTarget.checked, true)}
				/>
			</label>

			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex min-w-0 flex-col gap-0.5">
					<span class="font-medium text-base-content/85 [overflow-wrap:anywhere]">1-Tier Step-Up on Retry</span>
					<FieldTierBadge path="router.auto_step_up_on_retry" />
				</div>
				<input
					type="checkbox"
					data-testid="router-step-up-toggle"
					class="toggle toggle-primary toggle-xs"
					checked={autoStepUpOnRetry}
					onchange={(e) =>
						controlStore.setPatch('router.auto_step_up_on_retry', e.currentTarget.checked, true)}
				/>
			</label>

			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex min-w-0 flex-col gap-0.5">
					<span class="font-medium text-base-content/85 [overflow-wrap:anywhere]">Idle Auto-Probe (Quiet-Hours Boost)</span>
					<FieldTierBadge path="router.auto_probe_idle" />
				</div>
				<input
					type="checkbox"
					data-testid="router-auto-probe-toggle"
					class="toggle toggle-primary toggle-xs"
					checked={autoProbeIdle}
					onchange={(e) =>
						controlStore.setPatch('router.auto_probe_idle', e.currentTarget.checked, true)}
				/>
			</label>
		</div>

		<div class="mt-3 grid grid-cols-1 gap-2.5 sm:grid-cols-3">
			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex flex-col gap-0.5">
					<span class="font-medium text-base-content/85">Require Pinned Revision</span>
					<FieldTierBadge path="router.discovery.require_pinned_revision" />
				</div>
				<input
					type="checkbox"
					class="toggle toggle-primary toggle-xs"
					checked={requirePinnedRevision}
					onchange={(e) => controlStore.setPatch('router.discovery.require_pinned_revision', e.currentTarget.checked, true)}
				/>
			</label>

			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex flex-col gap-0.5">
					<span class="font-medium text-base-content/85">Inspect GGUF Templates</span>
					<FieldTierBadge path="router.discovery.inspect_gguf_templates" />
				</div>
				<input
					type="checkbox"
					class="toggle toggle-primary toggle-xs"
					checked={inspectGgufTemplates}
					onchange={(e) => controlStore.setPatch('router.discovery.inspect_gguf_templates', e.currentTarget.checked, true)}
				/>
			</label>

			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex flex-col gap-0.5">
					<span class="font-medium text-base-content/85">Strict Stage GGUF Header</span>
					<FieldTierBadge path="router.discovery.strict_stage_gguf_header" />
				</div>
				<input
					type="checkbox"
					class="toggle toggle-warning toggle-xs"
					checked={strictStageGgufHeader}
					onchange={(e) => controlStore.setPatch('router.discovery.strict_stage_gguf_header', e.currentTarget.checked, false)}
				/>
			</label>
		</div>

		<div class="mt-3 grid grid-cols-1 gap-3 lg:grid-cols-2">
			<TagListField
				path="router.discovery.trusted_hf_orgs"
				label="Trusted HF Orgs (router.discovery.trusted_hf_orgs)"
				placeholder="Qwen, meta-llama"
				addLabel="Add Org"
				emptyText="No trusted orgs configured"
				fallback={[...DEFAULT_TRUSTED_HF_ORGS]}
				resetLabel="Reset to 23 Vetted Orgs"
			/>
			<TagListField
				path="router.discovery.allowed_mirror_hosts"
				label="Allowed Mirror Hosts (router.discovery.allowed_mirror_hosts)"
				placeholder="mirror.internal, hf-mirror.example.com"
				addLabel="Add Host"
				emptyText="Official upstreams only (default)"
			/>
		</div>
	</CollapsibleCard>
