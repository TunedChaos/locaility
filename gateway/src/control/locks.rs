// gateway/src/control/locks.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Execution-phase mutability classifier and live execution lock computation.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::state::AppState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutabilityTier {
    HotReload,
    ExecutionLocked,
    RestartRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(tag = "scope", content = "target", rename_all = "snake_case")]
pub enum LockScope {
    Global,
    LocalHost,
    Slot(String),
    Node(String),
    Model(String),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExecutionLock {
    pub scope: String,          // "global" | "local_host" | "slot" | "node" | "model"
    pub target: Option<String>, // None for global/local_host, Some(name) for slot/node/model
    pub reason: String,
    pub running: usize,
    pub queued: usize,
    pub holds: usize,
}

pub(crate) const HOT_RELOAD_PREFIXES: &[&str] = &[
    "preferences",
    "setup",
    "model_profiles",
    "models_cleanup",
    "rules",
    "dashboard",
    "webhooks",
    "bench",
    "discovery",
    "router",
    "storage",
    "gateway.router",
    "gateway.load_balancing",
    "gateway.loop_guard",
    "gateway.allowed_hosts",
    "gateway.webhook_allowed_hosts",
];

pub(crate) const HOT_RELOAD_EXACT: &[&str] = &[
    "profile_posture",
    "gateway.idle_timeout_s",
    "gateway.idle_check_interval_s",
    "gateway.secret_guard",
    "gateway.sanitize_thought_signatures",
    "gateway.cloud_input_usd_per_1m",
    "gateway.cloud_output_usd_per_1m",
    "gateway.queue_timeout_s",
    "gateway.max_queue",
    "gateway.load_timeout_s",
    "gateway.forward_auth",
    "gateway.task_hold_expiry_s",
    "gateway.task_crash_grace_s",
    "gateway.task_heartbeat_expiry_s",
    "gateway.task_queue_grace_s",
    "gateway.task_fix_round_cap",
    "gateway.node_health_interval_s",
    "gateway.node_health_timeout_s",
    "gateway.node_failure_threshold",
    "energy.enabled",
    "energy.cost_per_kwh",
    "energy.currency",
    "energy.interval_s",
    "energy.retention_days",
    "energy.surplus_threshold_w",
    "energy.idle_baseline_w",
    "energy.cpu_estimate",
    "energy.cpu_tdp_w",
    "energy.prefer_surplus_windows",
    "energy.surplus_max_wait_s",
    "energy.ups.nominal_watts",
    "energy.ups.tare_w",
];

pub(crate) const RESTART_REQUIRED_PREFIXES: &[&str] = &["slots", "gpus", "layout"];

pub(crate) const RESTART_REQUIRED_EXACT: &[&str] = &[
    "gateway.host",
    "gateway.port",
    "gateway.uuid",
    "gateway.admin_token_env",
    "gateway.allow_insecure_lan",
    "gateway.event_socket",
    "gateway.coordinator_event_url",
    "backend_port",
    "queue_store.backend",
    "queue_store.persist_queued_prompts",
];

pub(crate) const LOCAL_HOST_PREFIXES: &[&str] = &[
    "server_args",
    "tensor_split",
    "resources",
    "storage_pools",
    "energy.ups",
    "pools",
    "defaults",
];

pub(crate) const LOCAL_HOST_EXACT: &[&str] = &[
    "server_bin",
    "threads",
    "runtime",
    "no_gpu_pinning",
    "nice",
    "load_timeout",
    "start_timeout",
    "busy_timeout",
    "default_model",
];

const MODEL_SPEC_FIELDS: &[&str] = &[
    "source",
    "url",
    "allow_plaintext",
    "allow_disk_offload",
    "api_model",
    "memory_gib",
    "size_gib",
    "context",
    "preset",
    "args",
    "run",
    "pip",
    "python",
    "roles",
    "tags",
    "capabilities",
    "tier",
    "params_b",
    "pick",
    "device",
    "tensor_parallel_size",
    "pipeline_parallel_size",
    "distributed_executor_backend",
    "distributed",
    "load_delay_ms",
    "fail_load",
    "pin",
    "max_replicas",
    "replica_policy",
    "profile",
    "execution_mode",
    "runtime",
    "server_bin",
    "vram_need_gib",
    "ram_need_gib",
    "active_params_b",
    "storage_pool",
];

const NODE_SPEC_FIELDS: &[&str] = &[
    "url",
    "uuid",
    "token_env",
    "timeout_s",
    "node_id",
    "signing_key_env",
    "allow_plaintext",
    "ca_cert",
    "tls_server_name",
    "enabled",
    "tags",
    "weight",
    "priority",
    "ssh_target",
    "ssh_port",
    "service_scope",
    "source",
];

const MODEL_PROFILE_FIELDS: &[&str] = &[
    "kind",
    "provider",
    "thinking_model",
    "policy",
    "max_tokens",
    "temperature",
    "top_p",
    "reasoning_effort",
    "max_rounds",
    "pricing",
    "avoid_tasks",
    "notes",
    "postures",
    "tasks",
];

fn matches_prefix_or_exact(path: &str, prefix: &str) -> bool {
    path == prefix
        || (path.len() > prefix.len()
            && path.starts_with(prefix)
            && path.as_bytes()[prefix.len()] == b'.')
}

/// Extract `<name>` from `<collection>.<name>` or `<collection>.<name>.<field>`,
/// preserving dots inside model or node names (such as `my-model.gguf`,
/// `phi-3.mini`, `worker.lan`, or `worker-1.0`) whenever the trailing segment
/// is not one of the schema's top-level `known_fields`.
fn extract_named_target<'a>(rest: &'a str, known_fields: &[&str]) -> Option<&'a str> {
    if rest.is_empty() {
        return None;
    }
    for (idx, ch) in rest.char_indices() {
        if ch != '.' {
            continue;
        }
        let candidate = &rest[..idx];
        let tail = &rest[idx + 1..];
        let next_seg = tail.split('.').next().unwrap_or("");
        if !candidate.is_empty() && known_fields.contains(&next_seg) {
            return Some(candidate);
        }
    }
    Some(rest)
}

