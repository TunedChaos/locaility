// dashboard/src/lib/types/gateway.ts
import type { ControlWsSlice } from './control';
import type {
	FacetLeaderRow,
	FacetScorecardRow,
	RouterSummarySlice,
	ScorecardRow,
	ScorecardsSnapshot,
	TierScorecardSummary
} from '../utils/scorecard_helpers';

export type {
	FacetLeaderRow,
	FacetScorecardRow,
	RouterSummarySlice,
	ScorecardRow,
	ScorecardsSnapshot,
	TierScorecardSummary
};

export type HistoryRange = '1m' | '5m' | '15m' | '30m' | '1h' | '24h' | '7d' | '30d';

export interface PublicShardedSlice {
	node: string;
	layer_start?: number | null;
	layer_end?: number | null;
	share_pct: number;
	state: 'healthy' | 'down' | string;
}

export interface PublicShardedModelEntry {
	model: string;
	slot: string;
	state: string;
	runtime: string;
	experimental?: boolean;
	total_layers?: number | null;
	shards: PublicShardedSlice[];
}

export interface ShardSliceEntry {
	node: string;
	device?: string;
	is_remote?: boolean;
	allocated_gib?: number;
	usable_gib?: number;
	share_pct: number;
	layer_start?: number | null;
	layer_end?: number | null;
	layer_count?: number | null;
	cache_enabled?: boolean;
	state?: 'healthy' | 'down' | string;
}

export interface ShardPlanEntry {
	session_id?: string;
	runtime?: string;
	experimental?: boolean;
	pooled_usable_gib?: number;
	required_gib?: number;
	total_layers?: number | null;
	link_speed_mbps?: number | null;
	link_badge?: string | null;
	link_warning?: string | null;
	slices: ShardSliceEntry[];
}

export interface NodeActiveShardEntry {
	slot: string;
	model: string;
	runtime?: string;
	experimental?: boolean;
	share_pct: number;
	allocated_gib?: number;
	layer_start?: number | null;
	layer_end?: number | null;
	cache_enabled?: boolean;
}

export interface HealthPayload {
	status: string;
	version: string;
	slots: number;
	queued: number;
	running: number;
	idle_timeout_s: number;
	nodes: number;
	sharded_models?: PublicShardedModelEntry[];
}

export interface SlotEntry {
	name: string;
	uuid?: string | null;
	node_uuid?: string | null;
	node?: string;
	device?: 'gpu' | 'hybrid' | 'cpu' | 'nvme' | 'sharded' | string;
	execution_mode?: string | null;
	runtime?: string | null;
	sharded?: boolean;
	shard_nodes?: string[];
	shard_plan?: ShardPlanEntry | null;
	model: string | null;
	model_detail?: string | null;
	state: 'ready' | 'loading' | 'empty' | string;
	in_flight: number;
	idle_for_s: number;
	ewma_tok_s?: number | null;
	est_wait_ms?: number | null;
	samples?: number;
	consecutive_errors?: number;
	port?: number;
}

export interface SlotsPayload {
	slots: SlotEntry[];
	model_details?: Record<string, string>;
}

export interface QueueModelEntry {
	waiting: number;
	in_flight: number;
	oldest_wait_ms: number;
	nodes?: string[];
	eligible_nodes?: string[];
	execution_modes?: string[];
	eligible_modes?: string[];
	runtime?: string | null;
}

export interface PoolMember {
	model: string;
	healthy: boolean;
	ready: boolean;
	est_wait_ms?: number | null;
	execution_mode?: string | null;
	runtime?: string | null;
}

export interface PoolEntry {
	strategy: string;
	overflow_wait_ms?: number;
	advertise_in_models?: boolean;
	members: PoolMember[];
}

export interface LoadBalancingStats {
	mode: string;
	default_urgency?: string | null;
	cost_profile?: string | null;
	router_enabled?: boolean;
	interactive_max_latency_s?: number | null;
	affinity_hits: number;
	affinity_misses: number;
	affinity_spills: number;
	pool_overflows: number;
	scale_out_skips: number;
}

export interface TaskHoldEntry {
	task: string;
	slot: string;
	node?: string;
	model: string;
	execution_mode?: string | null;
	runtime?: string | null;
	rounds: number;
	steps_done: number;
	steps_declared?: number | null;
	age_s: number;
}

