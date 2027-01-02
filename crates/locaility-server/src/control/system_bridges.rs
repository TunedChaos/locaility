// crates/locaility-server/src/control/system_bridges.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Companion MCP & CLI Tool-Bridge inspection, consent-gated MCP config wiring,
//! zero-sudo headless package installation, removal, and dismissal handlers for
//! `GET` and `POST /admin/control/system`.

use std::path::Path;

use serde_json::{json, Value};

use crate::harness::bridges::{
    dismiss_bridge_recommendation, load_bridges, load_dismissed_bridges,
    remove_bridge_from_harness, wire_bridge_into_harness, BridgeEntry, BridgeWireOutcome,
};
use crate::harness::bridges_detect::{detect_all_bridges, host_gui_available};
use crate::harness::prereqs::{
    check_prereqs, execute_headless_zero_sudo, run_cmd_with_augmented_path,
};
use crate::harness::{detect_all, load_harnesses, HarnessEntry};

fn str_field(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn build_companion_bridges_snapshot(state_dir: &Path) -> Vec<Value> {
    let harnesses = load_harnesses(state_dir).unwrap_or_default();
    let catalog = load_bridges(state_dir).unwrap_or_default();
    let detected =
        detect_all_bridges(state_dir, &harnesses, host_gui_available()).unwrap_or_default();

    detected
        .into_iter()
        .map(|d| {
            let meta = catalog.iter().find(|b| b.id == d.id);
            let prereqs = meta.map(|b| b.prereqs.clone()).unwrap_or_default();
            let prereq_rep = check_prereqs(Some(&d.id), &prereqs);
            let has_mcp = meta.is_some_and(|b| b.mcp_command.is_some() || b.mcp_url.is_some());
            let install_cmd = meta.and_then(|b| b.install_cmd.clone());
            json!({
                "id": d.id,
                "name": d.name,
                "domain": d.domain,
                "facets": d.facets,
                "host_installed": d.host_installed,
                "host_binary": d.host_binary.as_ref().map(|p| p.display().to_string()),
                "mcp_wired_harnesses": d.mcp_wired_harnesses,
                "mode": d.mode,
                "has_mcp_server": has_mcp,
                "batch_cli_hint": d.batch_cli_hint,
                "install_cmd": install_cmd,
                "prereqs": prereqs,
                "missing_prereqs": prereq_rep.missing,
                "any_requires_sudo": prereq_rep.any_requires_sudo,
                "commercial_addon_notice": d.commercial_addon_notice,
                "addon_setup_note": d.addon_setup_note,
                "prefers_vlm_critic": d.prefers_vlm_critic,
                "dismissed": d.dismissed,
            })
        })
        .collect()
}

fn resolve_target_harnesses<'a>(
    entries: &'a [HarnessEntry],
    state_dir: &Path,
    harness_id: Option<&str>,
) -> Result<Vec<&'a HarnessEntry>, String> {
    if let Some(hid) = harness_id {
        let found = entries
            .iter()
            .find(|e| e.id.eq_ignore_ascii_case(hid))
            .ok_or_else(|| format!("unknown harness '{hid}'"))?;
        return Ok(vec![found]);
    }
    let detected = detect_all(state_dir);
    let targets: Vec<&HarnessEntry> = entries
        .iter()
        .filter(|e| {
            e.capabilities.mcp
                && e.mcp_config_path.is_some()
                && e.effective_mcp_format().is_some()
                && detected.iter().any(|d| d.id == e.id && d.installed)
        })
        .collect();
    if targets.is_empty() {
        return Err(
            "no installed MCP-capable harness found; specify 'harness' explicitly".to_string(),
        );
    }
    Ok(targets)
}

fn find_bridge_entry<'a>(bridges: &'a [BridgeEntry], id: &str) -> Result<&'a BridgeEntry, String> {
    bridges
        .iter()
        .find(|b| b.id.eq_ignore_ascii_case(id))
        .ok_or_else(|| format!("unknown companion bridge '{id}'"))
}

