// dashboard/src/lib/utils/sharding_helpers.ts
import type { CoordinatorShardingPlan } from '../types/control';
import type {
	HealthPayload,
	NodeActiveShardEntry,
	ShardSliceEntry,
	SlotEntry,
	WorkerNodeEntry
} from '../types/gateway';

export interface EditableCoordinatorSlot {
	name: string;
	node: string;
	role: string;
	device: string;
	memory_gib: number;
	max_concurrency: number;
	keep_warm: boolean;
	sharded: boolean;
	shard_nodes: string[];
	allow_cpu_shards: boolean;
	extra: Record<string, unknown>;
}

export function fmtShardBytes(bytes?: number | null): string {
	if (typeof bytes !== 'number' || !Number.isFinite(bytes) || bytes <= 0) return '0 B';
	if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GiB`;
	if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MiB`;
	if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
	return `${Math.round(bytes)} B`;
}

export function parseEditableCoordinatorSlots(raw: unknown): EditableCoordinatorSlot[] {
	if (!Array.isArray(raw)) return [];
	return raw
		.filter((item): item is Record<string, unknown> => Boolean(item && typeof item === 'object'))
		.map((obj, idx) => {
			const {
				name,
				node,
				role,
				device,
				memory_gib,
				max_concurrency,
				keep_warm,
				shard_nodes,
				allow_cpu_shards,
				...rest
			} = obj;
			const parsedShardNodes = Array.isArray(shard_nodes)
				? Array.from(
						new Set(
							shard_nodes
								.map((n) => (typeof n === 'string' ? n.trim() : ''))
								.filter(Boolean)
						)
					)
				: [];
			const sharded = parsedShardNodes.length >= 2;
			const mem = Number(memory_gib);
			const conc = Number(max_concurrency);
			return {
				name: typeof name === 'string' && name.trim() ? name.trim() : `slot${idx + 1}`,
				node: typeof node === 'string' && node.trim() ? node.trim() : 'local',
				role: typeof role === 'string' && role.trim() ? role.trim() : 'general',
				device: typeof device === 'string' && device.trim() ? device.trim() : 'gpu',
				memory_gib: Number.isFinite(mem) && mem > 0 ? mem : 8,
				max_concurrency: Number.isFinite(conc) ? Math.max(1, Math.round(conc)) : 1,
				keep_warm: Boolean(keep_warm),
				sharded,
				shard_nodes: sharded ? parsedShardNodes : [],
				allow_cpu_shards: Boolean(allow_cpu_shards),
				extra: rest
			};
		});
}

export function computePooledShardMemoryGib(
	shardNodes: readonly string[],
	perNodeVramGib?: Record<string, number> | null,
	fallbackGib = 16
): number {
	if (!perNodeVramGib || shardNodes.length === 0) return fallbackGib;
	let sum = 0;
	const seen = new Set<string>();
	for (const rawNode of shardNodes) {
		const n = rawNode.trim();
		if (!n || seen.has(n)) continue;
		seen.add(n);
		const v = perNodeVramGib[n];
		if (typeof v === 'number' && Number.isFinite(v) && v > 0) {
			sum += v;
		}
	}
	return sum > 0 ? Number(sum.toFixed(1)) : fallbackGib;
}

export function buildPooledShardedSlotDraft(
	existing: readonly EditableCoordinatorSlot[],
	plan?: CoordinatorShardingPlan | null,
	workerNames: readonly string[] = []
): EditableCoordinatorSlot {
	const existingNames = new Set(existing.map((s) => s.name.trim()));
	let candidateName = 'cluster-sharded';
	let suffix = 2;
	while (existingNames.has(candidateName)) {
		candidateName = `cluster-sharded-${suffix}`;
		suffix += 1;
	}

	const planNodes = Array.isArray(plan?.shard_nodes)
		? Array.from(new Set(plan.shard_nodes.map((n) => n.trim()).filter(Boolean)))
		: [];
	const fallbackNodes = Array.from(
		new Set(['local', ...workerNames.map((n) => n.trim()).filter((n) => n && n !== 'local')])
	);
	const shardNodes = planNodes.length >= 2 ? planNodes : fallbackNodes;
	const sharded = shardNodes.length >= 2;
	const pooled =
		typeof plan?.pooled_vram_gib === 'number' &&
		Number.isFinite(plan.pooled_vram_gib) &&
		plan.pooled_vram_gib > 0
			? Number(plan.pooled_vram_gib.toFixed(1))
			: computePooledShardMemoryGib(shardNodes, plan?.per_node_vram_gib, 16);

	return {
		name: candidateName,
		node: 'local',
		role: 'reasoning',
		device: 'gpu',
		memory_gib: pooled,
		max_concurrency: 1,
		keep_warm: false,
		sharded,
		shard_nodes: sharded ? shardNodes : [],
		allow_cpu_shards: false,
		extra: {}
	};
}

