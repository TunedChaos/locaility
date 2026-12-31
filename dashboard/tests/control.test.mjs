// dashboard/tests/control.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import {
	getConfigValue,
	effectiveConfigValue,
	valuesEqual,
	updateDraftPatch,
	updateDraftSetup,
	updateDraftPref,
	effectivePrefString,
	normalizePrefChoice,
	uniquePrefChoices,
	prefChoiceLabel,
	prefChoiceSummary,
	prefStatusExplanation,
	resolveConflictStageTarget,
	buildConfigDelta,
	computeDirtySummary,
	reconcileApplyOutcome,
	parseTagList,
	validateEnvVarName,
	validateWebhookEnvName,
	formatBytes,
	formatJsonCompact,
	isHostForbiddenError,
	latestRecentOutcomeId,
	emptyDeviceDraftBucket,
	getOrInitDeviceDraftBucket,
	setDeviceDraftBucket,
	dirtyCountsByTarget,
	locksForTargetConfigPath,
	controlApiPathsForTarget,
	resolveTargetNodeFromUrl,
	isCoordinatorOnlyTab,
	adaptTabForTargetSwitch,
	buildControlUrlSearch,
	filterControlItemsForTarget,
	isNodesLoadedForTargetResolution
} from '../src/lib/utils/control_helpers.ts';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const SAMPLE_SERVER_STATE = {
	config: {
		runtime: 'llama.cpp',
		default_model: 'qwen4',
		threads: 8,
		gateway: {
			host: '127.0.0.1',
			port: 18765,
			idle_timeout_s: 900,
			secret_guard: 'redact',
			allowed_hosts: ['box.lan']
		},
		energy: {
			enabled: true,
			cost_per_kwh: 0.14,
			currency: 'USD',
			ups: {
				enabled: false,
				provider: 'auto'
			}
		}
	},
	setup_options: [
		{
			id: 'idle_timeout_s',
			path: 'gateway.idle_timeout_s',
			label: 'Idle auto-unload timeout',
			description: 'Seconds before unload',
			kind: 'int',
			choices: [],
			default: '900',
			introduced_in: '0.6.0',
			current: 900,
			seen: true
		},
		{
			id: 'ups_enabled',
			path: 'energy.ups.enabled',
			label: 'UPS awareness',
			description: 'Read UPS wattage',
			kind: 'bool',
			choices: ['true', 'false'],
			default: 'false',
			introduced_in: '0.8.1',
			current: false,
			seen: false
		}
	],
	setup_features: {},
	preferences: [
		{
			id: 'cloud_fallback',
			path: 'preferences.cloud_fallback',
			label: 'Cloud fallback',
			description: 'Ask before cloud',
			kind: 'enum',
			choices: ['ask', 'auto', 'never'],
			default: 'ask',
			value: 'ask',
			status: 'answered'
		},
		{
			id: 'quiet_hours',
			path: 'preferences.quiet_hours',
			label: 'Quiet hours',
			description: 'HH:MM-HH:MM',
			kind: 'time_range',
			choices: [],
			default: '02:00-08:00',
			value: '02:00-08:00',
			status: 'pending'
		},
		{
			id: 'model_download_limit_gib',
			path: 'preferences.model_download_limit_gib',
			label: 'Automatic download size limit (GiB)',
			description: 'Max auto-download GiB',
			kind: 'number',
			choices: [],
			default: '0',
			value: 0,
			status: 'answered'
		},
		{
			id: 'updates',
			path: 'preferences.updates',
			label: 'Updates',
			description: 'Update cadence',
			kind: 'enum',
			choices: ['manual', 'notify', 'auto'],
			default: 'notify',
			value: 'notify',
			status: 'defaulted'
		}
	],
	field_tiers: {
		'gateway.idle_timeout_s': 'hot_reload',
		'gateway.port': 'restart_required',
		threads: 'execution_locked',
		'energy.ups.enabled': 'execution_locked',
		'preferences.cloud_fallback': 'hot_reload'
	},
	locks: [],
	staged: [],
	recent: [],
	restart_required: false,
	backups: []
};

