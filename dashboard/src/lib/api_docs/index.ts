// dashboard/src/lib/api_docs/index.ts
// Unified Gateway API catalog entry point and search/filter helpers.

import { CONTROL_AND_WEBHOOK_ENDPOINTS } from './catalog_control.ts';
import { CORE_ENDPOINTS } from './catalog_core.ts';
import { FLEET_AND_QUEUE_ENDPOINTS } from './catalog_fleet_queue.ts';
import { ROUTER_AND_TELEMETRY_ENDPOINTS } from './catalog_router_telemetry.ts';
import {
	API_GROUPS,
	X_LOCAILITY_HEADERS,
	type ApiEndpointDef,
	type ApiGroupDef,
	type ApiGroupId,
	type HttpMethod
} from './types.ts';

export {
	API_GROUPS,
	X_LOCAILITY_HEADERS,
	type ApiEndpointDef,
	type ApiGroupDef,
	type ApiGroupId,
	type HttpMethod
};
export {
	buildCurlSnippet,
	buildFetchSnippet,
	buildSdkSnippet,
	resolveEndpointPath
} from './snippets.ts';

export const ALL_API_ENDPOINTS: readonly ApiEndpointDef[] = [
	...CORE_ENDPOINTS,
	...FLEET_AND_QUEUE_ENDPOINTS,
	...ROUTER_AND_TELEMETRY_ENDPOINTS,
	...CONTROL_AND_WEBHOOK_ENDPOINTS
];

const ENDPOINT_BY_ID = new Map<string, ApiEndpointDef>(
	ALL_API_ENDPOINTS.map((ep) => [ep.id, ep])
);

export type MethodFilter = 'ALL' | HttpMethod | 'STREAM';

export function findApiEndpointById(id: string): ApiEndpointDef | undefined {
	const clean = id.trim().replace(/^#/, '');
	return ENDPOINT_BY_ID.get(clean);
}

export function filterApiEndpoints(
	query: string,
	methodFilter: MethodFilter = 'ALL'
): ApiEndpointDef[] {
	const q = query.trim().toLowerCase();
	const tokens = q ? q.split(/\s+/).filter(Boolean) : [];

	return ALL_API_ENDPOINTS.filter((ep) => {
		if (methodFilter === 'STREAM') {
			if (ep.transport !== 'sse' && ep.transport !== 'ws' && ep.path !== '/v1/chat/completions') {
				return false;
			}
		} else if (methodFilter !== 'ALL' && ep.method !== methodFilter) {
			return false;
		}

		if (tokens.length === 0) return true;
		const hay = [
			ep.method.toLowerCase(),
			ep.path.toLowerCase(),
			ep.summary.toLowerCase(),
			ep.description.toLowerCase(),
			...(ep.keywords ?? []).map((k) => k.toLowerCase())
		].join(' ');
		return tokens.every((tok) => hay.includes(tok));
	});
}

export function methodBadgeClasses(method: HttpMethod, transport?: string): string {
	if (transport === 'sse' || transport === 'ws') {
		return 'border-accent/45 bg-accent/15 text-accent';
	}
	switch (method) {
		case 'GET':
			return 'border-info/45 bg-info/15 text-info';
		case 'POST':
			return 'border-success/45 bg-success/15 text-success';
		case 'DELETE':
			return 'border-error/45 bg-error/15 text-error';
	}
}
