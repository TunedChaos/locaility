// crates/locaility-server/src/scheduler/scheduler_holds.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Persistent task slot-hold claims, prefix releases, and startup hold restoration
//! for `Scheduler`.

use super::{same_or_sibling_task, slot_by_name, Scheduler, SlotState};

impl Scheduler {
    /// Atomically claim idle slots for `task` without loading a model (used by
    /// `POST /admin/tasks/{id}/hold` so exclusive GPU jobs like `llama-bench`
    /// do not race against incoming inference loads).
    pub fn claim_idle_slots(
        &self,
        task: &str,
        requested: Option<&[String]>,
        local_only: bool,
    ) -> Result<Vec<(String, Option<String>)>, String> {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let is_local = |node: &str| node.trim().is_empty() || node.eq_ignore_ascii_case("local");
        let indices: Vec<usize> = match requested {
            Some(names) if !names.is_empty() => {
                let mut out = Vec::with_capacity(names.len());
                for name in names {
                    let idx =
                        slot_by_name(&st, name).ok_or_else(|| format!("unknown slot '{name}'"))?;
                    if local_only && !is_local(&st.slots[idx].node) {
                        return Err(format!("slot '{name}' is not a local slot"));
                    }
                    if !out.contains(&idx) {
                        out.push(idx);
                    }
                }
                out
            }
            _ => st
                .slots
                .iter()
                .enumerate()
                .filter(|(_, s)| !local_only || is_local(&s.node))
                .map(|(idx, _)| idx)
                .collect(),
        };
        if indices.is_empty() {
            return Err("no matching slots available to hold".to_string());
        }
        for &idx in &indices {
            let slot = &st.slots[idx];
            if slot.in_flight > 0 || !matches!(slot.state, SlotState::Empty | SlotState::Ready) {
                return Err(format!(
                    "slot '{}' is busy (state={:?}, in_flight={})",
                    slot.name, slot.state, slot.in_flight
                ));
            }
            if let Some(other) = slot.held_by.as_deref() {
                if other != task {
                    return Err(format!("slot '{}' is already held by '{other}'", slot.name));
                }
            }
        }
        let mut claimed = Vec::with_capacity(indices.len());
        for idx in indices {
            let slot = &mut st.slots[idx];
            slot.held_by = Some(task.to_string());
            claimed.push((slot.name.clone(), slot.model.clone()));
        }
        Ok(claimed)
    }

    /// Claim `slot_name` for `task` (bind-on-dispatch). A no-op when the
    /// slot is already claimed by another task.
    pub fn set_slot_held(&self, slot_name: &str, task: &str) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = slot_by_name(&st, slot_name) else {
            return;
        };
        match &st.slots[idx].held_by {
            Some(held) if held != task => {}
            _ => st.slots[idx].held_by = Some(task.to_string()),
        }
    }

    /// Drop every claim held by `task`, returning `(slot_name, model)` for each slot.
    pub fn release_task_hold(&self, task: &str) -> Vec<(String, Option<String>)> {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut freed = Vec::new();
        for slot in &mut st.slots {
            if slot.held_by.as_deref() == Some(task) {
                slot.held_by = None;
                freed.push((slot.name.clone(), slot.model.clone()));
            }
        }
        if !freed.is_empty() {
            crate::events_sched::emit_hold_released(&self.inner, &st, task, &freed);
        }
        drop(st);
        self.inner.notify.notify_waiters();
        freed
    }

    /// Drop claims held by `task_or_batch` or any `<task_or_batch>:<subtask>` sibling.
    pub fn release_task_hold_prefix(&self, task_or_batch: &str) -> Vec<(String, Option<String>)> {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut freed = Vec::new();
        for slot in &mut st.slots {
            let matches = slot.held_by.as_deref().is_some_and(|h| {
                h == task_or_batch
                    || h.strip_prefix(task_or_batch)
                        .is_some_and(|rest| rest.starts_with(':'))
            });
            if matches {
                slot.held_by = None;
                freed.push((slot.name.clone(), slot.model.clone()));
            }
        }
        if !freed.is_empty() {
            crate::events_sched::emit_hold_released(&self.inner, &st, task_or_batch, &freed);
        }
        drop(st);
        self.inner.notify.notify_waiters();
        freed
    }

    /// True when a slot that could run `model` is claimed by an unrelated task.
    pub fn model_held_by_other(&self, model: &str, task: &str) -> bool {
        let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.slots.iter().any(|slot| {
            crate::hardware_caps_fleet::fits_model_live(
                &cfg,
                &self.inner.node_caps,
                &st,
                slot,
                model,
            ) && slot
                .held_by
                .as_deref()
                .is_some_and(|h| !same_or_sibling_task(h, task))
        })
    }

    /// Return the slot name currently claimed in memory by `task` (exact match).
    pub fn held_slot_for_task(&self, task: &str) -> Option<String> {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.slots
            .iter()
            .find(|s| s.held_by.as_deref() == Some(task))
            .map(|s| s.name.clone())
    }

    /// Re-apply holds restored from the database at startup.
    pub fn restore_holds(&self, holds: &[(String, String)]) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        for (task, slot_name) in holds {
            let Some(idx) = slot_by_name(&st, slot_name) else {
                continue;
            };
            match &st.slots[idx].held_by {
                Some(held) if held != task => {}
                _ => st.slots[idx].held_by = Some(task.clone()),
            }
        }
    }
}
