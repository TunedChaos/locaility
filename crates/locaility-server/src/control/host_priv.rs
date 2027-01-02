// crates/locaility-server/src/control/host_priv.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fail-closed structural host-privilege boundary checks for `/admin/control/*`
//! config patches and backup restores. Compares JSON trees directly without
//! relying on dotted-path string flattening so dotted model/node keys and
//! mixed-element `"models"` arrays can never bypass `403 control_host_forbidden`.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::control::config_diff::ConfigMutationDelta;
use crate::control::locks::split_named_collection;

const TOP_PRIV_KEYS: &[&str] = &[
    "allow_downloads",
    "allow_experimental_distributed",
    "allow_remote_host_priv",
    "allowed_coordinators",
    "busy_guard",
    "node",
    "protected_processes",
    "rpc_server_bin",
    "server_bin",
    "server_args",
    "python",
    "tools",
    "harness",
    "webhooks",
    "discovery",
    "storage_pools",
];

const GATEWAY_PRIV_KEYS: &[&str] = &[
    "admin_token",
    "admin_token_env",
    "allow_insecure_lan",
    "event_socket",
    "coordinator_event_url",
    "coordinator_signing_key_env",
    "allowed_hosts",
    "webhook_allowed_hosts",
];

const QUEUE_STORE_PRIV_KEYS: &[&str] = &[
    "url",
    "auth_token_env",
    "ca_cert",
    "tls_server_name",
    "allow_plaintext",
];

const MODEL_PRIV_KEYS: &[&str] = &["args", "source", "run", "pip", "python", "server_bin"];

const SLOT_PRIV_KEYS: &[&str] = &["server_bin"];

const NODE_PRIV_KEYS: &[&str] = &[
    "url",
    "allow_plaintext",
    "allow_experimental_distributed",
    "allowed_coordinators",
    "busy_guard",
    "protected_processes",
    "rpc_server_bin",
    "token",
    "token_env",
    "signing_key_env",
    "ca_cert",
    "ssh_target",
    "ssh_port",
    "service_scope",
];

const HOST_PRIVILEGE_PREFIXES: &[&str] = &[
    "allow_downloads",
    "allow_experimental_distributed",
    "allow_remote_host_priv",
    "allowed_coordinators",
    "busy_guard",
    "node",
    "node.allow_downloads",
    "node.allow_experimental_distributed",
    "node.allow_remote_host_priv",
    "node.allowed_coordinators",
    "node.busy_guard",
    "node.protected_processes",
    "node.rpc_server_bin",
    "protected_processes",
    "rpc_server_bin",
    "server_bin",
    "server_args",
    "python",
    "tools",
    "harness",
    "webhooks",
    "discovery",
    "storage_pools",
    "router.discovery",
    "gateway.router.discovery",
    "gateway.admin_token",
    "gateway.admin_token_env",
    "gateway.allow_insecure_lan",
    "gateway.event_socket",
    "gateway.coordinator_event_url",
    "gateway.coordinator_signing_key_env",
    "gateway.allowed_hosts",
    "gateway.webhook_allowed_hosts",
    "queue_store.url",
    "queue_store.auth_token_env",
    "queue_store.ca_cert",
    "queue_store.tls_server_name",
    "queue_store.allow_plaintext",
];

fn matches_prefix_or_exact(path: &str, prefix: &str) -> bool {
    path == prefix
        || (path.len() > prefix.len()
            && path.starts_with(prefix)
            && path.as_bytes()[prefix.len()] == b'.')
}

fn norm(v: Option<&Value>) -> Option<&Value> {
    v.filter(|x| !x.is_null())
}

fn extract_opt_obj(v: Option<&Value>) -> Result<Option<&Map<String, Value>>, ()> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => Err(()),
    }
}

fn extract_router_discovery_priv(router_val: Option<&Value>) -> Result<Option<Value>, ()> {
    let Some(router_map) = extract_opt_obj(router_val)? else {
        return Ok(None);
    };
    match router_map.get("discovery") {
        None | Some(Value::Null) => Ok(None),
        Some(v @ Value::Object(_)) => Ok(Some(v.clone())),
        Some(_) => Err(()),
    }
}

fn extract_priv_tuple(obj: &Map<String, Value>, keys: &[&str]) -> Vec<Option<Value>> {
    keys.iter().map(|k| norm(obj.get(*k)).cloned()).collect()
}

