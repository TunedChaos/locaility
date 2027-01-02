// gateway/src/config_types.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Nested configuration block types (`NodeConfig`, `WebhookConfig`,
//! `DiscoveryConfig`, and `GatewayConfig`) and their serde defaults.

use serde::{Deserialize, Serialize};

/// One remote worker node entry in "nodes" (docs/distributed.md).
#[derive(Debug, Clone, Deserialize)]
pub struct NodeConfig {
    pub url: String,
    /// Optional stable RFC 4122 UUID identifying this worker across renames/UI.
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default = "default_node_token_env")]
    pub token_env: String,
    #[serde(default = "default_node_timeout")]
    pub timeout_s: f64,
    /// Optional stable worker identity. When set, the coordinator verifies the
    /// worker echoes this id back (header or body) and rejects mismatches.
    #[serde(default)]
    pub node_id: Option<String>,
    /// Opt in to plaintext http:// URLs for non-loopback hosts (issue #5).
    /// Default false: http:// is only allowed on loopback hosts.
    #[serde(default)]
    pub allow_plaintext: bool,
    /// Path to a CA bundle for verifying an https:// node (private CA via a
    /// reverse proxy). None uses the system trust store.
    #[serde(default)]
    pub ca_cert: Option<String>,
    /// Env var holding the HMAC request-signing key(s), comma-separated for
    /// rotation. None falls back to `token_env`.
    #[serde(default)]
    pub signing_key_env: Option<String>,
    /// Free-form labels used by tag pins ("tag:<tag>" in a model pin).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Optional declared list of models installed or LAN-staged on this remote worker.
    #[serde(default)]
    pub models: Vec<String>,
    /// Relative capacity share for weighted dispatch. 1.0 is neutral; 0 is
    /// treated as 1.0 so a missing value never starves a node.
    #[serde(default = "default_node_weight")]
    pub weight: f64,
    /// Static tie-breaker: higher priority wins when load ratios tie.
    #[serde(default)]
    pub priority: i32,
    /// Disabled nodes are excluded from placement and dispatch entirely.
    #[serde(default = "default_node_enabled")]
    pub enabled: bool,
}

fn default_node_token_env() -> String {
    "LOCAILITY_NODE_TOKEN".to_string()
}

fn default_node_timeout() -> f64 {
    900.0
}

fn default_node_weight() -> f64 {
    1.0
}

fn default_node_enabled() -> bool {
    true
}

/// One outbound webhook (issue #34): a URL that receives gateway events as
/// JSON POSTs. `events` lists the event types (or short aliases like "open",
/// "done") and wildcard prefixes like "slot.*" the webhook subscribes to; an
/// empty list means every event. `token_env` and `signing_key_env` name env
/// vars whose values authenticate the request; the values themselves are
/// never stored in the config or echoed by the API.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WebhookConfig {
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub token_env: Option<String>,
    #[serde(default)]
    pub signing_key_env: Option<String>,
    #[serde(default)]
    pub allow_plaintext: bool,
    #[serde(default)]
    pub ca_cert: Option<String>,
    #[serde(default = "default_webhook_timeout")]
    pub timeout_s: f64,
    #[serde(default = "default_webhook_cooldown")]
    pub cooldown_ms: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_webhook_timeout() -> f64 {
    5.0
}

fn default_webhook_cooldown() -> u64 {
    250
}

fn default_true() -> bool {
    true
}

/// The "discovery" block: how the coordinator learns about nodes (issue #1).
/// mode "static" (default) uses only the "nodes" map; "file" loads a JSON
/// array of node entries from `file`; "env" reads node entries from `env_var`.
/// Seeds are probed for health; `refresh_s` controls background refresh.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct DiscoveryConfig {
    /// "static" (default), "file", or "env".
    pub mode: String,
    /// Path to a JSON file: {"nodes": {name: NodeConfig}} or a bare array of
    /// {name, ...} entries. Only used when mode is "file".
    pub file: Option<String>,
    /// Env var holding JSON in the same shapes as `file`. Only used when mode
    /// is "env".
    pub env_var: Option<String>,
    /// Seed URLs probed for liveness before scheduling against them.
    pub seeds: Vec<String>,
    /// Background refresh interval in seconds; 0 or less disables refresh.
    pub refresh_s: f64,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            mode: default_discovery_mode(),
            file: None,
            env_var: None,
            seeds: Vec::new(),
            refresh_s: 0.0,
        }
    }
}

