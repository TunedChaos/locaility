// gateway/src/config_normalize.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Model-map normalization helpers split out of config.rs (issue #53 kept the
//! file under the 750-line cap). "models" may be a map {name: {...}} or a
//! list of {name, ...}; both shapes normalize to a map keyed by name.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::config::ModelSpec;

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
