// crates/locaility-core/src/hardware/hardware_caps.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Per-node live hardware capability store, fleet probes, and drift evaluator.
//!
//! Workers report live capability (RAM, VRAM, disk, profile) from their
//! `/hardware` endpoint. This module stores those snapshots, derives live
//! per-device budgets, detects drift between configured slot budgets and what
//! the node actually has, and tracks capacity blocks from failed loads.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::SlotConfig;
use crate::hardware::{HardwareInfo, GIB};
use crate::resources::{HardwareCapacityError, Reserves};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Why a configured slot budget no longer matches the node's live hardware.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftKind {
    /// Live hardware can serve more than the configured slot budget.
    Upgrade,
    /// Configured slot budget exceeds what the live hardware can serve.
    Downgrade,
    /// The live profile differs from the configured profile.
    ProfileDrift,
    /// The node reported an incomplete capability payload; configured budgets
    /// are used as the fallback.
    Unverified,
}

/// One drift finding for a node, ready for logging and the admin views.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DriftWarning {
    pub kind: DriftKind,
    pub node: String,
    pub slot: Option<String>,
    pub configured_gib: Option<f64>,
    pub live_budget_gib: Option<f64>,
    pub configured_profile: Option<String>,
    pub live_profile: Option<String>,
    pub message: String,
}

/// A stored capability snapshot for one node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeCapability {
    pub info: HardwareInfo,
    pub verified: bool,
    pub probed_at_ms: u64,
    pub missing_fields: Vec<String>,
}

/// Why loads above a threshold failed to fit on a node (issue #60 style
/// fail-fast, recorded per node so the scheduler can skip doomed dispatches).
#[derive(Debug, Clone)]
pub struct CapacityBlock {
    pub max_fit_gib: f64,
    pub failed_need_gib: f64,
    pub device: String,
    pub reason: String,
}

#[derive(Default)]
struct NodeCapsInner {
    nodes: BTreeMap<String, NodeCapability>,
    blocks: BTreeMap<(String, String), CapacityBlock>,
    last_drift_sig: BTreeMap<String, String>,
}

fn block_domain(device: &str) -> String {
    match device.trim().to_ascii_lowercase().as_str() {
        "" | "ram" | "all" => "all".to_string(),
        "vram" | "gpu" | "cuda" | "rocm" | "vulkan" | "metal" => "gpu".to_string(),
        "cpu" => "cpu".to_string(),
        "nvme" | "disk" | "storage" => "nvme".to_string(),
        "hybrid" => "hybrid".to_string(),
        other => other.to_string(),
    }
}

fn domain_applies_to_slot(domain: &str, slot_device: &str) -> bool {
    let slot_norm = slot_device.trim().to_ascii_lowercase();
    match domain {
        "all" => true,
        "gpu" => matches!(slot_norm.as_str(), "" | "gpu" | "hybrid"),
        "cpu" => matches!(slot_norm.as_str(), "cpu" | "hybrid"),
        "nvme" => matches!(slot_norm.as_str(), "nvme" | "disk"),
        "hybrid" => slot_norm == "hybrid",
        other => slot_norm == other,
    }
}

fn block_matches_need(block: &CapacityBlock, need_gib: f64) -> bool {
    (block.failed_need_gib > 0.0 && need_gib >= block.failed_need_gib - 1e-9)
        || (block.max_fit_gib > 0.0 && need_gib > block.max_fit_gib + 1e-9)
        || (block.failed_need_gib <= 0.0 && block.max_fit_gib <= 0.0)
}

/// Per-node live capability store: latest verified/unverified snapshots,
/// capacity blocks from failed loads, and drift signature dedup state.
#[derive(Default)]
pub struct NodeCapabilities {
    inner: Mutex<NodeCapsInner>,
}