fn default_discovery_mode() -> String {
    "static".to_string()
}

pub use crate::lan::LanGatewayConfig;

/// The "gateway" block (spec 4). All fields have defaults.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GatewayConfig {
    /// Optional stable RFC 4122 UUID identifying this coordinator gateway host.
    #[serde(default)]
    pub uuid: Option<String>,
    pub host: String,
    pub port: u16,
    pub queue_timeout_s: f64,
    pub max_queue: usize,
    pub load_timeout_s: f64,
    pub admin_token_env: String,
    pub allow_insecure_lan: bool,
    pub forward_auth: bool,
    /// Idle auto-unload timeout in seconds; 0 disables.
    pub idle_timeout_s: u64,
    /// How often the idle reaper checks slots.
    pub idle_check_interval_s: u64,
    /// Secret guard mode for request bodies: "redact", "block", or "off".
    #[serde(default = "default_secret_guard")]
    pub secret_guard: String,
    /// Strip foreign reasoning/thought signature fields (issue #40).
    #[serde(default = "default_sanitize_thought_signatures")]
    pub sanitize_thought_signatures: bool,
    /// Cloud input price per 1M tokens, used for ROI estimates.
    #[serde(default = "default_cloud_input_usd")]
    pub cloud_input_usd_per_1m: f64,
    /// Cloud output price per 1M tokens, used for ROI estimates.
    #[serde(default = "default_cloud_output_usd")]
    pub cloud_output_usd_per_1m: f64,
    /// Safety expiry for a task hold with no activity, in seconds. Applies
    /// to local and remote holds alike.
    #[serde(default = "default_task_hold_expiry_s")]
    pub task_hold_expiry_s: i64,
    /// Grace period after a local task's owner process exits before its hold
    /// is released, in seconds.
    #[serde(default = "default_task_crash_grace_s")]
    pub task_crash_grace_s: i64,
    /// A remote task (no local pid) must heartbeat within this many seconds
    /// or its hold expires.
    #[serde(default = "default_task_heartbeat_expiry_s")]
    pub task_heartbeat_expiry_s: i64,
    /// A queued task keeps its place in the FIFO task queue for this many
    /// seconds after its last request, in seconds.
    #[serde(default = "default_task_queue_grace_s")]
    pub task_queue_grace_s: i64,
    /// Fix-round cap: a task auto-releases its hold after this many rounds
    /// and is handed to cloud review.
    #[serde(default = "default_task_fix_round_cap")]
    pub task_fix_round_cap: i64,
    /// Seconds between background health probes of configured nodes. 0 or less
    /// disables background polling entirely.
    #[serde(default = "default_node_health_interval")]
    pub node_health_interval_s: f64,
    /// Per-probe HTTP timeout in seconds.
    #[serde(default = "default_node_health_timeout")]
    pub node_health_timeout_s: f64,
    /// Consecutive probe failures before a node is marked down.
    #[serde(default = "default_node_failure_threshold")]
    pub node_failure_threshold: u32,
    /// Path of the local Unix socket that streams gateway events as NDJSON
    /// (issue #34). None or an empty/"none" value disables the socket.
    #[serde(default)]
    pub event_socket: Option<String>,
    /// When set, the gateway runs in worker mode: lifecycle events are
    /// forwarded (signed) to this coordinator URL (issue #34).
    #[serde(default)]
    pub coordinator_event_url: Option<String>,
    /// Env var holding the signing key for worker-mode event pushes. The
    /// value is read at push time and never stored or logged; unset means
    /// pushes go unsigned (issue #34).
    #[serde(default)]
    pub coordinator_signing_key_env: Option<String>,
    /// Issue #53: extra Host header values the gateway accepts, on top of
    /// loopback and the bind host. Exact hostnames only (case-insensitive);
    /// wildcards are not allowed. Empty by default, which keeps the strict
    /// loopback-plus-bind-host behavior.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Issue #53: hosts outbound webhooks (runtime additions and the
    /// X-LOCAILITY-Callback-Url header) may target, on top of loopback.
    /// Entries are exact hostnames or `*.example.com` wildcards that match
    /// subdomains only. Empty by default: non-loopback webhook targets are
    /// rejected. Static config webhooks are not affected.
    #[serde(default)]
    pub webhook_allowed_hosts: Vec<String>,
    /// LLM-aware adaptive load balancing and KV-prefix affinity settings (issue #78).
    #[serde(default)]
    pub load_balancing: crate::lb::LoadBalancingConfig,
    /// Mid-stream repetition and reasoning-starvation loop watchdog (`gateway.loop_guard`).
    #[serde(default)]
    pub loop_guard: crate::loop_guard::LoopGuardConfig,
    /// Optional nested `gateway.router` alias normalized into top-level `Config::router`.
    #[serde(default)]
    pub router: Option<serde_json::Value>,
    /// Issue #168: opt-in authenticated encrypted LAN listener and mDNS
    /// coordinator advertisement. Defaults keep the gateway loopback-only.
    #[serde(default)]
    pub lan: LanGatewayConfig,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            uuid: None,
            host: "127.0.0.1".to_string(),
            port: 18765,
            queue_timeout_s: 600.0,
            max_queue: 64,
            load_timeout_s: 900.0,
            admin_token_env: "LOCAILITY_ADMIN_TOKEN".to_string(),
            allow_insecure_lan: false,
            forward_auth: false,
            idle_timeout_s: 900,
            idle_check_interval_s: 30,
            secret_guard: default_secret_guard(),
            sanitize_thought_signatures: default_sanitize_thought_signatures(),
            cloud_input_usd_per_1m: default_cloud_input_usd(),
            cloud_output_usd_per_1m: default_cloud_output_usd(),
            task_hold_expiry_s: default_task_hold_expiry_s(),
            task_crash_grace_s: default_task_crash_grace_s(),
            task_heartbeat_expiry_s: default_task_heartbeat_expiry_s(),
            task_queue_grace_s: default_task_queue_grace_s(),
            task_fix_round_cap: default_task_fix_round_cap(),
            node_health_interval_s: default_node_health_interval(),
            node_health_timeout_s: default_node_health_timeout(),
            node_failure_threshold: default_node_failure_threshold(),
            event_socket: None,
            coordinator_event_url: None,
            coordinator_signing_key_env: None,
            allowed_hosts: Vec::new(),
            webhook_allowed_hosts: Vec::new(),
            load_balancing: crate::lb::LoadBalancingConfig::default(),
            loop_guard: crate::loop_guard::LoopGuardConfig::default(),
            router: None,
            lan: LanGatewayConfig::default(),
        }
    }
}