/// Split `<rest>` under `models.`, `nodes.`, or `model_profiles.` into
/// `(<entry_name>, <optional_remaining_tail>)`, preserving dots inside model
/// names, node names, or glob patterns.
pub(crate) fn split_named_collection<'a>(
    collection: &str,
    rest: &'a str,
) -> Option<(&'a str, Option<&'a str>)> {
    let known = match collection {
        "models" => MODEL_SPEC_FIELDS,
        "nodes" => NODE_SPEC_FIELDS,
        "model_profiles" => MODEL_PROFILE_FIELDS,
        _ => return None,
    };
    let target = extract_named_target(rest, known)?;
    if target.len() == rest.len() {
        Some((target, None))
    } else {
        Some((target, Some(&rest[target.len() + 1..])))
    }
}

pub fn classify_config_path(dotted_path: &str) -> (MutabilityTier, Vec<LockScope>) {
    let path = dotted_path.trim();
    if path.is_empty()
        || path.starts_with('.')
        || path.ends_with('.')
        || path.bytes().any(|b| b.is_ascii_control())
        || path
            .split('.')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return (MutabilityTier::ExecutionLocked, vec![LockScope::Global]);
    }

    if HOT_RELOAD_EXACT.contains(&path)
        || HOT_RELOAD_PREFIXES
            .iter()
            .any(|p| matches_prefix_or_exact(path, p))
    {
        return (MutabilityTier::HotReload, Vec::new());
    }

    if RESTART_REQUIRED_EXACT.contains(&path)
        || RESTART_REQUIRED_PREFIXES
            .iter()
            .any(|p| matches_prefix_or_exact(path, p))
    {
        return (MutabilityTier::RestartRequired, vec![LockScope::Global]);
    }

    if let Some(rest) = path.strip_prefix("nodes.") {
        if let Some(name) = extract_named_target(rest, NODE_SPEC_FIELDS) {
            return (
                MutabilityTier::ExecutionLocked,
                vec![LockScope::Node(name.to_string())],
            );
        }
        return (MutabilityTier::ExecutionLocked, vec![LockScope::Global]);
    }

    if let Some(rest) = path.strip_prefix("models.") {
        if let Some(name) = extract_named_target(rest, MODEL_SPEC_FIELDS) {
            return (
                MutabilityTier::ExecutionLocked,
                vec![LockScope::Model(name.to_string())],
            );
        }
        return (MutabilityTier::ExecutionLocked, vec![LockScope::Global]);
    }

    if LOCAL_HOST_EXACT.contains(&path)
        || LOCAL_HOST_PREFIXES
            .iter()
            .any(|p| matches_prefix_or_exact(path, p))
    {
        return (MutabilityTier::ExecutionLocked, vec![LockScope::LocalHost]);
    }

    (MutabilityTier::ExecutionLocked, vec![LockScope::Global])
}

