// dashboard/src/lib/api_docs/catalog_router_telemetry.ts
// Router, Models & Benchmarks (/admin/version, /admin/router/*, /admin/find/*, /admin/profiles, /admin/bench/*)
// and Telemetry, History & Energy (/admin/usage*, /admin/history, /admin/monitor, /admin/energy*).

import type { ApiEndpointDef } from './types.ts';

export const ROUTER_AND_TELEMETRY_ENDPOINTS: readonly ApiEndpointDef[] = [
	{
		id: 'get-admin-version',
		group: 'router_models',
		method: 'GET',
		path: '/admin/version',
		auth: 'admin_bearer',
		summary: 'Get gateway and frozen v1 contract versions',
		description: 'Returns the active LocAIlity release version and all frozen schema/API/CLI/MCP contract version numbers.',
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Interface contract version manifest.',
				example: {
					version: '0.26.1',
					api_version: 1,
					config_schema_version: 1,
					usage_db_schema_version: 4,
					queue_db_schema_version: 1,
					cli_contract_version: 1,
					mcp_contract_version: 1
				}
			}
		]
	},
	{
		id: 'post-admin-router-decide',
		group: 'router_models',
		method: 'POST',
		path: '/admin/router/decide',
		auth: 'admin_bearer',
		summary: 'Explain a bandit right-sizing routing decision',
		description: 'Dry-runs the empirical Beta-bandit and expected-cost router for a prompt/task/urgency without running generation.',
		bodyFields: [
			{ name: 'task', type: 'string', description: 'Task facet or category (e.g. code, triage, review).' },
			{ name: 'prompt', type: 'string', description: 'Optional sample prompt for complexity/facet classification.' },
			{ name: 'urgency', type: '"interactive" | "normal" | "background"', description: 'Latency SLA tier.' },
			{ name: 'allow_swap', type: 'boolean', description: 'Allow cold-loading an unloaded model.' }
		],
		sampleBody: { task: 'code', urgency: 'normal', allow_swap: true },
		responses: [{ status: 200, label: 'OK', description: 'Selected arm, quality floor, and per-arm posterior breakdown.' }],
		keywords: ['router', 'decide', 'bandit', 'explain', 'right-size']
	},
	{
		id: 'get-admin-router-radar',
		group: 'router_models',
		method: 'GET',
		path: '/admin/router/radar',
		auth: 'admin_bearer',
		summary: 'Inspect automated challenger radar and idle micro-calibration',
		description: 'Returns escalation pain signals, idle probe cooldown state, and top candidate model upgrades for fleet slots.',
		responses: [{ status: 200, label: 'OK', description: 'Challenger radar state.' }]
	},
	{
		id: 'post-admin-router-radar-probe',
		group: 'router_models',
		method: 'POST',
		path: '/admin/router/radar/probe',
		auth: 'admin_bearer',
		summary: 'Trigger a bounded micro-calibration probe',
		description: 'Runs an immediate idle-safe micro-calibration task to refine bandit posteriors.',
		sampleBody: {},
		responses: [{ status: 200, label: 'OK', description: 'Probe execution outcome.' }]
	},
	{
		id: 'get-admin-find-challengers',
		group: 'router_models',
		method: 'GET',
		path: '/admin/find/challengers',
		auth: 'admin_bearer',
		summary: 'Rank Pareto-optimal model challengers for fleet hardware',
		description: 'Evaluates open-weight challenger models against installed incumbents and slot memory budgets.',
		params: [{ name: 'role', in: 'query', type: 'string', description: 'Optional role filter (code, general, small, triage).' }],
		responses: [{ status: 200, label: 'OK', description: 'Ranked challenger recommendations.' }]
	},
	{
		id: 'get-admin-find-fit',
		group: 'router_models',
		method: 'GET',
		path: '/admin/find/fit',
		auth: 'admin_bearer',
		summary: 'Get 4-tier fleet fit matrix (GPU, Hybrid, CPU, NVMe)',
		description: 'Returns hardware fit, bandwidth estimates, and execution tier eligibility across all configured models and nodes.',
		responses: [{ status: 200, label: 'OK', description: '4-tier fleet fit matrix.' }]
	},
	{
		id: 'post-admin-find-fit',
		group: 'router_models',
		method: 'POST',
		path: '/admin/find/fit',
		auth: 'admin_bearer',
		summary: 'Evaluate custom model specs against 4-tier fleet fit',
		description: 'Computes 4-tier memory footprint and throughput estimates for a candidate HF repo or parameter count.',
		bodyFields: [
			{ name: 'repo', type: 'string', description: 'Candidate Hugging Face repo[:quant].' },
			{ name: 'params_b', type: 'number', description: 'Total parameter count in billions.' }
		],
		sampleBody: { repo: 'Qwen/Qwen4-35B-A3B-GGUF:Q4_K_M' },
		responses: [{ status: 200, label: 'OK', description: 'Candidate 4-tier fit evaluation.' }]
	},
	{
		id: 'get-admin-profiles',
		group: 'router_models',
		method: 'GET',
		path: '/admin/profiles',
		auth: 'admin_bearer',
		summary: 'List resolved parameter profiles and active posture',
		description: 'Returns active profile_posture (eco, balanced, quality), resolved per-model sampling/token defaults, and registry sync metadata.',
		responses: [{ status: 200, label: 'OK', description: 'Profiles catalog and local resolutions.' }]
	},
	{
		id: 'post-admin-profiles',
		group: 'router_models',
		method: 'POST',
		path: '/admin/profiles',
		auth: 'admin_bearer',
		summary: 'Update profile posture, overrides, or registry sync',
		description: 'Changes profile_posture, saves per-model parameter overrides, or refreshes the community profile bundle.',
		bodyFields: [
			{ name: 'action', type: 'string', description: 'Action (set_posture, set_override, sync).' },
			{ name: 'posture', type: '"eco" | "balanced" | "quality"', description: 'Target profile posture.' }
		],
		sampleBody: { action: 'set_posture', posture: 'balanced' },
		responses: [{ status: 200, label: 'OK', description: 'Updated profile state.' }]
	},
	{
		id: 'get-admin-bench-speed',
		group: 'router_models',
		method: 'GET',
		path: '/admin/bench/speed',
		auth: 'admin_bearer',
		summary: 'List recorded prefill and decode speed benchmarks',
		description: 'Returns speed_benchmarks measurements (pp_tok_s, tg_tok_s, ttft_ms) across local and worker devices.',
		responses: [{ status: 200, label: 'OK', description: 'Recorded speed benchmark rows.' }]
	},
	{
		id: 'get-admin-bench-calibrate',
		group: 'router_models',
		method: 'GET',
		path: '/admin/bench/calibrate',
		auth: 'admin_bearer',
		summary: 'Inspect empirical bandit scorecards and calibration state',
		description: 'Returns per-node, per-tier Beta posteriors (alpha, beta), EWMA tok/s, Wh, and prior provenance.',
		responses: [{ status: 200, label: 'OK', description: 'Scorecard calibration snapshot.' }]
	},
	{
		id: 'post-admin-bench-calibrate',
		group: 'router_models',
		method: 'POST',
		path: '/admin/bench/calibrate',
		auth: 'admin_bearer',
		summary: 'Run fleet scorecard calibration suite',
		description: 'Runs deterministic verification probes to calibrate model/tier scorecards.',
		sampleBody: { quick: true },
		responses: [{ status: 200, label: 'OK', description: 'Calibration run summary.' }]
	},
	{
		id: 'post-admin-bench-challenge',
		group: 'router_models',
		method: 'POST',
		path: '/admin/bench/challenge',
		auth: 'admin_bearer',
		summary: 'Run A/B quick-bench between incumbent and challenger',
		description: 'Compares challenger vs incumbent on role tasks and optionally promotes the challenger on win.',
		bodyFields: [
			{ name: 'role', type: 'string', required: true, description: 'Target role (e.g. code, small).' },
			{ name: 'challenger', type: 'string', required: true, description: 'Challenger model alias.' }
		],
		sampleBody: { role: 'small', challenger: 'qwen3-4b' },
		responses: [{ status: 200, label: 'OK', description: 'Head-to-head benchmark comparison.' }]
	},
	{
		id: 'get-admin-usage',
		group: 'telemetry_energy',
		method: 'GET',
		path: '/admin/usage',
		auth: 'admin_bearer',
		summary: 'Aggregate local vs cloud usage and net ROI savings',
		description: 'Summarizes local requests, skips, cloud escalations, prompt/completion tokens, energy cost, and net USD saved.',
		params: [{ name: 'days', in: 'query', type: 'integer', defaultVal: '7', sampleVal: '7', description: 'Lookback window in days.' }],
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Usage and ROI summary.',
				example: { local_requests: 184, cloud_requests: 6, skipped: 4, local_ratio: 0.948, est_cloud_saved_usd: 14.82 }
			}
		]
	},
	{
		id: 'post-admin-usage-skip',
		group: 'telemetry_energy',
		method: 'POST',
		path: '/admin/usage/skip',
		auth: 'admin_bearer',
		summary: 'Record an intentional local skip event',
		description: 'Logs why an agent skipped local execution (trivial, live-call, voice, current-facts, model-unavailable, other).',
		bodyFields: [
			{ name: 'agent', type: 'string', required: true, description: 'Calling agent name.' },
			{ name: 'reason', type: 'string', required: true, description: 'Skip reason classification.' }
		],
		sampleBody: { agent: 'antigravity', reason: 'trivial' },
		responses: [{ status: 200, label: 'OK', description: 'Skip event recorded.', example: { ok: true } }]
	},
	{
		id: 'post-admin-usage-cloud',
		group: 'telemetry_energy',
		method: 'POST',
		path: '/admin/usage/cloud',
		auth: 'admin_bearer',
		summary: 'Record external cloud model token usage',
		description: 'Appends cloud token counts and optional escalation flag so ROI net-savings charts track hybrid spend accurately.',
		bodyFields: [
			{ name: 'agent', type: 'string', required: true, description: 'Calling agent name.' },
			{ name: 'model', type: 'string', required: true, description: 'Cloud model identifier.' },
			{ name: 'tokens_in', type: 'integer', required: true, description: 'Input prompt tokens.' },
			{ name: 'tokens_out', type: 'integer', required: true, description: 'Output completion tokens.' }
		],
		sampleBody: { agent: 'antigravity', model: 'gemini-4', tokens_in: 1200, tokens_out: 350 },
		responses: [{ status: 200, label: 'OK', description: 'Cloud usage logged.', example: { ok: true } }]
	},
	{
		id: 'get-admin-history',
		group: 'telemetry_energy',
		method: 'GET',
		path: '/admin/history',
		auth: 'admin_bearer',
		summary: 'Time-series history buckets (1m..30d)',
		description: 'Returns bucketed local/cloud share, net savings, queue concurrency, effort/retries, bandit routing sources, and model throughput.',
		params: [{ name: 'range', in: 'query', type: 'string', defaultVal: '1h', sampleVal: '1h', description: 'Window (1m, 5m, 15m, 30m, 1h, 24h, 7d, 30d).' }],
		responses: [{ status: 200, label: 'OK', description: 'Bucketed time-series analytics.' }]
	},
	{
		id: 'get-admin-monitor',
		group: 'telemetry_energy',
		method: 'GET',
		path: '/admin/monitor',
		auth: 'admin_bearer',
		summary: 'System RAM, VRAM, swap, and process forensics timeline',
		description: 'Queries host resource monitor samples and memory-pressure events.',
		params: [{ name: 'range', in: 'query', type: 'string', defaultVal: '1h', sampleVal: '1h', description: 'Lookback range.' }],
		responses: [{ status: 200, label: 'OK', description: 'Resource forensics samples and events.' }]
	},
	{
		id: 'get-admin-energy',
		group: 'telemetry_energy',
		method: 'GET',
		path: '/admin/energy',
		auth: 'admin_bearer',
		summary: 'Fleet GPU, CPU, wall-power, solar, and UPS report',
		description: 'Returns live watt draw, cumulative kWh, electricity cost, generation offset, per-node energy slices, and UPS battery telemetry.',
		params: [{ name: 'range', in: 'query', type: 'string', defaultVal: '24h', sampleVal: '24h', description: 'Energy aggregation window (today, 24h, 7d, 30d).' }],
		responses: [{ status: 200, label: 'OK', description: 'Fleet energy and UPS telemetry report.' }]
	},
	{
		id: 'post-admin-energy',
		group: 'telemetry_energy',
		method: 'POST',
		path: '/admin/energy',
		auth: 'admin_bearer',
		summary: 'Update utility kWh rate or UPS calibration settings',
		description: 'Hot-updates energy utility cost, currency, tare watts, or UPS battery policy.',
		bodyFields: [
			{ name: 'cost_per_kwh', type: 'number', description: 'Electricity rate per kWh.' },
			{ name: 'currency', type: 'string', description: 'ISO currency code (e.g. USD).' }
		],
		sampleBody: { cost_per_kwh: 0.14, currency: 'USD' },
		responses: [{ status: 200, label: 'OK', description: 'Updated energy configuration.' }]
	},
	{
		id: 'get-admin-energy-sample',
		group: 'telemetry_energy',
		method: 'GET',
		path: '/admin/energy/sample',
		auth: 'admin_bearer',
		summary: 'Poll an immediate live power and UPS sensor sample',
		description: 'Reads instantaneous GPU, CPU, and UPS watts without waiting for the background sampling interval.',
		responses: [{ status: 200, label: 'OK', description: 'Live watt reading.' }]
	}
];