fn default_secret_guard() -> String {
    "redact".to_string()
}

fn default_sanitize_thought_signatures() -> bool {
    true
}

fn default_cloud_input_usd() -> f64 {
    3.0
}

fn default_cloud_output_usd() -> f64 {
    15.0
}

fn default_task_hold_expiry_s() -> i64 {
    7200
}

fn default_task_crash_grace_s() -> i64 {
    300
}

fn default_task_heartbeat_expiry_s() -> i64 {
    600
}

fn default_task_queue_grace_s() -> i64 {
    300
}

fn default_task_fix_round_cap() -> i64 {
    5
}

fn default_node_health_interval() -> f64 {
    5.0
}

fn default_node_health_timeout() -> f64 {
    3.0
}

/// Throughput benchmark settings under `bench.speed` in `config.json`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct BenchSpeedConfig {
    pub window_start: String,
    pub window_end: String,
    pub modes: String,
    pub repeats: u32,
    pub pp: u32,
    pub tg: u32,
    pub nice: i32,
    pub busy_timeout_s: u64,
}

impl Default for BenchSpeedConfig {
    fn default() -> Self {
        Self {
            window_start: "02:00".to_string(),
            window_end: "08:00".to_string(),
            modes: "both".to_string(),
            repeats: 5,
            pp: 512,
            tg: 128,
            nice: 19,
            busy_timeout_s: 1800,
        }
    }
}

/// Optional top-level `bench` block in `config.json`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct BenchConfig {
    pub speed: BenchSpeedConfig,
}

fn default_node_failure_threshold() -> u32 {
    2
}

/// Unified routing and inference parameter optimization profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OptimizationProfile {
    Accuracy,
    Speed,
    Cost,
    Balanced,
    Eco,
}

