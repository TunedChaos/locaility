// crates/locaility-server/src/scheduler/contention.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cross-agent contention guard for cooperative unloads and stops.
//!
//! llm-use down, llm-use unload, llm-use run and llm-ask --down used to
//! release every task hold, unload every model and stop the backend, even
//! while another agent was mid-request or had just used the model. A
//! cooperative request instead leaves alone any slot that another task or
//! agent is using: a request in flight, queued work, a task hold owned by
//! another task, or use within the idle-timeout window by someone other than
//! the caller. The idle reaper reclaims those slots once they go idle, so no
//! deferred unload has to be scheduled. --force keeps the old full stop.

use serde_json::Value;

use crate::scheduler::{epoch_now, Slot, SlotState};

/// Who is asking for the unload. Either field may be absent; an anonymous
/// caller owns no recent use, so any recent use counts as another user.
#[derive(Debug, Default, Clone)]
pub struct Caller {
    pub task: Option<String>,
    pub agent: Option<String>,
}

impl Caller {
    pub fn from_body(body: &Value) -> Self {
        let field = |k: &str| {
            body.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        Self {
            task: field("task"),
            agent: field("agent"),
        }
    }

    fn owns_recent_use(&self, slot: &Slot) -> bool {
        let task_match = matches!((&self.task, &slot.last_task), (Some(a), Some(b)) if a == b);
        let agent_match = matches!((&self.agent, &slot.last_agent), (Some(a), Some(b)) if a == b);
        task_match || agent_match
    }
}

/// Default recent-use window when idle unloading is disabled.
const DEFAULT_RECENT_S: u64 = 900;

/// Why a cooperative unload from the caller must leave the slot alone, or
/// None when it may be unloaded.
pub fn keep_reason(
    slot: &Slot,
    queued: bool,
    caller: &Caller,
    gateway_idle_s: u64,
    now: f64,
) -> Option<&'static str> {
    slot.model.as_ref()?;
    if slot.in_flight > 0 {
        return Some("in_flight");
    }
    if matches!(slot.state, SlotState::Loading | SlotState::Unloading) {
        return Some("busy");
    }
    if queued {
        return Some("queued");
    }
    if let Some(holder) = slot.held_by.as_deref() {
        if caller.task.as_deref() != Some(holder) {
            return Some("held_by_other_task");
        }
    }
    let window = match slot.idle_timeout_s.unwrap_or(gateway_idle_s) {
        0 => DEFAULT_RECENT_S,
        t => t,
    };
    if let Some(last) = slot.last_used {
        if now - last < window as f64 && !caller.owns_recent_use(slot) {
            return Some("recently_used");
        }
    }
    None
}

/// Current epoch seconds.
pub fn now() -> f64 {
    epoch_now()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot() -> Slot {
        Slot {
            name: "local-gpu".into(),
            uuid: crate::slot_identity::deterministic_uuid("slot", "local:local-gpu"),
            node_uuid: crate::slot_identity::deterministic_uuid("host", "local"),
            role: "general".into(),
            node: "local".into(),
            gpus: vec![],
            memory_gib: 10.0,
            max_concurrency: 1,
            model: Some("qwen4".into()),
            api_model: None,
            state: SlotState::Ready,
            in_flight: 0,
            last_used: Some(1000.0),
            loaded_at: Some(900.0),
            base_url: None,
            held_by: None,
            device: "gpu".into(),
            keep_warm: false,
            idle_timeout_s: None,
            last_error: None,
            last_agent: Some("opencode".into()),
            last_task: None,
            shard_nodes: Vec::new(),
            allow_cpu_shards: false,
            shard_plan: None,
        }
    }

    #[test]
    fn in_flight_request_is_always_kept() {
        let mut s = slot();
        s.in_flight = 1;
        let caller = Caller {
            task: None,
            agent: Some("opencode".into()),
        };
        assert_eq!(
            keep_reason(&s, false, &caller, 900, 5000.0),
            Some("in_flight")
        );
    }

    #[test]
    fn anonymous_down_keeps_recently_used_model() {
        let s = slot();
        assert_eq!(
            keep_reason(&s, false, &Caller::default(), 900, 1100.0),
            Some("recently_used")
        );
        // Past the idle window the slot is free to unload.
        assert_eq!(
            keep_reason(&s, false, &Caller::default(), 900, 2000.0),
            None
        );
    }

    #[test]
    fn owner_agent_may_unload_its_own_recent_use() {
        let s = slot();
        let owner = Caller {
            task: None,
            agent: Some("opencode".into()),
        };
        assert_eq!(keep_reason(&s, false, &owner, 900, 1100.0), None);
        let other = Caller {
            task: None,
            agent: Some("antigravity".into()),
        };
        assert_eq!(
            keep_reason(&s, false, &other, 900, 1100.0),
            Some("recently_used")
        );
    }

    #[test]
    fn hold_of_another_task_is_kept() {
        let mut s = slot();
        s.held_by = Some("task-a".into());
        s.last_used = Some(0.0);
        let b = Caller {
            task: Some("task-b".into()),
            agent: None,
        };
        assert_eq!(
            keep_reason(&s, false, &b, 900, 9000.0),
            Some("held_by_other_task")
        );
        let a = Caller {
            task: Some("task-a".into()),
            agent: None,
        };
        assert_eq!(keep_reason(&s, false, &a, 900, 9000.0), None);
    }

    #[test]
    fn queued_work_is_kept() {
        let mut s = slot();
        s.last_used = None;
        assert_eq!(
            keep_reason(&s, true, &Caller::default(), 900, 9000.0),
            Some("queued")
        );
    }
}