test('draft patch, setup, and preference updaters strip no-op edits and resolve effective values', () => {
	assert.equal(getConfigValue(SAMPLE_SERVER_STATE.config, 'gateway.idle_timeout_s'), 900);
	assert.equal(getConfigValue(SAMPLE_SERVER_STATE.config, 'gateway.missing.key'), undefined);
	assert.equal(valuesEqual(['box.lan'], ['box.lan']), true);
	assert.equal(valuesEqual(['box.lan'], ['other.lan']), false);

	let patch = {};
	patch = updateDraftPatch(SAMPLE_SERVER_STATE, patch, 'gateway.idle_timeout_s', 600);
	assert.deepEqual(patch, { 'gateway.idle_timeout_s': 600 });
	assert.equal(
		effectiveConfigValue(SAMPLE_SERVER_STATE, patch, 'gateway.idle_timeout_s', 900),
		600
	);

	// Reverting back to server value strips key from draftPatch
	patch = updateDraftPatch(SAMPLE_SERVER_STATE, patch, 'gateway.idle_timeout_s', 900);
	assert.deepEqual(patch, {});

	// Reverting an absent server key back to fallback default also strips key
	patch = updateDraftPatch(SAMPLE_SERVER_STATE, patch, 'gateway.max_queue', 128, 64);
	assert.deepEqual(patch, { 'gateway.max_queue': 128 });
	patch = updateDraftPatch(SAMPLE_SERVER_STATE, patch, 'gateway.max_queue', 64, 64);
	assert.deepEqual(patch, {});

	// Array equality check strips unchanged tag list
	patch = updateDraftPatch(SAMPLE_SERVER_STATE, patch, 'gateway.allowed_hosts', ['box.lan']);
	assert.deepEqual(patch, {});

	// Setup option draft strips stringified match with current value
	let setup = {};
	setup = updateDraftSetup(SAMPLE_SERVER_STATE, setup, 'ups_enabled', 'true');
	assert.deepEqual(setup, { ups_enabled: 'true' });
	setup = updateDraftSetup(SAMPLE_SERVER_STATE, setup, 'ups_enabled', 'false');
	assert.deepEqual(setup, {});

	// Preference draft strips match with server value
	let prefs = {};
	prefs = updateDraftPref(SAMPLE_SERVER_STATE, prefs, 'cloud_fallback', 'never');
	assert.deepEqual(prefs, { cloud_fallback: 'never' });
	prefs = updateDraftPref(SAMPLE_SERVER_STATE, prefs, 'cloud_fallback', 'ask');
	assert.deepEqual(prefs, {});

	const body = buildConfigDelta(
		{ 'gateway.idle_timeout_s': 450 },
		{ ups_enabled: 'true' },
		{ cloud_fallback: 'never' },
		{ dry_run: false, mode: 'immediate' }
	);
	assert.deepEqual(body, {
		dry_run: false,
		mode: 'immediate',
		patch: { 'gateway.idle_timeout_s': 450 },
		setup_set: { ups_enabled: 'true' },
		preferences_set: { cloud_fallback: 'never' }
	});
});

test('computeDirtySummary aggregates tier counts and matches only relevant live execution locks', () => {
	const activeLocks = [
		{
			scope: 'local_host',
			target: null,
			reason: 'Local host has active inference or task holds',
			running: 1,
			queued: 0,
			holds: 1
		},
		{
			scope: 'node',
			target: 'worker-gpu',
			reason: 'Node worker-gpu has 1 active request',
			running: 1,
			queued: 0,
			holds: 0
		},
		{
			scope: 'global',
			target: null,
			reason: 'Gateway has active requests, queued prompts, or task holds',
			running: 2,
			queued: 0,
			holds: 1
		}
	];

	// 1. Hot-reload edits alone never match execution locks even when local_host and global are active!
	const hotOnly = computeDirtySummary(
		SAMPLE_SERVER_STATE,
		{ 'gateway.idle_timeout_s': 300, 'energy.cost_per_kwh': 0.18 },
		{},
		{ cloud_fallback: 'never' },
		activeLocks
	);
	assert.equal(hotOnly.dirtyCount, 3);
	assert.deepEqual(hotOnly.tierCounts, {
		hotReload: 3,
		executionLocked: 0,
		restartRequired: 0
	});
	assert.deepEqual(hotOnly.activeBlockingLocks, []);

	// 2. Mixed edits across all 3 tiers deduplicate overlapping path edits and surface exact blocking locks
	const mixed = computeDirtySummary(
		SAMPLE_SERVER_STATE,
		{
			'gateway.idle_timeout_s': 300,
			threads: 16,
			'gateway.port': 18900,
			'nodes.worker-idle.weight': 2.0
		},
		{
			// Overlaps gateway.idle_timeout_s -> must not double count!
			idle_timeout_s: '300',
			ups_enabled: 'true'
		},
		{ quiet_hours: '01:00-07:00' },
		activeLocks
	);
	assert.equal(mixed.dirtyCount, 6);
	assert.deepEqual(mixed.tierCounts, {
		hotReload: 2,
		executionLocked: 3,
		restartRequired: 1
	});
	// threads & energy.ups.enabled match local_host; gateway.port matches global; worker-idle is NOT locked!
	assert.deepEqual(
		mixed.activeBlockingLocks.map((l) => l.scope),
		['local_host', 'global']
	);
});

