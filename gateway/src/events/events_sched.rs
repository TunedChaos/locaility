// gateway/src/events/events_sched.rs
//! Scheduler event emission helpers (issue #34). Every helper takes the state
//! lock guard the caller already holds and never re-locks it, so emissions can
//! happen inline at each state-change site. With no event bus attached (unit
//! tests, early startup) every emission is a no-op. Kept out of scheduler.rs,
//! which is already over the line cap.

use std::collections::VecDeque;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::events::{
    self, EventBus, EventFields, NODE_DISCOVERED, QUEUE_DRAINED, QUEUE_ENQUEUED, SLOT_IDLE,
    SLOT_LOADING, SLOT_OPEN, SLOT_READY, TASK_HOLD_RELEASED,
};
use crate::scheduler::{Inner, Scheduler, Slot, SlotState, State};

impl Scheduler {
    /// Attach the event bus after construction. main.rs calls this right
    /// after Scheduler::new and before AppState is built; tests never attach,
    /// so all emissions there are no-ops.
    pub fn attach_events(&self, bus: Arc<EventBus>) {
        let mut events = self.inner.events.lock().unwrap_or_else(|e| e.into_inner());
        *events = Some(bus);
    }
}

/// The attached bus, if any. Cloned under the (never contended in practice)
/// events mutex so callers can emit after dropping it.
fn bus_of(inner: &Inner) -> Option<Arc<EventBus>> {
    inner
        .events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// (free_slots, queued) counts for event attachment, from a held state guard.
pub(crate) fn counts(st: &State) -> (usize, usize) {
    let free = st
        .slots
        .iter()
        .filter(|s| s.state == SlotState::Empty)
        .count();
    let queued: usize = st.queues.values().map(VecDeque::len).sum();
    (free, queued)
}

/// Emit a slot lifecycle event for one slot. `st` is the guard the caller
/// already holds; the slot's name, node, and model ride along on the event.
pub(crate) fn emit_slot(inner: &Inner, st: &State, event_type: &str, slot: &Slot, detail: Value) {
    let Some(bus) = bus_of(inner) else { return };
    let (free, queued) = counts(st);
    bus.emit_fields(
        event_type,
        EventFields::new()
            .slot(Some(slot.name.clone()))
            .node(Some(slot.node.clone()))
            .model(slot.model.clone())
            .counts(free, queued),
        detail,
    );
}

/// queue.enqueued after a ticket is pushed (issue #34). `detail.queued` is the
/// model's queue length at push time; the total rides on `queued`.
pub(crate) fn emit_enqueued(inner: &Inner, st: &State, model: &str) {
    let Some(bus) = bus_of(inner) else { return };
    let queued = st.queues.get(model).map_or(0, VecDeque::len);
    let (free, total) = counts(st);
    bus.emit_fields(
        QUEUE_ENQUEUED,
        EventFields::new().model(Some(model)).counts(free, total),
        json!({"queued": queued}),
    );
}

/// queue.drained when a model's queue just became empty (issue #34). Callers
/// detect the edge themselves (after a dispatch pop or a guard removal).
pub(crate) fn emit_queue_drained(inner: &Inner, st: &State, model: &str) {
    let Some(bus) = bus_of(inner) else { return };
    let (free, queued) = counts(st);
    bus.emit_fields(
        QUEUE_DRAINED,
        EventFields::new().model(Some(model)).counts(free, queued),
        json!({}),
    );
}

/// task.hold.released after release_task_hold freed claims (issue #34).
pub(crate) fn emit_hold_released(
    inner: &Inner,
    st: &State,
    task: &str,
    freed: &[(String, Option<String>)],
) {
    let Some(bus) = bus_of(inner) else { return };
    let slots: Vec<&str> = freed.iter().map(|(name, _)| name.as_str()).collect();
    let (free, queued) = counts(st);
    bus.emit_fields(
        TASK_HOLD_RELEASED,
        EventFields::new().task(Some(task)).counts(free, queued),
        json!({"slots": slots}),
    );
}

/// A node lifecycle event (node.down, node.up, node.discovered) carrying
/// scheduler counts (issue #34).
pub(crate) fn emit_node(inner: &Inner, st: &State, event_type: &str, node: &str, detail: Value) {
    let Some(bus) = bus_of(inner) else { return };
    let (free, queued) = counts(st);
    bus.emit_fields(
        event_type,
        EventFields::new().node(Some(node)).counts(free, queued),
        detail,
    );
}

/// node.discovered after a discovery pass added nodes (issue #34). The event
/// carries no single node; the added names ride on `detail.nodes`.
pub(crate) fn emit_discovered(inner: &Inner, st: &State, nodes: &[String]) {
    let Some(bus) = bus_of(inner) else { return };
    let (free, queued) = counts(st);
    bus.emit_fields(
        NODE_DISCOVERED,
        EventFields::new().counts(free, queued),
        json!({"nodes": nodes}),
    );
}

/// slot.loading for a slot that just started loading (issue #34).
pub(crate) fn emit_slot_loading(inner: &Inner, st: &State, slot: &Slot) {
    emit_slot(inner, st, SLOT_LOADING, slot, json!({}));
}

/// slot.ready after a successful load (issue #34).
pub(crate) fn emit_slot_ready(inner: &Inner, st: &State, slot: &Slot) {
    emit_slot(inner, st, SLOT_READY, slot, json!({}));
}

/// slot.open for a slot that just became empty (issue #34).
pub(crate) fn emit_slot_open(inner: &Inner, st: &State, slot: &Slot) {
    emit_slot(inner, st, SLOT_OPEN, slot, json!({}));
}

/// slot.idle after the last in-flight request released on a ready slot
/// (issue #34).
pub(crate) fn emit_slot_idle(inner: &Inner, st: &State, slot: &Slot) {
    emit_slot(inner, st, SLOT_IDLE, slot, json!({}));
}

/// Convenience re-export so emitters can write `events_sched::SLOT_ERROR`.
pub use events::SLOT_ERROR;
