// crates/locaility-core/src/config/shared_types.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure configuration and model-profile data types shared across `locaility-core`,
//! `locaility-domain`, `locaility-server`, and `locaility-cli`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{Config, ModelSpec};

pub const DEFAULT_LIVE_MAX_LINES: usize = 200;
pub const DEFAULT_NODE_PORT: u16 = 18766;

/// Current UNIX epoch timestamp in fractional seconds.
pub fn epoch_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Resolve dry-run posture from a control/hook JSON payload (`dry_run` overrides
/// `!apply`, defaulting fail-closed to `true`).
pub fn resolve_dry_run(body: &Value) -> bool {
    if let Some(d) = body.get("dry_run").and_then(Value::as_bool) {
        return d;
    }
    if let Some(a) = body.get("apply").and_then(Value::as_bool) {
        return !a;
    }
    true
}

/// Configured routing tags for `node` (`&[]` when unknown or `"local"`).
pub fn node_tags<'a>(cfg: &'a Config, node: &str) -> &'a [String] {
    match cfg.nodes.get(node) {
        Some(n) => n.tags.as_slice(),
        None => &[],
    }
}

/// True when a slot satisfies a model's optional `pin` rule: exact slot name,
/// `"node:<name>"`, `"device:cpu"`/`"device:gpu"`, or `"tag:<tag>"` against
/// either `extra_tags` (from a live snapshot) or `cfg.nodes[node].tags`.
pub fn pin_matches_slot(
    cfg: &Config,
    slot_name: &str,
    slot_node: &str,
    slot_device: &str,
    extra_tags: &[String],
    spec: Option<&ModelSpec>,
) -> bool {
    let Some(pin) = spec.and_then(|m| m.pin.as_ref()) else {
        return true;
    };
    let pins: Vec<&str> = match pin {
        Value::String(s) if !s.is_empty() => vec![s.as_str()],
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .collect(),
        _ => return true,
    };
    if pins.is_empty() {
        return true;
    }
    let norm_node = if slot_node.is_empty() {
        "local"
    } else {
        slot_node
    };
    let node_pin = format!("node:{norm_node}");
    let node_uuid = cfg.node_uuid(norm_node);
    let slot_uuid = cfg
        .slots
        .iter()
        .find(|s| s.name == slot_name)
        .and_then(|s| s.uuid.as_deref());
    let tags = if !extra_tags.is_empty() {
        extra_tags
    } else {
        node_tags(cfg, norm_node)
    };
    pins.iter().any(|&p| {
        p == slot_name
            || slot_uuid.is_some_and(|u| crate::slot_identity::matches_entity_ref(slot_name, u, p))
            || p == node_pin.as_str()
            || p.strip_prefix("node:").is_some_and(|np| {
                crate::slot_identity::matches_entity_ref(norm_node, &node_uuid, np)
            })
            || crate::device::pin_targets_device(p, slot_device)
            || p.strip_prefix("tag:")
                .is_some_and(|tag| tags.iter().any(|t| t == tag))
    })
}

/// Validate a shard worker URL for the HTTP/1.1 Upgrade RPC tunnel.
pub fn validate_rpc_tunnel_node_url(url: &str, allow_plaintext: bool) -> Result<(), String> {
    if url.trim().to_ascii_lowercase().starts_with("https://") {
        return Err(format!(
            "shard node url '{url}' uses https:// reverse-proxying; Mode B RPC tunnels upgrade \
             direct LAN/WireGuard/Tailscale http:// connections (with allow_plaintext=true) and \
             encrypt all frames in-band with ChaCha20-Poly1305 AEAD"
        ));
    }
    crate::node_transport::validate_node_transport_url(url, allow_plaintext)
}

/// Normalize and deduplicate participating node names for a Mode B sharded slot.
pub fn normalize_shard_nodes(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in raw {
        let t = entry.trim();
        if t.is_empty() {
            continue;
        }
        let norm = if t.eq_ignore_ascii_case("local") {
            "local".to_string()
        } else {
            t.to_string()
        };
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Small,
    Medium,
    Large,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Small => "small",
            Tier::Medium => "medium",
            Tier::Large => "large",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "small" | "s" | "fast" | "tiny" | "mini" => Some(Tier::Small),
            "medium" | "m" | "mid" => Some(Tier::Medium),
            "large" | "l" | "big" | "heavy" => Some(Tier::Large),
            _ => None,
        }
    }
}

