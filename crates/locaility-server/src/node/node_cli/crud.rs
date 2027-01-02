// crates/locaility-server/src/node/node_cli/crud.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared execution core for `locaility node` (CLI and `locaility_node` MCP):
//! coordinator `config.json` CRUD, secret-free JSON views, signed health/slots
//! probes via `http_client`, and SSH-backed provisioning, editing, removal,
//! zero-downtime token rotation, and idle-safe updates.

use std::future::Future;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::env_file::{
    default_token_env_for, get_or_generate_token, read_remote_node_token, upsert_remote_node_token,
    validate_node_name,
};
use super::ssh::{
    host_from_ssh_target, provision_remote_worker, validate_ssh_target, RemoteProvisionReq, SshOpts,
};
use crate::config::Config;
use crate::node::is_loopback_host;
use crate::node_transport::coordinator_headers;
use crate::service::DEFAULT_NODE_PORT;

const DEFAULT_SLOT_GIB: f64 = 8.0;

fn run_sync_http<T: Send + 'static, F>(make_fut: F) -> Option<T>
where
    F: FnOnce() -> std::pin::Pin<Box<dyn Future<Output = Option<T>> + Send>> + Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        return std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            rt.block_on(make_fut())
        })
        .join()
        .ok()
        .flatten();
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    rt.block_on(make_fut())
}

fn cfg_path(state_dir: &Path) -> PathBuf {
    state_dir.join("config.json")
}

fn load_cfg(state_dir: &Path) -> Value {
    crate::cli_kit::load_config_json(state_dir)
}

fn save_cfg(state_dir: &Path, mut cfg: Value) -> Result<(), String> {
    let _ = crate::version::backup_config(state_dir);
    crate::schema::stamp_config_schema_version(&mut cfg);
    let body = serde_json::to_vec_pretty(&cfg)
        .map_err(|e| format!("cannot serialize config.json: {e}"))?;
    crate::kit::atomic_write(&cfg_path(state_dir), &body, None)
        .map_err(|e| format!("cannot write config.json: {e}"))
}

