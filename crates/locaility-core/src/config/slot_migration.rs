// crates/locaility-core/src/config/slot_migration.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Automatic migration of legacy generic `slot1`..`slotN` and `<node>-slot1`
//! names to descriptive `local-*` / `worker-*` names (updating matching
//! `models.*.pin` entries), plus persisted UUID v4 backfilling on install/update.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::slot_identity::{
    generate_uuid_v4, is_valid_uuid, normalize_device_slug, priority_slot_node_cmp,
    unique_worker_slot_name,
};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MigrationSummary {
    pub renamed_slots: Vec<(String, String)>,
    pub updated_model_pins: usize,
    pub stamped_uuids: usize,
}

/// True when `name` is a legacy auto-generated default slot name (`slot1`,
/// `slot2`, ..., or `<node>-slot1`, `<node>-slot2`). Custom user-chosen slot
/// names return `false`.
pub fn is_legacy_default_slot_name(name: &str, node: Option<&str>) -> bool {
    let trimmed = name.trim();
    if is_slot_digits(trimmed) {
        return true;
    }
    if let Some(n) = node
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "local")
    {
        if let Some(rest) = trimmed.strip_prefix(n).and_then(|r| r.strip_prefix('-')) {
            if is_slot_digits(rest) {
                return true;
            }
        }
    }
    false
}

fn is_slot_digits(s: &str) -> bool {
    let Some(digits) = s.strip_prefix("slot") else {
        return false;
    };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn slot_json_device(slot: &Value, hardware_profile: &str) -> &'static str {
    if let Some(mode) = slot.get("execution_mode").and_then(Value::as_str) {
        let m = mode.trim();
        if !m.is_empty() && !m.eq_ignore_ascii_case("auto") {
            return normalize_device_slug(m);
        }
    }
    if let Some(dev) = slot.get("device").and_then(Value::as_str) {
        let d = dev.trim();
        if !d.is_empty() {
            return normalize_device_slug(d);
        }
    }
    if hardware_profile.trim().eq_ignore_ascii_case("cpu") {
        "cpu"
    } else {
        "gpu"
    }
}

fn slot_json_node(slot: &Value) -> String {
    slot.get("node")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local")
        .to_string()
}