test('reconcileApplyOutcome transitions cleanly across 200 applied, 202 staged, 409 conflict race, and 403 error', () => {
	// 1. 200 Immediate apply (live)
	const applied = reconcileApplyOutcome({
		ok: true,
		status: 200,
		message: '',
		data: {
			ok: true,
			applied: true,
			changes: [
				{
					path: 'gateway.idle_timeout_s',
					before: 900,
					after: 450,
					tier: 'hot_reload',
					locked_by: []
				}
			],
			restart_needed: false
		}
	});
	assert.equal(applied.kind, 'applied');
	assert.equal(applied.clearDrafts, true);
	assert.equal(applied.restartNeeded, false);

	// 2. 409 Conflict race (slot became busy between UI render and POST) preserves drafts & captures conflictLocks
	const raceLocks = [
		{
			scope: 'local_host',
			target: null,
			reason: 'Local host has active inference or task holds',
			running: 1,
			queued: 0,
			holds: 0
		}
	];
	const conflict = reconcileApplyOutcome({
		ok: false,
		status: 409,
		code: 'execution_in_progress',
		message: 'Cannot apply while Local host has active inference or task holds',
		blockingLocks: raceLocks
	});
	assert.equal(conflict.kind, 'conflict');
	assert.equal(conflict.clearDrafts, false);
	assert.deepEqual(conflict.conflictLocks, raceLocks);

	// 3. User clicks 1-click "Stage & apply automatically when idle" -> 202 Accepted clears drafts & conflictLocks
	const staged = reconcileApplyOutcome({
		ok: true,
		status: 202,
		message: '',
		data: {
			ok: true,
			staged: {
				id: 'stg-101',
				created_at: '2026-12-30T06:00:00Z',
				kind: 'config_write',
				summary: 'Apply 1 config change(s)',
				scopes: [{ scope: 'local_host' }],
				restart_needed: false
			},
			changes: [
				{
					path: 'threads',
					before: 8,
					after: 12,
					tier: 'execution_locked',
					locked_by: ['Local host has active inference or task holds']
				}
			]
		}
	});
	assert.equal(staged.kind, 'staged');
	assert.equal(staged.clearDrafts, true);
	if (staged.kind === 'staged') {
		assert.equal(staged.stagedId, 'stg-101');
	}

	// 4. 403 control_host_forbidden preserves drafts and surfaces error
	const forbiddenRes = {
		ok: false,
		status: 403,
		code: 'control_host_forbidden',
		message: 'host system mutations require a valid admin token or a loopback client'
	};
	assert.equal(isHostForbiddenError(forbiddenRes), true);
	const errOut = reconcileApplyOutcome(forbiddenRes);
	assert.equal(errOut.kind, 'error');
	assert.equal(errOut.clearDrafts, false);
});

test('tag list, env var validators, byte formatting, and compact JSON helpers enforce security boundaries', () => {
	assert.deepEqual(parseTagList(' box.lan, *.hooks.example.com \n box.lan '), [
		'box.lan',
		'*.hooks.example.com'
	]);
	assert.deepEqual(parseTagList(''), []);

	// General env var names (never accept raw secret values like sk-... or bearer tokens)
	assert.equal(validateEnvVarName('LOCAILITY_ADMIN_TOKEN').ok, true);
	assert.equal(validateEnvVarName('').ok, true);
	assert.equal(validateEnvVarName('sk-live-12345').ok, false);
	assert.equal(validateEnvVarName('123_INVALID').ok, false);

	// Runtime webhook env var names must start with LOCAILITY_WEBHOOK_
	assert.equal(validateWebhookEnvName('').ok, true);
	assert.equal(validateWebhookEnvName('LOCAILITY_WEBHOOK_SLACK_SECRET').ok, true);
	assert.equal(validateWebhookEnvName('LOCAILITY_WEBHOOK_').ok, false);
	assert.equal(validateWebhookEnvName('SLACK_WEBHOOK_TOKEN').ok, false);
	assert.equal(validateWebhookEnvName('LOCAILITY_WEBHOOK_lower').ok, false);

	assert.equal(formatBytes(512), '512 B');
	assert.equal(formatBytes(2048), '2.0 KiB');
	assert.equal(formatBytes(1_572_864), '1.5 MiB');
	assert.equal(formatJsonCompact(undefined), 'unset');
	assert.equal(formatJsonCompact(null), 'null');
	assert.equal(formatJsonCompact({ a: 1 }), '{"a":1}');
});

