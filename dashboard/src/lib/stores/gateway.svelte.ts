// dashboard/src/lib/stores/gateway.svelte.ts
import { goto } from '$app/navigation';
import { resolve } from '$app/paths';
import { apiGet, getAdminToken, onAuthError, setAdminToken } from '../api/client';
import type { ControlStatePayload, ControlWsSlice } from '../types/control';
import type { EnergyPayload, EnergyRange } from '../types/energy';
import type {
	HealthPayload,
	HistoryPayload,
	HistoryRange,
	HostNodeSummary,
	LivePayload,
	MonitorPayload,
	NodesPayload,
	ProfilesPayload,
	QueuePayload,
	ResourcesPayload,
	ScorecardsSnapshot,
	SlotsPayload,
	SpeedBenchPayload,
	TaskHoldEntry,
	TaskQueueEntry,
	UsagePayload,
	WorkerNodeEntry,
	WsLiveMessage,
	WsSnapshotMessage
} from '../types/gateway';
import {
	ALL_HISTORY_RANGES,
	guardVisibleRanges,
	nodeSort,
	shouldSkipBackgroundAuxFetch
} from '../utils/format';
import { latestRecentOutcomeId } from '../utils/control_helpers';
import {
	ENERGY_RANGE_KEY,
	GatewayWsTransport,
	HISTORY_RANGE_KEY,
	readStoredEnergyRange,
	readStoredHistoryRange,
	readStoredVisibleRanges,
	VISIBLE_RANGES_KEY,
	writeLocalStorage
} from './gateway_ws';

export type ConnectionState =
	| 'connecting'
	| 'ws_live'
	| 'polling'
	| 'auth_required'
	| 'unreachable';

class GatewayStore {
	connectionState = $state<ConnectionState>('connecting');
	authRequired = $state(false);
	hasAdminToken = $state(false);

	health = $state<HealthPayload | null>(null);
	slots = $state<SlotsPayload | null>(null);
	queue = $state<QueuePayload | null>(null);
	host = $state<HostNodeSummary | null>(null);
	nodes = $state<WorkerNodeEntry[]>([]);
	holds = $state<TaskHoldEntry[]>([]);
	taskQueue = $state<TaskQueueEntry[]>([]);
	usage = $state<UsagePayload | null>(null);
	live = $state<LivePayload | null>(null);
	liveRestricted = $state(false);
	resources = $state<ResourcesPayload | null>(null);
	control = $state<ControlWsSlice>({
		locks: [],
		staged: [],
		recent: [],
		restart_required: false
	});
	controlLoaded = $state(false);
	modelDetails = $state<Record<string, string>>({});

	visibleRanges = $state<HistoryRange[]>(readStoredVisibleRanges());
	historyRange = $state<HistoryRange>('1h');
	historyByRange = $state<Record<string, HistoryPayload | null>>({});
	historyErrorByRange = $state<Record<string, string | null>>({});

	monitor = $state<MonitorPayload | null>(null);
	monitorError = $state<string | null>(null);
	monitorSelectedTs = $state<number | null>(null);

	energyRange = $state<EnergyRange>(readStoredEnergyRange());
	energy = $state<EnergyPayload | null>(null);
	energyError = $state<string | null>(null);

	profiles = $state<ProfilesPayload | null>(null);
	profilesError = $state<string | null>(null);

	speedBench = $state<SpeedBenchPayload | null>(null);
	speedBenchError = $state<string | null>(null);

	scorecards = $state<ScorecardsSnapshot | null>(null);

	liveNodeFilter = $state<string>('all');

	readonly hasRemoteNodes = $derived(
		this.nodes.length > 0 || (this.health?.nodes ?? 0) > 0
	);
	readonly totalNodesCount = $derived(1 + this.nodes.length);
	readonly downNodesCount = $derived(
		this.nodes.filter((n) => n && n.state === 'down').length
	);
	readonly healthyNodesCount = $derived(
		1 + this.nodes.filter((n) => n && n.state !== 'down').length
	);
	readonly activeLiveCount = $derived(
		(this.live?.slots ?? []).filter((s) => s && !s.done).length
	);
	readonly upsOnBattery = $derived(
		Boolean(
			this.energy?.ups?.on_battery_active ||
				this.energy?.ups?.reading?.state === 'OB'
		)
	);
	readonly currentHistory = $derived(this.historyByRange[this.historyRange] ?? null);
	readonly currentHistoryError = $derived(this.historyErrorByRange[this.historyRange] ?? null);

