// dashboard/src/lib/utils/scorecard_helpers.ts
// Zero external imports so both the Node native TS test runner and Vite can
// import this module cleanly. Pure functions and types only.

export interface TierScorecardSummary {
	task_tier: string;
	model_id: string;
	execution_mode?: string | null;
	runtime?: string | null;
	alpha: number;
	beta: number;
	mean_p_success: number;
	ewma_latency_ms: number;
	ewma_tok_s: number;
	ewma_wh: number;
	ewma_cloud_reviews: number;
	total_runs: number;
	is_seeded: boolean;
}

export interface RouterSummarySlice {
	enabled: boolean;
	cost_profile: string;
	default_urgency?: string;
	interactive_max_latency_s?: number;
	cloud_bypass_enabled: boolean;
	proxy_cloud_bypass_action: string;
	min_bypass_samples: number;
	prior_strength: number;
	max_effective_samples: number;
	exploration_max_tier: string;
	exploration_budget_ratio: number;
	default_kwh_usd: number;
}

export interface ScorecardRow {
	node_id: string;
	hardware_fingerprint: string;
	model_id: string;
	task_tier: string;
	execution_mode?: string | null;
	runtime?: string | null;
	alpha: number;
	beta: number;
	posterior_mean: number;
	posterior_std: number;
	effective_samples: number;
	ewma_latency_ms: number;
	ewma_tok_s: number;
	ewma_wh: number;
	ewma_cloud_reviews: number;
	total_runs: number;
	escalations: number;
	escalation_rate: number;
	is_seeded: boolean;
	prior_source: string;
	last_used_at: string | null;
	updated_at: string;
}

export interface FacetScorecardRow {
	node_id: string;
	hardware_fingerprint: string;
	model_id: string;
	facet: string;
	root_domain: string;
	task_tier: string;
	execution_mode?: string | null;
	runtime?: string | null;
	prior_source?: string | null;
	alpha: number;
	beta: number;
	posterior_mean: number;
	ewma_latency_ms: number;
	ewma_tok_s: number;
	ewma_wh: number;
	total_runs: number;
	escalations: number;
	escalation_rate: number;
	last_used_at: string | null;
	updated_at: string;
}

export interface FacetLeaderRow {
	facet: string;
	root_domain: string;
	leader_model: string;
	node_id: string;
	nodes?: string[];
	task_tier: string;
	execution_mode?: string | null;
	runtime?: string | null;
	prior_source?: string | null;
	alpha: number;
	beta: number;
	posterior_mean: number;
	ewma_tok_s: number;
	ewma_latency_ms: number;
	ewma_wh?: number;
	total_runs: number;
	escalations: number;
	escalation_rate: number;
	high_escalation: boolean;
	last_used_at?: string | null;
	source:
		| 'empirical'
		| 'warming'
		| 'community_prior'
		| 'configured_affinity'
		| 'worker_heartbeat'
		| string;
	covered_models: string[];
	leader_modalities?: string[];
}

export interface ScorecardsSnapshot {
	router: RouterSummarySlice;
	node_fingerprints: Record<string, string>;
	rows: ScorecardRow[];
	facet_rows?: FacetScorecardRow[];
	facet_leaders?: FacetLeaderRow[];
}

export const DEFAULT_TRUSTED_HF_ORGS: readonly string[] = [
	'Qwen',
	'meta-llama',
	'mistralai',
	'google',
	'deepseek-ai',
	'microsoft',
	'allenai',
	'CohereLabs',
	'NVIDIA',
	'apple',
	'HuggingFaceTB',
	'ibm-granite',
	'THUDM',
	'01-ai',
	'bigcode',
	'ggml-org',
	'bartowski',
	'unsloth',
	'mlx-community',
	'TheBloke',
	'MaziyarPanahi',
	'lmstudio-community',
	'second-state'
];

function round1(v: number): number {
	return Math.round(v * 10) / 10;
}

function clamp(v: number, lo: number, hi: number): number {
	return Math.min(hi, Math.max(lo, v));
}

export function posteriorMeanPct(alpha: number, beta: number): number {
	if (!Number.isFinite(alpha) || !Number.isFinite(beta)) return 50;
	const sum = alpha + beta;
	if (!Number.isFinite(sum) || sum <= 0) return 50;
	const pct = (alpha / sum) * 100;
	if (!Number.isFinite(pct)) return 50;
	return round1(clamp(pct, 0, 100));
}

