// crates/locaility-core/src/config/config_router_types.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Router, execution-mode, optimization-profile, discovery-trust, storage-pool,
//! and retention configuration types (split out of `config_types.rs` to stay
//! comfortably below the 750-line file-size cap).

use serde::{Deserialize, Serialize};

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