/// Routing strategy for a virtual model pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolStrategy {
    #[default]
    QualityFirst,
    Fastest,
    Weighted,
}

impl PoolStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            PoolStrategy::QualityFirst => "quality_first",
            PoolStrategy::Fastest => "fastest",
            PoolStrategy::Weighted => "weighted",
        }
    }
}

/// Top-level `pools.<name>` config entry (additive, schema v1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PoolConfig {
    pub models: Vec<String>,
    pub strategy: PoolStrategy,
    pub overflow_wait_ms: u64,
    pub advertise_in_models: bool,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            models: Vec::new(),
            strategy: PoolStrategy::QualityFirst,
            overflow_wait_ms: 5000,
            advertise_in_models: true,
        }
    }
}

/// Validate all configured pools at startup and `/admin/reload`.
pub fn validate_pools(
    models: &BTreeMap<String, ModelSpec>,
    pools: &BTreeMap<String, PoolConfig>,
) -> Result<(), String> {
    let mut errors = Vec::new();
    for (name, pool) in pools {
        if name.trim().is_empty() {
            errors.push("pool name cannot be empty".to_string());
            continue;
        }
        if models.contains_key(name) {
            errors.push(format!("pool '{name}' collides with a configured model"));
        }
        if pool.models.is_empty() {
            errors.push(format!("pool '{name}' has an empty models list"));
        }
        for member in &pool.models {
            if !models.contains_key(member) {
                errors.push(format!("pool '{name}' references unknown model '{member}'"));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// Configuration for `gateway.load_balancing` (additive, schema v1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LoadBalancingConfig {
    pub mode: String,
    pub ewma_alpha: f64,
    pub min_samples: u64,
    pub prefix_affinity: bool,
    pub prefix_bytes: usize,
    pub affinity_ttl_s: u64,
    pub affinity_max_entries: usize,
    pub affinity_max_wait_ms: u64,
    pub scale_out_load_factor: f64,
    pub scale_out_queue_depth: u32,
}

impl Default for LoadBalancingConfig {
    fn default() -> Self {
        Self {
            mode: "adaptive".to_string(),
            ewma_alpha: 0.25,
            min_samples: 3,
            prefix_affinity: true,
            prefix_bytes: 2048,
            affinity_ttl_s: 600,
            affinity_max_entries: 512,
            affinity_max_wait_ms: 1500,
            scale_out_load_factor: 1.0,
            scale_out_queue_depth: 2,
        }
    }
}

impl LoadBalancingConfig {
    pub fn is_adaptive(&self) -> bool {
        self.mode == "adaptive"
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.mode != "adaptive" && self.mode != "weighted" {
            return Err(format!(
                "gateway.load_balancing.mode must be 'adaptive' or 'weighted', got '{}'",
                self.mode
            ));
        }
        if !self.ewma_alpha.is_finite() || self.ewma_alpha <= 0.0 || self.ewma_alpha > 1.0 {
            return Err(format!(
                "gateway.load_balancing.ewma_alpha must be in (0.0, 1.0], got {}",
                self.ewma_alpha
            ));
        }
        if !self.scale_out_load_factor.is_finite() || self.scale_out_load_factor < 0.0 {
            return Err(format!(
                "gateway.load_balancing.scale_out_load_factor must be >= 0.0, got {}",
                self.scale_out_load_factor
            ));
        }
        Ok(())
    }
}

/// Gateway configuration block (`gateway.loop_guard` in `config.json`).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct LoopGuardConfig {
    /// Enable automatic mid-stream loop, reasoning-starvation, and stall detection.
    pub enabled: bool,
    /// Minimum generated tokens before repetition checks activate.
    pub min_tokens_before_check: u64,
    /// Consecutive periodic block repeats inside reasoning text that trigger abort.
    pub reasoning_repeat_threshold: usize,
    /// Consecutive periodic block repeats inside answer content or tool calls that trigger abort.
    pub content_repeat_threshold: usize,
    /// Minimum normalized character length of a repeating phrase/block.
    pub min_pattern_chars: usize,
    /// Maximum normalized character length inspected for periodic suffix loops.
    pub max_pattern_chars: usize,
    /// Fraction of `max_tokens` (`0.5..=0.99`) that reasoning may consume with zero answer tokens.
    pub reasoning_starvation_ratio: f64,
    /// Minimum `max_tokens` budget required before reasoning-starvation checks apply.
    pub reasoning_starvation_min_budget: u32,
    /// Maximum seconds between tokens once the first token has arrived (`<= 0` disables).
    pub post_ttft_stall_timeout_s: f64,
}

impl Default for LoopGuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_tokens_before_check: 128,
            reasoning_repeat_threshold: 4,
            content_repeat_threshold: 6,
            min_pattern_chars: 24,
            max_pattern_chars: 512,
            reasoning_starvation_ratio: 0.85,
            reasoning_starvation_min_budget: 1024,
            post_ttft_stall_timeout_s: 120.0,
        }
    }
}