export function posteriorCredibleBandPct(alpha: number, beta: number): {
	meanPct: number;
	lowPct: number;
	highPct: number;
	stdPct: number;
} {
	if (!Number.isFinite(alpha) || !Number.isFinite(beta)) {
		return { meanPct: 50, lowPct: 50, highPct: 50, stdPct: 0 };
	}
	const sum = alpha + beta;
	if (!Number.isFinite(sum) || sum <= 0) {
		return { meanPct: 50, lowPct: 50, highPct: 50, stdPct: 0 };
	}
	const mean = alpha / sum;
	const denom = sum * sum * (sum + 1);
	let std = 0;
	if (Number.isFinite(denom) && denom > 0) {
		const variance = (alpha * beta) / denom;
		if (Number.isFinite(variance) && variance > 0) {
			std = Math.sqrt(variance);
		}
	}
	const meanPct = round1(clamp(mean * 100, 0, 100));
	const stdPct = round1(clamp(std * 100, 0, 100));
	const lowPct = round1(clamp(mean * 100 - std * 100, 0, 100));
	const highPct = round1(clamp(mean * 100 + std * 100, 0, 100));
	return { meanPct, lowPct, highPct, stdPct };
}

export function scorecardSourceBadge(row: Pick<ScorecardRow, 'is_seeded' | 'total_runs' | 'prior_source'>): {
	label: string;
	tone: 'success' | 'info' | 'warning' | 'neutral';
} {
	if (row.total_runs >= 5) return { label: 'empirical', tone: 'success' };
	if (row.is_seeded) return { label: 'calibrated', tone: 'info' };
	if (row.total_runs > 0) return { label: 'warming', tone: 'info' };
	if (row.prior_source === 'community_leaderboard_matched') {
		return { label: 'community (hw)', tone: 'info' };
	}
	if (row.prior_source === 'community_leaderboard_cross_bracket') {
		return { label: 'community', tone: 'info' };
	}
	return { label: 'weak prior', tone: 'warning' };
}

export function priorSourceLabel(priorSource?: string | null): string {
	const raw = (priorSource || '').trim();
	switch (raw) {
		case 'community_leaderboard_matched':
			return 'community benchmark (matched GPU bracket)';
		case 'community_leaderboard_cross_bracket':
			return 'community benchmark (cross-bracket)';
		case 'challengers_weak_prior':
			return 'challenger catalog weak prior';
		case 'calibrate':
			return 'local bench calibrate';
		case 'worker_sync':
		case 'worker_heartbeat':
			return 'remote worker heartbeat';
		case 'ephemeral_neutral':
		case 'none':
		case '':
			return 'neutral prior';
		default:
			return raw;
	}
}

export function escalationTone(
	escalations: number,
	totalRuns: number
): 'success' | 'warning' | 'error' | 'neutral' {
	if (!Number.isFinite(totalRuns) || totalRuns <= 0) return 'neutral';
	if (!Number.isFinite(escalations)) return 'neutral';
	const rate = escalations / totalRuns;
	if (!Number.isFinite(rate)) return 'neutral';
	if (rate > 0.35) return 'error';
	if (rate > 0.10) return 'warning';
	return 'success';
}

function normScorecardMode(raw?: string | null): string {
	const c = (raw ?? 'gpu').trim().toLowerCase();
	if (c === 'nvme' || c === 'nvme-offload' || c === 'nvme_offload') return 'nvme';
	if (c === 'hybrid' || c === 'gpu-ram-hybrid' || c === 'gpu_ram_hybrid') return 'hybrid';
	if (c === 'cpu') return 'cpu';
	return 'gpu';
}

export function filterScorecardRows(
	rows: readonly ScorecardRow[],
	nodeFilter: string,
	tierFilter: string,
	modeFilter = 'all'
): ScorecardRow[] {
	const node = (nodeFilter || '').trim();
	const tier = (tierFilter || '').trim();
	const mode = (modeFilter || '').trim().toLowerCase();
	return rows.filter((row) => {
		if (node && node !== 'all' && row.node_id !== node) return false;
		if (tier && tier !== 'all' && row.task_tier !== tier) return false;
		if (mode && mode !== 'all' && normScorecardMode(row.execution_mode) !== mode) return false;
		return true;
	});
}

