// dashboard/src/lib/utils/control_helpers.ts
import type {
	ConfigUpdateResponse,
	ControlStatePayload,
	ExecutionLock,
	MutabilityTier,
	PreferenceItem
} from '../types/control.ts';
import { classifyConfigPath } from './format.ts';
import { locksForTargetConfigPath } from './control_multinode.ts';

export * from './control_multinode.ts';

export type DraftPatch = Record<string, unknown>;
export type DraftSetup = Record<string, string>;
export type DraftPrefs = Record<string, string>;
export type ControlDrawerTab = 'diff' | 'staged' | 'backups';

export interface DirtySummary {
	dirtyPaths: string[];
	dirtyCount: number;
	tierCounts: {
		hotReload: number;
		executionLocked: number;
		restartRequired: number;
	};
	activeBlockingLocks: ExecutionLock[];
}

export function getConfigValue(
	root: Record<string, unknown> | null | undefined,
	path: string
): unknown {
	if (!root || !path) return undefined;
	let cur: unknown = root;
	for (const seg of path.split('.')) {
		if (cur === null || typeof cur !== 'object') return undefined;
		cur = (cur as Record<string, unknown>)[seg];
	}
	return cur;
}

export function valuesEqual(a: unknown, b: unknown): boolean {
	if (a === b) return true;
	if (a === null || b === null || typeof a !== 'object' || typeof b !== 'object') return false;
	try {
		return JSON.stringify(a) === JSON.stringify(b);
	} catch {
		return false;
	}
}

export function effectiveConfigValue<T>(
	serverState: ControlStatePayload | null,
	draftPatch: DraftPatch,
	path: string,
	fallback: T
): T {
	if (Object.prototype.hasOwnProperty.call(draftPatch, path)) {
		const draftVal = draftPatch[path];
		return (draftVal === undefined ? fallback : draftVal) as T;
	}
	const serverVal = getConfigValue(serverState?.config, path);
	if (serverVal === undefined || serverVal === null) return fallback;
	return serverVal as T;
}

export function updateDraftPatch(
	serverState: ControlStatePayload | null,
	draft: DraftPatch,
	path: string,
	val: unknown,
	fallback?: unknown
): DraftPatch {
	const next = { ...draft };
	const base = getConfigValue(serverState?.config, path);
	const matchesServer = base !== undefined && valuesEqual(base, val);
	const matchesFallbackWhenUnset =
		base === undefined && fallback !== undefined && valuesEqual(fallback, val);
	if (val === undefined || matchesServer || matchesFallbackWhenUnset) {
		delete next[path];
	} else {
		next[path] = val;
	}
	return next;
}

export function updateDraftSetup(
	serverState: ControlStatePayload | null,
	draft: DraftSetup,
	id: string,
	val: string
): DraftSetup {
	const next = { ...draft };
	const opt = serverState?.setup_options?.find((o) => o.id === id);
	const current = opt?.current;
	const currentStr = current !== null && current !== undefined ? String(current) : '';
	if (opt && (val === currentStr || (current === null && val === ''))) {
		delete next[id];
	} else {
		next[id] = val;
	}
	return next;
}

const PREF_ON_ALIASES = new Set(['on', 'true', '1', 'yes', 'y', 'enabled']);
const PREF_OFF_ALIASES = new Set(['off', 'false', '0', 'no', 'n', 'disabled']);

export function prefChoiceLabel(
	pref: PreferenceItem | null | undefined,
	choice: string
): string {
	const match = pref?.choice_options?.find((opt) => opt.value === choice);
	return match?.label?.trim() ? match.label : choice;
}

export function prefChoiceSummary(
	pref: PreferenceItem | null | undefined,
	choice: string
): string {
	const match = pref?.choice_options?.find((opt) => opt.value === choice);
	return match?.summary?.trim() ? match.summary : '';
}