/// Keys a full capability payload must contain for the snapshot to count as
/// verified. Older workers reporting only {os, arch, cpu_count, gpus,
/// gpu_count} miss all of these and fall back to configured budgets.
const FULL_CAP_KEYS: [&str; 5] = [
    "ram_total_bytes",
    "ram_available_bytes",
    "disk_free_bytes",
    "profile",
    "probed_at_ms",
];

/// Does this GPU entry count as usable accelerator memory?
fn is_accel_gpu(g: &crate::hardware::GpuInfo) -> bool {
    matches!(g.vendor.as_str(), "nvidia" | "amd" | "apple") || g.unified == Some(true)
}

impl NodeCapabilities {
    pub fn new() -> Self {
        Self::default()
    }

    /// Store the latest capability for `node`. A verified snapshot also
    /// clears any stale capacity block: fresh live data supersedes old
    /// fail-fast state. Unverified snapshots deliberately do NOT clear
    /// blocks; the node may have lost its capability report entirely.
    pub fn update(&self, node: &str, cap: NodeCapability) {
        let mut inner = self.inner.lock().expect("hardware caps lock poisoned");
        inner.nodes.insert(node.to_string(), cap.clone());
        if cap.verified {
            inner.blocks.retain(|(n, _), _| n != node);
        }
    }

    /// Return a cloned live capability snapshot for `node`, if probed.
    pub fn get_snapshot(&self, node: &str) -> Option<NodeCapability> {
        self.inner
            .lock()
            .expect("hardware caps lock poisoned")
            .nodes
            .get(node)
            .cloned()
    }

    #[cfg(test)]
    pub fn get(&self, node: &str) -> Option<NodeCapability> {
        self.get_snapshot(node)
    }

    /// Drop capabilities for nodes no longer in `keep`. The local node is
    /// always kept.
    pub fn prune(&self, keep: &[String]) {
        let mut inner = self.inner.lock().expect("hardware caps lock poisoned");
        inner
            .nodes
            .retain(|name, _| name == "local" || keep.iter().any(|k| k == name));
        inner
            .blocks
            .retain(|(name, _), _| name == "local" || keep.iter().any(|k| k == name));
        inner
            .last_drift_sig
            .retain(|name, _| name == "local" || keep.iter().any(|k| k == name));
    }

    /// Record a fail-fast capacity error so later dispatches above the fit
    /// limit are rejected without a queue round trip.
    pub fn record_capacity_failure(&self, node: &str, err: &HardwareCapacityError) {
        let max_fit = if err.need_gib <= 0.0 {
            0.0
        } else {
            (err.live_total_gib - err.reserve_gib).max(0.0)
        };
        let domain = block_domain(&err.device);
        let mut inner = self.inner.lock().expect("hardware caps lock poisoned");
        inner.blocks.insert(
            (node.to_string(), domain),
            CapacityBlock {
                max_fit_gib: max_fit,
                failed_need_gib: err.need_gib.max(0.0),
                device: err.device.clone(),
                reason: err.message.clone(),
            },
        );
    }

    /// Should a load needing `need_gib` on `slot_device` be rejected for this
    /// node based on a recorded capacity failure?
    pub fn is_blocked_for(&self, node: &str, slot_device: &str, need_gib: f64) -> bool {
        let inner = self.inner.lock().expect("hardware caps lock poisoned");
        inner.blocks.iter().any(|((n, dom), block)| {
            n == node
                && domain_applies_to_slot(dom, slot_device)
                && block_matches_need(block, need_gib)
        })
    }

    /// True when any capacity failure is recorded for this node, regardless
    /// of device or size (used by tests and diagnostics).
    #[doc(hidden)]
    pub fn is_node_capacity_blocked(&self, node: &str) -> bool {
        self.inner
            .lock()
            .expect("hardware caps lock poisoned")
            .blocks
            .keys()
            .any(|(n, _)| n == node)
    }

