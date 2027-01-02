// gateway/src/control/locks.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Execution-phase mutability classifier and live execution lock computation.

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

#[path = "locks_eval.rs"]
mod eval;
pub use eval::{compute_locks, matching_locks};