export interface TaskQueueEntry {
	task: string;
	model: string;
	execution_mode?: string | null;
	runtime?: string | null;
	wait_s: number;
}

export interface ReserveWaitEntry {
	model: string;
	device?: string | null;
	execution_mode?: string | null;
	runtime?: string | null;
	waited_s: number;
	reason?: string | null;
}

export interface QueuePayload {
	models: Record<string, QueueModelEntry>;
	holds?: TaskHoldEntry[];
	task_queue?: TaskQueueEntry[];
	reserve_waiting?: ReserveWaitEntry[];
	load_balancing?: LoadBalancingStats | null;
	pools?: Record<string, PoolEntry>;
	model_details?: Record<string, string>;
}

export interface CpuCapsSummary {
	avx2?: boolean;
	avx512f?: boolean;
	avx512_vnni?: boolean;
	avx512_bf16?: boolean;
	amx_tile?: boolean;
	amx_int8?: boolean;
	neon?: boolean;
	dotprod?: boolean;
	i8mm?: boolean;
	physical_cores?: number;
	numa_nodes?: number;
	est_ram_bw_gb_s?: number;
}

export interface NodeStorageVolume {
	path: string;
	device: string;
	tier: 'nvme' | 'sata_ssd' | 'rotational_hdd' | 'network_fs' | 'unknown' | string;
	rotational: boolean;
	free_bytes: number;
	est_read_mb_s: number;
}

export interface NodeHardware {
	gpu_count?: number;
	vram_total_gib?: number;
	gpu_budget_gib?: number;
	cpu_count?: number;
	ram_total_gib?: number;
	disk_free_gib?: number;
	verified?: boolean;
}

export interface NodeUpsSummary {
	state?: string | null;
	battery_pct?: number | null;
	on_battery_active?: boolean;
	wall_w?: number | null;
}

export interface NodeEnergySlice {
	wall_w?: number | null;
	host_wall_w?: number | null;
	total_w?: number | null;
	ups_state?: string | null;
	battery_pct?: number | null;
	on_battery_active?: boolean;
}

export interface HostNodeSummary {
	name: string;
	uuid?: string | null;
	role?: string;
	state: string;
	version?: string | null;
	url?: string;
	slots: string[];
	gpu_slots?: number;
	hybrid_slots?: number;
	cpu_slots?: number;
	nvme_slots?: number;
	active_drive_leases?: Record<string, string>;
	cpu_caps?: CpuCapsSummary | null;
	storage?: NodeStorageVolume[];
	memory_gib: number;
	max_concurrency: number;
	in_flight: number;
	models: string[];
	active_shards?: NodeActiveShardEntry[];
	admin_auth?: boolean;
	discovery_mode?: string | null;
	hardware?: NodeHardware | null;
	hardware_fingerprint?: string | null;
	scorecard_summaries?: TierScorecardSummary[];
	scorecards?: ScorecardsSnapshot | null;
	energy?: NodeEnergySlice | null;
	wall_w?: number | null;
	ups_state?: string | null;
	ups?: NodeUpsSummary | null;
}

export interface WorkerNodeEntry {
	name: string;
	uuid?: string | null;
	url: string;
	version?: string | null;
	state: string;
	consecutive_failures: number;
	last_error?: string | null;
	slots: string[];
	gpu_slots?: number;
	hybrid_slots?: number;
	cpu_slots?: number;
	nvme_slots?: number;
	cpu_caps?: CpuCapsSummary | null;
	storage?: NodeStorageVolume[];
	source?: string;
	tags?: string[];
	weight?: number;
	priority?: number;
	enabled?: boolean;
	memory_gib: number;
	max_concurrency: number;
	in_flight: number;
	models: string[];
	active_shards?: NodeActiveShardEntry[];
	active_rpc_shards?: number;
	transport?: string;
	signed?: boolean;
	identity_pinned?: boolean;
	ca_verified?: boolean;
	hardware?: NodeHardware | null;
	hardware_fingerprint?: string | null;
	scorecard_summaries?: TierScorecardSummary[];
	ssh_target?: string | null;
	ssh_port?: number | null;
	service_scope?: string | null;
	energy?: NodeEnergySlice | null;
	wall_w?: number | null;
	ups_state?: string | null;
	ups?: NodeUpsSummary | null;
}

export interface NodesPayload {
	host: HostNodeSummary | null;
	nodes: WorkerNodeEntry[];
}

