// dashboard/src/lib/utils/format.ts
import type { ExecutionLock, LockScope, MutabilityTier } from '../types/control';

export const ALL_HISTORY_RANGES = ['1m', '5m', '15m', '30m', '1h', '24h', '7d', '30d'] as const;
export const ALL_ENERGY_RANGES = ['today', '24h', '7d', '30d'] as const;

export function fmtNum(v: number | null | undefined): string {
	if (v === null || v === undefined || !Number.isFinite(v)) return '-';
	const a = Math.abs(v);
	if (a >= 1e6) return (v / 1e6).toFixed(1) + 'M';
	if (a >= 1e3) return (v / 1e3).toFixed(1) + 'k';
	return (Math.round(v * 10) / 10).toString();
}

export function fmtUsd(v: number | null | undefined, digits = 4): string {
	if (v === null || v === undefined || !Number.isFinite(v)) return '-';
	return '$' + Number(v).toFixed(digits);
}

export function fmtFixed(v: number | null | undefined, digits = 1, unit = ''): string {
	if (v === null || v === undefined || !Number.isFinite(v)) return '-';
	return Number(v).toFixed(digits) + unit;
}

export function fmtDurationS(seconds: number | null | undefined): string {
	if (seconds === null || seconds === undefined || !Number.isFinite(seconds)) return '-';
	const s = Math.max(0, Math.floor(seconds));
	if (s < 60) return `${s}s`;
	if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
	return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
}

export function fmtWaitMs(ms: number | null | undefined): string {
	if (ms === null || ms === undefined || !Number.isFinite(ms)) return '-';
	if (ms < 1000) return `${Math.round(ms)}ms`;
	return `${(Math.round(ms / 100) / 10).toFixed(1)}s`;
}

