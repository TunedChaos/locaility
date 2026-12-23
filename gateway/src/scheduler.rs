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
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::clock;
use crate::config::{Config, ModelSpec, SlotConfig};
use crate::controller::Controller;
use crate::error::GatewayError;
use crate::events::EventBus;

/// Admin operations wait this long for a slot to go idle (ADMIN_WAIT_S).
pub(crate) const ADMIN_WAIT_S: Duration = Duration::from_secs(120);

/// How often a waiter re-checks state, mirroring the reference's 0.25 s
/// condition wait.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// How often the admin idle wait re-checks (the reference waits 0.1 s).
pub(crate) const ADMIN_POLL_INTERVAL: Duration = Duration::from_millis(100);

static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

pub(crate) fn epoch_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SlotState {
    Empty,
    Loading,
    Ready,
    Unloading,
    Error,
}

impl SlotState {
    fn as_str(self) -> &'static str {
        match self {
            SlotState::Empty => "empty",
            SlotState::Loading => "loading",
            SlotState::Ready => "ready",
            SlotState::Unloading => "unloading",
            SlotState::Error => "error",
        }
    }
}

pub(crate) struct Slot {
    pub(crate) name: String,
    pub(crate) role: String,
    pub(crate) node: String,
    pub(crate) gpus: Vec<Value>,
    pub(crate) memory_gib: f64,
    pub(crate) max_concurrency: usize,
    pub(crate) model: Option<String>,
    pub(crate) api_model: Option<String>,
    pub(crate) state: SlotState,
    pub(crate) in_flight: usize,
    pub(crate) last_used: Option<f64>,
    /// When the slot became Ready; the idle clock before any use.
    pub(crate) loaded_at: Option<f64>,
    pub(crate) base_url: Option<String>,
    /// Task id this slot is claimed by (persistent task holds). The claim
    /// survives unloads: the slot stays reserved for the task and other
    /// tasks never place into it, even while `model` is None.
    pub(crate) held_by: Option<String>,
    /// Effective device this slot serves on (issue #27): "gpu" or "cpu".
    pub(crate) device: String,
    /// Never reap this slot's model when idle (issue #27).
    pub(crate) keep_warm: bool,
    /// Per-slot idle timeout override in seconds (issue #27); None uses the
    /// gateway-level idle_timeout_s.
    pub(crate) idle_timeout_s: Option<u64>,
    /// Last load failure recorded on this slot (issue #60), surfaced by
    /// admin_load so permanent 413 capacity errors are not flattened to 502.
    pub(crate) last_error: Option<GatewayError>,
}

impl Slot {
    /// Seconds this slot has been idle, or None when it is not idle: only a
    /// Ready slot with no in-flight work counts. The clock is the last use,
    /// or the load time when the slot was never used.
    pub(crate) fn idle_for_s(&self, now: f64) -> Option<u64> {
        if self.state != SlotState::Ready || self.in_flight != 0 {
            return None;
        }
        self.last_used
            .or(self.loaded_at)
            .map(|t| (now - t).max(0.0) as u64)
    }

    /// The JSON shape of GET /admin/slots entries.
    pub(crate) fn entry(&self) -> Value {
        self.entry_with_memory(self.memory_gib)
    }

    /// Like [`Slot::entry`], reporting `memory_gib` (which may reflect live
    /// probed node hardware without mutating config.json, issue #60).
    pub(crate) fn entry_with_memory(&self, memory_gib: f64) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("name".into(), json!(self.name));
        obj.insert("role".into(), json!(self.role));
        obj.insert("node".into(), json!(self.node));
        obj.insert("memory_gib".into(), json!(memory_gib));
        obj.insert("max_concurrency".into(), json!(self.max_concurrency));
        obj.insert("model".into(), json!(self.model));
        obj.insert("state".into(), json!(self.state.as_str()));
        obj.insert("in_flight".into(), json!(self.in_flight));
        obj.insert(
            "last_used".into(),
            json!(self.last_used.map(|t| clock::epoch_to_utc_iso(t as i64))),
        );
        obj.insert("idle_for_s".into(), json!(self.idle_for_s(epoch_now())));
        obj.insert("device".into(), json!(self.device));
        obj.insert("keep_warm".into(), json!(self.keep_warm));
        if !self.gpus.is_empty() {
            obj.insert("gpus".into(), json!(self.gpus));
        }
        if let Some(task) = &self.held_by {
            obj.insert("held_by".into(), json!(task));
        }
        Value::Object(obj)
    }
}

