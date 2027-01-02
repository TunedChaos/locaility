// crates/locaility-server/src/sharding/view.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 6 leak-free public `GET /health` `sharded_models` view and
//! authenticated `/admin/slots`, `/admin/nodes`, `/dashboard/ws`, and `tui`
//! Mode B layer-range enrichment.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::hardware_net::{
    classify_sharding_link_warning, format_link_speed_badge, probe_active_lan_link,
};
use crate::state::AppState;

/// Enrich a serialized `/admin/slots` entry's `shard_plan` with LAN link-speed
/// telemetry (`link_speed_mbps`, `link_badge`, `link_warning`) and per-slice
/// health `state` (`"healthy"` vs `"down"`).
pub fn enrich_slot_shard_plan_json(slot_val: &mut Value, is_node_down: impl Fn(&str) -> bool) {
    let Some(plan_obj) = slot_val
        .get_mut("shard_plan")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let (mbps, kind) = probe_active_lan_link();
    let badge = format_link_speed_badge(mbps, kind.as_deref());
    let warn = classify_sharding_link_warning(mbps, kind.as_deref());
    if let Some(m) = mbps {
        plan_obj.insert("link_speed_mbps".to_string(), json!(m));
    }
    plan_obj.insert("link_badge".to_string(), json!(badge));
    if let Some(w) = warn {
        plan_obj.insert("link_warning".to_string(), json!(w));
    }
    if let Some(slices) = plan_obj.get_mut("slices").and_then(Value::as_array_mut) {
        for sl in slices {
            let node = sl
                .get("node")
                .and_then(Value::as_str)
                .unwrap_or("local")
                .to_string();
            let st = if node == "local" || !is_node_down(&node) {
                "healthy"
            } else {
                "down"
            };
            if let Some(sobj) = sl.as_object_mut() {
                sobj.insert("state".to_string(), json!(st));
            }
        }
    }
}

