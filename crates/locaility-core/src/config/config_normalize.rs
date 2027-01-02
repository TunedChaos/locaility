// crates/locaility-core/src/config/config_normalize.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Model-map normalization helpers split out of config.rs (issue #53 kept the
//! file under the 750-line cap). "models" may be a map {name: {...}} or a
//! list of {name, ...}; both shapes normalize to a map keyed by name.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::config::{
    CostProfile, DiscoveryTrustConfig, ModelSpec, ProxyCloudBypassAction, RequestUrgency,
    RouterConfig, StorageConfig,
};

/// The "dashboard" block (issue #17): presentation-only settings for
/// /dashboard. All fields have defaults.
#[derive(Debug, Clone, Default, serde::Deserialize)]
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
            .unwrap_or(crate::shared_types::DEFAULT_LIVE_MAX_LINES)
            .clamp(20, 20_000)
    }
}

/// Normalize the raw "models" value into a map. Entries without a usable name
/// or with an unsupported device are dropped, matching the reference behavior.
pub(crate) fn normalize_models(models: Option<&Value>) -> BTreeMap<String, ModelSpec> {
    let mut out = BTreeMap::new();
    let Some(value) = models else { return out };
    match value {
        Value::Object(map) => {
            for (name, spec) in map {
                if let Ok(mut model) = serde_value_from::<ModelSpec>(spec) {
                    model.device = model.device.trim().to_ascii_lowercase();
                    if model.device.is_empty() {
                        model.device = "any".to_string();
                    }
                    if !matches!(
                        model.device.as_str(),
                        "any" | "cpu" | "gpu" | "hybrid" | "nvme"
                    ) {
                        continue;
                    }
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
                    model.device = model.device.trim().to_ascii_lowercase();
                    if model.device.is_empty() {
                        model.device = "any".to_string();
                    }
                    if !matches!(
                        model.device.as_str(),
                        "any" | "cpu" | "gpu" | "hybrid" | "nvme"
                    ) {
                        continue;
                    }
                    model.raw = item.clone();
                    out.insert(name.to_string(), model);
                }
            }
        }
        _ => {}
    }
    out
}

/// Auto-project `config.json["tools"]` entries for `"3d"` and `"video-generation"`
/// into `models` (`runtime = "tool_venv"`) without overriding user-defined `models`.
pub(crate) fn synthesize_tool_media_models(
    models: &mut BTreeMap<String, ModelSpec>,
    tools_val: &Value,
) {
    let Some(tools_map) = tools_val.as_object() else {
        return;
    };
    for (name, entry) in tools_map {
        if name.trim().is_empty() || models.contains_key(name) {
            continue;
        }
        let Some(caps) = entry.get("capabilities").and_then(Value::as_array) else {
            continue;
        };
        let is_3d = caps.iter().filter_map(Value::as_str).any(|c| c == "3d");
        let is_video = !is_3d
            && caps
                .iter()
                .filter_map(Value::as_str)
                .any(|c| c == "video-generation");
        if !is_3d && !is_video {
            continue;
        }
        let cap_str = if is_3d { "3d" } else { "video-generation" };
        let size_gib = entry
            .get("size_gib")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(if is_3d { 3.5 } else { 4.0 });
        let memory_gib = entry
            .get("memory_gib")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or_else(|| {
                let est = if is_3d {
                    (size_gib * 1.6).clamp(4.0, 16.0)
                } else {
                    (size_gib * 2.0).clamp(6.0, 18.0)
                };
                (est * 100.0).round() / 100.0
            });
        let mut preset = BTreeMap::new();
        preset.insert(
            "tool_capability".to_string(),
            Value::String(cap_str.to_string()),
        );
        for key in ["venv", "run", "pytorch_backend"] {
            if let Some(v) = entry.get(key).and_then(Value::as_str) {
                preset.insert(key.to_string(), Value::String(v.to_string()));
            }
        }
        let spec = ModelSpec {
            source: entry
                .get("model_repo")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            runtime: Some(crate::runtime::tool_media::RT_TOOL_VENV.to_string()),
            size_gib: Some(size_gib),
            memory_gib,
            device: "any".to_string(),
            roles: vec![cap_str.to_string()],
            capabilities: vec![cap_str.to_string()],
            modalities: vec![if is_3d {
                "mesh_3d_out".to_string()
            } else {
                "video_out".to_string()
            }],
            facets: vec![if is_3d {
                "spatial-3d/mesh/generation".to_string()
            } else {
                "video/generative/clip".to_string()
            }],
            preset,
            raw: entry.clone(),
            ..ModelSpec::default()
        };
        models.insert(name.clone(), spec);
    }
}