	readonly slotNodeMap = $derived.by(() => {
		const map: Record<string, string> = {};
		for (const s of this.slots?.slots ?? []) {
			if (s?.name) map[s.name] = s.node || 'local';
		}
		return map;
	});

	readonly knownNodes = $derived.by(() => {
		const set = new Set<string>(['local']);
		for (const n of this.nodes) if (n?.name) set.add(n.name);
		for (const s of this.slots?.slots ?? []) if (s?.node) set.add(s.node);
		for (const s of this.live?.slots ?? []) if (s?.node) set.add(s.node);
		return Array.from(set).sort(nodeSort);
	});

	private started = false;
	private wsAuthenticated = false;
	private pollTimer: ReturnType<typeof setInterval> | null = null;
	private auxTimers: Array<ReturnType<typeof setInterval>> = [];
	private lastHistoryFetchAt = 0;
	private lastMonitorFetchAt = 0;
	private lastEnergyFetchAt = 0;
	private lastSpeedFetchAt = 0;
	private lastProfilesFetchAt = 0;
	private recentOutcomeInitialized = false;
	private lastRecentOutcomeId: string | null = null;
	private readonly recentOutcomeListeners = new Set<(id: string) => void>();
	private readonly transport: GatewayWsTransport;

	constructor() {
		const initialVisible = readStoredVisibleRanges();
		this.visibleRanges = initialVisible;
		this.historyRange = readStoredHistoryRange(initialVisible);
		this.energyRange = readStoredEnergyRange();
		this.hasAdminToken = Boolean(getAdminToken());

		this.transport = new GatewayWsTransport({
			onSnapshot: (msg) => {
				this.stopPolling();
				this.applyWsSnapshot(msg);
			},
			onLive: (msg) => this.applyWsLive(msg),
			onUnauthorized: () => {
				this.wsAuthenticated = false;
				this.authRequired = true;
				this.stopPolling();
				this.connectionState = 'auth_required';
			},
			onDisconnected: () => {
				this.wsAuthenticated = false;
				if (this.authRequired) {
					this.connectionState = 'auth_required';
				} else {
					this.startPolling();
				}
			},
			onUnsupported: () => this.startPolling()
		});
	}

	start(): () => void {
		if (typeof window === 'undefined' || this.started) return () => {};
		this.started = true;
		this.visibleRanges = readStoredVisibleRanges();
		this.historyRange = readStoredHistoryRange(this.visibleRanges);
		this.energyRange = readStoredEnergyRange();
		this.hasAdminToken = Boolean(getAdminToken());

		const unsubAuth = onAuthError(() => {
			this.authRequired = true;
			this.stopPolling();
			if (!this.wsAuthenticated) this.connectionState = 'auth_required';
		});

		const win = window as unknown as Record<string, unknown>;
		win.refresh = () => this.refreshAll();
		win.fetchSpeedBench = () => this.fetchSpeedBench(true);

		const onVisibility = () => {
			if (document.hidden) {
				this.pauseAll();
			} else {
				this.startAuxTimers();
				if (!this.authRequired) {
					void this.refreshAll();
					this.transport.connect();
				}
			}
		};
		document.addEventListener('visibilitychange', onVisibility);
		this.transport.startWatchdog();

		if (!document.hidden) {
			void this.refreshAll();
			this.startAuxTimers();
			this.transport.connect();
		}

		return () => {
			this.started = false;
			unsubAuth();
			document.removeEventListener('visibilitychange', onVisibility);
			delete win.refresh;
			delete win.fetchSpeedBench;
			this.transport.stopWatchdog();
			this.pauseAll();
		};
	}

	updateAdminToken(token: string): void {
		setAdminToken(token);
		this.hasAdminToken = Boolean(getAdminToken());
		this.authRequired = false;
		this.wsAuthenticated = false;
		this.transport.clearUnauthorizedHalt();
		this.transport.close();
		void this.refreshAll();
		this.transport.connect();
	}

	setHistoryRange(range: HistoryRange): void {
		this.historyRange = range;
		writeLocalStorage(HISTORY_RANGE_KEY, range);
		void this.fetchHistory(range, true);
	}

