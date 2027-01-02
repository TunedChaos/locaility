// gateway/src/scheduler/scheduler_types.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Core slot, ticket, queue state, and dispatch types for `crate::scheduler`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::clock;
use crate::config::{Config, SlotConfig};
use crate::controller::Controller;
use crate::error::GatewayError;
use crate::events::EventBus;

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
    pub(crate) uuid: String,
    pub(crate) node_uuid: String,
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
    /// Agent (X-LOCAILITY-Agent) of the most recent request dispatched here.
    pub(crate) last_agent: Option<String>,
    /// Task (X-LOCAILITY-Task) of the most recent request dispatched here.
    pub(crate) last_task: Option<String>,
    /// Participating node names when this is a Mode B sharded slot.
    pub(crate) shard_nodes: Vec<String>,
    /// Whether GPU hosts in `shard_nodes` may contribute CPU RAM shards.
    pub(crate) allow_cpu_shards: bool,
    /// Active Mode B shard plan while loaded.
    pub(crate) shard_plan: Option<crate::sharding::ShardPlan>,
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
        obj.insert("uuid".into(), json!(self.uuid));
        obj.insert("node_uuid".into(), json!(self.node_uuid));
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
        if !self.shard_nodes.is_empty() {
            obj.insert("sharded".into(), json!(true));
            obj.insert("shard_nodes".into(), json!(self.shard_nodes));
        }
        if let Some(plan) = &self.shard_plan {
            obj.insert("shard_plan".into(), json!(plan));
        }
        Value::Object(obj)
    }
}

/// Build the runtime Slot view from a configured slot: resolves the
/// effective device (issue #27) and copies keep_warm / idle_timeout_s.
pub(super) fn slot_from_cfg(slot: &SlotConfig, hardware_profile: &str, cfg: &Config) -> Slot {
    let node = slot.node.clone().unwrap_or_else(|| "local".to_string());
    let uuid = slot.uuid.clone().unwrap_or_else(|| {
        crate::slot_identity::deterministic_uuid("slot", &format!("{node}:{}", slot.name))
    });
    let node_uuid = cfg.node_uuid(&node);
    Slot {
        name: slot.name.clone(),
        uuid,
        node_uuid,
        role: slot.role.clone(),
        node,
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
        last_agent: None,
        last_task: None,
        shard_nodes: if slot.is_sharded() {
            crate::sharding::split::normalize_shard_nodes(&slot.shard_nodes)
        } else {
            Vec::new()
        },
        allow_cpu_shards: slot.allow_cpu_shards,
        shard_plan: None,
    }
}

/// One queued request waiting for a slot. The id lets the waiter find its
/// own ticket inside the deque (the reference compares object identity).
#[derive(Clone)]
pub(crate) struct Ticket {
    pub(crate) id: u64,
    pub(crate) arrival: Instant,
    pub(crate) error: Option<GatewayError>,
    /// Issue #46: unique request id for atomic cancel-vs-dispatch lookup.
    pub(crate) request_id: Option<String>,
}

/// Registered cancellation handle for a queued request (issue #46).
pub(crate) struct QueuedCancel {
    pub(crate) model: String,
    pub(crate) ticket_id: u64,
    pub(crate) tx: Option<tokio::sync::oneshot::Sender<String>>,
}

/// Result of attempting to cancel a request by `request_id` (issue #46).
#[derive(Debug, PartialEq, Eq)]
pub enum CancelResult {
    Cancelled { model: String },
    AlreadyRunning,
    NotFound,
}

/// True when `held` and `task` are identical or are sibling `<batch_id>:<subtask_id>`
/// tasks from the same placement plan or batch.
pub(crate) fn same_or_sibling_task(held: &str, task: &str) -> bool {
    if held == task {
        return true;
    }
    match (held.split_once(':'), task.split_once(':')) {
        (Some((hb, hs)), Some((tb, ts))) if !hb.is_empty() && !hs.is_empty() && !ts.is_empty() => {
            hb == tb
        }
        _ => false,
    }
}

/// A slot is usable by `task` when it is unclaimed, claimed by that same task,
/// or claimed by a sibling subtask in the same `<batch_id>:*` batch.
/// Slots held by an unrelated task stay off limits for placement and dispatch.
pub(super) fn usable_for(slot: &Slot, task: Option<&str>) -> bool {
    match (&slot.held_by, task) {
        (Some(held), Some(task)) => same_or_sibling_task(held, task),
        (Some(_), None) => false,
        (None, _) => true,
    }
}

/// True when `slot` satisfies any explicit `target_slot` / `target_node` in `hint`.
pub(crate) fn slot_matches_target(slot: &Slot, hint: Option<&crate::lb::RoutingHint>) -> bool {
    let Some(h) = hint else {
        return true;
    };
    if let Some(ref ts) = h.target_slot {
        if !crate::slot_identity::matches_entity_ref(&slot.name, &slot.uuid, ts) {
            return false;
        }
    }
    if let Some(ref tn) = h.target_node {
        let eff_node = if slot.node.is_empty() {
            "local"
        } else {
            slot.node.as_str()
        };
        if !crate::slot_identity::matches_entity_ref(eff_node, &slot.node_uuid, tn) {
            return false;
        }
    }
    true
}

/// A slot may receive a request when its node is not marked down (issue #2)
/// or disabled in the config (issue #1), and it is not explicitly excluded.
/// Failover retries exclude the slot that just failed so the retry lands on
/// a healthy sibling.
pub(crate) fn placeable(st: &State, slot: &Slot, exclude: &[String]) -> bool {
    let nodes_ok = if slot.shard_nodes.is_empty() {
        !st.down_nodes.contains(&slot.node) && !st.disabled_nodes.contains(&slot.node)
    } else {
        slot.shard_nodes
            .iter()
            .all(|n| !st.down_nodes.contains(n) && !st.disabled_nodes.contains(n))
    };
    nodes_ok
        && !exclude
            .iter()
            .any(|s| crate::slot_identity::matches_entity_ref(&slot.name, &slot.uuid, s))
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
    /// Issue #46: queued requests eligible for user cancellation (removed
    /// atomically under this mutex when dispatched or dropped).
    pub(crate) queued_cancels: HashMap<String, QueuedCancel>,
    /// Issue #46: requests currently running on a backend; cancel attempts
    /// against these must return 409 Conflict (prompt_already_running).
    pub(crate) running_requests: HashSet<String>,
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
    /// LLM-aware adaptive load balancer and KV-prefix affinity tracker (issue #78).
    pub(crate) lb: Arc<crate::lb::LoadBalancer>,
}

/// What a successful acquire hands back to the proxy.
#[derive(Clone)]
pub struct Dispatch {
    pub slot_name: String,
    pub slot_uuid: String,
    pub node_name: String,
    pub node_uuid: String,
    pub base_url: String,
    pub queue_ms: i64,
    pub api_model: Option<String>,
    /// Routing path chosen by the scheduler (issue #78): "adaptive",
    /// "affinity", "weighted", "pool-overflow", or "single-slot".
    pub route_kind: &'static str,
}