/// User optimization posture controlling cost vs. quality defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfilePosture {
    Fast,
    Eco,
    #[default]
    Balanced,
    Quality,
}

impl ProfilePosture {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fast" | "speed" | "fastest" => Some(Self::Fast),
            "eco" | "budget" => Some(Self::Eco),
            "balanced" | "default" => Some(Self::Balanced),
            "quality" | "max" | "accuracy" => Some(Self::Quality),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Eco => "eco",
            Self::Balanced => "balanced",
            Self::Quality => "quality",
        }
    }
}

/// How resolved profile parameters interact with client-supplied fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfilePolicy {
    #[default]
    FillMissing,
    Clamp,
    Enforce,
}

impl ProfilePolicy {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fill_missing" | "fill-missing" | "defaults" => Some(Self::FillMissing),
            "clamp" | "guardrails" => Some(Self::Clamp),
            "enforce" | "force" => Some(Self::Enforce),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::FillMissing => "fill_missing",
            Self::Clamp => "clamp",
            Self::Enforce => "enforce",
        }
    }
}

/// Request-time inference parameter values. `None` means unspecified at this layer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParamValues {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_body: BTreeMap<String, Value>,
}

impl ParamValues {
    pub fn is_empty(&self) -> bool {
        self.max_tokens.is_none()
            && self.temperature.is_none()
            && self.top_p.is_none()
            && self.reasoning_effort.is_none()
            && self.max_rounds.is_none()
            && self.presence_penalty.is_none()
            && self.frequency_penalty.is_none()
            && self.extra_body.is_empty()
    }

    pub fn merge_from(
        &mut self,
        other: &ParamValues,
        source: &str,
        provenance: &mut BTreeMap<String, String>,
    ) {
        if let Some(v) = other.max_tokens {
            self.max_tokens = Some(v);
            provenance.insert("max_tokens".to_string(), source.to_string());
        }
        if let Some(v) = other.temperature {
            self.temperature = Some(v);
            provenance.insert("temperature".to_string(), source.to_string());
        }
        if let Some(v) = other.top_p {
            self.top_p = Some(v);
            provenance.insert("top_p".to_string(), source.to_string());
        }
        if let Some(ref v) = other.reasoning_effort {
            if !v.trim().is_empty() {
                self.reasoning_effort = Some(v.trim().to_ascii_lowercase());
                provenance.insert("reasoning_effort".to_string(), source.to_string());
            }
        }
        if let Some(v) = other.max_rounds.filter(|&n| n > 0) {
            self.max_rounds = Some(v);
            provenance.insert("max_rounds".to_string(), source.to_string());
        }
        if let Some(v) = other.presence_penalty {
            self.presence_penalty = Some(v);
            provenance.insert("presence_penalty".to_string(), source.to_string());
        }
        if let Some(v) = other.frequency_penalty {
            self.frequency_penalty = Some(v);
            provenance.insert("frequency_penalty".to_string(), source.to_string());
        }
        for (k, v) in &other.extra_body {
            self.extra_body.insert(k.clone(), v.clone());
            provenance.insert(format!("extra_body.{k}"), source.to_string());
        }
    }
}

/// Optional numeric guardrail bounds enforced when policy is `clamp` or `enforce`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParamBounds {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens_min: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens_max: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens_floor_above: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p_max: Option<f64>,
}

impl ParamBounds {
    pub fn merge_from(&mut self, other: &ParamBounds) {
        if other.max_tokens_min.is_some() {
            self.max_tokens_min = other.max_tokens_min;
        }
        if other.max_tokens_max.is_some() {
            self.max_tokens_max = other.max_tokens_max;
        }
        if other.max_tokens_floor_above.is_some() {
            self.max_tokens_floor_above = other.max_tokens_floor_above;
        }
        if other.temperature_min.is_some() {
            self.temperature_min = other.temperature_min;
        }
        if other.temperature_max.is_some() {
            self.temperature_max = other.temperature_max;
        }
        if other.top_p_min.is_some() {
            self.top_p_min = other.top_p_min;
        }
        if other.top_p_max.is_some() {
            self.top_p_max = other.top_p_max;
        }
    }
}

