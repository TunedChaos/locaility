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
	controlApiPathsForTarget,
	dirtyCountsByTarget,
	effectiveConfigValue,
	filterControlItemsForTarget,
	getOrInitDeviceDraftBucket,
	isNodesLoadedForTargetResolution,
	latestRecentOutcomeId,
	locksForTargetConfigPath,
	reconcileApplyOutcome,
	resolveConflictStageTarget,
	resolvePathTier,
	setDeviceDraftBucket,
	updateDraftPatch,
	updateDraftPref,
	updateDraftSetup,
	type ControlDrawerTab,
	type DeviceDraftBucket
} from '../utils/control_helpers';
import { resolveEffectiveLocks, stagedCancelPath } from '../utils/format';
import { gatewayStore } from './gateway.svelte';

export interface ControlMessage {
	kind: 'info' | 'success' | 'warning' | 'error';
	text: string;
}

export interface TargetLoadError {
	status: number;
	code?: string;
	message: string;
}

class ControlStore {
	targetNode = $state<string>('local');
	statesByTarget = $state<Record<string, ControlStatePayload | undefined>>({});
	errorsByTarget = $state<Record<string, TargetLoadError | null>>({});
	draftsByTarget = $state<Record<string, DeviceDraftBucket>>({});

	loading = $state(false);
	drawerOpen = $state(false);
	drawerTab = $state<ControlDrawerTab>('diff');
	submitting = $state(false);
	lastMessage = $state<ControlMessage | null>(null);

	private loadSeqByTarget: Record<string, number> = {};
	private pendingReloadOutcomeId: string | null = null;

	constructor() {
		gatewayStore.onNewRecentOutcome((outcomeId) => {
			if (!this.statesByTarget[this.targetNode]) return;
			if (this.loading) {
				this.pendingReloadOutcomeId = outcomeId;
			} else {
				void this.loadState(this.targetNode);
			}
		});
	}

	readonly isRemoteTarget = $derived(this.targetNode !== 'local');
	readonly serverState = $derived(this.statesByTarget[this.targetNode] ?? null);
	readonly targetError = $derived(this.errorsByTarget[this.targetNode] ?? null);

	private readonly currentBucket = $derived(
		getOrInitDeviceDraftBucket(this.draftsByTarget, this.targetNode)
	);

	readonly draftPatch = $derived(this.currentBucket.draftPatch);
	readonly draftSetup = $derived(this.currentBucket.draftSetup);
	readonly draftPrefs = $derived(this.currentBucket.draftPrefs);
	readonly diffPreview = $derived(this.currentBucket.diffPreview);
	readonly blockingLocks = $derived(this.currentBucket.blockingLocks);
	readonly conflictLocks = $derived(this.currentBucket.conflictLocks);
	readonly conflictRestoreName = $derived(this.currentBucket.conflictRestoreName);

	readonly activeLocks = $derived.by((): ExecutionLock[] => {
		if (!this.isRemoteTarget) {
			return [
				...resolveEffectiveLocks(
					gatewayStore.controlLoaded,
					gatewayStore.control.locks,
					this.serverState?.locks
				)
			];
		}
		const workerLocks = this.serverState?.locks ?? [];
		const coordNodeLocks = gatewayStore.control.locks.filter(
			(l) => l.scope === 'node' && l.target === this.targetNode
		);
		const seen = new Set<string>(workerLocks.map((l) => `${l.scope}:${l.target ?? ''}`));
		const merged = [...workerLocks];
		for (const cl of coordNodeLocks) {
			const key = `${cl.scope}:${cl.target ?? ''}`;
			if (!seen.has(key)) {
				seen.add(key);
				merged.push(cl);
			}
		}
		return merged;
	});

	readonly activeStaged = $derived.by(() => {
		if (gatewayStore.controlLoaded) {
			const wsFiltered = filterControlItemsForTarget(
				gatewayStore.control.staged,
				this.targetNode
			);
			if (wsFiltered.length > 0 || !this.isRemoteTarget) {
				return wsFiltered;
			}
		}
		return filterControlItemsForTarget(this.serverState?.staged, this.targetNode);
	});

