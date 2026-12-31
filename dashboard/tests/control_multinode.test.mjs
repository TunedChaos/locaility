// dashboard/tests/control_multinode.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
	adaptTabForTargetSwitch,
	buildControlUrlSearch,
	controlApiPathsForTarget,
	dirtyCountsByTarget,
	emptyDeviceDraftBucket,
	filterControlItemsForTarget,
	getOrInitDeviceDraftBucket,
	isCoordinatorOnlyTab,
	isNodesLoadedForTargetResolution,
	locksForTargetConfigPath,
	resolveLegacyWorkerUpdateMode,
	resolveTargetNodeFromUrl,
	setDeviceDraftBucket,
	updateDraftPatch,
	updateDraftPref
} from '../src/lib/utils/control_helpers.ts';

const SAMPLE_LOCAL_STATE = {
	config: {
		runtime: 'llama.cpp',
		default_model: 'qwen4',
		threads: 8,
		gateway: {
			host: '127.0.0.1',
			port: 18765,
			idle_timeout_s: 900
		},
		energy: {
			enabled: true,
			cost_per_kwh: 0.14
		}
	},
	setup_options: [],
	preferences: [
		{
			id: 'cloud_fallback',
			label: 'Cloud fallback',
			current: 'ask',
			default: 'ask',
			choices: ['ask', 'allow', 'never'],
			status: 'answered'
		}
	],
	locks: [],
	staged: [],
	recent: [],
	backups: [],
	restart_required: false
};

test('per-device draft buckets isolate local and remote worker edits and tally dirty counts per device', () => {
	const workerState = {
		...SAMPLE_LOCAL_STATE,
		config: {
			runtime: 'llama.cpp',
			threads: 6,
			energy: { cost_per_kwh: 0.16, ups: { enabled: true } }
		},
		setup_options: [],
		preferences: []
	};
	const statesByTarget = {
		local: SAMPLE_LOCAL_STATE,
		'worker-3900x': workerState
	};

	let buckets = {};
	const localBucket = getOrInitDeviceDraftBucket(buckets, 'local');
	assert.deepEqual(localBucket, emptyDeviceDraftBucket());

	// Edit local idle_timeout_s + cloud_fallback preference
	buckets = setDeviceDraftBucket(buckets, 'local', {
		...localBucket,
		draftPatch: updateDraftPatch(
			SAMPLE_LOCAL_STATE,
			localBucket.draftPatch,
			'gateway.idle_timeout_s',
			450
		),
		draftPrefs: updateDraftPref(
			SAMPLE_LOCAL_STATE,
			localBucket.draftPrefs,
			'cloud_fallback',
			'never'
		)
	});

	// Switch to worker-3900x and edit threads + energy.cost_per_kwh
	const workerBucket = getOrInitDeviceDraftBucket(buckets, 'worker-3900x');
	buckets = setDeviceDraftBucket(buckets, 'worker-3900x', {
		...workerBucket,
		draftPatch: updateDraftPatch(
			workerState,
			updateDraftPatch(workerState, workerBucket.draftPatch, 'threads', 12),
			'energy.cost_per_kwh',
			0.25
		)
	});

	// Verify zero cross-contamination between local and worker-3900x draft buckets
	assert.deepEqual(buckets.local.draftPatch, { 'gateway.idle_timeout_s': 450 });
	assert.deepEqual(buckets.local.draftPrefs, { cloud_fallback: 'never' });
	assert.deepEqual(buckets['worker-3900x'].draftPatch, {
		threads: 12,
		'energy.cost_per_kwh': 0.25
	});

	const counts = dirtyCountsByTarget(statesByTarget, buckets);
	assert.deepEqual(counts, {
		local: 2,
		'worker-3900x': 2
	});

	// Coordinator node lock on worker-3900x blocks execution_locked worker paths (threads) but not hot_reload (energy.cost_per_kwh)
	const coordWorkerLock = [
		{
			scope: 'node',
			target: 'worker-3900x',
			reason: 'Node worker-3900x has 1 active task hold',
			running: 0,
			queued: 0,
			holds: 1
		}
	];
	assert.equal(locksForTargetConfigPath('worker-3900x', 'threads', coordWorkerLock).length, 1);
	assert.equal(
		locksForTargetConfigPath('worker-3900x', 'energy.cost_per_kwh', coordWorkerLock).length,
		0
	);
	assert.equal(locksForTargetConfigPath('local', 'threads', coordWorkerLock).length, 0);
});

