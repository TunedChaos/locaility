// crates/locaility-server/src/events/events.rs
//! Core event bus (issue #34): a bounded ring buffer plus a broadcast channel
//! of `GatewayEvent`s. Emitters (scheduler, task holds, node health, main)
//! push events; SSE/WebSocket/Unix-socket/webhook consumers subscribe.
//! Zero new crates: tokio::sync::broadcast for live delivery, a Mutex'd
//! VecDeque for replay, an AtomicU64 for sequence numbers.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::clock;

/// Event type constants. Emitter code should use these instead of raw
/// strings so names stay in sync across the bus, filters, and docs.
pub const SLOT_OPEN: &str = "slot.open";
pub const SLOT_IDLE: &str = "slot.idle";
pub const SLOT_READY: &str = "slot.ready";
pub const SLOT_LOADING: &str = "slot.loading";
pub const SLOT_ERROR: &str = "slot.error";
pub const QUEUE_ENQUEUED: &str = "queue.enqueued";
pub const QUEUE_DRAINED: &str = "queue.drained";
/// Task lifecycle: emitted by the proxy when a request acquires a slot. The
/// "task.*" wildcard already matches it.
pub const TASK_STARTED: &str = "task.started";
pub const TASK_COMPLETED: &str = "task.completed";
pub const TASK_FAILED: &str = "task.failed";
pub const TASK_CANCELLED: &str = "task.cancelled";
pub const TASK_HOLD_RELEASED: &str = "task.hold.released";
pub const NODE_READY: &str = "node.ready";
pub const NODE_UP: &str = "node.up";
pub const NODE_DOWN: &str = "node.down";
pub const NODE_DRAINING: &str = "node.draining";
pub const NODE_DISCOVERED: &str = "node.discovered";
pub const GATEWAY_READY: &str = "gateway.ready";
pub const GATEWAY_RELOADED: &str = "gateway.reloaded";
pub const GATEWAY_STOPPING: &str = "gateway.stopping";
pub const DOWNLOAD_STARTED: &str = "download.started";
pub const DOWNLOAD_COMPLETED: &str = "download.completed";
pub const DOWNLOAD_SCHEDULED: &str = "download.scheduled";
pub const DOWNLOAD_FAILED: &str = "download.failed";
pub const ENERGY_UPS_ON_BATTERY: &str = "energy.ups_on_battery";
pub const ENERGY_UPS_ON_LINE: &str = "energy.ups_on_line";
pub const MODEL_STAGED: &str = "model.staged";
pub const PLACEMENT_APPLIED: &str = "placement.applied";
pub const PLACEMENT_RELEASED: &str = "placement.released";
pub const CONTROL_STAGED: &str = "control.staged";
pub const CONTROL_STAGED_APPLIED: &str = "control.staged_applied";
pub const CONTROL_STAGED_FAILED: &str = "control.staged_failed";
/// Issue #168 M4: LAN pairing, pin trust, and worker revocation audit events.
pub const PAIR_REQUESTED: &str = "pair.requested";
pub const PAIR_APPROVED: &str = "pair.approved";
pub const PAIR_REJECTED: &str = "pair.rejected";
pub const PAIR_EXPIRED: &str = "pair.expired";
pub const COORDINATOR_KEY_CHANGED: &str = "coordinator.key_changed";
pub const NODE_KEY_CHANGED: &str = "node.key_changed";
pub const NODE_REVOKED: &str = "node.revoked";

/// Capacity of the replay ring buffer and of the broadcast channel. Both are
/// bounded so a slow or absent consumer can never grow memory without limit.
pub const EVENT_CAP: usize = 256;

/// Current Unix time in seconds (0 if the clock is before the epoch).
fn now_epoch_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// One event on the bus. `seq` is monotonic from 1; `ts` is a UTC ISO-8601
/// string; `type` carries the event type constant. `free_slots`/`queued` are
/// best-effort scheduler counts at emit time (0 when the emitter has no
/// scheduler context).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GatewayEvent {
    pub seq: u64,
    pub ts: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub slot: Option<String>,
    pub node: Option<String>,
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub free_slots: usize,
    pub queued: usize,
    pub detail: Value,
}

impl GatewayEvent {
    /// True when this event belongs to `task_id` (for the /events/wait
    /// immediate ring check).
    pub fn matches_task(&self, task_id: &str) -> bool {
        self.task_id.as_deref() == Some(task_id)
    }
}

/// Serialize to the canonical JSON wire form. Consumers (WebSocket frames,
/// webhook bodies) use this so the payload shape stays identical to the SSE
/// and REST representations.
impl fmt::Display for GatewayEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match serde_json::to_string(self) {
            Ok(s) => f.write_str(&s),
            Err(_) => f.write_str("{}"),
        }
    }
}

