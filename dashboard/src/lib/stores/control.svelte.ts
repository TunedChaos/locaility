// dashboard/src/lib/stores/control.svelte.ts
import { apiGet, apiPost, type ApiResult } from '../api/client';
import type {
	ConfigUpdateResponse,
	ControlStatePayload,
	ExecutionLock,
	MutabilityTier
} from '../types/control';
import {
	classifyConfigPath,
	locksForConfigPath,
	resolveEffectiveLocks,
	stagedCancelPath
} from '../utils/format';
import { gatewayStore } from './gateway.svelte';

export interface ControlMessage {
	kind: 'info' | 'success' | 'warning' | 'error';
	text: string;
}

function getAtDottedPath(root: Record<string, unknown> | null | undefined, path: string): unknown {
	if (!root || !path) return undefined;
	const parts = path.split('.');
	let cur: unknown = root;
	for (const seg of parts) {
		if (!cur || typeof cur !== 'object') return undefined;
		cur = (cur as Record<string, unknown>)[seg];
	}
	return cur;
}

function valuesEqual(a: unknown, b: unknown): boolean {
	if (a === b) return true;
	try {
		return JSON.stringify(a) === JSON.stringify(b);
	} catch {
		return false;
	}
}

class ControlStore {
	serverState = $state<ControlStatePayload | null>(null);
	loading = $state(false);
	draftPatch = $state<Record<string, unknown>>({});
	draftSetup = $state<Record<string, string>>({});
	draftPrefs = $state<Record<string, string>>({});
	diffPreview = $state<ConfigUpdateResponse | null>(null);
	blockingLocks = $state<ExecutionLock[]>([]);
	submitting = $state(false);
	lastMessage = $state<ControlMessage | null>(null);

	readonly dirtyPaths = $derived.by(() => {
		const paths = new Set<string>();
		for (const key of Object.keys(this.draftPatch)) {
			paths.add(key);
		}
		for (const id of Object.keys(this.draftSetup)) {
			const opt = this.serverState?.setup_options?.find((o) => o.id === id);
			paths.add(opt?.path ?? id);
		}
		for (const id of Object.keys(this.draftPrefs)) {
			const pref = this.serverState?.preferences?.find((p) => p.id === id);
			paths.add(pref?.path ?? `preferences.${id}`);
		}
		return Array.from(paths);
	});

	readonly dirtyCount = $derived(this.dirtyPaths.length);

	readonly tierCounts = $derived.by(() => {
		let hotReload = 0;
		let executionLocked = 0;
		let restartRequired = 0;
		for (const path of this.dirtyPaths) {
			const tier = this.tierForPath(path);
			if (tier === 'hot_reload') hotReload += 1;
			else if (tier === 'restart_required') restartRequired += 1;
			else executionLocked += 1;
		}
		return { hotReload, executionLocked, restartRequired };
	});

	readonly activeBlockingLocks = $derived.by(() => {
		const seen = new Set<string>();
		const out: ExecutionLock[] = [];
		for (const path of this.dirtyPaths) {
			for (const lock of this.locksForPath(path)) {
				const key = `${lock.scope}:${lock.target ?? ''}`;
				if (!seen.has(key)) {
					seen.add(key);
					out.push(lock);
				}
			}
		}
		return out;
	});

	tierForPath(path: string): MutabilityTier {
		const fromServer = this.serverState?.field_tiers?.[path];
		if (fromServer) return fromServer;
		return classifyConfigPath(path).tier;
	}

	locksForPath(path: string): ExecutionLock[] {
		const liveLocks = resolveEffectiveLocks(
			gatewayStore.controlLoaded,
			gatewayStore.control.locks,
			this.serverState?.locks
		);
		return locksForConfigPath(path, liveLocks);
	}

	async loadState(): Promise<ApiResult<ControlStatePayload>> {
		this.loading = true;
		const res = await apiGet<ControlStatePayload>('/admin/control/state');
		this.loading = false;
		if (res.ok) {
			this.serverState = res.data;
			gatewayStore.control = {
				locks: res.data.locks ?? [],
				staged: res.data.staged ?? [],
				recent: res.data.recent ?? [],
				restart_required: Boolean(res.data.restart_required)
			};
			gatewayStore.controlLoaded = true;
		} else {
			this.lastMessage = { kind: 'error', text: res.message };
		}
		return res;
	}

	setPatch(path: string, val: unknown): void {
		const next = { ...this.draftPatch };
		const baseVal = getAtDottedPath(this.serverState?.config, path);
		if (val === undefined || (baseVal !== undefined && valuesEqual(baseVal, val))) {
			delete next[path];
		} else {
			next[path] = val;
		}
		this.draftPatch = next;
		this.diffPreview = null;
	}

	setSetup(id: string, val: string): void {
		const next = { ...this.draftSetup };
		const opt = this.serverState?.setup_options?.find((o) => o.id === id);
		const currentStr =
			opt && opt.current !== null && opt.current !== undefined ? String(opt.current) : '';
		if (opt && currentStr === val) {
			delete next[id];
		} else {
			next[id] = val;
		}
		this.draftSetup = next;
		this.diffPreview = null;
	}

