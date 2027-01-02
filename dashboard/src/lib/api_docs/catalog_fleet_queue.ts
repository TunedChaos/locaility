// dashboard/src/lib/api_docs/catalog_fleet_queue.ts
// Slots & Nodes (/admin/slots, /admin/nodes*, /admin/load, /admin/unload, /admin/reload)
// and Queue, Task Holds & Placement (/admin/live, /admin/queue*, /admin/tasks*, /admin/plan*, /admin/resources).

import type { ApiEndpointDef } from './types.ts';

export const FLEET_AND_QUEUE_ENDPOINTS: readonly ApiEndpointDef[] = [
	{
		id: 'get-admin-slots',
		group: 'slots_nodes',
		method: 'GET',
		path: '/admin/slots',
		auth: 'admin_bearer',
		summary: 'List configured slots with UUIDs and EWMA telemetry',
		description:
			'Returns all local and remote worker slots sorted with local-* first and worker-* second, including each slot UUID, owning node UUID, effective memory budget, loaded model, and rolling EWMA tok/s.',
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Ordered slot array and model display labels.',
				example: {
					slots: [
						{
							name: 'local-gpu',
							uuid: '550e8400-e29b-41d4-a716-446655440000',
							node: 'local',
							node_uuid: '7c9e6679-7425-40de-944b-e07fc1f90ae7',
							role: 'general',
							device: 'gpu',
							execution_mode: 'gpu',
							runtime: 'llamacpp',
							memory_gib: 20.4,
							max_concurrency: 1,
							model: 'qwen4',
							state: 'ready',
							in_flight: 0,
							idle_for_s: 18,
							ewma_tok_s: 156.5
						}
					]
				}
			}
		],
		keywords: ['slots', 'uuid', 'vram', 'loaded', 'ewma']
	},
	{
		id: 'post-admin-load',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/load',
		auth: 'admin_bearer',
		summary: 'Load a model into a slot (by name, UUID, or auto placement)',
		description:
			'Loads a configured model now, waiting up to 120s for the target slot to go idle. The optional slot field accepts either the slot name (e.g. local-gpu) or its UUID / 8+ char hex prefix.',
		bodyFields: [
			{ name: 'model', type: 'string', required: true, description: 'Configured model alias to load.' },
			{ name: 'slot', type: 'string', description: 'Optional target slot name or slot UUID (auto-selected when omitted).' }
		],
		sampleBody: { model: 'qwen4', slot: 'local-gpu' },
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Slot entry after becoming ready.',
				example: { name: 'local-gpu', uuid: '550e8400-e29b-41d4-a716-446655440000', state: 'ready', model: 'qwen4' }
			}
		],
		keywords: ['load', 'slot', 'warm', 'uuid']
	},
	{
		id: 'post-admin-unload',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/unload',
		auth: 'admin_bearer',
		summary: 'Unload a slot, model, or all idle slots',
		description:
			'Unloads by slot (name or UUID), model alias, or all=true. Set cooperative=true to leave slots held or actively used by other tasks loaded.',
		bodyFields: [
			{ name: 'slot', type: 'string', description: 'Target slot name or UUID.' },
			{ name: 'model', type: 'string', description: 'Target model alias across slots.' },
			{ name: 'all', type: 'boolean', description: 'Target every loaded slot.' },
			{ name: 'cooperative', type: 'boolean', description: 'Respect active task holds and recent cross-agent activity.' }
		],
		sampleBody: { all: true, cooperative: true },
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Unloaded slot entries and any cooperatively kept slots.',
				example: { slots: [], kept: [], cooperative: true }
			}
		],
		keywords: ['unload', 'down', 'cooperative', 'evict']
	},
	{
		id: 'post-admin-reload',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/reload',
		auth: 'admin_bearer',
		summary: 'Hot-reload config.json from disk',
		description: 'Re-reads config.json, updates models, pools, router, LB, and node metadata in-place, and reports whether a restart is required.',
		sampleBody: {},
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Config reload diff summary.',
				example: { added: [], removed: [], changed: [], profiles_changed: false, router_changed: false, restart_needed: false }
			}
		],
		keywords: ['reload', 'sighup', 'config']
	},
	{
		id: 'get-admin-nodes',
		group: 'slots_nodes',
		method: 'GET',
		path: '/admin/nodes',
		auth: 'admin_bearer',
		summary: 'Inspect local host and remote worker nodes (with UUIDs)',
		description:
			'Returns the local host coordinator summary (with uuid, hardware, storage tiers, SIMD capabilities, scorecards, and energy) plus all configured remote worker nodes ordered with worker-* first.',
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Fleet topology object.',
				example: {
					host: {
						name: 'local',
						uuid: '7c9e6679-7425-40de-944b-e07fc1f90ae7',
						role: 'host',
						state: 'healthy',
						slots: ['local-gpu', 'local-cpu']
					},
					nodes: [
						{
							name: 'worker-a',
							uuid: '9b1deb4d-3b7d-4bad-9bdd-2b0d7b3dcb6d',
							role: 'worker',
							state: 'healthy',
							signed: true,
							slots: ['worker-gpu']
						}
					]
				}
			}
		],
		keywords: ['nodes', 'workers', 'fleet', 'uuid', 'topology']
	},
	{
		id: 'post-admin-nodes-discover',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/nodes/discover',
		auth: 'admin_bearer',
		summary: 'Run node discovery, merge approved paired workers, and probe seeds',
		description: 'Merges nodes from the configured discovery source (file or env) plus approved LAN paired workers, runs health probes against discovery.seeds, and reports active pending worker join counts.',
		sampleBody: {},
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Discovery merge, seed probe results, and pending pairing count.',
				example: {
					discovery: { mode: 'static', added: [], paired_added: [], overridden: [], total_nodes: 1 },
					seeds: [],
					pending_pairing_count: 0,
					lan_candidates: []
				}
			}
		]
	},
	{
		id: 'get-admin-nodes-pairing',
		group: 'slots_nodes',
		method: 'GET',
		path: '/admin/nodes/pairing',
		auth: 'admin_bearer',
		summary: 'List pending LAN worker join requests and approved paired workers',
		description:
			'Returns active non-expired worker join requests (proposed name, Ed25519 fingerprint, hardware summary, name-conflict flag, and remaining TTL; never the SAS pairing code or secret keys) plus approved paired workers.',
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Pending join requests, approved paired workers, revoked tombstones, and recent audit entries.',
				example: { pending: [], paired_nodes: [], revoked_nodes: [], audit: [] }
			}
		]
	},
	{
		id: 'post-admin-nodes-pairing-id-approve',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/nodes/pairing/{id}/approve',
		auth: 'admin_bearer',
		summary: 'Verify 6-digit SAS code and approve pending worker join request {id}',
		description:
			'Verifies the single-use 6-digit SAS pairing code (`code`) or worker Ed25519 `fingerprint`, enforces distinct names via `as_name` on collisions, seals unique 0600 bearer + HMAC credentials over ChaCha20-Poly1305, and probes `/health` and `/hardware` without unloading busy slots.',
		params: [
			{
				name: 'id',
				in: 'path',
				type: 'string',
				required: true,
				sampleVal: 'pair_0123456789abcdef',
				description: 'Pending pairing request ID or proposed worker name.'
			}
		],
		bodyFields: [
			{ name: 'code', type: 'string', description: '6-digit SAS pairing code (`DDD-DDD`) shown on the worker.' },
			{ name: 'fingerprint', type: 'string', description: 'Optional pre-pinned worker Ed25519 fingerprint (`sha256:<64-hex>`).' },
			{ name: 'as_name', type: 'string', description: 'Optional distinct node name override (required on name collisions).' }
		],
		sampleBody: { code: '123-456' },
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Approved paired worker summary.',
				example: { approved: true, node: { name: 'worker-a', source: 'paired' } }
			}
		]
	},
	{
		id: 'post-admin-nodes-pairing-id-reject',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/nodes/pairing/{id}/reject',
		auth: 'admin_bearer',
		summary: 'Reject and invalidate pending worker join request {id}',
		description: 'Marks pending worker join request {id} rejected with an optional reason and discards ephemeral pairing keys.',
		params: [
			{
				name: 'id',
				in: 'path',
				type: 'string',
				required: true,
				sampleVal: 'pair_0123456789abcdef',
				description: 'Pending pairing request ID or proposed worker name.'
			}
		],
		sampleBody: { reason: 'unrecognized host' },
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Rejected request confirmation.',
				example: { rejected: true, request_id: 'pair_0123456789abcdef' }
			}
		]
	},
	{
		id: 'post-admin-nodes-pairing-id-revoke',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/nodes/pairing/{id}/revoke',
		auth: 'admin_bearer',
		summary: 'Revoke paired worker {id} and record a persistent tombstone',
		description:
			'Immediately removes paired worker `{id}` from routable `Config.nodes`, invalidates its `0600` credentials, tears down active Mode B RPC/distributed sessions, applies `in_flight` (`cancel` default or `drain`), sends a best-effort signed `/pair/revoke` notice, and records a `0600` `revoked.json` tombstone plus `node.revoked` audit entry.',
		params: [
			{
				name: 'id',
				in: 'path',
				type: 'string',
				required: true,
				sampleVal: 'worker-a',
				description: 'Paired worker node name, worker_id, or Ed25519 fingerprint.'
			}
		],
		bodyFields: [
			{
				name: 'in_flight',
				type: 'string',
				description: 'Active request policy: `cancel` (default, immediate abort) or `drain` (finish active requests with zero new placement).'
			},
			{ name: 'reason', type: 'string', description: 'Optional human-readable revocation reason recorded in `audit.jsonl`.' }
		],
		sampleBody: { in_flight: 'cancel', reason: 'decommissioned' },
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Revocation summary including cancelled request count and worker notification status.',
				example: {
					revoked: true,
					node: {
						name: 'worker-a',
						in_flight_policy: 'cancel',
						cancelled_requests: 0,
						notified_worker: true
					}
				}
			}
		]
	},
	{
		id: 'get-admin-coordinators',
		group: 'slots_nodes',
		method: 'GET',
		path: '/admin/coordinators',
		auth: 'admin_bearer',
		summary: 'Inspect coordinator LAN advertising, discovered coordinators, and client selection',
		description: 'Returns local coordinator Ed25519 identity and mDNS advertising state, discovered LAN/DNS/IT coordinators with RTT and trust status, active client selection, and trusted fallback order.',
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Coordinator discovery and client selection state.',
				example: {
					advertising: { advertising_active: false },
					selection: { mode: 'local', fallback_order: [] },
					trusted: [],
					coordinators: []
				}
			}
		]
	},
	{
		id: 'post-admin-coordinators',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/coordinators',
		auth: 'admin_bearer',
		summary: 'Select, pin, reorder fallbacks, forget, reconnect, or advertise coordinator',
		description: 'Executes client coordinator selection (`select`, `set_fallbacks`, `forget`, `reconnect`) or toggles local `_locaility._tcp.local.` mDNS advertising (`advertise`).',
		sampleBody: { action: 'select', target: 'local' },
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Updated coordinator discovery and selection state.',
				example: { selection: { mode: 'local' }, coordinators: [] }
			}
		]
	},
	{
		id: 'post-admin-nodes-events',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/nodes/events',
		auth: 'admin_bearer',
		summary: 'Receive signed worker lifecycle events',
		description: 'Coordinator intake endpoint for HMAC-signed lifecycle events pushed from remote locaility-node workers.',
		bodyFields: [
			{ name: 'node', type: 'string', required: true, description: 'Worker node name.' },
			{ name: 'events', type: 'Array<object>', required: true, description: 'Lifecycle event batch.' }
		],
		sampleBody: { node: 'worker-a', events: [] },
		responses: [{ status: 200, label: 'OK', description: 'Ingested event count.', example: { accepted: 0 } }]
	},
	{
		id: 'get-admin-nodes-name-models',
		group: 'slots_nodes',
		method: 'GET',
		path: '/admin/nodes/{name}/models',
		auth: 'admin_bearer',
		summary: 'List cached models on remote worker {name}',
		description: 'Queries a remote worker node over signed transport for its local model files, sizes, and free disk space.',
		params: [{ name: 'name', in: 'path', type: 'string', required: true, sampleVal: 'worker-a', description: 'Configured worker node name.' }],
		responses: [{ status: 200, label: 'OK', description: 'Remote worker model inventory.', example: { node: 'worker-a', models: [] } }]
	},
	{
		id: 'post-admin-nodes-name-download-plan',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/nodes/{name}/download/plan',
		auth: 'admin_bearer',
		summary: 'Dry-run model download fit on worker {name}',
		description: 'Calculates quantization size, RAM/VRAM fit, and free disk headroom on worker {name} without starting a download.',
		params: [{ name: 'name', in: 'path', type: 'string', required: true, sampleVal: 'worker-a', description: 'Worker node name.' }],
		bodyFields: [{ name: 'repo', type: 'string', required: true, description: 'Hugging Face repo[:quant] identifier.' }],
		sampleBody: { repo: 'Qwen/Qwen3-4B-GGUF:Q4_K_M' },
		responses: [{ status: 200, label: 'OK', description: 'Dry-run download fit report.', example: { fits_memory: true, fits_disk: true } }]
	},
	{
		id: 'post-admin-nodes-name-download',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/nodes/{name}/download',
		auth: 'admin_bearer',
		summary: 'Trigger opt-in model download on worker {name}',
		description: 'Starts a verified Hugging Face download on worker {name} (requires --allow-downloads on the worker service).',
		params: [{ name: 'name', in: 'path', type: 'string', required: true, sampleVal: 'worker-a', description: 'Worker node name.' }],
		bodyFields: [{ name: 'repo', type: 'string', required: true, description: 'Hugging Face repo[:quant] identifier.' }],
		sampleBody: { repo: 'Qwen/Qwen3-4B-GGUF:Q4_K_M' },
		responses: [{ status: 200, label: 'OK', description: 'Download status payload.' }]
	},
	{
		id: 'post-admin-nodes-name-stage',
		group: 'slots_nodes',
		method: 'POST',
		path: '/admin/nodes/{name}/stage',
		auth: 'admin_bearer',
		summary: 'Stream-stage a local model over LAN to worker {name}',
		description: 'Streams a locally cached GGUF artifact from the coordinator to worker {name} with SHA-256 and GGUF header verification.',
		params: [{ name: 'name', in: 'path', type: 'string', required: true, sampleVal: 'worker-a', description: 'Worker node name.' }],
		bodyFields: [{ name: 'model', type: 'string', required: true, description: 'Configured local model alias to stage.' }],
		sampleBody: { model: 'qwen3-4b' },
		responses: [{ status: 200, label: 'OK', description: 'Staging transfer receipt.' }]
	},
	{
		id: 'get-admin-live',
		group: 'queue_tasks',
		method: 'GET',
		path: '/admin/live',
		auth: 'admin_bearer',
		summary: 'Inspect active live streams and upcoming queued prompts',
		description: 'Returns active generation streams per slot (tok/s, elapsed_ms, request_id, stop_reason, preview lines when enabled) and upcoming FIFO entries.',
		responses: [{ status: 200, label: 'OK', description: 'Live stream and upcoming queue snapshot.', example: { slots: [], upcoming: [] } }]
	},
	{
		id: 'post-admin-live-cancel',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/live/{target}/cancel',
		auth: 'admin_bearer',
		summary: 'Abort an active in-flight generation by request_id or slot',
		description: 'Drops the upstream backend connection for an active request_id or slot name/UUID, emitting prompt_cancelled_by_user (do_not_resubmit: true) without marking worker nodes down or penalizing model scorecards.',
		params: [{ name: 'target', in: 'path', type: 'string', required: true, sampleVal: 'worker-gpu', description: 'Active gateway request_id (req_...) or slot name/UUID.' }],
		bodyFields: [
			{ name: 'reason', type: 'string', description: 'Optional operator cancellation reason.' },
			{ name: 'expected_request_id', type: 'string', description: 'Optional race-guard request_id; returns 409 if the slot moved on to a newer prompt.' }
		],
		sampleBody: { reason: 'dashboard_stop' },
		responses: [
			{ status: 200, label: 'OK', description: 'Active generation aborted cleanly.', example: { cancelled: true, slot: 'worker-gpu', reason: 'dashboard_stop' } },
			{ status: 409, label: 'Conflict', description: 'Target slot has already moved on to a newer request_id.' },
			{ status: 404, label: 'Not Found', description: 'No active in-flight generation matched target.' }
		]
	},
	{
		id: 'get-admin-queue',
		group: 'queue_tasks',
		method: 'GET',
		path: '/admin/queue',
		auth: 'admin_bearer',
		summary: 'Inspect per-model queues, holds, pools, and LB metrics',
		description: 'Returns waiting/in-flight counts per model, reserve waiters, virtual pools, task holds, and adaptive load-balancer stats.',
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Queue and load-balancer snapshot.',
				example: { models: {}, reserve_waiting: [], holds: [], load_balancing: { mode: 'adaptive', affinity_hits: 12 } }
			}
		]
	},
	{
		id: 'post-admin-queue-cancel',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/queue/{request_id}/cancel',
		auth: 'admin_bearer',
		summary: 'Cancel a queued prompt before dispatch',
		description: 'Cancels a waiting ticket by request_id (returns 409 Conflict if the prompt has already transitioned to running on a slot).',
		params: [{ name: 'request_id', in: 'path', type: 'string', required: true, sampleVal: 'req-1735680000-1', description: 'Queued request ID.' }],
		bodyFields: [{ name: 'reason', type: 'string', description: 'Optional operator cancellation reason.' }],
		sampleBody: { reason: 'Cancelled from API console' },
		responses: [
			{ status: 200, label: 'OK', description: 'Prompt cancelled cleanly.', example: { cancelled: true } },
			{ status: 409, label: 'Conflict', description: 'Prompt is already running on a backend slot.' }
		]
	},
	{
		id: 'post-admin-queue-dismiss-batch',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/queue/dismiss',
		auth: 'admin_bearer',
		summary: 'Batch-dismiss selected or all crash-recovered interrupted prompts',
		description: 'Atomically deletes selected (request_ids) or all (all: true) non-retrying interrupted entries, skipping entries currently retrying.',
		bodyFields: [
			{ name: 'all', type: 'boolean', description: 'Dismiss all non-retrying interrupted prompts.' },
			{ name: 'request_ids', type: 'string[]', description: 'Specific interrupted request IDs to dismiss.' }
		],
		sampleBody: { all: true },
		responses: [{ status: 200, label: 'OK', description: 'Batch dismiss result.', example: { dismissed: 2, request_ids: ['req-1', 'req-2'], skipped_retrying: 0 } }]
	},
	{
		id: 'post-admin-queue-retry-batch',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/queue/retry',
		auth: 'admin_bearer',
		summary: 'Batch-retry selected or all incomplete crash-recovered prompts',
		description: 'Claims eligible incomplete entries into retrying state and replays them asynchronously on the gateway.',
		bodyFields: [
			{ name: 'all_incomplete', type: 'boolean', description: 'Retry all incomplete replayable interrupted prompts.' },
			{ name: 'request_ids', type: 'string[]', description: 'Specific incomplete interrupted request IDs to retry.' },
			{ name: 'model', type: 'string', description: 'Optional model override (such as "auto" or another configured model name).' }
		],
		sampleBody: { all_incomplete: true },
		responses: [{ status: 202, label: 'Accepted', description: 'Batch retry scheduled.', example: { retrying: 2, request_ids: ['req-1', 'req-2'], skipped: 0 } }]
	},
	{
		id: 'post-admin-queue-dismiss',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/queue/{request_id}/dismiss',
		auth: 'admin_bearer',
		summary: 'Dismiss one crash-recovered interrupted prompt',
		description: 'Removes a crash-recovered entry from the queue store (returns 409 Conflict if currently retrying).',
		params: [{ name: 'request_id', in: 'path', type: 'string', required: true, sampleVal: 'req-1735680000-1', description: 'Request ID.' }],
		sampleBody: {},
		responses: [
			{ status: 200, label: 'OK', description: 'Entry dismissed.', example: { dismissed: true } },
			{ status: 409, label: 'Conflict', description: 'Entry is currently retrying and cannot be dismissed.' }
		]
	},
	{
		id: 'post-admin-queue-retry',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/queue/{request_id}/retry',
		auth: 'admin_bearer',
		summary: 'Force-retry one incomplete crash-recovered prompt',
		description: 'Claims an incomplete crash-recovered prompt into retrying state, replays it asynchronously, and stores bounded retry_output on completion.',
		params: [{ name: 'request_id', in: 'path', type: 'string', required: true, sampleVal: 'req-1735680000-1', description: 'Interrupted request ID.' }],
		bodyFields: [
			{ name: 'model', type: 'string', description: 'Optional model override (such as "auto" or another configured model name).' }
		],
		sampleBody: {},
		responses: [
			{ status: 202, label: 'Accepted', description: 'Retry started.', example: { retrying: true, request_id: 'req-1735680000-1' } },
			{ status: 409, label: 'Conflict', description: 'Prompt is already retrying or already complete.' },
			{ status: 422, label: 'Unprocessable Entity', description: 'Binary multipart upload cannot be replayed.' }
		]
	},
	{
		id: 'post-admin-tasks-hold',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/tasks/{id}/hold',
		auth: 'admin_bearer',
		summary: 'Claim or bind a persistent task slot hold',
		description: 'Reserves a slot for task {id} across multi-step agent turns.',
		params: [{ name: 'id', in: 'path', type: 'string', required: true, sampleVal: 'task-42', description: 'Task ID.' }],
		bodyFields: [
			{ name: 'slot', type: 'string', description: 'Optional slot name or UUID to claim.' },
			{ name: 'model', type: 'string', description: 'Optional model alias.' },
			{ name: 'steps_declared', type: 'integer', description: 'Optional total planned steps.' }
		],
		sampleBody: { slot: 'local-gpu', steps_declared: 3 },
		responses: [{ status: 200, label: 'OK', description: 'Active hold metadata.' }]
	},
	{
		id: 'post-admin-tasks-heartbeat',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/tasks/{id}/heartbeat',
		auth: 'admin_bearer',
		summary: 'Refresh task hold heartbeat',
		description: 'Extends liveness on task hold {id} for remote or long-running orchestrators.',
		params: [{ name: 'id', in: 'path', type: 'string', required: true, sampleVal: 'task-42', description: 'Task ID.' }],
		sampleBody: {},
		responses: [{ status: 200, label: 'OK', description: 'Heartbeat recorded.', example: { ok: true } }]
	},
	{
		id: 'post-admin-tasks-release',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/tasks/{id}/release',
		auth: 'admin_bearer',
		summary: 'Release one task hold',
		description: 'Releases the persistent slot claim held by task {id}.',
		params: [{ name: 'id', in: 'path', type: 'string', required: true, sampleVal: 'task-42', description: 'Task ID.' }],
		sampleBody: {},
		responses: [{ status: 200, label: 'OK', description: 'Hold released.', example: { released: true } }]
	},
	{
		id: 'post-admin-tasks-release-all',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/tasks/release-all',
		auth: 'admin_bearer',
		summary: 'Release all active task holds',
		description: 'Clears every persistent task hold across local and remote slots.',
		sampleBody: {},
		responses: [{ status: 200, label: 'OK', description: 'Number of holds released.', example: { released: 1 } }]
	},
	{
		id: 'post-admin-plan',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/plan',
		auth: 'admin_bearer',
		summary: 'Compute or apply multi-subtask fleet placement',
		description: 'Plans parallel subtask placement across available nodes/slots and optionally acquires lease holds when apply=true.',
		bodyFields: [
			{ name: 'task_id', type: 'string', description: 'Optional batch task identifier.' },
			{ name: 'subtasks', type: 'Array<{id: string, role: string, model?: string}>', required: true, description: 'Subtasks to place across fleet.' },
			{ name: 'apply', type: 'boolean', description: 'Acquire placement leases and warm target slots immediately.' }
		],
		sampleBody: {
			task_id: 'batch-review-1',
			apply: false,
			subtasks: [
				{ id: 's1', role: 'code' },
				{ id: 's2', role: 'triage' }
			]
		},
		responses: [{ status: 200, label: 'OK', description: 'Computed subtask-to-slot/node placement plan.' }]
	},
	{
		id: 'post-admin-plan-release',
		group: 'queue_tasks',
		method: 'POST',
		path: '/admin/plan/{task_id}/release',
		auth: 'admin_bearer',
		summary: 'Release a multi-subtask placement lease',
		description: 'Frees all slot leases reserved under batch {task_id}.',
		params: [{ name: 'task_id', in: 'path', type: 'string', required: true, sampleVal: 'batch-review-1', description: 'Placement batch task ID.' }],
		sampleBody: {},
		responses: [{ status: 200, label: 'OK', description: 'Placement lease released.' }]
	},
	{
		id: 'get-admin-resources',
		group: 'queue_tasks',
		method: 'GET',
		path: '/admin/resources',
		auth: 'admin_bearer',
		summary: 'Inspect live RAM, VRAM, reserve preset, and app-guard',
		description: 'Reports real-time host memory headroom, configured reserve preset (dedicated, shared, light), and desktop app-guard assessments.',
		responses: [{ status: 200, label: 'OK', description: 'Resource headroom and reserve state.', example: { preset: 'shared', ram_total_gib: 32.0 } }]
	}
];