    /// Return a typed `HardwareCapacityError` when `node` is currently blocked
    /// for `(slot_device, need_gib)` from an earlier permanent load failure.
    pub fn capacity_block_error(
        &self,
        node: &str,
        slot_device: &str,
        need_gib: f64,
    ) -> Option<HardwareCapacityError> {
        let inner = self.inner.lock().expect("hardware caps lock poisoned");
        let (_, block) = inner.blocks.iter().find(|((n, dom), block)| {
            n == node
                && domain_applies_to_slot(dom, slot_device)
                && block_matches_need(block, need_gib)
        })?;
        Some(HardwareCapacityError {
            need_gib,
            live_total_gib: block.max_fit_gib,
            reserve_gib: 0.0,
            device: block.device.clone(),
            message: block.reason.clone(),
        })
    }

    /// Effective per-slot memory budget for `node`. When a verified live
    /// capability exists for the slot's device, split the live budget evenly
    /// across the `same_dev_slots` slots on that device (rounded to 0.1 GiB);
    /// otherwise the configured value stands unchanged.
    pub fn effective_slot_memory_gib(
        &self,
        node: &str,
        slot_device: &str,
        configured_gib: f64,
        same_dev_slots: usize,
        reserves: &Reserves,
    ) -> f64 {
        let guard = self.inner.lock().expect("hardware caps lock poisoned");
        let Some(cap) = guard.nodes.get(node) else {
            return configured_gib;
        };
        if !cap.verified {
            return configured_gib;
        }
        match node_live_device_budget_gib(&cap.info, slot_device, reserves) {
            Some(total_budget) => {
                ((total_budget / same_dev_slots.max(1) as f64) * 10.0).round() / 10.0
            }
            None => configured_gib,
        }
    }

