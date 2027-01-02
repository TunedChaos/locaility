// dashboard/tests/sharding.test.mjs
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
	buildPooledShardedSlotDraft,
	computePooledShardMemoryGib,
	extractShardedModels,
	formatActiveNodeShardLabel,
	isCoordinatorAllowlisted,
	parseEditableCoordinatorSlots,
	serializeCoordinatorSlots
} from '../src/lib/utils/sharding_helpers.ts';
import { formatTierBadge } from '../src/lib/utils/view_helpers.ts';

const SRC_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src');
const readSrc = (rel) => fs.readFileSync(path.join(SRC_DIR, rel), 'utf8');

test('coordinator sharding slot helpers parse, sum pooled VRAM, and preserve extra slot fields', () => {
	const parsed = parseEditableCoordinatorSlots([
		{ name: 'local-gpu', node: 'local', role: 'general', device: 'gpu', memory_gib: 22, max_concurrency: 1, uuid: 'u1', gpus: [0] },
		{ name: 'cluster-sharded', role: 'reasoning', device: 'gpu', memory_gib: 28, max_concurrency: 1, shard_nodes: ['local', 'worker-a'], allow_cpu_shards: false, uuid: 'u2' }
	]);
	assert.equal(parsed.length, 2);
	assert.equal(parsed[0].sharded, false);
	assert.equal(parsed[1].sharded, true);
	assert.deepEqual(parsed[1].shard_nodes, ['local', 'worker-a']);

	assert.equal(computePooledShardMemoryGib(['local', 'worker-a'], { local: 22, 'worker-a': 6 }, 16), 28);
	const draft = buildPooledShardedSlotDraft(
		[parsed[0]],
		{ coordinator_uuid: 'c1', pooled_vram_gib: 28, shard_nodes: ['local', 'worker-a'], per_node_vram_gib: { local: 22, 'worker-a': 6 } },
		['worker-a']
	);
	assert.equal(draft.name, 'cluster-sharded');
	assert.equal(draft.sharded, true);
	assert.equal(draft.memory_gib, 28);
	assert.deepEqual(draft.shard_nodes, ['local', 'worker-a']);

	const serialized = serializeCoordinatorSlots([parsed[0], draft]);
	assert.deepEqual(serialized[0].gpus, [0]);
	assert.deepEqual(serialized[1].shard_nodes, ['local', 'worker-a']);
	assert.equal(serialized[1].allow_cpu_shards, false);

	assert.equal(isCoordinatorAllowlisted(['00000000-0000-4000-8000-000000000701'], '00000000-0000-4000-8000-000000000701'), true);
	assert.equal(isCoordinatorAllowlisted([], '00000000-0000-4000-8000-000000000701'), false);
});

test('Control Panel and /models wire Mode B slot builder, worker security badges, SSH authorize, and sharded fit filters', () => {
	const coordCard = readSrc('lib/components/control/CoordinatorSlotsShardingCard.svelte');
	for (const pat of [/id="ctrl-models-slots-sharding"/, /data-testid="add-pooled-sharded-slot"/, /allow_cpu_shards/, /\bmin-w-0\b/, /\[overflow-wrap:anywhere\]/]) {
		assert.match(coordCard, pat);
	}
	assert.match(readSrc('lib/components/control/ModelsCleanupPanel.svelte'), /CoordinatorSlotsShardingCard/);
	assert.match(readSrc('lib/utils/nav_sections_data.ts'), /ctrl-models-slots-sharding/);

	const workerCard = readSrc('lib/components/control/WorkerSlotsHardwareCard.svelte');
	for (const pat of [/allowed_coordinators/, /rpc_server_available/, /allow_experimental_distributed/, /rpc_cache_bytes/]) {
		assert.match(workerCard, pat);
	}
	assert.match(readSrc('lib/components/control/NodesControlPanel.svelte'), /authorize_sharding/);
	assert.match(readSrc('lib/components/nodes/NodeWizardModal.svelte'), /allowed_coordinators|Mode B/);

	assert.match(readSrc('lib/components/models/ScorecardsTable.svelte'), /'sharded'/);
	assert.match(readSrc('lib/components/models/FleetFitCalibratePanel.svelte'), /'sharded'/);
	assert.match(readSrc('lib/components/models/ModelFinderPanel.svelte'), /sharded/);
	assert.match(readSrc('lib/components/models/ModelDownloadPlanCard.svelte'), /fit_mode/);
	assert.match(readSrc('lib/components/models/ModelPrunePanel.svelte'), /rpc_cache_reclaimable_bytes/);
});