	readonly activeRecent = $derived.by(() => {
		if (gatewayStore.controlLoaded) {
			const wsFiltered = filterControlItemsForTarget(
				gatewayStore.control.recent,
				this.targetNode
			);
			if (wsFiltered.length > 0 || !this.isRemoteTarget) {
				return wsFiltered;
			}
		}
		return filterControlItemsForTarget(this.serverState?.recent, this.targetNode);
	});

	readonly activeRestartRequired = $derived(
		this.isRemoteTarget
			? Boolean(this.serverState?.restart_required)
			: gatewayStore.control.restart_required
	);

	private readonly dirtySummary = $derived(
		computeDirtySummary(
			this.serverState,
			this.draftPatch,
			this.draftSetup,
			this.draftPrefs,
			this.activeLocks,
			this.targetNode
		)
	);

	readonly dirtyPaths = $derived(this.dirtySummary.dirtyPaths);
	readonly dirtyCount = $derived(this.dirtySummary.dirtyCount);
	readonly tierCounts = $derived(this.dirtySummary.tierCounts);
	readonly activeBlockingLocks = $derived(this.dirtySummary.activeBlockingLocks);

	readonly dirtyCountsByDevice = $derived(
		dirtyCountsByTarget(
			this.statesByTarget,
			this.draftsByTarget,
			isNodesLoadedForTargetResolution(gatewayStore.host)
				? ['local', ...gatewayStore.nodes.map((n) => n.name)]
				: undefined
		)
	);

	readonly otherDevicesDirtyCount = $derived.by(() => {
		let sum = 0;
		for (const [dev, count] of Object.entries(this.dirtyCountsByDevice)) {
			if (dev !== this.targetNode) sum += count;
		}
		return sum;
	});

	dirtyCountForTarget(node: string): number {
		return this.dirtyCountsByDevice[node] ?? 0;
	}

	private updateBucket(
		target: string,
		mutator: (prev: DeviceDraftBucket) => DeviceDraftBucket
	): void {
		const prev = getOrInitDeviceDraftBucket(this.draftsByTarget, target);
		this.draftsByTarget = setDeviceDraftBucket(this.draftsByTarget, target, mutator(prev));
	}

	async selectTargetNode(nextNode: string): Promise<void> {
		const norm = nextNode.trim() || 'local';
		if (this.targetNode !== norm) {
			this.targetNode = norm;
			this.lastMessage = null;
		}
		await this.loadState(norm);
	}

	tierForPath(path: string): MutabilityTier {
		return resolvePathTier(this.serverState, path);
	}

