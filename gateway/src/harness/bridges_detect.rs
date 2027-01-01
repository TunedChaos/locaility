// gateway/src/harness/bridges_detect.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Non-destructive host DCC/engineering binary detector, MCP config inspector,
//! and 4-mode execution ladder resolver (`WiredMcp -> HeadlessBatchCli ->
//! GuiComputerUse -> OfflineAuthoring`).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::runtime;

use super::bridges::{
    load_bridges, load_dismissed_bridges, BridgeEntry, BridgeExecutionMode, DetectedBridge,
};
use super::{HarnessEntry, McpFormat};

/// True when the local host exposes a desktop GUI display server (Wayland, X11,
/// macOS Aqua, or Windows Desktop) without launching any display subprocess.
pub fn host_gui_available() -> bool {
    cfg!(target_os = "macos")
        || cfg!(windows)
        || std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("DISPLAY").is_some()
}

/// Resolve the active tier on the 4-mode Companion Bridge execution ladder:
/// 1. `WiredMcp`: live MCP server configured in at least one active harness.
/// 2. `HeadlessBatchCli`: host DCC/CLI binary installed + headless batch CLI available.
/// 3. `GuiComputerUse`: host app installed without batch CLI, when desktop GUI control is available.
/// 4. `OfflineAuthoring`: host app absent (or GUI unavailable without batch CLI); author standalone scripts/scenes.
pub fn resolve_bridge_mode(
    has_wired_mcp: bool,
    host_installed: bool,
    has_batch_cli: bool,
    gui_available: bool,
) -> BridgeExecutionMode {
    if has_wired_mcp {
        BridgeExecutionMode::WiredMcp
    } else if host_installed && has_batch_cli {
        BridgeExecutionMode::HeadlessBatchCli
    } else if host_installed && gui_available {
        BridgeExecutionMode::GuiComputerUse
    } else {
        BridgeExecutionMode::OfflineAuthoring
    }
}

fn candidate_bin_names(bin: &str) -> Vec<String> {
    if cfg!(windows) && !bin.to_ascii_lowercase().ends_with(".exe") {
        vec![format!("{bin}.exe"), bin.to_string()]
    } else {
        vec![bin.to_string()]
    }
}

fn check_dir_for_bin(dir: &Path, bin_names: &[String]) -> Option<PathBuf> {
    for name in bin_names {
        let direct = dir.join(name);
        if direct.is_file() {
            return Some(direct);
        }
        let in_bin = dir.join("bin").join(name);
        if in_bin.is_file() {
            return Some(in_bin);
        }
    }
    None
}