test('ShardedModelsCard, SlotsTable, NodeCard, and /nodes wire sharded UI with strict containment', () => {
	const card = readSrc('lib/components/nodes/ShardedModelsCard.svelte');
	for (const pat of [/id="sharded-models"/, /sharded-layer-bar/, /sharded-experimental-chip/, /sharded-link-warning/, /\bmin-w-0\b/, /\[overflow-wrap:anywhere\]/, /<span class="min-w-0 truncate">/, /!sl\.layerLabel\.endsWith\('%'\)/]) {
		assert.match(card, pat);
	}
	assert.match(readSrc('lib/components/nodes/SlotsTable.svelte'), /shard_nodes[\s\S]*shard_plan\?\.experimental|shard_plan\?\.experimental[\s\S]*shard_nodes/);
	const nodeCard = readSrc('lib/components/nodes/NodeCard.svelte');
	assert.match(nodeCard, /data-testid="node-active-shard"[\s\S]*\bh-auto\b[\s\S]*formatActiveNodeShardLabel/);
	assert.match(readSrc('routes/nodes/+page.svelte'), /ShardedModelsCard[\s\S]*sharded-models/);
	assert.match(formatActiveNodeShardLabel({ slot: 's1', model: 'qwen-72b', runtime: 'sglang', experimental: true, share_pct: 25, layer_start: 48, layer_end: 63 }), /shard: qwen-72b L48-63 \(25%\) \[exp\]/);
});

test('formatTierBadge classifies sharded execution mode', () => {
	const badge = formatTierBadge('sharded');
	assert.equal(badge.label, 'SHARDED');
	assert.match(badge.classes, /dev-sharded/);
});

test('extractShardedModels builds proportional layer views from /admin/slots and marks down nodes', () => {
	const slots = [
		{
			name: 'local-gpu',
			node: 'local',
			device: 'gpu',
			execution_mode: 'gpu',
			model: 'small-8b',
			state: 'ready',
			in_flight: 0,
			idle_for_s: 5
		},
		{
			name: 'cluster-sharded',
			node: 'local',
			device: 'gpu',
			execution_mode: 'sharded',
			sharded: true,
			shard_nodes: ['local', 'worker-a'],
			model: 'qwen-72b',
			state: 'ready',
			in_flight: 1,
			idle_for_s: 0,
			shard_plan: {
				runtime: 'llamacpp',
				experimental: false,
				total_layers: 64,
				link_badge: '1GbE',
				link_speed_mbps: 1000,
				link_warning: '1GbE link adds ~2.5 ms/token cross-node hop latency',
				slices: [
					{
						node: 'local',
						device: 'gpu',
						allocated_gib: 18.0,
						share_pct: 75.0,
						layer_start: 0,
						layer_end: 47,
						cache_enabled: false,
						state: 'healthy'
					},
					{
						node: 'worker-a',
						device: 'gpu',
						allocated_gib: 6.0,
						share_pct: 25.0,
						layer_start: 48,
						layer_end: 63,
						cache_enabled: true,
						state: 'down'
					}
				]
			}
		}
	];
	const cards = extractShardedModels(slots, null, [{ name: 'worker-a', state: 'down' }]);
	assert.equal(cards.length, 1);
	assert.equal(cards[0].model, 'qwen-72b');
	assert.equal(cards[0].linkBadge, '1GbE');
	assert.match(cards[0].linkWarning ?? '', /1GbE/);
	assert.equal(cards[0].slices.length, 2);
	assert.equal(cards[0].slices[0].layerLabel, 'L0-47');
	assert.equal(cards[0].slices[1].layerLabel, 'L48-63');
	assert.equal(cards[0].slices[1].state, 'down');
	assert.equal(cards[0].slices[1].cacheEnabled, true);
});

test('extractShardedModels falls back to public /health.sharded_models when unauthenticated', () => {
	const health = {
		status: 'ok',
		version: '0.41.0',
		slots: 2,
		queued: 0,
		running: 1,
		idle_timeout_s: 900,
		nodes: 1,
		sharded_models: [
			{
				model: 'deepseek-exp',
				slot: 'sglang-cluster',
				state: 'ready',
				runtime: 'sglang',
				experimental: true,
				total_layers: null,
				shards: [
					{ node: 'local', layer_start: null, layer_end: null, share_pct: 50.0, state: 'healthy' },
					{
						node: 'worker-a',
						layer_start: null,
						layer_end: null,
						share_pct: 50.0,
						state: 'healthy'
					}
				]
			}
		]
	};
	const cards = extractShardedModels(null, health, []);
	assert.equal(cards.length, 1);
	assert.equal(cards[0].experimental, true);
	assert.equal(cards[0].runtime, 'sglang');
	assert.equal(cards[0].slices[0].layerLabel, '50.0%');
});