fn extract_models_priv_map(
    models_val: Option<&Value>,
) -> Result<BTreeMap<String, Vec<Option<Value>>>, ()> {
    let mut out = BTreeMap::new();
    match models_val {
        None | Some(Value::Null) => Ok(out),
        Some(Value::Object(map)) => {
            for (name, spec) in map {
                let Some(obj) = spec.as_object() else {
                    return Err(());
                };
                out.insert(name.clone(), extract_priv_tuple(obj, MODEL_PRIV_KEYS));
            }
            Ok(out)
        }
        Some(Value::Array(items)) => {
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let privs = extract_priv_tuple(obj, MODEL_PRIV_KEYS);
                let Some(name) = obj.get("name").and_then(Value::as_str) else {
                    if privs.iter().any(Option::is_some) {
                        return Err(());
                    }
                    continue;
                };
                if let Some(prev) = out.insert(name.to_string(), privs.clone()) {
                    if prev != privs {
                        return Err(());
                    }
                }
            }
            Ok(out)
        }
        Some(_) => Err(()),
    }
}

fn extract_slots_priv_map(
    slots_val: Option<&Value>,
) -> Result<BTreeMap<String, Vec<Option<Value>>>, ()> {
    let mut out = BTreeMap::new();
    match slots_val {
        None | Some(Value::Null) => Ok(out),
        Some(Value::Array(items)) => {
            for item in items {
                let Some(obj) = item.as_object() else {
                    return Err(());
                };
                let privs = extract_priv_tuple(obj, SLOT_PRIV_KEYS);
                let Some(name) = obj.get("name").and_then(Value::as_str) else {
                    if privs.iter().any(Option::is_some) {
                        return Err(());
                    }
                    continue;
                };
                if let Some(prev) = out.insert(name.to_string(), privs.clone()) {
                    if prev != privs {
                        return Err(());
                    }
                }
            }
            Ok(out)
        }
        Some(_) => Err(()),
    }
}

fn extract_nodes_priv_map(
    nodes_val: Option<&Value>,
) -> Result<BTreeMap<String, Vec<Option<Value>>>, ()> {
    let mut out = BTreeMap::new();
    match nodes_val {
        None | Some(Value::Null) => Ok(out),
        Some(Value::Object(map)) => {
            for (name, spec) in map {
                let Some(obj) = spec.as_object() else {
                    return Err(());
                };
                out.insert(name.clone(), extract_priv_tuple(obj, NODE_PRIV_KEYS));
            }
            Ok(out)
        }
        Some(_) => Err(()),
    }
}

/// Fail-closed structural JSON tree comparator: returns `true` whenever
/// `old_cfg` and `next_cfg` differ on any host-execution binary/argument/script
/// or security-boundary gateway/queue_store/node/webhook setting, or if either
/// config has an unexpected structural shape in those blocks.
pub fn configs_differ_on_host_privilege(old_cfg: &Value, next_cfg: &Value) -> bool {
    let (Some(old_obj), Some(next_obj)) = (old_cfg.as_object(), next_cfg.as_object()) else {
        return true;
    };

    for k in TOP_PRIV_KEYS {
        if norm(old_obj.get(*k)) != norm(next_obj.get(*k)) {
            return true;
        }
    }

    let (Ok(old_gw), Ok(next_gw)) = (
        extract_opt_obj(old_obj.get("gateway")),
        extract_opt_obj(next_obj.get("gateway")),
    ) else {
        return true;
    };
    for k in GATEWAY_PRIV_KEYS {
        if norm(old_gw.and_then(|g| g.get(*k))) != norm(next_gw.and_then(|g| g.get(*k))) {
            return true;
        }
    }

    let (Ok(old_rdisc), Ok(next_rdisc)) = (
        extract_router_discovery_priv(old_obj.get("router")),
        extract_router_discovery_priv(next_obj.get("router")),
    ) else {
        return true;
    };
    if old_rdisc != next_rdisc {
        return true;
    }

    let (Ok(old_gwrdisc), Ok(next_gwrdisc)) = (
        extract_router_discovery_priv(old_gw.and_then(|g| g.get("router"))),
        extract_router_discovery_priv(next_gw.and_then(|g| g.get("router"))),
    ) else {
        return true;
    };
    if old_gwrdisc != next_gwrdisc {
        return true;
    }

    let (Ok(old_qs), Ok(next_qs)) = (
        extract_opt_obj(old_obj.get("queue_store")),
        extract_opt_obj(next_obj.get("queue_store")),
    ) else {
        return true;
    };
    for k in QUEUE_STORE_PRIV_KEYS {
        if norm(old_qs.and_then(|q| q.get(*k))) != norm(next_qs.and_then(|q| q.get(*k))) {
            return true;
        }
    }

    let (Ok(old_models), Ok(next_models)) = (
        extract_models_priv_map(old_obj.get("models")),
        extract_models_priv_map(next_obj.get("models")),
    ) else {
        return true;
    };
    if old_models != next_models {
        return true;
    }

    let (Ok(old_slots), Ok(next_slots)) = (
        extract_slots_priv_map(old_obj.get("slots")),
        extract_slots_priv_map(next_obj.get("slots")),
    ) else {
        return true;
    };
    if old_slots != next_slots {
        return true;
    }

    let (Ok(old_nodes), Ok(next_nodes)) = (
        extract_nodes_priv_map(old_obj.get("nodes")),
        extract_nodes_priv_map(next_obj.get("nodes")),
    ) else {
        return true;
    };
    old_nodes != next_nodes
}

