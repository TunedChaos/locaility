// crates/locaility-domain/src/finder/pooled.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 4 Mode B pooled VRAM budgeting for `llm-find` (`status`, `need`,
//! `get`, `fit`) and local + remote worker RPC tensor cache pruning.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::bandit_priors::estimate_sharded_prior_tok_s_and_swap;
use crate::config::{Config, ModelSpec};
use crate::finder::actions::MachineState;
use crate::finder::estimate::SlotBudget;
use crate::finder::fit_tiers::TierFitOption;
use crate::finder::gguf_header::GgufArchMeta;
use crate::hardware::HardwareInfo;
use crate::hardware_net::{classify_sharding_link_warning, format_link_speed_badge};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RpcCachePruneSummary {
    pub removed_files: usize,
    pub reclaimed_bytes: u64,
    pub reclaimable_bytes: u64,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn slot_is_cpu_json(s: &Value) -> bool {
    s.get("device")
        .and_then(Value::as_str)
        .is_some_and(|d| d.eq_ignore_ascii_case("cpu") || d.eq_ignore_ascii_case("nvme"))
}

fn slot_is_sharded_json(s: &Value) -> bool {
    s.get("shard_nodes")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
}

/// Compute pooled GPU VRAM budget across `"local"` and enabled remote worker nodes
/// when 2+ GPU nodes together exceed every single node's VRAM budget.
pub fn compute_pooled_vram_budget(
    cfg: &Value,
    local_budget_gib: f64,
) -> (Option<f64>, Vec<String>) {
    let nodes_obj = cfg.get("nodes").and_then(Value::as_object);
    let slots_arr = cfg.get("slots").and_then(Value::as_array);

    // Check explicit sharded slot first.
    if let Some(arr) = slots_arr {
        for s in arr {
            if let Some(sn) = s.get("shard_nodes").and_then(Value::as_array) {
                let names: Vec<String> = sn
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_string)
                    .collect();
                let mem = s.get("memory_gib").and_then(Value::as_f64).unwrap_or(0.0);
                if names.len() >= 2 && mem > local_budget_gib {
                    return (Some(round2(mem)), names);
                }
            }
        }
    }

    let Some(nodes_map) = nodes_obj else {
        return (None, Vec::new());
    };
    if nodes_map.is_empty() {
        return (None, Vec::new());
    }

    let mut per_node_vram: BTreeMap<String, f64> = BTreeMap::new();
    let local_slot_vram = slots_arr
        .map(|arr| {
            arr.iter()
                .filter(|s| {
                    !slot_is_sharded_json(s)
                        && !slot_is_cpu_json(s)
                        && s.get("node").and_then(Value::as_str).unwrap_or("local") == "local"
                })
                .filter_map(|s| s.get("memory_gib").and_then(Value::as_f64))
                .fold(0.0_f64, f64::max)
        })
        .unwrap_or(0.0);
    let eff_local = if local_slot_vram > 0.0 {
        local_slot_vram
    } else {
        local_budget_gib
    };
    if eff_local >= 1.0 {
        per_node_vram.insert("local".to_string(), eff_local);
    }

    if let Some(arr) = slots_arr {
        for s in arr {
            if slot_is_sharded_json(s) || slot_is_cpu_json(s) {
                continue;
            }
            let Some(node) = s
                .get("node")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty() && *n != "local")
            else {
                continue;
            };
            let enabled = nodes_map
                .get(node)
                .and_then(|nc| nc.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if !enabled {
                continue;
            }
            let mem = s.get("memory_gib").and_then(Value::as_f64).unwrap_or(0.0);
            if mem >= 1.0 {
                let entry = per_node_vram.entry(node.to_string()).or_insert(0.0);
                *entry = entry.max(mem);
            }
        }
    }

    if per_node_vram.len() < 2 {
        return (None, Vec::new());
    }
    let pooled: f64 = per_node_vram.values().sum();
    let max_single = per_node_vram.values().copied().fold(0.0_f64, f64::max);
    if pooled <= max_single + 0.5 {
        return (None, Vec::new());
    }
    let mut names = Vec::with_capacity(per_node_vram.len());
    if per_node_vram.contains_key("local") {
        names.push("local".to_string());
    }
    for k in per_node_vram.keys() {
        if k != "local" {
            names.push(k.clone());
        }
    }
    (Some(round2(pooled)), names)
}

