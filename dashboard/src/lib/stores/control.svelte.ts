// dashboard/src/lib/stores/control.svelte.ts
import { apiGet, apiPost, type ApiResult } from '../api/client';
import type {
	ConfigUpdateResponse,
	ControlStatePayload,
	ExecutionLock,
	MutabilityTier
} from '../types/control';
import {
	buildConfigDelta,
	computeDirtySummary,
	effectiveConfigValue,
	latestRecentOutcomeId,
	reconcileApplyOutcome,
	resolveConflictStageTarget,
	resolvePathTier,
	updateDraftPatch,
	updateDraftPref,
	updateDraftSetup,
	type ControlDrawerTab
} from '../utils/control_helpers';
import {
	locksForConfigPath,
	resolveEffectiveLocks,
	stagedCancelPath
} from '../utils/format';
import { gatewayStore } from './gateway.svelte';

export interface ControlMessage {
	kind: 'info' | 'success' | 'warning' | 'error';
	text: string;
}

class ControlStore {
	serverState = $state<ControlStatePayload | null>(null);
	loading = $state(false);
	draftPatch = $state<Record<string, unknown>>({});
	draftSetup = $state<Record<string, string>>({});
	draftPrefs = $state<Record<string, string>>({});
	diffPreview = $state<ConfigUpdateResponse | null>(null);
	blockingLocks = $state<ExecutionLock[]>([]);
	conflictLocks = $state<ExecutionLock[]>([]);
	conflictRestoreName = $state<string | null>(null);
	drawerOpen = $state(false);
	drawerTab = $state<ControlDrawerTab>('diff');
	submitting = $state(false);
	lastMessage = $state<ControlMessage | null>(null);

	private loadSeq = 0;
	private pendingReloadOutcomeId: string | null = null;

	constructor() {
		gatewayStore.onNewRecentOutcome((outcomeId) => {
			if (this.serverState === null) return;
			if (this.loading) {
				this.pendingReloadOutcomeId = outcomeId;
			} else {
				void this.loadState();
			}
		});
	}

	private readonly effectiveLocks = $derived(
		resolveEffectiveLocks(
			gatewayStore.controlLoaded,
			gatewayStore.control.locks,
			this.serverState?.locks
		)
	);

	private readonly dirtySummary = $derived(
		computeDirtySummary(
			this.serverState,
			this.draftPatch,
			this.draftSetup,
			this.draftPrefs,
			this.effectiveLocks
		)
	);

	readonly dirtyPaths = $derived(this.dirtySummary.dirtyPaths);
	readonly dirtyCount = $derived(this.dirtySummary.dirtyCount);
	readonly tierCounts = $derived(this.dirtySummary.tierCounts);
	readonly activeBlockingLocks = $derived(this.dirtySummary.activeBlockingLocks);

	tierForPath(path: string): MutabilityTier {
		return resolvePathTier(this.serverState, path);
	}

	locksForPath(path: string): ExecutionLock[] {
		return locksForConfigPath(path, this.effectiveLocks);
	}

	getEffective<T>(path: string, fallback: T): T {
		return effectiveConfigValue(this.serverState, this.draftPatch, path, fallback);
	}

	isDirtyPath(path: string): boolean {
		return this.dirtyPaths.includes(path);
	}

	openDrawer(tab: ControlDrawerTab = 'diff'): void {
		this.drawerTab = tab;
		this.drawerOpen = true;
	}

	closeDrawer(): void {
		this.drawerOpen = false;
	}

	clearConflict(): void {
		this.conflictLocks = [];
		this.conflictRestoreName = null;
	}

	async loadState(): Promise<ApiResult<ControlStatePayload>> {
		const seq = ++this.loadSeq;
		this.loading = true;
		const res = await apiGet<ControlStatePayload>('/admin/control/state');
		if (seq === this.loadSeq) {
			this.loading = false;
			if (res.ok) {
				this.serverState = res.data;
				gatewayStore.syncControlSlice(res.data, true);
			} else {
				this.lastMessage = { kind: 'error', text: res.message };
			}
			if (this.pendingReloadOutcomeId !== null) {
				const targetId = this.pendingReloadOutcomeId;
				this.pendingReloadOutcomeId = null;
				const loadedId = res.ok ? latestRecentOutcomeId(res.data.recent) : null;
				if (!res.ok || loadedId !== targetId) {
					return this.loadState();
				}
			}
		}
		return res;
	}

	setPatch(path: string, val: unknown, fallback?: unknown): void {
		this.draftPatch = updateDraftPatch(this.serverState, this.draftPatch, path, val, fallback);
		this.diffPreview = null;
		this.clearConflict();
	}

	setSetup(id: string, val: string): void {
		this.draftSetup = updateDraftSetup(this.serverState, this.draftSetup, id, val);
		this.diffPreview = null;
		this.clearConflict();
	}

	setPref(id: string, val: string): void {
		this.draftPrefs = updateDraftPref(this.serverState, this.draftPrefs, id, val);
		this.diffPreview = null;
		this.clearConflict();
	}

