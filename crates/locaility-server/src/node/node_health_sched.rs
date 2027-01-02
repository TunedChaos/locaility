// crates/locaility-server/src/node/node_health_sched.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `Scheduler` node-health failover and slot-invalidation helpers (split from
//! `node_health.rs` to stay comfortably below the 750-line file-size cap).

use serde_json::json;

use crate::events::{NODE_DOWN, NODE_UP};
use crate::scheduler::{node_label, slot_by_name, Scheduler, SlotState};

impl Scheduler {
    /// The node a slot belongs to; "local" when the slot has no node or is
    /// unknown to the scheduler (issue #51: also used for task-hold
    /// attribution in GET /admin/queue and the dashboard snapshot).
    pub fn slot_node(&self, slot_name: &str) -> String {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        match slot_by_name(&st, slot_name) {
            Some(idx) => node_label(&st.slots[idx]),
            None => "local".to_string(),
        }
    }

    /// The execution device ("gpu" or "cpu") of `slot_name`; defaults to "gpu".
    pub fn slot_device(&self, slot_name: &str) -> String {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        match slot_by_name(&st, slot_name) {
            Some(idx) => {
                let d = st.slots[idx].device.trim();
                if d.is_empty() {
                    "gpu".to_string()
                } else {
                    d.to_ascii_lowercase()
                }
            }
            None => "gpu".to_string(),
        }
    }

    /// Mark a node down: no slot on it receives new work, and every idle
    /// slot on it is emptied so a recovered node reloads clean and a healthy
    /// sibling can take over. Slots with in-flight requests keep serving
    /// until those requests finish; release() empties them then. Task holds
    /// (held_by) survive: the claim outlives the node.
    pub fn mark_node_down(&self, node: &str) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let first = st.down_nodes.insert(node.to_string());
        let mut emptied: Vec<usize> = Vec::new();
        for (idx, slot) in st.slots.iter_mut().enumerate() {
            let touches_node = slot.node == node || slot.shard_nodes.iter().any(|n| n == node);
            if !touches_node || slot.in_flight > 0 || slot.state == SlotState::Empty {
                continue;
            }
            slot.state = SlotState::Empty;
            slot.model = None;
            slot.api_model = None;
            slot.base_url = None;
            slot.shard_plan = None;
            slot.loaded_at = None;
            emptied.push(idx);
        }
        if first {
            crate::events_sched::emit_node(&self.inner, &st, NODE_DOWN, node, json!({}));
        }
        let node_slots: Vec<String> = st
            .slots
            .iter()
            .filter(|s| s.node == node)
            .map(|s| s.name.clone())
            .collect();
        for idx in emptied {
            let slot = &st.slots[idx];
            crate::events_sched::emit_slot_open(&self.inner, &st, slot);
        }
        drop(st);
        self.inner.lb.invalidate_slots(&node_slots);
        self.inner.notify.notify_waiters();
    }

    /// Mark a node healthy again after probes succeed: its slots become
    /// placeable once more (they are empty, so they reload on demand).
    pub fn mark_node_up(&self, node: &str) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let changed = st.down_nodes.remove(node);
        if changed {
            crate::events_sched::emit_node(&self.inner, &st, NODE_UP, node, json!({}));
        }
        drop(st);
        if changed {
            self.inner.notify.notify_waiters();
        }
    }

    /// Invalidate one slot after a transport failure (issue #2). With no
    /// in-flight work the slot goes Empty immediately; with in-flight work
    /// it waits in Error until the last request releases, then release()
    /// empties it. The model is cleared either way so a healthy sibling can
    /// reload it. The task hold (held_by) is kept: invalidating a slot never
    /// releases its claim.
    pub fn invalidate_slot(&self, slot_name: &str) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = slot_by_name(&st, slot_name) else {
            return;
        };
        {
            let slot = &mut st.slots[idx];
            if slot.in_flight == 0 {
                slot.state = SlotState::Empty;
                slot.model = None;
                slot.api_model = None;
                slot.base_url = None;
                slot.shard_plan = None;
                slot.loaded_at = None;
            } else {
                slot.state = SlotState::Error;
            }
        }
        let slot = &st.slots[idx];
        if slot.state == SlotState::Empty {
            crate::events_sched::emit_slot_open(&self.inner, &st, slot);
        } else {
            crate::events_sched::emit_slot(
                &self.inner,
                &st,
                crate::events_sched::SLOT_ERROR,
                slot,
                json!({}),
            );
        }
        drop(st);
        self.inner.lb.invalidate_slot(slot_name);
        self.inner.notify.notify_waiters();
    }

    /// (slot name, node name) pairs for the health snapshot.
    pub fn health_slot_pairs(&self) -> Vec<(String, String)> {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.slots
            .iter()
            .map(|s| (s.name.clone(), s.node.clone()))
            .collect()
    }

    /// Immediately disable routing to a revoked paired worker and drop its
    /// scheduler slots (or keep active slots in `Error` state only while
    /// draining in-flight requests under `--in-flight drain`).
    pub fn remove_paired_node_slots(&self, node: &str, keep_busy_draining: bool) {
        let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.down_nodes.insert(node.to_string());
        st.disabled_nodes.insert(node.to_string());
        let mut removed_slots: Vec<String> = Vec::new();
        st.slots.retain_mut(|slot| {
            if slot.node == node {
                removed_slots.push(slot.name.clone());
                if keep_busy_draining && slot.in_flight > 0 {
                    slot.state = SlotState::Error;
                    true
                } else {
                    false
                }
            } else {
                if slot.shard_nodes.iter().any(|n| n == node) && slot.in_flight == 0 {
                    slot.state = SlotState::Empty;
                    slot.model = None;
                    slot.api_model = None;
                    slot.base_url = None;
                    slot.shard_plan = None;
                    slot.loaded_at = None;
                }
                true
            }
        });
        crate::sched_nodes::sync_node_meta(&cfg, &mut st);
        drop(st);
        drop(cfg);
        if !removed_slots.is_empty() {
            self.inner.lb.invalidate_slots(&removed_slots);
        }
        self.inner.notify.notify_waiters();
    }
}
