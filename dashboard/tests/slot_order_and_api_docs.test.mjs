// dashboard/tests/slot_order_and_api_docs.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import {
	ALL_API_ENDPOINTS,
	API_GROUPS,
	X_LOCAILITY_HEADERS,
	buildCurlSnippet,
	buildFetchSnippet,
	buildSdkSnippet,
	filterApiEndpoints,
	findApiEndpointById
} from '../src/lib/api_docs/index.ts';
import { searchJumpTargets } from '../src/lib/utils/nav_catalog.ts';
import {
	compareNodePriority,
	compareSlotPriority,
	shortUuid,
	sortNodesPriority,
	sortSlotsPriority
} from '../src/lib/utils/slot_order.ts';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '../..');
const SRC_ROOT = path.resolve(__dirname, '../src');

test('sortSlotsPriority and sortNodesPriority keep local-* then worker-* ahead of custom names with GPU before CPU and natural numbers', () => {
	const slots = [
		{ name: 'alpha-custom', device: 'gpu' },
		{ name: 'worker-gpu-10', device: 'gpu' },
		{ name: 'worker-cpu', device: 'cpu' },
		{ name: 'worker-gpu-2', device: 'gpu' },
		{ name: 'local-cpu', device: 'cpu' },
		{ name: 'local-nvme', device: 'nvme' },
		{ name: 'local-gpu', device: 'gpu' }
	];
	assert.deepEqual(
		sortSlotsPriority(slots).map((s) => s.name),
		[
			'local-gpu',
			'local-cpu',
			'local-nvme',
			'worker-gpu-2',
			'worker-gpu-10',
			'worker-cpu',
			'alpha-custom'
		]
	);

	const nodes = [
		{ name: 'zebra' },
		{ name: 'alpha' },
		{ name: 'worker-10' },
		{ name: 'worker-2' },
		{ name: 'local-aux' },
		{ name: 'local' }
	];
	assert.deepEqual(
		sortNodesPriority(nodes).map((n) => n.name),
		['local', 'local-aux', 'worker-2', 'worker-10', 'alpha', 'zebra']
	);

	assert.ok(compareSlotPriority('local-gpu', 'gpu', 'local-cpu', 'cpu') < 0);
	assert.ok(compareNodePriority('worker-a', 'custom-a') < 0);
	assert.equal(shortUuid('550e8400-e29b-41d4-a716-446655440000'), '550e8400');
});

