// dashboard/src/lib/utils/view_helpers.ts
import type { ExecutionLock } from '../types/control';
import type {
	CpuCapsSummary,
	LiveSlotEntry,
	NodeHardware,
	NodeStorageVolume,
	ProfilePricing,
	UpcomingEntry
} from '../types/gateway';

export type ExecutionTierId = 'gpu' | 'hybrid' | 'cpu' | 'nvme' | 'sharded';

export function normalizeExecutionTier(raw?: string | null): ExecutionTierId {
	const clean = (raw ?? 'gpu').trim().toLowerCase();
	if (clean === 'sharded' || clean === 'mode-b' || clean === 'mode_b') return 'sharded';
	if (clean === 'nvme' || clean === 'nvme-offload' || clean === 'nvme_offload') return 'nvme';
	if (clean === 'hybrid' || clean === 'gpu-ram-hybrid' || clean === 'gpu_ram_hybrid') {
		return 'hybrid';
	}
	if (clean === 'cpu') return 'cpu';
	return 'gpu';
}

export function formatTierBadge(raw?: string | null): {
	tier: ExecutionTierId;
	label: 'GPU' | 'HYBRID' | 'CPU' | 'NVMe' | 'SHARDED';
	classes: string;
} {
	const tier = normalizeExecutionTier(raw);
	switch (tier) {
		case 'sharded':
			return {
				tier,
				label: 'SHARDED',
				classes: 'dev-sharded border-primary/45 bg-primary/15 text-primary'
			};
		case 'hybrid':
			return {
				tier,
				label: 'HYBRID',
				classes: 'dev-hybrid border-info/45 bg-info/15 text-info'
			};
		case 'cpu':
			return {
				tier,
				label: 'CPU',
				classes: 'dev-cpu border-warning/45 bg-warning/15 text-warning'
			};
		case 'nvme':
			return {
				tier,
				label: 'NVMe',
				classes: 'dev-nvme border-secondary/45 bg-secondary/15 text-secondary'
			};
		default:
			return {
				tier: 'gpu',
				label: 'GPU',
				classes: 'dev-gpu border-success/45 bg-success/15 text-success'
			};
	}
}

export function summarizeCpuSimd(caps?: CpuCapsSummary | null): string[] {
	if (!caps || typeof caps !== 'object') return [];
	const out: string[] = [];
	if (caps.amx_int8 || caps.amx_tile) out.push('AMX');
	if (caps.avx512_vnni) out.push('AVX-512 VNNI');
	else if (caps.avx512_bf16) out.push('AVX-512 BF16');
	else if (caps.avx512f) out.push('AVX-512');
	else if (caps.avx2) out.push('AVX2');
	if (caps.neon) {
		if (caps.i8mm) out.push('NEON+I8MM');
		else if (caps.dotprod) out.push('NEON+DOT');
		else out.push('NEON');
	}
	if (typeof caps.numa_nodes === 'number' && caps.numa_nodes > 1) {
		out.push(`${caps.numa_nodes} NUMA`);
	}
	if (typeof caps.est_ram_bw_gb_s === 'number' && caps.est_ram_bw_gb_s > 0) {
		out.push(`~${Math.round(caps.est_ram_bw_gb_s)} GB/s RAM`);
	}
	return out;
}

export function summarizeStorageVolumes(
	vols?: readonly NodeStorageVolume[] | null
): Array<{ key: string; label: string; isSlow: boolean }> {
	if (!Array.isArray(vols) || vols.length === 0) return [];
	const seen = new Set<string>();
	const out: Array<{ key: string; label: string; isSlow: boolean }> = [];
	for (const v of vols) {
		if (!v || typeof v !== 'object') continue;
		const dev = (v.device || v.path || 'disk').trim();
		if (!dev || seen.has(dev)) continue;
		seen.add(dev);
		const tierRaw = (v.tier || 'unknown').toLowerCase();
		const tierLabel =
			tierRaw === 'nvme'
				? 'NVMe'
				: tierRaw === 'sata_ssd'
					? 'SATA SSD'
					: tierRaw === 'rotational_hdd'
						? 'HDD'
						: tierRaw === 'network_fs'
							? 'NetFS'
							: 'Disk';
		const bw =
			typeof v.est_read_mb_s === 'number' && v.est_read_mb_s > 0
				? ` ${Math.round(v.est_read_mb_s)} MB/s`
				: '';
		const isSlow = Boolean(
			v.rotational || tierRaw === 'rotational_hdd' || tierRaw === 'network_fs'
		);
		out.push({
			key: dev,
			label: `${tierLabel} ${dev}${bw}`,
			isSlow
		});
	}
	return out;
}

