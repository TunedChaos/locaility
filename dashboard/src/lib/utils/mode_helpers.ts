// dashboard/src/lib/utils/mode_helpers.ts
import {
	formatTierBadge,
	normalizeExecutionTier,
	type ExecutionTierId
} from './view_helpers.ts';

export { formatTierBadge, normalizeExecutionTier, type ExecutionTierId };

export type UrgencyKind = 'interactive' | 'normal' | 'background';

const GENERIC_RUNTIME_IDS = new Set(['llamacpp', 'llama.cpp', 'static']);

export function isSpecializedRuntime(rt?: string | null): boolean {
	const trimmed = typeof rt === 'string' ? rt.trim() : '';
	if (!trimmed) return false;
	return !GENERIC_RUNTIME_IDS.has(trimmed.toLowerCase());
}

export function formatRuntimeLabel(rt?: string | null): string | null {
	if (!isSpecializedRuntime(rt)) return null;
	return (rt ?? '').trim().toLowerCase();
}

export function formatUrgencyBadge(
	raw?: string | null
): { urgency: UrgencyKind; label: UrgencyKind; classes: string } | null {
	const key = typeof raw === 'string' ? raw.trim().toLowerCase() : '';
	if (key === 'interactive') {
		return {
			urgency: 'interactive',
			label: 'interactive',
			classes: 'urg-interactive border-warning/45 bg-warning/15 text-warning'
		};
	}
	if (key === 'background') {
		return {
			urgency: 'background',
			label: 'background',
			classes: 'urg-background border-info/40 bg-info/15 text-info'
		};
	}
	if (key === 'normal') {
		return {
			urgency: 'normal',
			label: 'normal',
			classes: 'urg-normal border-base-300 bg-base-200 text-base-content/75'
		};
	}
	return null;
}

function collectModes(list?: readonly string[] | null): ExecutionTierId[] {
	const modes: ExecutionTierId[] = [];
	const seen = new Set<ExecutionTierId>();
	for (const raw of list ?? []) {
		if (typeof raw !== 'string') continue;
		const trimmed = raw.trim();
		if (!trimmed) continue;
		const normalized = normalizeExecutionTier(trimmed);
		if (seen.has(normalized)) continue;
		seen.add(normalized);
		modes.push(normalized);
	}
	return modes;
}

export function resolveQueueModelModes(
	entry?: {
		execution_modes?: readonly string[] | null;
		eligible_modes?: readonly string[] | null;
		runtime?: string | null;
	} | null
): { modes: ExecutionTierId[]; muted: boolean; runtime: string | null } {
	const runtime = formatRuntimeLabel(entry?.runtime);
	const executionModes = collectModes(entry?.execution_modes);
	if (executionModes.length > 0) {
		return { modes: executionModes, muted: false, runtime };
	}
	const eligibleModes = collectModes(entry?.eligible_modes);
	if (eligibleModes.length > 0) {
		return { modes: eligibleModes, muted: true, runtime };
	}
	return { modes: [], muted: false, runtime };
}
