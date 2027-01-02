// crates/locaility-server/src/node/node_cli/crud_mutate.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Node configuration edit, removal, zero-downtime SSH token rotation, and
//! idle-safe remote worker updates for `locaility node`.

use std::path::Path;

use serde_json::{json, Value};

use super::super::env_file::{
    read_remote_node_token, remove_remote_node_token, upsert_remote_node_token, validate_node_name,
};
use super::super::ssh::{
    purge_remote_worker, remote_health_and_update, validate_ssh_target, write_remote_node_token,
    SshOpts,
};
use super::{
    load_cfg, nodes_map, parse_url_host_port, reload_local_gateway, save_cfg, slots_array,
    str_field, token_env_of, token_present,
};
use crate::service::DEFAULT_NODE_PORT;

pub struct NodeEditReq {
    pub name: String,
    pub url: Option<String>,
    pub enabled: Option<bool>,
    pub tags: Option<Vec<String>>,
    pub weight: Option<f64>,
    pub priority: Option<i32>,
    pub allow_plaintext: Option<bool>,
    pub ssh_target: Option<String>,
    pub dry_run: bool,
}

pub fn edit_node_exec(state_dir: &Path, req: &NodeEditReq) -> Result<Value, String> {
    let name = validate_node_name(&req.name)?;
    let mut cfg = load_cfg(state_dir);
    let mut nodes = nodes_map(&cfg);
    let Some(node) = nodes.get_mut(&name) else {
        return Err(format!("node '{name}' is not configured"));
    };
    if let Some(url) = req.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        node["url"] = json!(url);
    }
    if let Some(enabled) = req.enabled {
        node["enabled"] = json!(enabled);
    }
    if let Some(tags) = &req.tags {
        node["tags"] = json!(tags);
    }
    if let Some(weight) = req.weight {
        node["weight"] = json!(weight);
    }
    if let Some(priority) = req.priority {
        node["priority"] = json!(priority);
    }
    if let Some(flag) = req.allow_plaintext {
        node["allow_plaintext"] = json!(flag);
    }
    if let Some(target) = req
        .ssh_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        node["ssh_target"] = json!(validate_ssh_target(target)?);
    }
    let token_env = token_env_of(node);
    if req.dry_run {
        return Ok(json!({
            "dry_run": true,
            "action": "edit",
            "node": name,
            "node_config": node,
            "token_present": token_present(&token_env),
        }));
    }
    cfg["nodes"] = Value::Object(nodes);
    save_cfg(state_dir, cfg)?;
    let reloaded = reload_local_gateway(state_dir);
    Ok(json!({
        "action": "edit",
        "node": name,
        "token_env": token_env,
        "token_present": token_present(&token_env),
        "reloaded": reloaded,
    }))
}

pub fn remove_node_exec(
    state_dir: &Path,
    name: &str,
    purge_remote: bool,
    batch_mode: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let name = validate_node_name(name)?;
    let mut cfg = load_cfg(state_dir);
    let mut nodes = nodes_map(&cfg);
    let Some(node) = nodes.get(&name).cloned() else {
        return Err(format!("node '{name}' is not configured"));
    };
    let ssh_target = str_field(&node, "ssh_target");
    let token_env = token_env_of(&node);
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "action": "remove",
            "node": name,
            "token_env": token_env,
            "purge_remote": purge_remote && ssh_target.is_some(),
        }));
    }
    if purge_remote {
        if let Some(target) = ssh_target.as_deref() {
            let opts = SshOpts {
                target: validate_ssh_target(target)?,
                port: node
                    .get("ssh_port")
                    .and_then(Value::as_u64)
                    .and_then(|p| u16::try_from(p).ok()),
                batch_mode,
            };
            let scope = str_field(&node, "service_scope").unwrap_or_else(|| "none".to_string());
            purge_remote_worker(&opts, &scope)?;
        }
    }
    nodes.remove(&name);
    let kept: Vec<Value> = slots_array(&cfg)
        .into_iter()
        .filter(|s| s.get("node").and_then(Value::as_str) != Some(name.as_str()))
        .collect();
    cfg["nodes"] = Value::Object(nodes);
    cfg["slots"] = Value::Array(kept);
    save_cfg(state_dir, cfg)?;
    let token_removed = remove_remote_node_token(&token_env, false)?;
    let reloaded = reload_local_gateway(state_dir);
    Ok(json!({
        "action": "remove",
        "node": name,
        "token_env": token_env,
        "token_removed": token_removed,
        "purged_remote": purge_remote && ssh_target.is_some(),
        "reloaded": reloaded,
    }))
}

