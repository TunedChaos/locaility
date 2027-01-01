// dashboard/src/lib/utils/nav_catalog.ts
import { ALL_API_ENDPOINTS } from '../api_docs/index.ts';
import { ALL_SECTION_LIST, CONTROL_TAB_SECTIONS, PAGE_SECTIONS } from './nav_sections_data.ts';

export { CONTROL_TAB_SECTIONS, PAGE_SECTIONS };

export type PrimaryRouteKey =
	| 'overview'
	| 'live'
	| 'nodes'
	| 'models'
	| 'energy'
	| 'control'
	| 'api';
export type PrimaryRoutePath =
	| '/'
	| '/live'
	| '/nodes'
	| '/models'
	| '/energy'
	| '/control'
	| '/api';
export type ControlTabId = 'preferences' | 'gateway' | 'nodes' | 'models' | 'energy' | 'system';

export interface PrimaryRouteDef {
	readonly key: PrimaryRouteKey;
	readonly label: string;
	readonly shortLabel: string;
	readonly path: PrimaryRoutePath;
	readonly exact: boolean;
}

export interface ControlTabDef {
	readonly id: ControlTabId;
	readonly label: string;
	readonly shortLabel: string;
	readonly pathPrefixes: readonly string[];
}

export interface SectionEntry {
	readonly id: string;
	readonly label: string;
	readonly shortLabel: string;
	readonly route: PrimaryRoutePath;
	readonly controlTab?: ControlTabId;
	readonly parentSectionId?: string;
	readonly keywords: readonly string[];
}

export interface JumpTarget {
	readonly id: string;
	readonly kind: 'page' | 'control-tab' | 'card' | 'api-endpoint';
	readonly label: string;
	readonly subtitle: string;
	readonly route: PrimaryRoutePath;
	readonly controlTab: ControlTabId | null;
	readonly sectionId: string | null;
	readonly keywords: readonly string[];
}

export const PRIMARY_ROUTES: readonly PrimaryRouteDef[] = [
	{ key: 'overview', label: 'Overview', shortLabel: 'Overview', path: '/', exact: true },
	{ key: 'live', label: 'Live & Queue', shortLabel: 'Live', path: '/live', exact: false },
	{ key: 'nodes', label: 'Nodes & Slots', shortLabel: 'Nodes', path: '/nodes', exact: false },
	{ key: 'models', label: 'Models & Profiles', shortLabel: 'Models', path: '/models', exact: false },
	{ key: 'energy', label: 'Energy & UPS', shortLabel: 'Energy', path: '/energy', exact: false },
	{ key: 'control', label: 'Control Panel', shortLabel: 'Control', path: '/control', exact: false },
	{ key: 'api', label: 'API Reference', shortLabel: 'API', path: '/api', exact: false }
] as const;

export const CONTROL_TABS: readonly ControlTabDef[] = [
	{
		id: 'preferences',
		label: 'Preferences & Setup',
		shortLabel: 'Preferences',
		pathPrefixes: ['preferences']
	},
	{
		id: 'gateway',
		label: 'Gateway, Routing & Reserves',
		shortLabel: 'Gateway & Router',
		pathPrefixes: [
			'gateway',
			'router',
			'load_balancer',
			'reserves',
			'resources',
			'dashboard',
			'queue_store',
			'privacy',
			'cloud_rates'
		]
	},
	{
		id: 'nodes',
		label: 'Nodes, Discovery & SSH',
		shortLabel: 'Nodes & SSH',
		pathPrefixes: ['nodes', 'discovery']
	},
	{
		id: 'models',
		label: 'Models, Runtime & Cleanup',
		shortLabel: 'Models & Cleanup',
		pathPrefixes: [
			'runtime',
			'llamacpp',
			'vllm',
			'mlx',
			'models',
			'models_cleanup',
			'model_profiles',
			'profiles',
			'profile_posture',
			'slots',
			'storage_pools',
			'default_model',
			'threads',
			'nice',
			'load_timeout',
			'busy_timeout',
			'no_gpu_pinning'
		]
	},
	{
		id: 'energy',
		label: 'Energy & UPS Protection',
		shortLabel: 'Energy & UPS',
		pathPrefixes: ['energy']
	},
	{
		id: 'system',
		label: 'Rules, Webhooks, Services & Doctor',
		shortLabel: 'Rules & Services',
		pathPrefixes: ['rules', 'hooks', 'mcp', 'webhooks', 'monitor']
	}
] as const;