function compareNodes(a: string, b: string): number {
	if (a === b) return 0;
	if (a === 'local') return -1;
	if (b === 'local') return 1;
	return a.localeCompare(b);
}

export interface UpcomingUiState {
	expanded: boolean;
	userCollapsed: boolean;
	prevTotal: number;
	selectedRequestId: string | null;
	pendingCancelId: string | null;
	promptExpanded: boolean;
}

export const INITIAL_UPCOMING_STATE: UpcomingUiState = {
	expanded: false,
	userCollapsed: false,
	prevTotal: 0,
	selectedRequestId: null,
	pendingCancelId: null,
	promptExpanded: false
};

export function trimTextLines(text: string, maxLines = 500): { text: string; trimmedLines: number } {
	const cap = Number.isFinite(maxLines) && maxLines > 0 ? Math.floor(maxLines) : 500;
	if (!text) return { text: '', trimmedLines: 0 };
	const parts = text.split('\n');
	const trailing = parts.length > 0 && parts[parts.length - 1] === '';
	const body = trailing ? parts.slice(0, -1) : parts;
	if (body.length <= cap) return { text, trimmedLines: 0 };
	const trimmedLines = body.length - cap;
	return { text: body.slice(trimmedLines).join('\n') + (trailing ? '\n' : ''), trimmedLines };
}

export function isScrolledAboveBottom(
	scrollHeight: number,
	scrollTop: number,
	clientHeight: number,
	thresholdPx = 24
): boolean {
	if (!Number.isFinite(scrollHeight) || !Number.isFinite(scrollTop) || !Number.isFinite(clientHeight)) {
		return false;
	}
	return scrollHeight - scrollTop - clientHeight > thresholdPx;
}

export function groupLiveSlotsByNode(
	slots: readonly LiveSlotEntry[],
	filter: string
): {
	byNode: Map<string, LiveSlotEntry[]>;
	feedNodes: string[];
	sectioned: boolean;
	flatSlots: LiveSlotEntry[];
	emptyMessage: string;
} {
	const byNode = new Map<string, LiveSlotEntry[]>();
	for (const s of slots) {
		if (!s || !s.slot) continue;
		const node = s.node && s.node.trim() ? s.node.trim() : 'local';
		const list = byNode.get(node);
		if (list) list.push(s);
		else byNode.set(node, [s]);
	}
	const feedNodes = Array.from(byNode.entries())
		.filter(([, list]) => list.length > 0)
		.map(([n]) => n)
		.sort(compareNodes);
	const activeFilter = filter || 'all';
	const sectioned = activeFilter === 'all' && feedNodes.length > 1;
	let flatSlots: LiveSlotEntry[] = [];
	if (!sectioned) {
		if (activeFilter === 'all') {
			for (const list of byNode.values()) flatSlots = flatSlots.concat(list);
			flatSlots.sort((a, b) => (a.slot || '').localeCompare(b.slot || ''));
		} else {
			flatSlots = [...(byNode.get(activeFilter) ?? [])];
		}
	}
	let emptyMessage = '';
	if (activeFilter !== 'all' && (byNode.get(activeFilter)?.length ?? 0) === 0) {
		emptyMessage = `No active feeds on ${activeFilter}.`;
	} else if (activeFilter === 'all' && feedNodes.length === 0) {
		emptyMessage = 'No models actively serving.';
	}
	return { byNode, feedNodes, sectioned, flatSlots, emptyMessage };
}