/// Expand one filter type string into the concrete event types it means.
/// Short aliases map to their canonical types; "done" fans out to both task
/// outcomes; anything else (including "slot.*" wildcards) passes through.
pub fn expand_type(raw: &str) -> Vec<String> {
    let expanded: Vec<String> = match raw.trim() {
        "open" => vec![SLOT_OPEN.to_string()],
        "idle" => vec![SLOT_IDLE.to_string()],
        "ready" => vec![SLOT_READY.to_string()],
        "loading" => vec![SLOT_LOADING.to_string()],
        "error" => vec![SLOT_ERROR.to_string()],
        "drained" => vec![QUEUE_DRAINED.to_string()],
        "completed" => vec![TASK_COMPLETED.to_string()],
        "failed" => vec![TASK_FAILED.to_string()],
        "cancelled" => vec![TASK_CANCELLED.to_string()],
        "done" => vec![
            TASK_COMPLETED.to_string(),
            TASK_FAILED.to_string(),
            TASK_CANCELLED.to_string(),
        ],
        "draining" => vec![NODE_DRAINING.to_string()],
        other => vec![other.to_string()],
    };
    expanded.into_iter().filter(|t| !t.is_empty()).collect()
}

/// True when `pattern` matches `event_type`: exact match, or a "prefix.*"
/// wildcard whose prefix equals the event type's prefix (e.g. "slot.*"
/// matches "slot.open").
pub fn type_matches(pattern: &str, event_type: &str) -> bool {
    if pattern == event_type {
        return true;
    }
    match pattern.strip_suffix(".*") {
        Some(prefix) => event_type.starts_with(&format!("{prefix}.")),
        None => false,
    }
}

/// True when any pattern in `patterns` (after alias expansion) matches
/// `event_type`.
pub fn types_match(patterns: &[String], event_type: &str) -> bool {
    patterns
        .iter()
        .any(|p| expand_type(p).iter().any(|t| type_matches(t, event_type)))
}

/// Subscription filter: event types (aliases and wildcards allowed) plus
/// optional exact matches on model, slot, node, and task id. An empty
/// `types` list matches every type.
#[derive(Clone, Debug, Default)]
pub struct EventFilter {
    pub types: Vec<String>,
    pub model: Option<String>,
    pub slot: Option<String>,
    pub node: Option<String>,
    pub task_id: Option<String>,
}

impl EventFilter {
    /// Build a filter from query parameters. `types` is a comma-separated
    /// list; empty/absent values mean "no constraint".
    #[must_use]
    pub fn from_query(
        types: Option<&str>,
        model: Option<String>,
        slot: Option<String>,
        node: Option<String>,
        task_id: Option<String>,
    ) -> Self {
        let types = types
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect();
        Self {
            types,
            model: model.filter(|s| !s.is_empty()),
            slot: slot.filter(|s| !s.is_empty()),
            node: node.filter(|s| !s.is_empty()),
            task_id: task_id.filter(|s| !s.is_empty()),
        }
    }

    /// True when `event` satisfies every constraint.
    #[must_use]
    pub fn matches(&self, event: &GatewayEvent) -> bool {
        if !self.types.is_empty() && !types_match(&self.types, &event.event_type) {
            return false;
        }
        if let Some(want) = &self.model {
            if event.model.as_deref() != Some(want.as_str()) {
                return false;
            }
        }
        if let Some(want) = &self.slot {
            if event.slot.as_deref() != Some(want.as_str()) {
                return false;
            }
        }
        if let Some(want) = &self.node {
            if event.node.as_deref() != Some(want.as_str()) {
                return false;
            }
        }
        if let Some(want) = &self.task_id {
            if event.task_id.as_deref() != Some(want.as_str()) {
                return false;
            }
        }
        true
    }
}

/// Optional context fields attached to an emitted event. Builder methods take
/// `Option<impl Into<String>>` and drop empty values, so call sites read flat
/// without repeating long argument lists.
#[derive(Clone, Debug, Default)]
pub struct EventFields {
    pub slot: Option<String>,
    pub node: Option<String>,
    pub model: Option<String>,
    pub task_id: Option<String>,
    pub request_id: Option<String>,
    pub free_slots: usize,
    pub queued: usize,
}

impl EventFields {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn slot(mut self, v: Option<impl Into<String>>) -> Self {
        self.slot = v.map(Into::into).filter(|s| !s.is_empty());
        self
    }

    #[must_use]
    pub fn node(mut self, v: Option<impl Into<String>>) -> Self {
        self.node = v.map(Into::into).filter(|s| !s.is_empty());
        self
    }

