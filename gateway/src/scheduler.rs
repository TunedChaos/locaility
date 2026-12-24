// gateway/src/scheduler.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Slot states and per-model FIFO queues (spec 5), a port of the Python
//! Scheduler in src/locaility/gateway.py. Admin load/unload and idle
//! auto-unload live in sched_admin.rs.
//!
//! One std::sync::Mutex guards every mutable field; a tokio Notify wakes
//! waiters and every waiter also polls every 250 ms (mirroring the
//! reference's condition wait), so a missed notification can never wedge a
//! request. The mutex is never held across an await: loads and unloads run
//! in spawned tasks.
//!
//! Placement (spec 5.3): a ready slot with free capacity; else the smallest
//! empty slot that fits; else the least-recently-used evictable slot that
//! fits (evictable: in_flight 0 and its model has no waiters). Fairness
//! (spec 5.4): a load is deferred when another model's head ticket arrived
//! earlier, fits this very slot, and is waiting for placement. One load per
//! slot; a swap unloads the previous model first (spec 5.5). Load failure
//! empties the slot and fails every waiter of that model with 502 (spec
//! 5.6).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::config::Config;
#[cfg(test)]
use crate::config::ModelSpec;
use crate::controller::Controller;
use crate::error::GatewayError;

/// Admin operations wait this long for a slot to go idle (ADMIN_WAIT_S).
pub(crate) const ADMIN_WAIT_S: Duration = Duration::from_secs(120);

/// How often a waiter re-checks state, mirroring the reference's 0.25 s
/// condition wait.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// How often the admin idle wait re-checks (the reference waits 0.1 s).
pub(crate) const ADMIN_POLL_INTERVAL: Duration = Duration::from_millis(100);

static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

#[path = "scheduler_dispatch.rs"]
mod dispatch;
#[path = "scheduler_types.rs"]
mod types;

pub(crate) use dispatch::{
    allowed_by_pin, attribute_holds_to_nodes, evictable, node_label, pick_slot, ready_slot,
    slot_by_name,
};
use dispatch::{begin_load, cancel_queued_locked, try_dispatch, try_place, StartLoad};
use types::slot_from_cfg;
pub(crate) use types::{epoch_now, placeable, Inner, QueuedCancel, Slot, SlotState, State, Ticket};
pub use types::{CancelResult, Dispatch};

pub struct Scheduler {
    pub(crate) inner: Arc<Inner>,
}

impl Clone for Scheduler {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// Alias used by the protocol adapters (spec 3.1): the value acquire() hands
/// back that removes the queue ticket when dropped.
pub type SlotGuard = TicketGuard;

/// Removes a ticket from its queue when the acquire future completes or is
/// dropped (client disconnect, spec 5.8). Mirrors the reference's
/// `finally: self._discard(ticket)`.
pub struct TicketGuard {
    inner: Arc<Inner>,
    model: String,
    ticket_id: u64,
    request_id: Option<String>,
}

impl Drop for TicketGuard {
    fn drop(&mut self) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref req_id) = self.request_id {
            if st
                .queued_cancels
                .get(req_id)
                .is_some_and(|c| c.ticket_id == self.ticket_id)
            {
                st.queued_cancels.remove(req_id);
            }
        }
        if let Some(queue) = st.queues.get_mut(&self.model) {
            let before = queue.len();
            queue.retain(|ticket| ticket.id != self.ticket_id);
            if queue.is_empty() {
                st.queues.remove(&self.model);
                if before > 0 {
                    // Issue #34: disconnect or error path emptied the queue.
                    crate::events_sched::emit_queue_drained(&self.inner, &st, &self.model);
                }
            }
        }
    }
}