	toggleVisibleRange(range: HistoryRange, checked: boolean): boolean {
		const res = guardVisibleRanges(
			ALL_HISTORY_RANGES,
			this.visibleRanges,
			range,
			checked,
			this.historyRange
		);
		if (res.blocked) return false;
		this.visibleRanges = res.visibleRanges as HistoryRange[];
		writeLocalStorage(VISIBLE_RANGES_KEY, JSON.stringify(this.visibleRanges));
		if (res.activeRange !== this.historyRange) {
			this.setHistoryRange(res.activeRange as HistoryRange);
		}
		return true;
	}

	setEnergyRange(range: EnergyRange): void {
		this.energyRange = range;
		writeLocalStorage(ENERGY_RANGE_KEY, range);
		void this.fetchEnergy(range, true);
	}

	pinMonitorEvent(ts: number | null): void {
		this.monitorSelectedTs = ts;
		void this.fetchMonitor(true);
	}

	selectLiveNode(node: string): void {
		this.liveNodeFilter = node || 'all';
	}

	selectLiveNodeAndNavigate(node: string): void {
		this.liveNodeFilter = node || 'local';
		void goto(resolve('/live'));
	}

	mergeModelDetails(details?: Record<string, string> | null): void {
		if (!details || typeof details !== 'object') return;
		const next: Record<string, string> = { ...this.modelDetails };
		let changed = false;
		for (const [k, v] of Object.entries(details)) {
			if (typeof v === 'string' && v && next[k] !== v) {
				next[k] = v;
				changed = true;
			}
		}
		if (changed) this.modelDetails = next;
	}

	resolveModelDetail(alias: string | null | undefined, explicit?: string | null): string {
		if (!alias) return '';
		const detail = explicit || this.modelDetails[alias] || '';
		if (!detail || detail.toLowerCase() === alias.toLowerCase()) return '';
		return detail;
	}

	modelPlacement(modelName: string): { nodes: string[]; muted: boolean } {
		const entry = this.queue?.models?.[modelName];
		if (entry?.nodes && entry.nodes.length > 0) return { nodes: entry.nodes, muted: false };
		if (entry?.eligible_nodes && entry.eligible_nodes.length > 0) {
			return { nodes: entry.eligible_nodes, muted: true };
		}
		return { nodes: [], muted: false };
	}

	onNewRecentOutcome(listener: (id: string) => void): () => void {
		this.recentOutcomeListeners.add(listener);
		return () => {
			this.recentOutcomeListeners.delete(listener);
		};
	}

	syncControlSlice(slice: ControlWsSlice, fromFullControlState = false): void {
		const nextSlice: ControlWsSlice = {
			locks: slice.locks ?? [],
			staged: slice.staged ?? [],
			recent: slice.recent ?? [],
			restart_required: Boolean(slice.restart_required)
		};
		const nextId = latestRecentOutcomeId(nextSlice.recent);
		const shouldNotify =
			!fromFullControlState &&
			this.recentOutcomeInitialized &&
			nextId !== null &&
			nextId !== this.lastRecentOutcomeId;
		this.recentOutcomeInitialized = true;
		this.lastRecentOutcomeId = nextId;
		this.control = nextSlice;
		this.controlLoaded = true;
		if (shouldNotify) {
			for (const listener of this.recentOutcomeListeners) {
				listener(nextId);
			}
		}
	}

	async refreshAll(): Promise<void> {
		await Promise.all([
			this.refreshCore(),
			this.fetchHistory(this.historyRange, true),
			this.fetchMonitor(true),
			this.fetchEnergy(this.energyRange, true),
			this.fetchSpeedBench(true),
			this.fetchProfiles(true)
		]);
	}