test('numeric preferences coerce number values on revert-to-clean and unanswered defaults stay stageable', () => {
	const dlPref = SAMPLE_SERVER_STATE.preferences.find((p) => p.id === 'model_download_limit_gib');
	assert.equal(effectivePrefString(dlPref, {}), '0');

	// Numeric answered preference (server value is number 0): edit -> dirty, revert to '0' or '0.0' -> clean
	let prefs = {};
	prefs = updateDraftPref(SAMPLE_SERVER_STATE, prefs, 'model_download_limit_gib', '4.5');
	assert.deepEqual(prefs, { model_download_limit_gib: '4.5' });
	assert.equal(effectivePrefString(dlPref, prefs), '4.5');

	prefs = updateDraftPref(SAMPLE_SERVER_STATE, prefs, 'model_download_limit_gib', '0');
	assert.deepEqual(prefs, {});
	prefs = updateDraftPref(SAMPLE_SERVER_STATE, prefs, 'model_download_limit_gib', '0.0');
	assert.deepEqual(prefs, {});

	// Unanswered ('pending' and 'defaulted') preferences keep explicit selection of default value in draftPrefs
	prefs = updateDraftPref(SAMPLE_SERVER_STATE, prefs, 'quiet_hours', '02:00-08:00');
	assert.deepEqual(prefs, { quiet_hours: '02:00-08:00' });

	prefs = updateDraftPref(SAMPLE_SERVER_STATE, prefs, 'updates', 'notify');
	assert.deepEqual(prefs, { quiet_hours: '02:00-08:00', updates: 'notify' });

	// Unanswered numeric preference with server value 0 also keeps '0' when user explicitly confirms default
	const pendingNumericState = {
		...SAMPLE_SERVER_STATE,
		preferences: [
			{
				...dlPref,
				value: 0,
				status: 'pending'
			}
		]
	};
	const pendingPrefs = updateDraftPref(
		pendingNumericState,
		{},
		'model_download_limit_gib',
		'0'
	);
	assert.deepEqual(pendingPrefs, { model_download_limit_gib: '0' });
});

test('resolveConflictStageTarget prioritizes conflicted backup restore even when draft edits exist', () => {
	assert.deepEqual(
		resolveConflictStageTarget('config.json.locaility-bak-20261230T000000Z', 3),
		{
			kind: 'restore',
			backupName: 'config.json.locaility-bak-20261230T000000Z'
		}
	);
	assert.deepEqual(
		resolveConflictStageTarget('config.json.locaility-bak-20261230T000000Z', 0),
		{
			kind: 'restore',
			backupName: 'config.json.locaility-bak-20261230T000000Z'
		}
	);
	assert.deepEqual(resolveConflictStageTarget(null, 2), { kind: 'config' });
	assert.deepEqual(resolveConflictStageTarget(null, 0), { kind: 'none' });
	assert.equal(latestRecentOutcomeId([]), null);
	assert.equal(
		latestRecentOutcomeId([{ id: 'stg-1' }, { id: 'stg-2' }]),
		'stg-2'
	);
});

