// crates/locaility-cli/src/mcp/tools_node.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! MCP tool `locaility_node`: secret-free coordinator node management.
//! Every SSH or HTTP operation runs inside `tokio::task::spawn_blocking` with
//! `batch_mode: true` (`BatchMode=yes` + `StrictHostKeyChecking=yes`). Mutating
//! actions default to dry-run (`apply: false`); raw tokens are never accepted
//! as input or returned in outputs.

use std::path::Path;

use serde_json::{json, Value};

use super::tools::{tool_err, tool_ok};
use crate::node::cli::crud::{
    add_node_exec, edit_node_exec, list_nodes_json, remove_node_exec, rotate_node_token_exec,
    status_nodes_json, update_nodes_exec, NodeAddReq, NodeEditReq,
};

pub fn definitions() -> Value {
    json!([
        {
            "name": "locaility_node",
            "description": "Manage distributed worker nodes without exposing secrets. Actions: list, status, add, edit, remove, rotate_token, update. Mutating actions default to dry-run (apply=false); preview first and ask the user for explicit approval before setting apply=true. SSH runs strictly in non-interactive BatchMode with host-key verification.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "status", "add", "edit", "remove", "rotate_token", "update"],
                        "description": "Operation to perform (default: list)."
                    },
                    "name": {
                        "type": "string",
                        "description": "Node name (required for add, edit, remove, rotate_token; optional filter for status and update)."
                    },
                    "ssh_target": {
                        "type": "string",
                        "description": "SSH target [user@]host for provisioning or management (add, edit)."
                    },
                    "ssh_port": {
                        "type": "integer",
                        "description": "Optional SSH port override (add)."
                    },
                    "url": {
                        "type": "string",
                        "description": "Worker HTTP/HTTPS base URL (add, edit)."
                    },
                    "token_env": {
                        "type": "string",
                        "description": "Env var name holding the node token in remote-node.env (add)."
                    },
                    "advertise_host": {
                        "type": "string",
                        "description": "Host or IP advertised by the worker (add)."
                    },
                    "port": {
                        "type": "integer",
                        "description": "Worker listen port (add; default 18770)."
                    },
                    "service_scope": {
                        "type": "string",
                        "enum": ["user", "system", "none"],
                        "description": "Service unit scope when provisioning over SSH (default: user)."
                    },
                    "allow_downloads": {
                        "type": "boolean",
                        "description": "Opt worker in to coordinator-triggered model downloads (add)."
                    },
                    "allow_plaintext": {
                        "type": "boolean",
                        "description": "Allow plaintext http on non-loopback LAN/Tailscale URL (add, edit)."
                    },
                    "layout": {
                        "type": "string",
                        "description": "Optional slot layout ID for remote worker install (add)."
                    },
                    "tags": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Routing tags for tag:<tag> pins (add, edit)."
                    },
                    "weight": {
                        "type": "number",
                        "description": "Dispatch capacity weight (add, edit)."
                    },
                    "priority": {
                        "type": "integer",
                        "description": "Tie-breaker priority (add, edit)."
                    },
                    "enabled": {
                        "type": "boolean",
                        "description": "Enable or drain/disable the node (edit)."
                    },
                    "purge_remote": {
                        "type": "boolean",
                        "description": "Also remove remote locaility-node service and node.env over SSH (remove)."
                    },
                    "from_source": {
                        "type": "boolean",
                        "description": "Allow building from source remotely when prebuilt binary is unavailable (add, update)."
                    },
                    "apply": {
                        "type": "boolean",
                        "description": "false (default) returns a dry-run preview; true executes the change after user approval."
                    }
                },
                "additionalProperties": false
            }
        }
    ])
}

pub async fn call(name: &str, args: &Value, state_dir: &Path) -> Option<Value> {
    if name != "locaility_node" {
        return None;
    }
    Some(call_node(args, state_dir).await)
}

