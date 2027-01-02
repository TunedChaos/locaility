// crates/locaility-domain/src/harness/bridges.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Companion MCP & CLI Tool-Bridge catalog, consent-gated backup-first MCP
//! wiring/removal across JSON/TOML/YAML harness configs, and dismissal storage.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::kit;

#[path = "bridges_wire.rs"]
mod bridges_wire;
pub use bridges_wire::{remove_bridge_from_harness, wire_bridge_into_harness};

pub const DISMISSED_BRIDGES_FILE: &str = "dismissed_bridges.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeExecutionMode {
    WiredMcp,
    HeadlessBatchCli,
    GuiComputerUse,
    OfflineAuthoring,
}

impl BridgeExecutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WiredMcp => "wired_mcp",
            Self::HeadlessBatchCli => "headless_batch_cli",
            Self::GuiComputerUse => "gui_computer_use",
            Self::OfflineAuthoring => "offline_authoring",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeEntry {
    pub id: String,
    pub name: String,
    pub domain: String,
    #[serde(default)]
    pub facets: Vec<String>,
    #[serde(default)]
    pub host_binaries: Vec<String>,
    #[serde(default)]
    pub search_roots_unix: Vec<String>,
    #[serde(default)]
    pub search_roots_macos: Vec<String>,
    #[serde(default)]
    pub search_roots_windows: Vec<String>,
    #[serde(default)]
    pub batch_cli_hint: Option<String>,
    #[serde(default)]
    pub mcp_server_name: Option<String>,
    #[serde(default)]
    pub mcp_command: Option<String>,
    #[serde(default)]
    pub mcp_args: Vec<String>,
    #[serde(default)]
    pub mcp_url: Option<String>,
    #[serde(default)]
    pub mcp_env: BTreeMap<String, String>,
    #[serde(default)]
    pub prereqs: Vec<String>,
    #[serde(default)]
    pub install_cmd: Option<String>,
    #[serde(default)]
    pub commercial_addon_notice: bool,
    #[serde(default)]
    pub addon_setup_note: Option<String>,
    #[serde(default)]
    pub prefers_vlm_critic: bool,
}

#[derive(Deserialize)]
struct BridgesCatalogFile {
    #[serde(default)]
    bridges: Vec<BridgeEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedBridge {
    pub id: String,
    pub name: String,
    pub domain: String,
    pub facets: Vec<String>,
    pub host_installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_binary: Option<PathBuf>,
    pub mcp_wired_harnesses: Vec<String>,
    pub mode: BridgeExecutionMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch_cli_hint: Option<String>,
    pub commercial_addon_notice: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub addon_setup_note: Option<String>,
    pub prefers_vlm_critic: bool,
    pub dismissed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeWireOutcome {
    pub bridge_id: String,
    pub harness_id: String,
    pub path: PathBuf,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<PathBuf>,
}

pub fn load_bridges(state_dir: &Path) -> Result<Vec<BridgeEntry>, String> {
    let raw = kit::read_kit_text(
        state_dir,
        "rules/mcp_bridges.json",
        kit::EMBEDDED_MCP_BRIDGES_JSON,
    );
    let mut catalog: BridgesCatalogFile =
        serde_json::from_str(&raw).map_err(|e| format!("bad mcp_bridges.json: {e}"))?;

    let dropin_dir = state_dir.join("mcp_bridges.d");
    if dropin_dir.is_dir() {
        if let Ok(rd) = fs::read_dir(&dropin_dir) {
            let mut files: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|s| s.to_str())
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
                })
                .collect();
            files.sort();
            for f in files {
                let Ok(txt) = fs::read_to_string(&f) else {
                    continue;
                };
                let Ok(overlay) = serde_json::from_str::<BridgesCatalogFile>(&txt) else {
                    continue;
                };
                for b in overlay.bridges {
                    if let Some(pos) = catalog.bridges.iter().position(|x| x.id == b.id) {
                        catalog.bridges[pos] = b;
                    } else {
                        catalog.bridges.push(b);
                    }
                }
            }
        }
    }
    Ok(catalog.bridges)
}

pub fn load_dismissed_bridges(state_dir: &Path) -> Vec<String> {
    let path = state_dir.join(DISMISSED_BRIDGES_FILE);
    let Ok(txt) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&txt).unwrap_or_default()
}

pub fn dismiss_bridge_recommendation(
    state_dir: &Path,
    bridge_id: Option<&str>,
    reset: bool,
) -> Result<Vec<String>, String> {
    let path = state_dir.join(DISMISSED_BRIDGES_FILE);
    let mut list = if reset {
        Vec::new()
    } else {
        let mut cur = load_dismissed_bridges(state_dir);
        let id = bridge_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "provide a bridge ID to dismiss or pass reset=true".to_string())?;
        if !cur.iter().any(|x| x.eq_ignore_ascii_case(id)) {
            cur.push(id.to_string());
        }
        cur
    };
    list.sort();
    kit::atomic_write(
        &path,
        serde_json::to_string_pretty(&list)
            .unwrap_or_else(|_| "[]".to_string())
            .as_bytes(),
        None,
    )?;
    Ok(list)
}