export interface ActorUsageSlice {
	local_requests: number;
	skipped: number;
	local_ratio: number;
	prompt_tokens: number;
	completion_tokens: number;
}

export interface ActorUsageBreakdown {
	parent: ActorUsageSlice;
	subagent: ActorUsageSlice;
}

export interface UsagePayload {
	local_requests: number;
	skipped: number;
	local_ratio: number;
	avg_tok_s: number;
	warm_hit_pct: number;
	retry_pct?: number;
	retry_requests?: number;
	retry_prompt_tokens?: number;
	retry_completion_tokens?: number;
	est_cloud_saved_usd: number;
	est_cloud_spend_usd?: number;
	est_net_saved_usd?: number;
	est_retry_churn_usd?: number;
	benchmark_requests?: number;
	benchmark_tokens?: number;
	est_benchmark_usd?: number;
	est_electricity_cost_usd?: number | null;
	est_net_after_power_usd?: number | null;
	is_estimate?: boolean;
	new_prompt_tokens?: number;
	cached_prompt_tokens?: number;
	cloud_tokens_in?: number;
	cloud_tokens_out?: number;
	cloud_requests?: number;
	escalation_requests?: number;
	escalation_tokens_in?: number;
	escalation_tokens_out?: number;
	loop_aborted?: number;
	loop_aborted_by_model?: Record<string, number>;
	actor_breakdown?: ActorUsageBreakdown;
}

export interface LiveSlotEntry {
	slot: string;
	request_id?: string | null;
	stop_reason?: string | null;
	active?: boolean;
	model: string;
	model_detail?: string | null;
	node?: string;
	device?: string;
	execution_mode?: string | null;
	runtime?: string | null;
	urgency?: string | null;
	task?: string | null;
	step?: number | null;
	steps_declared?: number | null;
	round?: number;
	phase?: string;
	elapsed_ms: number;
	tok_per_s: number;
	prompt_preview?: string;
	prompt?: string;
	output?: string;
	done?: boolean;
}

export interface UpcomingEntry {
	request_id: string;
	position?: number;
	model: string;
	model_detail?: string | null;
	slot?: string | null;
	node?: string | null;
	execution_mode?: string | null;
	runtime?: string | null;
	urgency?: string | null;
	wait_ms: number;
	agent?: string | null;
	task?: string | null;
	step?: number | null;
	steps_declared?: number | null;
	prompt_preview?: string;
	prompt?: string;
}

export interface InterruptedEntry {
	request_id: string;
	prompt_uuid?: string;
	retry_count?: number;
	retry_state?: 'incomplete' | 'retrying' | 'complete';
	retrying?: boolean;
	completed?: boolean;
	replayable?: boolean;
	retry_output?: string | null;
	model: string;
	model_detail?: string | null;
	endpoint?: string | null;
	slot?: string | null;
	node?: string | null;
	execution_mode?: string | null;
	runtime?: string | null;
	urgency?: string | null;
	agent?: string | null;
	task?: string | null;
	step?: number | null;
	steps_declared?: number | null;
	enqueued_at_ms?: number | null;
	updated_at_ms?: number | null;
	prompt_preview?: string;
	prompt?: string;
	interrupted_at?: string;
}

export interface LivePayload {
	enabled?: boolean;
	max_lines?: number;
	slots: LiveSlotEntry[];
	upcoming?: UpcomingEntry[];
	interrupted?: InterruptedEntry[];
	model_details?: Record<string, string>;
}

export interface ResourcesAppAssessment {
	reason?: string | null;
	defer_heavy_jobs?: boolean;
	max_slots_cap?: number | null;
	detected_apps?: string[];
}

export interface ResourcesPayload {
	preset?: string;
	ram_reserve_gib?: number;
	vram_reserve_gib?: number;
	app_assessment?: ResourcesAppAssessment;
}

export interface HistoryModelPerf {
	model: string;
	requests: number;
	tok_s: number | null;
	ttft_ms?: number | null;
}

export interface HistorySavings {
	cloud_tokens_avoided?: number;
	est_cloud_saved_usd?: number | null;
	est_cloud_spend_usd?: number | null;
	est_net_saved_usd?: number | null;
	is_estimate?: boolean;
	retry_pct?: number;
	retry_tokens?: number;
	benchmark_requests?: number;
	benchmark_tokens?: number;
	est_benchmark_usd?: number;
	new_prompt_tokens?: number;
	cached_prompt_tokens?: number;
	cloud_tokens_in?: number;
	cloud_tokens_out?: number;
	escalation_requests?: number;
}