export function fmtClockTime(epochSec: number | null | undefined, range?: string): string {
	if (epochSec === null || epochSec === undefined || !Number.isFinite(epochSec)) return '-';
	const d = new Date(epochSec * 1000);
	const p = (n: number) => String(n).padStart(2, '0');
	if (range === '7d' || range === '30d') return `${d.getMonth() + 1}/${d.getDate()}`;
	if (range === '24h') return `${p(d.getHours())}:${p(d.getMinutes())}`;
	return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

export function fmtKwh(v: number | null | undefined): string {
	if (v === null || v === undefined || !Number.isFinite(v)) return '-';
	return `${Number(v).toFixed(3)} kWh`;
}

export function cleanVersion(ver: string | null | undefined): string {
	if (typeof ver !== 'string') return '';
	return ver.trim().replace(/^v/i, '');
}

export function nodeSort(a: string, b: string): number {
	if (a === b) return 0;
	if (a === 'local') return -1;
	if (b === 'local') return 1;
	return a.localeCompare(b);
}

export function guardVisibleRanges(
	allRanges: readonly string[],
	currentVisible: readonly string[],
	toggleRange: string,
	checked: boolean,
	activeRange: string
): { visibleRanges: string[]; activeRange: string; blocked: boolean } {
	const next = allRanges.filter((r) => (r === toggleRange ? checked : currentVisible.includes(r)));
	if (next.length === 0) {
		return {
			visibleRanges: [...currentVisible],
			activeRange,
			blocked: true
		};
	}
	const nextActive = next.includes(activeRange) ? activeRange : next[next.length - 1];
	return {
		visibleRanges: next,
		activeRange: nextActive,
		blocked: false
	};
}

const HOT_RELOAD_PREFIXES = [
	'preferences',
	'setup',
	'model_profiles',
	'models_cleanup',
	'rules',
	'dashboard',
	'webhooks',
	'bench',
	'discovery',
	'router',
	'gateway.router',
	'gateway.load_balancing',
	'gateway.allowed_hosts',
	'gateway.webhook_allowed_hosts'
];

const HOT_RELOAD_EXACT = new Set([
	'profile_posture',
	'gateway.idle_timeout_s',
	'gateway.idle_check_interval_s',
	'gateway.secret_guard',
	'gateway.sanitize_thought_signatures',
	'gateway.cloud_input_usd_per_1m',
	'gateway.cloud_output_usd_per_1m',
	'gateway.queue_timeout_s',
	'gateway.max_queue',
	'gateway.load_timeout_s',
	'gateway.forward_auth',
	'gateway.task_hold_expiry_s',
	'gateway.task_crash_grace_s',
	'gateway.task_heartbeat_expiry_s',
	'gateway.task_queue_grace_s',
	'gateway.task_fix_round_cap',
	'gateway.node_health_interval_s',
	'gateway.node_health_timeout_s',
	'gateway.node_failure_threshold',
	'energy.enabled',
	'energy.cost_per_kwh',
	'energy.currency',
	'energy.interval_s',
	'energy.retention_days',
	'energy.surplus_threshold_w',
	'energy.idle_baseline_w',
	'energy.cpu_estimate',
	'energy.cpu_tdp_w',
	'energy.prefer_surplus_windows',
	'energy.surplus_max_wait_s',
	'energy.ups.nominal_watts',
	'energy.ups.tare_w'
]);

const RESTART_REQUIRED_PREFIXES = ['slots', 'gpus', 'layout'];

const RESTART_REQUIRED_EXACT = new Set([
	'gateway.host',
	'gateway.port',
	'gateway.admin_token_env',
	'gateway.allow_insecure_lan',
	'gateway.event_socket',
	'gateway.coordinator_event_url',
	'backend_port',
	'queue_store.backend',
	'queue_store.persist_queued_prompts'
]);

const LOCAL_HOST_PREFIXES = [
	'server_args',
	'tensor_split',
	'resources',
	'storage_pools',
	'energy.ups',
	'pools',
	'defaults'
];

const LOCAL_HOST_EXACT = new Set([
	'server_bin',
	'threads',
	'runtime',
	'no_gpu_pinning',
	'nice',
	'load_timeout',
	'start_timeout',
	'busy_timeout',
	'default_model'
]);

const MODEL_SPEC_FIELDS = new Set([
	'source',
	'url',
	'allow_plaintext',
	'allow_disk_offload',
	'api_model',
	'memory_gib',
	'size_gib',
	'context',
	'preset',
	'args',
	'run',
	'pip',
	'python',
	'roles',
	'tags',
	'capabilities',
	'tier',
	'params_b',
	'pick',
	'device',
	'tensor_parallel_size',
	'pipeline_parallel_size',
	'distributed_executor_backend',
	'distributed',
	'load_delay_ms',
	'fail_load',
	'pin',
	'max_replicas',
	'replica_policy',
	'profile',
	'execution_mode',
	'runtime',
	'server_bin',
	'vram_need_gib',
	'ram_need_gib',
	'active_params_b',
	'storage_pool'
]);

const NODE_SPEC_FIELDS = new Set([
	'url',
	'token_env',
	'timeout_s',
	'node_id',
	'signing_key_env',
	'allow_plaintext',
	'ca_cert',
	'tls_server_name',
	'enabled',
	'tags',
	'weight',
	'priority',
	'ssh_target',
	'ssh_port',
	'service_scope',
	'source'
]);

function matchesPrefixOrExact(path: string, prefix: string): boolean {
	return path === prefix || (path.length > prefix.length && path.startsWith(prefix + '.'));
}

function extractNamedTarget(rest: string, knownFields: Set<string>): string | null {
	if (!rest) return null;
	for (let i = 0; i < rest.length; i += 1) {
		if (rest[i] !== '.') continue;
		const candidate = rest.slice(0, i);
		const tail = rest.slice(i + 1);
		const nextSeg = tail.split('.')[0] || '';
		if (candidate && knownFields.has(nextSeg)) {
			return candidate;
		}
	}
	return rest;
}

export function classifyConfigPath(dottedPath: string): {
	tier: MutabilityTier;
	scopes: LockScope[];
} {
	const path = dottedPath.trim();
	if (
		!path ||
		path.startsWith('.') ||
		path.endsWith('.') ||
		path.split('.').some((s) => !s || s === '.' || s === '..')
	) {
		return { tier: 'execution_locked', scopes: [{ scope: 'global' }] };
	}
	if (
		HOT_RELOAD_EXACT.has(path) ||
		HOT_RELOAD_PREFIXES.some((p) => matchesPrefixOrExact(path, p))
	) {
		return { tier: 'hot_reload', scopes: [] };
	}
	if (
		RESTART_REQUIRED_EXACT.has(path) ||
		RESTART_REQUIRED_PREFIXES.some((p) => matchesPrefixOrExact(path, p))
	) {
		return { tier: 'restart_required', scopes: [{ scope: 'global' }] };
	}
	if (path.startsWith('nodes.')) {
		const target = extractNamedTarget(path.slice('nodes.'.length), NODE_SPEC_FIELDS);
		if (target) {
			return { tier: 'execution_locked', scopes: [{ scope: 'node', target }] };
		}
		return { tier: 'execution_locked', scopes: [{ scope: 'global' }] };
	}
	if (path.startsWith('models.')) {
		const target = extractNamedTarget(path.slice('models.'.length), MODEL_SPEC_FIELDS);
		if (target) {
			return { tier: 'execution_locked', scopes: [{ scope: 'model', target }] };
		}
		return { tier: 'execution_locked', scopes: [{ scope: 'global' }] };
	}
	if (
		LOCAL_HOST_EXACT.has(path) ||
		LOCAL_HOST_PREFIXES.some((p) => matchesPrefixOrExact(path, p))
	) {
		return { tier: 'execution_locked', scopes: [{ scope: 'local_host' }] };
	}
	return { tier: 'execution_locked', scopes: [{ scope: 'global' }] };
}

function scopeMatchesLock(scope: LockScope, lock: ExecutionLock): boolean {
	switch (scope.scope) {
		case 'global':
			return lock.scope === 'global';
		case 'local_host':
			return lock.scope === 'local_host';
		case 'slot':
			return lock.scope === 'slot' && lock.target === scope.target;
		case 'node':
			if (scope.target === 'local') {
				return (
					lock.scope === 'local_host' || (lock.scope === 'node' && lock.target === 'local')
				);
			}
			return lock.scope === 'node' && lock.target === scope.target;
		case 'model':
			return lock.scope === 'model' && lock.target === scope.target;
	}
}

export function locksForConfigPath(
	dottedPath: string,
	activeLocks: readonly ExecutionLock[]
): ExecutionLock[] {
	const { scopes } = classifyConfigPath(dottedPath);
	if (scopes.length === 0 || activeLocks.length === 0) return [];
	return activeLocks.filter((lock) => scopes.some((s) => scopeMatchesLock(s, lock)));
}

export function stagedCancelPath(id: string): string {
	return `/admin/control/staged/${encodeURIComponent(id)}/cancel`;
}

export function resolveEffectiveLocks(
	controlLoaded: boolean,
	liveLocks: readonly ExecutionLock[],
	serverLocks?: readonly ExecutionLock[] | null
): readonly ExecutionLock[] {
	return controlLoaded ? liveLocks : (serverLocks ?? []);
}

export function effectiveQueuedCount(
	healthQueued?: number | null,
	upcomingLength?: number | null
): number {
	return Math.max(healthQueued ?? 0, upcomingLength ?? 0);
}

export function shouldSkipBackgroundAuxFetch(force: boolean, authRequired: boolean): boolean {
	return !force && authRequired;
}
