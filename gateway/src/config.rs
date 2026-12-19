// gateway/src/config.rs
//! Load the kit config (spec 4). The file is JSON, or TOML when the path ends
//! in ".toml". "models" may be a map {name: {...}} or a list of {name, ...}.
//! Unknown fields are ignored; gateway block defaults mirror GATEWAY_DEFAULTS
//! in the Python reference.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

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
}

fn default_node_token_env() -> String {
    "LOCAILITY_NODE_TOKEN".to_string()
}

fn default_node_timeout() -> f64 {
    900.0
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
            cloud_input_usd_per_1m: default_cloud_input_usd(),
            cloud_output_usd_per_1m: default_cloud_output_usd(),
            task_hold_expiry_s: default_task_hold_expiry_s(),
            task_crash_grace_s: default_task_crash_grace_s(),
            task_heartbeat_expiry_s: default_task_heartbeat_expiry_s(),
            task_queue_grace_s: default_task_queue_grace_s(),
            task_fix_round_cap: default_task_fix_round_cap(),
        }
    }
}

fn default_secret_guard() -> String {
    "redact".to_string()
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
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: usize,
    #[serde(default = "default_tensor_parallel")]
    pub tensor_parallel_size: usize,
    #[serde(default = "default_pipeline_parallel")]
    pub pipeline_parallel_size: usize,
    #[serde(default)]
    pub distributed_executor_backend: Option<String>,
    #[serde(default)]
    pub distributed: Option<Value>,
}

impl Default for SlotConfig {
    fn default() -> Self {
        Self {
            name: "slot1".to_string(),
            role: default_role(),
            node: None,
            gpus: Vec::new(),
            memory_gib: 0.0,
            max_concurrency: default_max_concurrency(),
            tensor_parallel_size: default_tensor_parallel(),
            pipeline_parallel_size: default_pipeline_parallel(),
            distributed_executor_backend: None,
            distributed: None,
        }
    }
}

fn default_role() -> String {
    "general".to_string()
}

fn default_max_concurrency() -> usize {
    1
}

fn default_tensor_parallel() -> usize {
    1
}

fn default_pipeline_parallel() -> usize {
    1
}