export function shortFingerprint(fp?: string | null): string {
	if (!fp) return '';
	const trimmed = fp.trim();
	if (!trimmed) return '';
	if (trimmed.startsWith('fp_')) {
		return 'fp_' + trimmed.slice(3, 11);
	}
	return trimmed.slice(0, 8);
}

export type FacetDomainBucket =
	| 'all'
	| 'spatial-3d'
	| 'engineering'
	| 'code'
	| 'game'
	| 'security'
	| 'writing'
	| 'vision-2d'
	| 'media'
	| 'control'
	| 'science-data'
	| 'office'
	| 'business'
	| 'other';

export function facetDomainGroup(facet: string): Exclude<FacetDomainBucket, 'all'> {
	const parts = (facet || '').trim().toLowerCase().split('/');
	const root = parts[0] || '';
	const sub = parts[1] || '';
	if (root === 'code' && sub === 'game') return 'game';
	if (root === 'code' && sub === 'security') return 'security';
	switch (root) {
		case 'spatial-3d':
			return 'spatial-3d';
		case 'engineering':
			return 'engineering';
		case 'code':
		case 'safety':
			return 'code';
		case 'writing':
		case 'triage':
			return 'writing';
		case 'vision':
		case 'art-2d':
			return 'vision-2d';
		case 'music':
		case 'audio':
		case 'video':
		case 'multimodal':
			return 'media';
		case 'control':
			return 'control';
		case 'research':
		case 'analytics':
		case 'retrieval':
			return 'science-data';
		case 'office':
			return 'office';
		case 'business':
			return 'business';
		default:
			return 'other';
	}
}

export function facetLeaderSourceBadge(source?: string | null): {
	label: string;
	tone: 'success' | 'info' | 'warning' | 'neutral';
} {
	switch ((source || '').trim()) {
		case 'empirical':
			return { label: 'empirical', tone: 'success' };
		case 'warming':
			return { label: 'warming', tone: 'info' };
		case 'worker_heartbeat':
			return { label: 'worker heartbeat', tone: 'info' };
		case 'community_prior':
			return { label: 'community prior', tone: 'info' };
		case 'configured_affinity':
			return { label: 'model card / spec', tone: 'neutral' };
		default:
			return { label: source || 'prior', tone: 'warning' };
	}
}

export function filterFacetLeaderRows(
	rows: readonly FacetLeaderRow[],
	domainBucket = 'all',
	sourceFilter = 'all'
): FacetLeaderRow[] {
	const bucket = (domainBucket || 'all').trim().toLowerCase();
	const src = (sourceFilter || 'all').trim().toLowerCase();
	return rows.filter((row) => {
		if (bucket !== 'all' && facetDomainGroup(row.facet) !== bucket) return false;
		if (src === 'empirical' && row.total_runs <= 0) return false;
		if (src === 'configured' && row.total_runs > 0) return false;
		return true;
	});
}

export function filterFacetScorecardRows(
	rows: readonly FacetScorecardRow[],
	domainBucket = 'all',
	nodeFilter = 'all',
	leafOnly = true
): FacetScorecardRow[] {
	const bucket = (domainBucket || 'all').trim().toLowerCase();
	const node = (nodeFilter || 'all').trim();
	const ancestorSet = new Set<string>();
	if (leafOnly) {
		for (const row of rows) {
			if ((row.total_runs ?? 0) <= 0) continue;
			const parts = (row.facet || '').trim().split('/');
			if (parts.length < 2) continue;
			const armKey = `${row.node_id}\0${row.model_id}\0${row.execution_mode ?? ''}\0${row.runtime ?? ''}`;
			let prefix = parts[0];
			for (let i = 1; i < parts.length; i++) {
				ancestorSet.add(`${armKey}\0${prefix}`);
				prefix = `${prefix}/${parts[i]}`;
			}
		}
	}
	return rows.filter((row) => {
		if (node && node !== 'all' && row.node_id !== node) return false;
		if (bucket !== 'all' && facetDomainGroup(row.facet) !== bucket) return false;
		if (leafOnly) {
			const armKey = `${row.node_id}\0${row.model_id}\0${row.execution_mode ?? ''}\0${row.runtime ?? ''}`;
			if (ancestorSet.has(`${armKey}\0${(row.facet || '').trim()}`)) return false;
		}
		return true;
	});
}