	setPref(id: string, val: string): void {
		const next = { ...this.draftPrefs };
		const pref = this.serverState?.preferences?.find((p) => p.id === id);
		if (pref && pref.value === val) {
			delete next[id];
		} else {
			next[id] = val;
		}
		this.draftPrefs = next;
		this.diffPreview = null;
	}

	discardAll(): void {
		this.draftPatch = {};
		this.draftSetup = {};
		this.draftPrefs = {};
		this.diffPreview = null;
		this.blockingLocks = [];
		this.lastMessage = null;
	}

	private buildDelta(extra: Record<string, unknown>): Record<string, unknown> {
		const body: Record<string, unknown> = { ...extra };
		if (Object.keys(this.draftPatch).length > 0) body.patch = this.draftPatch;
		if (Object.keys(this.draftSetup).length > 0) body.setup_set = this.draftSetup;
		if (Object.keys(this.draftPrefs).length > 0) body.preferences_set = this.draftPrefs;
		return body;
	}

	async previewDryRun(): Promise<ApiResult<ConfigUpdateResponse>> {
		this.submitting = true;
		const res = await apiPost<ConfigUpdateResponse>(
			'/admin/control/config',
			this.buildDelta({ dry_run: true })
		);
		this.submitting = false;
		if (res.ok) {
			this.diffPreview = res.data;
			this.blockingLocks = res.data.blocking_locks ?? [];
		} else {
			this.lastMessage = { kind: 'error', text: res.message };
		}
		return res;
	}

	async applyImmediate(): Promise<ApiResult<ConfigUpdateResponse>> {
		this.submitting = true;
		const res = await apiPost<ConfigUpdateResponse>(
			'/admin/control/config',
			this.buildDelta({ dry_run: false, mode: 'immediate' })
		);
		this.submitting = false;
		if (res.ok) {
			const count = res.data.changes?.length ?? 0;
			this.discardAll();
			this.lastMessage = {
				kind: 'success',
				text: res.data.restart_needed
					? `Applied ${count} change(s). Gateway restart required to finish.`
					: `Applied ${count} change(s) live.`
			};
			await Promise.all([this.loadState(), gatewayStore.refreshCore()]);
		} else {
			this.blockingLocks = res.blockingLocks ?? [];
			this.lastMessage = {
				kind: res.status === 409 ? 'warning' : 'error',
				text: res.message
			};
		}
		return res;
	}

	async stageWhenIdle(): Promise<ApiResult<ConfigUpdateResponse>> {
		this.submitting = true;
		const res = await apiPost<ConfigUpdateResponse>(
			'/admin/control/config',
			this.buildDelta({ dry_run: false, mode: 'stage_when_idle' })
		);
		this.submitting = false;
		if (res.ok) {
			const count = res.data.changes?.length ?? 0;
			const wasStaged = Boolean(res.data.staged);
			this.discardAll();
			this.lastMessage = {
				kind: 'info',
				text: wasStaged
					? `Staged ${count} change(s) to apply automatically once locks clear.`
					: `Applied ${count} change(s) immediately (no active locks).`
			};
			await Promise.all([this.loadState(), gatewayStore.refreshCore()]);
		} else {
			this.lastMessage = { kind: 'error', text: res.message };
		}
		return res;
	}

	async cancelStaged(id: string): Promise<ApiResult<{ cancelled: boolean; id: string }>> {
		this.submitting = true;
		const res = await apiPost<{ cancelled: boolean; id: string }>(stagedCancelPath(id), {});
		this.submitting = false;
		if (res.ok) {
			this.lastMessage = { kind: 'info', text: `Cancelled staged item ${id}.` };
			await this.loadState();
		} else {
			this.lastMessage = { kind: 'error', text: res.message };
		}
		return res;
	}

	async restoreBackup(
		name: string,
		mode: 'immediate' | 'stage_when_idle' | 'dry_run' = 'immediate'
	): Promise<ApiResult<ConfigUpdateResponse>> {
		this.submitting = true;
		const isDry = mode === 'dry_run';
		const res = await apiPost<ConfigUpdateResponse>('/admin/control/backups/restore', {
			name,
			dry_run: isDry,
			mode: isDry ? 'immediate' : mode
		});
		this.submitting = false;
		if (res.ok) {
			if (isDry) {
				this.diffPreview = res.data;
				this.blockingLocks = res.data.blocking_locks ?? [];
			} else {
				this.diffPreview = null;
				this.blockingLocks = [];
				this.lastMessage = {
					kind: res.data.staged ? 'info' : 'success',
					text: res.data.staged
						? `Staged restore of ${name} for idle window.`
						: `Restored backup ${name}.`
				};
				await Promise.all([this.loadState(), gatewayStore.refreshCore()]);
			}
		} else {
			this.blockingLocks = res.blockingLocks ?? [];
			this.lastMessage = {
				kind: res.status === 409 ? 'warning' : 'error',
				text: res.message
			};
		}
		return res;
	}
}

export const controlStore = new ControlStore();
