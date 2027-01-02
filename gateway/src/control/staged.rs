// gateway/src/control/staged.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Staged-for-idle mutation payloads, summaries, outcomes, and action executor.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::Config;
use crate::control::config_diff::{
    apply_config_mutation_delta, persist_setup_tracking, validate_candidate_config,
    ConfigMutationDelta,
};
use crate::control::locks::LockScope;
use crate::kit;
use crate::node::cli::crud::{
    edit_node_exec, remove_node_exec, rotate_node_token_exec, update_nodes_exec, NodeEditReq,
};
use crate::state::AppState;

pub(crate) const BACKUP_PREFIX: &str = "config.json.locaility-bak-";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagedApplyOutcome {
    Applied { restart_needed: bool },
    DeferredLocked,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StagedAction {
    ConfigWrite {
        delta: ConfigMutationDelta,
    },
    RestoreBackup {
        backup_name: String,
    },
    NodeMutation {
        op: String, // "edit" | "remove" | "rotate_token" | "update"
        node: String,
        args: serde_json::Value,
    },
    ModelRemove {
        models: Vec<String>,
    },
    RemoteNodeConfig {
        node: String,
        delta: ConfigMutationDelta,
    },
    RemoteNodeRestoreBackup {
        node: String,
        backup_name: String,
    },
    RemoteNodeServiceRestart {
        node: String,
    },
    RemoteNodeModels {
        node: String,
        body: serde_json::Value,
    },
}

impl StagedAction {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::ConfigWrite { .. } => "config_write",
            Self::RestoreBackup { .. } => "restore_backup",
            Self::NodeMutation { .. } => "node_mutation",
            Self::ModelRemove { .. } => "model_remove",
            Self::RemoteNodeConfig { .. } => "remote_node_config",
            Self::RemoteNodeRestoreBackup { .. } => "remote_node_restore_backup",
            Self::RemoteNodeServiceRestart { .. } => "remote_node_service_restart",
            Self::RemoteNodeModels { .. } => "remote_node_models",
        }
    }

    pub fn target_node(&self) -> Option<&str> {
        match self {
            Self::RemoteNodeConfig { node, .. }
            | Self::RemoteNodeRestoreBackup { node, .. }
            | Self::RemoteNodeServiceRestart { node }
            | Self::RemoteNodeModels { node, .. } => Some(node.as_str()),
            _ => None,
        }
    }

    pub fn affects_local_coordinator(&self) -> bool {
        self.target_node().is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StagedItemSummary {
    pub id: String,
    pub created_at: String,
    pub kind: String,
    pub summary: String,
    pub scopes: Vec<LockScope>,
    pub restart_needed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AppliedRecord {
    pub id: String,
    pub finished_at: String,
    pub summary: String,
    pub ok: bool,
    pub restart_needed: bool,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
}

pub(crate) struct StagedItem {
    pub summary: StagedItemSummary,
    pub action: StagedAction,
}

fn resolve_config_and_state_dir(state: &AppState) -> Result<(PathBuf, PathBuf), String> {
    let Some(cfg_path) = state.config_path.clone() else {
        return Err("gateway was started without a config file".to_string());
    };
    let state_dir = cfg_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            format!(
                "cannot determine state directory for {}",
                cfg_path.display()
            )
        })?;
    Ok((cfg_path, state_dir))
}

pub(crate) fn backup_and_write_config(
    cfg_path: &Path,
    state_dir: &Path,
    mut next_val: Value,
) -> Result<Value, String> {
    if !next_val.is_object() {
        return Err("config root must be a JSON object".to_string());
    }
    crate::schema::stamp_config_schema_version(&mut next_val);
    Config::from_value(&next_val)?;

    let mut body = serde_json::to_string_pretty(&next_val)
        .map_err(|e| format!("cannot encode config JSON: {e}"))?;
    body.push('\n');

    fs::create_dir_all(state_dir).map_err(|e| format!("cannot create state dir: {e}"))?;
    if cfg_path == state_dir.join("config.json") {
        crate::version::backup_config(state_dir)?;
    } else if cfg_path.is_file() {
        let stamp = crate::clock::utc_compact_stamp();
        kit::backup_file(cfg_path, None, &stamp)?;
    }
    kit::atomic_write(cfg_path, body.as_bytes(), None)?;
    Ok(next_val)
}

