// dashboard/src/lib/utils/sharding_helpers.ts
import type {
	HealthPayload,
	NodeActiveShardEntry,
	ShardSliceEntry,
	SlotEntry,
	WorkerNodeEntry
} from '../types/gateway';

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