fn nodes_map(cfg: &Value) -> Map<String, Value> {
    cfg.get("nodes")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn slots_array(cfg: &Value) -> Vec<Value> {
    cfg.get("slots")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn str_field(node: &Value, key: &str) -> Option<String> {
    node.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn token_env_of(node: &Value) -> String {
    str_field(node, "token_env").unwrap_or_else(|| "LOCAILITY_NODE_TOKEN".to_string())
}

fn token_present(token_env: &str) -> bool {
    read_remote_node_token(token_env).ok().flatten().is_some()
}

fn node_slots(slots: &[Value], name: &str) -> Vec<Value> {
    slots
        .iter()
        .filter(|s| s.get("node").and_then(Value::as_str) == Some(name))
        .cloned()
        .collect()
}

fn node_view(name: &str, node: &Value, slots: &[Value]) -> Value {
    let token_env = token_env_of(node);
    let uuid = str_field(node, "uuid")
        .filter(|u| crate::slot_identity::is_valid_uuid(u))
        .unwrap_or_else(|| crate::slot_identity::deterministic_uuid("node", name));
    json!({
        "name": name,
        "uuid": uuid,
        "url": str_field(node, "url").unwrap_or_default(),
        "enabled": node.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        "token_env": token_env,
        "token_present": token_present(&token_env),
        "ssh_target": str_field(node, "ssh_target"),
        "service_scope": str_field(node, "service_scope").unwrap_or_else(|| "none".to_string()),
        "tags": node.get("tags").and_then(Value::as_array).cloned().unwrap_or_default(),
        "weight": node.get("weight").and_then(Value::as_f64),
        "priority": node.get("priority").and_then(Value::as_i64),
        "slots": node_slots(slots, name),
    })
}

fn probe_signed_get(url: &str, token_env: &str) -> Option<Value> {
    let owned_url = url.to_string();
    let owned_hdrs = coordinator_headers(token_env, None, "GET", url, &[]);
    run_sync_http(move || {
        Box::pin(async move {
            let borrowed: Vec<(&str, String)> = owned_hdrs
                .iter()
                .map(|(k, v)| (k.as_str(), v.clone()))
                .collect();
            match crate::http_client::get_json(&owned_url, &borrowed, 2.0).await {
                Ok((200..=299, v)) => Some(v),
                _ => None,
            }
        })
    })
}

/// POST `{}` to the local coordinator `/admin/reload` when running.
pub fn reload_local_gateway(state_dir: &Path) -> bool {
    let Ok(cfg) = Config::load(&cfg_path(state_dir)) else {
        return false;
    };
    let url = format!("{}/admin/reload", crate::cli_use::gateway_url(&cfg));
    let admin_env = cfg.gateway.admin_token_env.clone();
    run_sync_http(move || {
        Box::pin(async move {
            let hdrs = crate::http_client::bearer_headers(&admin_env);
            let ok = matches!(
                crate::http_client::post_json(&url, &hdrs, &json!({}), 2.0).await,
                Ok((200..=299, _))
            );
            Some(ok)
        })
    })
    .unwrap_or(false)
}

/// Secret-free listing of configured nodes and their coordinator slots.
pub fn list_nodes_json(state_dir: &Path) -> Value {
    let cfg = load_cfg(state_dir);
    let slots = slots_array(&cfg);
    let nodes = nodes_map(&cfg);
    let mut out: Vec<Value> = nodes
        .iter()
        .map(|(name, node)| node_view(name, node, &slots))
        .collect();
    out.sort_by(|a, b| {
        let na = a.get("name").and_then(Value::as_str).unwrap_or("");
        let nb = b.get("name").and_then(Value::as_str).unwrap_or("");
        crate::slot_identity::priority_node_cmp(na, nb)
    });
    json!({"nodes": out})
}

/// Listing plus a live `/health` probe per selected node (accepts name or UUID).
pub fn status_nodes_json(state_dir: &Path, filter_name: Option<&str>) -> Result<Value, String> {
    let listing = list_nodes_json(state_dir);
    let nodes = listing
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let selected: Vec<Value> = match filter_name {
        Some(want) => {
            let q = want.trim();
            if q.is_empty() {
                return Err("node name must not be empty".to_string());
            }
            let found: Vec<Value> = nodes
                .into_iter()
                .filter(|n| {
                    let nm = n.get("name").and_then(Value::as_str).unwrap_or("");
                    let uu = n.get("uuid").and_then(Value::as_str).unwrap_or("");
                    crate::slot_identity::matches_entity_ref(nm, uu, q)
                })
                .collect();
            if found.is_empty() {
                let _ = validate_node_name(q)?;
                return Err(format!("node '{q}' is not configured"));
            }
            found
        }
        None => nodes,
    };
    let mut out = Vec::with_capacity(selected.len());
    for mut entry in selected {
        let url = entry
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let token_env = entry
            .get("token_env")
            .and_then(Value::as_str)
            .unwrap_or("LOCAILITY_NODE_TOKEN")
            .to_string();
        let health = if url.is_empty() {
            Value::Null
        } else {
            probe_signed_get(&format!("{}/health", url.trim_end_matches('/')), &token_env)
                .unwrap_or(Value::Null)
        };
        entry["reachable"] = json!(!health.is_null());
        entry["health"] = health;
        out.push(entry);
    }
    Ok(json!({"nodes": out}))
}

pub struct NodeAddReq {
    pub name: String,
    pub ssh_target: Option<String>,
    pub ssh_port: Option<u16>,
    pub url: Option<String>,
    pub token: Option<String>,
    pub token_env: Option<String>,
    pub advertise_host: Option<String>,
    pub port: u16,
    pub service_scope: String,
    pub allow_downloads: bool,
    pub allow_plaintext: Option<bool>,
    pub layout: Option<String>,
    pub tags: Vec<String>,
    pub weight: Option<f64>,
    pub priority: Option<i32>,
    pub from_source: bool,
    pub batch_mode: bool,
    pub dry_run: bool,
}

fn parse_url_host_port(url: &str) -> Option<(String, Option<u16>)> {
    let uri: axum::http::Uri = url.parse().ok()?;
    let host = uri
        .host()?
        .trim_matches(|c| c == '[' || c == ']')
        .to_string();
    (!host.is_empty()).then_some((host, uri.port_u16()))
}

fn default_slot(_name: &str) -> Value {
    json!({
        "name": "worker-gpu",
        "role": "general",
        "device": "gpu",
        "memory_gib": DEFAULT_SLOT_GIB,
        "max_concurrency": 1,
        "tensor_parallel_size": 1,
    })
}

fn normalize_slots(raw_slots: Vec<Value>, name: &str) -> Vec<Value> {
    if raw_slots.is_empty() {
        return vec![default_slot(name)];
    }
    raw_slots
}

/// Provision (optional SSH), register, and hot-reload a worker node.
pub fn add_node_exec(state_dir: &Path, req: &NodeAddReq) -> Result<Value, String> {
    let name = validate_node_name(&req.name)?;
    let token_env = req
        .token_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_token_env_for(&name));
    if req.ssh_target.is_none() && req.url.is_none() {
        return Err("either --ssh or --url is required".to_string());
    }
    let ssh_target = match req.ssh_target.as_deref() {
        Some(t) => Some(validate_ssh_target(t)?),
        None => None,
    };
    let advertise_host = req
        .advertise_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            ssh_target
                .as_deref()
                .map(host_from_ssh_target)
                .filter(|h| !h.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            req.url
                .as_deref()
                .and_then(parse_url_host_port)
                .map(|(h, _)| h)
        })
        .ok_or_else(|| "cannot derive advertise host from --ssh or --url".to_string())?;
    let port = if req.port == 0 {
        DEFAULT_NODE_PORT
    } else {
        req.port
    };
    let url = req
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("http://{advertise_host}:{port}"));
    let allow_plaintext = req
        .allow_plaintext
        .unwrap_or_else(|| url.starts_with("http://") && !is_loopback_host(&advertise_host));

    if req.dry_run {
        return Ok(json!({
            "dry_run": true,
            "action": "add",
            "node": name,
            "url": url,
            "token_env": token_env,
            "ssh_target": ssh_target,
            "service_scope": req.service_scope,
            "allow_plaintext": allow_plaintext,
        }));
    }

    let token = match req.token.clone().filter(|t| !t.trim().is_empty()) {
        Some(t) => t,
        None => get_or_generate_token(&token_env)?,
    };
    upsert_remote_node_token(&token_env, &token, false)?;

    let coord_uuid = Config::load(&cfg_path(state_dir))
        .ok()
        .map(|c| c.host_uuid())
        .or_else(|| Some(crate::slot_identity::deterministic_uuid("host", "local")));
    let (mut slots, remote_info, discovered_worker_uuid) =
        if let Some(target) = ssh_target.as_deref() {
            let out = provision_remote_worker(&RemoteProvisionReq {
                ssh: SshOpts {
                    target: target.to_string(),
                    port: req.ssh_port,
                    batch_mode: req.batch_mode,
                },
                node_id: name.clone(),
                token,
                coordinator_uuid: coord_uuid,
                node_port: port,
                advertise_host,
                service_scope: req.service_scope.clone(),
                allow_downloads: req.allow_downloads,
                layout: req.layout.clone(),
                from_source: req.from_source,
            })?;
            let info = json!({
                "os": out.os,
                "arch": out.arch,
                "delivery": out.delivery,
                "version": out.version,
            });
            (
                normalize_slots(out.slots, &name),
                Some(info),
                out.worker_uuid,
            )
        } else {
            let slots_url = format!("{}/slots", url.trim_end_matches('/'));
            let resp = probe_signed_get(&slots_url, &token_env);
            let w_uuid = resp
                .as_ref()
                .and_then(|v| v.get("worker_uuid"))
                .and_then(Value::as_str)
                .filter(|u| crate::slot_identity::is_valid_uuid(u))
                .map(str::to_ascii_lowercase);
            let discovered = resp
                .and_then(|v| v.get("slots").and_then(Value::as_array).cloned())
                .unwrap_or_default();
            (normalize_slots(discovered, &name), None, w_uuid)
        };

    let mut cfg = load_cfg(state_dir);
    let other_slots: Vec<Value> = slots_array(&cfg)
        .into_iter()
        .filter(|s| s.get("node").and_then(Value::as_str) != Some(name.as_str()))
        .collect();
    crate::slot_identity::assign_registered_worker_slots(&name, &mut slots, &other_slots)?;

    let existing_node_uuid = nodes_map(&cfg)
        .get(&name)
        .and_then(|n| str_field(n, "uuid"))
        .filter(|u| crate::slot_identity::is_valid_uuid(u))
        .map(|u| u.to_ascii_lowercase());
    let worker_uuid = match existing_node_uuid.or(discovered_worker_uuid) {
        Some(u) => u,
        None => crate::slot_identity::generate_uuid_v4()?,
    };

    let mut node = json!({
        "url": url,
        "uuid": worker_uuid,
        "token_env": token_env,
        "node_id": name,
        "allow_plaintext": allow_plaintext,
        "tags": req.tags,
        "enabled": true,
        "service_scope": req.service_scope,
    });
    if let Some(weight) = req.weight {
        node["weight"] = json!(weight);
    }
    if let Some(priority) = req.priority {
        node["priority"] = json!(priority);
    }
    if let Some(target) = ssh_target.clone() {
        node["ssh_target"] = json!(target);
    }
    if let Some(sp) = req.ssh_port {
        node["ssh_port"] = json!(sp);
    }

    let mut nodes = nodes_map(&cfg);
    nodes.insert(name.clone(), node);
    cfg["nodes"] = Value::Object(nodes);
    let mut all_slots = other_slots;
    all_slots.extend(slots.clone());
    all_slots.sort_by(|a, b| {
        let na = a.get("name").and_then(Value::as_str).unwrap_or("");
        let nb = b.get("name").and_then(Value::as_str).unwrap_or("");
        let node_a = a.get("node").and_then(Value::as_str).unwrap_or("local");
        let node_b = b.get("node").and_then(Value::as_str).unwrap_or("local");
        let da = a.get("device").and_then(Value::as_str).unwrap_or("gpu");
        let db = b.get("device").and_then(Value::as_str).unwrap_or("gpu");
        crate::slot_identity::priority_slot_node_cmp(na, node_a, da, nb, node_b, db)
    });
    cfg["slots"] = Value::Array(all_slots);

    save_cfg(state_dir, cfg)?;
    let reloaded = reload_local_gateway(state_dir);
    Ok(json!({
        "action": "add",
        "node": name,
        "url": url,
        "token_env": token_env,
        "token_present": true,
        "ssh_target": ssh_target,
        "service_scope": req.service_scope,
        "remote": remote_info,
        "slots": slots,
        "reloaded": reloaded,
    }))
}

#[path = "crud_mutate.rs"]
mod mutate;
pub use mutate::{
    edit_node_exec, remove_node_exec, rotate_node_token_exec, update_nodes_exec, NodeEditReq,
};