impl Scheduler {
    pub fn new(config: Arc<RwLock<Config>>, controller: Controller) -> Self {
        let hardware_profile = crate::hardware::cached_profile();
        let state = {
            let cfg = config.read().unwrap_or_else(|e| e.into_inner());
            let slots = cfg
                .slots
                .iter()
                .map(|slot| slot_from_cfg(slot, &hardware_profile))
                .collect();
            let mut state = State {
                slots,
                queues: BTreeMap::new(),
                model_in_flight: HashMap::new(),
                down_nodes: HashSet::new(),
                disabled_nodes: HashSet::new(),
                node_routing: BTreeMap::new(),
                queued_cancels: HashMap::new(),
                running_requests: HashSet::new(),
            };
            // Mirror the node routing metadata (issue #1) so weighted
            // dispatch, tag pins, and replica policies see the configured
            // weights, priorities, tags, and enabled flags from the first
            // request on.
            crate::sched_nodes::sync_node_meta(&cfg, &mut state);
            state
        };
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(state),
                notify: Notify::new(),
                controller,
                cfg: config,
                admin_lock: tokio::sync::Mutex::new(()),
                events: Mutex::new(None),
                node_caps: Arc::new(crate::hardware_caps::NodeCapabilities::new()),
            }),
        }
    }

    /// Acquire a slot for one request (spec 5.2): queue for the model in
    /// FIFO order, wait for placement, then dispatch. `task` is the
    /// X-LOCAILITY-Task id: the dispatched request claims its slot for the
    /// whole task (persistent holds). Raises the same errors
    /// as the reference: unknown model (404), too large (413), queue full
    /// (429), queue timeout (503), and load failure (502, stamped onto the
    /// ticket by the failing load). The returned guard removes the ticket
    /// when dropped, including on client disconnect (spec 5.8).
    ///
    /// When every slot that fits the model sits on a node already marked
    /// down (issue #2), the call fails immediately with 503
    /// `node_unavailable` instead of waiting out the queue timeout: the
    /// request would only time out behind dead nodes.
    pub async fn acquire(
        &self,
        model: &str,
        task: Option<&str>,
    ) -> Result<(Dispatch, TicketGuard), GatewayError> {
        self.acquire_inner(model, task, &[], None).await
    }

    /// Like [`Scheduler::acquire`] but the named slots are skipped while placing.
    #[cfg(test)]
    pub(crate) async fn acquire_excluding(
        &self,
        model: &str,
        task: Option<&str>,
        exclude: &[String],
    ) -> Result<(Dispatch, TicketGuard), GatewayError> {
        self.acquire_inner(model, task, exclude, None).await
    }

    /// Like [`Scheduler::acquire`] but registers `request_id` for atomic
    /// queued-prompt cancellation (issue #46).
    pub(crate) async fn acquire_excluding_with_request(
        &self,
        model: &str,
        task: Option<&str>,
        exclude: &[String],
        request_id: Option<&str>,
    ) -> Result<(Dispatch, TicketGuard), GatewayError> {
        self.acquire_inner(model, task, exclude, request_id).await
    }

    /// Cancel a queued request by `request_id` before dispatch (issue #46).
    pub fn cancel_queued(&self, request_id: &str, reason: &str) -> CancelResult {
        cancel_queued_locked(&self.inner, request_id, reason)
    }

    /// Remove a finished request id from the active-running set (issue #46).
    pub fn clear_running(&self, request_id: &str) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.running_requests.remove(request_id);
    }

    async fn acquire_inner(
        &self,
        model: &str,
        task: Option<&str>,
        exclude: &[String],
        request_id: Option<&str>,
    ) -> Result<(Dispatch, TicketGuard), GatewayError> {
        let (timeout, max_queue) = {
            let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
            if !cfg.models.contains_key(model) {
                return Err(GatewayError::unknown_model(format!(
                    "unknown model '{}'",
                    model
                )));
            }
            let mem = cfg.model_mem(model);
            let spec = cfg.models.get(model);
            // Fit check against the configured slots, split by health: a model
            // that fits only on down or disabled nodes (or only on excluded
            // slots that sit on them) fails fast with node_unavailable instead
            // of queueing behind dead nodes until the timeout (issues #1, #2).
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let reserves = cfg.reserves();
            let mut any_fit = false;
            let mut fits_elsewhere = false;
            let mut down_fit_nodes: Vec<String> = Vec::new();
            let mut blocked_cap: Option<crate::resources::HardwareCapacityError> = None;
            for slot in &st.slots {
                let device_ok =
                    spec.is_none_or(|m| crate::device::model_fits_device(&m.device, &slot.device));
                if !(device_ok && allowed_by_pin(&cfg, slot, spec)) {
                    continue;
                }
                let eff_mem = crate::hardware_caps::effective_slot_mem(
                    &self.inner.node_caps,
                    &reserves,
                    &st.slots,
                    slot,
                );
                if eff_mem < mem {
                    continue;
                }
                if let Some(cap_err) =
                    self.inner
                        .node_caps
                        .capacity_block_error(&slot.node, &slot.device, mem)
                {
                    if blocked_cap.is_none() {
                        blocked_cap = Some(cap_err);
                    }
                    continue;
                }
                any_fit = true;
                if placeable(&st, slot, exclude) {
                    fits_elsewhere = true;
                } else if (st.down_nodes.contains(&slot.node)
                    || st.disabled_nodes.contains(&slot.node))
                    && !down_fit_nodes.contains(&slot.node)
                {
                    down_fit_nodes.push(slot.node.clone());
                }
            }
            if !any_fit {
                if let Some(cap) = blocked_cap {
                    return Err(GatewayError::hardware_capacity(&cap));
                }
                return Err(GatewayError::too_large(format!(
                    "model '{}' needs {:.1} GiB; no matching slot fits",
                    model, mem
                )));
            }
            if !fits_elsewhere && !down_fit_nodes.is_empty() {
                return Err(GatewayError::node_unavailable(format!(
                    "model '{}' fits only on unavailable node(s): {}",
                    model,
                    down_fit_nodes.join(", ")
                )));
            }
            drop(st);
            (cfg.gateway.queue_timeout_s, cfg.gateway.max_queue)
        };
        let ticket_id = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
        let arrival = Instant::now();
        let req_id_owned = request_id.map(str::to_string);
        let mut cancel_rx: Option<tokio::sync::oneshot::Receiver<String>> = None;
        let deadline = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let queue = st.queues.entry(model.to_string()).or_default();
            if queue.len() >= max_queue {
                return Err(GatewayError::queue_full(format!(
                    "queue for model '{}' holds {} requests (max {})",
                    model,
                    queue.len(),
                    max_queue
                )));
            }
            queue.push_back(Ticket {
                id: ticket_id,
                arrival,
                error: None,
                request_id: req_id_owned.clone(),
            });
            if let Some(ref rid) = req_id_owned {
                let (tx, rx) = tokio::sync::oneshot::channel();
                st.queued_cancels.insert(
                    rid.clone(),
                    QueuedCancel {
                        model: model.to_string(),
                        ticket_id,
                        tx: Some(tx),
                    },
                );
                cancel_rx = Some(rx);
            }
            // Issue #34: a new waiter joins the FIFO.
            crate::events_sched::emit_enqueued(&self.inner, &st, model);
            tokio::time::Instant::now() + std::time::Duration::from_secs_f64(timeout)
        };
        // From here on the guard removes the ticket on every exit path,
        // including errors and a dropped future (client disconnect).
        let guard = TicketGuard {
            inner: Arc::clone(&self.inner),
            model: model.to_string(),
            ticket_id,
            request_id: req_id_owned,
        };
        self.inner.notify.notify_waiters();

        loop {
            if let Some(rx) = cancel_rx.as_mut() {
                if let Ok(reason) = rx.try_recv() {
                    return Err(GatewayError::prompt_cancelled(reason));
                }
            }
            // One pass over the shared state under the lock, then wait
            // outside it.
            enum Outcome {
                Dispatched(Dispatch),
                Failed(GatewayError),
                Retry(Option<Box<StartLoad>>),
            }
            let outcome = {
                let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
                let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let Some(queue) = st.queues.get(model) else {
                    if let Some(rx) = cancel_rx.as_mut() {
                        if let Ok(reason) = rx.try_recv() {
                            return Err(GatewayError::prompt_cancelled(reason));
                        }
                    }
                    // Only possible if an admin sweep removed the queue.
                    return Err(GatewayError::backend_error(format!(
                        "model '{}' is no longer available",
                        model
                    )));
                };
                let Some(pos) = queue.iter().position(|t| t.id == ticket_id) else {
                    if let Some(rx) = cancel_rx.as_mut() {
                        if let Ok(reason) = rx.try_recv() {
                            return Err(GatewayError::prompt_cancelled(reason));
                        }
                    }
                    return Err(GatewayError::backend_error(format!(
                        "model '{}' is no longer available",
                        model
                    )));
                };
                if let Some(error) = queue[pos].error.clone() {
                    Outcome::Failed(error)
                } else if pos == 0 {
                    // Only the head ticket dispatches and places, matching
                    // the reference's `queue[0] is ticket` gate.
                    let head_arrival = queue[0].arrival;
                    match try_dispatch(&mut st, model, ticket_id, head_arrival, task, exclude) {
                        Some(dispatch) => {
                            // The pop may have emptied the queue (issue #34).
                            if st.queues.get(model).is_some_and(VecDeque::is_empty) {
                                crate::events_sched::emit_queue_drained(&self.inner, &st, model);
                            }
                            Outcome::Dispatched(dispatch)
                        }
                        None => {
                            let start = try_place(
                                &cfg,
                                &self.inner.node_caps,
                                &mut st,
                                model,
                                head_arrival,
                                task,
                                exclude,
                            );
                            if let Some(start) = &start {
                                // try_place marked the slot Loading (issue #34).
                                crate::events_sched::emit_slot_loading(
                                    &self.inner,
                                    &st,
                                    &st.slots[start.slot_idx],
                                );
                            }
                            Outcome::Retry(start.map(Box::new))
                        }
                    }
                } else {
                    Outcome::Retry(None)
                }
            };
            match outcome {
                Outcome::Failed(error) => return Err(error),
                Outcome::Dispatched(dispatch) => {
                    return Ok((dispatch, guard));
                }
                Outcome::Retry(start) => {
                    if let Some(start) = start {
                        let model_name = model.to_string();
                        begin_load(&self.inner, *start, &model_name);
                    }
                    // Check the deadline before waiting (spec 5.2), then
                    // wait up to the poll interval or until woken.
                    let now = tokio::time::Instant::now();
                    if now >= deadline {
                        return Err(GatewayError::queue_timeout(format!(
                            "waited {:.1}s for model '{}'",
                            timeout, model
                        )));
                    }
                    let remaining = deadline.saturating_duration_since(now);
                    if let Some(rx) = cancel_rx.as_mut() {
                        tokio::select! {
                            res = rx => {
                                if let Ok(reason) = res {
                                    return Err(GatewayError::prompt_cancelled(reason));
                                }
                                cancel_rx = None;
                            }
                            _ = self.inner.notify.notified() => {}
                            _ = tokio::time::sleep(remaining.min(POLL_INTERVAL)) => {}
                        }
                    } else {
                        tokio::select! {
                            _ = self.inner.notify.notified() => {}
                            _ = tokio::time::sleep(remaining.min(POLL_INTERVAL)) => {}
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn mark_empty(&self, idx: usize) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.slots[idx].state = SlotState::Empty;
        st.slots[idx].model = None;
        st.slots[idx].loaded_at = None;
        // Issue #34: the slot is placeable again.
        let slot = &st.slots[idx];
        crate::events_sched::emit_slot_open(&self.inner, &st, slot);
    }

    /// Wake every waiter so it re-checks placement (used after a reload).
    pub fn wake(&self) {
        self.inner.notify.notify_waiters();
    }

    /// Finish one request that acquire() handed to slot_name (spec 5.2).
    pub fn release(&self, slot_name: &str) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = slot_by_name(&st, slot_name) else {
            return;
        };
        let model = st.slots[idx].model.clone();
        let node = st.slots[idx].node.clone();
        let node_down = st.down_nodes.contains(&node);
        {
            let slot = &mut st.slots[idx];
            slot.in_flight = slot.in_flight.saturating_sub(1);
            slot.last_used = Some(epoch_now());
            // Slots invalidated while requests were in flight (node died
            // mid-request, issue #2) wait in Error until the last request
            // finishes; Ready slots on down nodes likewise go Empty here, so
            // a recovered node reloads clean and a healthy sibling can take
            // over. Task holds (held_by) survive either way.
            if slot.in_flight == 0 && (slot.state == SlotState::Error || node_down) {
                slot.state = SlotState::Empty;
                slot.model = None;
                slot.api_model = None;
                slot.base_url = None;
                slot.loaded_at = None;
            }
        }
        // Issue #34: report what the release just settled into.
        {
            let slot = &st.slots[idx];
            if slot.in_flight == 0 {
                match slot.state {
                    SlotState::Ready => crate::events_sched::emit_slot_idle(&self.inner, &st, slot),
                    SlotState::Empty => crate::events_sched::emit_slot_open(&self.inner, &st, slot),
                    _ => {}
                }
            }
        }
        if let Some(model) = model {
            let count = st.model_in_flight.entry(model).or_insert(0);
            *count = count.saturating_sub(1);
        }
        drop(st);
        self.inner.notify.notify_waiters();
    }

    // -- persistent task holds ----------------------------------------------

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

    /// Drop every claim held by `task`, returning (slot_name, model) for
    /// each slot it held so callers can log or report them.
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
            // Issue #34: claims dropped, slots placeable for other tasks.
            crate::events_sched::emit_hold_released(&self.inner, &st, task, &freed);
        }
        drop(st);
        self.inner.notify.notify_waiters();
        freed
    }

    /// True when a slot that could run `model` is claimed by another task,
    /// so a request from `task` would block and belongs in the task queue.
    pub fn model_held_by_other(&self, model: &str, task: &str) -> bool {
        let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.slots.iter().any(|slot| {
            crate::hardware_caps::fits_model_live(&cfg, &self.inner.node_caps, &st, slot, model)
                && slot.held_by.as_deref().is_some_and(|h| h != task)
        })
    }

    /// Re-apply holds restored from the database at startup: (task, slot)
    /// pairs from TaskHolds::restore.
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

    // -- snapshots (spec 3.3) ----------------------------------------------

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

#[cfg(test)]
#[path = "scheduler_tests.rs"]
mod tests;