const CONTROL_TAB_IDS = new Set<string>(CONTROL_TABS.map((t) => t.id));
const SECTION_BY_ID = new Map<string, SectionEntry>(ALL_SECTION_LIST.map((s) => [s.id, s]));
const ROUTE_LABEL_BY_PATH = new Map<string, string>(
	PRIMARY_ROUTES.map((r) => [r.path, r.label])
);
const CONTROL_LABEL_BY_ID = new Map<ControlTabId, string>(
	CONTROL_TABS.map((t) => [t.id, t.label])
);

const ALL_JUMP_TARGETS: readonly JumpTarget[] = [
	...PRIMARY_ROUTES.map(
		(r): JumpTarget => ({
			id: `page:${r.key}`,
			kind: 'page',
			label: r.label,
			subtitle: 'Dashboard View',
			route: r.path,
			controlTab: null,
			sectionId: null,
			keywords: [r.key, r.label.toLowerCase(), r.shortLabel.toLowerCase()]
		})
	),
	...CONTROL_TABS.map(
		(t): JumpTarget => ({
			id: `tab:${t.id}`,
			kind: 'control-tab',
			label: t.label,
			subtitle: 'Control Panel Domain',
			route: '/control',
			controlTab: t.id,
			sectionId: null,
			keywords: [t.id, t.label.toLowerCase(), t.shortLabel.toLowerCase(), ...t.pathPrefixes]
		})
	),
	...ALL_SECTION_LIST.map((s): JumpTarget => {
		const subtitle = s.controlTab
			? `Control Panel / ${CONTROL_LABEL_BY_ID.get(s.controlTab) ?? s.controlTab}`
			: (ROUTE_LABEL_BY_PATH.get(s.route) ?? 'Overview');
		return {
			id: `card:${s.id}`,
			kind: 'card',
			label: s.label,
			subtitle,
			route: s.route,
			controlTab: s.controlTab ?? null,
			sectionId: s.id,
			keywords: [s.id, s.shortLabel.toLowerCase(), ...s.keywords]
		};
	}),
	...ALL_API_ENDPOINTS.map(
		(ep): JumpTarget => ({
			id: `api:${ep.id}`,
			kind: 'api-endpoint',
			label: `${ep.method} ${ep.path}`,
			subtitle: `API Reference / ${ep.summary}`,
			route: '/api',
			controlTab: null,
			sectionId: ep.id,
			keywords: [
				'api',
				'openapi',
				ep.method.toLowerCase(),
				ep.path.toLowerCase(),
				...(ep.keywords ?? [])
			]
		})
	)
];

export function isKnownSectionId(sectionId: string): boolean {
	return SECTION_BY_ID.has(sectionId);
}

export function resolveControlTabFromUrl(
	search: string,
	hash = ''
): { tab: ControlTabId; sectionId: string | null } {
	const rawHash = hash.startsWith('#') ? hash.slice(1) : hash;
	const cleanHash = rawHash.startsWith('card-') ? rawHash.slice(5) : rawHash;
	const hashSection = cleanHash ? SECTION_BY_ID.get(cleanHash) : undefined;
	const validSectionId =
		hashSection && hashSection.route === '/control' ? hashSection.id : null;

	let tabParam = '';
	if (search) {
		const q = search.startsWith('?') ? search.slice(1) : search;
		const params = new URLSearchParams(q);
		tabParam = (params.get('tab') ?? '').trim().toLowerCase();
	}

	if (CONTROL_TAB_IDS.has(tabParam)) {
		const explicitTab = tabParam as ControlTabId;
		if (hashSection?.controlTab && hashSection.controlTab !== explicitTab) {
			return { tab: hashSection.controlTab, sectionId: validSectionId };
		}
		return { tab: explicitTab, sectionId: validSectionId };
	}

	if (hashSection?.controlTab) {
		return { tab: hashSection.controlTab, sectionId: validSectionId };
	}

	return { tab: 'preferences', sectionId: null };
}

function classifyDirtyPathToTab(path: string): ControlTabId {
	if (
		path.startsWith('gateway.node_health_') ||
		path === 'gateway.node_failure_threshold'
	) {
		return 'nodes';
	}
	if (path === 'rules.max_send_backs') {
		return 'gateway';
	}
	if (
		path === 'resources.cgroup_sandbox' ||
		path === 'resources.max_swap_delta_gib'
	) {
		return 'models';
	}
	const top = (path.split('.')[0] ?? '').trim();
	const matched = CONTROL_TABS.find((t) => t.pathPrefixes.includes(top));
	return matched ? matched.id : 'gateway';
}

