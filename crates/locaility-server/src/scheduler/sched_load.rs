// crates/locaility-server/src/scheduler/sched_load.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Asynchronous background slot load/unload tasks, capacity failover marking,
//! and idle-slot wait loop for `sched_admin.rs`.

use std::collections::VecDeque;
use std::sync::Arc;

use crate::config::ModelSpec;
use crate::error::GatewayError;
use crate::scheduler::{epoch_now, Inner, SlotState, State, ADMIN_POLL_INTERVAL};

/// Load model into slot; the controller runs outside the lock. Any model
/// previously held by the slot is unloaded first (a swap, spec 5.5).
pub async fn run_load_with_origin(
    inner: Arc<Inner>,
    slot_idx: usize,
    model: String,
    spec: ModelSpec,
    previous: Option<String>,
    slot_name: String,
    is_admin: bool,
) {
    let mut load_guard =
        crate::sched_load_guard::SlotLoadingGuard::new(Arc::clone(&inner), slot_idx);
    let mut error = None;
    let mut outcome = None;
    if let Some(prev) = previous.as_deref() {
        if prev != model {
            inner.lb.invalidate_slot(&slot_name);
            inner.controller.unload(prev, &slot_name).await;
        }
    }
    if !crate::sched_load_guard::has_active_waiters_or_admin(&inner, &model, is_admin) {
        return;
    }
    crate::sharding::co_tenancy::evict_conflicting_idle_slots(&inner, slot_idx).await;
    let load_started = std::time::Instant::now();
    match crate::sched_load_guard::load_with_disconnect_watch(
        &inner, &model, &spec, &slot_name, is_admin,
    )
    .await
    {
        crate::sched_load_guard::WatchedLoadOutcome::WaitersDisconnected => return,
        crate::sched_load_guard::WatchedLoadOutcome::Loaded(Ok(loaded)) => {
            inner.lb.record_load_ms(
                &slot_name,
                &model,
                load_started.elapsed().as_secs_f64() * 1000.0,
            );
            outcome = Some(loaded);
        }
        crate::sched_load_guard::WatchedLoadOutcome::Loaded(Err(e)) => error = Some(e),
    }
    {
        let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        match (error, outcome) {
            (None, Some(loaded)) => {
                {
                    let slot = &mut st.slots[slot_idx];
                    slot.state = SlotState::Ready;
                    slot.base_url = Some(loaded.base_url);
                    slot.api_model = loaded.api_model;
                    slot.shard_plan = loaded.shard_plan;
                    slot.loaded_at = Some(epoch_now());
                    slot.last_error = None;
                }
                crate::events_sched::emit_slot_ready(&inner, &st, &st.slots[slot_idx]);
            }
            (err, _) => {
                let failed_node = st.slots[slot_idx].node.clone();
                let is_sharded = !st.slots[slot_idx].shard_nodes.is_empty();
                let (is_capacity, detail, gw_error) =
                    crate::sched_load_guard::classify_load_failure(
                        &inner,
                        &failed_node,
                        is_sharded,
                        &model,
                        err,
                    );
                {
                    st.slots[slot_idx].state = SlotState::Error;
                    crate::events_sched::emit_slot(
                        &inner,
                        &st,
                        crate::events_sched::SLOT_ERROR,
                        &st.slots[slot_idx],
                        detail,
                    );
                    let slot = &mut st.slots[slot_idx];
                    slot.model = None;
                    slot.base_url = None;
                    slot.api_model = None;
                    slot.shard_plan = None;
                    slot.loaded_at = None;
                    slot.last_error = Some(gw_error.clone());
                }
                st.slots[slot_idx].state = SlotState::Empty;
                let has_failover = is_capacity && {
                    let cfg = inner.cfg.read().unwrap_or_else(|e| e.into_inner());
                    crate::hardware_caps_fleet::has_other_fitting_slot(
                        &cfg,
                        &inner.node_caps,
                        &st,
                        &model,
                        slot_idx,
                    )
                };
                if has_failover {
                    eprintln!(
                        "locaility-gateway: node '{failed_node}' lacks hardware capacity for '{model}'; failing over to another healthy node"
                    );
                } else {
                    fail_model_waiters(&mut st, &model, gw_error);
                }
                let slot = &st.slots[slot_idx];
                crate::events_sched::emit_slot_open(&inner, &st, slot);
            }
        }
    }
    load_guard.disarm();
    inner.notify.notify_waiters();
}

/// Unload whatever the slot holds; the controller runs outside the lock.
pub async fn run_unload(
    inner: Arc<Inner>,
    slot_idx: usize,
    model: Option<String>,
    slot_name: String,
) {
    inner
        .controller
        .unload_or_reap(model.as_deref(), &slot_name)
        .await;
    inner.lb.invalidate_slot(&slot_name);
    {
        let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        {
            let slot = &mut st.slots[slot_idx];
            slot.model = None;
            slot.base_url = None;
            slot.api_model = None;
            slot.shard_plan = None;
            slot.state = SlotState::Empty;
            slot.loaded_at = None;
        }
        crate::events_sched::emit_slot_open(&inner, &st, &st.slots[slot_idx]);
    }
    inner.notify.notify_waiters();
}

fn fail_model_waiters(st: &mut State, model: &str, error: GatewayError) {
    if let Some(queue) = st.queues.get_mut(model) {
        for ticket in queue.iter_mut() {
            ticket.error = Some(error.clone());
        }
    }
}

/// Wait until slot `idx` is idle: not loading or unloading, no in-flight
/// work, and no queue for its model. Returns false on timeout.
pub(super) async fn wait_idle(
    inner: &Arc<Inner>,
    idx: usize,
    deadline: tokio::time::Instant,
) -> bool {
    loop {
        let idle = {
            let st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let slot = &st.slots[idx];
            let state_ok = slot.state != SlotState::Loading && slot.state != SlotState::Unloading;
            let queue_empty = match slot.model.as_deref() {
                Some(model) => st.queues.get(model).is_none_or(VecDeque::is_empty),
                None => true,
            };
            state_ok && slot.in_flight == 0 && queue_empty
        };
        if idle {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::select! {
            _ = inner.notify.notified() => {}
            _ = tokio::time::sleep(ADMIN_POLL_INTERVAL) => {}
        }
    }
}