export function uniquePrefChoices(pref: PreferenceItem | null | undefined): string[] {
	const seenChoice = new Set<string>();
	const seenLabel = new Set<string>();
	const out: string[] = [];
	for (const raw of pref?.choices ?? []) {
		const choice = String(raw ?? '').trim();
		if (!choice || seenChoice.has(choice)) continue;
		const labelKey = prefChoiceLabel(pref, choice).trim().toLowerCase();
		if (labelKey && seenLabel.has(labelKey)) continue;
		seenChoice.add(choice);
		if (labelKey) seenLabel.add(labelKey);
		out.push(choice);
	}
	return out;
}

export function normalizePrefChoice(
	pref: PreferenceItem | null | undefined,
	choice: string | null | undefined
): string {
	const rawStr = String(choice ?? '');
	if (!pref || pref.kind !== 'enum') return rawStr;
	const lower = rawStr.trim().toLowerCase();
	if (!lower) return '';
	const canonical = uniquePrefChoices(pref);
	const exact = canonical.find((c) => c.toLowerCase() === lower);
	if (exact) return exact;
	if (canonical.includes('on') && PREF_ON_ALIASES.has(lower)) return 'on';
	if (canonical.includes('off') && PREF_OFF_ALIASES.has(lower)) return 'off';
	const rawLabel = prefChoiceLabel(pref, lower).trim().toLowerCase();
	if (rawLabel && rawLabel !== lower) {
		const byLabel = canonical.find(
			(c) => prefChoiceLabel(pref, c).trim().toLowerCase() === rawLabel
		);
		if (byLabel) return byLabel;
	}
	return rawStr.trim();
}

export function effectivePrefString(
	pref: PreferenceItem | null | undefined,
	draftPrefs: DraftPrefs
): string {
	if (!pref) return '';
	if (Object.prototype.hasOwnProperty.call(draftPrefs, pref.id)) {
		return normalizePrefChoice(pref, draftPrefs[pref.id]);
	}
	if (pref.value !== null && pref.value !== undefined) {
		return normalizePrefChoice(pref, String(pref.value));
	}
	return normalizePrefChoice(pref, pref.default ?? '');
}

export function prefStatusExplanation(status: string): string {
	if (status === 'answered') return 'You chose this setting yourself.';
	if (status === 'defaulted') {
		return 'LocAIlity applied a safe default automatically; you can change or confirm it anytime.';
	}
	return 'You have not chosen this setting yet.';
}

export function updateDraftPref(
	serverState: ControlStatePayload | null,
	draft: DraftPrefs,
	id: string,
	val: string
): DraftPrefs {
	const next = { ...draft };
	const pref = serverState?.preferences?.find((p) => p.id === id);
	const cleanVal = String(val ?? '');
	const trimmed = cleanVal.trim();
	const normalizedClean = normalizePrefChoice(pref, cleanVal);
	const matchesAnsweredValue =
		pref !== undefined &&
		pref.status === 'answered' &&
		trimmed !== '' &&
		(normalizePrefChoice(pref, String(pref.value)) === normalizedClean ||
			(pref.kind === 'number' &&
				Number.isFinite(Number(trimmed)) &&
				Number(pref.value) === Number(trimmed)));

	if (matchesAnsweredValue) {
		delete next[id];
	} else {
		next[id] = normalizedClean;
	}
	return next;
}

export type ConflictStageTarget =
	| { kind: 'restore'; backupName: string }
	| { kind: 'config' }
	| { kind: 'none' };

export function resolveConflictStageTarget(
	conflictRestoreName: string | null | undefined,
	dirtyCount: number
): ConflictStageTarget {
	const backupName = (conflictRestoreName ?? '').trim();
	if (backupName) {
		return { kind: 'restore', backupName };
	}
	if (dirtyCount > 0) {
		return { kind: 'config' };
	}
	return { kind: 'none' };
}

export function buildConfigDelta(
	draftPatch: DraftPatch,
	draftSetup: DraftSetup,
	draftPrefs: DraftPrefs,
	extra: Record<string, unknown> = {}
): Record<string, unknown> {
	const body: Record<string, unknown> = { ...extra };
	if (Object.keys(draftPatch).length > 0) body.patch = draftPatch;
	if (Object.keys(draftSetup).length > 0) body.setup_set = draftSetup;
	if (Object.keys(draftPrefs).length > 0) body.preferences_set = draftPrefs;
	return body;
}