export function countDirtyByControlTab(
	dirtyPaths: readonly string[],
	draftSetup: Record<string, string>,
	draftPrefs: Record<string, string>
): Record<ControlTabId, number> {
	const out: Record<ControlTabId, number> = {
		preferences: Object.keys(draftSetup).length + Object.keys(draftPrefs).length,
		gateway: 0,
		nodes: 0,
		models: 0,
		energy: 0,
		system: 0
	};

	for (const rawPath of dirtyPaths) {
		const trimmed = rawPath.trim();
		if (!trimmed) continue;
		out[classifyDirtyPathToTab(trimmed)] += 1;
	}
	return out;
}

export function expandChainForSection(sectionId: string): string[] {
	const entry = SECTION_BY_ID.get(sectionId);
	if (!entry) return [];
	const chain: string[] = [entry.id];
	let cur = entry;
	let guard = 0;
	while (cur.parentSectionId && guard < 6) {
		const parent = SECTION_BY_ID.get(cur.parentSectionId);
		if (!parent) break;
		chain.unshift(parent.id);
		cur = parent;
		guard += 1;
	}
	return chain;
}

export function searchJumpTargets(query: string, limit = 24): JumpTarget[] {
	const q = query.trim().toLowerCase();
	if (!q) {
		return ALL_JUMP_TARGETS.filter(
			(t) => t.kind !== 'card' && t.kind !== 'api-endpoint'
		).slice(0, limit);
	}
	const tokens = q.split(/\s+/).filter(Boolean);
	const scored: Array<{ target: JumpTarget; score: number }> = [];

	for (const target of ALL_JUMP_TARGETS) {
		const labelLow = target.label.toLowerCase();
		const subLow = target.subtitle.toLowerCase();
		const kwList = target.keywords.map((k) => k.toLowerCase());

		let totalScore = 0;
		let allMatched = true;
		for (const tok of tokens) {
			let tokScore = 0;
			if (labelLow === tok || kwList.includes(tok)) {
				tokScore = 100;
			} else if (labelLow.startsWith(tok) || kwList.some((k) => k.startsWith(tok))) {
				tokScore = 75;
			} else if (labelLow.includes(tok) || kwList.some((k) => k.includes(tok))) {
				tokScore = 50;
			} else if (subLow.includes(tok)) {
				tokScore = 20;
			}
			if (tokScore === 0) {
				allMatched = false;
				break;
			}
			totalScore += tokScore;
		}
		if (!allMatched) continue;
		const isApiQuery = tokens.some(
			(t) => t.startsWith('/') || t === 'api' || t === 'openapi' || t === 'llms.txt'
		);
		if (target.kind === 'card') totalScore += isApiQuery ? 5 : 30;
		else if (target.kind === 'page' || target.kind === 'control-tab') {
			totalScore += isApiQuery ? 0 : 25;
		}
		scored.push({ target, score: totalScore });
	}

	scored.sort((a, b) => b.score - a.score);
	return scored.slice(0, limit).map((s) => s.target);
}

export function applyManyCollapsed(
	current: Record<string, boolean>,
	ids: readonly string[],
	collapsed: boolean
): Record<string, boolean> {
	if (ids.length === 0) return current;
	const next: Record<string, boolean> = { ...current };
	for (const id of ids) {
		next[id] = collapsed;
	}
	return next;
}

export function areAllIdsCollapsed(
	current: Record<string, boolean>,
	ids: readonly string[],
	defaultOpen = true
): boolean {
	if (ids.length === 0) return false;
	return ids.every((id) =>
		Object.prototype.hasOwnProperty.call(current, id) ? Boolean(current[id]) : !defaultOpen
	);
}

export function findActivePrimaryRoute(pathname: string, rootHref: string): PrimaryRouteDef {
	const normPath =
		pathname.endsWith('/') && pathname.length > 1 ? pathname.slice(0, -1) : pathname;
	const normRoot =
		rootHref.endsWith('/') && rootHref.length > 1 ? rootHref.slice(0, -1) : rootHref;

	for (const route of PRIMARY_ROUTES) {
		if (route.exact) continue;
		const full = `${normRoot}${route.path}`;
		if (normPath === full || normPath.startsWith(`${full}/`)) {
			return route;
		}
	}
	return PRIMARY_ROUTES[0];
}