/// Migrate legacy `slot1`..`slotN` / `<node>-slot1` names to descriptive
/// `local-*` / `worker-*` names, update matching `models.*.pin` targets,
/// backfill missing persisted v4 UUIDs on `gateway`, `nodes.*`, and `slots[]`,
/// and order `slots[]` by canonical `local-*` / `worker-*` priority.
pub fn migrate_config_identities_and_slots(
    cfg_val: &mut Value,
    hardware_profile: &str,
) -> Result<MigrationSummary, String> {
    let Some(root) = cfg_val.as_object_mut() else {
        return Ok(MigrationSummary::default());
    };
    let mut summary = MigrationSummary::default();

    // 1. Ensure gateway.uuid is stamped.
    {
        let gw = root
            .entry("gateway".to_string())
            .or_insert_with(|| json!({}));
        if let Some(gw_obj) = gw.as_object_mut() {
            let valid_existing = gw_obj
                .get("uuid")
                .and_then(Value::as_str)
                .is_some_and(is_valid_uuid);
            if !valid_existing {
                gw_obj.insert("uuid".to_string(), json!(generate_uuid_v4()?));
                summary.stamped_uuids += 1;
            }
        }
    }

    // 2. Ensure nodes.<name>.uuid is stamped for every configured remote node.
    if let Some(nodes_obj) = root.get_mut("nodes").and_then(Value::as_object_mut) {
        for (_name, node_val) in nodes_obj.iter_mut() {
            if let Some(n_obj) = node_val.as_object_mut() {
                let valid_existing = n_obj
                    .get("uuid")
                    .and_then(Value::as_str)
                    .is_some_and(is_valid_uuid);
                if !valid_existing {
                    n_obj.insert("uuid".to_string(), json!(generate_uuid_v4()?));
                    summary.stamped_uuids += 1;
                }
            }
        }
    }

    // 3. Migrate legacy slot names, stamp slot UUIDs, and sort slots[].
    let mut renames_map: HashMap<String, String> = HashMap::new();
    if let Some(slots_arr) = root.get_mut("slots").and_then(Value::as_array_mut) {
        // Reserve all non-legacy custom slot names first so we never collide with them.
        let mut taken: HashSet<String> = HashSet::new();
        let mut legacy_totals: HashMap<(String, &'static str), usize> = HashMap::new();
        for slot in slots_arr.iter() {
            let name = slot
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let node = slot_json_node(slot);
            if is_legacy_default_slot_name(&name, Some(&node)) {
                let dev = slot_json_device(slot, hardware_profile);
                *legacy_totals.entry((node, dev)).or_insert(0) += 1;
            } else if !name.is_empty() {
                taken.insert(name);
            }
        }

        let mut legacy_seen: HashMap<(String, &'static str), usize> = HashMap::new();
        for slot in slots_arr.iter_mut() {
            let Some(s_obj) = slot.as_object_mut() else {
                continue;
            };
            let old_name = s_obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let node = s_obj
                .get("node")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("local")
                .to_string();

            if is_legacy_default_slot_name(&old_name, Some(&node)) {
                let dev = slot_json_device(&Value::Object(s_obj.clone()), hardware_profile);
                let total = legacy_totals
                    .get(&(node.clone(), dev))
                    .copied()
                    .unwrap_or(1);
                let ord = {
                    let e = legacy_seen.entry((node.clone(), dev)).or_insert(0);
                    *e += 1;
                    *e
                };
                let new_name = if node == "local" {
                    let base = if total <= 1 {
                        format!("local-{dev}")
                    } else {
                        format!("local-{dev}-{ord}")
                    };
                    unique_local_candidate(&base, &taken)
                } else {
                    unique_worker_slot_name(&node, dev, ord, total, &taken)
                };
                taken.insert(new_name.clone());
                if new_name != old_name {
                    s_obj.insert("name".to_string(), json!(new_name));
                    renames_map.insert(old_name.clone(), new_name.clone());
                    summary.renamed_slots.push((old_name, new_name));
                }
            }

            let valid_uuid = s_obj
                .get("uuid")
                .and_then(Value::as_str)
                .is_some_and(is_valid_uuid);
            if !valid_uuid {
                s_obj.insert("uuid".to_string(), json!(generate_uuid_v4()?));
                summary.stamped_uuids += 1;
            }
        }

        slots_arr.sort_by(|a, b| {
            let na = a.get("name").and_then(Value::as_str).unwrap_or("");
            let nb = b.get("name").and_then(Value::as_str).unwrap_or("");
            let node_a = a.get("node").and_then(Value::as_str).unwrap_or("local");
            let node_b = b.get("node").and_then(Value::as_str).unwrap_or("local");
            let da = slot_json_device(a, hardware_profile);
            let db = slot_json_device(b, hardware_profile);
            priority_slot_node_cmp(na, node_a, da, nb, node_b, db)
        });
    }

    // 4. Rewrite any models.*.pin entries referencing renamed legacy slots.
    if !renames_map.is_empty() {
        if let Some(models_val) = root.get_mut("models") {
            summary.updated_model_pins += rewrite_model_pins(models_val, &renames_map);
        }
    }

    Ok(summary)
}

fn unique_local_candidate(base: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(base) {
        return base.to_string();
    }
    let mut n = 2usize;
    loop {
        let cand = format!("{base}-{n}");
        if !taken.contains(&cand) {
            return cand;
        }
        n += 1;
    }
}

fn rewrite_model_pins(models_val: &mut Value, renames: &HashMap<String, String>) -> usize {
    let mut updated = 0usize;
    let mut rewrite_one = |spec: &mut Value| {
        let Some(pin) = spec.get_mut("pin") else {
            return;
        };
        match pin {
            Value::String(s) => {
                if let Some(rep) = renames.get(s.as_str()) {
                    *s = rep.clone();
                    updated += 1;
                }
            }
            Value::Array(arr) => {
                for item in arr.iter_mut() {
                    if let Value::String(s) = item {
                        if let Some(rep) = renames.get(s.as_str()) {
                            *s = rep.clone();
                            updated += 1;
                        }
                    }
                }
            }
            _ => {}
        }
    };

    match models_val {
        Value::Object(map) => {
            for spec in map.values_mut() {
                rewrite_one(spec);
            }
        }
        Value::Array(list) => {
            for spec in list.iter_mut() {
                rewrite_one(spec);
            }
        }
        _ => {}
    }
    updated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_slot1_rewrites_pins_preserves_custom_and_stamps_uuids() {
        let mut cfg = json!({
            "runtime": "llamacpp",
            "profile": "llamacpp-single",
            "nodes": {
                "worker-a": { "url": "http://198.51.100.20:18770" }
            },
            "slots": [
                { "name": "my-custom", "role": "code", "memory_gib": 16.0, "device": "gpu" },
                { "name": "worker-a-slot1", "node": "worker-a", "role": "small", "memory_gib": 6.0, "device": "gpu" },
                { "name": "slot1", "role": "general", "memory_gib": 20.4, "device": "gpu" },
                { "name": "slot2", "role": "small", "memory_gib": 25.0, "device": "cpu" }
            ],
            "models": {
                "qwen4": { "source": "Qwen/Qwen4", "pin": "slot1" },
                "triage": { "source": "Qwen/Small", "pin": ["slot2", "worker-a-slot1"] }
            }
        });

        let sum = migrate_config_identities_and_slots(&mut cfg, "llamacpp-single")
            .expect("migration succeeds");
        assert_eq!(sum.renamed_slots.len(), 3);
        assert_eq!(sum.updated_model_pins, 3);
        assert!(is_valid_uuid(cfg["gateway"]["uuid"].as_str().unwrap()));
        assert!(is_valid_uuid(
            cfg["nodes"]["worker-a"]["uuid"].as_str().unwrap()
        ));

        let slots = cfg["slots"].as_array().unwrap();
        let names: Vec<&str> = slots.iter().map(|s| s["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            vec!["local-gpu", "local-cpu", "worker-gpu", "my-custom"]
        );
        for s in slots {
            assert!(is_valid_uuid(s["uuid"].as_str().unwrap()));
        }
        assert_eq!(cfg["models"]["qwen4"]["pin"], json!("local-gpu"));
        assert_eq!(
            cfg["models"]["triage"]["pin"],
            json!(["local-cpu", "worker-gpu"])
        );
    }
}
