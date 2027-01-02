// gateway/src/scheduler/scheduler_dispatch.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Slot placement, eviction, pin enforcement, fairness deferral, and load dispatch for `crate::scheduler`.

use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Value};

use crate::config::{Config, ModelSpec};

use super::types::{
    epoch_now, placeable, slot_matches_target, usable_for, Dispatch, Inner, Slot, SlotState, State,
};
use super::Scheduler;

// -- helpers; the caller holds the state mutex -----------------------------

/// A slot accepts the model when no pin is set, when a pin names the slot or
/// its node ("node:<name>"), when a "device:cpu"/"device:gpu" pin matches the
/// slot's effective device (issue #27), or when a "tag:<tag>" pin matches one
/// of the node's configured tags (issue #1).
pub(crate) fn allowed_by_pin(cfg: &Config, slot: &Slot, spec: Option<&ModelSpec>) -> bool {
    crate::sched_nodes::pin_matches_slot(cfg, &slot.name, &slot.node, &slot.device, &[], spec)
}

/// The node label shown for a slot in the queue snapshot and in task-hold
/// attribution (issue #51): "local" when the slot has no configured node.
/// Shared with the Scheduler::slot_node failover method in node_health.rs.
pub(crate) fn node_label(slot: &Slot) -> String {
    if slot.node.is_empty() {
        "local".to_string()
    } else {
        slot.node.clone()
    }
}

/// Attribute each task hold to the node its slot lives on (issue #51): every
/// hold entry gains a "node" field. Shared by GET /admin/queue and the
/// dashboard snapshot so both report the same shape. A hold whose slot is
/// unknown to the scheduler is attributed to "local".
pub(crate) fn attribute_holds_to_nodes(sched: &Scheduler, holds: Vec<Value>) -> Vec<Value> {
    let cfg = sched.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
    holds
        .into_iter()
        .map(|mut hold| {
            let slot = hold
                .get("slot")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let model = hold
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string);
            let slot_dev = sched.slot_device(&slot);
            let (exec_mode, runtime) = crate::mode_display::slot_mode_and_runtime(
                &cfg,
                &slot,
                &slot_dev,
                model.as_deref(),
            );
            hold["node"] = json!(sched.slot_node(&slot));
            hold["execution_mode"] = json!(exec_mode);
            hold["runtime"] = json!(runtime);
            hold
        })
        .collect()
}

pub(crate) fn ready_slot(st: &State, model: &str) -> Option<usize> {
    st.slots
        .iter()
        .position(|s| s.model.as_deref() == Some(model) && s.state == SlotState::Ready)
}

pub(super) fn ready_slots(
    st: &State,
    model: &str,
    task: Option<&str>,
    exclude: &[String],
) -> Vec<usize> {
    st.slots
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s.model.as_deref() == Some(model)
                && s.state == SlotState::Ready
                && usable_for(s, task)
                && placeable(st, s, exclude)
        })
        .map(|(idx, _)| idx)
        .collect()
}

pub(super) fn loading_slot(st: &State, model: &str) -> Option<usize> {
    st.slots
        .iter()
        .position(|s| s.model.as_deref() == Some(model) && s.state == SlotState::Loading)
}

pub(crate) fn slot_by_name(st: &State, name: &str) -> Option<usize> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(exact) = st.slots.iter().position(|s| s.name == trimmed) {
        return Some(exact);
    }
    let mut matched: Option<usize> = None;
    for (idx, s) in st.slots.iter().enumerate() {
        if crate::slot_identity::matches_entity_ref(&s.name, &s.uuid, trimmed) {
            if matched.is_some() {
                return None;
            }
            matched = Some(idx);
        }
    }
    matched
}

/// A slot is evictable when it has no in-flight work and its model has no
/// waiting requests (spec 5.3).
pub(crate) fn evictable(st: &State, slot: &Slot) -> bool {
    if slot.in_flight != 0 {
        return false;
    }
    match slot.model.as_deref() {
        Some(model) => !st.queues.get(model).is_some_and(|queue| !queue.is_empty()),
        None => true,
    }
}