export function resolvePathTier(
	serverState: ControlStatePayload | null,
	path: string
): MutabilityTier {
	const fromServer = serverState?.field_tiers?.[path];
	if (fromServer) return fromServer;
	return classifyConfigPath(path).tier;
}

export function computeDirtySummary(
	serverState: ControlStatePayload | null,
	draftPatch: DraftPatch,
	draftSetup: DraftSetup,
	draftPrefs: DraftPrefs,
	activeLocks: readonly ExecutionLock[] = [],
	targetNode = 'local'
): DirtySummary {
	const paths = new Set<string>();
	for (const key of Object.keys(draftPatch)) {
		paths.add(key);
	}
	for (const id of Object.keys(draftSetup)) {
		const opt = serverState?.setup_options?.find((o) => o.id === id);
		paths.add(opt?.path ?? id);
	}
	for (const id of Object.keys(draftPrefs)) {
		const pref = serverState?.preferences?.find((p) => p.id === id);
		paths.add(pref?.path ?? `preferences.${id}`);
	}
	const dirtyPaths = Array.from(paths);

	const tierCounts = { hotReload: 0, executionLocked: 0, restartRequired: 0 };
	const seenLocks = new Set<string>();
	const activeBlockingLocks: ExecutionLock[] = [];

	for (const path of dirtyPaths) {
		const tier = resolvePathTier(serverState, path);
		if (tier === 'hot_reload') tierCounts.hotReload += 1;
		else if (tier === 'restart_required') tierCounts.restartRequired += 1;
		else tierCounts.executionLocked += 1;

		for (const lock of locksForTargetConfigPath(targetNode, path, activeLocks)) {
			const key = `${lock.scope}:${lock.target ?? ''}`;
			if (!seenLocks.has(key)) {
				seenLocks.add(key);
				activeBlockingLocks.push(lock);
			}
		}
	}

	return {
		dirtyPaths,
		dirtyCount: dirtyPaths.length,
		tierCounts,
		activeBlockingLocks
	};
}

export interface ApplyOutcomeInput {
	ok: boolean;
	status: number;
	code?: string;
	message: string;
	data?: ConfigUpdateResponse | null;
	blockingLocks?: ExecutionLock[];
}

export type ApplyOutcome =
	| {
			kind: 'applied';
			clearDrafts: true;
			changeCount: number;
			restartNeeded: boolean;
			message: string;
	  }
	| {
			kind: 'staged';
			clearDrafts: true;
			changeCount: number;
			stagedId: string | null;
			message: string;
	  }
	| {
			kind: 'conflict';
			clearDrafts: false;
			conflictLocks: ExecutionLock[];
			message: string;
	  }
	| {
			kind: 'error';
			clearDrafts: false;
			retryable: boolean;
			message: string;
	  };

export function reconcileApplyOutcome(res: ApplyOutcomeInput): ApplyOutcome {
	if (res.ok && res.data) {
		const changeCount = res.data.changes?.length ?? 0;
		if (res.data.staged) {
			return {
				kind: 'staged',
				clearDrafts: true,
				changeCount,
				stagedId: res.data.staged.id ?? null,
				message: `Staged ${changeCount} change(s) to apply automatically once locks clear.`
			};
		}
		const restartNeeded = Boolean(res.data.restart_needed);
		return {
			kind: 'applied',
			clearDrafts: true,
			changeCount,
			restartNeeded,
			message: restartNeeded
				? `Applied ${changeCount} change(s). Gateway restart required to finish.`
				: `Applied ${changeCount} change(s) live.`
		};
	}
	if (res.status === 409 || res.code === 'execution_in_progress') {
		return {
			kind: 'conflict',
			clearDrafts: false,
			conflictLocks: res.blockingLocks ?? res.data?.blocking_locks ?? [],
			message:
				res.message ||
				'Execution lock acquired before apply completed. Stage these changes to apply automatically when idle.'
		};
	}
	return {
		kind: 'error',
		clearDrafts: false,
		retryable: res.status >= 500,
		message: res.message || 'Control request failed.'
	};
}