/// Zero-downtime 3-step token rotation over SSH (`<new>,<old>` -> coordinator `<new>` -> worker `<new>`).
pub fn rotate_node_token_exec(
    state_dir: &Path,
    name: &str,
    batch_mode: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let name = validate_node_name(name)?;
    let cfg = load_cfg(state_dir);
    let nodes = nodes_map(&cfg);
    let Some(node) = nodes.get(&name) else {
        return Err(format!("node '{name}' is not configured"));
    };
    let ssh_target = str_field(node, "ssh_target").ok_or_else(|| {
        format!("node '{name}' has no ssh_target configured for automatic rotation")
    })?;
    let token_env = token_env_of(node);
    let scope = match str_field(node, "service_scope").as_deref() {
        Some("system") => Some("system"),
        Some("none") => None,
        _ => Some("user"),
    };
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "action": "rotate_token",
            "node": name,
            "token_env": token_env,
            "ssh_target": ssh_target,
        }));
    }
    let new_token = crate::cli_install::role::generate_hex_token_32b()?;
    let old_token = read_remote_node_token(&token_env)?
        .ok_or_else(|| format!("no stored token found for {token_env}"))?;
    let opts = SshOpts {
        target: validate_ssh_target(&ssh_target)?,
        port: node
            .get("ssh_port")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok()),
        batch_mode,
    };
    let overlap = format!("{new_token},{old_token}");
    write_remote_node_token(&opts, &name, &overlap, scope)?;
    upsert_remote_node_token(&token_env, &new_token, false)?;
    let reloaded = reload_local_gateway(state_dir);
    write_remote_node_token(&opts, &name, &new_token, scope)?;
    Ok(json!({
        "action": "rotate_token",
        "node": name,
        "token_env": token_env,
        "token_present": true,
        "reloaded": reloaded,
    }))
}

pub fn update_nodes_exec(
    state_dir: &Path,
    target_name: Option<&str>,
    from_source: bool,
    batch_mode: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let cfg = load_cfg(state_dir);
    let nodes = nodes_map(&cfg);
    let filter = match target_name {
        Some(raw) => Some(validate_node_name(raw)?),
        None => None,
    };
    let mut results = Vec::new();
    for (name, node) in nodes {
        if filter.as_deref().is_some_and(|want| want != name) {
            continue;
        }
        let Some(target) = str_field(&node, "ssh_target") else {
            results.push(json!({"node": name, "status": "skipped_no_ssh"}));
            continue;
        };
        let port = node
            .get("url")
            .and_then(Value::as_str)
            .and_then(parse_url_host_port)
            .and_then(|(_, p)| p)
            .unwrap_or(DEFAULT_NODE_PORT);
        let scope = str_field(&node, "service_scope").unwrap_or_else(|| "user".to_string());
        let opts = SshOpts {
            target: validate_ssh_target(&target)?,
            port: node
                .get("ssh_port")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok()),
            batch_mode,
        };
        let mut entry = remote_health_and_update(&opts, port, &scope, from_source, dry_run)
            .map_err(|e| format!("node '{name}': {e}"))?;
        if entry.is_object() {
            entry["node"] = json!(name);
        }
        results.push(entry);
    }
    if let Some(want) = filter {
        if results.is_empty() {
            return Err(format!("node '{want}' is not configured"));
        }
    }
    Ok(json!({"results": results}))
}