impl OptimizationProfile {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "accuracy" | "quality" | "prioritize_accuracy" | "quality_first" | "max" => {
                Some(Self::Accuracy)
            }
            "speed" | "fast" | "fastest" | "prioritize_speed" | "low_latency" => Some(Self::Speed),
            "cost" | "cheapest" | "budget" | "prioritize_cost" | "low_cost" => Some(Self::Cost),
            "balanced" | "default" | "standard" => Some(Self::Balanced),
            "eco" | "green" | "battery" | "efficiency" | "prioritize_efficiency" => Some(Self::Eco),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accuracy => "accuracy",
            Self::Speed => "speed",
            Self::Cost => "cost",
            Self::Balanced => "balanced",
            Self::Eco => "eco",
        }
    }
}

/// Cost vs latency optimization profile for the expected-cost bandit router.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CostProfile {
    Cheapest,
    #[default]
    Balanced,
    Fastest,
}

impl CostProfile {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cheapest" | "eco" | "low_cost" => Some(Self::Cheapest),
            "balanced" | "default" => Some(Self::Balanced),
            "fastest" | "fast" | "low_latency" => Some(Self::Fastest),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cheapest => "cheapest",
            Self::Balanced => "balanced",
            Self::Fastest => "fastest",
        }
    }
}

/// Behavior on `/v1/*` proxy `"model": "auto"` requests when `bandit_cloud_bypass` triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyCloudBypassAction {
    #[default]
    HeadersOnly,
    Reject,
}

impl ProxyCloudBypassAction {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "headers_only" | "headers-only" | "warn" => Some(Self::HeadersOnly),
            "reject" | "error" | "503" => Some(Self::Reject),
            _ => None,
        }
    }
}

/// Default vetted Hugging Face upstream labs and quantizer namespaces.
pub fn default_trusted_hf_orgs() -> Vec<String> {
    [
        "Qwen",
        "meta-llama",
        "mistralai",
        "google",
        "deepseek-ai",
        "microsoft",
        "allenai",
        "CohereLabs",
        "NVIDIA",
        "apple",
        "HuggingFaceTB",
        "ibm-granite",
        "THUDM",
        "01-ai",
        "bigcode",
        "ggml-org",
        "bartowski",
        "unsloth",
        "mlx-community",
        "TheBloke",
        "MaziyarPanahi",
        "lmstudio-community",
        "second-state",
        "ggerganov",
        "leejet",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// Supply-chain trust and artifact hygiene settings under `router.discovery`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct DiscoveryTrustConfig {
    pub trusted_hf_orgs: Vec<String>,
    pub allowed_mirror_hosts: Vec<String>,
    pub require_pinned_revision: bool,
    pub inspect_gguf_templates: bool,
    pub strict_stage_gguf_header: bool,
    pub allow_unattested_intel_feeds: bool,
    pub enable_ai_model_directory: bool,
    pub enable_free_ai_models: bool,
}

impl Default for DiscoveryTrustConfig {
    fn default() -> Self {
        Self {
            trusted_hf_orgs: default_trusted_hf_orgs(),
            allowed_mirror_hosts: Vec::new(),
            require_pinned_revision: true,
            inspect_gguf_templates: true,
            strict_stage_gguf_header: false,
            allow_unattested_intel_feeds: false,
            enable_ai_model_directory: false,
            enable_free_ai_models: false,
        }
    }
}

/// 4-tier execution placement mode for models and slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionMode {
    #[default]
    Auto,
    Gpu,
    Hybrid,
    Cpu,
    Nvme,
}

impl ExecutionMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" | "any" => Some(Self::Auto),
            "gpu" | "vram" => Some(Self::Gpu),
            "hybrid" | "gpu_ram" | "gpu-ram" | "moe" => Some(Self::Hybrid),
            "cpu" | "ram" => Some(Self::Cpu),
            "nvme" | "disk" | "ssd" | "drive" | "mmap" => Some(Self::Nvme),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gpu => "gpu",
            Self::Hybrid => "hybrid",
            Self::Cpu => "cpu",
            Self::Nvme => "nvme",
        }
    }
}

/// Per-request or default urgency posture modulating latency penalty and SLA caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RequestUrgency {
    Interactive,
    #[default]
    Normal,
    Background,
}

impl RequestUrgency {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "interactive" | "realtime" | "chat" | "fast" => Some(Self::Interactive),
            "normal" | "default" | "standard" => Some(Self::Normal),
            "background" | "batch" | "async" | "overnight" | "deep" => Some(Self::Background),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Normal => "normal",
            Self::Background => "background",
        }
    }

    pub fn lambda_multiplier(self) -> f64 {
        match self {
            Self::Interactive => 2.5,
            Self::Normal => 1.0,
            Self::Background => 0.05,
        }
    }
}

