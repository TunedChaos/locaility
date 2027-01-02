<!-- dashboard/src/lib/components/control/GatewaySecurityPanel.svelte -->
<script lang="ts">
	import FieldTierBadge from '$lib/components/control/FieldTierBadge.svelte';
	import RouterControlCard from '$lib/components/control/RouterControlCard.svelte';
	import TagListField from '$lib/components/control/TagListField.svelte';
	import CollapsibleCard from '$lib/components/shell/CollapsibleCard.svelte';
	import { controlStore } from '$lib/stores/control.svelte';
	import { getConfigValue, validateEnvVarName } from '$lib/utils/control_helpers';

	let envVarError = $state<string | null>(null);
	let qsAuthEnvError = $state<string | null>(null);

	const TUNABLE_NUMBERS: ReadonlyArray<{
		path: string;
		label: string;
		fallback: number;
		min: number;
		hint: string;
	}> = [
		{ path: 'gateway.idle_timeout_s', label: 'Idle Auto-Unload (s)', fallback: 900, min: 0, hint: '0 keeps loaded forever' },
		{ path: 'gateway.idle_check_interval_s', label: 'Idle Reaper Interval (s)', fallback: 30, min: 1, hint: 'Slot reaper cadence' },
		{ path: 'gateway.queue_timeout_s', label: 'Queue Wait Timeout (s)', fallback: 600, min: 1, hint: 'Max time queued before 504' },
		{ path: 'gateway.max_queue', label: 'Max Queued Requests', fallback: 64, min: 1, hint: 'Global FIFO queue ceiling' },
		{ path: 'gateway.load_timeout_s', label: 'Gateway Load Timeout (s)', fallback: 900, min: 1, hint: 'Max cold-load wait' },
		{ path: 'gateway.task_fix_round_cap', label: 'Task Fix-Round Cap', fallback: 5, min: 1, hint: 'Local rounds before escalate' },
		{ path: 'gateway.task_hold_expiry_s', label: 'Task Hold Expiry (s)', fallback: 7200, min: 1, hint: 'Idle hold safety release' },
		{ path: 'gateway.task_crash_grace_s', label: 'Task Crash Grace (s)', fallback: 300, min: 1, hint: 'Local PID exit grace' },
		{ path: 'gateway.task_heartbeat_expiry_s', label: 'Remote Heartbeat Expiry (s)', fallback: 600, min: 1, hint: 'Remote hold lease TTL' },
		{ path: 'gateway.task_queue_grace_s', label: 'Task Queue Grace (s)', fallback: 300, min: 1, hint: 'FIFO reservation window' },
		{ path: 'rules.max_send_backs', label: 'Max Cloud Send-Backs', fallback: 3, min: 0, hint: '0 disables cloud send-backs' }
	];

	const LOOP_GUARD_NUMBERS: ReadonlyArray<{
		path: string;
		label: string;
		fallback: number;
		min: number;
		max?: number;
		step: string;
		integer: boolean;
		hint: string;
	}> = [
		{ path: 'gateway.loop_guard.min_tokens_before_check', label: 'Min Tokens Before Check', fallback: 128, min: 16, step: '1', integer: true, hint: 'Warm-up tokens before scan' },
		{ path: 'gateway.loop_guard.reasoning_repeat_threshold', label: 'Reasoning Repeat Threshold', fallback: 4, min: 2, step: '1', integer: true, hint: 'Repeated think cycles to abort' },
		{ path: 'gateway.loop_guard.content_repeat_threshold', label: 'Answer/Tool Repeat Threshold', fallback: 6, min: 3, step: '1', integer: true, hint: 'Repeated answer or tool cycles' },
		{ path: 'gateway.loop_guard.reasoning_starvation_ratio', label: 'Reasoning Starvation Ratio', fallback: 0.85, min: 0.5, max: 0.99, step: '0.05', integer: false, hint: 'Max think share when 0 answer' },
		{ path: 'gateway.loop_guard.post_ttft_stall_timeout_s', label: 'Post-TTFT Stall Timeout (s)', fallback: 120, min: 0, step: '5', integer: false, hint: '0 disables inter-token stall abort' }
	];

	const loopGuardEnabled = $derived(
		Boolean(controlStore.getEffective('gateway.loop_guard.enabled', true))
	);

	const secretGuard = $derived(controlStore.getEffective<string>('gateway.secret_guard', 'redact'));
	const sanitizeThoughts = $derived(
		Boolean(controlStore.getEffective('gateway.sanitize_thought_signatures', true))
	);
	const defaultLiveContent = $derived.by(() => {
		const host = String(controlStore.getEffective<string>('gateway.host', '127.0.0.1')).trim();
		return host === '127.0.0.1' || host === '::1' || host === 'localhost';
	});
	const liveContent = $derived(
		Boolean(controlStore.getEffective('dashboard.live_content', defaultLiveContent))
	);
	const liveMaxLines = $derived(
		controlStore.getEffective<number>('dashboard.live_max_lines', 500)
	);
	const forwardAuth = $derived(
		Boolean(controlStore.getEffective('gateway.forward_auth', false))
	);
	const cloudInUsd = $derived(controlStore.getEffective<number>('gateway.cloud_input_usd_per_1m', 3.0));
	const cloudOutUsd = $derived(controlStore.getEffective<number>('gateway.cloud_output_usd_per_1m', 15.0));

	const lbMode = $derived(controlStore.getEffective<string>('gateway.load_balancing.mode', 'adaptive'));
	const resourcePreset = $derived(controlStore.getEffective<string>('resources.preset', 'shared'));
	const persistFallback = $derived.by(() => {
		const legacy = getConfigValue(controlStore.serverState?.config, 'gateway.persist_queued_prompts');
		return typeof legacy === 'boolean' ? legacy : true;
	});
	const persistQueued = $derived(
		Boolean(controlStore.getEffective('queue_store.persist_queued_prompts', persistFallback))
	);
	const queueBackend = $derived(controlStore.getEffective<string>('queue_store.backend', 'sqlite'));
	const queueUrl = $derived(controlStore.getEffective<string>('queue_store.url', ''));
	const queueAuthEnv = $derived(controlStore.getEffective<string>('queue_store.auth_token_env', ''));

	const bindHost = $derived(controlStore.getEffective<string>('gateway.host', '127.0.0.1'));
	const bindPort = $derived(controlStore.getEffective<number>('gateway.port', 18765));
	const adminTokenEnv = $derived(
		controlStore.getEffective<string>('gateway.admin_token_env', 'LOCAILITY_ADMIN_TOKEN')
	);
	const allowInsecureLan = $derived(
		Boolean(controlStore.getEffective('gateway.allow_insecure_lan', false))
	);

	function setNumeric(path: string, raw: string, fallback: number, integer = true): void {
		const trimmed = raw.trim();
		if (!trimmed) return;
		const parsed = Number(trimmed);
		if (!Number.isFinite(parsed)) return;
		controlStore.setPatch(path, integer ? Math.round(parsed) : parsed, fallback);
	}

	function handleAdminEnvInput(raw: string): void {
		const trimmed = raw.trim();
		const check = validateEnvVarName(trimmed);
		envVarError = check.error;
		if (check.ok && trimmed) {
			controlStore.setPatch('gateway.admin_token_env', trimmed, 'LOCAILITY_ADMIN_TOKEN');
		}
	}

	function handleQueueAuthEnvInput(raw: string): void {
		const trimmed = raw.trim();
		const check = validateEnvVarName(trimmed);
		qsAuthEnvError = check.error;
		if (check.ok) controlStore.setPatch('queue_store.auth_token_env', trimmed || null, null);
	}
