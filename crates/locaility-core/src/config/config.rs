// crates/locaility-core/src/config/config.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Load the kit config (spec 4). The file is JSON, or TOML when the path ends
//! in ".toml". "models" may be a map {name: {...}} or a list of {name, ...}.
//! Unknown fields are ignored; gateway block defaults mirror GATEWAY_DEFAULTS
//! in the Python reference.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

pub use crate::config_normalize::{is_loopback_host, DashboardConfig};
use crate::config_normalize::{
    normalize_models, normalize_router_config, normalize_storage_config, serde_value_from,
};

#[path = "config_types.rs"]
mod types;
pub use types::{
    BenchConfig, BenchSpeedConfig, CostProfile, DiscoveryConfig, DiscoveryTrustConfig,
    ExecutionMode, GatewayConfig, LanGatewayConfig, NodeConfig, OptimizationProfile,
    ProxyCloudBypassAction, RequestUrgency, RouterConfig, StorageConfig, StoragePoolConfig,
    WebhookConfig,
};

fn default_replica_policy() -> String {
    "spread".to_string()
}

/// Top-level config with defaults applied.
#[derive(Debug, Clone)]
pub struct Config {
    pub schema_version: u32,
    pub raw_schema_version: u32,
    pub runtime: String,
    pub host: String,
    pub backend_port: u16,
    pub gateway: GatewayConfig,
    pub dashboard: DashboardConfig,
    pub slots: Vec<SlotConfig>,
    /// Models keyed by name. A BTreeMap keeps /v1/models deterministic.
    pub models: BTreeMap<String, ModelSpec>,
    /// Heterogeneous virtual model pools keyed by logical model id (issue #78).
    pub pools: BTreeMap<String, crate::shared_types::PoolConfig>,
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
    /// User per-model inference parameter profile overrides keyed by exact
    /// model name or family glob (applied on top of rules/model_profiles.json).
    pub model_profiles: BTreeMap<String, crate::shared_types::ModelProfileSpec>,
    /// Active user profile posture: "eco", "balanced" (default), or "quality".
    pub profile_posture: Option<String>,
    /// Optional benchmark settings (`bench.speed`, issue #85).
    pub bench: BenchConfig,
    /// Probabilistic bandit + expected-cost router configuration.
    pub router: RouterConfig,
    /// Multi-tier telemetry downsampling, retention, and SQLite compaction settings.
    pub storage: StorageConfig,
    /// Named fast-NVMe / storage pools for drive-streamed or isolated models.
    pub storage_pools: BTreeMap<String, StoragePoolConfig>,
    /// Path the config was read from, kept for /admin/reload.
    pub source_path: Option<std::path::PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: crate::schema::CONFIG_SCHEMA_VERSION,
            raw_schema_version: crate::schema::CONFIG_SCHEMA_VERSION,
            runtime: default_runtime(),
            host: default_host(),
            backend_port: default_backend_port(),
            gateway: GatewayConfig::default(),
            dashboard: DashboardConfig::default(),
            slots: Vec::new(),
            models: BTreeMap::new(),
            pools: BTreeMap::new(),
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
            model_profiles: BTreeMap::new(),
            profile_posture: None,
            bench: BenchConfig::default(),
            router: RouterConfig::default(),
            storage: StorageConfig::default(),
            storage_pools: BTreeMap::new(),
            source_path: None,
        }
    }
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