export interface HistoryEffort {
	tasks?: number;
	avg_rounds?: number | null;
	clean_first_pass_pct?: number | null;
	avg_tokens?: number | null;
	avg_wall_ms?: number | null;
}

export interface HistoryRoutingTotals {
	auto_routed: number;
	bandit_primary: number;
	bandit_cloud_bypass: number;
	fallback: number;
	pinned: number;
	bandit_share_pct: number;
}

export interface HistoryRoutingSlice {
	bandit_primary: number[];
	bandit_cloud_bypass: number[];
	fallback: number[];
	pinned: number[];
	totals: HistoryRoutingTotals;
	by_source: Record<string, number>;
}

export interface HistoryPayload {
	range: string;
	enough: boolean;
	t: number[];
	cloud_share?: {
		local_requests: number[];
		cloud_requests: number[];
	};
	routing?: HistoryRoutingSlice;
	models?: HistoryModelPerf[];
	resources?: {
		ram_used_gib: Array<number | null>;
		vram_used_gib: Array<number | null>;
		ram_reserve_gib?: number | null;
		ram_total_gib?: number | null;
	};
	queue?: {
		depth: Array<number | null>;
	};
	savings?: HistorySavings;
	rates?: {
		input_usd_per_1m?: number;
		output_usd_per_1m?: number;
	};
	effort?: HistoryEffort;
}

export interface MonitorProcEntry {
	name: string;
	pid?: number | null;
	rss_mib?: number | null;
}

export interface MonitorSample {
	ts: number;
	cpu_pct?: number | null;
	ram_used_gib?: number | null;
	ram_total_gib?: number | null;
	swap_used_gib?: number | null;
	vram_used_gib?: number | null;
	vram_total_gib?: number | null;
	gpu_util_pct?: number | null;
	gpu_power_w?: number | null;
	top_procs?: MonitorProcEntry[];
}

export interface MonitorEventEntry {
	ts: number;
	kind: string;
	process?: string | null;
	pid?: number | null;
	summary: string;
}

export interface MonitorPayload {
	latest_sample: MonitorSample | null;
	events?: MonitorEventEntry[];
	window?: {
		from: number;
		to: number;
		samples?: MonitorSample[];
		peak?: {
			max_ram_used_gib?: number | null;
			max_swap_used_gib?: number | null;
			max_vram_used_gib?: number | null;
			max_cpu_pct?: number | null;
			max_gpu_power_w?: number | null;
		};
	};
}

export interface SpeedBenchRow {
	model: string;
	hf_repo?: string | null;
	mode?: string | null;
	quant?: string | null;
	backend?: string | null;
	pp_tok_s?: number | null;
	tg_tok_s?: number | null;
	ttft_ms?: number | null;
	measured_at?: string | null;
	source?: 'measured' | 'sample' | string;
	details?: Record<string, unknown> | null;
}

export interface SpeedBenchPayload {
	source: 'measured' | 'sample' | 'empty' | string;
	results: SpeedBenchRow[];
}

export interface ProfilePricing {
	input_usd_per_1m?: number | null;
	output_usd_per_1m?: number | null;
}

export interface ProfileRow {
	name: string;
	model_detail?: string | null;
	provider?: string | null;
	policy?: string | null;
	max_tokens?: number | null;
	temperature?: number | null;
	top_p?: number | null;
	reasoning_effort?: string | null;
	max_rounds?: number | null;
	pricing?: ProfilePricing | null;
	avoid_tasks?: string[];
	notes?: string | null;
}

export interface ProfilesPayload {
	posture?: string;
	local?: ProfileRow[];
	cloud?: ProfileRow[];
}

export interface WsSnapshotMessage {
	type: 'snapshot';
	health: HealthPayload;
	slots: SlotsPayload;
	model_details?: Record<string, string>;
	queue: QueuePayload;
	host: HostNodeSummary | null;
	nodes: WorkerNodeEntry[];
	scorecards?: ScorecardsSnapshot | null;
	holds?: TaskHoldEntry[];
	task_queue?: TaskQueueEntry[];
	usage: UsagePayload;
	live: LivePayload;
	resources?: ResourcesPayload;
	control?: ControlWsSlice;
}

export interface WsLiveMessage extends LivePayload {
	type: 'live';
}