</script>

<div class="flex min-w-0 flex-col gap-4 text-xs">
	<RouterControlCard />

	<CollapsibleCard id="ctrl-gw-tunables" title="Queue, Task Holds &amp; Loop Tunables">
		<div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
			{#each TUNABLE_NUMBERS as field (field.path)}
				<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
					<span class="flex flex-wrap items-center justify-between gap-1">
						<span class="font-medium text-base-content/85">{field.label}</span>
						<FieldTierBadge path={field.path} />
					</span>
					<input
						type="number"
						min={field.min}
						step="1"
						value={controlStore.getEffective<number>(field.path, field.fallback)}
						oninput={(e) => setNumeric(field.path, e.currentTarget.value, field.fallback, true)}
						class="input input-bordered input-xs font-mono text-xs tabular-nums"
					/>
					<span class="font-mono text-[11px] text-base-content/55">{field.path} ({field.hint})</span>
				</label>
			{/each}
		</div>
	</CollapsibleCard>

	<CollapsibleCard id="ctrl-gw-loop-guard" title="Mid-Stream Loop &amp; Stall Watchdog">
		<div class="flex min-w-0 flex-col gap-3">
			<div class="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex min-w-0 flex-col gap-0.5 [overflow-wrap:anywhere]">
					<div class="flex flex-wrap items-center gap-1.5">
						<span class="font-medium text-base-content/85">Enable Mid-Stream Loop &amp; Stall Watchdog</span>
						<FieldTierBadge path="gateway.loop_guard.enabled" />
					</div>
					<span class="text-[11px] text-base-content/55">
						Aborts periodic reasoning/answer/tool-call loops, zero-answer think starvation, and post-TTFT stalls (<span class="font-mono text-base-content/75">X-LOCAILITY-Loop-Guard: off</span> bypasses per request).
					</span>
				</div>
				<input
					type="checkbox"
					data-testid="ctrl-loop-guard-enabled"
					class="toggle toggle-primary toggle-xs shrink-0"
					checked={loopGuardEnabled}
					onchange={(e) => controlStore.setPatch('gateway.loop_guard.enabled', e.currentTarget.checked, true)}
				/>
			</div>

			<div class="grid min-w-0 grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
				{#each LOOP_GUARD_NUMBERS as field (field.path)}
					<label class="flex min-w-0 flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5 [overflow-wrap:anywhere]">
						<span class="flex flex-wrap items-center justify-between gap-1">
							<span class="font-medium text-base-content/85">{field.label}</span>
							<FieldTierBadge path={field.path} />
						</span>
						<input
							type="number"
							min={field.min}
							max={field.max}
							step={field.step}
							value={controlStore.getEffective<number>(field.path, field.fallback)}
							oninput={(e) => setNumeric(field.path, e.currentTarget.value, field.fallback, field.integer)}
							class="input input-bordered input-xs font-mono text-xs tabular-nums"
						/>
						<span class="font-mono text-[11px] text-base-content/55">{field.path} ({field.hint})</span>
					</label>
				{/each}
			</div>
		</div>
	</CollapsibleCard>

	<div class="grid grid-cols-1 gap-4 lg:grid-cols-2">
		<CollapsibleCard id="ctrl-gw-privacy" title="Privacy &amp; Cloud ROI Baselines">
			<div class="flex flex-col gap-3">
				<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
					<span class="flex flex-wrap items-center justify-between gap-1">
						<span class="font-medium text-base-content/85">Outbound Secret Guard</span>
						<FieldTierBadge path="gateway.secret_guard" />
					</span>
					<select
						value={secretGuard}
						onchange={(e) => controlStore.setPatch('gateway.secret_guard', e.currentTarget.value, 'redact')}
						class="select select-bordered select-xs font-mono text-xs"
					>
						<option value="redact">redact (scrub from logs &amp; live stream)</option>
						<option value="block">block (reject request with 400)</option>
						<option value="off">off</option>
					</select>
				</label>

				<div class="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
					<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
						<div class="flex flex-col gap-0.5">
							<span class="font-medium text-base-content/85">Sanitize Thought Signatures</span>
							<FieldTierBadge path="gateway.sanitize_thought_signatures" />
						</div>
						<input type="checkbox" class="toggle toggle-primary toggle-xs" checked={sanitizeThoughts} onchange={(e) => controlStore.setPatch('gateway.sanitize_thought_signatures', e.currentTarget.checked, true)} />
					</label>

					<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
						<div class="flex flex-col gap-0.5">
							<span class="font-medium text-base-content/85">Dashboard Live Content</span>
							<FieldTierBadge path="dashboard.live_content" />
						</div>
						<input type="checkbox" class="toggle toggle-primary toggle-xs" checked={liveContent} onchange={(e) => controlStore.setPatch('dashboard.live_content', e.currentTarget.checked, defaultLiveContent)} />
					</label>

					<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
						<span class="flex flex-wrap items-center justify-between gap-1">
							<span class="font-medium text-base-content/85">Cloud Input ($/1M tok)</span>
							<FieldTierBadge path="gateway.cloud_input_usd_per_1m" />
						</span>
						<input type="number" min="0" step="0.01" value={cloudInUsd} oninput={(e) => setNumeric('gateway.cloud_input_usd_per_1m', e.currentTarget.value, 3.0, false)} class="input input-bordered input-xs font-mono text-xs tabular-nums" />
					</label>

					<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
						<span class="flex flex-wrap items-center justify-between gap-1">
							<span class="font-medium text-base-content/85">Cloud Output ($/1M tok)</span>
							<FieldTierBadge path="gateway.cloud_output_usd_per_1m" />
						</span>
						<input type="number" min="0" step="0.01" value={cloudOutUsd} oninput={(e) => setNumeric('gateway.cloud_output_usd_per_1m', e.currentTarget.value, 15.0, false)} class="input input-bordered input-xs font-mono text-xs tabular-nums" />
					</label>

					<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
						<div class="flex flex-col gap-0.5">
							<span class="font-medium text-base-content/85">Forward Upstream Auth</span>
							<FieldTierBadge path="gateway.forward_auth" />
						</div>
						<input type="checkbox" class="toggle toggle-primary toggle-xs" checked={forwardAuth} onchange={(e) => controlStore.setPatch('gateway.forward_auth', e.currentTarget.checked, false)} />
					</label>

					<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
						<span class="flex flex-wrap items-center justify-between gap-1">
							<span class="font-medium text-base-content/85">Live Buffer Max Lines</span>
							<FieldTierBadge path="dashboard.live_max_lines" />
						</span>
						<input type="number" min="20" max="20000" step="10" value={liveMaxLines} oninput={(e) => setNumeric('dashboard.live_max_lines', e.currentTarget.value, 500, true)} class="input input-bordered input-xs font-mono text-xs tabular-nums" />
					</label>
				</div>
			</div>
		</CollapsibleCard>

		<CollapsibleCard id="ctrl-gw-lb-reserves" title="Load Balancing, Reserves &amp; Queue Store">
			<div class="flex flex-col gap-3">
				<div class="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
					<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
						<span class="flex flex-wrap items-center justify-between gap-1">
							<span class="font-medium text-base-content/85">Load Balancing Mode</span>
							<FieldTierBadge path="gateway.load_balancing.mode" />
						</span>
						<select
							value={lbMode}
							onchange={(e) => controlStore.setPatch('gateway.load_balancing.mode', e.currentTarget.value, 'adaptive')}
							class="select select-bordered select-xs font-mono text-xs"
						>
							<option value="adaptive">adaptive (EWMA + KV-prefix affinity)</option>
							<option value="weighted">weighted (static share + priority)</option>
						</select>
					</label>

					<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
						<span class="flex flex-wrap items-center justify-between gap-1">
							<span class="font-medium text-base-content/85">Resource Reserve Preset</span>
							<FieldTierBadge path="resources.preset" />
						</span>
						<select
							value={resourcePreset}
							onchange={(e) => controlStore.setPatch('resources.preset', e.currentTarget.value, 'shared')}
							class="select select-bordered select-xs font-mono text-xs"
						>
							<option value="shared">shared (15% RAM/VRAM, 10% disk)</option>
							<option value="dedicated">dedicated (5% RAM/VRAM, 2% disk)</option>
							<option value="light">light (30% RAM/VRAM, 20% disk)</option>
							<option value="custom">custom (explicit reserve overrides)</option>
						</select>
					</label>

					<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
						<div class="flex flex-col gap-0.5">
							<span class="font-medium text-base-content/85">Persist Queued Prompts</span>
							<FieldTierBadge path="queue_store.persist_queued_prompts" />
						</div>
						<input type="checkbox" class="toggle toggle-primary toggle-xs" checked={persistQueued} onchange={(e) => controlStore.setPatch('queue_store.persist_queued_prompts', e.currentTarget.checked, persistFallback)} />
					</label>

					<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
						<span class="flex flex-wrap items-center justify-between gap-1">
							<span class="font-medium text-base-content/85">Queue Store Backend</span>
							<FieldTierBadge path="queue_store.backend" />
						</span>
						<select
							value={queueBackend}
							onchange={(e) => controlStore.setPatch('queue_store.backend', e.currentTarget.value, 'sqlite')}
							class="select select-bordered select-xs font-mono text-xs"
						>
							<option value="sqlite">sqlite (private 0600 WAL queue.db)</option>
							<option value="valkey">valkey (external valkey:// or valkeys://)</option>
							<option value="memory">memory (ephemeral)</option>
						</select>
					</label>
				</div>

				{#if queueBackend === 'valkey' || queueUrl}
					<div class="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
						<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
							<span class="font-medium text-base-content/85">Valkey URL (queue_store.url)</span>
							<input
								type="text"
								placeholder="valkeys://cache.internal:6379"
								value={queueUrl}
								oninput={(e) => controlStore.setPatch('queue_store.url', e.currentTarget.value.trim() || null, null)}
								class="input input-bordered input-xs font-mono text-xs"
							/>
						</label>
						<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
							<span class="font-medium text-base-content/85">Valkey Auth Env Var (auth_token_env)</span>
							<input
								type="text"
								placeholder="LOCAILITY_VALKEY_TOKEN"
								value={queueAuthEnv}
								oninput={(e) => handleQueueAuthEnvInput(e.currentTarget.value)}
								class="input input-bordered input-xs font-mono text-xs"
							/>
							{#if qsAuthEnvError}<span class="text-[11px] text-error">{qsAuthEnvError}</span>{/if}
						</label>
					</div>
				{/if}
			</div>
		</CollapsibleCard>
	</div>

	<CollapsibleCard id="ctrl-gw-security" title="Security, Bind Address &amp; Host Allowlists">
		<div class="grid grid-cols-1 gap-3 md:grid-cols-2 lg:grid-cols-4">
			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Bind Host</span>
					<FieldTierBadge path="gateway.host" />
				</span>
				<input
					type="text"
					value={bindHost}
					oninput={(e) => controlStore.setPatch('gateway.host', e.currentTarget.value.trim(), '127.0.0.1')}
					class="input input-bordered input-xs font-mono text-xs"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Bind Port</span>
					<FieldTierBadge path="gateway.port" />
				</span>
				<input
					type="number"
					min="1"
					max="65535"
					value={bindPort}
					oninput={(e) => setNumeric('gateway.port', e.currentTarget.value, 18765, true)}
					class="input input-bordered input-xs font-mono text-xs tabular-nums"
				/>
			</label>

			<label class="flex flex-col gap-1 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<span class="flex flex-wrap items-center justify-between gap-1">
					<span class="font-medium text-base-content/85">Admin Token Env Var</span>
					<FieldTierBadge path="gateway.admin_token_env" />
				</span>
				<input
					type="text"
					placeholder="LOCAILITY_ADMIN_TOKEN"
					value={adminTokenEnv}
					oninput={(e) => handleAdminEnvInput(e.currentTarget.value)}
					class="input input-bordered input-xs font-mono text-xs"
				/>
				{#if envVarError}
					<span class="text-[11px] text-error">{envVarError}</span>
				{:else}
					<span class="text-[11px] text-base-content/55">Env var name only, never a raw secret</span>
				{/if}
			</label>

			<label class="flex items-center justify-between gap-2 rounded-lg border border-base-300 bg-base-100 p-2.5">
				<div class="flex flex-col gap-0.5">
					<span class="font-medium text-base-content/85">Allow Insecure LAN</span>
					<FieldTierBadge path="gateway.allow_insecure_lan" />
					<span class="text-[11px] text-base-content/55">Unauthenticated non-loopback bind</span>
				</div>
				<input
					type="checkbox"
					class="toggle toggle-warning toggle-xs"
					checked={allowInsecureLan}
					onchange={(e) => controlStore.setPatch('gateway.allow_insecure_lan', e.currentTarget.checked, false)}
				/>
			</label>
		</div>

		<div class="mt-3 grid grid-cols-1 gap-3 md:grid-cols-2">
			<TagListField
				path="gateway.allowed_hosts"
				label="Allowed Host Headers (gateway.allowed_hosts)"
				placeholder="coordinator.lan"
				addLabel="Add Host"
				emptyText="Loopback and bind host only (default)"
			/>
			<TagListField
				path="gateway.webhook_allowed_hosts"
				label="Webhook Allowed Hosts (gateway.webhook_allowed_hosts)"
				placeholder="hooks.internal, *.alerts.lan"
				addLabel="Add Target"
				emptyText="Loopback webhook targets only (default)"
			/>
		</div>
	</CollapsibleCard>
</div>