/// True when `dotted_path` targets a host-execution or security-boundary field.
pub fn is_host_privilege_config_path(dotted_path: &str) -> bool {
    let path = dotted_path.trim();
    if HOST_PRIVILEGE_PREFIXES
        .iter()
        .any(|p| matches_prefix_or_exact(path, p))
    {
        return true;
    }
    if let Some(rest) = path.strip_prefix("models.") {
        if rest
            .split('.')
            .skip(1)
            .any(|seg| MODEL_PRIV_KEYS.contains(&seg))
        {
            return true;
        }
        if let Some((_, Some(tail))) = split_named_collection("models", rest) {
            let field = tail.split('.').next().unwrap_or("");
            if MODEL_PRIV_KEYS.contains(&field) {
                return true;
            }
        }
    }
    if let Some(rest) = path.strip_prefix("slots.") {
        if rest
            .split('.')
            .skip(1)
            .any(|seg| SLOT_PRIV_KEYS.contains(&seg))
        {
            return true;
        }
    }
    if let Some(rest) = path.strip_prefix("nodes.") {
        if rest
            .split('.')
            .skip(1)
            .any(|seg| NODE_PRIV_KEYS.contains(&seg))
        {
            return true;
        }
        if let Some((_, Some(tail))) = split_named_collection("nodes", rest) {
            let field = tail.split('.').next().unwrap_or("");
            if NODE_PRIV_KEYS.contains(&field) {
                return true;
            }
        }
    }
    false
}

fn obj_has_any_key(obj: &Map<String, Value>, keys: &[&str]) -> bool {
    keys.iter().any(|k| obj.contains_key(*k))
}

/// Pre-flight check on raw `ConfigMutationDelta` keys and values so even no-op
/// patches or `Value::Null` deletions of already-absent privileged fields fail
/// closed with `403` without creating a value-probing oracle.
pub fn delta_touches_host_privilege(delta: &ConfigMutationDelta) -> bool {
    for (raw_path, val) in &delta.patch {
        let k = raw_path.trim();
        if is_host_privilege_config_path(k) {
            return true;
        }
        match k {
            "gateway" => {
                if val.as_object().is_none_or(|o| {
                    obj_has_any_key(o, GATEWAY_PRIV_KEYS)
                        || o.get("router").is_some_and(|rv| {
                            !rv.is_null()
                                && rv.as_object().is_none_or(|ro| ro.contains_key("discovery"))
                        })
                }) {
                    return true;
                }
            }
            "router" | "gateway.router" => {
                if val.as_object().is_none_or(|o| o.contains_key("discovery")) {
                    return true;
                }
            }
            "queue_store" => {
                if val
                    .as_object()
                    .is_none_or(|o| obj_has_any_key(o, QUEUE_STORE_PRIV_KEYS))
                {
                    return true;
                }
            }
            "models" => match val {
                Value::Object(map) => {
                    if map.values().any(|s| {
                        s.as_object()
                            .is_none_or(|o| obj_has_any_key(o, MODEL_PRIV_KEYS))
                    }) {
                        return true;
                    }
                }
                Value::Array(items) => {
                    if items.iter().any(|i| {
                        i.as_object()
                            .is_some_and(|o| obj_has_any_key(o, MODEL_PRIV_KEYS))
                    }) {
                        return true;
                    }
                }
                _ => return true,
            },
            "slots" => match val {
                Value::Array(items) => {
                    if items.iter().any(|i| {
                        i.as_object()
                            .is_none_or(|o| obj_has_any_key(o, SLOT_PRIV_KEYS))
                    }) {
                        return true;
                    }
                }
                _ => return true,
            },
            "nodes" => match val {
                Value::Object(map) => {
                    if map.values().any(|s| {
                        s.as_object()
                            .is_none_or(|o| obj_has_any_key(o, NODE_PRIV_KEYS))
                    }) {
                        return true;
                    }
                }
                _ => return true,
            },
            _ => {
                if k.starts_with("models.")
                    && val
                        .as_object()
                        .is_some_and(|o| obj_has_any_key(o, MODEL_PRIV_KEYS))
                {
                    return true;
                }
                if k.starts_with("slots.")
                    && val
                        .as_object()
                        .is_some_and(|o| obj_has_any_key(o, SLOT_PRIV_KEYS))
                {
                    return true;
                }
                if k.starts_with("nodes.")
                    && val
                        .as_object()
                        .is_some_and(|o| obj_has_any_key(o, NODE_PRIV_KEYS))
                {
                    return true;
                }
            }
        }
    }
    false
}
