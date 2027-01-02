// dashboard/src/lib/utils/nav_sections_data.ts
import type { ControlTabId, SectionEntry } from './nav_catalog.ts';

export const OVERVIEW_SECTIONS: readonly SectionEntry[] = [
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

export const HISTORY_CHILD_SECTIONS: readonly SectionEntry[] = [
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

export const LIVE_SECTIONS: readonly SectionEntry[] = [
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

export const NODES_SECTIONS: readonly SectionEntry[] = [
	{
		id: 'nodes',
		label: 'Fleet Topology & Worker Nodes',
		shortLabel: 'Fleet Nodes',
		route: '/nodes',
		keywords: ['nodes', 'workers', 'fleet', 'topology', 'discover', 'provision']
	},
	{
		id: 'worker-pairing',
		label: 'Pending Worker Pairing Requests',
		shortLabel: 'Pairing',
		route: '/nodes',
		keywords: ['pairing', 'join', 'approve', 'reject', 'sas', 'worker', 'pending', 'fingerprint']
	},
	{
		id: 'sharded-models',
		label: 'Cross-Node Sharded Models',
		shortLabel: 'Sharded Models',
		route: '/nodes',
		keywords: ['sharded', 'sharding', 'layers', 'rpc', 'tensor-split', 'mode-b']
	},
	{
		id: 'coordinators',
		label: 'Coordinator Discovery & Client Selection',
		shortLabel: 'Coordinators',
		route: '/nodes',
		keywords: ['coordinator', 'mdns', 'dns', 'srv', 'pin', 'fingerprint', 'failover', 'lan']
	},
	{
		id: 'slots',
		label: 'Configured Slots',
		shortLabel: 'Slots',
		route: '/nodes',
		keywords: ['slots', 'vram', 'memory_gib', 'concurrency', 'placement']
	}
];

export const MODELS_SECTIONS: readonly SectionEntry[] = [
	{
		id: 'models-challenger-radar',
		label: 'Automated Challenger Radar & Idle Micro-Calibration',
		shortLabel: 'Radar',
		route: '/models',
		keywords: [
			'radar',
			'auto-probe',
			'micro-calibration',
			'pain signals',
			'quiet hours',
			'optimization',
			'eco',
			'coverage'
		]
	},
	{
		id: 'models-challenger-ladder',
		label: 'Efficiency Challengers, Decision Tester & Ascending Quick-Bench',
		shortLabel: 'Challengers',
		route: '/models',
		keywords: [
			'challengers',
			'pareto',
			'ladder',
			'quick-bench',
			'decide',
			'decision',
			'right-sizing',
			'downtier'
		]
	},
	{
		id: 'models-4tier-fit',
		label: '4-Tier Fleet Fit Planner & Calibration Matrix',
		shortLabel: '4-Tier Fit',
		route: '/models',
		keywords: [
			'4-tier',
			'fit',
			'planner',
			'calibration',
			'matrix',
			'nvme',
			'hybrid',
			'cpu',
			'gpu',
			'priors'
		]
	},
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
		id: 'facet-leaderboard',
		label: 'Specialty Facet Leaderboard & GGUF Harvester',
		shortLabel: 'Specialty Facets',
		route: '/models',
		keywords: [
			'facets',
			'specialty',
			'leaderboard',
			'harvest',
			'gguf',
			'modalities',
			'openusd',
			'accounting',
			'vision'
		]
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

export const ENERGY_SECTIONS: readonly SectionEntry[] = [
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
				'exploration',
				'urgency',
				'default_urgency',
				'interactive_max_latency_s',
				'sla',
				'downtier',
				'allow_verified_downtier',
				'prefer_minimal_sufficient',
				'optimization_profile',
				'auto_eco_on_battery',
				'auto_step_up_on_retry',
				'auto_probe_idle'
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
			id: 'ctrl-gw-loop-guard',
			label: 'Mid-Stream Loop & Stall Watchdog',
			shortLabel: 'Loop Watchdog',
			route: '/control',
			controlTab: 'gateway',
			keywords: [
				'loop_guard',
				'watchdog',
				'loop',
				'stall',
				'post_ttft_stall_timeout_s',
				'reasoning_starvation_ratio',
				'repetition'
			]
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
			id: 'ctrl-models-slots-sharding',
			label: 'Coordinator Slots & Cross-Node Sharding (Mode B)',
			shortLabel: 'Slots & Sharding',
			route: '/control',
			controlTab: 'models',
			keywords: [
				'slots',
				'sharding',
				'shard_nodes',
				'cluster-sharded',
				'mode-b',
				'rpc',
				'tensor-split',
				'allow_cpu_shards'
			]
		},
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
		},
		{
			id: 'ctrl-models-storage-engines',
			label: '4-Tier Thrash Guard, NVMe Storage Pools & Specialized Engines',
			shortLabel: 'Storage & Engines',
			route: '/control',
			controlTab: 'models',
			keywords: [
				'storage',
				'storage_pools',
				'nvme',
				'thrash',
				'cgroup',
				'cgroup_sandbox',
				'max_swap_delta_gib',
				'engines',
				'ik_llamacpp',
				'bitnet',
				'ktransformers',
				'airllm',
				'sglang'
			]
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
			id: 'ctrl-sys-harnesses',
			label: 'Local Coding Harnesses & Dynamic Auto-Pool',
			shortLabel: 'Harnesses',
			route: '/control',
			controlTab: 'system',
			keywords: ['harnesses', 'auto', 'pty', 'install', 'aider', 'opencode', 'codex', 'graveyard']
		},
		{
			id: 'ctrl-sys-secrets',
			label: 'Blind Secrets Store (OS Keyring & 0600 Vault)',
			shortLabel: 'Secrets Store',
			route: '/control',
			controlTab: 'system',
			keywords: ['secrets', 'keyring', 'vault', 'hf_token', 'artificial_analysis', 'secret_ref']
		},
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
			id: 'ctrl-sys-companion-bridges',
			label: 'Companion DCC, CAD, Game & Specialty Tool-Bridges',
			shortLabel: 'Companion Bridges',
			route: '/control',
			controlTab: 'system',
			keywords: [
				'bridges',
				'blender',
				'maya',
				'3dsmax',
				'houdini',
				'freecad',
				'openscad',
				'kicad',
				'godot',
				'unity',
				'unreal',
				'ghidra',
				'qgis'
			]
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

export const ALL_SECTION_LIST: readonly SectionEntry[] = [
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