export function serializeCoordinatorSlots(
	rows: readonly EditableCoordinatorSlot[]
): Array<Record<string, unknown>> {
	return rows.map((r) => {
		const out: Record<string, unknown> = { ...r.extra };
		delete out.shard_nodes;
		delete out.allow_cpu_shards;
		delete out.node;

		out.name = r.name.trim() || 'slot1';
		out.role = r.role.trim() || 'general';
		out.device = r.device || 'gpu';
		out.memory_gib = r.memory_gib;
		out.max_concurrency = r.max_concurrency;
		out.keep_warm = r.keep_warm;

		const cleanShardNodes = Array.from(
			new Set(r.shard_nodes.map((n) => n.trim()).filter(Boolean))
		);
		if (r.sharded && cleanShardNodes.length >= 2) {
			out.shard_nodes = cleanShardNodes;
			out.allow_cpu_shards = Boolean(r.allow_cpu_shards);
		} else {
			out.node = r.node.trim() || 'local';
		}
		return out;
	});
}

export function isCoordinatorAllowlisted(
	allowedCoordinators: readonly string[] | null | undefined,
	coordinatorUuid: string | null | undefined
): boolean {
	const cleanUuid = (coordinatorUuid ?? '').trim().toLowerCase();
	if (!cleanUuid || !Array.isArray(allowedCoordinators)) return false;
	return allowedCoordinators.some(
		(entry) => String(entry ?? '').trim().toLowerCase() === cleanUuid
	);
}

export interface ShardedSliceView {
	node: string;
	state: 'healthy' | 'down';
	sharePct: number;
	widthPct: number;
	layerLabel: string;
	allocatedGib: number | null;
	cacheEnabled: boolean;
}

export interface ShardedModelCardView {
	slot: string;
	model: string | null;
	state: string;
	runtime: string;
	experimental: boolean;
	totalLayers: number | null;
	linkBadge: string | null;
	linkWarning: string | null;
	slices: ShardedSliceView[];
}

function formatLayerRange(
	layerStart: number | null | undefined,
	layerEnd: number | null | undefined,
	sharePct: number
): string {
	if (
		typeof layerStart === 'number' &&
		Number.isFinite(layerStart) &&
		typeof layerEnd === 'number' &&
		Number.isFinite(layerEnd)
	) {
		return `L${layerStart}-${layerEnd}`;
	}
	return `${sharePct.toFixed(1)}%`;
}

function normalizeWidths(shares: readonly number[]): number[] {
	if (shares.length === 0) return [];
	const clamped = shares.map((s) => (Number.isFinite(s) && s > 0 ? s : 0));
	const sum = clamped.reduce((acc, v) => acc + v, 0);
	if (sum <= 0) {
		const even = 100 / shares.length;
		return shares.map(() => Number(even.toFixed(2)));
	}
	return clamped.map((v) => Number(((v / sum) * 100).toFixed(2)));
}

export function formatActiveNodeShardLabel(entry: NodeActiveShardEntry): string {
	const range = formatLayerRange(entry.layer_start, entry.layer_end, entry.share_pct ?? 0);
	const exp = entry.experimental ? ' [exp]' : '';
	return `shard: ${entry.model} ${range} (${Number(entry.share_pct ?? 0).toFixed(0)}%)${exp}`;
}

