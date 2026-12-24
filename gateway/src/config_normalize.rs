// gateway/src/config_normalize.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Model-map normalization helpers split out of config.rs (issue #53 kept the
//! file under the 750-line cap). "models" may be a map {name: {...}} or a
//! list of {name, ...}; both shapes normalize to a map keyed by name.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::config::ModelSpec;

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
            .unwrap_or(crate::live::DEFAULT_MAX_LINES)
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
                    if !matches!(model.device.as_str(), "any" | "cpu" | "gpu") {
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
                    if !matches!(model.device.as_str(), "any" | "cpu" | "gpu") {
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
