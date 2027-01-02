// crates/locaility-server/src/scheduler/sched_admin.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Admin and reaper slot operations (spec 3.3): admin load/unload and idle
//! auto-unload, split out of scheduler.rs to keep both files small.
//!
//! Admin operations serialize on the scheduler's admin lock, wait for the
//! target slot to go idle (ADMIN_WAIT_S), then run the load or unload outside
//! the state lock. The idle reaper uses the same lock and the same evictable
//! rule (no in-flight work, no waiters for the model), so it never cuts off
//! active work.

use std::sync::{Arc, MutexGuard};

use serde_json::{json, Value};

use crate::error::GatewayError;
use crate::scheduler::{
    epoch_now, evictable, pick_slot, ready_slot, slot_by_name, Scheduler, Slot, SlotState, State,
    ADMIN_WAIT_S,
};

#[path = "sched_load.rs"]
mod sched_load;
use sched_load::wait_idle;
pub use sched_load::{run_load_with_origin, run_unload};

/// Whether a slot is due for idle reaping (issue #27): the slot's own
/// `idle_timeout_s` overrides the gateway-level default, `keep_warm` slots
/// are never reaped, and an effective timeout of 0 disables reaping for that
/// slot.
pub fn idle_reap_due(slot: &Slot, gateway_default: u64, now: f64) -> bool {
    if slot.keep_warm {
        return false;
    }
    let timeout = slot.idle_timeout_s.unwrap_or(gateway_default);
    timeout > 0
        && slot.state == SlotState::Ready
        && slot.idle_for_s(now).is_some_and(|idle| idle >= timeout)
}

/// Load a model now, waiting until the target slot is idle. Serialized by
/// the admin lock so two admin loads cannot race (the reference's
/// `_admin_lock`).
impl Scheduler {
    pub async fn admin_load(
        &self,
        model: &str,
        slot_name: Option<&str>,
    ) -> Result<Value, GatewayError> {
        let guard = self.inner.admin_lock.lock().await;
        if !{
            let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
            cfg.models.contains_key(model)
        } {
            return Err(GatewayError::unknown_model(format!(
                "unknown model '{}'",
                model
            )));
        }
        let deadline = tokio::time::Instant::now() + ADMIN_WAIT_S;
        let entry = {
            let idx = {
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                match slot_name {
                    Some(name) => {
                        let idx = slot_by_name(&st, name).ok_or_else(|| {
                            GatewayError::unknown_model(format!("unknown slot '{}'", name))
                        })?;
                        if st.slots[idx].model.as_deref() == Some(model)
                            && st.slots[idx].state == SlotState::Ready
                        {
                            return Ok(st.slots[idx].entry());
                        }
                        let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
                        if !crate::hardware_caps_fleet::fits_model_live(
                            &cfg,
                            &self.inner.node_caps,
                            &st,
                            &st.slots[idx],
                            model,
                        ) {
                            return Err(GatewayError::too_large(format!(
                                "slot '{}' cannot fit or is not pinned for model '{}'",
                                name, model
                            )));
                        }
                        idx
                    }
                    None => {
                        if let Some(idx) = ready_slot(&st, model) {
                            return Ok(st.slots[idx].entry());
                        }
                        self.pick_slot_for_admin(&st, model)?
                    }
                }
            };
            // Issue #65: block new local GPU loads when the UPS is on battery.
            {
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let slot = &st.slots[idx];
                let is_local_gpu =
                    (slot.node.is_empty() || slot.node == "local") && slot.device != "cpu";
                if is_local_gpu {
                    if let Some(reason) = crate::energy::ups_load_block_reason() {
                        return Err(GatewayError::backend_error(reason));
                    }
                }
            }
            // Wait for the slot to go idle before touching it. The state lock
            // is released across the wait: wait_idle re-locks on each poll.
            let slot_label = {
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.slots[idx].name.clone()
            };
            if !wait_idle(&self.inner, idx, deadline).await {
                return Err(GatewayError::backend_error(format!(
                    "slot '{}' stayed busy; admin load of '{}' gave up",
                    slot_label, model
                )));
            }
            let spec = {
                let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
                cfg.models.get(model).expect("checked above").clone()
            };
            let (previous, slot_name) = {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let previous;
                {
                    let slot = &mut st.slots[idx];
                    previous = slot.model.clone();
                    slot.state = SlotState::Loading;
                    slot.model = Some(model.to_string());
                    slot.api_model = None;
                    slot.base_url = None;
                    slot.last_error = None;
                }
                // Issue #34: the admin load starts here.
                crate::events_sched::emit_slot_loading(&self.inner, &st, &st.slots[idx]);
                (previous, st.slots[idx].name.clone())
            };
            let handle = tokio::spawn(run_load_with_origin(
                Arc::clone(&self.inner),
                idx,
                model.to_string(),
                spec,
                previous,
                slot_name,
                true,
            ));
            // Once SlotState::Loading is committed, drop admin_lock so distinct
            // slots can load concurrently while wait_idle and idle_reap_due still
            // serialize against Loading slots.
            drop(guard);
            match handle.await {
                Ok(()) => {}
                Err(_) => self.mark_empty(idx),
            }
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.slots[idx].state != SlotState::Ready {
                return Err(st.slots[idx].last_error.clone().unwrap_or_else(|| {
                    GatewayError::backend_error(format!("admin load of model '{}' failed", model))
                }));
            }
            let reserves = self
                .inner
                .cfg
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .reserves();
            let eff = crate::hardware_caps_fleet::effective_slot_mem(
                &self.inner.node_caps,
                &reserves,
                &st.slots,
                &st.slots[idx],
            );
            st.slots[idx].entry_with_memory(eff)
        };
        Ok(entry)
    }