/// Smallest empty fitting slot, else the least-recently-used evictable ready
/// slot that fits. Slots claimed by another task stay off limits; a slot the
/// task itself holds is preferred so the task keeps its claim. Empty slots
/// are chosen by the model's replica placement policy (issue #1). Slots on
/// down or disabled nodes and explicitly excluded slots (failover) are never
/// chosen.
pub(crate) fn pick_slot(
    cfg: &Config,
    caps: &crate::hardware_caps::NodeCapabilities,
    st: &State,
    model: &str,
    task: Option<&str>,
    exclude: &[String],
) -> Option<usize> {
    pick_slot_targeted(cfg, caps, st, model, task, exclude, None)
}

fn target_has_healthy_fit(
    cfg: &Config,
    caps: &crate::hardware_caps::NodeCapabilities,
    st: &State,
    model: &str,
    task: Option<&str>,
    exclude: &[String],
    hint: Option<&crate::lb::RoutingHint>,
) -> bool {
    if !hint.is_some_and(crate::lb::RoutingHint::has_target) {
        return false;
    }
    st.slots.iter().any(|slot| {
        slot_matches_target(slot, hint)
            && crate::hardware_caps_fleet::fits_model_live(cfg, caps, st, slot, model)
            && usable_for(slot, task)
            && placeable(st, slot, exclude)
            && !crate::sharding::co_tenancy::blocked_by_co_tenancy(st, slot, task)
    })
}

pub(crate) fn pick_slot_targeted(
    cfg: &Config,
    caps: &crate::hardware_caps::NodeCapabilities,
    st: &State,
    model: &str,
    task: Option<&str>,
    exclude: &[String],
    hint: Option<&crate::lb::RoutingHint>,
) -> Option<usize> {
    let restrict_target = target_has_healthy_fit(cfg, caps, st, model, task, exclude, hint);
    if hint.is_some_and(|h| h.has_target() && h.strict_pin) && !restrict_target {
        return None;
    }
    let fits_idx: Vec<usize> = st
        .slots
        .iter()
        .enumerate()
        .filter(|(_, slot)| {
            (!restrict_target || slot_matches_target(slot, hint))
                && crate::hardware_caps_fleet::fits_model_live(cfg, caps, st, slot, model)
                && usable_for(slot, task)
                && placeable(st, slot, exclude)
                && !crate::sharding::co_tenancy::blocked_by_co_tenancy(st, slot, task)
        })
        .map(|(idx, _)| idx)
        .collect();
    // Own-claimed slots sort first, then single-node Mode A slots before
    // Mode B cross-node sharded slots, then the model's replica placement policy
    // (issue #1): the policy key, the node's weighted load ratio, and finally
    // smallest memory, which keeps single-node behavior identical.
    let policy = cfg
        .models
        .get(model)
        .map_or("spread", |m| m.replica_policy.as_str());
    let empty: Vec<usize> = fits_idx
        .iter()
        .copied()
        .filter(|&idx| st.slots[idx].state == SlotState::Empty)
        .collect();
    if let Some(idx) = empty.into_iter().min_by(|&a, &b| {
        let own = |i: usize| st.slots[i].held_by.as_deref() == task && task.is_some();
        let sharded = |i: usize| !st.slots[i].shard_nodes.is_empty();
        own(b)
            .cmp(&own(a))
            .then_with(|| sharded(a).cmp(&sharded(b)))
            .then_with(|| {
                crate::sched_nodes::replica_rank(st, policy, model, &st.slots[a], &st.slots[b])
            })
    }) {
        return Some(idx);
    }
    let candidates: Vec<usize> = fits_idx
        .iter()
        .copied()
        .filter(|&idx| st.slots[idx].state == SlotState::Ready && evictable(st, &st.slots[idx]))
        .collect();
    candidates.into_iter().min_by(|&a, &b| {
        // Own-claimed slots first, single-node Mode A before sharded Mode B,
        // then Python's sort on (last_used is None, last_used or 0.0).
        let key = |idx: usize| {
            let slot = &st.slots[idx];
            let own = slot.held_by.as_deref() == task && task.is_some();
            let sharded = !slot.shard_nodes.is_empty();
            (
                !own,
                sharded,
                slot.last_used.is_none(),
                slot.last_used.unwrap_or(0.0),
            )
        };
        let (a_own, a_sharded, a_none, a_used) = key(a);
        let (b_own, b_sharded, b_none, b_used) = key(b);
        a_own
            .cmp(&b_own)
            .then_with(|| a_sharded.cmp(&b_sharded))
            .then_with(|| a_none.cmp(&b_none))
            .then_with(|| a_used.total_cmp(&b_used))
            .then_with(|| {
                crate::slot_identity::priority_slot_cmp(
                    &st.slots[a].name,
                    &st.slots[a].device,
                    &st.slots[b].name,
                    &st.slots[b].device,
                )
            })
    })
}