test('URL target resolution, API path routing, and adaptive worker tab helpers handle deep-links and unknown nodes', () => {
	const knownWorkers = ['worker-3900x', 'worker.lan'];

	// Absent or local ?node= resolves to local
	assert.deepEqual(resolveTargetNodeFromUrl('?tab=energy', knownWorkers, true), {
		targetNode: 'local',
		unknownRequested: null
	});
	assert.deepEqual(resolveTargetNodeFromUrl('?node=local&tab=gateway', knownWorkers, true), {
		targetNode: 'local',
		unknownRequested: null
	});

	// Known remote worker resolves directly
	assert.deepEqual(resolveTargetNodeFromUrl('?node=worker-3900x&tab=models', knownWorkers, true), {
		targetNode: 'worker-3900x',
		unknownRequested: null
	});

	// Cold load before nodesLoaded preserves requested worker temporarily without false fallback
	assert.deepEqual(resolveTargetNodeFromUrl('?node=worker-3900x&tab=models', [], false), {
		targetNode: 'worker-3900x',
		unknownRequested: null
	});

	// Unknown or deleted node once nodesLoaded falls back cleanly to local
	assert.deepEqual(resolveTargetNodeFromUrl('?node=deleted-node&tab=models', knownWorkers, true), {
		targetNode: 'local',
		unknownRequested: 'deleted-node'
	});

	// API routing paths encode worker names safely
	const localPaths = controlApiPathsForTarget('local');
	assert.equal(localPaths.state, '/admin/control/state');
	assert.equal(localPaths.serviceRestart, null);

	const remotePaths = controlApiPathsForTarget('worker.lan');
	assert.equal(remotePaths.state, '/admin/nodes/worker.lan/control/state');
	assert.equal(remotePaths.config, '/admin/nodes/worker.lan/control/config');
	assert.equal(remotePaths.restore, '/admin/nodes/worker.lan/control/backups/restore');
	assert.equal(remotePaths.models, '/admin/nodes/worker.lan/control/models');
	assert.equal(remotePaths.system, '/admin/nodes/worker.lan/control/system');
	assert.equal(remotePaths.serviceRestart, '/admin/nodes/worker.lan/control/service/restart');

	// Coordinator-only tab classification and auto-switch when changing target from local -> worker
	assert.equal(isCoordinatorOnlyTab('preferences'), true);
	assert.equal(isCoordinatorOnlyTab('gateway'), true);
	assert.equal(isCoordinatorOnlyTab('models'), false);
	assert.equal(isCoordinatorOnlyTab('energy'), false);
	assert.equal(isCoordinatorOnlyTab('system'), false);
	assert.equal(isCoordinatorOnlyTab('nodes'), false);

	assert.equal(adaptTabForTargetSwitch('preferences', 'local', 'worker-3900x', false), 'models');
	assert.equal(adaptTabForTargetSwitch('gateway', 'local', 'worker-3900x', false), 'models');
	assert.equal(adaptTabForTargetSwitch('energy', 'local', 'worker-3900x', false), 'energy');
	assert.equal(adaptTabForTargetSwitch('gateway', 'local', 'worker-3900x', true), 'gateway');

	assert.equal(buildControlUrlSearch('models', 'local'), '?tab=models');
	assert.equal(buildControlUrlSearch('energy', 'worker-3900x'), '?node=worker-3900x&tab=energy');
});

test('worker lock global/local_host matching, WS target scoping, auth deep-link guard, deleted-worker cleanup, and NodesControlPanel scoping', () => {
	// 1. Worker-reported local_host lock blocks RestartRequired slots edits on remote target
	const workerLocalLock = [
		{
			scope: 'local_host',
			target: null,
			reason: 'worker model download in progress',
			running: 0,
			queued: 0,
			holds: 1
		}
	];
	assert.equal(
		locksForTargetConfigPath('worker-3900x', 'slots', workerLocalLock).length,
		1,
		'worker local_host lock must block slots on remote target'
	);
	assert.equal(
		locksForTargetConfigPath('worker-3900x', 'energy.cost_per_kwh', workerLocalLock).length,
		0
	);

	// 2. WebSocket staged/recent items are strictly isolated by target_node
	const mixedWsItems = [
		{ id: 'stg-1', summary: 'Local edit' },
		{ id: 'stg-2', summary: 'Worker edit', target_node: 'worker-3900x' },
		{ id: 'stg-3', summary: 'Other worker edit', target_node: 'worker-2' }
	];
	assert.deepEqual(
		filterControlItemsForTarget(mixedWsItems, 'local').map((i) => i.id),
		['stg-1']
	);
	assert.deepEqual(
		filterControlItemsForTarget(mixedWsItems, 'worker-3900x').map((i) => i.id),
		['stg-2']
	);

	// 3. Deleted/removed workers are excluded when activeTargets list is supplied
	let buckets = setDeviceDraftBucket({}, 'local', {
		...emptyDeviceDraftBucket(),
		draftPatch: { 'gateway.idle_timeout_s': 300 }
	});
	buckets = setDeviceDraftBucket(buckets, 'deleted-worker', {
		...emptyDeviceDraftBucket(),
		draftPatch: { threads: 12 }
	});
	assert.deepEqual(dirtyCountsByTarget({}, buckets, ['local', 'worker-3900x']), {
		local: 1
	});

	// 4. Deep-link ?node= guard waits for authenticated host/nodes snapshot, not unauthenticated /health
	assert.equal(isNodesLoadedForTargetResolution(null), false);
	assert.equal(isNodesLoadedForTargetResolution({ name: 'local' }), true);

	// 5. NodesControlPanel gates coordinator-only NodesDiscoveryCard behind !controlStore.isRemoteTarget
	const here = path.dirname(fileURLToPath(import.meta.url));
	const nodesPanelSrc = fs.readFileSync(
		path.join(here, '../src/lib/components/control/NodesControlPanel.svelte'),
		'utf8'
	);
	assert.match(nodesPanelSrc, /!controlStore\.isRemoteTarget/);
	assert.match(nodesPanelSrc, /ctrl-worker-connection/);

	// 6. Busy legacy worker stages SSH update for idle, displays live version pill, and avoids duplicate 502 banners
	assert.equal(resolveLegacyWorkerUpdateMode([]), 'immediate');
	assert.equal(
		resolveLegacyWorkerUpdateMode([
			{ scope: 'node', target: 'worker-legacy', reason: 'busy', running: 1, queued: 0, holds: 0 }
		]),
		'stage_when_idle'
	);
	const controlPageSrc = fs.readFileSync(
		path.join(here, '../src/routes/control/+page.svelte'),
		'utf8'
	);
	const controlStoreSrc = fs.readFileSync(
		path.join(here, '../src/lib/stores/control.svelte.ts'),
		'utf8'
	);
	assert.match(controlPageSrc, /resolveLegacyWorkerUpdateMode/);
	assert.match(controlPageSrc, /control-worker-upgrade-version/);
	assert.match(controlStoreSrc, /target === 'local' && this\.targetNode === 'local'/);
});
