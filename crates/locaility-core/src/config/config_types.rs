// crates/locaility-core/src/config/config_types.rs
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
    pub load_balancing: crate::shared_types::LoadBalancingConfig,
    /// Mid-stream repetition and reasoning-starvation loop watchdog (`gateway.loop_guard`).
    #[serde(default)]
    pub loop_guard: crate::shared_types::LoopGuardConfig,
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
            load_balancing: crate::shared_types::LoadBalancingConfig::default(),
            loop_guard: crate::shared_types::LoopGuardConfig::default(),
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

#[path = "config_router_types.rs"]
mod config_router_types;
pub use config_router_types::*;
