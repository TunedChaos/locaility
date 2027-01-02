// crates/locaility-cli/src/cli/cli_install_role.rs
//! Machine role selection for `locaility install` (primary gateway, worker
//! node, or both), layout slot JSON rendering, and private `0600` worker
//! `~/.config/locaility/node.env` provisioning. Tokens are never printed.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::planner::{self, LayoutOption};
use crate::service::{cmd_service, service_file_path_for, Scope, Target, DEFAULT_NODE_PORT};

/// What this machine does in the fleet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MachineRole {
    /// Coordinator gateway and local runtime.
    Primary,
    /// Dedicated worker node serving a remote coordinator gateway.
    Worker,
    /// Local coordinator gateway plus a `locaility-node` worker service.
    Both,
}

impl MachineRole {
    /// Accepts `1`/`primary`/`gateway`, `2`/`worker`/`node`, `3`/`both`/`all`.
    pub fn parse(raw: &str) -> Result<MachineRole, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "primary" | "gateway" => Ok(MachineRole::Primary),
            "2" | "worker" | "node" => Ok(MachineRole::Worker),
            "3" | "both" | "all" => Ok(MachineRole::Both),
            other => Err(format!(
                "machine role must be 1 (primary), 2 (worker), or 3 (both), got '{other}'"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            MachineRole::Primary => "primary",
            MachineRole::Worker => "worker",
            MachineRole::Both => "both",
        }
    }
}

/// Pure: serialize a chosen `LayoutOption` into `config.json` `slots[]` entries.
/// Reused by `locaility install` and `locaility node add` so slot rendering
/// stays identical across local and remote workers.
pub(crate) fn build_layout_slots_json_for_role(
    chosen: &LayoutOption,
    role: MachineRole,
) -> Vec<Value> {
    let scope = if role == MachineRole::Worker {
        "worker"
    } else {
        "local"
    };
    planner::build_slots_for_scope(chosen, scope)
        .into_iter()
        .map(|s| {
            let uuid = crate::slot_identity::generate_uuid_v4().unwrap_or_else(|_| {
                crate::slot_identity::deterministic_uuid("slot", &format!("{scope}:{}", s.name))
            });
            let mut slot = json!({
                "name": s.name,
                "uuid": uuid,
                "role": s.role,
                "memory_gib": s.memory_gib,
                "max_concurrency": s.max_concurrency,
                "tensor_parallel_size": s.tensor_parallel_size,
            });
            if let Some(dev) = s.device {
                slot["device"] = json!(dev);
            }
            if s.keep_warm {
                slot["keep_warm"] = json!(true);
            }
            if let Some(idle) = s.idle_timeout_s {
                slot["idle_timeout_s"] = json!(idle);
            }
            slot
        })
        .collect()
}

pub(crate) fn apply_install_slot_layout_and_migration(
    cfg_val: &mut Value,
    chosen: &LayoutOption,
    existing_slots: &[Value],
    preserve_existing_slots: bool,
    machine_role: MachineRole,
    hardware_profile: &str,
) {
    if !preserve_existing_slots {
        if let Some(obj) = cfg_val.as_object_mut() {
            obj.insert(
                "layout".into(),
                json!({
                    "id": chosen.id,
                    "name": chosen.name,
                    "context": chosen.context,
                    "examples": chosen.examples,
                }),
            );
            let mut slots_json = build_layout_slots_json_for_role(chosen, machine_role);
            for slot in existing_slots {
                if slot
                    .get("node")
                    .and_then(Value::as_str)
                    .is_some_and(|n| !n.is_empty() && n != "local")
                {
                    slots_json.push(slot.clone());
                }
            }
            obj.insert("slots".into(), Value::Array(slots_json));
        }
    }
    let _ = crate::slot_migration::migrate_config_identities_and_slots(cfg_val, hardware_profile);
}

/// Resolve machine role from `--role`, saved config, installed units, or TTY prompt.
pub fn resolve_role(
    role_arg: Option<&str>,
    cfg_val: &Value,
    interactive: bool,
) -> Result<MachineRole, String> {
    if let Some(raw) = role_arg.map(str::trim).filter(|s| !s.is_empty()) {
        return MachineRole::parse(raw);
    }
    if let Some(saved) = cfg_val
        .pointer("/setup/machine_role")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(role) = MachineRole::parse(saved) {
            return Ok(role);
        }
    }
    let default = detect_role().unwrap_or(MachineRole::Primary);
    if !interactive {
        return Ok(default);
    }
    let answer = super::prompt_line(
        "Machine role (1=primary, 2=worker, 3=both)",
        default.as_str(),
    );
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        return Ok(default);
    }
    MachineRole::parse(trimmed)
}

fn unit_installed(os: &str, target: Target) -> bool {
    let user = service_file_path_for(os, target, Scope::User).is_some_and(|p| p.is_file());
    let system = if os == "linux" {
        service_file_path_for(os, target, Scope::System).is_some_and(|p| p.is_file())
    } else {
        false
    };
    user || system
}

