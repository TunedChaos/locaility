// gateway/src/harness/bridge_advisor.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Companion MCP Bridge upgrade advisor: recommends wiring a vetted MCP bridge
//! when its host DCC/engineering application is detected locally without MCP wired.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::facets::extract::RequestFacetAnalysis;

use super::bridges::{load_bridges, load_dismissed_bridges, BridgeExecutionMode};
use super::bridges_detect::{
    detect_host_binary_in_dirs, is_bridge_wired_in_harness, platform_search_roots,
    resolve_bridge_mode,
};
use super::HarnessEntry;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeInstallPrompt {
    pub bridge_id: String,
    pub name: String,
    pub domain: String,
    pub current_mode: BridgeExecutionMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_binary: Option<PathBuf>,
    pub target_harnesses: Vec<String>,
    pub commercial_addon_notice: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub addon_setup_note: Option<String>,
    pub rationale: String,
    pub wire_cmd: String,
    pub mcp_hint: String,
    pub dismiss_cmd: String,
}

pub fn evaluate_bridge_upgrade_with_probes(
    state_dir: &Path,
    harnesses: &[HarnessEntry],
    facet_analysis: &RequestFacetAnalysis,
    host_probe_override: Option<&[(&str, PathBuf)]>,
) -> Option<BridgeInstallPrompt> {
    if facet_analysis.bridge_hints.is_empty() {
        return None;
    }
    let mcp_targets: Vec<&HarnessEntry> = harnesses
        .iter()
        .filter(|h| {
            h.capabilities.mcp
                && h.mcp_config_path.is_some()
                && h.effective_mcp_format().is_some()
        })
        .collect();
    if mcp_targets.is_empty() {
        return None;
    }

    let bridges = load_bridges(state_dir).ok()?;
    let dismissed = load_dismissed_bridges(state_dir);

    for hint_id in &facet_analysis.bridge_hints {
        if dismissed.iter().any(|d| d.eq_ignore_ascii_case(hint_id)) {
            continue;
        }
        let Some(bridge) = bridges.iter().find(|b| &b.id == hint_id) else {
            continue;
        };
        if bridge.mcp_command.is_none() && bridge.mcp_url.is_none() {
            continue;
        }
        if mcp_targets
            .iter()
            .any(|h| is_bridge_wired_in_harness(bridge, h))
        {
            continue;
        }

        let host_binary = match host_probe_override {
            Some(probes) => probes
                .iter()
                .find(|(id, p)| *id == bridge.id && p.is_file())
                .map(|(_, p)| p.clone()),
            None => {
                let roots = platform_search_roots(bridge);
                detect_host_binary_in_dirs(&bridge.host_binaries, &roots, true)
            }
        };
        let Some(bin_path) = host_binary else {
            // Do not prompt to wire a DCC MCP server when the host DCC application is absent.
            continue;
        };

        let current_mode = resolve_bridge_mode(
            false,
            true,
            bridge.batch_cli_hint.is_some(),
            super::bridges_detect::host_gui_available(),
        );
        let target_ids: Vec<String> = mcp_targets.iter().map(|h| h.id.clone()).collect();
        let consent_flag = if bridge.commercial_addon_notice {
            " --allow-commercial-addon"
        } else {
            ""
        };
        let wire_cmd = format!(
            "locaility harness bridge wire {} --all{}",
            bridge.id, consent_flag
        );
        let mcp_hint = format!(
            "locaility_harness(action=\"bridge_wire\", bridge=\"{}\", allow_commercial_addon={})",
            bridge.id, bridge.commercial_addon_notice
        );
        let rationale = format!(
            "Detected local host binary '{}' running in {} mode without '{}' wired into {}",
            bin_path.display(),
            current_mode.as_str(),
            bridge.id,
            target_ids.join(", ")
        );
        return Some(BridgeInstallPrompt {
            bridge_id: bridge.id.clone(),
            name: bridge.name.clone(),
            domain: bridge.domain.clone(),
            current_mode,
            host_binary: Some(bin_path),
            target_harnesses: target_ids,
            commercial_addon_notice: bridge.commercial_addon_notice,
            addon_setup_note: bridge.addon_setup_note.clone(),
            rationale,
            wire_cmd,
            mcp_hint,
            dismiss_cmd: format!("locaility harness bridge dismiss {}", bridge.id),
        });
    }
    None
}

pub fn evaluate_bridge_upgrade(
    state_dir: &Path,
    harnesses: &[HarnessEntry],
    facet_analysis: &RequestFacetAnalysis,
) -> Option<BridgeInstallPrompt> {
    evaluate_bridge_upgrade_with_probes(state_dir, harnesses, facet_analysis, None)
}