/// Parse `slots[]` from `config.json` into `(Vec<SlotBudget>, Vec<Value>)` for `machine_state`.
pub fn extract_machine_slots(
    cfg: &Value,
    max_gb: Option<f64>,
    default_mem_budget_gib: f64,
) -> (Vec<SlotBudget>, Vec<Value>) {
    let mut slots = Vec::new();
    let mut slots_json = Vec::new();
    if let Some(arr) = cfg
        .get("slots")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        for s in arr {
            let name = s
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("slot")
                .to_string();
            let role = s
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("general")
                .to_string();
            let mem = max_gb.or_else(|| s.get("memory_gib").and_then(Value::as_f64));
            let conc = s
                .get("max_concurrency")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            slots.push(SlotBudget {
                name: name.clone(),
                role: role.clone(),
                memory_gib: mem,
                sharded: slot_is_sharded_json(s),
            });
            slots_json.push(json!({
                "name": name,
                "role": role,
                "memory_gib": mem,
                "max_concurrency": conc,
            }));
        }
    } else {
        let mem = max_gb.unwrap_or((default_mem_budget_gib * 10.0).round() / 10.0);
        slots.push(SlotBudget::single(
            "slot1".to_string(),
            "general".to_string(),
            Some(mem),
        ));
        slots_json.push(json!({
            "name": "slot1",
            "role": "general",
            "memory_gib": mem,
            "max_concurrency": 1,
        }));
    }
    (slots, slots_json)
}

/// Enrich `MachineState` with pooled Mode B VRAM budget and a virtual
/// `"cluster-sharded"` `SlotBudget` when `max_gb` was not explicitly capped.
pub fn enrich_machine_state_pooled(cfg: &Value, max_gb: Option<f64>, st: &mut MachineState) {
    let (pooled_opt, shard_nodes) = compute_pooled_vram_budget(cfg, st.memory_budget_gib);
    st.pooled_vram_budget_gib = pooled_opt;
    st.pooled_shard_nodes = shard_nodes;
    if max_gb.is_none() {
        if let Some(pooled) = pooled_opt {
            if !st.slots.iter().any(|s| s.sharded) {
                st.slots.push(SlotBudget::sharded_pool(
                    "cluster-sharded".to_string(),
                    "general".to_string(),
                    Some(pooled),
                ));
            }
        }
    }
}

pub fn compute_pooled_vram_budget_from_config(
    cfg: &Config,
    local_budget_gib: f64,
) -> (Option<f64>, Vec<String>) {
    for s in &cfg.slots {
        if s.is_sharded() {
            let names = crate::sharding::split::normalize_shard_nodes(&s.shard_nodes);
            if names.len() >= 2 && s.memory_gib > local_budget_gib {
                return (Some(round2(s.memory_gib)), names);
            }
        }
    }
    if cfg.nodes.is_empty() {
        return (None, Vec::new());
    }
    let mut per_node_vram: BTreeMap<String, f64> = BTreeMap::new();
    if local_budget_gib >= 1.0 {
        per_node_vram.insert("local".to_string(), local_budget_gib);
    }
    for s in &cfg.slots {
        if s.is_sharded() || crate::device::explicit_cpu(s) {
            continue;
        }
        let Some(node) = s.node.as_deref().filter(|n| !n.is_empty() && *n != "local") else {
            continue;
        };
        if !cfg.nodes.get(node).is_some_and(|nc| nc.enabled) {
            continue;
        }
        if s.memory_gib >= 1.0 {
            let entry = per_node_vram.entry(node.to_string()).or_insert(0.0);
            *entry = entry.max(s.memory_gib);
        }
    }
    if per_node_vram.len() < 2 {
        return (None, Vec::new());
    }
    let pooled: f64 = per_node_vram.values().sum();
    let max_single = per_node_vram.values().copied().fold(0.0_f64, f64::max);
    if pooled <= max_single + 0.5 {
        return (None, Vec::new());
    }
    let mut names = Vec::with_capacity(per_node_vram.len());
    if per_node_vram.contains_key("local") {
        names.push("local".to_string());
    }
    for k in per_node_vram.keys() {
        if k != "local" {
            names.push(k.clone());
        }
    }
    (Some(round2(pooled)), names)
}