export function reconcileUpcomingState(
	prev: UpcomingUiState,
	upcomingIds: readonly string[],
	interruptedCount: number,
	liveAllowed: boolean
): UpcomingUiState {
	if (!liveAllowed) return { ...INITIAL_UPCOMING_STATE };
	const total = upcomingIds.length + Math.max(0, interruptedCount);
	let { expanded, userCollapsed, selectedRequestId, pendingCancelId, promptExpanded } = prev;
	if (total === 0) {
		if (prev.prevTotal > 0) expanded = false;
		userCollapsed = false;
		selectedRequestId = null;
		pendingCancelId = null;
		promptExpanded = false;
	} else if ((prev.prevTotal === 0 || !expanded) && !userCollapsed) {
		expanded = true;
	}
	if (selectedRequestId === null || !upcomingIds.includes(selectedRequestId)) {
		selectedRequestId = upcomingIds[0] ?? null;
		pendingCancelId = null;
		promptExpanded = false;
	} else if (pendingCancelId !== null && pendingCancelId !== selectedRequestId) {
		pendingCancelId = null;
	}
	return { expanded, userCollapsed, prevTotal: total, selectedRequestId, pendingCancelId, promptExpanded };
}

export function formatUpcomingWait(ms: number | null | undefined): string {
	const s = Math.max(0, Math.round((Number(ms) || 0) / 1000));
	return s >= 60 ? `${Math.floor(s / 60)}m ${s % 60}s` : `${s}s`;
}

export function formatPromptSnippet(
	entry: { prompt_preview?: string | null; prompt?: string | null } | null | undefined
): string {
	const raw = String(entry?.prompt_preview || entry?.prompt || '').replace(/\s+/g, ' ').trim();
	return raw.length > 84 ? `${raw.slice(0, 84)}...` : raw;
}

export function formatUpcomingMetaLabel(
	entry: { agent?: string | null; task?: string | null } | null | undefined
): string {
	return [entry?.agent, entry?.task].filter(Boolean).join('/');
}

export function formatUpcomingHeaderLabel(queuedCount: number, interruptedCount: number): string {
	return `Upcoming (${queuedCount} queued${interruptedCount > 0 ? `, ${interruptedCount} interrupted` : ''})`;
}

export function formatUpcomingOptionLabel(entry: UpcomingEntry, index: number): string {
	const pos = entry.position != null ? entry.position : index + 1;
	const who = formatUpcomingMetaLabel(entry);
	const snip = formatPromptSnippet(entry);
	return (
		`#${pos} | ${entry.model || '?'} | ${formatUpcomingWait(entry.wait_ms)}` +
		(who ? ` | ${who}` : '') +
		(snip ? ` | ${snip}` : '')
	);
}

export interface UtilityRateInput {
	costPerKwh: string | number;
	currency: string;
	tareW?: string | number | null;
	nominalWatts?: string | number | null;
}

export type UtilityRateResult =
	| {
			ok: true;
			directPayload: {
				cost_per_kwh: number;
				currency: string;
				tare_w: number | null;
				nominal_watts: number | null;
			};
			configPatch: {
				'energy.cost_per_kwh': number;
				'energy.currency': string;
				'energy.ups.tare_w': number | null;
				'energy.ups.nominal_watts': number | null;
			};
	  }
	| { ok: false; error: string };

function parseOptionalFloat(
	v: string | number | null | undefined
): { ok: true; value: number | null } | { ok: false } {
	if (v === null || v === undefined) return { ok: true, value: null };
	if (typeof v === 'number') return Number.isFinite(v) ? { ok: true, value: v } : { ok: false };
	const trimmed = v.trim();
	if (!trimmed) return { ok: true, value: null };
	const num = Number(trimmed);
	return Number.isFinite(num) ? { ok: true, value: num } : { ok: false };
}

export function normalizeUtilityRateInput(raw: UtilityRateInput): UtilityRateResult {
	const costParsed = parseOptionalFloat(raw.costPerKwh);
	if (!costParsed.ok || costParsed.value === null || costParsed.value < 0 || costParsed.value > 10) {
		return { ok: false, error: 'Electricity price ($/kWh) must be between 0.0 and 10.0.' };
	}
	const currency = (raw.currency ?? '').trim().toUpperCase();
	if (!/^[A-Z]{3}$/.test(currency)) {
		return { ok: false, error: 'Currency must be a 3-letter code (for example USD, CAD, EUR, GBP).' };
	}
	const tareParsed = parseOptionalFloat(raw.tareW);
	if (!tareParsed.ok || (tareParsed.value !== null && (tareParsed.value < 0 || tareParsed.value > 10_000))) {
		return { ok: false, error: 'UPS tare offset (W) must be empty or between 0 and 10000.' };
	}
	const nominalParsed = parseOptionalFloat(raw.nominalWatts);
	if (
		!nominalParsed.ok ||
		(nominalParsed.value !== null && (nominalParsed.value <= 0 || nominalParsed.value > 20_000))
	) {
		return { ok: false, error: 'UPS nominal power (W) must be empty or greater than 0.' };
	}
	return {
		ok: true,
		directPayload: {
			cost_per_kwh: costParsed.value,
			currency,
			tare_w: tareParsed.value,
			nominal_watts: nominalParsed.value
		},
		configPatch: {
			'energy.cost_per_kwh': costParsed.value,
			'energy.currency': currency,
			'energy.ups.tare_w': tareParsed.value,
			'energy.ups.nominal_watts': nominalParsed.value
		}
	};
}