/// Build the runtime Slot view from a configured slot: resolves the
/// effective device (issue #27) and copies keep_warm / idle_timeout_s.
fn slot_from_cfg(slot: &SlotConfig, hardware_profile: &str) -> Slot {
    Slot {
        name: slot.name.clone(),
        role: slot.role.clone(),
        node: slot.node.clone().unwrap_or_else(|| "local".to_string()),
        gpus: slot.gpus.clone(),
        memory_gib: slot.memory_gib,
        max_concurrency: slot.max_concurrency,
        model: None,
        api_model: None,
        state: SlotState::Empty,
        in_flight: 0,
        last_used: None,
        loaded_at: None,
        base_url: None,
        held_by: None,
        device: crate::device::effective_device(slot, hardware_profile).to_string(),
        keep_warm: slot.keep_warm,
        idle_timeout_s: slot.idle_timeout_s,
        last_error: None,
    }
}

/// One queued request waiting for a slot. The id lets the waiter find its
/// own ticket inside the deque (the reference compares object identity).
#[derive(Clone)]
pub(crate) struct Ticket {
    pub(crate) id: u64,
    pub(crate) arrival: Instant,
    pub(crate) error: Option<GatewayError>,
}

/// A slot is usable by `task` when it is unclaimed or already claimed by
/// that same task. Slots held by another task stay off limits for placement
/// and dispatch even when unloaded.
fn usable_for(slot: &Slot, task: Option<&str>) -> bool {
    match (&slot.held_by, task) {
        (Some(held), Some(task)) => held == task,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

/// A slot may receive a request when its node is not marked down (issue #2)
/// or disabled in the config (issue #1), and it is not explicitly excluded.
/// Failover retries exclude the slot that just failed so the retry lands on
/// a healthy sibling.
pub(crate) fn placeable(st: &State, slot: &Slot, exclude: &[String]) -> bool {
    !st.down_nodes.contains(&slot.node)
        && !st.disabled_nodes.contains(&slot.node)
        && !exclude.iter().any(|s| s == &slot.name)
}

pub(crate) struct State {
    pub(crate) slots: Vec<Slot>,
    pub(crate) queues: BTreeMap<String, VecDeque<Ticket>>,
    pub(crate) model_in_flight: HashMap<String, usize>,
    /// Nodes marked down by the health monitor or a mid-request transport
    /// failure (issue #2). No slot on a down node may receive a request.
    pub(crate) down_nodes: HashSet<String>,
    /// Nodes explicitly disabled in the config (issue #1). Same effect as
    /// down nodes for placement and dispatch, but user-controlled.
    pub(crate) disabled_nodes: HashSet<String>,
    /// Per-node routing metadata (weight, priority, tags) mirrored from the
    /// config so ranking never re-reads it under this mutex (issue #1).
    /// Refreshed at construction and by sync_node_meta after reload or
    /// discovery.
    pub(crate) node_routing: BTreeMap<String, crate::sched_nodes::NodeRouting>,
}

pub(crate) struct Inner {
    pub(crate) state: Mutex<State>,
    pub(crate) notify: Notify,
    pub(crate) controller: Controller,
    pub(crate) cfg: Arc<RwLock<Config>>,
    /// Serializes admin load/unload operations (the reference _admin_lock).
    pub(crate) admin_lock: tokio::sync::Mutex<()>,
    /// The event bus (issue #34), attached after construction via
    /// `Scheduler::attach_events`. None until attached (and never in unit
    /// tests), so every emission is a no-op without it.
    pub(crate) events: Mutex<Option<Arc<EventBus>>>,
    /// Live per-node hardware capability snapshots and permanent capacity
    /// failure blocks (issue #60).
    pub(crate) node_caps: Arc<crate::hardware_caps::NodeCapabilities>,
}

/// What a successful acquire hands back to the proxy.
#[derive(Clone)]
pub struct Dispatch {
    pub slot_name: String,
    pub base_url: String,
    pub queue_ms: i64,
    pub api_model: Option<String>,
}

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

// -- helpers; the caller holds the state mutex -----------------------------

/// A slot accepts the model when no pin is set, when a pin names the slot or
/// its node ("node:<name>"), when a "device:cpu"/"device:gpu" pin matches the
/// slot's effective device (issue #27), or when a "tag:<tag>" pin matches one
/// of the node's configured tags (issue #1).
pub(crate) fn allowed_by_pin(cfg: &Config, slot: &Slot, spec: Option<&ModelSpec>) -> bool {
    let Some(pin) = spec.and_then(|m| m.pin.as_ref()) else {
        return true;
    };
    let pins: Vec<&str> = match pin {
        Value::String(s) if !s.is_empty() => vec![s.as_str()],
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .collect(),
        _ => return true,
    };
    if pins.is_empty() {
        return true;
    }
    let node_pin = format!("node:{}", slot.node);
    let node_tags = crate::sched_nodes::node_tags(cfg, &slot.node);
    pins.iter().any(|&p| {
        p == slot.name
            || p == node_pin.as_str()
            || crate::device::pin_targets_device(p, &slot.device)
            || p.strip_prefix("tag:")
                .is_some_and(|tag| node_tags.iter().any(|t| t == tag))
    })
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
    holds
        .into_iter()
        .map(|mut hold| {
            let slot = hold.get("slot").and_then(Value::as_str).unwrap_or_default();
            hold["node"] = json!(sched.slot_node(slot));
            hold
        })
        .collect()
}

pub(crate) fn ready_slot(st: &State, model: &str) -> Option<usize> {
    st.slots
        .iter()
        .position(|s| s.model.as_deref() == Some(model) && s.state == SlotState::Ready)
}

fn ready_slots(st: &State, model: &str, task: Option<&str>, exclude: &[String]) -> Vec<usize> {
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

fn loading_slot(st: &State, model: &str) -> Option<usize> {
    st.slots
        .iter()
        .position(|s| s.model.as_deref() == Some(model) && s.state == SlotState::Loading)
}

fn loading_count(st: &State, model: &str) -> usize {
    st.slots
        .iter()
        .filter(|s| s.model.as_deref() == Some(model) && s.state == SlotState::Loading)
        .count()
}

pub(crate) fn slot_by_name(st: &State, name: &str) -> Option<usize> {
    st.slots.iter().position(|s| s.name == name)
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
    let fits_idx: Vec<usize> = st
        .slots
        .iter()
        .enumerate()
        .filter(|(_, slot)| {
            crate::hardware_caps::fits_model_live(cfg, caps, st, slot, model)
                && usable_for(slot, task)
                && placeable(st, slot, exclude)
        })
        .map(|(idx, _)| idx)
        .collect();
    // Own-claimed slots sort first, then the model's replica placement policy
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
        own(b).cmp(&own(a)).then_with(|| {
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
        // Own-claimed slots first, then Python's sort on (last_used is None,
        // last_used or 0.0).
        let key = |idx: usize| {
            let slot = &st.slots[idx];
            let own = slot.held_by.as_deref() == task && task.is_some();
            (
                !own,
                slot.last_used.is_none(),
                slot.last_used.unwrap_or(0.0),
            )
        };
        let (a_own, a_none, a_used) = key(a);
        let (b_own, b_none, b_used) = key(b);
        a_own
            .cmp(&b_own)
            .then_with(|| a_none.cmp(&b_none))
            .then_with(|| a_used.total_cmp(&b_used))
    })
}

/// True when the model has waiters but neither a ready nor a loading slot.
fn waiting_for_placement(st: &State, model: &str) -> bool {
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
fn deferred_by(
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
            && crate::hardware_caps::fits_model_live(cfg, caps, st, slot, other)
            && waiting_for_placement(st, other)
    })
}

/// Hand a ready slot with free capacity to the head ticket, preferring one
/// this task already holds, then the least weighted-loaded node (issue #1:
/// node in-flight total / node weight), then higher node priority, then the
/// least in-flight slot. Returns the dispatch details or None. A dispatched
/// task claims an unclaimed slot. Slots on down or disabled nodes and
/// excluded slots (failover) are never dispatched to.
fn try_dispatch(
    st: &mut State,
    model: &str,
    ticket_id: u64,
    arrival: Instant,
    task: Option<&str>,
    exclude: &[String],
) -> Option<Dispatch> {
    let idx = st
        .slots
        .iter()
        .enumerate()
        .filter(|(_, slot)| {
            slot.model.as_deref() == Some(model)
                && slot.state == SlotState::Ready
                && slot.in_flight < slot.max_concurrency
                && usable_for(slot, task)
                && placeable(st, slot, exclude)
        })
        .min_by(|(_, a), (_, b)| {
            // Own-claimed slots first, then the node's weighted load ratio,
            // then node priority (higher wins), then least in flight. min_by
            // keeps the first minimum, so slot order breaks remaining ties
            // and single-node behavior stays identical to the old rule.
            let own = |s: &Slot| s.held_by.as_deref() == task && task.is_some();
            own(b)
                .cmp(&own(a))
                .then_with(|| {
                    let (ra, pa) = crate::sched_nodes::dispatch_rank(st, a);
                    let (rb, pb) = crate::sched_nodes::dispatch_rank(st, b);
                    ra.total_cmp(&rb).then_with(|| pa.cmp(&pb))
                })
                .then_with(|| a.in_flight.cmp(&b.in_flight))
        })
        .map(|(idx, _)| idx)?;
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
    if let Some(queue) = st.queues.get_mut(model) {
        if queue.front().is_some_and(|ticket| ticket.id == ticket_id) {
            queue.pop_front();
        }
    }
    let slot = &st.slots[idx];
    Some(Dispatch {
        slot_name: slot.name.clone(),
        base_url: slot.base_url.clone().unwrap_or_default(),
        queue_ms: arrival.elapsed().as_millis() as i64,
        api_model: slot.api_model.clone(),
    })
}

/// What a placement decision needs in order to start a load outside the lock.
struct StartLoad {
    slot_idx: usize,
    slot_name: String,
    previous: Option<String>,
    spec: ModelSpec,
}

/// Start a load for the head ticket's model when a slot is available. Returns
/// the load to spawn; the caller spawns it after releasing the mutex. Slots
/// claimed by another task are never chosen; the task's own claimed slot is
/// preferred. Scale-out replicas follow the model's replica placement policy
/// (issue #1). Slots on down or disabled nodes and excluded slots (failover)
/// are never chosen.
fn try_place(
    cfg: &Config,
    caps: &crate::hardware_caps::NodeCapabilities,
    st: &mut State,
    model: &str,
    head_arrival: Instant,
    task: Option<&str>,
    exclude: &[String],
) -> Option<StartLoad> {
    let spec = cfg.models.get(model)?.clone();
    let ready = ready_slots(st, model, task, exclude);
    let loading = loading_count(st, model);
    let slot_idx = if ready.is_empty() {
        if loading > 0 {
            return None;
        }
        pick_slot(cfg, caps, st, model, task, exclude)?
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
        st.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.state == SlotState::Empty
                    && crate::hardware_caps::fits_model_live(cfg, caps, st, s, model)
                    && usable_for(s, task)
                    && placeable(st, s, exclude)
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
            .map(|(idx, _)| idx)?
    };
    if deferred_by(cfg, caps, st, model, head_arrival, slot_idx) {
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
fn begin_load(inner: &Arc<Inner>, start: StartLoad, model: &str) {
    tokio::spawn(crate::sched_admin::run_load(
        Arc::clone(inner),
        start.slot_idx,
        model.to_string(),
        start.spec,
        start.previous,
        start.slot_name,
    ));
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
}

impl Drop for TicketGuard {
    fn drop(&mut self) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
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
        self.acquire_inner(model, task, &[]).await
    }

    /// Like [`Scheduler::acquire`] but the named slots are skipped while
    /// placing (failover retry: the failed slot of a dead node stays out
    /// of the way while a healthy sibling is looked for).
    pub(crate) async fn acquire_excluding(
        &self,
        model: &str,
        task: Option<&str>,
        exclude: &[String],
    ) -> Result<(Dispatch, TicketGuard), GatewayError> {
        self.acquire_inner(model, task, exclude).await
    }

    async fn acquire_inner(
        &self,
        model: &str,
        task: Option<&str>,
        exclude: &[String],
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
            });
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
        };
        self.inner.notify.notify_waiters();

        loop {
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
                    // Only possible if an admin sweep removed the queue.
                    return Err(GatewayError::backend_error(format!(
                        "model '{}' is no longer available",
                        model
                    )));
                };
                let Some(pos) = queue.iter().position(|t| t.id == ticket_id) else {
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
                    tokio::select! {
                        _ = self.inner.notify.notified() => {}
                        _ = tokio::time::sleep(remaining.min(POLL_INTERVAL)) => {}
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

    /// Lightweight slot snapshots for swap-aware model selection.
    pub fn slot_snapshots(&self) -> Vec<crate::selector::SlotSnapshot> {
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
                crate::selector::SlotSnapshot {
                    name: s.name.clone(),
                    memory_gib: eff,
                    model: s.model.clone(),
                    ready: s.state == SlotState::Ready,
                    device: s.device.clone(),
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