/// One entry in "slots" (spec 4).
#[derive(Debug, Clone, Deserialize)]
pub struct SlotConfig {
    pub name: String,
    /// Optional stable RFC 4122 UUID identifying this slot across renames/UI.
    #[serde(default)]
    pub uuid: Option<String>,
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
    /// Device this slot serves on: "gpu" (default), "hybrid", "cpu", or "nvme".
    #[serde(default)]
    pub device: Option<String>,
    /// Explicit 4-tier execution mode override for this slot.
    #[serde(default)]
    pub execution_mode: Option<ExecutionMode>,
    /// Optional per-slot runtime override ("llamacpp", "ik_llamacpp", "bitnet", "ktransformers", "airllm", "vllm", "sglang", "mlx").
    #[serde(default)]
    pub runtime: Option<String>,
    /// Optional per-slot server binary override (for example ik_llama-server or bitnet-server).
    #[serde(default)]
    pub server_bin: Option<String>,
    /// Optional explicit VRAM budget slice for hybrid slots (GiB).
    #[serde(default)]
    pub vram_budget_gib: Option<f64>,
    /// Optional explicit system RAM budget slice for hybrid or NVMe working-set slots (GiB).
    #[serde(default)]
    pub ram_budget_gib: Option<f64>,
    /// Optional named `storage_pools` entry bound to this slot.
    #[serde(default)]
    pub storage_pool: Option<String>,
    /// Keep the model loaded in this slot even when idle (never reaped).
    #[serde(default)]
    pub keep_warm: bool,
    /// Per-slot idle unload timeout in seconds; 0 or absent uses the
    /// gateway-level idle_timeout_s.
    #[serde(default)]
    pub idle_timeout_s: Option<u64>,
    /// Participating node names for Mode B cross-node sharding (e.g. ["local", "worker-a"]).
    #[serde(default)]
    pub shard_nodes: Vec<String>,
    /// Allow CPU RAM shard allocations on GPU nodes (default false: GPU VRAM only unless CPU-only node).
    #[serde(default)]
    pub allow_cpu_shards: bool,
}

impl SlotConfig {
    pub fn is_sharded(&self) -> bool {
        let nodes = crate::shared_types::normalize_shard_nodes(&self.shard_nodes);
        nodes.len() >= 2 || nodes.iter().any(|n| n != "local")
    }
}

impl Default for SlotConfig {
    fn default() -> Self {
        Self {
            name: "local-gpu".to_string(),
            uuid: None,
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
            execution_mode: None,
            runtime: None,
            server_bin: None,
            vram_budget_gib: None,
            ram_budget_gib: None,
            storage_pool: None,
            keep_warm: false,
            idle_timeout_s: None,
            shard_nodes: Vec::new(),
            allow_cpu_shards: false,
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

fn deserialize_f64_or_null<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<f64>::deserialize(deserializer)?
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0))
}

/// One entry in "models". Extra fields are ignored. `raw` keeps the full
/// on-disk value so /admin/reload can detect changes via whole-value diff.
#[derive(Debug, Clone, Deserialize)]
pub struct ModelSpec {
    /// Model repo id or local GGUF/model path.
    #[serde(default)]
    pub source: Option<String>,
    /// Backend base URL for the "static" runtime or per-model external
    /// OpenAI-compatible server passthrough under native runtimes (for example
    /// Ollama, LM Studio, KTransformers, or an AirLLM HTTP wrapper).
    #[serde(default)]
    pub url: Option<String>,
    /// Allow non-loopback plaintext http:// when routing this model via `url`
    /// under a native runtime (loopback http and https are always allowed).
    #[serde(default)]
    pub allow_plaintext: bool,
    /// Opt this model into disk-backed streaming (for example llama.cpp mmap
    /// from NVMe SSD), bypassing strict RAM/VRAM slot-fit ceilings.
    #[serde(default)]
    pub allow_disk_offload: bool,
    /// Backend-reported model name; replaces "model" in the forwarded body.
    #[serde(default)]
    pub api_model: Option<String>,
    /// Estimated total memory; a model only fits a slot at least this large.
    #[serde(default, deserialize_with = "deserialize_f64_or_null")]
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
    /// Optional hierarchical capability facets (e.g. `["code/systems/rust", "spatial-3d/scene/openusd"]`).
    #[serde(default)]
    pub facets: Vec<String>,
    /// Optional supported modalities and protocols (e.g. `["text", "image_in", "tool_calling"]`).
    #[serde(default)]
    pub modalities: Vec<String>,
    /// Optional upstream base model identifier harvested from Hugging Face or GGUF metadata.
    #[serde(default)]
    pub base_model: Option<String>,
    /// Optional local base model name when this entry is a specialist LoRA or fine-tune adapter.
    #[serde(default)]
    pub adapter_of: Option<String>,
    /// Optional LoRA adapter scale factor (`--lora-scaled <path> <scale>`, e.g. `0.85`).
    #[serde(default)]
    pub lora_scale: Option<f64>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub params_b: Option<f64>,
    #[serde(default)]
    pub active_params_b: Option<f64>,
    #[serde(default)]
    pub pick: Option<String>,
    /// Target device for this model: 'any' (default), 'gpu', 'hybrid', 'cpu', or 'nvme'.
    #[serde(default = "default_model_device")]
    pub device: String,
    /// Explicit 4-tier execution mode ('auto' default, 'gpu', 'hybrid', 'cpu', 'nvme').
    #[serde(default)]
    pub execution_mode: ExecutionMode,
    /// Optional per-model runtime override ('llamacpp', 'ik_llamacpp', 'bitnet', 'ktransformers', 'airllm', 'vllm').
    #[serde(default)]
    pub runtime: Option<String>,
    /// Optional per-model server binary path override.
    #[serde(default)]
    pub server_bin: Option<String>,
    /// Split VRAM requirement (GiB) for hybrid GPU+RAM or GPU-assisted NVMe modes.
    #[serde(default)]
    pub vram_need_gib: Option<f64>,
    /// Split system RAM requirement or active working-set (GiB) for hybrid, CPU, or NVMe modes.
    #[serde(default)]
    pub ram_need_gib: Option<f64>,
    /// Optional named `storage_pools` entry for NVMe or isolated model files.
    #[serde(default)]
    pub storage_pool: Option<String>,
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
    /// Optional inline per-model inference parameter profile override.
    #[serde(default)]
    pub profile: Option<crate::shared_types::ModelProfileSpec>,
    /// The complete raw entry, kept for change detection on reload.
    #[serde(skip)]
    pub raw: Value,
}

