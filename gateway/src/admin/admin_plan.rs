// gateway/src/admin/admin_plan.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Admin endpoints for dynamic per-task model placement and temporary slot
//! leases (`POST /admin/plan`, `POST /admin/plan/{task_id}/release`, issue #48).

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use crate::admin;
use crate::clock;
use crate::config::Config;
use crate::error::{json_response, unauthorized_response};
use crate::events::{EventFields, PLACEMENT_APPLIED, PLACEMENT_RELEASED};
use crate::hardware::GIB;
use crate::hardware_caps::node_live_device_budget_gib;
use crate::placement::{
    compute_placement, ModelInventoryEntry, NodeProfile, PlacementAction, PlacementRequest,
    TemporaryLease,
};
use crate::scheduler::Scheduler;
use crate::selector::SlotSnapshot;
use crate::state::AppState;
use crate::strategy_history::{load_observed_throughput, ObservedThroughput};

fn round_1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn spec_inventory_entry(cfg: &Config, model: &str) -> ModelInventoryEntry {
    let spec = cfg.models.get(model);
    let probed = spec.and_then(crate::runtime::probe_cached_model_size_gib);
    let size = spec
        .and_then(|sp| sp.size_gib)
        .filter(|&v| v > 0.0)
        .or(probed)
        .unwrap_or_else(|| {
            spec.map(|sp| sp.memory_gib)
                .filter(|&v| v > 0.0)
                .unwrap_or(4.0)
        });
    let mem = spec
        .map(|sp| sp.memory_gib)
        .filter(|&v| v > 0.0)
        .unwrap_or(size);
    ModelInventoryEntry {
        name: model.to_string(),
        installed: true,
        size_gib: size,
        memory_gib: mem,
        checksum_sha256: None,
    }
}

/// Merge live worker `/models` inventory with `nodes.<name>.models` config
/// declarations and any currently warm models on that node's slots.
pub(crate) fn merge_remote_inventory(
    cfg: &Config,
    node_name: &str,
    slots: &[SlotSnapshot],
    live: Option<Vec<ModelInventoryEntry>>,
) -> Vec<ModelInventoryEntry> {
    let mut by_name: BTreeMap<String, ModelInventoryEntry> = BTreeMap::new();
    if let Some(entries) = live {
        for mut e in entries {
            if e.size_gib <= 0.0 || e.memory_gib <= 0.0 {
                let fb = spec_inventory_entry(cfg, &e.name);
                if e.size_gib <= 0.0 {
                    e.size_gib = fb.size_gib;
                }
                if e.memory_gib <= 0.0 {
                    e.memory_gib = fb.memory_gib;
                }
            }
            by_name.insert(e.name.clone(), e);
        }
    }
    if let Some(node_cfg) = cfg.nodes.get(node_name) {
        for m in &node_cfg.models {
            let trimmed = m.trim();
            if !trimmed.is_empty() && !by_name.contains_key(trimmed) {
                by_name.insert(trimmed.to_string(), spec_inventory_entry(cfg, trimmed));
            }
        }
    }
    for m in slots
        .iter()
        .filter(|s| s.norm_node() == node_name)
        .filter_map(|s| s.model.as_deref())
    {
        if !by_name.contains_key(m) {
            by_name.insert(m.to_string(), spec_inventory_entry(cfg, m));
        }
    }
    by_name.into_values().collect()
}

