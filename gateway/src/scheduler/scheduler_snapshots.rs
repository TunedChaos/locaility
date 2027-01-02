// gateway/src/scheduler/scheduler_snapshots.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only queue, slot, and model-location snapshots on `Scheduler`
//! (spec 3.3).

use std::collections::{BTreeSet, VecDeque};

use serde_json::{json, Value};

use super::{node_label, placeable, ready_slot, Scheduler, SlotState, State};

impl Scheduler {
    /// Number of requests queued for one model.
    pub fn queued_count(&self, model: &str) -> usize {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.queues.get(model).map_or(0, VecDeque::len)
    }

    /// Total queued requests across all models. Only waiting tickets count: a
    /// dispatched request is in flight, never queued.
    pub fn total_queued(&self) -> usize {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.queues.values().map(VecDeque::len).sum()
    }

    /// Atomic `(queued, running)` counts taken under a single lock so a
    /// request transitioning from the queue to a slot can never transiently
    /// appear in both counts (used by GET /health and /dashboard/ws).
    pub fn queued_and_running(&self) -> (usize, usize) {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let queued = st.queues.values().map(VecDeque::len).sum();
        let running = st.slots.iter().map(|slot| slot.in_flight).sum();
        (queued, running)
    }

    /// The JSON entries for every configured slot, enriched with live EWMA
    /// load-balancing telemetry when warmed (issue #78).
    pub fn snapshot_slots(&self) -> Vec<Value> {
        let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
        let reserves = cfg.reserves();
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<Value> = st
            .slots
            .iter()
            .map(|s| {
                let eff = crate::hardware_caps_fleet::effective_slot_mem(
                    &self.inner.node_caps,
                    &reserves,
                    &st.slots,
                    s,
                );
                let mut val = s.entry_with_memory(eff);
                let (exec_mode, runtime) = crate::mode_display::slot_mode_and_runtime(
                    &cfg,
                    &s.name,
                    &s.device,
                    s.model.as_deref(),
                );
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("execution_mode".to_string(), json!(exec_mode));
                    obj.insert("runtime".to_string(), json!(runtime));
                }
                crate::sharding::view::enrich_slot_shard_plan_json(&mut val, |n| {
                    st.down_nodes.contains(n) || st.disabled_nodes.contains(n)
                });
                if let Some(model) = s.model.as_deref() {
                    let ready_n = st
                        .slots
                        .iter()
                        .filter(|x| {
                            x.model.as_deref() == Some(model) && x.state == SlotState::Ready
                        })
                        .count()
                        .max(1) as f64;
                    let queued_share =
                        st.queues.get(model).map_or(0, VecDeque::len) as f64 / ready_n;
                    self.inner.lb.enrich_slot_json(
                        &mut val,
                        &s.name,
                        model,
                        s.in_flight,
                        s.max_concurrency,
                        queued_share,
                    );
                }
                val
            })
            .collect();
        out.sort_by(|a, b| {
            let na = a.get("name").and_then(Value::as_str).unwrap_or("");
            let nb = b.get("name").and_then(Value::as_str).unwrap_or("");
            let node_a = a.get("node").and_then(Value::as_str).unwrap_or("local");
            let node_b = b.get("node").and_then(Value::as_str).unwrap_or("local");
            let da = a.get("device").and_then(Value::as_str).unwrap_or("gpu");
            let db = b.get("device").and_then(Value::as_str).unwrap_or("gpu");
            crate::slot_identity::priority_slot_node_cmp(na, node_a, da, nb, node_b, db)
        });
        out
    }

    /// Lightweight slot snapshots for swap-aware, multi-node model selection.
    pub fn slot_snapshots(&self) -> Vec<crate::selector::SlotSnapshot> {
        let cfg = self
            .inner
            .cfg
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let reserves = cfg.reserves();
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.slots
            .iter()
            .map(|s| {
                let eff = crate::hardware_caps_fleet::effective_slot_mem(
                    &self.inner.node_caps,
                    &reserves,
                    &st.slots,
                    s,
                );
                let node = node_label(s);
                let healthy = placeable(&st, s, &[]);
                let node_tags = crate::sched_nodes::node_tags(&cfg, &node).to_vec();
                crate::selector::SlotSnapshot {
                    name: s.name.clone(),
                    memory_gib: eff,
                    model: s.model.clone(),
                    ready: s.state == SlotState::Ready,
                    device: s.device.clone(),
                    node,
                    in_flight: s.in_flight,
                    max_concurrency: s.max_concurrency.max(1),
                    node_healthy: healthy,
                    node_tags,
                }
            })
            .collect()
    }

    /// Per-model queue depths for every model in the config, including the
    /// in-flight count and the wait of the oldest ticket (GET /admin/queue).
    pub fn snapshot_queue(&self) -> Value {
        let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut models = serde_json::Map::new();
        for model in cfg.models.keys() {
            let queue = st.queues.get(model);
            let oldest_wait_ms = match queue {
                Some(queue) if !queue.is_empty() => queue[0].arrival.elapsed().as_millis() as i64,
                _ => 0,
            };
            // Issue #51 multi-node attribution: "nodes" lists the nodes that
            // are serving this model right now (a Ready or Loading slot holds
            // it); "eligible_nodes" lists the nodes that could serve it (any
            // slot that fits the model). Both are sorted and unique, with an
            // empty slot node normalized to "local".
            let spec = cfg.models.get(model);
            let serving_slots: Vec<&super::Slot> = st
                .slots
                .iter()
                .filter(|s| {
                    s.model.as_deref() == Some(model.as_str())
                        && matches!(s.state, SlotState::Ready | SlotState::Loading)
                })
                .collect();
            let fitting_slots: Vec<&super::Slot> = st
                .slots
                .iter()
                .filter(|s| {
                    crate::hardware_caps_fleet::fits_model_live(
                        &cfg,
                        &self.inner.node_caps,
                        &st,
                        s,
                        model,
                    )
                })
                .collect();
            let nodes: BTreeSet<String> = serving_slots.iter().copied().map(node_label).collect();
            let eligible_nodes: BTreeSet<String> =
                fitting_slots.iter().copied().map(node_label).collect();
            let mode_for_slot = |s: &super::Slot| -> String {
                match spec {
                    Some(sp) => crate::device::resolve_arm_mode(sp, &s.device)
                        .as_str()
                        .to_string(),
                    None => s.device.clone(),
                }
            };
            let execution_modes: BTreeSet<String> =
                serving_slots.iter().copied().map(mode_for_slot).collect();
            let eligible_modes: BTreeSet<String> =
                fitting_slots.iter().copied().map(mode_for_slot).collect();
            let (_, runtime) = crate::mode_display::model_mode_and_runtime(&cfg, model, None);
            models.insert(
                model.clone(),
                json!({
                    "waiting": queue.map_or(0, VecDeque::len),
                    "in_flight": st.model_in_flight.get(model).copied().unwrap_or(0),
                    "oldest_wait_ms": oldest_wait_ms,
                    "nodes": nodes,
                    "eligible_nodes": eligible_nodes,
                    "execution_modes": execution_modes,
                    "eligible_modes": eligible_modes,
                    "runtime": runtime,
                }),
            );
        }
        let mut pools_summary = crate::pools::runtime_summary(&cfg.pools, |members| {
            Self::pool_candidates_locked(&cfg, &self.inner.node_caps, &self.inner.lb, &st, members)
        });
        if let Some(pool_map) = pools_summary.as_object_mut() {
            for pool_val in pool_map.values_mut() {
                let Some(members) = pool_val.get_mut("members").and_then(Value::as_array_mut)
                else {
                    continue;
                };
                for mem_val in members.iter_mut() {
                    let Some(m_name) = mem_val
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                    else {
                        continue;
                    };
                    let active_or_fit_dev = st
                        .slots
                        .iter()
                        .find(|s| {
                            s.model.as_deref() == Some(m_name.as_str())
                                && matches!(s.state, SlotState::Ready | SlotState::Loading)
                        })
                        .or_else(|| {
                            st.slots.iter().find(|s| {
                                crate::hardware_caps_fleet::fits_model_live(
                                    &cfg,
                                    &self.inner.node_caps,
                                    &st,
                                    s,
                                    &m_name,
                                )
                            })
                        })
                        .map(|s| s.device.as_str());
                    let (exec_mode, rt) = crate::mode_display::model_mode_and_runtime(
                        &cfg,
                        &m_name,
                        active_or_fit_dev,
                    );
                    if let Some(obj) = mem_val.as_object_mut() {
                        obj.insert("execution_mode".to_string(), json!(exec_mode));
                        obj.insert("runtime".to_string(), json!(rt));
                    }
                }
            }
        }
        // Reserve waiters are process-wide (the CLI load paths share the
        // gate), so the list comes from the gate, not the scheduler state.
        let mut reserve_waiting = crate::reserve_gate::waiting();
        for item in &mut reserve_waiting {
            let model_opt = item
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string);
            let lane_opt = item
                .get("device")
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Some(m_name) = model_opt {
                let (exec_mode, rt) =
                    crate::mode_display::model_mode_and_runtime(&cfg, &m_name, lane_opt.as_deref());
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("execution_mode".to_string(), json!(exec_mode));
                    obj.insert("runtime".to_string(), json!(rt));
                }
            }
        }
        let mut lb_summary = self.inner.lb.admin_summary();
        if let Some(lb_obj) = lb_summary.as_object_mut() {
            lb_obj.insert(
                "default_urgency".to_string(),
                json!(cfg.router.default_urgency.as_str()),
            );
            lb_obj.insert(
                "cost_profile".to_string(),
                json!(cfg.router.cost_profile.as_str()),
            );
            lb_obj.insert("router_enabled".to_string(), json!(cfg.router.enabled));
            lb_obj.insert(
                "interactive_max_latency_s".to_string(),
                json!(cfg.router.interactive_max_latency_s),
            );
        }
        json!({
            "models": models,
            "reserve_waiting": reserve_waiting,
            "load_balancing": lb_summary,
            "pools": pools_summary,
        })
    }

    /// Evaluate live scheduler readiness and predicted waits for a pool's
    /// member models (issue #78).
    pub(crate) fn pool_member_candidates(
        &self,
        members: &[String],
    ) -> Vec<crate::pools::PoolCandidate> {
        let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        Self::pool_candidates_locked(&cfg, &self.inner.node_caps, &self.inner.lb, &st, members)
    }

    fn pool_candidates_locked(
        cfg: &crate::config::Config,
        caps: &crate::hardware_caps::NodeCapabilities,
        lb: &crate::lb::LoadBalancer,
        st: &State,
        members: &[String],
    ) -> Vec<crate::pools::PoolCandidate> {
        members
            .iter()
            .map(|model| {
                let Some(spec) = cfg.models.get(model) else {
                    return crate::pools::PoolCandidate {
                        model: model.clone(),
                        healthy: false,
                        ready: false,
                        est_wait_ms: None,
                        est_completion_ms: None,
                        free_capacity: 0.0,
                    };
                };
                let fitting: Vec<&super::Slot> = st
                    .slots
                    .iter()
                    .filter(|s| {
                        crate::hardware_caps_fleet::fits_model_live(cfg, caps, st, s, model)
                            && placeable(st, s, &[])
                    })
                    .collect();
                if fitting.is_empty() {
                    return crate::pools::PoolCandidate {
                        model: model.clone(),
                        healthy: false,
                        ready: false,
                        est_wait_ms: None,
                        est_completion_ms: None,
                        free_capacity: 0.0,
                    };
                }
                let ready: Vec<&super::Slot> = fitting
                    .iter()
                    .copied()
                    .filter(|s| s.model.as_deref() == Some(model) && s.state == SlotState::Ready)
                    .collect();
                let queued = st.queues.get(model).map_or(0, VecDeque::len);
                if !ready.is_empty() {
                    let queued_share = queued as f64 / ready.len() as f64;
                    let mut best_wait = f64::INFINITY;
                    let mut best_score = f64::INFINITY;
                    let mut free_cap = 0.0;
                    for s in &ready {
                        let perf = lb.perf_snapshot(&s.name, model).unwrap_or_default();
                        let w = crate::sched_nodes::node_weight(st, &s.node);
                        let wait = crate::lb::est_wait_ms(
                            &perf,
                            s.in_flight,
                            s.max_concurrency,
                            queued_share,
                        );
                        let score = crate::lb::adaptive_score_ms(
                            &perf,
                            s.in_flight,
                            s.max_concurrency,
                            w,
                            queued_share,
                        );
                        best_wait = best_wait.min(wait);
                        best_score = best_score.min(score);
                        free_cap += (s.max_concurrency.saturating_sub(s.in_flight) as f64) * w;
                    }
                    return crate::pools::PoolCandidate {
                        model: model.clone(),
                        healthy: true,
                        ready: true,
                        est_wait_ms: Some(best_wait),
                        est_completion_ms: Some(best_score),
                        free_capacity: free_cap,
                    };
                }
                let loading: Vec<&super::Slot> = fitting
                    .iter()
                    .copied()
                    .filter(|s| s.model.as_deref() == Some(model) && s.state == SlotState::Loading)
                    .collect();
                let (min_load_ms, best_req_ms, free_cap) = if !loading.is_empty() {
                    let load = loading
                        .iter()
                        .map(|s| lb.slot_load_ms(&s.name, model, spec.memory_gib) * 0.5)
                        .fold(f64::INFINITY, f64::min);
                    let req = loading
                        .iter()
                        .map(|s| {
                            let p = lb.perf_snapshot(&s.name, model).unwrap_or_default();
                            crate::lb::est_request_ms(&p)
                        })
                        .fold(f64::INFINITY, f64::min);
                    let cap: f64 = loading
                        .iter()
                        .map(|s| {
                            s.max_concurrency.max(1) as f64
                                * crate::sched_nodes::node_weight(st, &s.node)
                        })
                        .sum();
                    (load, req, cap)
                } else {
                    let load = fitting
                        .iter()
                        .map(|s| lb.slot_load_ms(&s.name, model, spec.memory_gib))
                        .fold(f64::INFINITY, f64::min);
                    let req = fitting
                        .iter()
                        .map(|s| {
                            let p = lb.perf_snapshot(&s.name, model).unwrap_or_default();
                            crate::lb::est_request_ms(&p)
                        })
                        .fold(f64::INFINITY, f64::min);
                    let cap: f64 = fitting
                        .iter()
                        .filter(|s| s.state == SlotState::Empty || super::evictable(st, s))
                        .map(|s| {
                            s.max_concurrency.max(1) as f64
                                * crate::sched_nodes::node_weight(st, &s.node)
                        })
                        .sum();
                    (load, req, cap)
                };
                crate::pools::PoolCandidate {
                    model: model.clone(),
                    healthy: true,
                    ready: false,
                    est_wait_ms: Some(min_load_ms),
                    est_completion_ms: Some(min_load_ms + best_req_ms),
                    free_capacity: free_cap,
                }
            })
            .collect()
    }

    /// (loaded, slot_name) for one model, used by GET /v1/models.
    pub fn model_location(&self, model: &str) -> (bool, Option<String>) {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        match ready_slot(&st, model) {
            Some(idx) => (true, Some(st.slots[idx].name.clone())),
            None => (false, None),
        }
    }
}
