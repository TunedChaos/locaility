// gateway/src/sharding/split.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure VRAM/RAM shard distribution, layer range calculation, and upstream
//! `llama.cpp` RPC-first `--tensor-split` ordering (`src/llama.cpp:276-285`).

use serde::{Deserialize, Serialize};

use crate::config::{Config, ExecutionMode, ModelSpec, SlotConfig};
use crate::finder::gguf_header::extract_gguf_arch_meta;
use crate::hardware::{GpuInfo, HardwareInfo, GIB};
use crate::resources::{HardwareCapacityError, Reserves};
use crate::runtime::{probe_cached_gguf_path, LoadError};

#[derive(Debug, Clone, PartialEq)]
pub struct NodeDeviceBudget {
    pub node: String,
    pub is_remote: bool,
    pub device: String,
    pub usable_gib: f64,
    /// Per-device weights on this node (e.g. multiple local GPUs, or 1 scalar for a remote RPC worker).
    /// Empty only when `node == "local"` has zero GPUs (pure CPU coordinator driving remote RPC GPUs).
    pub per_device_gib: Vec<f64>,
    pub cache_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShardSlice {
    pub node: String,
    pub device: String,
    pub is_remote: bool,
    pub allocated_gib: f64,
    pub usable_gib: f64,
    pub share_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer_start: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer_end: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer_count: Option<u32>,
    pub cache_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShardPlan {
    pub session_id: String,
    #[serde(default = "default_shard_runtime")]
    pub runtime: String,
    #[serde(default)]
    pub experimental: bool,
    pub pooled_usable_gib: f64,
    pub required_gib: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_layers: Option<u32>,
    /// RPC-first `--tensor-split` value (`<w_remote_0>,...,<w_local_gpu_0>,...`)
    /// matching upstream `llama_prepare_model_devices()` in `src/llama.cpp:276-285`.
    pub tensor_split_arg: String,
    pub rpc_arg: String,
    pub slices: Vec<ShardSlice>,
}

fn default_shard_runtime() -> String {
    "llamacpp".to_string()
}

pub fn normalize_shard_nodes(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in raw {
        let t = entry.trim();
        if t.is_empty() {
            continue;
        }
        let norm = if t.eq_ignore_ascii_case("local") {
            "local".to_string()
        } else {
            t.to_string()
        };
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

fn is_accel_gpu(g: &GpuInfo) -> bool {
    matches!(g.vendor.as_str(), "nvidia" | "amd" | "apple") || g.unified == Some(true)
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Derive one participating node's usable shard budget from live `HardwareInfo`
/// and `Reserves`. Pools GPU VRAM by default; uses system RAM only on CPU-only
/// nodes or when `slot.allow_cpu_shards` / `ExecutionMode::Hybrid` / `Cpu` is configured.
pub fn derive_node_budget_from_hardware(
    node: &str,
    is_remote: bool,
    hw: &HardwareInfo,
    reserves: &Reserves,
    slot: &SlotConfig,
    cache_enabled: bool,
) -> NodeDeviceBudget {
    let force_cpu = crate::device::explicit_cpu(slot);
    let allow_cpu = force_cpu
        || slot.allow_cpu_shards
        || slot.execution_mode == Some(ExecutionMode::Hybrid)
        || slot
            .device
            .as_deref()
            .is_some_and(|d| d.trim().eq_ignore_ascii_case("hybrid"));

    let accel: Vec<&GpuInfo> = hw.gpus.iter().filter(|g| is_accel_gpu(g)).collect();
    let vram_total_gib: f64 = accel.iter().map(|g| g.vram_total_mib as f64 / 1024.0).sum();
    let has_gpu_vram = !force_cpu && hw.profile != "cpu" && vram_total_gib > 0.0;

    if has_gpu_vram {
        let vram_reserve = reserves.vram.gib(vram_total_gib);
        let mut per_gpu = Vec::with_capacity(accel.len());
        for g in &accel {
            let g_total = g.vram_total_mib as f64 / 1024.0;
            let g_free = if g.vram_free_mib > 0 {
                g.vram_free_mib as f64 / 1024.0
            } else {
                g_total
            };
            let g_res = if vram_total_gib > 0.0 {
                vram_reserve * (g_total / vram_total_gib)
            } else {
                0.0
            };
            per_gpu.push((g_free - g_res).max(0.0));
        }
        let mut usable_vram: f64 = per_gpu.iter().sum();
        if allow_cpu {
            let ram_total = hw.ram_total_bytes as f64 / (GIB as f64);
            let ram_avail = if hw.ram_available_bytes > 0 {
                hw.ram_available_bytes as f64 / (GIB as f64)
            } else {
                ram_total
            };
            let usable_ram = (ram_avail - reserves.ram.gib(ram_total)).max(0.0);
            usable_vram += usable_ram;
        }
        let per_device_gib = if is_remote {
            vec![round2(usable_vram)]
        } else {
            per_gpu.into_iter().map(round2).collect()
        };
        return NodeDeviceBudget {
            node: node.to_string(),
            is_remote,
            device: "gpu".to_string(),
            usable_gib: round2(usable_vram),
            per_device_gib,
            cache_enabled,
        };
    }

    // CPU-only node (or explicit CPU slot): contribute usable RAM when CPU-only or allow_cpu.
    let is_cpu_only_node = hw.profile == "cpu" || accel.is_empty();
    let usable_ram = if is_cpu_only_node || allow_cpu {
        let ram_total = hw.ram_total_bytes as f64 / (GIB as f64);
        let ram_avail = if hw.ram_available_bytes > 0 {
            hw.ram_available_bytes as f64 / (GIB as f64)
        } else {
            ram_total
        };
        round2((ram_avail - reserves.ram.gib(ram_total)).max(0.0))
    } else {
        0.0
    };
    let per_device_gib = if is_remote && usable_ram > 0.0 {
        vec![usable_ram]
    } else {
        Vec::new()
    };
    NodeDeviceBudget {
        node: node.to_string(),
        is_remote,
        device: "cpu".to_string(),
        usable_gib: usable_ram,
        per_device_gib,
        cache_enabled,
    }
}

/// Probe `*.block_count` from the coordinator's local or HF-cached `.gguf` header
/// in `O(1)` streaming memory (`None` when the file is synthetic or not local).
pub fn probe_gguf_block_count(cfg: &Config, model: &ModelSpec) -> Option<u32> {
    let _ = cfg;
    let (path, _) = probe_cached_gguf_path(model)?;
    extract_gguf_arch_meta(&path).and_then(|a| a.block_count)
}

/// Compute proportional cross-node shard slices, contiguous layer ranges, and
/// upstream `llama.cpp` RPC-first `--tensor-split` weights.
pub fn compute_shard_plan(
    budgets: &[NodeDeviceBudget],
    need_gib: f64,
    total_layers: Option<u32>,
    session_id: String,
    rpc_endpoints: &[String],
) -> Result<ShardPlan, LoadError> {
    let req = need_gib.max(0.1);
    let pooled: f64 = budgets.iter().map(|b| b.usable_gib.max(0.0)).sum();
    if pooled + 1e-9 < req {
        return Err(LoadError::HardwareCapacity(HardwareCapacityError {
            need_gib: round2(req),
            live_total_gib: round2(pooled),
            reserve_gib: 0.0,
            device: "sharded".to_string(),
            message: format!(
                "sharded model requires {:.2} GiB across [{}], but pooled usable memory is only {:.2} GiB",
                req,
                budgets
                    .iter()
                    .map(|b| format!("{}={:.1}GiB", b.node, b.usable_gib))
                    .collect::<Vec<_>>()
                    .join(", "),
                pooled
            ),
        }));
    }

    let mut slices = Vec::with_capacity(budgets.len());
    let mut remote_weights: Vec<String> = Vec::new();
    let mut local_weights: Vec<String> = Vec::new();

    let mut cum_share = 0.0f64;
    let mut prev_layer_end = 0u32;
    let active_indices: Vec<usize> = budgets
        .iter()
        .enumerate()
        .filter(|(_, b)| b.usable_gib > 0.0)
        .map(|(i, _)| i)
        .collect();
    let last_active = active_indices.last().copied();

    for (idx, b) in budgets.iter().enumerate() {
        let share = if pooled > 0.0 {
            b.usable_gib.max(0.0) / pooled
        } else {
            0.0
        };
        let alloc = round2(req * share);
        let pct = round2(share * 100.0);

        let (layer_start, layer_end, layer_count) = match total_layers.filter(|&l| l > 0) {
            Some(total_l) if b.usable_gib > 0.0 => {
                cum_share += share;
                let end_excl = if Some(idx) == last_active {
                    total_l
                } else {
                    ((cum_share * f64::from(total_l)).round() as u32).clamp(prev_layer_end, total_l)
                };
                let cnt = end_excl.saturating_sub(prev_layer_end);
                let start = prev_layer_end;
                prev_layer_end = end_excl;
                if cnt > 0 {
                    (Some(start), Some(end_excl - 1), Some(cnt))
                } else {
                    (None, None, Some(0))
                }
            }
            Some(_) => (None, None, Some(0)),
            None => (None, None, None),
        };

        if b.is_remote {
            remote_weights.push(format!("{:.2}", alloc.max(0.01)));
        } else if !b.per_device_gib.is_empty() {
            let dev_sum: f64 = b.per_device_gib.iter().copied().sum();
            for &dg in &b.per_device_gib {
                let w = if dev_sum > 0.0 {
                    (req * share) * (dg / dev_sum)
                } else {
                    0.01
                };
                local_weights.push(format!("{:.2}", w.max(0.01)));
            }
        }

        slices.push(ShardSlice {
            node: b.node.clone(),
            device: b.device.clone(),
            is_remote: b.is_remote,
            allocated_gib: alloc,
            usable_gib: round2(b.usable_gib),
            share_pct: pct,
            layer_start,
            layer_end,
            layer_count,
            cache_enabled: b.cache_enabled,
        });
    }

    // Critical upstream llama.cpp invariant (`src/llama.cpp:276-285`):
    // `model->devices` inserts `rpc_servers` FIRST (in `--rpc` order) and appends
    // local GPUs LAST. `--tensor-split` MUST emit remote RPC weights before local GPUs!
    let mut ordered_weights = remote_weights;
    ordered_weights.extend(local_weights);

    Ok(ShardPlan {
        session_id,
        runtime: "llamacpp".to_string(),
        experimental: false,
        pooled_usable_gib: round2(pooled),
        required_gib: round2(req),
        total_layers,
        tensor_split_arg: ordered_weights.join(","),
        rpc_arg: rpc_endpoints.join(","),
        slices,
    })
}