pub fn handle_system_bridges_post(
    action: &str,
    req: &Value,
    state_dir: &Path,
    dry_run: bool,
) -> Option<Result<(Value, bool), String>> {
    match action {
        "bridge_list" | "bridge_detect" => {
            let rows = build_companion_bridges_snapshot(state_dir);
            Some(Ok((
                json!({
                    "ok": true,
                    "bridges": rows,
                    "dismissed_bridges": load_dismissed_bridges(state_dir),
                }),
                false,
            )))
        }
        "bridge_wire" | "bridge_install" | "bridge_remove" => {
            let res = (|| -> Result<(Value, bool), String> {
                let bid = str_field(req, "bridge")
                    .ok_or_else(|| format!("'bridge' ID is required for {action}"))?;
                let harness_id = str_field(req, "harness");
                let allow_commercial = req
                    .get("allow_commercial_addon")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let install_prereqs = req
                    .get("install_prereqs")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                let bridges = load_bridges(state_dir)?;
                let bridge = find_bridge_entry(&bridges, &bid)?;
                let harnesses = load_harnesses(state_dir)?;
                let targets =
                    resolve_target_harnesses(&harnesses, state_dir, harness_id.as_deref())?;

                if action == "bridge_install" {
                    if bridge.commercial_addon_notice && !allow_commercial {
                        return Err(format!(
                            "commercial DCC safety notice: '{}' requires allow_commercial_addon=true acknowledging manual host listener setup",
                            bridge.id
                        ));
                    }
                    let rep = check_prereqs(Some(&bridge.id), &bridge.prereqs);
                    let cmd_sudo = bridge
                        .install_cmd
                        .as_deref()
                        .is_some_and(|c| c.contains("sudo "));
                    if rep.any_requires_sudo || cmd_sudo {
                        return Ok((
                            json!({
                                "ok": false,
                                "requires_sudo": true,
                                "bridge": bridge.id,
                                "cli_fallback_cmd": format!(
                                    "locaility harness bridge install {} --install-prereqs{}",
                                    bridge.id,
                                    if bridge.commercial_addon_notice { " --allow-commercial-addon" } else { "" }
                                ),
                            }),
                            false,
                        ));
                    }
                    if !rep.missing.is_empty() && !dry_run {
                        if !install_prereqs {
                            return Err(format!(
                                "missing prerequisites for '{}': {:?} (pass install_prereqs=true)",
                                bridge.id, rep.missing
                            ));
                        }
                        execute_headless_zero_sudo(&rep, dry_run)?;
                    }
                    if let Some(ref cmd) = bridge.install_cmd {
                        if !dry_run {
                            run_cmd_with_augmented_path(cmd)
                                .map_err(|e| format!("bridge package install failed: {e}"))?;
                        }
                    }
                }

                let mut outcomes: Vec<BridgeWireOutcome> = Vec::with_capacity(targets.len());
                if action == "bridge_remove" {
                    for h in targets {
                        outcomes.push(remove_bridge_from_harness(bridge, h, dry_run)?);
                    }
                } else if bridge.mcp_command.is_some() || bridge.mcp_url.is_some() {
                    for h in targets {
                        outcomes.push(wire_bridge_into_harness(
                            bridge,
                            h,
                            allow_commercial,
                            dry_run,
                        )?);
                    }
                }

                Ok((
                    json!({
                        "ok": true,
                        "dry_run": dry_run,
                        "bridge": bridge.id,
                        "results": outcomes,
                    }),
                    false,
                ))
            })();
            Some(res)
        }
        "bridge_dismiss" => {
            let res = (|| -> Result<(Value, bool), String> {
                let bid = str_field(req, "bridge");
                let reset = req.get("reset").and_then(Value::as_bool).unwrap_or(false);
                if dry_run {
                    return Ok((
                        json!({
                            "ok": true,
                            "dry_run": true,
                            "dismissed_bridges": load_dismissed_bridges(state_dir),
                        }),
                        false,
                    ));
                }
                let list = dismiss_bridge_recommendation(state_dir, bid.as_deref(), reset)?;
                Ok((
                    json!({
                        "ok": true,
                        "dry_run": false,
                        "dismissed_bridges": list,
                    }),
                    false,
                ))
            })();
            Some(res)
        }
        _ => None,
    }
}