	async refreshCore(): Promise<void> {
		const [healthRes, slotsRes, queueRes, nodesRes, usageRes, liveRes, resourcesRes, ctrlRes] =
			await Promise.all([
				apiGet<HealthPayload>('/health'),
				apiGet<SlotsPayload>('/admin/slots'),
				apiGet<QueuePayload>('/admin/queue'),
				apiGet<NodesPayload>('/admin/nodes'),
				apiGet<UsagePayload>('/admin/usage'),
				apiGet<LivePayload>('/admin/live'),
				apiGet<ResourcesPayload>('/admin/resources'),
				apiGet<ControlStatePayload>('/admin/control/state')
			]);

		if (!healthRes.ok) {
			if (!this.wsAuthenticated) this.connectionState = 'unreachable';
			return;
		}
		this.health = healthRes.data;

		const any401 = [slotsRes, queueRes, nodesRes, usageRes, resourcesRes, ctrlRes].some(
			(r) => !r.ok && r.status === 401
		);
		if (any401) {
			this.authRequired = true;
			this.stopPolling();
			if (!this.wsAuthenticated) this.connectionState = 'auth_required';
			return;
		}

		this.authRequired = false;
		this.transport.clearUnauthorizedHalt();
		if (!this.wsAuthenticated) this.connectionState = 'polling';

		if (slotsRes.ok) {
			this.slots = slotsRes.data;
			this.mergeModelDetails(slotsRes.data.model_details);
		}
		if (queueRes.ok) {
			this.queue = queueRes.data;
			this.holds = queueRes.data.holds ?? [];
			this.taskQueue = queueRes.data.task_queue ?? [];
			this.mergeModelDetails(queueRes.data.model_details);
		}
		if (nodesRes.ok) {
			this.host = nodesRes.data.host ?? null;
			this.nodes = nodesRes.data.nodes ?? [];
			if (nodesRes.data.host?.scorecards) {
				this.scorecards = nodesRes.data.host.scorecards;
			}
			this.reconcileLiveFilter();
		}
		if (usageRes.ok) this.usage = usageRes.data;
		if (liveRes.ok) {
			this.live = liveRes.data;
			this.liveRestricted = liveRes.data.enabled === false;
			this.mergeModelDetails(liveRes.data.model_details);
		} else if (liveRes.status === 403) {
			this.liveRestricted = true;
		}
		if (resourcesRes.ok) this.resources = resourcesRes.data;
		if (ctrlRes.ok) {
			this.syncControlSlice(ctrlRes.data, false);
		}
	}

	async fetchHistory(range: HistoryRange = this.historyRange, force = false): Promise<void> {
		if (typeof document !== 'undefined' && document.hidden) return;
		if (shouldSkipBackgroundAuxFetch(force, this.authRequired)) return;
		const now = Date.now();
		if (!force && now - this.lastHistoryFetchAt < 10_000 && this.historyByRange[range]) return;
		this.lastHistoryFetchAt = now;
		const res = await apiGet<HistoryPayload>(
			`/admin/history?range=${encodeURIComponent(range)}`
		);
		if (res.ok) {
			this.historyByRange = { ...this.historyByRange, [range]: res.data };
			this.historyErrorByRange = { ...this.historyErrorByRange, [range]: null };
		} else {
			this.historyErrorByRange = { ...this.historyErrorByRange, [range]: res.message };
		}
	}

	async fetchMonitor(force = false): Promise<void> {
		if (typeof document !== 'undefined' && document.hidden) return;
		if (shouldSkipBackgroundAuxFetch(force, this.authRequired)) return;
		const now = Date.now();
		if (!force && now - this.lastMonitorFetchAt < 5_000) return;
		this.lastMonitorFetchAt = now;
		const suffix =
			this.monitorSelectedTs === null
				? ''
				: `?around=${encodeURIComponent(String(this.monitorSelectedTs))}`;
		const res = await apiGet<MonitorPayload>(`/admin/monitor${suffix}`);
		if (res.ok) {
			this.monitor = res.data;
			this.monitorError = null;
		} else {
			this.monitorError = res.message;
		}
	}

	async fetchEnergy(range: EnergyRange = this.energyRange, force = false): Promise<void> {
		if (typeof document !== 'undefined' && document.hidden) return;
		if (shouldSkipBackgroundAuxFetch(force, this.authRequired)) return;
		const now = Date.now();
		if (!force && now - this.lastEnergyFetchAt < 10_000) return;
		this.lastEnergyFetchAt = now;
		const res = await apiGet<EnergyPayload>(
			`/admin/energy?range=${encodeURIComponent(range)}`
		);
		if (res.ok) {
			this.energy = res.data;
			this.energyError = null;
		} else {
			this.energyError = res.message;
		}
	}