export function extractSpeedEnergyMetrics(details: unknown): {
	wallW: number | null;
	jPerTok: number | null;
} {
	if (!details || typeof details !== 'object') return { wallW: null, jPerTok: null };
	const root = details as Record<string, unknown>;
	const energyObj =
		root.energy && typeof root.energy === 'object' ? (root.energy as Record<string, unknown>) : null;
	const pickNum = (...vals: unknown[]): number | null => {
		for (const c of vals) if (typeof c === 'number' && Number.isFinite(c)) return c;
		return null;
	};
	return {
		wallW: pickNum(energyObj?.wall_w, energyObj?.avg_wall_w, root.wall_w, root.avg_wall_w),
		jPerTok: pickNum(energyObj?.j_per_tok, energyObj?.joules_per_tok, root.j_per_tok, root.joules_per_tok)
	};
}

export function formatProfileTokens(n: number | null | undefined): string {
	if (n === null || n === undefined) return '-';
	const v = Number(n);
	if (!Number.isFinite(v)) return '-';
	if (v >= 1024 && v % 1024 === 0) return `${v / 1024}K`;
	return String(Math.round(v));
}

export function formatProfilePrice(pricing?: ProfilePricing | null): string {
	if (!pricing) return '-';
	const i = pricing.input_usd_per_1m;
	const o = pricing.output_usd_per_1m;
	if (i === null || i === undefined || o === null || o === undefined) return '-';
	return `$${Number(i).toFixed(2)}/$${Number(o).toFixed(2)}`;
}

export function dedupeSlots(slots?: readonly string[] | null): string[] {
	const seen = new Set<string>();
	const out: string[] = [];
	for (const s of slots ?? []) {
		if (s && !seen.has(s)) {
			seen.add(s);
			out.push(s);
		}
	}
	return out;
}

export function formatHardwareSummary(hw?: NodeHardware | null): { text: string; unverified: boolean } {
	if (!hw || typeof hw !== 'object') return { text: '', unverified: false };
	const parts: string[] = [];
	const gpus = hw.gpu_count ?? 0;
	if (gpus > 0) {
		const gmem = hw.vram_total_gib ?? hw.gpu_budget_gib ?? 0;
		parts.push(`${gpus} GPU${gpus === 1 ? '' : 's'}${gmem > 0 ? ` ${gmem.toFixed(0)} GiB` : ''}`);
	}
	if ((hw.cpu_count ?? 0) > 0) parts.push(`${hw.cpu_count} CPU`);
	if ((hw.ram_total_gib ?? 0) > 0) parts.push(`${hw.ram_total_gib!.toFixed(0)} GiB RAM`);
	if ((hw.disk_free_gib ?? 0) > 0) parts.push(`${hw.disk_free_gib!.toFixed(0)} GiB free`);
	if (parts.length === 0) return { text: '', unverified: false };
	return { text: parts.join(', '), unverified: !hw.verified };
}

export function locksForNode(nodeName: string, locks: readonly ExecutionLock[]): ExecutionLock[] {
	return locks.filter((l) => {
		if (nodeName === 'local') {
			return l.scope === 'local_host' || (l.scope === 'node' && l.target === 'local');
		}
		return l.scope === 'node' && l.target === nodeName;
	});
}

export function locksForSlot(
	slotName: string,
	nodeName: string | undefined,
	modelName: string | null,
	locks: readonly ExecutionLock[]
): ExecutionLock[] {
	return locks.filter((l) => {
		if (l.scope === 'slot' && l.target === slotName) return true;
		if (modelName && l.scope === 'model' && l.target === modelName) return true;
		return Boolean(nodeName && nodeName !== 'local' && l.scope === 'node' && l.target === nodeName);
	});
}

