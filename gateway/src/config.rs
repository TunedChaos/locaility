// gateway/src/config.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Load the kit config (spec 4). The file is JSON, or TOML when the path ends
//! in ".toml". "models" may be a map {name: {...}} or a list of {name, ...}.
//! Unknown fields are ignored; gateway block defaults mirror GATEWAY_DEFAULTS
//! in the Python reference.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config_normalize::{normalize_models, serde_value_from};

/// One remote worker node entry in "nodes" (docs/distributed.md).
#[derive(Debug, Clone, Deserialize)]
pub struct NodeConfig {
    pub url: String,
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

fn default_replica_policy() -> String {
    "spread".to_string()
}

/// The "dashboard" block (issue #17): presentation-only settings for
/// /dashboard. All fields have defaults.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct DashboardConfig {
    /// Whether the gateway tracks and serves live prompt/output content for
    /// running slots. None means the effective default: true only when
    /// gateway.host is a loopback address.
    pub live_content: Option<bool>,
    /// Maximum lines kept per live prompt or output pane. None means 500.
    pub live_max_lines: Option<usize>,
}

impl DashboardConfig {
    /// Effective dashboard.live_max_lines, default 500, clamped to 20..=20000.
    pub fn live_max_lines(&self) -> usize {
        self.live_max_lines
            .unwrap_or(crate::live::DEFAULT_MAX_LINES)
            .clamp(20, 20_000)
    }
}

/// Top-level config with defaults applied.
#[derive(Debug, Clone)]
pub struct Config {
    pub runtime: String,
    pub host: String,
    pub backend_port: u16,
    pub gateway: GatewayConfig,
    pub dashboard: DashboardConfig,
    pub slots: Vec<SlotConfig>,
    /// Models keyed by name. A BTreeMap keeps /v1/models deterministic.
    pub models: BTreeMap<String, ModelSpec>,
    pub defaults: BTreeMap<String, Value>,
    pub server_bin: Option<String>,
    pub server_args: Vec<String>,
    pub python: Option<String>,
    pub nice: Option<i32>,
    pub threads: Option<usize>,
    pub load_timeout: Option<f64>,
    pub start_timeout: Option<f64>,
    pub busy_timeout: Option<u64>,
    pub no_gpu_pinning: bool,
    pub gpus: Vec<Value>,
    pub rpc_workers: Vec<String>,
    pub tensor_split: Option<Value>,
    pub default_model: Option<String>,
    pub nodes: BTreeMap<String, NodeConfig>,
    /// Node discovery settings (issue #1); default mode "static".
    pub discovery: DiscoveryConfig,
    /// Static outbound webhooks (issue #34), loaded at startup.
    pub webhooks: Vec<WebhookConfig>,
    /// Raw "resources" block from disk (issue #60), kept verbatim so
    /// resources::from_config can consume it without re-reading the file.
    pub resources: Value,
    /// Optional hardware profile recorded at install time (issue #60).
    pub profile: Option<String>,
    /// Path the config was read from, kept for /admin/reload.
    pub source_path: Option<std::path::PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            runtime: default_runtime(),
            host: default_host(),
            backend_port: default_backend_port(),
            gateway: GatewayConfig::default(),
            dashboard: DashboardConfig::default(),
            slots: Vec::new(),
            models: BTreeMap::new(),
            defaults: BTreeMap::new(),
            server_bin: None,
            server_args: Vec::new(),
            python: None,
            nice: None,
            threads: None,
            load_timeout: None,
            start_timeout: None,
            busy_timeout: None,
            no_gpu_pinning: false,
            gpus: Vec::new(),
            rpc_workers: Vec::new(),
            tensor_split: None,
            default_model: None,
            nodes: BTreeMap::new(),
            discovery: DiscoveryConfig::default(),
            webhooks: Vec::new(),
            resources: Value::Null,
            profile: None,
            source_path: None,
        }
    }
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

/// The "gateway" block (spec 4). All fields have defaults.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GatewayConfig {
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
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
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

fn default_node_failure_threshold() -> u32 {
    2
}

/// One entry in "slots" (spec 4).
#[derive(Debug, Clone, Deserialize)]
pub struct SlotConfig {
    pub name: String,
    #[serde(default = "default_role")]
    pub role: String,
    #[serde(default)]
    pub node: Option<String>,
    #[serde(default)]
    pub gpus: Vec<Value>,
    #[serde(default)]
    pub memory_gib: f64,
    #[serde(default = "default_one")]
    pub max_concurrency: usize,
    #[serde(default = "default_one")]
    pub tensor_parallel_size: usize,
    #[serde(default = "default_one")]
    pub pipeline_parallel_size: usize,
    #[serde(default)]
    pub distributed_executor_backend: Option<String>,
    #[serde(default)]
    pub distributed: Option<Value>,
    /// Device this slot serves on: "gpu" (default) or "cpu". A "cpu"
    /// device slot runs an isolated CPU-only llama-server process.
    #[serde(default)]
    pub device: Option<String>,
    /// Keep the model loaded in this slot even when idle (never reaped).
    #[serde(default)]
    pub keep_warm: bool,
    /// Per-slot idle unload timeout in seconds; 0 or absent uses the
    /// gateway-level idle_timeout_s.
    #[serde(default)]
    pub idle_timeout_s: Option<u64>,
}