/// Per-model cloud token pricing (USD per 1M tokens) for ROI accounting.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelPricing {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_usd_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_usd_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_input_usd_per_1m: Option<f64>,
}

impl ModelPricing {
    pub fn merge_from(&mut self, other: &ModelPricing) {
        if other.input_usd_per_1m.is_some() {
            self.input_usd_per_1m = other.input_usd_per_1m;
        }
        if other.output_usd_per_1m.is_some() {
            self.output_usd_per_1m = other.output_usd_per_1m;
        }
        if other.cached_input_usd_per_1m.is_some() {
            self.cached_input_usd_per_1m = other.cached_input_usd_per_1m;
        }
    }

    pub fn resolved_rates(&self, fallback_in: f64, fallback_out: f64) -> (f64, f64, f64) {
        let in_rate = self
            .input_usd_per_1m
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(fallback_in);
        let out_rate = self
            .output_usd_per_1m
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(fallback_out);
        let cached_rate = self
            .cached_input_usd_per_1m
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(in_rate * 0.1);
        (in_rate, out_rate, cached_rate)
    }
}

/// Architecture and tier hints from a model family profile (`execution_hints`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExecutionHints {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub architecture: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_params_b: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_params_b: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recommended_modes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moe_expert_tensor_pattern: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub preferred_cpu_quants: Vec<String>,
}

/// One profile entry in `rules/model_profiles.json` or user `config.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelProfileSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_model: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<ProfilePolicy>,
    #[serde(skip_serializing_if = "ParamValues::is_empty")]
    pub defaults: ParamValues,
    #[serde(flatten)]
    pub flat: ParamValues,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<ParamBounds>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub by_task: BTreeMap<String, ParamValues>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub by_posture: BTreeMap<String, ParamValues>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub avoid_tasks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_hints: Option<ExecutionHints>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub facets: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modalities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub licensing: Option<crate::licensing::ModelLicensing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness_hints: Option<crate::licensing::ModelHarnessHints>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Final resolved profile for one `(model, task, posture)` query.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResolvedProfile {
    pub model: String,
    pub matched_pattern: Option<String>,
    pub match_kind: Option<String>,
    pub family: Option<String>,
    pub kind: Option<String>,
    pub provider: Option<String>,
    pub thinking_model: bool,
    pub posture: ProfilePosture,
    pub policy: ProfilePolicy,
    pub task: Option<String>,
    pub params: ParamValues,
    pub bounds: ParamBounds,
    pub pricing: ModelPricing,
    pub avoid_tasks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub licensing: Option<crate::licensing::ModelLicensing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness_hints: Option<crate::licensing::ModelHarnessHints>,
    pub notes: Option<String>,
    pub sources: BTreeMap<String, String>,
}

impl ResolvedProfile {
    pub fn effective_max_rounds(&self, global_cap: i64) -> i64 {
        self.params
            .max_rounds
            .filter(|&n| n > 0)
            .unwrap_or_else(|| global_cap.max(1))
    }
}

/// Compact profile hint attached to `strategy::PlanStep` and `locaility_plan`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfilePlanHint {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_pattern: Option<String>,
    pub posture: String,
    pub policy: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub max_rounds: i64,
    pub thinking_model: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub avoid_tasks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

pub const DEFAULT_LAN_PORT: u16 = 18769;

/// The "gateway.lan" block (issue #168): opt-in authenticated encrypted LAN
/// listener and mDNS coordinator advertisement.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct LanGatewayConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub advertise: bool,
    pub display_name: Option<String>,
    pub advertise_host: Option<String>,
    pub interfaces: Vec<String>,
    pub allowed_cidrs: Vec<String>,
}

impl Default for LanGatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: "0.0.0.0".to_string(),
            port: DEFAULT_LAN_PORT,
            advertise: false,
            display_name: None,
            advertise_host: None,
            interfaces: Vec::new(),
            allowed_cidrs: Vec::new(),
        }
    }
}