	async fetchSpeedBench(force = false): Promise<void> {
		if (typeof document !== 'undefined' && document.hidden) return;
		if (shouldSkipBackgroundAuxFetch(force, this.authRequired)) return;
		const now = Date.now();
		if (!force && now - this.lastSpeedFetchAt < 10_000) return;
		this.lastSpeedFetchAt = now;
		const res = await apiGet<SpeedBenchPayload>('/admin/bench/speed');
		if (res.ok) {
			this.speedBench = res.data;
			this.speedBenchError = null;
		} else {
			this.speedBenchError = res.message;
		}
	}

	async fetchProfiles(force = false): Promise<void> {
		if (typeof document !== 'undefined' && document.hidden) return;
		if (shouldSkipBackgroundAuxFetch(force, this.authRequired)) return;
		const now = Date.now();
		if (!force && now - this.lastProfilesFetchAt < 15_000) return;
		this.lastProfilesFetchAt = now;
		const res = await apiGet<ProfilesPayload>('/admin/profiles');
		if (res.ok) {
			this.profiles = res.data;
			this.profilesError = null;
		} else {
			this.profilesError = res.message;
		}
	}

	private reconcileLiveFilter(): void {
		if (this.liveNodeFilter !== 'all' && !this.knownNodes.includes(this.liveNodeFilter)) {
			this.liveNodeFilter = 'all';
		}
	}

	private applyWsSnapshot(msg: WsSnapshotMessage): void {
		this.wsAuthenticated = true;
		this.authRequired = false;
		this.connectionState = 'ws_live';

		if (msg.model_details) this.mergeModelDetails(msg.model_details);
		if (msg.slots?.model_details) this.mergeModelDetails(msg.slots.model_details);
		if (msg.live?.model_details) this.mergeModelDetails(msg.live.model_details);

		this.health = msg.health ?? this.health;
		this.slots = msg.slots ?? this.slots;
		const holds = msg.holds ?? msg.queue?.holds ?? [];
		const taskQueue = msg.task_queue ?? msg.queue?.task_queue ?? [];
		this.holds = holds;
		this.taskQueue = taskQueue;
		if (msg.queue) this.queue = { ...msg.queue, holds, task_queue: taskQueue };
		this.host = msg.host ?? null;
		this.nodes = msg.nodes ?? [];
		if (msg.scorecards ?? msg.host?.scorecards) {
			this.scorecards = msg.scorecards ?? msg.host?.scorecards ?? null;
		}
		this.usage = msg.usage ?? this.usage;
		if (msg.live) {
			this.live = msg.live;
			this.liveRestricted = msg.live.enabled === false;
		}
		if (msg.resources) this.resources = msg.resources;
		if (msg.control) {
			this.syncControlSlice(msg.control, false);
		}
		this.reconcileLiveFilter();

		void this.fetchHistory(this.historyRange, false);
		void this.fetchMonitor(false);
		void this.fetchEnergy(this.energyRange, false);
		void this.fetchSpeedBench(false);
		void this.fetchProfiles(false);
	}

	private applyWsLive(msg: WsLiveMessage): void {
		if (msg.model_details) this.mergeModelDetails(msg.model_details);
		this.live = msg;
		this.liveRestricted = msg.enabled === false;
	}

	private startPolling(): void {
		if (typeof document !== 'undefined' && document.hidden) return;
		if (this.pollTimer === null) {
			this.pollTimer = setInterval(() => void this.refreshCore(), 2_000);
		}
	}

	private stopPolling(): void {
		if (this.pollTimer !== null) {
			clearInterval(this.pollTimer);
			this.pollTimer = null;
		}
	}

	private startAuxTimers(): void {
		this.stopAuxTimers();
		this.auxTimers = [
			setInterval(() => void this.fetchHistory(this.historyRange, false), 10_000),
			setInterval(() => void this.fetchMonitor(false), 5_000),
			setInterval(() => void this.fetchEnergy(this.energyRange, false), 10_000),
			setInterval(() => void this.fetchSpeedBench(false), 10_000),
			setInterval(() => void this.fetchProfiles(false), 15_000)
		];
	}

	private stopAuxTimers(): void {
		for (const t of this.auxTimers) clearInterval(t);
		this.auxTimers = [];
	}

	private pauseAll(): void {
		this.stopPolling();
		this.stopAuxTimers();
		this.wsAuthenticated = false;
		this.transport.close();
	}
}

export const gatewayStore = new GatewayStore();