fn default_one_usize() -> usize {
    1
}

/// Dedicated fast-storage pool configuration (`storage_pools.<name>`).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct StoragePoolConfig {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_override: Option<String>,
    #[serde(default)]
    pub allow_rotational: bool,
    #[serde(default = "default_one_usize")]
    pub max_concurrent_streams: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_read_mb_s: Option<f64>,
}

impl Default for StoragePoolConfig {
    fn default() -> Self {
        Self {
            path: String::new(),
            tier_override: None,
            allow_rotational: false,
            max_concurrent_streams: 1,
            min_read_mb_s: None,
        }
    }
}

/// Top-level `router` configuration block controlling the probabilistic bandit selector.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct RouterConfig {
    pub enabled: bool,
    pub cost_profile: CostProfile,
    pub default_urgency: RequestUrgency,
    pub interactive_max_latency_s: f64,
    pub prior_strength: f64,
    pub max_effective_samples: f64,
    pub ewma_alpha: f64,
    pub min_mature_samples: f64,
    pub min_bypass_samples: u64,
    pub cloud_bypass_enabled: bool,
    pub proxy_cloud_bypass_action: ProxyCloudBypassAction,
    pub exploration_max_tier: String,
    pub exploration_budget_ratio: f64,
    pub default_kwh_usd: f64,
    pub allow_verified_downtier: bool,
    pub max_downtier_quality_drop: f64,
    pub prefer_minimal_sufficient: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optimization_profile: Option<OptimizationProfile>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub role_profiles: std::collections::BTreeMap<String, OptimizationProfile>,
    pub auto_eco_on_battery: bool,
    pub auto_step_up_on_retry: bool,
    pub auto_audit_enabled: bool,
    pub audit_confidence_threshold: f64,
    pub critic_diversity_bonus: f64,
    pub auto_probe_idle: bool,
    pub auto_probe_min_idle_s: u64,
    pub auto_probe_cooldown_s: u64,
    pub auto_probe_quiet_cooldown_s: u64,
    pub discovery: DiscoveryTrustConfig,
}

impl Default for RouterConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cost_profile: CostProfile::Balanced,
            default_urgency: RequestUrgency::Normal,
            interactive_max_latency_s: 45.0,
            prior_strength: 5.0,
            max_effective_samples: 100.0,
            ewma_alpha: 0.20,
            min_mature_samples: 10.0,
            min_bypass_samples: 5,
            cloud_bypass_enabled: true,
            proxy_cloud_bypass_action: ProxyCloudBypassAction::HeadersOnly,
            exploration_max_tier: "medium".to_string(),
            exploration_budget_ratio: 0.10,
            default_kwh_usd: 0.16,
            allow_verified_downtier: true,
            max_downtier_quality_drop: 0.02,
            prefer_minimal_sufficient: true,
            optimization_profile: None,
            role_profiles: std::collections::BTreeMap::new(),
            auto_eco_on_battery: true,
            auto_step_up_on_retry: true,
            auto_audit_enabled: true,
            audit_confidence_threshold: 0.88,
            critic_diversity_bonus: 0.06,
            auto_probe_idle: true,
            auto_probe_min_idle_s: 180,
            auto_probe_cooldown_s: 900,
            auto_probe_quiet_cooldown_s: 120,
            discovery: DiscoveryTrustConfig::default(),
        }
    }
}

/// Top-level `storage` configuration block controlling multi-tier telemetry
/// downsampling, history retention, and automatic SQLite incremental compaction.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct StorageConfig {
    /// Keep raw 5-10s telemetry samples for this many hours before 5-minute rollup.
    pub raw_retention_hours: u32,
    /// Keep 5-minute telemetry rollups for this many days before 1-hour rollup.
    pub rollup_5m_days: u32,
    /// Hard retention window in days for 1-hour rollups and usage/effort history rows.
    pub retention_days: u32,
    /// Run periodic `PRAGMA incremental_vacuum` + WAL checkpoint + allocator heap trim.
    pub auto_compact: bool,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            raw_retention_hours: 6,
            rollup_5m_days: 7,
            retention_days: 30,
            auto_compact: true,
        }
    }
}