impl Default for ModelSpec {
    fn default() -> Self {
        Self {
            source: None,
            url: None,
            allow_plaintext: false,
            allow_disk_offload: false,
            api_model: None,
            memory_gib: 0.0,
            size_gib: None,
            context: None,
            preset: BTreeMap::new(),
            args: Vec::new(),
            roles: Vec::new(),
            tags: Vec::new(),
            capabilities: Vec::new(),
            facets: Vec::new(),
            modalities: Vec::new(),
            base_model: None,
            adapter_of: None,
            lora_scale: None,
            tier: None,
            params_b: None,
            active_params_b: None,
            pick: None,
            device: default_model_device(),
            execution_mode: ExecutionMode::Auto,
            runtime: None,
            server_bin: None,
            vram_need_gib: None,
            ram_need_gib: None,
            storage_pool: None,
            tensor_parallel_size: None,
            pipeline_parallel_size: None,
            distributed_executor_backend: None,
            distributed: None,
            load_delay_ms: None,
            fail_load: false,
            pin: None,
            max_replicas: default_one(),
            replica_policy: default_replica_policy(),
            profile: None,
            raw: Value::Null,
        }
    }
}

impl ModelSpec {
    /// Trimmed external OpenAI-compatible base URL when configured.
    pub fn external_url(&self) -> Option<&str> {
        self.url.as_deref().map(str::trim).filter(|u| !u.is_empty())
    }

    /// True when this model routes to an externally managed OpenAI-compatible
    /// server instead of spawning or managing a local slot process.
    pub fn has_external_url(&self) -> bool {
        self.external_url().is_some()
    }

    /// Effective 4-tier execution mode combining explicit `execution_mode`,
    /// legacy `allow_disk_offload`, and `device`.
    pub fn effective_execution_mode(&self) -> ExecutionMode {
        match self.execution_mode {
            ExecutionMode::Auto => {
                if self.allow_disk_offload || self.device.eq_ignore_ascii_case("nvme") {
                    ExecutionMode::Nvme
                } else if self.device.eq_ignore_ascii_case("hybrid") {
                    ExecutionMode::Hybrid
                } else if self.device.eq_ignore_ascii_case("cpu") {
                    ExecutionMode::Cpu
                } else if self.device.eq_ignore_ascii_case("gpu") {
                    ExecutionMode::Gpu
                } else {
                    ExecutionMode::Auto
                }
            }
            explicit => explicit,
        }
    }

    /// True when strict slot RAM/VRAM capacity gates are bypassed for this
    /// model (opted into NVMe/disk streaming via `allow_disk_offload` or
    /// `execution_mode = "nvme"`, or routed to an external OpenAI server via
    /// `url` under a non-`static` native runtime).
    pub fn bypasses_mem_cap(&self, runtime: &str) -> bool {
        self.allow_disk_offload
            || self.effective_execution_mode() == ExecutionMode::Nvme
            || (runtime != "static" && self.has_external_url())
    }
}

