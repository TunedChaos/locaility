// crates/locaility-server/src/node/node_cli/sharding_ssh.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! BatchMode SSH helper for authorizing the coordinator's `host_uuid` in a
//! remote worker's `node.allowed_coordinators` list (`POST /admin/control/nodes`
//! `action = "authorize_sharding"`), creating a timestamped worker backup first.

use std::path::Path;

use serde_json::{json, Value};

use super::env_file::validate_node_name;
use super::ssh::{run_remote_cmd, validate_ssh_target, SshOpts};
use crate::config::Config;

pub fn authorize_coordinator_sharding_exec(
    state_dir: &Path,
    node_name: &str,
    batch_mode: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let name = validate_node_name(node_name)?;
    let cfg_path = state_dir.join("config.json");
    let cfg_val: Value = std::fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    let coord_uuid = match Config::load(&cfg_path) {
        Ok(cfg) => cfg.host_uuid().to_ascii_lowercase(),
        Err(_) => crate::slot_identity::deterministic_uuid("host", "local"),
    };
    let node = cfg_val
        .get("nodes")
        .and_then(|n| n.get(&name))
        .ok_or_else(|| format!("node '{name}' is not configured"))?;
    let ssh_target = node
        .get("ssh_target")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "node '{name}' has no ssh_target configured; set an SSH target in Edit Node or add coordinator UUID '{coord_uuid}' to worker node.allowed_coordinators"
            )
        })?;
    let target = validate_ssh_target(ssh_target)?;
    let ssh_port = node
        .get("ssh_port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok());

    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "action": "authorize_sharding",
            "node": name,
            "coordinator_uuid": coord_uuid,
            "ssh_target": target,
        }));
    }

    let opts = SshOpts {
        target: target.clone(),
        port: ssh_port,
        batch_mode,
    };
    let remote_raw = run_remote_cmd(
        &opts,
        "cat \"$HOME/.local/state/locaility/config.json\" 2>/dev/null || printf '{}'",
        &[],
    )?;
    let mut remote_val: Value = serde_json::from_str(&remote_raw)
        .map_err(|e| format!("remote config is not valid JSON: {e}"))?;
    let Some(root) = remote_val.as_object_mut() else {
        return Err("remote config is not a JSON object".to_string());
    };
    let node_obj = root.entry("node".to_string()).or_insert_with(|| json!({}));
    if !node_obj.is_object() {
        *node_obj = json!({});
    }
    let allowed_val = node_obj
        .as_object_mut()
        .expect("checked object")
        .entry("allowed_coordinators".to_string())
        .or_insert_with(|| json!([]));
    if !allowed_val.is_array() {
        *allowed_val = json!([]);
    }
    let allowed_arr = allowed_val.as_array_mut().expect("checked array");
    let already_present = allowed_arr
        .iter()
        .filter_map(Value::as_str)
        .any(|s| s.eq_ignore_ascii_case(&coord_uuid));
    if !already_present {
        allowed_arr.push(json!(coord_uuid));
    }
    let allowed: Vec<String> = allowed_arr
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();

    if !already_present {
        let updated = serde_json::to_string_pretty(&remote_val)
            .map_err(|e| format!("failed to serialize updated config: {e}"))?;
        let write_script = "set -eu; umask 077; DIR=\"$HOME/.local/state/locaility\"; \
            mkdir -p \"$DIR\"; CFG=\"$DIR/config.json\"; \
            if [ -f \"$CFG\" ]; then cp -p \"$CFG\" \"$CFG.locaility-bak-$(date +%Y%m%d-%H%M%S)\"; fi; \
            tmp=\"$DIR/.config.json.$$\"; cat > \"$tmp\"; mv -f \"$tmp\" \"$CFG\"";
        run_remote_cmd(&opts, write_script, updated.as_bytes())?;
    }

    Ok(json!({
        "action": "authorize_sharding",
        "node": name,
        "coordinator_uuid": coord_uuid,
        "ssh_target": target,
        "already_present": already_present,
        "allowed_coordinators": allowed,
    }))
}