	locksForPath(path: string): ExecutionLock[] {
		return locksForTargetConfigPath(this.targetNode, path, this.activeLocks);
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

	clearConflict(target = this.targetNode): void {
		this.updateBucket(target, (b) => ({
			...b,
			conflictLocks: [],
			conflictRestoreName: null
		}));
	}

	async loadState(forNode = this.targetNode): Promise<ApiResult<ControlStatePayload>> {
		const target = forNode.trim() || 'local';
		const seq = (this.loadSeqByTarget[target] ?? 0) + 1;
		this.loadSeqByTarget[target] = seq;
		if (target === this.targetNode) {
			this.loading = true;
		}
		const paths = controlApiPathsForTarget(target);
		const res = await apiGet<ControlStatePayload>(paths.state);
		if (seq === this.loadSeqByTarget[target]) {
			if (target === this.targetNode) {
				this.loading = false;
			}
			if (res.ok) {
				this.statesByTarget = { ...this.statesByTarget, [target]: res.data };
				this.errorsByTarget = { ...this.errorsByTarget, [target]: null };
				if (target === 'local') {
					gatewayStore.syncControlSlice(res.data, true);
				}
			} else {
				this.errorsByTarget = {
					...this.errorsByTarget,
					[target]: { status: res.status, code: res.code, message: res.message }
				};
				if (target === 'local' && this.targetNode === 'local') {
					this.lastMessage = { kind: 'error', text: res.message };
				}
			}
			if (target === this.targetNode && this.pendingReloadOutcomeId !== null) {
				const targetId = this.pendingReloadOutcomeId;
				this.pendingReloadOutcomeId = null;
				const loadedId = res.ok ? latestRecentOutcomeId(res.data.recent) : null;
				if (!res.ok || loadedId !== targetId) {
					return this.loadState(target);
				}
			}
		}
		return res;
	}

	setPatch(path: string, val: unknown, fallback?: unknown): void {
		const target = this.targetNode;
		const st = this.statesByTarget[target] ?? null;
		this.updateBucket(target, (b) => ({
			...b,
			draftPatch: updateDraftPatch(st, b.draftPatch, path, val, fallback),
			diffPreview: null,
			conflictLocks: [],
			conflictRestoreName: null
		}));
	}

	setSetup(id: string, val: string): void {
		const target = this.targetNode;
		const st = this.statesByTarget[target] ?? null;
		this.updateBucket(target, (b) => ({
			...b,
			draftSetup: updateDraftSetup(st, b.draftSetup, id, val),
			diffPreview: null,
			conflictLocks: [],
			conflictRestoreName: null
		}));
	}

	setPref(id: string, val: string): void {
		const target = this.targetNode;
		const st = this.statesByTarget[target] ?? null;
		this.updateBucket(target, (b) => ({
			...b,
			draftPrefs: updateDraftPref(st, b.draftPrefs, id, val),
			diffPreview: null,
			conflictLocks: [],
			conflictRestoreName: null
		}));
	}

	discardAll(target = this.targetNode): void {
		this.updateBucket(target, () => ({
			draftPatch: {},
			draftSetup: {},
			draftPrefs: {},
			diffPreview: null,
			blockingLocks: [],
			conflictLocks: [],
			conflictRestoreName: null
		}));
		if (target === this.targetNode) {
			this.lastMessage = null;
		}
	}

	private buildDeltaFor(target: string, extra: Record<string, unknown>): Record<string, unknown> {
		const bucket = getOrInitDeviceDraftBucket(this.draftsByTarget, target);
		return buildConfigDelta(bucket.draftPatch, bucket.draftSetup, bucket.draftPrefs, extra);
	}

	async previewDryRun(openDrawerOnResult = true): Promise<ApiResult<ConfigUpdateResponse>> {
		const target = this.targetNode;
		const paths = controlApiPathsForTarget(target);
		this.submitting = true;
		const res = await apiPost<ConfigUpdateResponse>(
			paths.config,
			this.buildDeltaFor(target, { dry_run: true })
		);
		this.submitting = false;
		if (res.ok) {
			this.updateBucket(target, (b) => ({
				...b,
				diffPreview: res.data,
				blockingLocks: res.data.blocking_locks ?? []
			}));
			if (openDrawerOnResult) {
				this.openDrawer('diff');
			}
		} else {
			this.lastMessage = { kind: 'error', text: res.message };
		}
		return res;
	}

	async applyImmediate(): Promise<ApiResult<ConfigUpdateResponse>> {
		const target = this.targetNode;
		const paths = controlApiPathsForTarget(target);
		this.submitting = true;
		const res = await apiPost<ConfigUpdateResponse>(
			paths.config,
			this.buildDeltaFor(target, { dry_run: false, mode: 'immediate' })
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
			this.discardAll(target);
			this.lastMessage = {
				kind: outcome.kind === 'staged' ? 'info' : 'success',
				text: outcome.message
			};
			await Promise.all([this.loadState(target), gatewayStore.refreshCore()]);
		} else if (outcome.kind === 'conflict') {
			this.updateBucket(target, (b) => ({
				...b,
				blockingLocks: outcome.conflictLocks,
				conflictLocks: outcome.conflictLocks,
				conflictRestoreName: null
			}));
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
		const target = this.targetNode;
		const bucket = getOrInitDeviceDraftBucket(this.draftsByTarget, target);
		if (this.dirtyCount === 0 && bucket.conflictRestoreName) {
			return this.restoreBackup(bucket.conflictRestoreName, 'stage_when_idle');
		}
		this.updateBucket(target, (b) => ({ ...b, conflictRestoreName: null }));
		const paths = controlApiPathsForTarget(target);
		this.submitting = true;
		const res = await apiPost<ConfigUpdateResponse>(
			paths.config,
			this.buildDeltaFor(target, { dry_run: false, mode: 'stage_when_idle' })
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
			this.discardAll(target);
			this.lastMessage = {
				kind: 'info',
				text: wasStaged
					? outcome.message
					: `Applied ${outcome.changeCount} change(s) immediately (no active locks).`
			};
			await Promise.all([this.loadState(target), gatewayStore.refreshCore()]);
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
			await Promise.all([this.loadState('local'), gatewayStore.refreshCore()]);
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
			await this.loadState('local');
		} else {
			this.lastMessage = { kind: 'error', text: res.message };
		}
		return res;
	}

	async cancelStaged(id: string): Promise<ApiResult<{ cancelled: boolean; id: string }>> {
		const target = this.targetNode;
		this.submitting = true;
		const res = await apiPost<{ cancelled: boolean; id: string }>(stagedCancelPath(id), {});
		this.submitting = false;
		if (res.ok) {
			this.lastMessage = { kind: 'info', text: `Cancelled staged item ${id}.` };
			await Promise.all([
				this.loadState(target),
				target !== 'local' ? this.loadState('local') : Promise.resolve()
			]);
		} else {
			this.lastMessage = { kind: 'error', text: res.message };
		}
		return res;
	}

	async restoreBackup(
		name: string,
		mode: 'immediate' | 'stage_when_idle' | 'dry_run' = 'immediate'
	): Promise<ApiResult<ConfigUpdateResponse>> {
		const target = this.targetNode;
		const paths = controlApiPathsForTarget(target);
		this.submitting = true;
		const isDry = mode === 'dry_run';
		const res = await apiPost<ConfigUpdateResponse>(paths.restore, {
			name,
			dry_run: isDry,
			mode: isDry ? 'immediate' : mode
		});
		this.submitting = false;
		if (res.ok) {
			if (isDry) {
				this.updateBucket(target, (b) => ({
					...b,
					diffPreview: res.data,
					blockingLocks: res.data.blocking_locks ?? []
				}));
				this.openDrawer('diff');
			} else {
				this.updateBucket(target, (b) => ({
					...b,
					diffPreview: null,
					blockingLocks: [],
					conflictLocks: [],
					conflictRestoreName: null
				}));
				this.lastMessage = {
					kind: res.data.staged ? 'info' : 'success',
					text: res.data.staged
						? `Staged restore of ${name} on ${target} for idle window.`
						: `Restored backup ${name} on ${target}.`
				};
				await Promise.all([this.loadState(target), gatewayStore.refreshCore()]);
			}
		} else {
			const blocks = res.blockingLocks ?? [];
			this.updateBucket(target, (b) => ({
				...b,
				blockingLocks: blocks,
				conflictLocks:
					res.status === 409 || res.code === 'execution_in_progress'
						? blocks
						: b.conflictLocks,
				conflictRestoreName:
					res.status === 409 || res.code === 'execution_in_progress'
						? name
						: b.conflictRestoreName
			}));
			this.lastMessage = {
				kind: res.status === 409 ? 'warning' : 'error',
				text: res.message
			};
		}
		return res;
	}

	async restartRemoteService(
		mode: 'immediate' | 'stage_when_idle' = 'immediate'
	): Promise<ApiResult<Record<string, unknown>> | null> {
		const target = this.targetNode;
		const paths = controlApiPathsForTarget(target);
		if (!paths.serviceRestart) return null;
		this.submitting = true;
		const res = await apiPost<Record<string, unknown>>(paths.serviceRestart, {
			dry_run: false,
			mode
		});
		this.submitting = false;
		if (res.ok) {
			this.lastMessage = {
				kind: res.data.staged ? 'info' : 'success',
				text: res.data.staged
					? `Staged SSH service restart for ${target} when idle.`
					: `Restarted locaility-node service on ${target} via SSH.`
			};
			await Promise.all([this.loadState(target), gatewayStore.refreshCore()]);
		} else {
			this.lastMessage = {
				kind: res.status === 409 ? 'warning' : 'error',
				text: res.message
			};
		}
		return res;
	}
}

export const controlStore = new ControlStore();