/// Raw on-disk shape before normalization.
#[derive(Debug, Deserialize)]
struct RawConfig {
    #[serde(default)]
    #[allow(dead_code)]
    schema_version: Option<u32>,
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
    tools: Value,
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
    pools: BTreeMap<String, crate::shared_types::PoolConfig>,
    #[serde(default)]
    discovery: Option<DiscoveryConfig>,
    #[serde(default)]
    webhooks: Vec<WebhookConfig>,
    #[serde(default)]
    resources: Value,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    model_profiles: BTreeMap<String, crate::shared_types::ModelProfileSpec>,
    #[serde(default)]
    profile_posture: Option<String>,
    #[serde(default)]
    preferences: Value,
    #[serde(default)]
    bench: Option<BenchConfig>,
    #[serde(default)]
    router: Option<Value>,
    #[serde(default)]
    storage: Option<Value>,
    #[serde(default)]
    storage_pools: BTreeMap<String, StoragePoolConfig>,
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
        let raw_schema_version = crate::schema::validate_config_schema_version(&value)
            .map_err(|e| format!("invalid config {}: {}", path.display(), e))?;
        let raw: RawConfig = serde_value_from(&value)
            .map_err(|e| format!("invalid config {}: {}", path.display(), e))?;
        Self::from_raw(raw, raw_schema_version, Some(path.to_path_buf()))
            .map_err(|e| format!("invalid config {}: {}", path.display(), e))
    }

    /// Parse and normalize a config from an in-memory JSON value.
    pub fn from_value(value: &Value) -> Result<Self, String> {
        let raw_schema_version = crate::schema::validate_config_schema_version(value)
            .map_err(|e| format!("invalid config: {e}"))?;
        let raw: RawConfig = serde_value_from(value).map_err(|e| format!("invalid config: {e}"))?;
        Self::from_raw(raw, raw_schema_version, None).map_err(|e| format!("invalid config: {e}"))
    }

    fn from_raw(
        raw: RawConfig,
        raw_schema_version: u32,
        source_path: Option<std::path::PathBuf>,
    ) -> Result<Self, String> {
        let gateway = raw.gateway.unwrap_or_default();
        gateway.load_balancing.validate()?;
        let router = normalize_router_config(raw.router.as_ref(), gateway.router.as_ref());
        let storage = normalize_storage_config(raw.storage.as_ref());
        let dashboard = raw.dashboard.unwrap_or_default();
        let discovery = raw.discovery.unwrap_or_default();
        let slots = raw.slots.unwrap_or_default();
        let mut models = normalize_models(raw.models.as_ref());
        crate::config_normalize::synthesize_tool_media_models(&mut models, &raw.tools);
        crate::shared_types::validate_pools(&models, &raw.pools)?;
        let mut cfg = Self {
            schema_version: crate::schema::CONFIG_SCHEMA_VERSION,
            raw_schema_version,
            runtime: raw.runtime,
            host: raw.host,
            backend_port: raw.backend_port,
            gateway,
            dashboard,
            slots,
            models,
            pools: raw.pools,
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
            model_profiles: raw.model_profiles,
            profile_posture: raw.profile_posture.or_else(|| {
                raw.preferences
                    .get("profile_posture")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }),
            bench: raw.bench.unwrap_or_default(),
            router,
            storage,
            storage_pools: raw.storage_pools,
            source_path,
        };
        crate::slot_identity::validate_and_populate_identities(&mut cfg)?;
        Ok(cfg)
    }

    /// Stable UUID of the local gateway coordinator host.
    pub fn host_uuid(&self) -> String {
        self.gateway
            .uuid
            .clone()
            .unwrap_or_else(|| crate::slot_identity::deterministic_uuid("host", "local"))
    }

    /// Stable UUID of a named node (`"local"` or a configured remote worker).
    pub fn node_uuid(&self, node_name: &str) -> String {
        if node_name.is_empty() || node_name == "local" {
            return self.host_uuid();
        }
        self.nodes
            .get(node_name)
            .and_then(|n| n.uuid.clone())
            .unwrap_or_else(|| crate::slot_identity::deterministic_uuid("node", node_name))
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

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