/// True when the model has waiters but neither a ready nor a loading slot.
pub(super) fn waiting_for_placement(st: &State, model: &str) -> bool {
    if !st.queues.get(model).is_some_and(|queue| !queue.is_empty()) {
        return false;
    }
    if ready_slot(st, model).is_some() {
        return false;
    }
    loading_slot(st, model).is_none()
}

/// Fairness (spec 5.4): defer when another model's head ticket arrived
/// earlier and could also use this very slot.
pub(super) fn deferred_by(
    cfg: &Config,
    caps: &crate::hardware_caps::NodeCapabilities,
    st: &State,
    head_model: &str,
    head_arrival: Instant,
    slot_idx: usize,
) -> bool {
    let slot = &st.slots[slot_idx];
    st.queues.iter().any(|(other, queue)| {
        if other == head_model || queue.is_empty() {
            return false;
        }
        let head = &queue[0];
        head.arrival < head_arrival
            && crate::hardware_caps_fleet::fits_model_live(cfg, caps, st, slot, other)
            && waiting_for_placement(st, other)
    })
}

/// Hand a ready slot with free capacity to the head ticket, using adaptive
/// EWMA ETA scoring and soft KV-prefix affinity when enabled (issue #78), or
/// capacity-normalized weighted least-load fallback otherwise. Explicit task
/// holds always take precedence. Single-slot installs hit the zero-overhead
/// `single-slot` fast path.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn try_dispatch(
    st: &mut State,
    lb: &crate::lb::LoadBalancer,
    model: &str,
    ticket_id: u64,
    arrival: Instant,
    task: Option<&str>,
    exclude: &[String],
    hint: Option<&crate::lb::RoutingHint>,
) -> Option<Dispatch> {
    try_dispatch_targeted(
        &Config::default(),
        &crate::hardware_caps::NodeCapabilities::new(),
        st,
        lb,
        model,
        ticket_id,
        arrival,
        task,
        exclude,
        hint,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_dispatch_targeted(
    cfg: &Config,
    caps: &crate::hardware_caps::NodeCapabilities,
    st: &mut State,
    lb: &crate::lb::LoadBalancer,
    model: &str,
    ticket_id: u64,
    arrival: Instant,
    task: Option<&str>,
    exclude: &[String],
    hint: Option<&crate::lb::RoutingHint>,
) -> Option<Dispatch> {
    let restrict_target = target_has_healthy_fit(cfg, caps, st, model, task, exclude, hint);
    if hint.is_some_and(|h| h.has_target() && h.strict_pin) && !restrict_target {
        return None;
    }
    let mut total_ready_names = Vec::new();
    let mut free = Vec::new();
    for (idx, slot) in st.slots.iter().enumerate() {
        if slot.model.as_deref() != Some(model)
            || slot.state != SlotState::Ready
            || !usable_for(slot, task)
            || !placeable(st, slot, exclude)
            || (restrict_target && !slot_matches_target(slot, hint))
        {
            continue;
        }
        total_ready_names.push(slot.name.clone());
        if slot.in_flight < slot.max_concurrency {
            let weight = crate::sched_nodes::node_weight(st, &slot.node);
            let priority = st.node_routing.get(&slot.node).map_or(0, |m| m.priority);
            free.push(crate::lb::ReadyCandidate {
                slot_idx: idx,
                slot_name: slot.name.clone(),
                in_flight: slot.in_flight,
                max_concurrency: slot.max_concurrency,
                node_weight: weight,
                node_priority: priority,
                own_held: slot.held_by.as_deref() == task && task.is_some(),
            });
        }
    }
    let queued_ahead = st
        .queues
        .get(model)
        .map_or(0, |q| q.len().saturating_sub(1));
    let (idx, route_kind) =
        lb.select_ready_slot(model, &free, &total_ready_names, queued_ahead, hint)?;
    {
        let slot = &mut st.slots[idx];
        slot.in_flight += 1;
        slot.last_used = Some(epoch_now());
        // Bind the hold on dispatch: the task claims the slot it first runs
        // on; the claim survives unloads (spec: persistent task holds).
        if let (Some(task), None) = (task, &slot.held_by) {
            slot.held_by = Some(task.to_string());
        }
    }
    *st.model_in_flight.entry(model.to_string()).or_insert(0) += 1;
    let dispatched_req_id = st.queues.get_mut(model).and_then(|queue| {
        if queue.front().is_some_and(|ticket| ticket.id == ticket_id) {
            queue.pop_front().and_then(|t| t.request_id)
        } else {
            None
        }
    });
    // Issue #46: atomically transition queued -> running under the same lock
    // so a concurrent cancel either removes the ticket before dispatch or sees
    // AlreadyRunning (409 Conflict).
    if let Some(req_id) = dispatched_req_id {
        st.queued_cancels.remove(&req_id);
        st.running_requests.insert(req_id);
    }
    let slot = &st.slots[idx];
    Some(Dispatch {
        slot_name: slot.name.clone(),
        slot_uuid: slot.uuid.clone(),
        node_name: node_label(slot),
        node_uuid: slot.node_uuid.clone(),
        base_url: slot.base_url.clone().unwrap_or_default(),
        queue_ms: arrival.elapsed().as_millis() as i64,
        api_model: slot.api_model.clone(),
        route_kind,
    })
}

/// What a placement decision needs in order to start a load outside the lock.
pub(super) struct StartLoad {
    pub(super) slot_idx: usize,
    pub(super) slot_name: String,
    pub(super) previous: Option<String>,
    pub(super) spec: ModelSpec,
}

/// Start a load for the head ticket's model when a slot is available. Returns
/// the load to spawn; the caller spawns it after releasing the mutex. Slots
/// claimed by another task are never chosen; the task's own claimed slot is
/// preferred. Scale-out replicas follow the model's replica placement policy
/// (issue #1). Slots on down or disabled nodes and excluded slots (failover)
/// are never chosen.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn try_place(
    cfg: &Config,
    caps: &crate::hardware_caps::NodeCapabilities,
    lb: &crate::lb::LoadBalancer,
    st: &mut State,
    model: &str,
    head_arrival: Instant,
    task: Option<&str>,
    exclude: &[String],
) -> Option<StartLoad> {
    try_place_targeted(cfg, caps, lb, st, model, head_arrival, task, exclude, None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_place_targeted(
    cfg: &Config,
    caps: &crate::hardware_caps::NodeCapabilities,
    lb: &crate::lb::LoadBalancer,
    st: &mut State,
    model: &str,
    head_arrival: Instant,
    task: Option<&str>,
    exclude: &[String],
    hint: Option<&crate::lb::RoutingHint>,
) -> Option<StartLoad> {
    let spec = cfg.models.get(model)?.clone();
    let restrict_target = target_has_healthy_fit(cfg, caps, st, model, task, exclude, hint);
    if hint.is_some_and(|h| h.has_target() && h.strict_pin) && !restrict_target {
        return None;
    }
    let ready: Vec<usize> = ready_slots(st, model, task, exclude)
        .into_iter()
        .filter(|&idx| !restrict_target || slot_matches_target(&st.slots[idx], hint))
        .collect();
    let loading = st
        .slots
        .iter()
        .filter(|s| {
            s.model.as_deref() == Some(model)
                && s.state == SlotState::Loading
                && (!restrict_target || slot_matches_target(s, hint))
        })
        .count();
    let slot_idx = if ready.is_empty() {
        if loading > 0 {
            return None;
        }
        pick_slot_targeted(cfg, caps, st, model, task, exclude, hint)?
    } else {
        let max_replicas = spec.max_replicas.max(1);
        if ready.len() + loading >= max_replicas {
            return None;
        }
        if ready
            .iter()
            .any(|&idx| st.slots[idx].in_flight < st.slots[idx].max_concurrency)
        {
            return None;
        }
        let target_idx = st
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.state == SlotState::Empty
                    && (!restrict_target || slot_matches_target(s, hint))
                    && crate::hardware_caps_fleet::fits_model_live(cfg, caps, st, s, model)
                    && usable_for(s, task)
                    && placeable(st, s, exclude)
                    && !crate::sharding::co_tenancy::blocked_by_co_tenancy(st, s, task)
            })
            .min_by(|(_, a), (_, b)| {
                // Own-claimed slots first, then the replica placement policy
                // (issue #1): policy key, node weighted load ratio, smallest
                // memory last so single-node behavior is unchanged.
                let own = |s: &Slot| s.held_by.as_deref() == task && task.is_some();
                own(b).cmp(&own(a)).then_with(|| {
                    crate::sched_nodes::replica_rank(st, spec.replica_policy.as_str(), model, a, b)
                })
            })
            .map(|(idx, _)| idx)?;
        // Queue-ETA vs cold-load scale-out gate (issue #78): avoid cold-loading
        // a duplicate replica when waiting on the warm slot is faster and the
        // queue has not built past scale_out_queue_depth.
        let ready_load: Vec<(String, usize, usize)> = ready
            .iter()
            .map(|&idx| {
                let s = &st.slots[idx];
                (s.name.clone(), s.in_flight, s.max_concurrency)
            })
            .collect();
        let queued_waiters = st
            .queues
            .get(model)
            .map_or(0, std::collections::VecDeque::len);
        if !lb.allow_scale_out(
            model,
            &ready_load,
            &st.slots[target_idx].name,
            spec.memory_gib,
            queued_waiters,
        ) {
            return None;
        }
        target_idx
    };
    if deferred_by(cfg, caps, st, model, head_arrival, slot_idx) {
        return None;
    }
    // UPS on-battery protection (issue #65): hold new local GPU model loads
    // until line power returns and optional battery recovery threshold is met.
    let target_slot = &st.slots[slot_idx];
    let is_local_gpu =
        (target_slot.node.is_empty() || target_slot.node == "local") && target_slot.device != "cpu";
    if is_local_gpu && crate::energy::ups_load_block_reason().is_some() {
        return None;
    }
    // Surplus windows: hold a new model load while generation data shows
    // no surplus, bounded by energy.surplus_max_wait_s so nothing starves.
    if crate::energy::defer_load_for_surplus(head_arrival.elapsed().as_secs_f64()) {
        return None;
    }
    let previous = st.slots[slot_idx].model.clone();
    let slot = &mut st.slots[slot_idx];
    slot.state = SlotState::Loading;
    slot.model = Some(model.to_string());
    slot.api_model = None;
    slot.base_url = None;
    slot.last_error = None;
    Some(StartLoad {
        slot_idx,
        slot_name: slot.name.clone(),
        previous,
        spec,
    })
}

// -- loads and unloads run with the lock released ---------------------------

/// Spawn the load task for a placement decision; the controller runs
/// outside the state lock inside run_load.
pub(super) fn begin_load(inner: &Arc<Inner>, start: StartLoad, model: &str) {
    tokio::spawn(crate::sched_admin::run_load_with_origin(
        Arc::clone(inner),
        start.slot_idx,
        model.to_string(),
        start.spec,
        start.previous,
        start.slot_name,
        false,
    ));
}

/// Cancel a queued ticket atomically under the scheduler mutex (issue #46).
pub(super) fn cancel_queued_locked(
    inner: &Arc<Inner>,
    request_id: &str,
    reason: &str,
) -> super::CancelResult {
    let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
    if st.running_requests.contains(request_id) {
        return super::CancelResult::AlreadyRunning;
    }
    let Some(mut entry) = st.queued_cancels.remove(request_id) else {
        return super::CancelResult::NotFound;
    };
    if let Some(queue) = st.queues.get_mut(&entry.model) {
        let before = queue.len();
        queue.retain(|t| t.id != entry.ticket_id);
        if queue.is_empty() {
            st.queues.remove(&entry.model);
            if before > 0 {
                crate::events_sched::emit_queue_drained(inner, &st, &entry.model);
            }
        }
    }
    let clean = if reason.trim().is_empty() {
        "user_cancelled".to_string()
    } else {
        reason.trim().to_string()
    };
    if let Some(tx) = entry.tx.take() {
        let _ = tx.send(clean);
    }
    let model = entry.model;
    drop(st);
    inner.notify.notify_waiters();
    super::CancelResult::Cancelled { model }
}