async fn build_node_profiles(
    state: &AppState,
    cfg: &Config,
    slots: &[SlotSnapshot],
    throughput: &[ObservedThroughput],
) -> Vec<NodeProfile> {
    let reserves = cfg.reserves();
    let health_map: BTreeMap<String, bool> = state
        .node_health
        .snapshot(&state.scheduler.health_slot_pairs())
        .into_iter()
        .filter_map(|v| {
            let name = v.get("name")?.as_str()?.to_string();
            let ok = v.get("state").and_then(Value::as_str) != Some("down");
            Some((name, ok))
        })
        .collect();

    let mut tp_by_node: BTreeMap<String, Vec<ObservedThroughput>> = BTreeMap::new();
    for t in throughput {
        tp_by_node
            .entry(t.node.clone())
            .or_default()
            .push(t.clone());
    }

    let mut names = vec!["local".to_string()];
    for name in cfg.nodes.keys() {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    for s in slots {
        let n = s.norm_node().to_string();
        if !names.contains(&n) {
            names.push(n);
        }
    }

    let local_inventory: Vec<ModelInventoryEntry> = cfg
        .models
        .iter()
        .map(|(name, spec)| {
            let mut entry = spec_inventory_entry(cfg, name);
            entry.installed = (cfg.runtime == "static" && spec.source.is_none())
                || crate::runtime::is_downloaded(spec);
            entry
        })
        .collect();

    let probe_futs: Vec<_> = names
        .iter()
        .filter(|n| n.as_str() != "local")
        .filter_map(|n| {
            let node_cfg = cfg.nodes.get(n)?.clone();
            if !node_cfg.enabled || health_map.get(n).copied() == Some(false) {
                return None;
            }
            let node_name = n.clone();
            Some(async move {
                let inv = crate::admin_node_models::fetch_worker_installed_inventory(
                    &node_name, &node_cfg, 2.0,
                )
                .await;
                (node_name, inv)
            })
        })
        .collect();
    let mut live_remote: BTreeMap<String, Option<Vec<ModelInventoryEntry>>> =
        futures_util::future::join_all(probe_futs)
            .await
            .into_iter()
            .collect();

    let mut profiles = Vec::new();
    for name in names {
        let enabled = if name == "local" {
            true
        } else {
            cfg.nodes.get(&name).map(|n| n.enabled).unwrap_or(true)
        };
        let healthy = if name == "local" {
            true
        } else {
            health_map.get(&name).copied().unwrap_or(true)
        };
        let (cpu_count, ram_total_gib, gpu_budget_gib, cpu_budget_gib, disk_free_gib) =
            if let Some(cap) = state.node_caps.get_snapshot(&name) {
                let ram = round_1(cap.info.ram_total_bytes as f64 / GIB as f64);
                let disk = round_1(cap.info.disk_free_bytes as f64 / GIB as f64);
                let gpu_b = node_live_device_budget_gib(&cap.info, "gpu", &reserves)
                    .map(round_1)
                    .unwrap_or(0.0);
                let cpu_b = node_live_device_budget_gib(&cap.info, "cpu", &reserves)
                    .map(round_1)
                    .unwrap_or(0.0);
                (cap.info.cpu_count, ram, gpu_b, cpu_b, disk)
            } else {
                let gpu_sum: f64 = slots
                    .iter()
                    .filter(|s| s.norm_node() == name && !s.device.eq_ignore_ascii_case("cpu"))
                    .map(|s| s.memory_gib)
                    .sum();
                let cpu_sum: f64 = slots
                    .iter()
                    .filter(|s| s.norm_node() == name && s.device.eq_ignore_ascii_case("cpu"))
                    .map(|s| s.memory_gib)
                    .sum();
                (
                    0,
                    round_1(cpu_sum),
                    round_1(gpu_sum),
                    round_1(cpu_sum),
                    100.0,
                )
            };
        let disk_reserve_gib = reserves.disk_gib(disk_free_gib.max(100.0)).min(50.0);
        let installed_models = if name == "local" {
            local_inventory.clone()
        } else {
            let live = live_remote.remove(&name).flatten();
            merge_remote_inventory(cfg, &name, slots, live)
        };
        profiles.push(NodeProfile {
            name: name.clone(),
            healthy,
            enabled,
            cpu_count,
            ram_total_gib,
            gpu_budget_gib,
            cpu_budget_gib,
            disk_free_gib,
            disk_reserve_gib: round_1(disk_reserve_gib),
            installed_models,
            throughput: tp_by_node.remove(&name).unwrap_or_default(),
        });
    }
    profiles
}

/// Safely release or restore one temporary placement lease on `scheduler`
/// without interrupting any in-flight work.
pub(crate) async fn release_one_lease(scheduler: &Scheduler, lease: &TemporaryLease) -> Value {
    let snaps = scheduler.slot_snapshots();
    let Some(cur) = snaps.iter().find(|s| s.name == lease.slot) else {
        return json!({
            "slot": lease.slot,
            "status": "missing",
        });
    };
    if cur.in_flight > 0 {
        return json!({
            "slot": lease.slot,
            "status": "skipped_busy",
            "in_flight": cur.in_flight,
        });
    }
    if cur.model.as_deref() != Some(lease.assigned_model.as_str()) {
        return json!({
            "slot": lease.slot,
            "status": "already_changed",
            "current_model": cur.model,
        });
    }
    if let Some(prev) = lease.previous_model.as_deref().filter(|s| !s.is_empty()) {
        match scheduler.admin_load(prev, Some(&lease.slot)).await {
            Ok(_) => json!({
                "slot": lease.slot,
                "status": "restored",
                "model": prev,
            }),
            Err(e) => json!({
                "slot": lease.slot,
                "status": "restore_failed",
                "error": e.message,
            }),
        }
    } else {
        match scheduler.admin_unload(None, Some(&lease.slot), false).await {
            Ok(_) => json!({
                "slot": lease.slot,
                "status": "unloaded",
            }),
            Err(e) => json!({
                "slot": lease.slot,
                "status": "unload_failed",
                "error": e.message,
            }),
        }
    }
}

/// `POST /admin/plan`: compute a dynamic per-subtask model placement plan and
/// optionally execute safe non-disruptive loads on idle/empty slots.
pub(crate) async fn admin_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let raw_val: Value = match crate::safe_json::parse_bounded_json_object_with_limits(
        &body,
        4 * 1024 * 1024,
        32,
        8_192,
    ) {
        Ok(v) => v,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"error": {"message": "invalid JSON", "code": "invalid_request"}}),
            );
        }
    };
    let req: PlacementRequest = match serde_json::from_value(raw_val.clone()) {
        Ok(r) => r,
        Err(e) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"error": {"message": format!("invalid placement request: {e}"), "code": "invalid_request"}}),
            );
        }
    };

    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let slots = state.scheduler.slot_snapshots();
    let throughput = state
        .usage
        .conn
        .lock()
        .ok()
        .map(|c| load_observed_throughput(&c, &slots))
        .unwrap_or_default();

    // Optional caller-supplied node_profiles (dry-run simulation) fall back to
    // live hardware/health/inventory profiles built from the cluster state.
    let profiles: Vec<NodeProfile> = match raw_val.get("node_profiles") {
        Some(v) if !v.is_null() => match serde_json::from_value::<Vec<NodeProfile>>(v.clone()) {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => build_node_profiles(&state, &cfg, &slots, &throughput).await,
            Err(e) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({"error": {"message": format!("invalid node_profiles: {e}"), "code": "invalid_request"}}),
                );
            }
        },
        _ => build_node_profiles(&state, &cfg, &slots, &throughput).await,
    };

    let mut plan = match compute_placement(&cfg, &slots, &profiles, &req) {
        Ok(p) => p,
        Err(msg) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({"error": {"message": msg, "code": "invalid_plan"}}),
            );
        }
    };

    let task_id = req
        .task_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(clock::new_request_task_id);
    for a in &mut plan.assignments {
        a.task_id = Some(format!("{task_id}:{}", a.subtask_id));
    }

    let mut applied_slots: Vec<Value> = Vec::new();
    let mut skipped_slots: Vec<Value> = Vec::new();

    if req.apply {
        let mut touched: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut load_jobs = Vec::new();
        for a in &plan.assignments {
            let sub_tid = a
                .task_id
                .clone()
                .unwrap_or_else(|| format!("{task_id}:{}", a.subtask_id));
            if matches!(a.action, PlacementAction::ReuseWarm) && touched.insert(a.slot.clone()) {
                let live_snaps = state.scheduler.slot_snapshots();
                if let Some(cur) = live_snaps
                    .iter()
                    .find(|s| s.name == a.slot && s.in_flight == 0)
                {
                    state.scheduler.set_slot_held(&a.slot, &sub_tid);
                    let hold_req = crate::task_holds::TaskRequest {
                        id: sub_tid.clone(),
                        pid: None,
                        steps_declared: Some(1),
                        step: Some(0),
                    };
                    let _ = state
                        .task_holds
                        .bind(
                            &sub_tid,
                            &a.slot,
                            cur.model.as_deref().unwrap_or(&a.model),
                            &hold_req,
                        )
                        .await;
                }
                continue;
            }
            if !matches!(
                a.action,
                PlacementAction::LoadEmpty | PlacementAction::ReassignIdle
            ) {
                continue;
            }
            if !touched.insert(a.slot.clone()) {
                continue;
            }
            let live_snaps = state.scheduler.slot_snapshots();
            let Some(cur) = live_snaps.iter().find(|s| s.name == a.slot) else {
                skipped_slots.push(json!({
                    "slot": a.slot,
                    "model": a.model,
                    "reason": "slot not found",
                }));
                continue;
            };
            if cur.in_flight > 0 {
                skipped_slots.push(json!({
                    "slot": a.slot,
                    "model": a.model,
                    "reason": format!("slot has {} active in-flight request(s)", cur.in_flight),
                }));
                continue;
            }
            load_jobs.push((a.clone(), sub_tid, cur.model.clone()));
        }

        // Spin up all assigned local and remote slots concurrently in parallel.
        let pairs: Vec<(String, String)> = load_jobs
            .iter()
            .map(|(a, _, _)| (a.model.clone(), a.slot.clone()))
            .collect();
        let load_outcomes = state.scheduler.admin_load_parallel(&pairs).await;

        for ((a, sub_tid, prev_model), (_, _, res)) in load_jobs.into_iter().zip(load_outcomes) {
            match res {
                Ok(_) => {
                    let lease = state.placement_leases.record(
                        &task_id,
                        &a.slot,
                        &a.node,
                        prev_model.clone(),
                        &a.model,
                        req.ttl_s,
                    );
                    state.scheduler.set_slot_held(&a.slot, &sub_tid);
                    let hold_req = crate::task_holds::TaskRequest {
                        id: sub_tid.clone(),
                        pid: None,
                        steps_declared: Some(1),
                        step: Some(0),
                    };
                    let _ = state
                        .task_holds
                        .bind(&sub_tid, &a.slot, &a.model, &hold_req)
                        .await;
                    applied_slots.push(json!({
                        "slot": a.slot,
                        "node": a.node,
                        "device": a.device,
                        "model": a.model,
                        "task_id": sub_tid,
                        "previous_model": prev_model,
                        "expires_at_ms": lease.expires_at_ms,
                    }));
                }
                Err(e) => {
                    skipped_slots.push(json!({
                        "slot": a.slot,
                        "model": a.model,
                        "reason": e.message,
                    }));
                }
            }
        }
        state.events.emit_fields(
            PLACEMENT_APPLIED,
            EventFields::new().task(Some(task_id.as_str())),
            json!({
                "mode": plan.mode,
                "split_strategy": plan.split_strategy,
                "applied": applied_slots.len(),
                "skipped": skipped_slots.len(),
            }),
        );
    }

    json_response(
        StatusCode::OK,
        &json!({
            "ok": true,
            "task_id": task_id,
            "applied": req.apply,
            "applied_slots": applied_slots,
            "skipped_slots": skipped_slots,
            "plan": plan,
        }),
    )
}

/// `POST /admin/plan/{task_id}/release`: release temporary placement leases
/// created by `POST /admin/plan` (`apply: true`) and restore or unload idle slots.
pub(crate) async fn admin_plan_release(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let _ = state.task_holds.release_prefix(&task_id).await;
    let holds_cleared = state.scheduler.release_task_hold_prefix(&task_id).len();
    state
        .queue_store
        .mark_interrupted_task_prefix_complete(&task_id);
    let leases = state.placement_leases.release(&task_id);
    let mut results = Vec::new();
    for lease in &leases {
        results.push(release_one_lease(&state.scheduler, lease).await);
    }
    state.events.emit_fields(
        PLACEMENT_RELEASED,
        EventFields::new().task(Some(task_id.as_str())),
        json!({
            "released_count": leases.len(),
            "holds_cleared": holds_cleared,
            "results": results,
        }),
    );
    json_response(
        StatusCode::OK,
        &json!({
            "ok": true,
            "task_id": task_id,
            "released_count": leases.len(),
            "holds_cleared": holds_cleared,
            "results": results,
        }),
    )
}

#[cfg(test)]
#[path = "admin_plan_tests.rs"]
mod tests;