fn detect_role() -> Option<MachineRole> {
    let os = std::env::consts::OS;
    if os != "linux" && os != "macos" {
        return None;
    }
    let gateway = unit_installed(os, Target::Gateway);
    let node = unit_installed(os, Target::Node);
    if node && !gateway {
        Some(MachineRole::Worker)
    } else if gateway && node {
        Some(MachineRole::Both)
    } else {
        None
    }
}

pub(crate) use locaility_core::crypto::env_value;
pub use locaility_core::crypto::generate_hex_token_32b;

fn home_dir() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .ok_or_else(|| "cannot determine home directory (HOME is unset)".to_string())
}

/// Ensure `~/.config/locaility/node.env` exists with mode `0600`. Existing
/// `LOCAILITY_NODE_TOKEN` and `LOCAILITY_NODE_ID` values are preserved.
pub fn ensure_worker_node_env(node_id: &str, dry_run: bool) -> Result<PathBuf, String> {
    let id = node_id.trim();
    if id.is_empty() {
        return Err("node id must not be empty".to_string());
    }
    let path = home_dir()?
        .join(".config")
        .join("locaility")
        .join("node.env");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut token = env_value(&existing, "LOCAILITY_NODE_TOKEN");
    let mut saved_id = env_value(&existing, "LOCAILITY_NODE_ID");
    let mut changed = false;
    if token.is_none() {
        token = Some(generate_hex_token_32b()?);
        changed = true;
    }
    if saved_id.is_none() {
        saved_id = Some(id.to_string());
        changed = true;
    }
    if !changed && path.is_file() {
        return Ok(path);
    }
    if dry_run {
        println!(
            "# dry-run: would write {} (mode 0600, token kept private)",
            path.display()
        );
        return Ok(path);
    }
    let mut lines: Vec<String> = existing
        .lines()
        .map(str::to_string)
        .filter(|l| {
            let t = l.trim();
            !(t.starts_with("LOCAILITY_NODE_TOKEN=") || t.starts_with("LOCAILITY_NODE_ID="))
        })
        .collect();
    lines.push(format!(
        "LOCAILITY_NODE_ID={}",
        saved_id.unwrap_or_default()
    ));
    lines.push(format!(
        "LOCAILITY_NODE_TOKEN={}",
        token.unwrap_or_default()
    ));
    let body = format!("{}\n", lines.join("\n"));
    crate::kit::atomic_write_private(&path, body.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

fn node_id_for(state_dir: &Path) -> String {
    let cfg = crate::cli_kit::load_config_json(state_dir);
    if let Some(id) = cfg
        .pointer("/setup/node_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return id.to_string();
    }
    std::env::var("LOCAILITY_NODE_ID")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::env::var("HOSTNAME")
                .or_else(|_| std::env::var("COMPUTERNAME"))
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_else(|| "local-worker".to_string())
}

/// Complete worker-role setup: private `0600` `node.env`, interactive service
/// offer (or non-interactive command hint), and secret-free pairing command.
pub fn finish_worker_role(
    state_dir: &Path,
    role: MachineRole,
    interactive: bool,
    dry_run: bool,
) -> i32 {
    if role == MachineRole::Primary {
        return 0;
    }
    let node_id = node_id_for(state_dir);
    let env_path = match ensure_worker_node_env(&node_id, dry_run) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    println!(
        "\n== Worker node: {node_id} ({})",
        if dry_run { "dry run" } else { "configured" }
    );
    println!(
        "  node env: {} (mode 0600, token kept private)",
        env_path.display()
    );

    let mut host = "<worker-ip>".to_string();
    let mut port = DEFAULT_NODE_PORT;
    if interactive {
        let answer = super::prompt_line("Node advertise host/IP", "127.0.0.1");
        let trimmed = answer.trim();
        host = if trimmed.is_empty() {
            "127.0.0.1".to_string()
        } else {
            trimmed.to_string()
        };
        let answer = super::prompt_line("Node port", &port.to_string());
        let Ok(parsed) = answer
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|&n| n >= 1)
            .ok_or(())
        else {
            eprintln!("locaility: node port must be a valid port >= 1");
            return 2;
        };
        port = parsed;
        let scope_ans =
            super::prompt_line("Install locaility-node service? (user/system/skip)", "user");
        match scope_ans.trim().to_ascii_lowercase().as_str() {
            "" | "user" | "system" => {
                let flag = if scope_ans.trim().eq_ignore_ascii_case("system") {
                    "--system"
                } else {
                    "--user"
                };
                let argv = vec![
                    "install".to_string(),
                    "--node".to_string(),
                    flag.to_string(),
                    "--port".to_string(),
                    port.to_string(),
                    "--advertise-host".to_string(),
                    host.clone(),
                ];
                let code = cmd_service(&argv, state_dir);
                if code != 0 {
                    return code;
                }
            }
            "skip" | "no" | "n" => {
                println!(
                    "  service: skipped (install later with: locaility service install --node)"
                );
            }
            other => {
                eprintln!("locaility: service scope must be user, system, or skip (got '{other}')");
                return 2;
            }
        }
    } else {
        println!(
            "  service: run 'locaility service install --node --advertise-host {host} --port {port}' to start the background worker service"
        );
    }

    println!("  coordinator pairing commands:");
    println!("    LAN SAS pairing (recommended): locaility node join --name {node_id} --advertise-host {host} --port {port}");
    println!("    Manual/SSH add               : locaility node add {node_id} --url http://{host}:{port} --prompt-token");
    if interactive && !dry_run {
        let ans = super::prompt_line(
            "Request LAN coordinator pairing now (`locaility node join`)? [y/N]",
            "n",
        );
        if matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            let join_args = vec![
                "--name".to_string(),
                node_id.to_string(),
                "--advertise-host".to_string(),
                host.to_string(),
                "--port".to_string(),
                port.to_string(),
            ];
            let _ = crate::cli_node_pairing::cmd_join(&join_args, state_dir);
        }
    }
    0
}

