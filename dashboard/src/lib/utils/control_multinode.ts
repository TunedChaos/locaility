// dashboard/src/lib/utils/control_multinode.ts
import type {
	ConfigUpdateResponse,
	ControlStatePayload,
	ExecutionLock
} from '../types/control.ts';
import type { DraftPatch, DraftPrefs, DraftSetup } from './control_helpers.ts';
import { classifyConfigPath, locksForConfigPath } from './format.ts';
import type { ControlTabId } from './nav_catalog.ts';

export interface DeviceDraftBucket {
	draftPatch: DraftPatch;
	draftSetup: DraftSetup;
	draftPrefs: DraftPrefs;
	diffPreview: ConfigUpdateResponse | null;
	blockingLocks: ExecutionLock[];
	conflictLocks: ExecutionLock[];
	conflictRestoreName: string | null;
}

export interface ControlApiPaths {
	state: string;
	config: string;
	restore: string;
	models: string;
	system: string;
	serviceRestart: string | null;
}

export function emptyDeviceDraftBucket(): DeviceDraftBucket {
	return {
		draftPatch: {},
		draftSetup: {},
		draftPrefs: {},
		diffPreview: null,
		blockingLocks: [],
		conflictLocks: [],
		conflictRestoreName: null
	};
}

export function getOrInitDeviceDraftBucket(
	buckets: Record<string, DeviceDraftBucket>,
	target: string
): DeviceDraftBucket {
	const key = target.trim() || 'local';
	const existing = buckets[key];
	return existing ? existing : emptyDeviceDraftBucket();
}

export function setDeviceDraftBucket(
	buckets: Record<string, DeviceDraftBucket>,
	target: string,
	next: DeviceDraftBucket
): Record<string, DeviceDraftBucket> {
	const key = target.trim() || 'local';
	return {
		...buckets,
		[key]: next
	};
}

export function locksForTargetConfigPath(
	targetNode: string,
	path: string,
	activeLocks: readonly ExecutionLock[]
): ExecutionLock[] {
	const base = locksForConfigPath(path, activeLocks);
	if (!targetNode || targetNode === 'local') {
		return base;
	}
	const { tier } = classifyConfigPath(path);
	if (tier === 'hot_reload') {
		return base;
	}
	const seen = new Set<string>(base.map((l) => `${l.scope}:${l.target ?? ''}`));
	const out = [...base];
	for (const lock of activeLocks) {
		const matchesRemote =
			(lock.scope === 'node' && lock.target === targetNode) ||
			lock.scope === 'local_host' ||
			lock.scope === 'global';
		if (matchesRemote) {
			const key = `${lock.scope}:${lock.target ?? ''}`;
			if (!seen.has(key)) {
				seen.add(key);
				out.push(lock);
			}
		}
	}
	return out;
}

export function filterControlItemsForTarget<T extends { target_node?: string | null }>(
	items: readonly T[] | null | undefined,
	targetNode: string
): T[] {
	if (!Array.isArray(items) || items.length === 0) return [];
	const want = targetNode.trim() || 'local';
	return items.filter((item) => {
		const itemTarget = (item.target_node ?? '').trim() || 'local';
		return itemTarget === want;
	});
}

export function isNodesLoadedForTargetResolution(host: unknown): boolean {
	return host !== null && host !== undefined;
}

export function dirtyCountForDeviceBucket(
	serverState: ControlStatePayload | null | undefined,
	bucket: DeviceDraftBucket | undefined
): number {
	if (!bucket) return 0;
	const paths = new Set<string>();
	for (const key of Object.keys(bucket.draftPatch)) {
		paths.add(key);
	}
	for (const id of Object.keys(bucket.draftSetup)) {
		const opt = serverState?.setup_options?.find((o) => o.id === id);
		paths.add(opt?.path ?? id);
	}
	for (const id of Object.keys(bucket.draftPrefs)) {
		const pref = serverState?.preferences?.find((p) => p.id === id);
		paths.add(pref?.path ?? `preferences.${id}`);
	}
	return paths.size;
}

export function dirtyCountsByTarget(
	statesByTarget: Record<string, ControlStatePayload | undefined>,
	buckets: Record<string, DeviceDraftBucket>,
	activeTargets?: readonly string[]
): Record<string, number> {
	const allowed =
		Array.isArray(activeTargets) && activeTargets.length > 0 ? new Set(activeTargets) : null;
	const out: Record<string, number> = {};
	for (const [target, bucket] of Object.entries(buckets)) {
		if (allowed && !allowed.has(target)) continue;
		const count = dirtyCountForDeviceBucket(statesByTarget[target] ?? null, bucket);
		if (count > 0) {
			out[target] = count;
		}
	}
	return out;
}

export function controlApiPathsForTarget(targetNode: string): ControlApiPaths {
	const norm = targetNode.trim();
	if (!norm || norm === 'local') {
		return {
			state: '/admin/control/state',
			config: '/admin/control/config',
			restore: '/admin/control/backups/restore',
			models: '/admin/control/models',
			system: '/admin/control/system',
			serviceRestart: null
		};
	}
	const enc = encodeURIComponent(norm);
	return {
		state: `/admin/nodes/${enc}/control/state`,
		config: `/admin/nodes/${enc}/control/config`,
		restore: `/admin/nodes/${enc}/control/backups/restore`,
		models: `/admin/nodes/${enc}/control/models`,
		system: `/admin/nodes/${enc}/control/system`,
		serviceRestart: `/admin/nodes/${enc}/control/service/restart`
	};
}

export function resolveTargetNodeFromUrl(
	search: string,
	knownRemoteNodes: readonly string[],
	nodesLoaded = true
): { targetNode: string; unknownRequested: string | null } {
	if (!search) {
		return { targetNode: 'local', unknownRequested: null };
	}
	const q = search.startsWith('?') ? search.slice(1) : search;
	const params = new URLSearchParams(q);
	const rawNode = (params.get('node') ?? '').trim();
	if (!rawNode || rawNode === 'local') {
		return { targetNode: 'local', unknownRequested: null };
	}
	if (knownRemoteNodes.includes(rawNode)) {
		return { targetNode: rawNode, unknownRequested: null };
	}
	if (!nodesLoaded) {
		return { targetNode: rawNode, unknownRequested: null };
	}
	return { targetNode: 'local', unknownRequested: rawNode };
}

export function isCoordinatorOnlyTab(tab: ControlTabId): boolean {
	return tab === 'preferences' || tab === 'gateway';
}

export function adaptTabForTargetSwitch(
	currentTab: ControlTabId,
	prevTarget: string,
	nextTarget: string,
	explicitUrlTab: boolean
): ControlTabId {
	if (
		prevTarget === 'local' &&
		nextTarget !== 'local' &&
		!explicitUrlTab &&
		isCoordinatorOnlyTab(currentTab)
	) {
		return 'models';
	}
	return currentTab;
}

export function buildControlUrlSearch(tab: ControlTabId, targetNode: string): string {
	const params = new URLSearchParams();
	const normNode = targetNode.trim();
	if (normNode && normNode !== 'local') {
		params.set('node', normNode);
	}
	params.set('tab', tab);
	return `?${params.toString()}`;
}

export function resolveLegacyWorkerUpdateMode(
	activeLocks: readonly ExecutionLock[]
): 'immediate' | 'stage_when_idle' {
	return activeLocks.length > 0 ? 'stage_when_idle' : 'immediate';
}