test('API Reference catalog covers 100% of frozen docs/interface-contract.json /admin/* endpoints plus core /v1/* and /events* routes', () => {
	const contractRaw = fs.readFileSync(
		path.join(REPO_ROOT, 'docs/interface-contract.json'),
		'utf8'
	);
	const contract = JSON.parse(contractRaw);
	const contractAdmin = contract.admin_api.endpoints;

	assert.equal(API_GROUPS.length, 7);
	assert.ok(X_LOCAILITY_HEADERS.some((h) => h.name === 'X-LOCAILITY-Slot-UUID'));
	assert.ok(X_LOCAILITY_HEADERS.some((h) => h.name === 'X-LOCAILITY-Node-UUID'));

	for (const ep of contractAdmin) {
		for (const method of ep.methods) {
			const match = ALL_API_ENDPOINTS.find(
				(item) => item.path === ep.path && item.method === method
			);
			assert.ok(
				match,
				`API Reference catalog missing frozen contract endpoint: ${method} ${ep.path}`
			);
			assert.ok(match.summary.length > 5);
			assert.ok(match.description.length > 10);
			assert.ok(match.responses.length >= 1);
		}
	}

	for (const [method, corePath] of [
		['GET', '/health'],
		['GET', '/openapi.json'],
		['GET', '/llms.txt'],
		['GET', '/v1/models'],
		['POST', '/v1/chat/completions'],
		['POST', '/v1/completions'],
		['POST', '/v1/embeddings'],
		['POST', '/v1/images/generations'],
		['POST', '/v1/3d/generations'],
		['POST', '/v1/videos/generations'],
		['POST', '/v1/audio/transcriptions'],
		['POST', '/v1/audio/translations'],
		['POST', '/v1/audio/speech'],
		['POST', '/v1/messages'],
		['POST', '/v1/responses'],
		['GET', '/events'],
		['GET', '/events/ws'],
		['GET', '/events/wait']
	]) {
		assert.ok(
			ALL_API_ENDPOINTS.some((item) => item.method === method && item.path === corePath),
			`API Reference catalog missing core route: ${method} ${corePath}`
		);
	}

	const openapiCoreCandidates = [
		'gateway/src/admin/openapi_paths_core.rs',
		'crates/locaility-server/src/admin/openapi_paths_core.rs',
		'gateway/src/openapi_paths_core.rs'
	];
	const openapiCoreRel = openapiCoreCandidates.find((rel) =>
		fs.existsSync(path.join(REPO_ROOT, rel))
	);
	assert.ok(openapiCoreRel, 'openapi_paths_core.rs must exist in workspace');
	const openapiCoreRs = fs.readFileSync(path.join(REPO_ROOT, openapiCoreRel), 'utf8');
	const rustV1Paths = [...openapiCoreRs.matchAll(/"(\/v1\/[a-z0-9/_-]+)"/g)].map((m) => m[1]);
	assert.ok(rustV1Paths.length >= 10);
	for (const v1Path of new Set(rustV1Paths)) {
		assert.ok(
			ALL_API_ENDPOINTS.some((item) => item.path === v1Path),
			`Dashboard API catalog drifted from openapi_paths_core.rs: missing ${v1Path}`
		);
	}
});

test('API Reference snippets, filters, Quick Jump integration, and UI containment classes work cleanly', () => {
	const chatEp = findApiEndpointById('post-v1-chat-completions');
	assert.ok(chatEp);
	const curl = buildCurlSnippet(chatEp, 'http://127.0.0.1:18765');
	assert.match(curl, /http:\/\/127\.0\.0\.1:18765\/v1\/chat\/completions/);
	const fetchCode = buildFetchSnippet(chatEp, 'http://127.0.0.1:18765');
	assert.match(fetchCode, /fetch\('http:\/\/127\.0\.0\.1:18765\/v1\/chat\/completions'/);
	const sdk = buildSdkSnippet(chatEp, 'http://127.0.0.1:18765');
	assert.equal(sdk.label, 'OpenAI SDK (JS)');

	const meshEp = findApiEndpointById('post-v1-3d-generations');
	assert.ok(meshEp);
	const meshFetch = buildFetchSnippet(meshEp, 'http://127.0.0.1:18765');
	assert.match(meshFetch, /arrayBuffer\(\)/, '3D generation fetch snippet must handle binary GLB responses');

	const streamHits = filterApiEndpoints('', 'STREAM');
	assert.ok(streamHits.some((e) => e.path === '/events'));
	assert.ok(streamHits.some((e) => e.path === '/events/ws'));

	const jumpHits = searchJumpTargets('/admin/slots');
	assert.ok(jumpHits.some((j) => j.route === '/api' && j.sectionId === 'get-admin-slots'));
	assert.equal(jumpHits[0].route, '/api');
	assert.equal(searchJumpTargets('ewma')[0].sectionId, 'ctrl-gw-router');

	for (const rel of [
		'lib/components/shell/UuidCopyPill.svelte',
		'lib/components/api/ApiSidebar.svelte',
		'lib/components/api/ApiEndpointSpec.svelte',
		'lib/components/api/ApiCodeConsole.svelte',
		'routes/api/+page.svelte'
	]) {
		const text = fs.readFileSync(path.join(SRC_ROOT, rel), 'utf8');
		assert.match(text, /\bmin-w-0\b/, `${rel} must enforce min-w-0 flex/grid containment`);
		assert.match(
			text,
			/\[overflow-wrap:anywhere\]/,
			`${rel} must enforce [overflow-wrap:anywhere] text containment`
		);
	}
});