export function isHostForbiddenError(res: { status?: number; code?: string }): boolean {
	return res.status === 403 || res.code === 'control_host_forbidden';
}

export function parseTagList(input: string | null | undefined): string[] {
	if (!input) return [];
	const seen = new Set<string>();
	const out: string[] = [];
	for (const raw of input.split(/[,\n\r\t ]+/)) {
		const tag = raw.trim();
		if (!tag || seen.has(tag)) continue;
		seen.add(tag);
		out.push(tag);
	}
	return out;
}

const ENV_VAR_RE = /^[A-Z_][A-Z0-9_]*$/;
const WEBHOOK_ENV_RE = /^LOCAILITY_WEBHOOK_[A-Z0-9_]+$/;

export function validateEnvVarName(
	name: string | null | undefined
): { ok: boolean; error: string | null } {
	const trimmed = (name ?? '').trim();
	if (!trimmed) return { ok: true, error: null };
	if (!ENV_VAR_RE.test(trimmed)) {
		return {
			ok: false,
			error: 'Enter an uppercase environment variable name (A-Z, 0-9, _), never a raw secret token.'
		};
	}
	return { ok: true, error: null };
}

export function validateWebhookEnvName(
	name: string | null | undefined
): { ok: boolean; error: string | null } {
	const trimmed = (name ?? '').trim();
	if (!trimmed) return { ok: true, error: null };
	if (!trimmed.startsWith('LOCAILITY_WEBHOOK_')) {
		return {
			ok: false,
			error: 'Runtime webhook secret env vars must start with LOCAILITY_WEBHOOK_.'
		};
	}
	if (!WEBHOOK_ENV_RE.test(trimmed)) {
		return {
			ok: false,
			error: 'Use uppercase letters, digits, and underscores after LOCAILITY_WEBHOOK_.'
		};
	}
	return { ok: true, error: null };
}

export function formatBytes(bytes: number | null | undefined): string {
	const n = Number(bytes);
	if (!Number.isFinite(n) || n < 0) return '-';
	if (n < 1024) return `${Math.round(n)} B`;
	if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
	return `${(n / (1024 * 1024)).toFixed(1)} MiB`;
}

export function formatBackupTimestamp(epochSec: number | null | undefined): string {
	const n = Number(epochSec);
	if (!Number.isFinite(n) || n <= 0) return '-';
	return new Date(n * 1000).toISOString().replace('T', ' ').replace(/\.\d+Z$/, ' UTC');
}

export function formatJsonCompact(val: unknown): string {
	if (val === undefined) return 'unset';
	try {
		return JSON.stringify(val);
	} catch {
		return String(val);
	}
}

export function latestRecentOutcomeId(
	recent: ReadonlyArray<{ id?: string | null }> | null | undefined
): string | null {
	if (!Array.isArray(recent) || recent.length === 0) return null;
	const last = recent[recent.length - 1];
	return typeof last?.id === 'string' && last.id ? last.id : null;
}

export function computeConfiguredModelsSignature(
	hostModels: ReadonlyArray<string> | null | undefined,
	queueModels: Record<string, unknown> | null | undefined,
	recentOutcomeId: string | null | undefined
): string {
	const set = new Set<string>();
	if (Array.isArray(hostModels)) {
		for (const m of hostModels) {
			if (typeof m === 'string' && m.trim()) set.add(m.trim());
		}
	}
	if (queueModels && typeof queueModels === 'object') {
		for (const m of Object.keys(queueModels)) {
			if (m.trim()) set.add(m.trim());
		}
	}
	const sorted = [...set].sort().join('|');
	return `${sorted}::${recentOutcomeId ?? ''}`;
}