/// Convert a serde_json::Value into T via an intermediate serde round-trip.
pub(crate) fn serde_value_from<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, String> {
    serde_json::from_value(value.clone()).map_err(|e| e.to_string())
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

fn clamp_finite(val: Option<f64>, default: f64, min: f64, max: f64) -> f64 {
    match val {
        Some(v) if v.is_finite() => v.clamp(min, max),
        _ => default,
    }
}

fn apply_router_overlay(out: &mut RouterConfig, raw: &Value) {
    let Some(obj) = raw.as_object() else {
        return;
    };
    if let Some(b) = obj.get("enabled").and_then(Value::as_bool) {
        out.enabled = b;
    }
    if let Some(mode) = obj.get("mode").and_then(Value::as_str) {
        if matches!(
            mode.trim().to_ascii_lowercase().as_str(),
            "legacy" | "deterministic" | "benchmark" | "off"
        ) {
            out.enabled = false;
        }
    }
    if let Some(cp) = obj
        .get("cost_profile")
        .and_then(Value::as_str)
        .and_then(CostProfile::parse)
    {
        out.cost_profile = cp;
    }
    if let Some(urg) = obj
        .get("default_urgency")
        .and_then(Value::as_str)
        .and_then(RequestUrgency::parse)
    {
        out.default_urgency = urg;
    }
    out.interactive_max_latency_s = clamp_finite(
        obj.get("interactive_max_latency_s").and_then(Value::as_f64),
        out.interactive_max_latency_s,
        0.0,
        3_600.0,
    );
    out.prior_strength = clamp_finite(
        obj.get("prior_strength").and_then(Value::as_f64),
        out.prior_strength,
        1.0,
        50.0,
    );
    out.max_effective_samples = clamp_finite(
        obj.get("max_effective_samples").and_then(Value::as_f64),
        out.max_effective_samples,
        10.0,
        10_000.0,
    );
    out.ewma_alpha = clamp_finite(
        obj.get("ewma_alpha").and_then(Value::as_f64),
        out.ewma_alpha,
        0.01,
        1.0,
    );
    out.min_mature_samples = clamp_finite(
        obj.get("min_mature_samples").and_then(Value::as_f64),
        out.min_mature_samples,
        5.0,
        100.0,
    );
    if let Some(n) = obj.get("min_bypass_samples").and_then(Value::as_u64) {
        out.min_bypass_samples = n.clamp(1, 1_000);
    }
    if let Some(b) = obj.get("cloud_bypass_enabled").and_then(Value::as_bool) {
        out.cloud_bypass_enabled = b;
    }
    if let Some(act) = obj
        .get("proxy_cloud_bypass_action")
        .and_then(Value::as_str)
        .and_then(ProxyCloudBypassAction::parse)
    {
        out.proxy_cloud_bypass_action = act;
    }
    if let Some(tier_s) = obj.get("exploration_max_tier").and_then(Value::as_str) {
        if let Some(parsed) = crate::shared_types::Tier::parse(tier_s) {
            out.exploration_max_tier = parsed.as_str().to_string();
        }
    }
    out.exploration_budget_ratio = clamp_finite(
        obj.get("exploration_budget_ratio").and_then(Value::as_f64),
        out.exploration_budget_ratio,
        0.0,
        0.50,
    );
    out.default_kwh_usd = clamp_finite(
        obj.get("default_kwh_usd").and_then(Value::as_f64),
        out.default_kwh_usd,
        0.0,
        5.0,
    );
    if let Some(b) = obj.get("allow_verified_downtier").and_then(Value::as_bool) {
        out.allow_verified_downtier = b;
    }
    out.max_downtier_quality_drop = clamp_finite(
        obj.get("max_downtier_quality_drop").and_then(Value::as_f64),
        out.max_downtier_quality_drop,
        0.0,
        0.25,
    );
    if let Some(b) = obj
        .get("prefer_minimal_sufficient")
        .and_then(Value::as_bool)
    {
        out.prefer_minimal_sufficient = b;
    }
    if let Some(raw_opt) = obj.get("optimization_profile") {
        if raw_opt.is_null() {
            out.optimization_profile = None;
        } else if let Some(p) = raw_opt
            .as_str()
            .and_then(crate::config::OptimizationProfile::parse)
        {
            out.optimization_profile = Some(p);
        }
    }
    if let Some(rp) = obj.get("role_profiles").and_then(Value::as_object) {
        out.role_profiles.clear();
        for (k, v) in rp {
            if let Some(p) = v
                .as_str()
                .and_then(crate::config::OptimizationProfile::parse)
            {
                out.role_profiles.insert(k.trim().to_ascii_lowercase(), p);
            }
        }
    }
    if let Some(b) = obj.get("auto_eco_on_battery").and_then(Value::as_bool) {
        out.auto_eco_on_battery = b;
    }
    if let Some(b) = obj.get("auto_step_up_on_retry").and_then(Value::as_bool) {
        out.auto_step_up_on_retry = b;
    }
    if let Some(b) = obj.get("auto_probe_idle").and_then(Value::as_bool) {
        out.auto_probe_idle = b;
    }
    if let Some(n) = obj.get("auto_probe_min_idle_s").and_then(Value::as_u64) {
        out.auto_probe_min_idle_s = n.clamp(15, 86_400);
    }
    if let Some(n) = obj.get("auto_probe_cooldown_s").and_then(Value::as_u64) {
        out.auto_probe_cooldown_s = n.clamp(30, 86_400);
    }
    if let Some(n) = obj
        .get("auto_probe_quiet_cooldown_s")
        .and_then(Value::as_u64)
    {
        out.auto_probe_quiet_cooldown_s = n.clamp(15, 86_400);
    }
    if let Some(disc) = obj.get("discovery").and_then(Value::as_object) {
        apply_discovery_trust_overlay(&mut out.discovery, disc);
    }
}

fn apply_discovery_trust_overlay(
    out: &mut DiscoveryTrustConfig,
    disc: &serde_json::Map<String, Value>,
) {
    if let Some(arr) = disc.get("trusted_hf_orgs").and_then(Value::as_array) {
        out.trusted_hf_orgs = arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
    }
    if let Some(arr) = disc.get("allowed_mirror_hosts").and_then(Value::as_array) {
        out.allowed_mirror_hosts = arr
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some(b) = disc.get("require_pinned_revision").and_then(Value::as_bool) {
        out.require_pinned_revision = b;
    }
    if let Some(b) = disc.get("inspect_gguf_templates").and_then(Value::as_bool) {
        out.inspect_gguf_templates = b;
    }
    if let Some(b) = disc
        .get("strict_stage_gguf_header")
        .and_then(Value::as_bool)
    {
        out.strict_stage_gguf_header = b;
    }
}

/// Normalize optional `gateway.router` and top-level `router` blocks (top-level wins).
pub fn normalize_router_config(
    top_router: Option<&Value>,
    gw_router: Option<&Value>,
) -> RouterConfig {
    let mut cfg = RouterConfig::default();
    if let Some(gw) = gw_router {
        apply_router_overlay(&mut cfg, gw);
    }
    if let Some(top) = top_router {
        apply_router_overlay(&mut cfg, top);
    }
    cfg
}

/// Normalize optional top-level `storage` block, clamping windows to safe bounds.
pub(crate) fn normalize_storage_config(raw: Option<&Value>) -> StorageConfig {
    let mut out = StorageConfig::default();
    let Some(obj) = raw.and_then(Value::as_object) else {
        return out;
    };
    if let Some(h) = obj.get("raw_retention_hours").and_then(Value::as_u64) {
        out.raw_retention_hours = (h as u32).clamp(1, 720);
    }
    if let Some(d) = obj.get("rollup_5m_days").and_then(Value::as_u64) {
        out.rollup_5m_days = (d as u32).clamp(1, 365);
    }
    let min_rollup_days = out.raw_retention_hours.div_ceil(24).max(1);
    if out.rollup_5m_days < min_rollup_days {
        out.rollup_5m_days = min_rollup_days;
    }
    if let Some(d) = obj.get("retention_days").and_then(Value::as_u64) {
        out.retention_days = (d as u32).clamp(1, 3650);
    }
    if out.retention_days < out.rollup_5m_days {
        out.retention_days = out.rollup_5m_days;
    }
    if let Some(b) = obj.get("auto_compact").and_then(Value::as_bool) {
        out.auto_compact = b;
    }
    out
}
