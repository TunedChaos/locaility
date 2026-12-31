// dashboard/src/lib/utils/nav_catalog.ts

export type PrimaryRouteKey = 'overview' | 'live' | 'nodes' | 'models' | 'energy' | 'control';
export type ControlTabId = 'preferences' | 'gateway' | 'nodes' | 'models' | 'energy' | 'system';

export interface PrimaryRouteDef {
	readonly key: PrimaryRouteKey;
	readonly label: string;
	readonly shortLabel: string;
	readonly path: '/' | '/live' | '/nodes' | '/models' | '/energy' | '/control';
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
	readonly route: '/' | '/live' | '/nodes' | '/models' | '/energy' | '/control';
	readonly controlTab?: ControlTabId;
	readonly parentSectionId?: string;
	readonly keywords: readonly string[];
}

export interface JumpTarget {
	readonly id: string;
	readonly kind: 'page' | 'control-tab' | 'card';
	readonly label: string;
	readonly subtitle: string;
	readonly route: '/' | '/live' | '/nodes' | '/models' | '/energy' | '/control';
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
	{ key: 'control', label: 'Control Panel', shortLabel: 'Control', path: '/control', exact: false }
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
		pathPrefixes: ['runtime', 'llamacpp', 'vllm', 'mlx', 'models', 'models_cleanup', 'profiles']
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

const OVERVIEW_SECTIONS: readonly SectionEntry[] = [
	{
		id: 'health',
		label: 'Health',
		shortLabel: 'Health',
		route: '/',
		keywords: ['health', 'status', 'slots', 'queued', 'running', 'idle timeout']
	},
	{
		id: 'usage',
		label: 'Usage ROI & Net Savings',
		shortLabel: 'Usage ROI',
		route: '/',
		keywords: ['usage', 'roi', 'savings', 'tokens', 'cost', 'spend', 'warm hit', 'retry']
	},
	{
		id: 'overview-live',
		label: 'Active Live Streams',
		shortLabel: 'Live Streams',
		route: '/',
		keywords: ['live', 'streams', 'active', 'tok/s', 'upcoming']
	},
	{
		id: 'overview-fleet',
		label: 'Fleet & Power Snapshot',
		shortLabel: 'Fleet & Power',
		route: '/',
		keywords: ['fleet', 'nodes', 'power', 'gpu draw', 'cpu draw', 'wall', 'ups']
	},
	{
		id: 'monitor',
		label: 'Usage Monitor & Forensics',
		shortLabel: 'Monitor',
		route: '/',
		keywords: ['monitor', 'forensics', 'ram', 'vram', 'oom', 'swap', 'processes']
	},
	{
		id: 'history',
		label: 'History Analytics',
		shortLabel: 'History',
		route: '/',
		keywords: ['history', 'analytics', 'charts', 'trends', 'ranges']
	}
];

const HISTORY_CHILD_SECTIONS: readonly SectionEntry[] = [
	{
		id: 'share',
		label: 'Local vs Cloud Share',
		shortLabel: 'Share',
		route: '/',
		parentSectionId: 'history',
		keywords: ['share', 'local', 'cloud', 'ratio']
	},
	{
		id: 'savings',
		label: 'Savings History',
		shortLabel: 'Savings',
		route: '/',
		parentSectionId: 'history',
		keywords: ['savings', 'net saved', 'cloud spend', 'power cost']
	},
	{
		id: 'load',
		label: 'Queue & Load History',
		shortLabel: 'Load',
		route: '/',
		parentSectionId: 'history',
		keywords: ['load', 'queue', 'concurrency', 'history']
	},
	{
		id: 'effort',
		label: 'Effort & Retries',
		shortLabel: 'Effort',
		route: '/',
		parentSectionId: 'history',
		keywords: ['effort', 'retries', 'escalations', 'rounds']
	},
	{
		id: 'routing-sources',
		label: 'Bandit & Failover Routing',
		shortLabel: 'Routing',
		route: '/',
		parentSectionId: 'history',
		keywords: ['routing', 'sources', 'bandit', 'failover', 'bypass', 'pinned']
	},
	{
		id: 'models',
		label: 'Model Performance History',
		shortLabel: 'Model Perf',
		route: '/',
		parentSectionId: 'history',
		keywords: ['model performance', 'throughput', 'tok/s', 'history']
	}
];

const LIVE_SECTIONS: readonly SectionEntry[] = [
	{
		id: 'live',
		label: 'Live Streams & Upcoming Queue',
		shortLabel: 'Live Streams',
		route: '/live',
		keywords: ['live', 'streams', 'upcoming', 'cancel', 'tokens', 'feed']
	},
	{
		id: 'queue',
		label: 'Queue, Load Balancer & Task Holds',
		shortLabel: 'Queue & Holds',
		route: '/live',
		keywords: ['queue', 'holds', 'task holds', 'load balancer', 'release']
	}
];

const NODES_SECTIONS: readonly SectionEntry[] = [
	{
		id: 'nodes',
		label: 'Fleet Topology & Worker Nodes',
		shortLabel: 'Fleet Nodes',
		route: '/nodes',
		keywords: ['nodes', 'workers', 'fleet', 'topology', 'discover', 'provision']
	},
	{
		id: 'slots',
		label: 'Configured Slots',
		shortLabel: 'Slots',
		route: '/nodes',
		keywords: ['slots', 'vram', 'memory_gib', 'concurrency', 'placement']
	}
];

const MODELS_SECTIONS: readonly SectionEntry[] = [
	{
		id: 'models-inventory',
		label: 'Configured Models, Prune & Finder',
		shortLabel: 'Inventory & Finder',
		route: '/models',
		keywords: ['models', 'inventory', 'finder', 'download', 'gguf', 'huggingface', 'prune']
	},
	{
		id: 'scorecards',
		label: 'Empirical Bandit Scorecards & Posteriors',
		shortLabel: 'Scorecards',
		route: '/models',
		keywords: ['scorecards', 'bandit', 'posteriors', 'alpha', 'beta', 'priors', 'calibrate']
	},
	{
		id: 'profiles',
		label: 'Parameter Profiles & Posture',
		shortLabel: 'Profiles',
		route: '/models',
		keywords: ['profiles', 'parameters', 'temperature', 'max_tokens', 'posture', 'override']
	},
	{
		id: 'speed',
		label: 'Speed & Throughput Benchmarks',
		shortLabel: 'Benchmarks',
		route: '/models',
		keywords: ['speed', 'benchmarks', 'throughput', 'tok/s', 'ttft', 'wh']
	}
];

const ENERGY_SECTIONS: readonly SectionEntry[] = [
	{
		id: 'energy',
		label: 'Power Draw, Generation & Cumulative Energy',
		shortLabel: 'Power & Energy',
		route: '/energy',
		keywords: ['energy', 'power', 'watts', 'kwh', 'gpu_w', 'cpu_w', 'wall_w', 'solar']
	},
	{
		id: 'ups-status',
		label: 'USB HID UPS Telemetry & Protection',
		shortLabel: 'UPS Status',
		route: '/energy',
		keywords: ['ups', 'battery', 'nut', 'upower', 'online', 'on battery', 'load', 'runtime']
	},
	{
		id: 'utility-rate',
		label: 'Utility Rate & UPS Calibration',
		shortLabel: 'Utility Rate',
		route: '/energy',
		keywords: ['utility', 'rate', 'cost_per_kwh', 'kwh', 'currency', 'tare', 'calibration']
	}
];

export const PAGE_SECTIONS: Record<
	'overview' | 'live' | 'nodes' | 'models' | 'energy',
	readonly SectionEntry[]
> = {
	overview: OVERVIEW_SECTIONS,
	live: LIVE_SECTIONS,
	nodes: NODES_SECTIONS,
	models: MODELS_SECTIONS,
	energy: ENERGY_SECTIONS
} as const;

export const CONTROL_TAB_SECTIONS: Record<ControlTabId, readonly SectionEntry[]> = {
	preferences: [
		{
			id: 'ctrl-preferences',
			label: 'Saved Operator Preferences',
			shortLabel: 'Preferences',
			route: '/control',
			controlTab: 'preferences',
			keywords: ['preferences', 'configure', 'cloud_fallback', 'updates', 'quiet_hours', 'scope']
		},
		{
			id: 'ctrl-setup-options',
			label: 'Progressive Setup Options',
			shortLabel: 'Setup Options',
			route: '/control',
			controlTab: 'preferences',
			keywords: ['setup', 'options', 'unseen', 'acknowledge', 'max_send_backs']
		}
	],
	gateway: [
		{
			id: 'ctrl-gw-router',
			label: 'Bandit Router & Supply-Chain Trust',
			shortLabel: 'Bandit Router',
			route: '/control',
			controlTab: 'gateway',
			keywords: [
				'router',
				'routing',
				'ewma',
				'ewma_alpha',
				'min_mature_samples',
				'trusted_hf_orgs',
				'strict_stage_gguf_header',
				'bandit',
				'prior_strength',
				'cost_profile',
				'exploration'
			]
		},
		{
			id: 'ctrl-gw-tunables',
			label: 'Queue, Task Holds & Loop Tunables',
			shortLabel: 'Queue & Tunables',
			route: '/control',
			controlTab: 'gateway',
			keywords: ['gateway', 'tunables', 'idle_timeout_s', 'max_queue', 'hold', 'timeout']
		},
		{
			id: 'ctrl-gw-privacy',
			label: 'Privacy & Cloud ROI Baselines',
			shortLabel: 'Privacy & ROI',
			route: '/control',
			controlTab: 'gateway',
			keywords: ['privacy', 'secret_guard', 'redact', 'cloud_rates', 'live_capture']
		},
		{
			id: 'ctrl-gw-lb-reserves',
			label: 'Load Balancing, Reserves & Queue Store',
			shortLabel: 'LB & Reserves',
			route: '/control',
			controlTab: 'gateway',
			keywords: ['load_balancer', 'reserves', 'vram', 'ram', 'queue_store', 'valkey', 'sqlite']
		},
		{
			id: 'ctrl-gw-security',
			label: 'Security, Bind Address & Host Allowlists',
			shortLabel: 'Security & Bind',
			route: '/control',
			controlTab: 'gateway',
			keywords: ['security', 'host', 'port', 'bind', 'admin_token_env', 'callback', 'allowlist']
		}
	],
	nodes: [
		{
			id: 'ctrl-nodes-discovery',
			label: 'Coordinator Discovery & Health Polling',
			shortLabel: 'Discovery',
			route: '/control',
			controlTab: 'nodes',
			keywords: ['discovery', 'mdns', 'seeds', 'poll', 'coordinator', 'health']
		},
		{
			id: 'ctrl-nodes-fleet',
			label: 'Worker Nodes & BatchMode SSH Lifecycle',
			shortLabel: 'Workers & SSH',
			route: '/control',
			controlTab: 'nodes',
			keywords: ['worker', 'nodes', 'ssh', 'batchmode', 'hmac', 'attestation', 'transport']
		}
	],
	models: [
		{
			id: 'ctrl-models-runtime',
			label: 'Local Runtime & Process Defaults',
			shortLabel: 'Runtime',
			route: '/control',
			controlTab: 'models',
			keywords: ['runtime', 'llamacpp', 'vllm', 'mlx', 'inspect_gguf_templates', 'flash_attn']
		},
		{
			id: 'ctrl-models-posture',
			label: 'Profile Posture & Remote Registry',
			shortLabel: 'Posture & Sync',
			route: '/control',
			controlTab: 'models',
			keywords: ['posture', 'eco', 'balanced', 'quality', 'registry', 'sync', 'profiles']
		},
		{
			id: 'ctrl-models-cleanup',
			label: 'Unused Model Cleanup & Prune',
			shortLabel: 'Model Cleanup',
			route: '/control',
			controlTab: 'models',
			keywords: ['cleanup', 'prune', 'prune_unused', 'models_cleanup', 'disk']
		}
	],
	energy: [
		{
			id: 'ctrl-energy-sensors',
			label: 'Tariff, Sensor & Solar Surplus Settings',
			shortLabel: 'Tariff & Sensors',
			route: '/control',
			controlTab: 'energy',
			keywords: ['cost_per_kwh', 'kwh', 'tariff', 'currency', 'solar', 'surplus', 'cpu_tdp_w']
		},
		{
			id: 'ctrl-energy-ups-policy',
			label: 'UPS Battery Protection Policy',
			shortLabel: 'UPS Policy',
			route: '/control',
			controlTab: 'energy',
			keywords: [
				'ups',
				'nut',
				'upower',
				'nominal_watts',
				'tare_w',
				'unload_on_battery',
				'low_battery_pct',
				'on_battery_grace_s',
				'resume_min_battery_pct'
			]
		}
	],
	system: [
		{
			id: 'ctrl-sys-rules-hooks',
			label: 'Platform Rules & Local Coding Harnesses',
			shortLabel: 'Rules & Harnesses',
			route: '/control',
			controlTab: 'system',
			keywords: [
				'rules',
				'platform_roles',
				'iterate',
				'max_rounds',
				'windsurf',
				'opencode',
				'claude',
				'codex',
				'gemini',
				'antigravity',
				'harnesses'
			]
		},
		{
			id: 'ctrl-sys-hooks-mcp',
			label: 'Lifecycle Hooks & MCP Client Visibility',
			shortLabel: 'Hooks & MCP',
			route: '/control',
			controlTab: 'system',
			keywords: ['hooks', 'mcp', 'visibility', 'lifecycle', 'cursor', 'windsurf', 'zed']
		},
		{
			id: 'ctrl-sys-webhooks',
			label: 'Outbound Event Webhooks',
			shortLabel: 'Webhooks',
			route: '/control',
			controlTab: 'system',
			keywords: ['webhooks', 'events', 'hmac', 'outbound', 'notify']
		},
		{
			id: 'ctrl-sys-services',
			label: 'Background Services (systemd / launchd)',
			shortLabel: 'Services',
			route: '/control',
			controlTab: 'system',
			keywords: ['services', 'systemd', 'launchd', 'linger', 'loginctl', 'daemon', 'restart']
		},
		{
			id: 'ctrl-sys-doctor',
			label: 'Doctor Diagnostics',
			shortLabel: 'Doctor',
			route: '/control',
			controlTab: 'system',
			keywords: ['doctor', 'diagnostics', 'health', 'audit', 'version_sync', 'ups_health']
		}
	]
} as const;

const ALL_SECTION_LIST: readonly SectionEntry[] = [
	...OVERVIEW_SECTIONS,
	...HISTORY_CHILD_SECTIONS,
	...LIVE_SECTIONS,
	...NODES_SECTIONS,
	...MODELS_SECTIONS,
	...ENERGY_SECTIONS,
	...CONTROL_TAB_SECTIONS.preferences,
	...CONTROL_TAB_SECTIONS.gateway,
	...CONTROL_TAB_SECTIONS.nodes,
	...CONTROL_TAB_SECTIONS.models,
	...CONTROL_TAB_SECTIONS.energy,
	...CONTROL_TAB_SECTIONS.system
];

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
	})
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
		const top = (rawPath.split('.')[0] ?? '').trim();
		if (!top) continue;
		const matched = CONTROL_TABS.find((t) => t.pathPrefixes.includes(top));
		if (matched) {
			out[matched.id] += 1;
		} else {
			out.gateway += 1;
		}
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
		return ALL_JUMP_TARGETS.filter((t) => t.kind !== 'card').slice(0, limit);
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
		if (target.kind === 'card') totalScore += 5;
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