/// Append `"node": "cluster-sharded"` fit matrix rows for `llm-find fit`.
pub fn append_cluster_sharded_fit_rows(
    cfg: &Config,
    targets: &[(String, f64, Option<f64>, bool, GgufArchMeta)],
    local_hw: &HardwareInfo,
    usable_disk_gib: f64,
    matrix: &mut Vec<Value>,
) {
    let local_slot_vram = cfg
        .slots
        .iter()
        .filter(|s| {
            !s.is_sharded()
                && s.node.as_deref().unwrap_or("local") == "local"
                && !crate::device::explicit_cpu(s)
        })
        .map(|s| s.memory_gib)
        .fold(0.0_f64, f64::max);
    let (Some(pooled_vram), shard_nodes) =
        compute_pooled_vram_budget_from_config(cfg, local_slot_vram)
    else {
        return;
    };
    let link_mbps = local_hw.net_max_mbps.unwrap_or(1_000);
    let link_badge = format_link_speed_badge(local_hw.net_max_mbps, local_hw.net_kind.as_deref());
    let link_warn =
        classify_sharding_link_warning(local_hw.net_max_mbps, local_hw.net_kind.as_deref());

    for (m_name, w_gib, pb, _tern, _arch) in targets {
        let kv_gib = 1.5;
        let vram_need = round2(*w_gib + kv_gib + 0.8);
        let disk_need = round2(*w_gib * 1.03);
        let disk_ok = usable_disk_gib <= 0.0 || disk_need <= usable_disk_gib;
        let fits = vram_need <= pooled_vram && disk_ok;
        let spec = ModelSpec {
            memory_gib: vram_need,
            size_gib: Some(*w_gib),
            params_b: *pb,
            ..ModelSpec::default()
        };
        let (est_tok, _, _) = estimate_sharded_prior_tok_s_and_swap(
            &spec,
            Some(local_hw),
            "llamacpp",
            shard_nodes.len(),
            link_mbps,
            false,
            false,
        );
        let mut rationale = if fits {
            format!(
                "pooled Mode B RPC shard across {} ({pooled_vram:.1} GiB pooled VRAM, link={link_badge})",
                shard_nodes.join(" + ")
            )
        } else {
            format!(
                "requires {vram_need:.1} GiB VRAM (pooled budget {pooled_vram:.1} GiB across {})",
                shard_nodes.join(" + ")
            )
        };
        if let Some(ref w) = link_warn {
            rationale.push_str(&format!("; warning: {w}"));
        }
        let tier = TierFitOption {
            mode: "sharded".to_string(),
            fits,
            vram_need_gib: vram_need,
            ram_need_gib: 1.5,
            disk_need_gib: disk_need,
            est_tok_s: if fits { round2(est_tok) } else { 0.0 },
            recommended_runtime: "llamacpp".to_string(),
            preset: BTreeMap::from([
                ("split-mode".to_string(), json!("layer")),
                ("shard_nodes".to_string(), json!(shard_nodes)),
            ]),
            rationale,
        };
        matrix.push(json!({
            "node": "cluster-sharded",
            "model": m_name,
            "weight_gib": round2(*w_gib),
            "is_moe": false,
            "storage_tier": "lan-rpc",
            "storage_read_mb_s": ((link_mbps as f64) / 8.0),
            "vram_budget_gib": pooled_vram,
            "ram_budget_gib": 0.0,
            "usable_disk_gib": round2(usable_disk_gib),
            "shard_nodes": shard_nodes,
            "tiers": [tier],
        }));
    }
}

/// Inspect (and when `apply == true`, delete) cached RPC tensor files under
/// `<state_dir>/cache/rpc`.
pub fn prune_local_rpc_cache(state_dir: &Path, apply: bool) -> RpcCachePruneSummary {
    let cache_dir = crate::node_rpc::rpc_cache_dir(state_dir);
    let Ok(entries) = fs::read_dir(&cache_dir) else {
        return RpcCachePruneSummary::default();
    };
    let mut reclaimable = 0u64;
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(meta) = p.metadata() {
            if meta.is_file() {
                reclaimable = reclaimable.saturating_add(meta.len());
                files.push((p, meta.len()));
            }
        }
    }
    if !apply {
        return RpcCachePruneSummary {
            removed_files: 0,
            reclaimed_bytes: 0,
            reclaimable_bytes: reclaimable,
        };
    }
    let mut removed = 0usize;
    let mut reclaimed = 0u64;
    for (p, len) in files {
        if fs::remove_file(&p).is_ok() {
            removed += 1;
            reclaimed = reclaimed.saturating_add(len);
        }
    }
    RpcCachePruneSummary {
        removed_files: removed,
        reclaimed_bytes: reclaimed,
        reclaimable_bytes: reclaimable,
    }
}