export function locksForModel(modelName: string, locks: readonly ExecutionLock[]): ExecutionLock[] {
	return locks.filter((l) => l.scope === 'model' && l.target === modelName);
}

export function computeStreamDelta(
	prev: string,
	next: string
): { mode: 'noop' | 'append' | 'replace'; suffix: string } {
	if (prev === next) return { mode: 'noop', suffix: '' };
	if (prev.length > 0 && next.length > prev.length && next.startsWith(prev)) {
		return { mode: 'append', suffix: next.slice(prev.length) };
	}
	return { mode: 'replace', suffix: next };
}

export function extractBlockedDownloadPlan<T>(raw: unknown): T | null {
	if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
	const obj = raw as Record<string, unknown>;
	if (obj.error !== undefined && obj.error !== null) return null;
	if (Array.isArray(obj.blocked) || typeof obj.fits === 'boolean') {
		return obj as unknown as T;
	}
	return null;
}

export function extractRoleChallengers<T>(
	group: { candidates?: T[]; challengers?: T[] } | null | undefined
): T[] {
	return group?.candidates ?? group?.challengers ?? [];
}

export function resolveUtilityRateDefaults(
	energyCfg:
		| {
				cost_per_kwh?: number | null;
				currency?: string | null;
				ups?: { tare_w?: number | null; nominal_watts?: number | null } | null;
		  }
		| null
		| undefined,
	rawServerConfig: Record<string, unknown> | null | undefined
): { costPerKwh: string; currency: string; tareW: string; nominalWatts: string } {
	const rawEnergy =
		rawServerConfig?.energy && typeof rawServerConfig.energy === 'object'
			? (rawServerConfig.energy as Record<string, unknown>)
			: null;
	const rawUps =
		rawEnergy?.ups && typeof rawEnergy.ups === 'object'
			? (rawEnergy.ups as Record<string, unknown>)
			: null;

	const numOr = (a: unknown, b: unknown, fallback: string): string => {
		if (typeof a === 'number' && Number.isFinite(a)) return String(a);
		if (typeof b === 'number' && Number.isFinite(b)) return String(b);
		return fallback;
	};

	const rawCur =
		typeof energyCfg?.currency === 'string' && energyCfg.currency.trim()
			? energyCfg.currency
			: typeof rawEnergy?.currency === 'string' && rawEnergy.currency.trim()
				? rawEnergy.currency
				: 'USD';

	return {
		costPerKwh: numOr(energyCfg?.cost_per_kwh, rawEnergy?.cost_per_kwh, '0'),
		currency: rawCur.trim().toUpperCase(),
		tareW: numOr(energyCfg?.ups?.tare_w, rawUps?.tare_w, ''),
		nominalWatts: numOr(energyCfg?.ups?.nominal_watts, rawUps?.nominal_watts, '')
	};
}

export interface ParsedBatchTask {
	batchId: string | null;
	subtaskId: string;
	raw: string;
}

export function parseBatchTaskId(task: string | null | undefined): ParsedBatchTask | null {
	const raw = typeof task === 'string' ? task.trim() : '';
	if (!raw) return null;
	const colon = raw.indexOf(':');
	if (colon > 0 && colon < raw.length - 1) {
		const batchId = raw.slice(0, colon).trim();
		const subtaskId = raw.slice(colon + 1).trim();
		if (batchId && subtaskId && !/\s/.test(batchId) && !/\s/.test(subtaskId)) {
			return { batchId, subtaskId, raw };
		}
	}
	return { batchId: null, subtaskId: raw, raw };
}

export function batchHoldCounts(
	holds: ReadonlyArray<{ task?: string | null }>
): Record<string, number> {
	const counts: Record<string, number> = {};
	for (const h of holds) {
		const parsed = parseBatchTaskId(h?.task);
		if (parsed?.batchId) {
			counts[parsed.batchId] = (counts[parsed.batchId] ?? 0) + 1;
		}
	}
	return counts;
}

export function batchQueuedRequestIds(
	entries: ReadonlyArray<{ request_id: string; task?: string | null }>,
	batchId: string | null | undefined
): string[] {
	if (!batchId) return [];
	const out: string[] = [];
	for (const item of entries) {
		const parsed = parseBatchTaskId(item?.task);
		if (parsed?.batchId === batchId && item.request_id) {
			out.push(item.request_id);
		}
	}
	return out;
}