test('prefChoiceLabel, prefChoiceSummary, and prefStatusExplanation format layman labels with safe fallback', () => {
	const agentPref = {
		id: 'scope_agents',
		path: 'preferences.scope_agents',
		label: 'Individual AI agents and bots',
		description: 'Persistent or orchestrated agents',
		kind: 'enum',
		choices: ['all', 'this-agent', 'ask-new'],
		choice_options: [
			{ value: 'all', label: 'All agents', summary: 'Every AI agent uses LocAIlity' },
			{ value: 'this-agent', label: 'This agent only', summary: 'Only this agent uses LocAIlity' },
			{ value: 'ask-new', label: 'Ask each time', summary: 'Ask on each new agent run' }
		],
		default: 'ask-new',
		value: 'ask-new',
		status: 'answered'
	};
	assert.equal(prefChoiceLabel(agentPref, 'this-agent'), 'This agent only');
	assert.equal(prefChoiceSummary(agentPref, 'ask-new'), 'Ask on each new agent run');
	// Fallback when choice_options is omitted
	assert.equal(prefChoiceLabel(SAMPLE_SERVER_STATE.preferences[0], 'never'), 'never');
	assert.equal(prefChoiceSummary(SAMPLE_SERVER_STATE.preferences[0], 'never'), '');
	assert.match(prefStatusExplanation('answered'), /chose this setting/i);
	assert.match(prefStatusExplanation('defaulted'), /safe default/i);
	assert.match(prefStatusExplanation('pending'), /not chosen/i);
});

test('uniquePrefChoices and normalizePrefChoice collapse duplicate labels and boolean aliases', () => {
	const legacyAttestation = {
		id: 'require_attestation',
		path: 'preferences.require_attestation',
		label: 'Require cryptographic build attestation',
		description: 'Require GitHub OIDC SLSA v1 provenance',
		kind: 'enum',
		choices: ['off', 'on', 'true', 'false'],
		choice_options: [
			{ value: 'off', label: 'Off', summary: 'Check provenance when gh is signed in' },
			{ value: 'on', label: 'Required', summary: 'Strictly require SLSA build attestation' },
			{ value: 'true', label: 'Required', summary: 'Strictly require SLSA build attestation' },
			{ value: 'false', label: 'Off', summary: 'Check provenance when gh is signed in' }
		],
		default: 'off',
		value: 'true',
		status: 'answered'
	};

	assert.deepEqual(uniquePrefChoices(legacyAttestation), ['off', 'on']);
	const renderedLabels = uniquePrefChoices(legacyAttestation).map((c) =>
		prefChoiceLabel(legacyAttestation, c)
	);
	assert.deepEqual(renderedLabels, ['Off', 'Required']);

	assert.equal(normalizePrefChoice(legacyAttestation, 'true'), 'on');
	assert.equal(normalizePrefChoice(legacyAttestation, '1'), 'on');
	assert.equal(normalizePrefChoice(legacyAttestation, 'false'), 'off');
	assert.equal(normalizePrefChoice(legacyAttestation, '0'), 'off');
	assert.equal(effectivePrefString(legacyAttestation, {}), 'on');

	const stateWithLegacy = {
		...SAMPLE_SERVER_STATE,
		preferences: [...SAMPLE_SERVER_STATE.preferences, legacyAttestation]
	};
	let draft = updateDraftPref(stateWithLegacy, {}, 'require_attestation', 'off');
	assert.deepEqual(draft, { require_attestation: 'off' });
	draft = updateDraftPref(stateWithLegacy, draft, 'require_attestation', 'on');
	assert.deepEqual(draft, {});
});

test('per-device draft buckets isolate local and remote worker edits and tally dirty counts per device', () => {
	const workerState = {
		...SAMPLE_SERVER_STATE,
		config: {
			runtime: 'llama.cpp',
			threads: 6,
			energy: { cost_per_kwh: 0.16, ups: { enabled: true } }
		},
		setup_options: [],
		preferences: []
	};
	const statesByTarget = {
		local: SAMPLE_SERVER_STATE,
		'worker-3900x': workerState
	};

	let buckets = {};
	const localBucket = getOrInitDeviceDraftBucket(buckets, 'local');
	assert.deepEqual(localBucket, emptyDeviceDraftBucket());

	// Edit local idle_timeout_s + cloud_fallback preference
	buckets = setDeviceDraftBucket(buckets, 'local', {
		...localBucket,
		draftPatch: updateDraftPatch(SAMPLE_SERVER_STATE, localBucket.draftPatch, 'gateway.idle_timeout_s', 450),
		draftPrefs: updateDraftPref(SAMPLE_SERVER_STATE, localBucket.draftPrefs, 'cloud_fallback', 'never')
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
	assert.equal(
		locksForTargetConfigPath('worker-3900x', 'threads', coordWorkerLock).length,
		1
	);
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
	assert.equal(
		buildControlUrlSearch('energy', 'worker-3900x'),
		'?node=worker-3900x&tab=energy'
	);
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
});
