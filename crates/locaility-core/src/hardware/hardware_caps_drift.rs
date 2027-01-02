// crates/locaility-core/src/hardware/hardware_caps_drift.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fleet-wide live hardware capability drift probing (`FleetDriftReport`,
//! `probe_configured_nodes_drift`, `log_node_drift`) shared across node health,
//! discovery, `locaility install`, and `locaility doctor`.

use crate::config::{Config, NodeConfig, SlotConfig};
use crate::hardware::HardwareInfo;
use crate::hardware_caps::{
    capability_from_info, evaluate_node_drift, probe_remote_hardware, DriftWarning,
    NodeCapabilities, NodeCapability,
};

/// Evaluate configured drift for `node` against `cfg` and log only when the
/// warning set changes.
pub fn log_node_drift(caps: &NodeCapabilities, cfg: &Config, node: &str, cap: &NodeCapability) {
    let reserves = cfg.reserves();
    let node_slots: Vec<&SlotConfig> = cfg
        .slots
        .iter()
        .filter(|s| s.node.as_deref().unwrap_or("local") == node)
        .collect();
    let configured_profile = (node == "local")
        .then_some(cfg.profile.as_deref())
        .flatten();
    let warnings = evaluate_node_drift(node, configured_profile, &node_slots, cap, &reserves);
    caps.log_drift_if_changed(node, &warnings);
}

/// Aggregated result of probing live hardware across the local host and every
/// configured remote node (shared by `locaility install/update` and `doctor`).
#[derive(Debug, Clone, Default)]
pub struct FleetDriftReport {
    pub warnings: Vec<DriftWarning>,
    pub probe_errors: Vec<(String, String)>,
    pub probed_nodes: usize,
}

fn block_on_probe<F, T>(fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("runtime error: {e}"))
                .map(|rt| rt.block_on(fut))
        })
        .join()
        .map_err(|_| "hardware probe thread panicked".to_string())?
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("runtime error: {e}"))
            .map(|rt| rt.block_on(fut))
    }
}

/// Probe live hardware for the local host and all configured remote nodes,
/// comparing each node's configured slots and profile against live capacity.
pub fn probe_configured_nodes_drift(
    cfg: &Config,
    local_info: Option<&HardwareInfo>,
    timeout_s: f64,
) -> FleetDriftReport {
    let mut report = FleetDriftReport::default();
    let reserves = cfg.reserves();
    let local_slots: Vec<&SlotConfig> = cfg
        .slots
        .iter()
        .filter(|s| s.node.as_deref().unwrap_or("local") == "local")
        .collect();
    if !local_slots.is_empty() || cfg.profile.is_some() {
        let detected = match local_info {
            Some(info) => Ok(info.clone()),
            None => crate::hardware::cached_detect_info(),
        };
        match detected {
            Ok(info) => {
                report.probed_nodes += 1;
                let cap = capability_from_info(info);
                report.warnings.extend(evaluate_node_drift(
                    "local",
                    cfg.profile.as_deref(),
                    &local_slots,
                    &cap,
                    &reserves,
                ));
            }
            Err(e) => report.probe_errors.push(("local".to_string(), e)),
        }
    }
    if cfg.nodes.is_empty() {
        return report;
    }
    let remote_nodes: Vec<(String, NodeConfig)> = cfg
        .nodes
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let probed = block_on_probe(async move {
        let mut set = tokio::task::JoinSet::new();
        for (name, node) in remote_nodes {
            set.spawn(async move {
                let res = probe_remote_hardware(&name, &node, timeout_s).await;
                (name, res)
            });
        }
        let mut results = Vec::new();
        while let Some(joined) = set.join_next().await {
            if let Ok(item) = joined {
                results.push(item);
            }
        }
        results.sort_by(|a, b| a.0.cmp(&b.0));
        results
    });
    match probed {
        Ok(results) => {
            for (name, res) in results {
                match res {
                    Ok(cap) => {
                        report.probed_nodes += 1;
                        let node_slots: Vec<&SlotConfig> = cfg
                            .slots
                            .iter()
                            .filter(|s| s.node.as_deref() == Some(name.as_str()))
                            .collect();
                        report.warnings.extend(evaluate_node_drift(
                            &name,
                            None,
                            &node_slots,
                            &cap,
                            &reserves,
                        ));
                    }
                    Err(e) => report.probe_errors.push((name, e)),
                }
            }
        }
        Err(e) => report.probe_errors.push(("remote".to_string(), e)),
    }
    report
}