#[derive(Default)]
struct SlotAcc {
    node: String,
    shard_nodes: Vec<String>,
    model: Option<String>,
    running: usize,
    loading: bool,
    holds: BTreeMap<String, i64>,
}

#[derive(Default)]
struct ScopeAcc {
    running: usize,
    loading: bool,
    queued: usize,
    holds: usize,
}

impl ScopeAcc {
    fn is_active(&self) -> bool {
        self.running > 0 || self.loading || self.queued > 0 || self.holds > 0
    }
}

pub async fn compute_locks(state: &AppState) -> Vec<ExecutionLock> {
    let (total_queued, total_running) = state.scheduler.queued_and_running();
    let slots = state.scheduler.snapshot_slots();
    let queue = state.scheduler.snapshot_queue();
    let holds = crate::scheduler::attribute_holds_to_nodes(
        &state.scheduler,
        state.task_holds.list_holds().await.unwrap_or_default(),
    );

    let mut slot_map: BTreeMap<String, SlotAcc> = BTreeMap::new();
    let mut persisted_slot_tasks: BTreeSet<(String, String)> = BTreeSet::new();
    let mut model_map: BTreeMap<String, ScopeAcc> = BTreeMap::new();
    let mut node_map: BTreeMap<String, ScopeAcc> = BTreeMap::new();

    for s in &slots {
        let Some(name) = s
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        let node = s
            .get("node")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .unwrap_or("local")
            .to_string();
        let model = s
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
            .map(str::to_string);
        let running = s.get("in_flight").and_then(Value::as_u64).unwrap_or(0) as usize;
        let loading = s.get("state").and_then(Value::as_str) == Some("loading");
        let mut holds_map = BTreeMap::new();
        if let Some(task) = s
            .get("held_by")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            holds_map.insert(task.to_string(), 0);
        }
        let shard_nodes: Vec<String> = s
            .get("shard_nodes")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|n| !n.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        slot_map.insert(
            name.to_string(),
            SlotAcc {
                node,
                shard_nodes,
                model,
                running,
                loading,
                holds: holds_map,
            },
        );
    }

    for h in &holds {
        let Some(slot_name) = h
            .get("slot")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let task = h
            .get("task")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .unwrap_or("unknown");
        let node = h
            .get("node")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .unwrap_or("local");
        let rounds = h.get("rounds").and_then(Value::as_i64).unwrap_or(0);
        let hold_model = h
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty());

        persisted_slot_tasks.insert((slot_name.to_string(), task.to_string()));
        let slot_entry = slot_map
            .entry(slot_name.to_string())
            .or_insert_with(|| SlotAcc {
                node: node.to_string(),
                ..SlotAcc::default()
            });
        if slot_entry.node.is_empty() {
            slot_entry.node = node.to_string();
        }
        slot_entry.holds.insert(task.to_string(), rounds);

        let attributed_model = hold_model
            .map(str::to_string)
            .or_else(|| slot_entry.model.clone());
        if let Some(m) = attributed_model {
            model_map.entry(m).or_default().holds += 1;
        }
    }

    for (slot_name, sa) in &slot_map {
        let participating: Vec<String> = if !sa.shard_nodes.is_empty() {
            sa.shard_nodes.clone()
        } else if sa.node.is_empty() {
            vec!["local".to_string()]
        } else {
            vec![sa.node.clone()]
        };
        for node_key in participating {
            let na = node_map.entry(node_key).or_default();
            na.running += sa.running;
            na.loading |= sa.loading;
            na.holds += sa.holds.len();
        }

        if let Some(ref m) = sa.model {
            let ma = model_map.entry(m.clone()).or_default();
            ma.running += sa.running;
            ma.loading |= sa.loading;
            for task in sa.holds.keys() {
                if !persisted_slot_tasks.contains(&(slot_name.clone(), task.clone())) {
                    ma.holds += 1;
                }
            }
        }
    }

    if let Some(models_obj) = queue.get("models").and_then(Value::as_object) {
        for (m_name, m_val) in models_obj {
            let waiting = m_val.get("waiting").and_then(Value::as_u64).unwrap_or(0) as usize;
            let in_flight = m_val.get("in_flight").and_then(Value::as_u64).unwrap_or(0) as usize;
            if waiting > 0 || in_flight > 0 {
                let ma = model_map.entry(m_name.clone()).or_default();
                ma.queued += waiting;
                ma.running = ma.running.max(in_flight);
            }
            if waiting > 0 {
                let mut target_nodes = BTreeSet::new();
                for field in ["nodes", "eligible_nodes"] {
                    if let Some(arr) = m_val.get(field).and_then(Value::as_array) {
                        for n in arr
                            .iter()
                            .filter_map(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            target_nodes.insert(n.to_string());
                        }
                    }
                }
                if target_nodes.is_empty() {
                    target_nodes.insert("local".to_string());
                }
                for n in target_nodes {
                    node_map.entry(n).or_default().queued += waiting;
                }
            }
        }
    }

    let mut locks = Vec::new();

    for (slot_name, sa) in &slot_map {
        let holds_n = sa.holds.len();
        if sa.running == 0 && !sa.loading && holds_n == 0 {
            continue;
        }
        let reason = if sa.running > 0 {
            match sa.model.as_deref() {
                Some(m) => format!("Slot {slot_name} is running {m} ({} in flight)", sa.running),
                None => format!(
                    "Slot {slot_name} has {} active {}",
                    sa.running,
                    if sa.running == 1 {
                        "request"
                    } else {
                        "requests"
                    }
                ),
            }
        } else if sa.loading {
            match sa.model.as_deref() {
                Some(m) => format!("Slot {slot_name} is loading {m}"),
                None => format!("Slot {slot_name} is loading a model"),
            }
        } else if holds_n == 1 {
            let (task, round) = sa.holds.iter().next().expect("single hold");
            format!("Slot {slot_name} is held by task {task} (round {round})")
        } else {
            format!("Slot {slot_name} has {holds_n} active task holds")
        };
        locks.push(ExecutionLock {
            scope: "slot".to_string(),
            target: Some(slot_name.clone()),
            reason,
            running: sa.running,
            queued: 0,
            holds: holds_n,
        });
    }

    if let Some(local_acc) = node_map.get("local").filter(|a| a.is_active()) {
        let reason = if local_acc.running > 0 || local_acc.loading || local_acc.holds > 0 {
            "Local host has active inference or task holds".to_string()
        } else {
            format!(
                "Local host has {} queued {}",
                local_acc.queued,
                if local_acc.queued == 1 {
                    "request"
                } else {
                    "requests"
                }
            )
        };
        locks.push(ExecutionLock {
            scope: "local_host".to_string(),
            target: None,
            reason,
            running: local_acc.running,
            queued: local_acc.queued,
            holds: local_acc.holds,
        });
    }

    for (node_name, na) in &node_map {
        if node_name == "local" || !na.is_active() {
            continue;
        }
        let reason = if na.running > 0 {
            format!(
                "Node {node_name} has {} active {}",
                na.running,
                if na.running == 1 {
                    "request"
                } else {
                    "requests"
                }
            )
        } else if na.loading {
            format!("Node {node_name} is loading a model")
        } else if na.holds > 0 {
            format!(
                "Node {node_name} has {} active task {}",
                na.holds,
                if na.holds == 1 { "hold" } else { "holds" }
            )
        } else {
            format!(
                "Node {node_name} has {} queued {}",
                na.queued,
                if na.queued == 1 {
                    "request"
                } else {
                    "requests"
                }
            )
        };
        locks.push(ExecutionLock {
            scope: "node".to_string(),
            target: Some(node_name.clone()),
            reason,
            running: na.running,
            queued: na.queued,
            holds: na.holds,
        });
    }

    for (model_name, ma) in &model_map {
        if !ma.is_active() {
            continue;
        }
        let reason = if ma.running > 0 {
            format!(
                "Model {model_name} has {} active {}",
                ma.running,
                if ma.running == 1 {
                    "request"
                } else {
                    "requests"
                }
            )
        } else if ma.loading {
            format!("Model {model_name} is loading")
        } else if ma.queued > 0 {
            format!(
                "Model {model_name} has {} queued {}",
                ma.queued,
                if ma.queued == 1 {
                    "request"
                } else {
                    "requests"
                }
            )
        } else {
            format!(
                "Model {model_name} has {} active task {}",
                ma.holds,
                if ma.holds == 1 { "hold" } else { "holds" }
            )
        };
        locks.push(ExecutionLock {
            scope: "model".to_string(),
            target: Some(model_name.clone()),
            reason,
            running: ma.running,
            queued: ma.queued,
            holds: ma.holds,
        });
    }

    let total_holds: usize = slot_map.values().map(|s| s.holds.len()).sum();
    let any_loading = slot_map.values().any(|s| s.loading);
    let slot_running_sum: usize = slot_map.values().map(|s| s.running).sum();
    let model_queued_sum: usize = model_map.values().map(|m| m.queued).sum();
    let effective_running = total_running.max(slot_running_sum);
    let effective_queued = total_queued.max(model_queued_sum);

    if !locks.is_empty()
        || effective_running > 0
        || any_loading
        || effective_queued > 0
        || total_holds > 0
    {
        locks.push(ExecutionLock {
            scope: "global".to_string(),
            target: None,
            reason: "Gateway has active requests, queued prompts, or task holds".to_string(),
            running: effective_running,
            queued: effective_queued,
            holds: total_holds,
        });
    }

    locks
}

fn scope_matches_lock(scope: &LockScope, lock: &ExecutionLock) -> bool {
    match scope {
        LockScope::Global => lock.scope == "global",
        LockScope::LocalHost => lock.scope == "local_host",
        LockScope::Slot(s) => lock.scope == "slot" && lock.target.as_deref() == Some(s.as_str()),
        LockScope::Node(n) => {
            if n == "local" {
                lock.scope == "local_host"
                    || (lock.scope == "node" && lock.target.as_deref() == Some("local"))
            } else {
                lock.scope == "node" && lock.target.as_deref() == Some(n.as_str())
            }
        }
        LockScope::Model(m) => lock.scope == "model" && lock.target.as_deref() == Some(m.as_str()),
    }
}

pub fn matching_locks<'a>(
    scopes: &[LockScope],
    active: &'a [ExecutionLock],
) -> Vec<&'a ExecutionLock> {
    if scopes.is_empty() {
        return Vec::new();
    }
    active
        .iter()
        .filter(|lock| scopes.iter().any(|s| scope_matches_lock(s, lock)))
        .collect()
}
