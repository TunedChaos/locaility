// dashboard/src/lib/types/energy.ts
export type UpsPowerState = 'OL' | 'OB' | 'UNKNOWN';
export type EnergyRange = 'today' | '24h' | '7d' | '30d';

export interface UpsReading {
	provider: string;
	target?: string | null;
	status_raw: string;
	state: UpsPowerState | string;
	low_battery: boolean;
	wall_w?: number | null;
	host_wall_w?: number | null;
	battery_pct?: number | null;
	load_pct?: number | null;
	runtime_s?: number | null;
}

export interface UpsPayload {
	enabled: boolean;
	on_battery_active: boolean;
	block_reason?: string | null;
	updated_ts?: number | null;
	reading?: UpsReading | null;
}

export interface EnergySample {
	ts: number;
	gpu_w?: number | null;
	cpu_w?: number | null;
	total_w?: number | null;
	wall_w?: number | null;
	host_wall_w?: number | null;
	generation_w?: number | null;
	net_w?: number | null;
	interval_s: number;
	gpu_wh: number;
	cpu_wh: number;
	wall_wh?: number;
	generation_wh: number;
	cpu_estimated: boolean;
}

export interface EnergySummary {
	range: string;
	samples: number;
	covered_seconds: number;
	gpu_kwh?: number | null;
	cpu_kwh?: number | null;
	total_kwh?: number | null;
	wall_kwh?: number | null;
	host_wall_kwh?: number | null;
	generation_kwh?: number | null;
	net_kwh?: number | null;
	cost?: number | null;
	wall_cost?: number | null;
	net_cost?: number | null;
	currency: string;
	surplus_seconds: number;
	surplus_share?: number | null;
}

export interface EnergyUpsConfigSummary {
	enabled: boolean;
	provider: string;
	target?: string | null;
	unload_on_battery: boolean;
	on_battery_grace_s: number;
	resume_min_battery_pct?: number | null;
	low_battery_pct: number;
	nominal_watts?: number | null;
	tare_w?: number | null;
}

export interface EnergyConfigSummary {
	enabled: boolean;
	interval_s: number;
	retention_days: number;
	cost_per_kwh?: number | null;
	currency: string;
	generation?: {
		kind: string;
		unit: string;
	} | null;
	surplus_threshold_w: number;
	idle_baseline_w: number;
	cpu_estimate: boolean;
	cpu_tdp_w: number;
	prefer_surplus_windows: boolean;
	surplus_max_wait_s: number;
	ups?: EnergyUpsConfigSummary | null;
}

export interface EnergyHint {
	heavy_jobs_preferred?: boolean | null;
	hint: string;
	defer_heavy_jobs: boolean;
}

export interface NodeEnergyEntry {
	name?: string;
	node?: string;
	role?: 'host' | 'worker' | string;
	state?: string;
	reachable?: boolean;
	wall_w?: number | null;
	host_wall_w?: number | null;
	total_w?: number | null;
	ups_state?: string | null;
	battery_pct?: number | null;
	wall_kwh?: number | null;
	host_wall_kwh?: number | null;
	total_kwh?: number | null;
	wall_cost?: number | null;
	latest?: EnergySample | null;
	summary?: EnergySummary | null;
	ups?: UpsPayload | null;
	error?: string | null;
}

export interface FleetEnergySummary {
	reporting_nodes?: number;
	total_w?: number | null;
	gpu_w?: number | null;
	cpu_w?: number | null;
	wall_w?: number | null;
	total_kwh?: number | null;
	wall_kwh?: number | null;
	host_wall_kwh?: number | null;
	cost?: number | null;
	wall_cost?: number | null;
	currency?: string;
	nodes_reporting?: number;
	nodes_total?: number;
}

export interface EnergyPayload {
	now: number;
	range: string;
	latest: EnergySample | null;
	summary: EnergySummary;
	config: EnergyConfigSummary;
	ups: UpsPayload | null;
	hint: EnergyHint;
	nodes?: NodeEnergyEntry[];
	fleet?: FleetEnergySummary | null;
}