pub(crate) fn validate_backup_filename(raw_name: &str) -> Result<&str, String> {
    let name = raw_name.trim();
    if !name.starts_with(BACKUP_PREFIX) || name.len() <= BACKUP_PREFIX.len() {
        return Err(format!(
            "invalid backup filename '{raw_name}': must start with '{BACKUP_PREFIX}'"
        ));
    }
    if name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.bytes().any(|b| b.is_ascii_control())
        || Path::new(name).file_name().and_then(|s| s.to_str()) != Some(name)
    {
        return Err(format!(
            "invalid backup filename '{raw_name}': path separators and traversal are not allowed"
        ));
    }
    Ok(name)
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

fn execute_node_mutation_sync(
    state_dir: &Path,
    op: &str,
    node: &str,
    args: &Value,
) -> Result<(), String> {
    let node_trimmed = node.trim();
    match op.trim() {
        "edit" => {
            if node_trimmed.is_empty() {
                return Err("node edit requires a non-empty node name".to_string());
            }
            let req = NodeEditReq {
                name: node_trimmed.to_string(),
                url: arg_str(args, "url"),
                enabled: args.get("enabled").and_then(Value::as_bool),
                tags: arg_strs(args, "tags"),
                weight: args.get("weight").and_then(Value::as_f64),
                priority: args
                    .get("priority")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok()),
                allow_plaintext: args.get("allow_plaintext").and_then(Value::as_bool),
                ssh_target: arg_str(args, "ssh_target"),
                dry_run: false,
            };
            edit_node_exec(state_dir, &req).map(|_| ())
        }
        "remove" => {
            if node_trimmed.is_empty() {
                return Err("node remove requires a non-empty node name".to_string());
            }
            let purge_remote = args
                .get("purge_remote")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            remove_node_exec(state_dir, node_trimmed, purge_remote, true, false).map(|_| ())
        }
        "rotate_token" => {
            if node_trimmed.is_empty() {
                return Err("node rotate_token requires a non-empty node name".to_string());
            }
            rotate_node_token_exec(state_dir, node_trimmed, true, false).map(|_| ())
        }
        "update" => {
            let from_source = args
                .get("from_source")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let target = if node_trimmed.is_empty() || node_trimmed == "*" || node_trimmed == "all"
            {
                None
            } else {
                Some(node_trimmed)
            };
            update_nodes_exec(state_dir, target, from_source, true, false).map(|_| ())
        }
        "authorize_sharding" => {
            if node_trimmed.is_empty() {
                return Err("node authorize_sharding requires a non-empty node name".to_string());
            }
            crate::node::cli::sharding_ssh::authorize_coordinator_sharding_exec(
                state_dir,
                node_trimmed,
                true,
                false,
            )
            .map(|_| ())
        }
        other => Err(format!(
            "unsupported staged node operation '{other}' (expected edit, remove, rotate_token, update, or authorize_sharding)"
        )),
    }
}

pub(crate) fn remove_models_from_value(
    cfg_val: &mut Value,
    targets: &BTreeSet<String>,
) -> Result<usize, String> {
    let Some(models_slot) = cfg_val.get_mut("models") else {
        return Ok(0);
    };
    match models_slot {
        Value::Object(map) => {
            let mut removed = 0usize;
            for name in targets {
                if map.remove(name).is_some() {
                    removed += 1;
                }
            }
            Ok(removed)
        }
        Value::Array(arr) => {
            let before = arr.len();
            arr.retain(|item| {
                item.get("name")
                    .and_then(Value::as_str)
                    .is_none_or(|n| !targets.contains(n))
            });
            Ok(before.saturating_sub(arr.len()))
        }
        _ => Err("config 'models' field must be an object or array".to_string()),
    }
}

async fn reload_and_check_restart(state: &AppState) -> Result<bool, String> {
    let diff = crate::admin::reload_from_disk(state).await?;
    Ok(diff.get("restart_needed").and_then(Value::as_bool) == Some(true))
}