async fn call_node(args: &Value, state_dir: &Path) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list")
        .trim();
    let apply = flag(args, "apply", false);
    let dry_run = !apply;
    let state = state_dir.to_path_buf();
    let name = arg_str(args, "name");

    match action {
        "list" => finish(blocking(move || Ok(list_nodes_json(&state))).await),
        "status" => finish(blocking(move || status_nodes_json(&state, name.as_deref())).await),
        "add" => {
            let Some(node_name) = name else {
                return tool_err("action='add' requires a non-empty 'name' argument".to_string());
            };
            let scope = match parse_scope(args) {
                Ok(s) => s.unwrap_or_else(|| "user".to_string()),
                Err(msg) => return tool_err(msg),
            };
            let req = NodeAddReq {
                name: node_name,
                ssh_target: arg_str(args, "ssh_target"),
                ssh_port: arg_u16(args, "ssh_port"),
                url: arg_str(args, "url"),
                token: None,
                token_env: arg_str(args, "token_env"),
                advertise_host: arg_str(args, "advertise_host"),
                port: arg_u16(args, "port").unwrap_or(0),
                service_scope: scope,
                allow_downloads: flag(args, "allow_downloads", false),
                allow_plaintext: opt_bool(args, "allow_plaintext"),
                layout: arg_str(args, "layout"),
                tags: arg_strs(args, "tags").unwrap_or_default(),
                weight: arg_f64(args, "weight"),
                priority: arg_i32(args, "priority"),
                from_source: flag(args, "from_source", false),
                batch_mode: true,
                dry_run,
            };
            finish(blocking(move || add_node_exec(&state, &req)).await)
        }
        "edit" => {
            let Some(node_name) = name else {
                return tool_err("action='edit' requires a non-empty 'name' argument".to_string());
            };
            let req = NodeEditReq {
                name: node_name,
                url: arg_str(args, "url"),
                enabled: opt_bool(args, "enabled"),
                tags: arg_strs(args, "tags"),
                weight: arg_f64(args, "weight"),
                priority: arg_i32(args, "priority"),
                allow_plaintext: opt_bool(args, "allow_plaintext"),
                ssh_target: arg_str(args, "ssh_target"),
                dry_run,
            };
            finish(blocking(move || edit_node_exec(&state, &req)).await)
        }
        "remove" => {
            let Some(node_name) = name else {
                return tool_err(
                    "action='remove' requires a non-empty 'name' argument".to_string(),
                );
            };
            let purge = flag(args, "purge_remote", false);
            finish(
                blocking(move || remove_node_exec(&state, &node_name, purge, true, dry_run)).await,
            )
        }
        "rotate_token" => {
            let Some(node_name) = name else {
                return tool_err(
                    "action='rotate_token' requires a non-empty 'name' argument".to_string(),
                );
            };
            finish(
                blocking(move || rotate_node_token_exec(&state, &node_name, true, dry_run)).await,
            )
        }
        "update" => {
            let from_source = flag(args, "from_source", false);
            finish(
                blocking(move || {
                    update_nodes_exec(&state, name.as_deref(), from_source, true, dry_run)
                })
                .await,
            )
        }
        other => tool_err(format!(
            "unknown action '{other}' (use list, status, add, edit, remove, rotate_token, update)"
        )),
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("node task failed: {e}"))?
}

fn finish(res: Result<Value, String>) -> Value {
    match res {
        Ok(val) => tool_ok(val.to_string()),
        Err(msg) => tool_err(msg),
    }
}

fn parse_scope(args: &Value) -> Result<Option<String>, String> {
    match args.get("service_scope") {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => match raw.as_str().unwrap_or("").trim() {
            s @ ("user" | "system" | "none") => Ok(Some(s.to_string())),
            _ => Err("invalid service_scope (use user, system, none)".to_string()),
        },
    }
}

fn arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn arg_strs(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    })
}

fn opt_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

fn flag(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn arg_u16(args: &Value, key: &str) -> Option<u16> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())
}

fn arg_i32(args: &Value, key: &str) -> Option<i32> {
    args.get(key)
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
}

fn arg_f64(args: &Value, key: &str) -> Option<f64> {
    args.get(key).and_then(Value::as_f64)
}
