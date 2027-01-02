// crates/locaility-domain/src/hooks/subagent_lifecycle.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `SubagentStart`, `SubagentStop`, and `Stop` lifecycle evaluation and live
//! gateway idle-slot probe helpers (`subagent.rs` companion module).

use std::path::Path;

use serde_json::{json, Value};

use crate::cli_use::gateway_url;
use crate::config::Config;
use crate::setup::enforce::{EnforcementLevel, HooksPolicyConfig, SubagentPolicy};

use super::super::adapters::HookFormat;
use super::super::eval::{HookEvent, HookOpts};
use super::super::probe::{probe_gateway_reachable, sync_get_json};
use super::super::state::{load_store, now_unix, save_store, session_id_from};
use super::super::subagent_assign::{
    allocate_subagent_assignment_with_override, format_assignment_directive,
};
use super::super::subagent_overrides::resolve_subagent_target;
use super::{payload_marks_subagent, SUBAGENT_MANDATE_PREFIX, SUBAGENT_UNUSED_REASON};

pub(crate) struct StopProbe {
    pub idle_models: Vec<String>,
    pub busy_slots: usize,
    pub waiting_total: u64,
    pub task_queue_len: usize,
}

pub(crate) fn inspect_gateway_stop(state_dir: &Path) -> Option<StopProbe> {
    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let base = gateway_url(&cfg);
    let token = std::env::var(&cfg.gateway.admin_token_env)
        .ok()
        .filter(|s| !s.is_empty());
    let slots_val = sync_get_json(&base, "/admin/slots", token.as_deref())?;
    let queue_val = sync_get_json(&base, "/admin/queue", token.as_deref());
    let waiting_total: u64 = queue_val
        .as_ref()
        .and_then(|q| q.get("models"))
        .and_then(Value::as_object)
        .map(|m| {
            m.values()
                .filter_map(|v| v.get("waiting").and_then(Value::as_u64))
                .sum()
        })
        .unwrap_or(0);
    let task_queue_len = queue_val
        .as_ref()
        .and_then(|q| q.get("task_queue"))
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);

    let mut idle_models = Vec::new();
    let mut busy_slots = 0usize;
    if let Some(arr) = slots_val.get("slots").and_then(Value::as_array) {
        for s in arr {
            let state = s.get("state").and_then(Value::as_str).unwrap_or("");
            let in_flight = s.get("in_flight").and_then(Value::as_u64).unwrap_or(0);
            if in_flight > 0 {
                busy_slots += 1;
            } else if state == "ready" {
                if let Some(m) = s.get("model").and_then(Value::as_str) {
                    idle_models.push(m.to_string());
                }
            }
        }
    }
    Some(StopProbe {
        idle_models,
        busy_slots,
        waiting_total,
        task_queue_len,
    })
}

pub(crate) fn gateway_online_for_hook(state_dir: &Path, opts: &HookOpts) -> bool {
    opts.gateway_online_override.unwrap_or_else(|| {
        let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
        probe_gateway_reachable(&cfg)
    })
}