	discardAll(): void {
		this.draftPatch = {};
		this.draftSetup = {};
		this.draftPrefs = {};
		this.diffPreview = null;
		this.blockingLocks = [];
		this.clearConflict();
		this.lastMessage = null;
	}

	private buildDelta(extra: Record<string, unknown>): Record<string, unknown> {
		return buildConfigDelta(this.draftPatch, this.draftSetup, this.draftPrefs, extra);
	}

	async previewDryRun(openDrawerOnResult = true): Promise<ApiResult<ConfigUpdateResponse>> {
		this.submitting = true;
		const res = await apiPost<ConfigUpdateResponse>(
			'/admin/control/config',
			this.buildDelta({ dry_run: true })
		);
		this.submitting = false;
		if (res.ok) {
			this.diffPreview = res.data;
			this.blockingLocks = res.data.blocking_locks ?? [];
			if (openDrawerOnResult) {
				this.openDrawer('diff');
			}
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
		const outcome = reconcileApplyOutcome(
			res.ok
				? { ok: true, status: res.status, message: '', data: res.data }
				: {
						ok: false,
						status: res.status,
						code: res.code,
						message: res.message,
						blockingLocks: res.blockingLocks
					}
		);
		if (outcome.kind === 'applied' || outcome.kind === 'staged') {
			this.discardAll();
			this.lastMessage = {
				kind: outcome.kind === 'staged' ? 'info' : 'success',
				text: outcome.message
			};
			await Promise.all([this.loadState(), gatewayStore.refreshCore()]);
		} else if (outcome.kind === 'conflict') {
			this.blockingLocks = outcome.conflictLocks;
			this.conflictLocks = outcome.conflictLocks;
			this.conflictRestoreName = null;
			this.lastMessage = { kind: 'warning', text: outcome.message };
		} else {
			this.lastMessage = { kind: 'error', text: outcome.message };
		}
		return res;
	}

	async stageConflictWhenIdle(): Promise<ApiResult<ConfigUpdateResponse> | null> {
		const target = resolveConflictStageTarget(this.conflictRestoreName, this.dirtyCount);
		if (target.kind === 'restore') {
			return this.restoreBackup(target.backupName, 'stage_when_idle');
		}
		if (target.kind === 'config') {
			return this.stageWhenIdle();
		}
		return null;
	}

	async stageWhenIdle(): Promise<ApiResult<ConfigUpdateResponse>> {
		if (this.dirtyCount === 0 && this.conflictRestoreName) {
			return this.restoreBackup(this.conflictRestoreName, 'stage_when_idle');
		}
		this.conflictRestoreName = null;
		this.submitting = true;
		const res = await apiPost<ConfigUpdateResponse>(
			'/admin/control/config',
			this.buildDelta({ dry_run: false, mode: 'stage_when_idle' })
		);
		this.submitting = false;
		const outcome = reconcileApplyOutcome(
			res.ok
				? { ok: true, status: res.status, message: '', data: res.data }
				: {
						ok: false,
						status: res.status,
						code: res.code,
						message: res.message,
						blockingLocks: res.blockingLocks
					}
		);
		if (outcome.kind === 'staged' || outcome.kind === 'applied') {
			const wasStaged = outcome.kind === 'staged';
			this.discardAll();
			this.lastMessage = {
				kind: 'info',
				text: wasStaged
					? outcome.message
					: `Applied ${outcome.changeCount} change(s) immediately (no active locks).`
			};
			await Promise.all([this.loadState(), gatewayStore.refreshCore()]);
		} else {
			this.lastMessage = { kind: 'error', text: outcome.message };
		}
		return res;
	}

	async keepDefaultsImmediate(): Promise<ApiResult<ConfigUpdateResponse>> {
		this.submitting = true;
		const res = await apiPost<ConfigUpdateResponse>('/admin/control/config', {
			keep_defaults: true,
			dry_run: false,
			mode: 'immediate'
		});
		this.submitting = false;
		if (res.ok) {
			this.lastMessage = {
				kind: 'success',
				text: 'Saved default values for all unanswered preferences.'
			};
			await Promise.all([this.loadState(), gatewayStore.refreshCore()]);
		} else {
			this.lastMessage = { kind: 'error', text: res.message };
		}
		return res;
	}

	async acknowledgeAllOptionsImmediate(): Promise<ApiResult<ConfigUpdateResponse>> {
		this.submitting = true;
		const res = await apiPost<ConfigUpdateResponse>('/admin/control/config', {
			ack_options: true,
			dry_run: false,
			mode: 'immediate'
		});
		this.submitting = false;
		if (res.ok) {
			this.lastMessage = {
				kind: 'success',
				text: 'Acknowledged all progressive setup options.'
			};
			await this.loadState();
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
				this.openDrawer('diff');
			} else {
				this.diffPreview = null;
				this.blockingLocks = [];
				this.clearConflict();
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
			if (res.status === 409 || res.code === 'execution_in_progress') {
				this.conflictLocks = res.blockingLocks ?? [];
				this.conflictRestoreName = name;
			}
			this.lastMessage = {
				kind: res.status === 409 ? 'warning' : 'error',
				text: res.message
			};
		}
		return res;
	}
}

export const controlStore = new ControlStore();