    /// Load multiple `(model, slot)` assignments concurrently across distinct slots.
    pub async fn admin_load_parallel(
        &self,
        pairs: &[(String, String)],
    ) -> Vec<(String, String, Result<Value, GatewayError>)> {
        futures_util::future::join_all(pairs.iter().map(|(model, slot)| async move {
            let res = self.admin_load(model, Some(slot.as_str())).await;
            (model.clone(), slot.clone(), res)
        }))
        .await
    }

    /// Slot choice for an admin load: the normal placement choice first,
    /// else the smallest fitting slot even when it is not evictable (the
    /// reference then waits for that slot to go idle). TooLarge when no
    /// slot fits at all.
    fn pick_slot_for_admin(
        &self,
        st: &MutexGuard<'_, State>,
        model: &str,
    ) -> Result<usize, GatewayError> {
        let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
        let mem = cfg.model_mem(model);
        // Admin loads carry no task: slots claimed by tasks stay off limits
        // for the normal placement choice. Slots on down nodes are skipped
        // too; an explicit --slot still targets them (operator override).
        if let Some(idx) = pick_slot(&cfg, &self.inner.node_caps, st, model, None, &[]) {
            return Ok(idx);
        }
        let fitting: Vec<usize> = st
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| {
                crate::hardware_caps_fleet::fits_model_live(
                    &cfg,
                    &self.inner.node_caps,
                    st,
                    slot,
                    model,
                )
            })
            .map(|(idx, _)| idx)
            .collect();
        if fitting.is_empty() {
            return Err(GatewayError::too_large(format!(
                "model '{}' needs {:.1} GiB; no matching slot fits",
                model, mem
            )));
        }
        Ok(fitting
            .into_iter()
            .min_by(|&a, &b| st.slots[a].memory_gib.total_cmp(&st.slots[b].memory_gib))
            .unwrap())
    }

    /// Cooperative unload: unload only the targeted slots that no other task
    /// or agent is using (see contention.rs). Busy or recently used slots are
    /// kept and reported instead of waited on, so the call returns promptly
    /// and never unloads a model right after another user finishes a request.
    /// Returns (slot entries, kept entries with reasons).
    pub async fn admin_unload_cooperative(
        &self,
        model: Option<&str>,
        slot_name: Option<&str>,
        all: bool,
        caller: &crate::contention::Caller,
    ) -> Result<(Vec<Value>, Vec<Value>), GatewayError> {
        let _guard = self.inner.admin_lock.lock().await;
        let gateway_idle_s = self
            .inner
            .cfg
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .gateway
            .idle_timeout_s;
        let targets: Vec<usize> = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if all {
                (0..st.slots.len()).collect()
            } else if let Some(name) = slot_name {
                vec![slot_by_name(&st, name)
                    .ok_or_else(|| GatewayError::unknown_model(format!("unknown slot '{name}'")))?]
            } else if let Some(model) = model {
                st.slots
                    .iter()
                    .enumerate()
                    .filter(|(_, slot)| slot.model.as_deref() == Some(model))
                    .map(|(idx, _)| idx)
                    .collect()
            } else {
                return Err(GatewayError::invalid_request("need model, slot, or all"));
            }
        };
        let mut entries = Vec::new();
        let mut kept = Vec::new();
        for idx in targets {
            let empty_action = {
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.slots[idx].model.is_none() {
                    let orphan_slot = if st.slots[idx].state == SlotState::Empty {
                        Some(st.slots[idx].name.clone())
                    } else {
                        None
                    };
                    Some(orphan_slot)
                } else {
                    None
                }
            };
            if let Some(orphan_slot) = empty_action {
                if let Some(sname) = orphan_slot {
                    self.inner.controller.unload_or_reap(None, &sname).await;
                }
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                entries.push(st.slots[idx].entry());
                continue;
            }
            let decision = {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.slots[idx].model.is_none() {
                    entries.push(st.slots[idx].entry());
                    continue;
                }
                let queued = st.slots[idx]
                    .model
                    .as_deref()
                    .is_some_and(|m| st.queues.get(m).is_some_and(|q| !q.is_empty()));
                let reason = crate::contention::keep_reason(
                    &st.slots[idx],
                    queued,
                    caller,
                    gateway_idle_s,
                    crate::contention::now(),
                );
                match reason {
                    Some(reason) => {
                        kept.push(json!({
                            "slot": st.slots[idx].name,
                            "model": st.slots[idx].model,
                            "reason": reason,
                            "held_by": st.slots[idx].held_by,
                            "last_agent": st.slots[idx].last_agent,
                        }));
                        continue;
                    }
                    None => {
                        let slot = &mut st.slots[idx];
                        let names = (slot.model.clone(), slot.name.clone());
                        slot.state = SlotState::Unloading;
                        names
                    }
                }
            };
            let handle = tokio::spawn(run_unload(
                Arc::clone(&self.inner),
                idx,
                decision.0,
                decision.1,
            ));
            let _ = handle.await;
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            entries.push(st.slots[idx].entry());
        }
        Ok((entries, kept))
    }

    /// Unload once the target slots are idle; queued work stays queued.
    /// `all` unloads every loaded slot; `slot_name` one slot; otherwise the
    /// model's slots.
    pub async fn admin_unload(
        &self,
        model: Option<&str>,
        slot_name: Option<&str>,
        all: bool,
    ) -> Result<Vec<Value>, GatewayError> {
        let _guard = self.inner.admin_lock.lock().await;
        let deadline = tokio::time::Instant::now() + ADMIN_WAIT_S;
        let mut entries = Vec::new();
        // Collect the target slot indices under the lock first.
        let targets: Vec<usize> = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if all {
                (0..st.slots.len()).collect()
            } else if let Some(name) = slot_name {
                vec![slot_by_name(&st, name).ok_or_else(|| {
                    GatewayError::unknown_model(format!("unknown slot '{}'", name))
                })?]
            } else if let Some(model) = model {
                if !{
                    let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
                    cfg.models.contains_key(model)
                } {
                    return Err(GatewayError::unknown_model(format!(
                        "unknown model '{}'",
                        model
                    )));
                }
                st.slots
                    .iter()
                    .enumerate()
                    .filter(|(_, slot)| slot.model.as_deref() == Some(model))
                    .map(|(idx, _)| idx)
                    .collect()
            } else {
                return Err(GatewayError::invalid_request("need model, slot, or all"));
            }
        };
        for idx in targets {
            // Slots that hold nothing are returned as-is after reaping any orphaned local backend.
            let empty_action = {
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.slots[idx].model.is_none() {
                    let orphan_slot = if st.slots[idx].state == SlotState::Empty {
                        Some(st.slots[idx].name.clone())
                    } else {
                        None
                    };
                    Some(orphan_slot)
                } else {
                    None
                }
            };
            if let Some(orphan_slot) = empty_action {
                if let Some(sname) = orphan_slot {
                    self.inner.controller.unload_or_reap(None, &sname).await;
                }
                if !all {
                    let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    entries.push(st.slots[idx].entry());
                }
                continue;
            }
            if !wait_idle(&self.inner, idx, deadline).await {
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                return Err(GatewayError::backend_error(format!(
                    "slot '{}' stayed busy; admin unload gave up",
                    st.slots[idx].name
                )));
            }
            let (model_name, slot_name) = {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let model_name = st.slots[idx].model.clone();
                let slot = &mut st.slots[idx];
                slot.state = SlotState::Unloading;
                (model_name, slot.name.clone())
            };
            let handle = tokio::spawn(run_unload(
                Arc::clone(&self.inner),
                idx,
                model_name,
                slot_name,
            ));
            let _ = handle.await;
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            entries.push(st.slots[idx].entry());
        }
        Ok(entries)
    }

    /// Unload Ready slots idle for at least their effective idle timeout
    /// (`idle_timeout_s` seconds is the gateway-level default; a slot's own
    /// `idle_timeout_s` overrides it and `keep_warm` slots are never
    /// reaped). Returns the names of the slots unloaded. Serialized with
    /// admin load/unload, and each slot is re-verified under the lock before
    /// it is marked Unloading, so in-flight work and queued requests are
    /// never cut off.
    pub async fn unload_idle_slots(&self, idle_timeout_s: u64) -> Vec<String> {
        let _guard = self.inner.admin_lock.lock().await;
        let targets: Vec<usize> = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = epoch_now();
            st.slots
                .iter()
                .enumerate()
                .filter(|(_, slot)| {
                    idle_reap_due(slot, idle_timeout_s, now) && evictable(&st, slot)
                })
                .map(|(idx, _)| idx)
                .collect()
        };
        let mut unloaded = Vec::new();
        for idx in targets {
            // Re-verify under the lock: state may have changed while this
            // task waited for the admin lock.
            let (model_name, slot_name) = {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let idle_ok = {
                    let slot = &st.slots[idx];
                    idle_reap_due(slot, idle_timeout_s, epoch_now()) && evictable(&st, slot)
                };
                if !idle_ok {
                    continue;
                }
                let slot = &mut st.slots[idx];
                slot.state = SlotState::Unloading;
                (slot.model.clone(), slot.name.clone())
            };
            let handle = tokio::spawn(run_unload(
                Arc::clone(&self.inner),
                idx,
                model_name,
                slot_name.clone(),
            ));
            let _ = handle.await;
            unloaded.push(slot_name);
        }
        unloaded
    }

    /// Wake queued waiters (e.g. after UPS line power returns).
    pub fn notify_waiters(&self) {
        self.inner.notify.notify_waiters();
    }

    /// Unload loaded local slots when the UPS switches to battery power (issue #65).
    /// When `immediate` is false, waits cleanly for in-flight work to finish; when
    /// true (low battery), unloads without waiting.
    pub async fn unload_local_for_ups(&self, immediate: bool) -> Vec<String> {
        let _guard = self.inner.admin_lock.lock().await;
        let deadline = tokio::time::Instant::now() + ADMIN_WAIT_S;
        let targets: Vec<usize> = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.slots
                .iter()
                .enumerate()
                .filter(|(_, slot)| {
                    (slot.node.is_empty() || slot.node == "local")
                        && slot.model.is_some()
                        && slot.state != SlotState::Empty
                })
                .map(|(idx, _)| idx)
                .collect()
        };
        let mut unloaded = Vec::new();
        for idx in targets {
            if !immediate && !wait_idle(&self.inner, idx, deadline).await {
                continue;
            }
            let (model_name, slot_name) = {
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.slots[idx].model.is_none() {
                    continue;
                }
                let slot = &mut st.slots[idx];
                slot.state = SlotState::Unloading;
                (slot.model.clone(), slot.name.clone())
            };
            let handle = tokio::spawn(run_unload(
                Arc::clone(&self.inner),
                idx,
                model_name,
                slot_name.clone(),
            ));
            let _ = handle.await;
            unloaded.push(slot_name);
        }
        unloaded
    }
}