    #[must_use]
    pub fn model(mut self, v: Option<impl Into<String>>) -> Self {
        self.model = v.map(Into::into).filter(|s| !s.is_empty());
        self
    }

    #[must_use]
    pub fn task(mut self, v: Option<impl Into<String>>) -> Self {
        self.task_id = v.map(Into::into).filter(|s| !s.is_empty());
        self
    }

    #[must_use]
    pub fn request(mut self, v: Option<impl Into<String>>) -> Self {
        self.request_id = v.map(Into::into).filter(|s| !s.is_empty());
        self
    }

    /// Attach live scheduler counts (free slots, queued requests).
    #[must_use]
    pub fn counts(mut self, free_slots: usize, queued: usize) -> Self {
        self.free_slots = free_slots;
        self.queued = queued;
        self
    }
}

/// The event bus: broadcast channel for live consumers plus a bounded ring
/// buffer for replay. Clone the Arc and share it everywhere; every method is
/// cheap and lock-light.
pub struct EventBus {
    tx: broadcast::Sender<GatewayEvent>,
    ring: Mutex<VecDeque<GatewayEvent>>,
    next_seq: AtomicU64,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    #[must_use]
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(EVENT_CAP);
        Self {
            tx,
            ring: Mutex::new(VecDeque::with_capacity(EVENT_CAP)),
            next_seq: AtomicU64::new(1),
        }
    }

    /// Emit an event with no context fields; scheduler counts default to 0.
    /// Use [`EventBus::emit_fields`] when the emitter knows slot, node, model,
    /// task, request, or scheduler counts. `detail` is free-form JSON attached
    /// to the event; never put secrets in it.
    pub fn emit(&self, event_type: &str, detail: Value) -> GatewayEvent {
        self.push_fields(event_type, &EventFields::new(), detail)
    }

    /// Emit an event carrying the optional context fields in `fields`
    /// (issue #34). The counts ride on the event itself so every consumer
    /// (SSE, WebSocket, Unix socket, webhook, replay) sees scheduler pressure.
    pub fn emit_fields(
        &self,
        event_type: &str,
        fields: EventFields,
        detail: Value,
    ) -> GatewayEvent {
        self.push_fields(event_type, &fields, detail)
    }

    /// All buffered events with `seq > since`, oldest first, keeping only
    /// those the filter accepts.
    #[must_use]
    pub fn replay_since(&self, since: u64, filter: &EventFilter) -> Vec<GatewayEvent> {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        ring.iter()
            .filter(|ev| ev.seq > since && filter.matches(ev))
            .cloned()
            .collect()
    }

    /// Subscribe to live events. A receiver that lags past the channel cap
    /// drops events; consumers should replay from their last seq to recover.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<GatewayEvent> {
        self.tx.subscribe()
    }

    /// The sequence number of the most recent event (0 when none).
    #[must_use]
    pub fn latest_seq(&self) -> u64 {
        self.next_seq.load(Ordering::Relaxed).saturating_sub(1)
    }

    fn push_fields(&self, event_type: &str, f: &EventFields, detail: Value) -> GatewayEvent {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let event = GatewayEvent {
            seq,
            ts: clock::epoch_to_utc_iso(now_epoch_s()),
            event_type: event_type.to_string(),
            slot: f.slot.clone(),
            node: f.node.clone(),
            model: f.model.clone(),
            task_id: f.task_id.clone(),
            request_id: f.request_id.clone(),
            free_slots: f.free_slots,
            queued: f.queued,
            detail,
        };
        {
            let mut ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
            ring.push_back(event.clone());
            while ring.len() > EVENT_CAP {
                ring.pop_front();
            }
        }
        // A closed/absent subscriber set is fine: the ring keeps the event.
        let _ = self.tx.send(event.clone());
        event
    }
}

/// A synthetic event describing the current scheduler state, used by
/// /events/wait when the live snapshot already satisfies the request.
#[must_use]
pub fn snapshot_event(
    bus: &EventBus,
    event_type: &str,
    slot: Option<&str>,
    node: Option<&str>,
    model: Option<&str>,
    free_slots: usize,
    queued: usize,
) -> GatewayEvent {
    let seq = bus.latest_seq();
    GatewayEvent {
        seq,
        ts: clock::epoch_to_utc_iso(now_epoch_s()),
        event_type: event_type.to_string(),
        slot: slot.map(str::to_string),
        node: node.map(str::to_string),
        model: model.map(str::to_string),
        task_id: None,
        request_id: None,
        free_slots,
        queued,
        detail: json!({"reason": "snapshot"}),
    }
}