/// Build the leak-free `sharded_models` array for unauthenticated `GET /health`
/// and `/dashboard/ws` `health`. Contains ONLY logical model/slot/node aliases,
/// layer ranges, share percentages, runtime, experimental flag, and health state
/// (zero URLs, IPs, ports, filesystem paths, `rpc_arg`, or `session_id`).
pub fn build_public_sharded_models(state: &AppState) -> Vec<Value> {
    let slots = state.scheduler.snapshot_slots();
    let mut out = Vec::new();
    for s in &slots {
        let is_sharded = s.get("sharded").and_then(Value::as_bool).unwrap_or(false)
            || s.get("execution_mode").and_then(Value::as_str) == Some("sharded");
        if !is_sharded {
            continue;
        }
        let slot_state = s.get("state").and_then(Value::as_str).unwrap_or("empty");
        if !matches!(slot_state, "ready" | "loading") {
            continue;
        }
        let Some(model_name) = s
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
        else {
            continue;
        };
        let slot_name = s.get("name").and_then(Value::as_str).unwrap_or("sharded");
        let plan = s.get("shard_plan");
        let runtime = plan
            .and_then(|p| p.get("runtime"))
            .or_else(|| s.get("runtime"))
            .and_then(Value::as_str)
            .unwrap_or("llamacpp");
        let experimental = plan
            .and_then(|p| p.get("experimental"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let total_layers = plan
            .and_then(|p| p.get("total_layers"))
            .and_then(Value::as_u64);

        let mut shards = Vec::new();
        if let Some(slices) = plan.and_then(|p| p.get("slices")).and_then(Value::as_array) {
            for sl in slices {
                let node = sl.get("node").and_then(Value::as_str).unwrap_or("local");
                let shard_state = if node == "local" || !state.node_health.is_node_down(node) {
                    "healthy"
                } else {
                    "down"
                };
                shards.push(json!({
                    "node": node,
                    "layer_start": sl.get("layer_start").and_then(Value::as_u64),
                    "layer_end": sl.get("layer_end").and_then(Value::as_u64),
                    "share_pct": sl.get("share_pct").and_then(Value::as_f64).unwrap_or(0.0),
                    "state": shard_state,
                }));
            }
        } else if let Some(nodes) = s.get("shard_nodes").and_then(Value::as_array) {
            let n_cnt = nodes.len().max(1) as f64;
            let even_pct = ((100.0 / n_cnt) * 10.0).round() / 10.0;
            for n_val in nodes {
                if let Some(node) = n_val.as_str() {
                    let shard_state = if node == "local" || !state.node_health.is_node_down(node) {
                        "healthy"
                    } else {
                        "down"
                    };
                    shards.push(json!({
                        "node": node,
                        "layer_start": Value::Null,
                        "layer_end": Value::Null,
                        "share_pct": even_pct,
                        "state": shard_state,
                    }));
                }
            }
        }

        out.push(json!({
            "model": model_name,
            "slot": slot_name,
            "state": slot_state,
            "runtime": runtime,
            "experimental": experimental,
            "total_layers": total_layers,
            "shards": shards,
        }));
    }
    out
}

/// Attach `active_shards` summaries to `host` (`"local"`) and participating
/// worker entries in `GET /admin/nodes` and `/dashboard/ws`.
pub fn attach_active_shards_to_nodes(
    slots: &[Value],
    host_entry: &mut Value,
    worker_entries: &mut [Value],
) {
    let mut by_node: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for s in slots {
        let slot_state = s.get("state").and_then(Value::as_str).unwrap_or("empty");
        if !matches!(slot_state, "ready" | "loading") {
            continue;
        }
        let Some(model) = s
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
        else {
            continue;
        };
        let slot_name = s.get("name").and_then(Value::as_str).unwrap_or("sharded");
        let Some(plan) = s.get("shard_plan") else {
            continue;
        };
        let exp = plan
            .get("experimental")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let rt = plan
            .get("runtime")
            .and_then(Value::as_str)
            .unwrap_or("llamacpp");
        let Some(slices) = plan.get("slices").and_then(Value::as_array) else {
            continue;
        };
        for sl in slices {
            let Some(node) = sl.get("node").and_then(Value::as_str) else {
                continue;
            };
            by_node.entry(node.to_string()).or_default().push(json!({
                "slot": slot_name,
                "model": model,
                "runtime": rt,
                "experimental": exp,
                "share_pct": sl.get("share_pct").and_then(Value::as_f64).unwrap_or(0.0),
                "allocated_gib": sl.get("allocated_gib").and_then(Value::as_f64).unwrap_or(0.0),
                "layer_start": sl.get("layer_start").and_then(Value::as_u64),
                "layer_end": sl.get("layer_end").and_then(Value::as_u64),
                "cache_enabled": sl.get("cache_enabled").and_then(Value::as_bool).unwrap_or(false),
            }));
        }
    }

    if let Some(local_shards) = by_node.remove("local") {
        if !local_shards.is_empty() {
            host_entry["active_shards"] = json!(local_shards);
        }
    }
    for entry in worker_entries {
        let name = entry["name"].as_str().unwrap_or_default();
        if let Some(w_shards) = by_node.remove(name) {
            if !w_shards.is_empty() {
                entry["active_shards"] = json!(w_shards);
            }
        }
    }
}

/// Format optional `[SHARDED]` / `[SHARDED:EXP]` badge and indented shard layer
/// breakdown line for `locaility tui` (`Slots & Queue` tab).
pub fn format_tui_shard_badge_and_line(
    slot_json: &Value,
) -> (Option<&'static str>, Option<String>) {
    let is_sharded = slot_json
        .get("sharded")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || slot_json.get("execution_mode").and_then(Value::as_str) == Some("sharded");
    if !is_sharded {
        return (None, None);
    }
    let plan = slot_json.get("shard_plan");
    let exp = plan
        .and_then(|p| p.get("experimental"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let badge = if exp { "[SHARDED:EXP]" } else { "[SHARDED]" };
    let Some(slices) = plan.and_then(|p| p.get("slices")).and_then(Value::as_array) else {
        return (Some(badge), None);
    };
    if slices.is_empty() {
        return (Some(badge), None);
    }
    let parts: Vec<String> = slices
        .iter()
        .map(|sl| {
            let node = sl.get("node").and_then(Value::as_str).unwrap_or("?");
            let pct = sl.get("share_pct").and_then(Value::as_f64).unwrap_or(0.0);
            match (
                sl.get("layer_start").and_then(Value::as_u64),
                sl.get("layer_end").and_then(Value::as_u64),
            ) {
                (Some(ls), Some(le)) => format!("{node} L{ls}-{le} ({pct:.0}%)"),
                _ => format!("{node} ({pct:.0}%)"),
            }
        })
        .collect();
    (
        Some(badge),
        Some(format!("    shards: {}", parts.join(" + "))),
    )
}