impl Default for SlotConfig {
    fn default() -> Self {
        Self {
            name: "slot1".to_string(),
            role: default_role(),
            node: None,
            gpus: Vec::new(),
            memory_gib: 0.0,
            max_concurrency: default_one(),
            tensor_parallel_size: default_one(),
            pipeline_parallel_size: default_one(),
            distributed_executor_backend: None,
            distributed: None,
            device: None,
            keep_warm: false,
            idle_timeout_s: None,
        }
    }
}

fn default_role() -> String {
    "general".to_string()
}

fn default_one() -> usize {
    1
}

fn default_model_device() -> String {
    "any".to_string()
}

/// One entry in "models". Extra fields are ignored. `raw` keeps the full
/// on-disk value so /admin/reload can detect changes via whole-value diff.
#[derive(Debug, Clone, Deserialize)]
pub struct ModelSpec {
    /// Model repo id or local GGUF/model path.
    #[serde(default)]
    pub source: Option<String>,
    /// Backend base URL for the "static" runtime.
    #[serde(default)]
    pub url: Option<String>,
    /// Backend-reported model name; replaces "model" in the forwarded body.
    #[serde(default)]
    pub api_model: Option<String>,
    /// Estimated total memory; a model only fits a slot at least this large.
    #[serde(default)]
    pub memory_gib: f64,
    #[serde(default)]
    pub size_gib: Option<f64>,
    #[serde(default)]
    pub context: Option<usize>,
    #[serde(default)]
    pub preset: BTreeMap<String, Value>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub params_b: Option<f64>,
    #[serde(default)]
    pub pick: Option<String>,
    /// Target device for this model: 'any' (default), 'cpu', or 'gpu'.
    #[serde(default = "default_model_device")]
    pub device: String,
    #[serde(default)]
    pub tensor_parallel_size: Option<usize>,
    #[serde(default)]
    pub pipeline_parallel_size: Option<usize>,
    #[serde(default)]
    pub distributed_executor_backend: Option<String>,
    #[serde(default)]
    pub distributed: Option<Value>,
    /// Simulated load time for the "static" runtime.
    #[serde(default)]
    pub load_delay_ms: Option<u64>,
    /// Force a load failure for the "static" runtime (test hook).
    #[serde(default)]
    pub fail_load: bool,
    /// Optional slot pin (string or array of slot/"node:<name>" strings).
    #[serde(default)]
    pub pin: Option<Value>,
    /// Maximum concurrent loaded replicas for this model (default 1).
    #[serde(default = "default_one")]
    pub max_replicas: usize,
    /// Replica placement policy when scaling out across nodes: "spread"
    /// (default, prefer the least-loaded node), "pack" (prefer the node that
    /// already runs a replica), "prefer_local" (local node first).
    #[serde(default = "default_replica_policy")]
    pub replica_policy: String,
    /// The complete raw entry, kept for change detection on reload.
    #[serde(skip)]
    pub raw: Value,
}

impl Default for ModelSpec {
    fn default() -> Self {
        Self {
            source: None,
            url: None,
            api_model: None,
            memory_gib: 0.0,
            size_gib: None,
            context: None,
            preset: BTreeMap::new(),
            args: Vec::new(),
            roles: Vec::new(),
            tags: Vec::new(),
            capabilities: Vec::new(),
            tier: None,
            params_b: None,
            pick: None,
            device: default_model_device(),
            tensor_parallel_size: None,
            pipeline_parallel_size: None,
            distributed_executor_backend: None,
            distributed: None,
            load_delay_ms: None,
            fail_load: false,
            pin: None,
            max_replicas: default_one(),
            replica_policy: default_replica_policy(),
            raw: Value::Null,
        }
    }
}