/// Probe `PATH` (when `include_system_path` is true) and read-only OS install roots
/// up to two versioned subdirectories deep (e.g. `/usr/autodesk/maya2026/bin/mayapy`
/// or `C:\Program Files\Blender Foundation\Blender 4.3\blender.exe`) without ever
/// executing binaries or contacting license servers.
pub fn detect_host_binary_in_dirs(
    binaries: &[String],
    extra_roots: &[PathBuf],
    include_system_path: bool,
) -> Option<PathBuf> {
    for bin in binaries {
        if include_system_path {
            if let Some(found) = runtime::which(bin) {
                return Some(found);
            }
        }
        let names = candidate_bin_names(bin);
        for root in extra_roots {
            if !root.is_dir() {
                continue;
            }
            if let Some(found) = check_dir_for_bin(root, &names) {
                return Some(found);
            }
            let Ok(children) = fs::read_dir(root) else {
                continue;
            };
            let mut subdirs: Vec<PathBuf> = children
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .take(32)
                .collect();
            subdirs.sort();
            subdirs.reverse();
            for sub in subdirs {
                if let Some(found) = check_dir_for_bin(&sub, &names) {
                    return Some(found);
                }
                if let Ok(grandchildren) = fs::read_dir(&sub) {
                    for gc in grandchildren
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| p.is_dir())
                        .take(16)
                    {
                        if let Some(found) = check_dir_for_bin(&gc, &names) {
                            return Some(found);
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn platform_search_roots(entry: &BridgeEntry) -> Vec<PathBuf> {
    let raw_roots = if cfg!(windows) {
        &entry.search_roots_windows
    } else if cfg!(target_os = "macos") {
        &entry.search_roots_macos
    } else {
        &entry.search_roots_unix
    };
    raw_roots.iter().map(|r| runtime::expand_home(r)).collect()
}

pub fn bridge_server_key(bridge: &BridgeEntry) -> &str {
    bridge
        .mcp_server_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&bridge.id)
}

/// Check whether `bridge`'s MCP server is already configured inside `harness`.
pub fn is_bridge_wired_in_harness(bridge: &BridgeEntry, harness: &HarnessEntry) -> bool {
    if bridge.mcp_command.is_none() && bridge.mcp_url.is_none() {
        return false;
    }
    let Some(raw_path) = harness.mcp_config_path.as_deref() else {
        return false;
    };
    let path = runtime::expand_home(raw_path);
    if !path.is_file() {
        return false;
    }
    let Ok(raw) = fs::read_to_string(&path) else {
        return false;
    };
    let srv_key = bridge_server_key(bridge);
    match harness.effective_mcp_format() {
        Some(McpFormat::JsonOpencode) => serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| {
                v.get("mcp")
                    .and_then(Value::as_object)
                    .map(|m| m.contains_key(srv_key) || m.contains_key(&bridge.id))
            })
            .unwrap_or(false),
        Some(McpFormat::JsonMcpServers) => serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| {
                v.get("mcpServers")
                    .and_then(Value::as_object)
                    .map(|m| m.contains_key(srv_key) || m.contains_key(&bridge.id))
            })
            .unwrap_or(false),
        Some(McpFormat::TomlMcpServers) => toml::from_str::<toml::Table>(&raw)
            .ok()
            .and_then(|t| {
                t.get("mcp_servers")
                    .and_then(toml::Value::as_table)
                    .map(|m| m.contains_key(srv_key) || m.contains_key(&bridge.id))
            })
            .unwrap_or(false),
        Some(McpFormat::YamlGoose) => {
            raw.contains(&format!("name: \"{srv_key}\""))
                || raw.contains(&format!("name: {srv_key}"))
                || raw.contains(&format!("name: \"{}\"", bridge.id))
        }
        None => false,
    }
}

/// Detect host binary presence, harness MCP wiring, and effective 4-mode bridge
/// tier across every entry in the Companion Bridge catalog.
pub fn detect_all_bridges(
    state_dir: &Path,
    harnesses: &[HarnessEntry],
    gui_available: bool,
) -> Result<Vec<DetectedBridge>, String> {
    let entries = load_bridges(state_dir)?;
    let dismissed = load_dismissed_bridges(state_dir);
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let roots = platform_search_roots(&entry);
        let host_binary = detect_host_binary_in_dirs(&entry.host_binaries, &roots, true);
        let host_installed = host_binary.is_some();
        let mcp_wired_harnesses: Vec<String> = harnesses
            .iter()
            .filter(|h| is_bridge_wired_in_harness(&entry, h))
            .map(|h| h.id.clone())
            .collect();
        let mode = resolve_bridge_mode(
            !mcp_wired_harnesses.is_empty(),
            host_installed,
            entry.batch_cli_hint.is_some(),
            gui_available,
        );
        let is_dismissed = dismissed
            .iter()
            .any(|d| d.eq_ignore_ascii_case(&entry.id));
        out.push(DetectedBridge {
            id: entry.id,
            name: entry.name,
            domain: entry.domain,
            facets: entry.facets,
            host_installed,
            host_binary,
            mcp_wired_harnesses,
            mode,
            batch_cli_hint: entry.batch_cli_hint,
            commercial_addon_notice: entry.commercial_addon_notice,
            addon_setup_note: entry.addon_setup_note,
            prefers_vlm_critic: entry.prefers_vlm_critic,
            dismissed: is_dismissed,
        });
    }
    Ok(out)
}
