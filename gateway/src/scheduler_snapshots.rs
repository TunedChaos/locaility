// gateway/src/scheduler_snapshots.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only queue, slot, and model-location snapshots on `Scheduler`
//! (spec 3.3).

use std::collections::{BTreeSet, VecDeque};

use serde_json::{json, Value};

use super::{node_label, ready_slot, Scheduler, SlotState};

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

    /// The JSON entries for every configured slot.
    pub fn snapshot_slots(&self) -> Vec<Value> {
        let reserves = self
            .inner
            .cfg
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .reserves();
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.slots
            .iter()
            .map(|s| {
                let eff = crate::hardware_caps::effective_slot_mem(
                    &self.inner.node_caps,
                    &reserves,
                    &st.slots,
                    s,
                );
                s.entry_with_memory(eff)
            })
            .collect()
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
                let eff = crate::hardware_caps::effective_slot_mem(
                    &self.inner.node_caps,
                    &reserves,
                    &st.slots,
                    s,
                );
                let node = node_label(s);
                let healthy =
                    !st.down_nodes.contains(&s.node) && !st.disabled_nodes.contains(&s.node);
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
            let nodes: BTreeSet<String> = st
                .slots
                .iter()
                .filter(|s| {
                    s.model.as_deref() == Some(model.as_str())
                        && matches!(s.state, SlotState::Ready | SlotState::Loading)
                })
                .map(node_label)
                .collect();
            let eligible_nodes: BTreeSet<String> = st
                .slots
                .iter()
                .filter(|s| {
                    crate::hardware_caps::fits_model_live(
                        &cfg,
                        &self.inner.node_caps,
                        &st,
                        s,
                        model,
                    )
                })
                .map(node_label)
                .collect();
            models.insert(
                model.clone(),
                json!({
                    "waiting": queue.map_or(0, VecDeque::len),
                    "in_flight": st.model_in_flight.get(model).copied().unwrap_or(0),
                    "oldest_wait_ms": oldest_wait_ms,
                    "nodes": nodes,
                    "eligible_nodes": eligible_nodes,
                }),
            );
        }
        // Reserve waiters are process-wide (the CLI load paths share the
        // gate), so the list comes from the gate, not the scheduler state.
        json!({
            "models": models,
            "reserve_waiting": crate::reserve_gate::waiting(),
        })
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