pub async fn apply_staged_action(
    state: &AppState,
    action: &StagedAction,
) -> Result<StagedApplyOutcome, String> {
    match action {
        StagedAction::RemoteNodeConfig { node, delta } => {
            return crate::control::remote_node_exec::execute_remote_staged_config(
                state, node, delta,
            )
            .await;
        }
        StagedAction::RemoteNodeRestoreBackup { node, backup_name } => {
            return crate::control::remote_node_exec::execute_remote_staged_restore(
                state,
                node,
                backup_name,
            )
            .await;
        }
        StagedAction::RemoteNodeServiceRestart { node } => {
            return crate::control::remote_node_exec::execute_remote_staged_restart(state, node)
                .await;
        }
        StagedAction::RemoteNodeModels { node, body } => {
            return crate::control::remote_node_exec::execute_remote_staged_models(
                state, node, body,
            )
            .await;
        }
        _ => {}
    }

    let (cfg_path, state_dir) = resolve_config_and_state_dir(state)?;

    let restart_needed = match action {
        StagedAction::ConfigWrite { delta } => {
            let raw = fs::read_to_string(&cfg_path)
                .map_err(|e| format!("cannot read {}: {e}", cfg_path.display()))?;
            let current_cfg: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("cannot parse {}: {e}", cfg_path.display()))?;
            let (next_cfg, _, seen_options, answered_prefs) =
                apply_config_mutation_delta(&state_dir, &current_cfg, delta)?;
            let stamped = backup_and_write_config(&cfg_path, &state_dir, next_cfg)?;
            persist_setup_tracking(&state_dir, &stamped, &seen_options, &answered_prefs)?;
            reload_and_check_restart(state).await
        }
        StagedAction::RestoreBackup { backup_name } => {
            let clean_name = validate_backup_filename(backup_name)?;
            let backup_path = state_dir.join(clean_name);
            if !backup_path.is_file() {
                return Err(format!("backup file '{}' does not exist", clean_name));
            }
            let raw = fs::read_to_string(&backup_path)
                .map_err(|e| format!("cannot read backup '{}': {e}", clean_name))?;
            let mut parsed: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("backup '{}' is not valid JSON: {e}", clean_name))?;
            crate::schema::stamp_config_schema_version(&mut parsed);
            validate_candidate_config(&parsed)?;
            backup_and_write_config(&cfg_path, &state_dir, parsed)?;
            reload_and_check_restart(state).await
        }
        StagedAction::NodeMutation { op, node, args } => {
            let op_owned = op.clone();
            let node_owned = node.clone();
            let args_owned = args.clone();
            let dir_owned = state_dir.clone();
            tokio::task::spawn_blocking(move || {
                execute_node_mutation_sync(&dir_owned, &op_owned, &node_owned, &args_owned)
            })
            .await
            .map_err(|e| format!("staged node mutation worker failed: {e}"))??;
            reload_and_check_restart(state).await
        }
        StagedAction::ModelRemove { models } => {
            let targets: BTreeSet<String> = models
                .iter()
                .map(|m| m.trim())
                .filter(|m| !m.is_empty())
                .map(str::to_string)
                .collect();
            if targets.is_empty() {
                return Err("no model names provided for removal".to_string());
            }
            let raw = fs::read_to_string(&cfg_path)
                .map_err(|e| format!("cannot read {}: {e}", cfg_path.display()))?;
            let mut cfg_val: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("cannot parse {}: {e}", cfg_path.display()))?;
            remove_models_from_value(&mut cfg_val, &targets)?;
            backup_and_write_config(&cfg_path, &state_dir, cfg_val)?;
            reload_and_check_restart(state).await
        }
        StagedAction::RemoteNodeConfig { .. }
        | StagedAction::RemoteNodeRestoreBackup { .. }
        | StagedAction::RemoteNodeServiceRestart { .. }
        | StagedAction::RemoteNodeModels { .. } => unreachable!(),
    }?;
    Ok(StagedApplyOutcome::Applied { restart_needed })
}
