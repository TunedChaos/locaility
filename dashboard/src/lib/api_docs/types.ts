// dashboard/src/lib/api_docs/types.ts
// Typed schema definitions for the built-in Cloudflare-style Gateway API Reference.

export type HttpMethod = 'GET' | 'POST' | 'DELETE';
export type ApiTransportKind = 'json' | 'sse' | 'ws';
export type ApiAuthLevel = 'public' | 'admin_bearer';

export type ApiGroupId =
	| 'inference'
	| 'events'
	| 'slots_nodes'
	| 'queue_tasks'
	| 'router_models'
	| 'telemetry_energy'
	| 'control_plane';

export interface ApiGroupDef {
	readonly id: ApiGroupId;
	readonly title: string;
	readonly shortTitle: string;
	readonly description: string;
}

export interface ApiParamDef {
	readonly name: string;
	readonly in: 'path' | 'query' | 'header';
	readonly type: string;
	readonly required?: boolean;
	readonly defaultVal?: string;
	readonly sampleVal?: string;
	readonly description: string;
}

export interface ApiFieldDef {
	readonly name: string;
	readonly type: string;
	readonly required?: boolean;
	readonly description: string;
}

export interface ApiResponseDef {
	readonly status: number;
	readonly label: string;
	readonly description: string;
	readonly example?: unknown;
}

export interface ApiEndpointDef {
	readonly id: string;
	readonly group: ApiGroupId;
	readonly method: HttpMethod;
	readonly path: string;
	readonly transport?: ApiTransportKind;
	readonly auth: ApiAuthLevel;
	readonly summary: string;
	readonly description: string;
	readonly params?: readonly ApiParamDef[];
	readonly bodyFields?: readonly ApiFieldDef[];
	readonly sampleBody?: Record<string, unknown>;
	readonly responses: readonly ApiResponseDef[];
	readonly keywords?: readonly string[];
}

export interface LocailityHeaderDoc {
	readonly name: string;
	readonly direction: 'request' | 'response' | 'both';
	readonly example: string;
	readonly description: string;
}

export const API_GROUPS: readonly ApiGroupDef[] = [
	{
		id: 'inference',
		title: 'Inference & Protocols',
		shortTitle: 'Inference (/v1)',
		description:
			'OpenAI Chat, Completions, Embeddings, Models, Anthropic Messages, and OpenAI Responses protocol endpoints.'
	},
	{
		id: 'events',
		title: 'Health, OpenAPI & Event Bus',
		shortTitle: 'Health & Events',
		description:
			'Unauthenticated liveness probe, live OpenAPI 3.1.0 schema, SSE/WebSocket lifecycle event feeds, and zero-polling event waits.'
	},
	{
		id: 'slots_nodes',
		title: 'Slots, Nodes & Staging',
		shortTitle: 'Slots & Nodes',
		description:
			'Inspect local and remote worker slots (with UUIDs), load or unload models by name or UUID, trigger node discovery, and stage models over LAN.'
	},
	{
		id: 'queue_tasks',
		title: 'Queue, Task Holds & Placement',
		shortTitle: 'Queue & Tasks',
		description:
			'Live prompt/output streams, per-model FIFO queue cancellation, persistent multi-round task holds, and multi-subtask fleet placement.'
	},
	{
		id: 'router_models',
		title: 'Router, Models & Benchmarks',
		shortTitle: 'Router & Bench',
		description:
			'Bandit right-sizing decision explainer, challenger radar, 4-tier hardware fit planner, parameter profiles, and speed/calibration benchmarks.'
	},
	{
		id: 'telemetry_energy',
		title: 'Telemetry, History & Energy',
		shortTitle: 'Usage & Energy',
		description:
			'Local vs cloud usage ROI, skip/cloud accounting, time-series history analytics, RAM/VRAM process forensics, and GPU/CPU/UPS energy reports.'
	},
	{
		id: 'control_plane',
		title: 'Control Plane & Webhooks',
		shortTitle: 'Control & Webhooks',
		description:
			'Typed config inspection and patching, idle-staged mutations, backups, SQLite maintenance, remote worker administration, and outbound webhooks.'
	}
] as const;

export const X_LOCAILITY_HEADERS: readonly LocailityHeaderDoc[] = [
	{
		name: 'X-LOCAILITY-Slot',
		direction: 'both',
		example: 'local-gpu (or 550e8400)',
		description:
			'On requests: prefer or pin a specific slot by name or UUID (full UUID or 8+ hex prefix). On responses: echoes the serving slot name.'
	},
	{
		name: 'X-LOCAILITY-Slot-UUID',
		direction: 'response',
		example: '550e8400-e29b-41d4-a716-446655440000',
		description: 'Stable 36-character RFC 4122 UUID of the slot that executed the inference call.'
	},
	{
		name: 'X-LOCAILITY-Node',
		direction: 'both',
		example: 'local (or worker-a / UUID)',
		description:
			'On requests: prefer or pin a node by name or worker UUID. On responses: echoes the serving node name.'
	},
	{
		name: 'X-LOCAILITY-Node-UUID',
		direction: 'response',
		example: '7c9e6679-7425-40de-944b-e07fc1f90ae7',
		description: 'Stable 36-character RFC 4122 UUID of the host or remote worker node that served the request.'
	},
	{
		name: 'X-LOCAILITY-Pin-Mode',
		direction: 'request',
		example: 'preferred | strict',
		description:
			'Controls target slot/node enforcement: preferred (default, fails over to healthy siblings) or strict (fails fast with 503 if unavailable).'
	},
	{
		name: 'X-LOCAILITY-Task',
		direction: 'request',
		example: 'refactor-auth-42',
		description:
			'Claims a persistent slot hold for multi-turn agent loops so concurrent background jobs do not evict the active model.'
	},
	{
		name: 'X-LOCAILITY-Agent',
		direction: 'request',
		example: 'antigravity',
		description: 'Tags usage telemetry, contention tracking, and live stream attribution with the calling agent.'
	},
	{
		name: 'X-LOCAILITY-Urgency',
		direction: 'request',
		example: 'interactive | normal | background',
		description: 'Bandit latency SLA hint controlling right-sizing vs deep NVMe/CPU background tiers.'
	},
	{
		name: 'X-LOCAILITY-API-Version',
		direction: 'both',
		example: '1',
		description: 'Frozen Admin API major contract version (currently 1).'
	}
] as const;