fn default_max_replicas() -> usize {
    1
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
    #[serde(default = "default_max_replicas")]
    pub max_replicas: usize,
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
            tensor_parallel_size: None,
            pipeline_parallel_size: None,
            distributed_executor_backend: None,
            distributed: None,
            load_delay_ms: None,
            fail_load: false,
            pin: None,
            max_replicas: default_max_replicas(),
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

    fn from_raw(raw: RawConfig, source_path: Option<std::path::PathBuf>) -> Self {
        let gateway = raw.gateway.unwrap_or_default();
        let dashboard = raw.dashboard.unwrap_or_default();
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
            source_path,
        }
    }

    /// Memory estimate for a model; 0 when unknown.
    pub fn model_mem(&self, model: &str) -> f64 {
        self.models.get(model).map_or(0.0, |m| m.memory_gib)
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

/// "models" may be a map {name: {...}} or a list of {name, ...}; normalize to a
/// map. Entries without a usable name are dropped, matching the reference.
fn normalize_models(models: Option<&Value>) -> BTreeMap<String, ModelSpec> {
    let mut out = BTreeMap::new();
    let Some(value) = models else { return out };
    match value {
        Value::Object(map) => {
            for (name, spec) in map {
                if let Ok(mut model) = serde_value_from::<ModelSpec>(spec) {
                    model.raw = spec.clone();
                    out.insert(name.clone(), model);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let Some(name) = obj.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if let Ok(mut model) = serde_value_from::<ModelSpec>(item) {
                    model.raw = item.clone();
                    out.insert(name.to_string(), model);
                }
            }
        }
        _ => {}
    }
    out
}

/// Convert a serde_json::Value into T via an intermediate serde round-trip.
fn serde_value_from<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, String> {
    serde_json::from_value(value.clone()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_with_defaults() {
        let dir = std::env::temp_dir().join("locaility-gateway-cfg-json");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(
            &path,
            r#"{
                "gateway": {"port": 1234},
                "slots": [{"name": "s1", "memory_gib": 10}],
                "models": {"alpha": {"memory_gib": 8, "url": "http://x"}}
            }"#,
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.runtime, "static");
        assert_eq!(cfg.gateway.port, 1234);
        assert_eq!(cfg.gateway.host, "127.0.0.1");
        assert_eq!(cfg.gateway.max_queue, 64);
        assert!(!cfg.gateway.forward_auth);
        assert_eq!(cfg.slots.len(), 1);
        assert_eq!(cfg.slots[0].role, "general");
        assert_eq!(cfg.slots[0].max_concurrency, 1);
        assert_eq!(cfg.models.len(), 1);
        assert_eq!(cfg.models["alpha"].url.as_deref(), Some("http://x"));
    }

    #[test]
    fn parses_toml_and_list_models() {
        let dir = std::env::temp_dir().join("locaility-gateway-cfg-toml");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(
            &path,
            r#"
runtime = "static"
[gateway]
port = 4321
forward_auth = true

[[slots]]
name = "s1"
memory_gib = 10.0

[[models]]
name = "alpha"
memory_gib = 8.0
url = "http://y"
"#,
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.gateway.port, 4321);
        assert!(cfg.gateway.forward_auth);
        assert_eq!(cfg.models.len(), 1);
        assert_eq!(cfg.models["alpha"].url.as_deref(), Some("http://y"));
    }

    #[test]
    fn ignores_unknown_fields() {
        let dir = std::env::temp_dir().join("locaility-gateway-cfg-unknown");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(
            &path,
            r#"{"totally_unknown": 1, "models": {"a": {"memory_gib": 1, "context": 99}}}"#,
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.models.len(), 1);
    }

    #[test]
    fn parses_secret_guard_and_cloud_rates() {
        let dir = std::env::temp_dir().join("locaility-gateway-cfg-secrets");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(
            &path,
            r#"{
                "gateway": {
                    "secret_guard": "block",
                    "cloud_input_usd_per_1m": 2.5,
                    "cloud_output_usd_per_1m": 10.0
                }
            }"#,
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.gateway.secret_guard, "block");
        assert_eq!(cfg.gateway.cloud_input_usd_per_1m, 2.5);
        assert_eq!(cfg.gateway.cloud_output_usd_per_1m, 10.0);
    }

    #[test]
    fn secret_guard_and_rates_default_when_absent() {
        let dir = std::env::temp_dir().join("locaility-gateway-cfg-secrets-default");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(&path, r#"{"gateway": {"port": 1}}"#).unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.gateway.secret_guard, "redact");
        assert_eq!(cfg.gateway.cloud_input_usd_per_1m, 3.0);
        assert_eq!(cfg.gateway.cloud_output_usd_per_1m, 15.0);
    }

    #[test]
    fn dashboard_live_content_defaults_by_host() {
        // Loopback hosts default to enabled; network hosts default to off.
        let dir = std::env::temp_dir().join("locaility-gateway-cfg-live-default");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(&path, r#"{"gateway": {"port": 1}}"#).unwrap();
        let cfg = Config::load(&path).unwrap();
        assert!(cfg.dashboard_live_content_enabled());
        for (host, expected) in [
            ("127.0.0.1", true),
            ("::1", true),
            ("localhost", true),
            ("LOCALHOST", true),
            ("127.4.2.9", true),
            ("0.0.0.0", false),
            ("192.0.2.10", false),
            ("", false),
        ] {
            let mut cfg2 = cfg.clone();
            cfg2.gateway.host = host.to_string();
            assert_eq!(
                cfg2.dashboard_live_content_enabled(),
                expected,
                "host {host:?} default mismatch"
            );
        }
    }

    #[test]
    fn parses_dashboard_live_content_override() {
        let dir = std::env::temp_dir().join("locaility-gateway-cfg-live-override");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(
            &path,
            r#"{"dashboard": {"live_content": false}, "gateway": {"host": "127.0.0.1"}}"#,
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert!(!cfg.dashboard_live_content_enabled());
        fs::write(
            &path,
            r#"{"dashboard": {"live_content": true}, "gateway": {"host": "0.0.0.0"}}"#,
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert!(cfg.dashboard_live_content_enabled());
    }

    #[test]
    fn parses_distributed_slot_and_model_fields() {
        let dir = std::env::temp_dir().join("locaility-gateway-cfg-dist");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(
            &path,
            r#"{
                "slots": [
                    {"name": "s1", "node": "worker-a", "gpus": [0, 1], "memory_gib": 136, "max_concurrency": 4, "tensor_parallel_size": 2, "pipeline_parallel_size": 1}
                ],
                "models": {
                    "m1": {"memory_gib": 80, "pin": ["s1", "node:worker-a"], "max_replicas": 2}
                }
            }"#,
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.slots[0].node.as_deref(), Some("worker-a"));
        assert_eq!(cfg.slots[0].gpus, vec![Value::from(0), Value::from(1)]);
        assert_eq!(cfg.slots[0].pipeline_parallel_size, 1);
        assert_eq!(cfg.models["m1"].max_replicas, 2);
        assert!(cfg.models["m1"].pin.is_some());
    }
}