pub(crate) fn eval_subagent_start(
    format: HookFormat,
    payload: &Value,
    state_dir: &Path,
    policy: &HooksPolicyConfig,
) -> Value {
    let target = payload
        .get("agent_type")
        .or_else(|| payload.get("subagent_type"))
        .or_else(|| payload.get("agentType"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (eff_policy, allowlisted, ov) = resolve_subagent_target(policy, target);
    let sid = session_id_from(payload);
    let parent_sid = payload
        .get("session_id")
        .or_else(|| payload.get("sessionId"))
        .or_else(|| payload.get("conversation_id"))
        .or_else(|| payload.get("conversationId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string();
    let mut store = load_store(state_dir);
    let entry = store.sessions.entry(sid.clone()).or_default();
    entry.is_subagent = !allowlisted && eff_policy != SubagentPolicy::Off;
    entry.updated_at = now_unix();
    save_store(state_dir, &mut store);

    if allowlisted || eff_policy == SubagentPolicy::Off {
        return json!({
            "event": HookEvent::SubagentStart.as_str(),
            "decision": "allow",
            "continue": true,
            "session_id": sid,
        });
    }
    let assign =
        allocate_subagent_assignment_with_override(format, state_dir, &parent_sid, ov.as_ref());
    let ctx = format!(
        "{}{}",
        SUBAGENT_MANDATE_PREFIX,
        format_assignment_directive(&assign).trim()
    );
    json!({
        "event": HookEvent::SubagentStart.as_str(),
        "decision": "allow",
        "continue": true,
        "session_id": sid,
        "additionalContext": ctx,
    })
}

pub(crate) fn eval_stop_or_subagent_stop(
    event: HookEvent,
    payload: &Value,
    state_dir: &Path,
    policy: &HooksPolicyConfig,
    opts: &HookOpts,
) -> Value {
    let stop_active = payload
        .get("stop_hook_active")
        .or_else(|| payload.get("continuationActive"))
        .and_then(Value::as_bool)
        == Some(true);
    let target = payload
        .get("agent_type")
        .or_else(|| payload.get("subagent_type"))
        .or_else(|| payload.get("agentType"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (eff_policy, allowlisted, _) = resolve_subagent_target(policy, target);

    if !stop_active && !allowlisted && eff_policy != SubagentPolicy::Off {
        let sid = session_id_from(payload);
        let mut store = load_store(state_dir);
        let sess = store.sessions.get(&sid).cloned().unwrap_or_default();
        let is_sub =
            event == HookEvent::SubagentStop || sess.is_subagent || payload_marks_subagent(payload);
        let satisfied = sess.local_pass_ran
            || sess.local_run_ran
            || sess.cloud_bypass
            || sess.subagent_stop_reminded;
        if is_sub && !satisfied && gateway_online_for_hook(state_dir, opts) {
            let entry = store.sessions.entry(sid).or_default();
            entry.is_subagent = true;
            entry.subagent_stop_reminded = true;
            entry.updated_at = now_unix();
            save_store(state_dir, &mut store);
            if policy.enforcement == EnforcementLevel::Warn {
                eprintln!(
                    "locaility hook [warn:subagent_unused_locaility]: {SUBAGENT_UNUSED_REASON}"
                );
                return json!({
                    "event": event.as_str(),
                    "decision": "remind",
                    "continue": true,
                    "rule": "subagent_unused_locaility",
                    "additionalContext": SUBAGENT_UNUSED_REASON,
                });
            }
            return json!({
                "event": event.as_str(),
                "decision": "block",
                "continue": false,
                "rule": "subagent_unused_locaility",
                "reason": SUBAGENT_UNUSED_REASON,
                "additionalContext": SUBAGENT_UNUSED_REASON,
            });
        }
    }

    if event == HookEvent::SubagentStop {
        return json!({
            "event": event.as_str(),
            "decision": "allow",
            "continue": true,
        });
    }

    let Some(probe) = inspect_gateway_stop(state_dir) else {
        return json!({
            "event": HookEvent::Stop.as_str(),
            "decision": "allow",
            "continue": true,
            "gateway_online": false,
            "idle_models": [],
        });
    };

    if !probe.idle_models.is_empty()
        && probe.busy_slots == 0
        && probe.waiting_total == 0
        && probe.task_queue_len == 0
    {
        let joined = probe.idle_models.join(", ");
        return json!({
            "event": HookEvent::Stop.as_str(),
            "decision": "remind",
            "continue": true,
            "gateway_online": true,
            "idle_models": probe.idle_models,
            "additionalContext": format!(
                "Reminder: idle local model(s) loaded ({joined}) with an empty queue. Run 'llm-use down' unless another queued task needs them immediately."
            ),
        });
    }

    json!({
        "event": HookEvent::Stop.as_str(),
        "decision": "allow",
        "continue": true,
        "gateway_online": true,
        "idle_models": probe.idle_models,
        "busy_slots": probe.busy_slots,
        "waiting": probe.waiting_total,
    })
}
