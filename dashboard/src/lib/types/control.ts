// dashboard/src/lib/types/control.ts
export type MutabilityTier = 'hot_reload' | 'execution_locked' | 'restart_required';

export type LockScope =
	| { scope: 'global' }
	| { scope: 'local_host' }
	| { scope: 'slot'; target: string }
	| { scope: 'node'; target: string }
	| { scope: 'model'; target: string };

export interface ExecutionLock {
	scope: 'global' | 'local_host' | 'slot' | 'node' | 'model' | string;
	target: string | null;
	reason: string;
	running: number;
	queued: number;
	holds: number;
}

export interface StagedItemSummary {
	id: string;
	created_at: string;
	kind: string;
	summary: string;
	scopes: LockScope[];
	restart_needed: boolean;
	target_node?: string | null;
}

export interface AppliedRecord {
	id: string;
	finished_at: string;
	summary: string;
	ok: boolean;
	restart_needed: boolean;
	error: string | null;
	target_node?: string | null;
}

export interface ControlWsSlice {
	locks: ExecutionLock[];
	staged: StagedItemSummary[];
	recent: AppliedRecord[];
	restart_required: boolean;
}

export interface SetupOptionItem {
	id: string;
	path: string;
	label: string;
	description: string;
	kind: string;
	choices?: string[] | null;
	default: unknown;
	introduced_in: string;
	current: unknown;
	seen: boolean;
}

export interface PreferenceChoiceOption {
	value: string;
	label: string;
	summary: string;
}

export interface PreferenceItem {
	id: string;
	path: string;
	label: string;
	description: string;
	kind: string;
	choices?: string[] | null;
	choice_options?: PreferenceChoiceOption[] | null;
	default: string;
	value: string | number;
	status: string;
}

export interface BackupEntry {
	name: string;
	size_bytes: number;
	modified_ts: number;
}

export interface RemoteNodeMeta {
	name: string;
	url: string;
	enabled: boolean;
	has_ssh_target: boolean;
	ssh_target?: string | null;
	ssh_port?: number | null;
	service_scope?: string;
	tags?: string[];
	weight?: number;
	priority?: number;
	allow_plaintext?: boolean;
}

export interface CoordinatorShardingPlan {
	coordinator_uuid: string;
	link_speed_mbps?: number | null;
	link_badge?: string | null;
	link_warning?: string | null;
	pooled_vram_gib?: number | null;
	shard_nodes?: string[];
	per_node_vram_gib?: Record<string, number>;
	rpc_cache_bytes?: number;
}

export interface WorkerShardingSecurity {
	allowed_coordinators?: string[];
	allow_experimental_distributed?: boolean;
	rpc_server_available?: boolean;
	rpc_server_bin?: string | null;
	rpc_cache_bytes?: number;
	active_rpc_shards?: number;
	protected_processes?: string[];
}

export interface ControlStatePayload {
	config: Record<string, unknown>;
	setup_options: SetupOptionItem[];
	setup_features?: Record<string, unknown>;
	preferences: PreferenceItem[];
	field_tiers: Record<string, MutabilityTier>;
	locks: ExecutionLock[];
	staged: StagedItemSummary[];
	recent: AppliedRecord[];
	restart_required: boolean;
	backups: BackupEntry[];
	node?: string;
	node_meta?: RemoteNodeMeta;
	allow_downloads?: boolean;
	allow_remote_host_priv?: boolean;
	sharding_plan?: CoordinatorShardingPlan | null;
	sharding?: WorkerShardingSecurity | null;
}

export interface ConfigChangePreview {
	path: string;
	before: unknown;
	after: unknown;
	tier: MutabilityTier;
	locked_by: string[];
}

export interface ConfigUpdateResponse {
	ok?: boolean;
	dry_run?: boolean;
	applied?: boolean;
	name?: string;
	staged?: StagedItemSummary;
	changes: ConfigChangePreview[];
	reload_diff?: Record<string, unknown>;
	reload?: Record<string, unknown>;
	blocking_locks?: ExecutionLock[];
	restart_needed?: boolean;
}

export interface ConflictLockError {
	error: {
		message: string;
		type: string;
		code: string;
	};
	blocking_locks: ExecutionLock[];
	changes?: ConfigChangePreview[];
}