/// Raw on-disk shape before normalization.
#[derive(Debug, Deserialize)]
struct RawConfig {
    #[serde(default = "default_runtime")]
    runtime: String,
    #[serde(default = "default_host")]
    host: String,
    #[serde(default = "default_backend_port")]
    backend_port: u16,
    #[serde(default)]
    gateway: Option<GatewayConfig>,
    #[serde(default)]
    dashboard: Option<DashboardConfig>,
    #[serde(default)]
    slots: Option<Vec<SlotConfig>>,
    #[serde(default)]
    models: Option<Value>,
    #[serde(default)]
    defaults: BTreeMap<String, Value>,
    #[serde(default)]
    server_bin: Option<String>,
    #[serde(default)]
    server_args: Vec<String>,
    #[serde(default)]
    python: Option<String>,
    #[serde(default)]
    nice: Option<i32>,
    #[serde(default)]
    threads: Option<usize>,
    #[serde(default)]
    load_timeout: Option<f64>,
    #[serde(default)]
    start_timeout: Option<f64>,
    #[serde(default)]
    busy_timeout: Option<u64>,
    #[serde(default)]
    no_gpu_pinning: bool,
    #[serde(default)]
    gpus: Vec<Value>,
    #[serde(default)]
    rpc_workers: Vec<String>,
    #[serde(default)]
    tensor_split: Option<Value>,
    #[serde(default)]
    default_model: Option<String>,
    #[serde(default)]
    nodes: BTreeMap<String, NodeConfig>,
    #[serde(default)]
    discovery: Option<DiscoveryConfig>,
    #[serde(default)]
    webhooks: Vec<WebhookConfig>,
    #[serde(default)]
    resources: Value,
    #[serde(default)]
    profile: Option<String>,
}

fn default_runtime() -> String {
    "static".to_string()
}

fn default_backend_port() -> u16 {
    18766
}

impl Config {
    /// Load and normalize the config at `path`.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
        let value: Value = if path.extension().and_then(|e| e.to_str()) == Some("toml") {
            toml::from_str(&text)
                .map_err(|e| format!("cannot parse TOML {}: {}", path.display(), e))?
        } else {
            serde_json::from_str(&text)
                .map_err(|e| format!("cannot parse JSON {}: {}", path.display(), e))?
        };
        let raw: RawConfig = serde_value_from(&value)
            .map_err(|e| format!("invalid config {}: {}", path.display(), e))?;
        Ok(Self::from_raw(raw, Some(path.to_path_buf())))
    }

    /// Parse and normalize a config from an in-memory JSON value.
    pub fn from_value(value: &Value) -> Result<Self, String> {
        let raw: RawConfig = serde_value_from(value).map_err(|e| format!("invalid config: {e}"))?;
        Ok(Self::from_raw(raw, None))
    }

    fn from_raw(raw: RawConfig, source_path: Option<std::path::PathBuf>) -> Self {
        let gateway = raw.gateway.unwrap_or_default();
        let dashboard = raw.dashboard.unwrap_or_default();
        let discovery = raw.discovery.unwrap_or_default();
        let slots = raw.slots.unwrap_or_default();
        let models = normalize_models(raw.models.as_ref());
        Self {
            runtime: raw.runtime,
            host: raw.host,
            backend_port: raw.backend_port,
            gateway,
            dashboard,
            slots,
            models,
            defaults: raw.defaults,
            server_bin: raw.server_bin,
            server_args: raw.server_args,
            python: raw.python,
            nice: raw.nice,
            threads: raw.threads,
            load_timeout: raw.load_timeout,
            start_timeout: raw.start_timeout,
            busy_timeout: raw.busy_timeout,
            no_gpu_pinning: raw.no_gpu_pinning,
            gpus: raw.gpus,
            rpc_workers: raw.rpc_workers,
            tensor_split: raw.tensor_split,
            default_model: raw.default_model,
            nodes: raw.nodes,
            discovery,
            webhooks: raw.webhooks,
            resources: raw.resources,
            profile: raw.profile,
            source_path,
        }
    }

    /// Memory estimate for a model; 0 when unknown.
    pub fn model_mem(&self, model: &str) -> f64 {
        self.models.get(model).map_or(0.0, |m| m.memory_gib)
    }

    /// Resolve resource reserves from this config's `resources` block (issue #60).
    pub fn reserves(&self) -> crate::resources::Reserves {
        crate::resources::from_config(&serde_json::json!({ "resources": self.resources }))
    }

    /// Effective value of dashboard.live_content (issue #17): the explicit
    /// setting when present, otherwise true only when the gateway binds to a
    /// loopback host. Live prompt/output content is opt-out for loopback-only
    /// setups and opt-in once the gateway is reachable from the network.
    pub fn dashboard_live_content_enabled(&self) -> bool {
        self.dashboard
            .live_content
            .unwrap_or_else(|| is_loopback_host(&self.gateway.host))
    }
}

/// True when a host string is a loopback address: "localhost" (any case) or
/// any IP literal in the loopback range (127.0.0.0/8, ::1).
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