export function extractShardedModels(
	slots: readonly SlotEntry[] | null | undefined,
	health: HealthPayload | null | undefined,
	workers: readonly WorkerNodeEntry[] | null | undefined
): ShardedModelCardView[] {
	const downWorkers = new Set<string>();
	for (const w of workers ?? []) {
		if (w && w.name && (w.state === 'down' || w.enabled === false)) {
			downWorkers.add(w.name);
		}
	}

	if (slots && slots.length > 0) {
		const shardedSlots = slots.filter(
			(s) =>
				Boolean(s) &&
				(s.sharded === true ||
					s.execution_mode === 'sharded' ||
					(Array.isArray(s.shard_nodes) && s.shard_nodes.length >= 2))
		);
		if (shardedSlots.length > 0) {
			return shardedSlots.map((s) => {
				const plan = s.shard_plan ?? null;
				const rawSlices: readonly ShardSliceEntry[] = plan?.slices ?? [];
				let slices: ShardedSliceView[];
				if (rawSlices.length > 0) {
					const widths = normalizeWidths(rawSlices.map((sl) => sl.share_pct ?? 0));
					slices = rawSlices.map((sl, idx) => {
						const node = sl.node || 'local';
						const isDown =
							sl.state === 'down' || (node !== 'local' && downWorkers.has(node));
						const pct = Number(sl.share_pct ?? 0);
						return {
							node,
							state: isDown ? 'down' : 'healthy',
							sharePct: pct,
							widthPct: widths[idx] ?? 0,
							layerLabel: formatLayerRange(sl.layer_start, sl.layer_end, pct),
							allocatedGib:
								typeof sl.allocated_gib === 'number' && Number.isFinite(sl.allocated_gib)
									? sl.allocated_gib
									: null,
							cacheEnabled: Boolean(sl.cache_enabled)
						};
					});
				} else {
					const nodeList: readonly string[] =
						s.shard_nodes && s.shard_nodes.length > 0 ? s.shard_nodes : ['local'];
					const evenPct = Number((100 / nodeList.length).toFixed(1));
					const widths = normalizeWidths(nodeList.map(() => evenPct));
					slices = nodeList.map((node, idx) => ({
						node,
						state: node !== 'local' && downWorkers.has(node) ? 'down' : 'healthy',
						sharePct: evenPct,
						widthPct: widths[idx] ?? 0,
						layerLabel: `${evenPct.toFixed(1)}%`,
						allocatedGib: null,
						cacheEnabled: false
					}));
				}
				return {
					slot: s.name,
					model: s.model ?? null,
					state: s.state || 'empty',
					runtime: plan?.runtime || s.runtime || 'llamacpp',
					experimental: Boolean(plan?.experimental),
					totalLayers:
						typeof plan?.total_layers === 'number' ? plan.total_layers : null,
					linkBadge: plan?.link_badge ?? null,
					linkWarning: plan?.link_warning ?? null,
					slices
				};
			});
		}
	}

	const pubList = health?.sharded_models ?? [];
	if (pubList.length > 0) {
		return pubList.map((entry) => {
			const rawShards = entry.shards ?? [];
			const widths = normalizeWidths(rawShards.map((sh) => sh.share_pct ?? 0));
			const slices: ShardedSliceView[] = rawShards.map((sh, idx) => {
				const node = sh.node || 'local';
				const pct = Number(sh.share_pct ?? 0);
				const isDown =
					sh.state === 'down' || (node !== 'local' && downWorkers.has(node));
				return {
					node,
					state: isDown ? 'down' : 'healthy',
					sharePct: pct,
					widthPct: widths[idx] ?? 0,
					layerLabel: formatLayerRange(sh.layer_start, sh.layer_end, pct),
					allocatedGib: null,
					cacheEnabled: false
				};
			});
			return {
				slot: entry.slot,
				model: entry.model,
				state: entry.state || 'ready',
				runtime: entry.runtime || 'llamacpp',
				experimental: Boolean(entry.experimental),
				totalLayers:
					typeof entry.total_layers === 'number' ? entry.total_layers : null,
				linkBadge: null,
				linkWarning: null,
				slices
			};
		});
	}

	return [];
}
