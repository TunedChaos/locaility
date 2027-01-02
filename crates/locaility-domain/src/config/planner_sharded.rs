// crates/locaility-domain/src/config/planner_sharded.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 4 Mode B `pooled-sharded` capacity planner layout option with
//! per-node VRAM split, `1GbE` / `Wi-Fi` vs `10GbE+` link-speed warnings,
//! and `locaility doctor` sharding readiness checks.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::doctor::Check;
use crate::hardware::{budgets_with, HardwareInfo};
use crate::hardware_net::{
    classify_sharding_link_warning, format_link_speed_badge, probe_active_lan_link,
};
use crate::planner::{quant_examples_for_sharded, LayoutOption};
use crate::resources::Reserves;
use crate::rpc_tunnel::protocol::validate_rpc_tunnel_node_url;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShardedNodeSplit {
    pub node: String,
    pub usable_vram_gib: f64,
    pub share_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_max_mbps: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_kind: Option<String>,
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Build the opt-in `pooled-sharded` Mode B `LayoutOption` when 2+ GPU nodes
/// together offer more VRAM than any single node alone.
pub fn plan_pooled_sharded_layout(
    local_info: &HardwareInfo,
    remote_nodes: &[(String, f64, Option<u64>, Option<String>)],
    context: usize,
    reserves: &Reserves,
) -> Option<LayoutOption> {
    let mut participants: Vec<(String, f64, Option<u64>, Option<String>)> = Vec::new();
    if local_info.gpu_count > 0 {
        let local_bud = budgets_with(local_info, "llamacpp-single", reserves);
        if local_bud.memory_budget_gib >= 1.0 {
            participants.push((
                "local".to_string(),
                round1(local_bud.memory_budget_gib),
                local_info.net_max_mbps,
                local_info.net_kind.clone(),
            ));
        }
    }
    for (name, vram_gib, mbps, kind) in remote_nodes {
        if name != "local" && *vram_gib >= 1.0 {
            participants.push((name.clone(), round1(*vram_gib), *mbps, kind.clone()));
        }
    }
    if participants.len() < 2 {
        return None;
    }
    let pooled_gib: f64 = round1(participants.iter().map(|(_, g, _, _)| *g).sum());
    let max_single: f64 = participants
        .iter()
        .map(|(_, g, _, _)| *g)
        .fold(0.0_f64, f64::max);
    if pooled_gib <= max_single + 0.5 {
        return None;
    }

    let mut bottleneck_mbps: Option<u64> = None;
    let mut any_wifi = false;
    let mut shard_nodes = Vec::with_capacity(participants.len());
    let mut shard_splits = Vec::with_capacity(participants.len());
    let mut split_desc = Vec::with_capacity(participants.len());

    for (node, gib, mbps, kind) in participants {
        if kind
            .as_deref()
            .is_some_and(|k| k.eq_ignore_ascii_case("wifi"))
        {
            any_wifi = true;
        }
        if let Some(m) = mbps.filter(|&v| v > 0) {
            bottleneck_mbps = Some(bottleneck_mbps.map_or(m, |prev| prev.min(m)));
        }
        let pct = round1((gib / pooled_gib) * 100.0);
        split_desc.push(format!("{node} {gib:.1} GiB ({pct:.1}%)"));
        shard_nodes.push(node.clone());
        shard_splits.push(ShardedNodeSplit {
            node,
            usable_vram_gib: gib,
            share_pct: pct,
            net_max_mbps: mbps,
            net_kind: kind,
        });
    }

    let bottleneck_kind = if any_wifi { Some("wifi") } else { None };
    let link_warning = classify_sharding_link_warning(bottleneck_mbps, bottleneck_kind);
    let badge = format_link_speed_badge(bottleneck_mbps, bottleneck_kind);
    let (examples, base_summary) = quant_examples_for_sharded(pooled_gib, context);
    if examples.is_empty() {
        return None;
    }

    let mut notes = vec![
        format!("Per-node VRAM split: {}.", split_desc.join(", ")),
        "Mode A single-node slots remain active for models that fit one host; oversized models automatically shard over the encrypted ChaCha20-Poly1305 RPC tunnel.".to_string(),
    ];
    if let Some(ref warn) = link_warning {
        notes.push(format!("Link warning ({badge}): {warn}."));
    } else if bottleneck_mbps.is_some() {
        notes.push(format!(
            "Detected LAN link speed: {badge} (low hop overhead)."
        ));
    }

    Some(LayoutOption {
        id: "pooled-sharded".to_string(),
        name: "1 pooled cross-node sharded model (Mode B)".to_string(),
        slots: 1,
        slot_memory_gib: pooled_gib,
        tensor_parallel_size: 1,
        max_concurrency: 1,
        context,
        runtime: "llamacpp".to_string(),
        profile: "llamacpp-sharded".to_string(),
        examples,
        summary: format!(
            "{base_summary} across {} nodes ({})",
            shard_nodes.len(),
            split_desc.join(" + ")
        ),
        notes,
        recommended: false,
        cpu_slot_memory_gib: None,
        shard_nodes,
        shard_splits,
        link_warning,
    })
}

/// Append `pooled-sharded` to `locaility plan` output when `state_dir/config.json`
/// configures enabled remote GPU worker nodes.
pub fn append_sharded_layout(
    options: &mut Vec<LayoutOption>,
    local_info: &HardwareInfo,
    state_dir: &Path,
    context: usize,
    reserves: &Reserves,
) {
    let Ok(cfg) = Config::load(&state_dir.join("config.json")) else {
        return;
    };
    if cfg.nodes.is_empty() {
        return;
    }
    let mut remote_nodes = Vec::new();
    for (name, ncfg) in &cfg.nodes {
        if name == "local" || !ncfg.enabled {
            continue;
        }
        let vram_gib: f64 = cfg
            .slots
            .iter()
            .filter(|s| {
                !s.is_sharded()
                    && s.node.as_deref() == Some(name.as_str())
                    && !crate::device::explicit_cpu(s)
            })
            .map(|s| s.memory_gib)
            .sum();
        if vram_gib >= 1.0 {
            remote_nodes.push((name.clone(), vram_gib, None, None));
        }
    }
    if let Some(opt) = plan_pooled_sharded_layout(local_info, &remote_nodes, context, reserves) {
        options.push(opt);
    }
}

/// Deterministic `locaility doctor` check (`sharding_readiness`) when Mode B
/// sharded slots or worker `allowed_coordinators` are configured.
pub fn doctor_sharding_check(state_dir: &Path, cfg: &Config) -> Option<Check> {
    let raw_cfg = crate::cli_kit::load_config_json(state_dir);
    let node_obj = raw_cfg.get("node").and_then(serde_json::Value::as_object);
    let worker_has_rpc_cfg = node_obj
        .and_then(|n| {
            n.get("rpc_server_bin")
                .or_else(|| n.get("allowed_coordinators"))
        })
        .is_some();
    let sharded_slots: Vec<_> = cfg.slots.iter().filter(|s| s.is_sharded()).collect();
    if sharded_slots.is_empty() && !worker_has_rpc_cfg {
        return None;
    }

    let mut fails = Vec::new();
    let mut warns = Vec::new();

    for slot in &sharded_slots {
        let nodes = crate::sharding::split::normalize_shard_nodes(&slot.shard_nodes);
        let mut has_remote = false;
        for n in &nodes {
            if n == "local" {
                continue;
            }
            has_remote = true;
            match cfg.nodes.get(n) {
                None => fails.push(format!(
                    "sharded slot '{}' references unknown node '{n}'",
                    slot.name
                )),
                Some(ncfg) if !ncfg.enabled => fails.push(format!(
                    "sharded slot '{}' references disabled node '{n}'",
                    slot.name
                )),
                Some(ncfg) => {
                    if let Err(e) = validate_rpc_tunnel_node_url(&ncfg.url, ncfg.allow_plaintext) {
                        fails.push(format!("sharded slot '{}' node '{n}': {e}", slot.name));
                    }
                }
            }
        }
        if !has_remote {
            fails.push(format!(
                "sharded slot '{}' must include at least one remote worker in shard_nodes",
                slot.name
            ));
        }
    }

    if worker_has_rpc_cfg {
        let allow_nonempty = node_obj
            .and_then(|n| n.get("allowed_coordinators"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|a| !a.is_empty());
        if !allow_nonempty {
            warns.push(
                "worker node.allowed_coordinators is empty; Mode B /rpc/start will fail closed until --allow-coordinator is configured"
                    .to_string(),
            );
        }
    }

    let custom_rpc_bin = node_obj
        .and_then(|n| n.get("rpc_server_bin"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            raw_cfg
                .get("rpc_server_bin")
                .and_then(serde_json::Value::as_str)
        });
    let rpc_bin_ok =
        crate::node_rpc::find_rpc_server_on_host(&[custom_rpc_bin], cfg.server_bin.as_deref())
            .is_some();
    if worker_has_rpc_cfg && !rpc_bin_ok {
        warns.push(
            "rpc-server (or ggml-rpc-server / llama-rpc-server) binary not found on PATH"
                .to_string(),
        );
    }

    let (mbps, kind) = probe_active_lan_link();
    if let Some(link_warn) = classify_sharding_link_warning(mbps, kind.as_deref()) {
        warns.push(link_warn);
    }

    if !fails.is_empty() {
        return Some(Check::new("sharding_readiness", "fail", fails.join("; ")));
    }
    if !warns.is_empty() {
        return Some(Check::new("sharding_readiness", "warn", warns.join("; ")));
    }
    let badge = format_link_speed_badge(mbps, kind.as_deref());
    Some(Check::new(
        "sharding_readiness",
        "ok",
        format!(
            "{} sharded slot(s) validated (direct AEAD tunnel transport ok, link={badge})",
            sharded_slots.len()
        ),
    ))
}