    /// Log drift warnings to stderr when (and only when) the set of warnings
    /// changed for `node` since the last call. Returns true when the signature
    /// changed and the warnings were printed.
    pub fn log_drift_if_changed(&self, node: &str, warnings: &[DriftWarning]) -> bool {
        let sig = warnings
            .iter()
            .map(|w| {
                format!(
                    "{}|{}|{}",
                    w.kind_name(),
                    w.slot.as_deref().unwrap_or(""),
                    w.message
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut inner = self.inner.lock().expect("hardware caps lock poisoned");
        let changed = inner.last_drift_sig.get(node).map(String::as_str) != Some(sig.as_str());
        if changed {
            inner.last_drift_sig.insert(node.to_string(), sig);
            for w in warnings {
                eprintln!("locaility-gateway: drift warning: {}", w.message);
            }
        }
        changed
    }

    /// JSON capability summary for admin/health views, or None when the node
    /// has no stored capability yet.
    pub fn summary_json(
        &self,
        node: &str,
        configured_profile: Option<&str>,
        node_slots: &[&SlotConfig],
        reserves: &Reserves,
    ) -> Option<Value> {
        let inner = self.inner.lock().expect("hardware caps lock poisoned");
        let cap = inner.nodes.get(node)?;
        let warnings = evaluate_node_drift(node, configured_profile, node_slots, cap, reserves);
        let drift: Vec<Value> = warnings
            .iter()
            .map(|w| {
                json!({
                    "kind": w.kind,
                    "slot": w.slot,
                    "configured_gib": w.configured_gib,
                    "live_budget_gib": w.live_budget_gib,
                    "configured_profile": w.configured_profile,
                    "live_profile": w.live_profile,
                    "message": w.message,
                })
            })
            .collect();
        let gpu_budget_gib = node_live_device_budget_gib(&cap.info, "gpu", reserves)
            .map(|v| (v * 10.0).round() / 10.0);
        let cpu_budget_gib = node_live_device_budget_gib(&cap.info, "cpu", reserves)
            .map(|v| (v * 10.0).round() / 10.0);
        let disk_free_gib = ((cap.info.disk_free_bytes as f64 / GIB as f64) * 10.0).round() / 10.0;
        let ram_total_gib = ((cap.info.ram_total_bytes as f64 / GIB as f64) * 10.0).round() / 10.0;
        Some(json!({
            "verified": cap.verified,
            "os": cap.info.os,
            "arch": cap.info.arch,
            "cpu": cap.info.cpu,
            "cpu_count": cap.info.cpu_count,
            "profile": cap.info.profile,
            "ram_total_bytes": cap.info.ram_total_bytes,
            "ram_total_gib": ram_total_gib,
            "ram_available_bytes": cap.info.ram_available_bytes,
            "disk_free_bytes": cap.info.disk_free_bytes,
            "disk_free_gib": disk_free_gib,
            "gpu_budget_gib": gpu_budget_gib,
            "cpu_budget_gib": cpu_budget_gib,
            "gpu_count": cap.info.gpu_count,
            "gpus": cap.info.gpus,
            "probed_at_ms": cap.probed_at_ms,
            "capacity_blocked": inner.blocks.keys().any(|(n, _)| n == node),
            "drift": drift,
        }))
    }
}

impl DriftWarning {
    fn kind_name(&self) -> &'static str {
        match self.kind {
            DriftKind::Upgrade => "upgrade",
            DriftKind::Downgrade => "downgrade",
            DriftKind::ProfileDrift => "profile_drift",
            DriftKind::Unverified => "unverified",
        }
    }
}

/// Parse a node `/hardware` response body into a capability snapshot. Older
/// workers returning only {os, arch, cpu_count, gpus, gpu_count} still parse
/// (HardwareInfo defaults the rest) but come back unverified with the missing
/// fields listed so callers can fall back to configured slot budgets.
pub fn parse_hardware_payload(node_name: &str, body: &Value) -> Result<NodeCapability, String> {
    let Value::Object(_) = body else {
        return Err(format!(
            "node '{node_name}' /hardware payload is not a JSON object"
        ));
    };
    let missing_fields: Vec<String> = FULL_CAP_KEYS
        .iter()
        .filter(|k| body.get(*k).is_none())
        .map(|k| (*k).to_string())
        .collect();
    let mut info: HardwareInfo = serde_json::from_value(body.clone())
        .map_err(|e| format!("node '{node_name}' /hardware payload invalid: {e}"))?;
    if info.gpu_count == 0 && !info.gpus.is_empty() {
        info.gpu_count = info.gpus.iter().filter(|g| is_accel_gpu(g)).count();
    }
    let probed_at_ms = if info.probed_at_ms > 0 {
        info.probed_at_ms
    } else {
        now_ms()
    };
    info.probed_at_ms = probed_at_ms;
    if !missing_fields.is_empty() {
        eprintln!(
            "locaility-gateway: warning: node '{node_name}' /hardware capability unverified (missing fields: {}); falling back to configured slot budgets",
            missing_fields.join(", ")
        );
        return Ok(NodeCapability {
            info,
            verified: false,
            probed_at_ms,
            missing_fields,
        });
    }
    Ok(NodeCapability {
        info,
        verified: true,
        probed_at_ms,
        missing_fields,
    })
}

/// Build a capability snapshot from locally detected hardware info (the local
/// node never probes itself over HTTP).
pub fn capability_from_info(mut info: HardwareInfo) -> NodeCapability {
    if info.probed_at_ms == 0 {
        info.probed_at_ms = now_ms();
    }
    let mut missing_fields = Vec::new();
    if info.ram_total_bytes == 0 {
        missing_fields.push("ram_total_bytes".to_string());
    }
    if info.profile.is_empty() {
        missing_fields.push("profile".to_string());
    }
    NodeCapability {
        verified: missing_fields.is_empty(),
        probed_at_ms: info.probed_at_ms,
        missing_fields,
        info,
    }
}

/// Probe one node's `/hardware` endpoint: validate the transport URL, send
/// signed coordinator headers, verify the worker identity, then parse the
/// capability payload.
pub async fn probe_remote_hardware(
    name: &str,
    node: &crate::config::NodeConfig,
    timeout_s: f64,
) -> Result<NodeCapability, String> {
    crate::node_transport::validate_node_transport_url(&node.url, node.allow_plaintext)?;
    let url = format!("{}/hardware", node.url.trim_end_matches('/'));
    let hdrs = crate::node_transport::coordinator_headers(
        &node.token_env,
        node.signing_key_env.as_deref(),
        "GET",
        &url,
        &[],
    );
    let (status, raw, resp_headers) = crate::http_client::http_raw_ca(
        "GET",
        &url,
        &hdrs,
        Vec::new(),
        Some("application/json"),
        timeout_s,
        node.ca_cert.as_deref(),
    )
    .await?;
    if status != 200 {
        return Err(format!("hardware endpoint returned HTTP {status}"));
    }
    let body: Value = serde_json::from_slice(&raw)
        .map_err(|e| format!("invalid JSON from {url} (HTTP {status}): {e}"))?;
    let header_id = resp_headers
        .get("x-locaility-node-id")
        .and_then(|v| v.to_str().ok());
    crate::node_auth::verify_worker_identity(
        node.node_id.as_deref(),
        header_id,
        body.get("node_id").and_then(Value::as_str),
        name,
    )?;
    parse_hardware_payload(name, &body)
}

/// Live total and reserve in GiB on `device` before subtracting the reserve.
/// None means "unknown": keep using the configured budget.
fn device_total_and_reserve_gib(
    info: &HardwareInfo,
    device: &str,
    reserves: &Reserves,
) -> Option<(f64, f64)> {
    if device.eq_ignore_ascii_case("cpu") {
        if info.ram_total_bytes == 0 {
            return None;
        }
        let total = info.ram_total_bytes as f64 / GIB as f64;
        let reserve = reserves.ram.gib(total).min(total);
        Some((total, reserve))
    } else {
        let total: f64 = info
            .gpus
            .iter()
            .filter(|g| is_accel_gpu(g))
            .map(|g| g.vram_total_mib as f64 / 1024.0)
            .sum();
        if total > 0.0 {
            let reserve = reserves.vram.gib(total).min(total);
            Some((total, reserve))
        } else if info.profile == "cpu" {
            // GPU lost or downgraded to CPU-only: the GPU budget is zero.
            Some((0.0, 0.0))
        } else {
            None
        }
    }
}

/// Live budget in GiB a node can serve on `device`, after reserves. None means
/// "unknown": keep using the configured budget.
pub fn node_live_device_budget_gib(
    info: &HardwareInfo,
    device: &str,
    reserves: &Reserves,
) -> Option<f64> {
    device_total_and_reserve_gib(info, device, reserves)
        .map(|(total, reserve)| (total - reserve).max(0.0))
}

/// Compare configured slot budgets against the node's live capability and
/// return every drift finding (profile, upgrade, downgrade, unverified).
pub fn evaluate_node_drift(
    node_name: &str,
    configured_profile: Option<&str>,
    node_slots: &[&SlotConfig],
    cap: &NodeCapability,
    reserves: &Reserves,
) -> Vec<DriftWarning> {
    let mut warnings = Vec::new();
    if !cap.verified {
        warnings.push(DriftWarning {
            kind: DriftKind::Unverified,
            node: node_name.to_string(),
            slot: None,
            configured_gib: None,
            live_budget_gib: None,
            configured_profile: configured_profile.map(str::to_string),
            live_profile: (!cap.info.profile.is_empty())
                .then(|| cap.info.profile.clone()),
            message: format!(
                "node '{node_name}': /hardware capability unverified (missing fields: {}); falling back to configured slot budgets",
                cap.missing_fields.join(", ")
            ),
        });
        return warnings;
    }
    if let Some(cfg_prof) = configured_profile.filter(|p| !p.is_empty()) {
        if !cap.info.profile.is_empty() && cfg_prof != cap.info.profile {
            warnings.push(DriftWarning {
                kind: DriftKind::ProfileDrift,
                node: node_name.to_string(),
                slot: None,
                configured_gib: None,
                live_budget_gib: None,
                configured_profile: Some(cfg_prof.to_string()),
                live_profile: Some(cap.info.profile.clone()),
                message: format!(
                    "node '{node_name}': profile drift: configured '{cfg_prof}' but live hardware reports '{}'",
                    cap.info.profile
                ),
            });
        }
    }
    let mut gpu_slots: Vec<&SlotConfig> = Vec::new();
    let mut cpu_slots: Vec<&SlotConfig> = Vec::new();
    let slot_profile = configured_profile
        .filter(|p| !p.is_empty())
        .unwrap_or(&cap.info.profile);
    for slot in node_slots {
        if slot.is_sharded() {
            continue;
        }
        let dev = if !slot.gpus.is_empty() && slot.device.is_none() {
            "gpu"
        } else {
            crate::device::effective_device(slot, slot_profile)
        };
        if dev == "cpu" {
            cpu_slots.push(*slot);
        } else {
            gpu_slots.push(*slot);
        }
    }
    for (device, bucket) in [("gpu", gpu_slots), ("cpu", cpu_slots)] {
        if bucket.is_empty() {
            continue;
        }
        let configured_sum: f64 = bucket.iter().map(|s| s.memory_gib).sum();
        let Some((raw_total, reserve_gib)) =
            device_total_and_reserve_gib(&cap.info, device, reserves)
        else {
            continue;
        };
        let live = (raw_total - reserve_gib).max(0.0);
        let slot_label = (bucket.len() == 1).then(|| bucket[0].name.clone());
        if live > configured_sum + 0.5 {
            warnings.push(DriftWarning {
                kind: DriftKind::Upgrade,
                node: node_name.to_string(),
                slot: slot_label.clone(),
                configured_gib: Some(configured_sum),
                live_budget_gib: Some(live),
                configured_profile: None,
                live_profile: Some(cap.info.profile.clone()),
                message: format!(
                    "node '{node_name}': {device} capacity upgrade available: slot{} configured {configured_sum:.1} GiB but live hardware serves {live:.1} GiB; raise slots[].memory_gib or run `locaility install --reconfigure` to realign (config.json is not rewritten automatically)",
                    match &slot_label {
                        Some(name) => format!(" '{name}'"),
                        None => format!("s ({})", bucket.len()),
                    }
                ),
            });
        } else if configured_sum > live + 0.5 {
            let preset_name = reserves.preset.as_str();
            let message = if raw_total + 1e-9 >= configured_sum {
                format!(
                    "node '{node_name}': {device} budget downgrade: slots configured for {configured_sum:.1} GiB but live budget is {live:.1} GiB ({raw_total:.1} GiB total minus {reserve_gib:.1} GiB '{preset_name}' reserve); models above the live cap will fail fast until you lower slots[].memory_gib or adjust resources.preset"
                )
            } else {
                format!(
                    "node '{node_name}': {device} capacity downgrade: slots configured for {configured_sum:.1} GiB but live hardware serves only {live:.1} GiB ({raw_total:.1} GiB total minus {reserve_gib:.1} GiB '{preset_name}' reserve); models above the live cap will fail fast until you lower slots[].memory_gib or restore the hardware"
                )
            };
            warnings.push(DriftWarning {
                kind: DriftKind::Downgrade,
                node: node_name.to_string(),
                slot: slot_label,
                configured_gib: Some(configured_sum),
                live_budget_gib: Some(live),
                configured_profile: None,
                live_profile: Some(cap.info.profile.clone()),
                message,
            });
        }
    }
    warnings
}

pub use crate::hardware_caps_drift::{
    log_node_drift, probe_configured_nodes_drift, FleetDriftReport,
};