pub(crate) fn print_fleet_drift(
    drift_report: &crate::hardware_caps::FleetDriftReport,
    cfg_val: &Value,
) {
    let has_remote_nodes = cfg_val
        .get("nodes")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    if drift_report.warnings.is_empty() && drift_report.probe_errors.is_empty() && !has_remote_nodes
    {
        return;
    }
    println!("\n== Hardware capability check");
    for w in &drift_report.warnings {
        println!("  WARNING: {}", w.message);
    }
    for (node, err) in &drift_report.probe_errors {
        println!(
            "  WARNING: node '{node}': live hardware probe failed ({err}); keeping configured slot budgets"
        );
    }
    if drift_report.warnings.is_empty() && drift_report.probe_errors.is_empty() {
        println!(
            "  all {} configured node(s) match live hardware",
            drift_report.probed_nodes
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_post_role_setup(
    state_dir: &Path,
    cfg_val: &mut Value,
    machine_role: MachineRole,
    advertise_coordinator: bool,
    enable_lan_listener: bool,
    coordinator_arg: Option<&str>,
    coordinator_fp_arg: Option<&str>,
    yes: bool,
    is_update: bool,
    dry_run: bool,
) -> Result<(), i32> {
    use std::io::IsTerminal;
    let setup_obj = cfg_val
        .as_object_mut()
        .expect("config root object")
        .entry("setup")
        .or_insert_with(|| json!({}));
    if !setup_obj.is_object() {
        *setup_obj = json!({});
    }
    setup_obj["machine_role"] = json!(machine_role.as_str());

    let interactive = !yes && !dry_run && std::io::stdin().is_terminal();
    if is_update {
        if let Err(e) = crate::setup::options::run_post_update_option_prompts(
            state_dir,
            cfg_val,
            interactive,
            dry_run,
        ) {
            eprintln!("locaility: option prompt step failed: {e}");
            return Err(2);
        }
    } else if !dry_run {
        let _ = crate::setup::options::mark_all_seen(state_dir, cfg_val);
    }

    if let Err(e) = crate::setup::after_install(state_dir, cfg_val, interactive, dry_run) {
        eprintln!("locaility: preferences step failed: {e}");
        return Err(2);
    }

    if let Err(e) = crate::lan::cli::maybe_configure_install_advertising(
        state_dir,
        cfg_val,
        machine_role == MachineRole::Worker,
        advertise_coordinator,
        enable_lan_listener,
        yes,
        interactive,
        is_update,
        dry_run,
    ) {
        eprintln!("locaility: {e}");
        return Err(2);
    }

    if let Err(e) = crate::lan::cli::maybe_configure_install_coordinator(
        state_dir,
        coordinator_arg,
        coordinator_fp_arg,
        interactive,
        is_update,
        dry_run,
    ) {
        eprintln!("locaility: {e}");
        return Err(2);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

    #[test]
    fn parses_role_aliases_and_precedence() {
        assert_eq!(MachineRole::parse("1").unwrap(), MachineRole::Primary);
        assert_eq!(MachineRole::parse("2").unwrap(), MachineRole::Worker);
        assert_eq!(MachineRole::parse("node").unwrap(), MachineRole::Worker);
        assert_eq!(MachineRole::parse("3").unwrap(), MachineRole::Both);
        assert!(MachineRole::parse("9").is_err());

        let cfg = json!({"setup": {"machine_role": "worker"}});
        assert_eq!(
            resolve_role(None, &cfg, false).unwrap(),
            MachineRole::Worker
        );
        assert_eq!(
            resolve_role(Some("primary"), &cfg, false).unwrap(),
            MachineRole::Primary
        );
    }

    #[test]
    fn token_is_64_hex_chars_and_hermetic_node_env_preserves_existing() {
        let a = generate_hex_token_32b().unwrap();
        let b = generate_hex_token_32b().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);

        let _lock = lock_env();
        let dir = unique_temp_dir("role-env");
        let _h = EnvGuard::set("HOME", &dir);
        let _p = EnvGuard::set("USERPROFILE", &dir);
        let created = ensure_worker_node_env("box-a", false).unwrap();
        let first_text = std::fs::read_to_string(&created).unwrap();
        assert!(first_text.contains("LOCAILITY_NODE_ID=box-a"));
        let second = ensure_worker_node_env("box-b", false).unwrap();
        assert_eq!(std::fs::read_to_string(&second).unwrap(), first_text);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
