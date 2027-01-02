// crates/locaility-server/src/runtime/builders.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure path, INI, argv, and GPU environment builders for native runtimes.

use std::path::Path;

use serde_json::Value;

use crate::config::{Config, ModelSpec, SlotConfig};

pub use locaility_core::fs_paths::{expand_home, hf_hub_dir};
pub use locaility_domain::engines::{
    is_downloaded, probe_cached_gguf_path, probe_cached_model_size_gib, resolve_hf_snapshot_dir,
    slots_or_default,
};

fn fmt_ini_value(val: &Value) -> String {
    match val {
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn value_as_list(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(fmt_ini_value)
            .collect::<Vec<_>>()
            .join(","),
        other => fmt_ini_value(other),
    }
}

/// GPU-specific INI keys stripped from dedicated CPU slot presets so global
/// GPU defaults (such as `device = Vulkan0` or `n-gpu-layers = 99`) never leak
/// into a CPU-only llama-server process (issue #27).
const CPU_STRIP_INI_KEYS: &[&str] = &[
    "device",
    "n-gpu-layers",
    "ngl",
    "main-gpu",
    "tensor-split",
    "split-mode",
];

/// INI keys stripped when `allow_disk_offload = true` so llama.cpp keeps
/// its default memory-mapped streaming (`use_mmap = true`) enabled instead of
/// pinning the full model in RAM or emitting an unrecognized `mmap` preset key.
const DISK_OFFLOAD_STRIP_INI_KEYS: &[&str] = &["no-mmap", "mlock", "mmap"];

/// The INI block for one model in a models preset (shared by the full preset
/// and the per-slot CPU preset, issue #27).
fn model_ini_section(cfg: &Config, name: &str, m: &ModelSpec, cpu_only: bool) -> Vec<String> {
    let mut lines = vec![String::new(), format!("[{name}]")];
    lines.extend(super::lora_media::render_llamacpp_source_and_lora_lines(
        cfg, m, None,
    ));
    if let Some(ctx) = m.context {
        lines.push(format!("ctx-size = {ctx}"));
    }
    let mut has_no_mmap = false;
    for (k, v) in &m.preset {
        if cpu_only && CPU_STRIP_INI_KEYS.contains(&k.as_str()) {
            continue;
        }
        if m.allow_disk_offload && DISK_OFFLOAD_STRIP_INI_KEYS.contains(&k.as_str()) {
            continue;
        }
        if k == "no-mmap" {
            has_no_mmap = true;
        }
        if k == "mmap" {
            // llama-server presets enable mmap by default and reject `mmap = ...`;
            // only translate explicit `mmap = false` into `no-mmap = true`.
            if v == &Value::Bool(false) && !has_no_mmap {
                has_no_mmap = true;
                lines.push("no-mmap = true".to_string());
            }
            continue;
        }
        lines.push(format!("{k} = {}", fmt_ini_value(v)));
    }
    lines
}

/// Slots that stay on the shared llamacpp router: every slot except those
/// isolated onto dedicated per-slot processes (`cpu`, `hybrid`, `nvme`, or
/// per-slot `runtime`/`server_bin` overrides).
pub fn router_slot_count(cfg: &Config) -> usize {
    slots_or_default(cfg)
        .iter()
        .filter(|s| !crate::device::isolated_slot(s))
        .count()
        .max(1)
}

pub fn render_models_ini(cfg: &Config) -> String {
    let slots = slots_or_default(cfg);
    let max_conc = slots
        .iter()
        .map(|s| s.max_concurrency.max(1))
        .max()
        .unwrap_or(1);
    let mut lines = vec![
        "version = 1".to_string(),
        String::new(),
        "[*]".to_string(),
        "load-on-startup = false".to_string(),
    ];
    let mut defaults = cfg.defaults.clone();
    defaults
        .entry("parallel".to_string())
        .or_insert_with(|| Value::from(max_conc));
    for (k, v) in &defaults {
        lines.push(format!("{k} = {}", fmt_ini_value(v)));
    }
    for (name, m) in &cfg.models {
        let non_llamacpp_override = m
            .runtime
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|rt| {
                !super::engines::canonical_runtime(rt)
                    .is_some_and(super::engines::is_llamacpp_family)
            });
        if m.has_external_url() || non_llamacpp_override {
            continue;
        }
        lines.extend(model_ini_section(cfg, name, m, false));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// A models preset holding exactly one model, used by the dedicated CPU
/// llama-server of a `device: "cpu"` slot (issue #27) so it can only serve
/// the model placed in that slot. Strips GPU-specific defaults/preset keys
/// (such as `device = Vulkan0` or `n-gpu-layers = 99`) and forces
/// `n-gpu-layers = 0`.
pub fn render_slot_models_ini(cfg: &Config, model_name: &str) -> String {
    let Some(m) = cfg.models.get(model_name) else {
        return String::new();
    };
    if m.has_external_url() {
        return String::new();
    }
    let mut lines = vec![
        "version = 1".to_string(),
        String::new(),
        "[*]".to_string(),
        "load-on-startup = false".to_string(),
    ];
    let mut defaults = cfg.defaults.clone();
    for key in CPU_STRIP_INI_KEYS {
        defaults.remove(*key);
    }
    defaults.insert("n-gpu-layers".to_string(), Value::from(0));
    defaults
        .entry("parallel".to_string())
        .or_insert_with(|| Value::from(1));
    for (k, v) in &defaults {
        lines.push(format!("{k} = {}", fmt_ini_value(v)));
    }
    lines.extend(model_ini_section(cfg, model_name, m, true));
    lines.push(String::new());
    lines.join("\n")
}

pub fn llamacpp_argv(cfg: &Config, ini_path: &Path) -> Vec<String> {
    let bin = cfg.server_bin.as_deref().unwrap_or("llama-server");
    let mut argv = vec![
        bin.to_string(),
        "--models-preset".to_string(),
        ini_path.to_string_lossy().to_string(),
        "--models-max".to_string(),
        router_slot_count(cfg).to_string(),
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        cfg.backend_port.to_string(),
    ];
    if !cfg.rpc_workers.is_empty() {
        argv.push("--rpc".to_string());
        argv.push(cfg.rpc_workers.join(","));
    }
    if let Some(split) = &cfg.tensor_split {
        argv.push("--tensor-split".to_string());
        argv.push(value_as_list(split));
    }
    argv.extend(cfg.server_args.iter().cloned());
    argv
}

/// argv for the dedicated CPU llama-server of a `device: "cpu"` slot
/// (issue #27): one model, no GPU layers, explicit port. `--threads` is
/// appended by the caller from the resource reserves.
#[cfg(test)]
pub fn llamacpp_cpu_argv(cfg: &Config, ini_path: &Path, port: u16) -> Vec<String> {
    let bin = cfg.server_bin.as_deref().unwrap_or("llama-server");
    let mut argv = vec![
        bin.to_string(),
        "--models-preset".to_string(),
        ini_path.to_string_lossy().to_string(),
        "--models-max".to_string(),
        "1".to_string(),
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        port.to_string(),
        "--n-gpu-layers".to_string(),
        "0".to_string(),
    ];
    argv.extend(cfg.server_args.iter().cloned());
    argv
}

/// Environment for a dedicated CPU llama-server (issue #27): all four GPU
/// visibility variables empty so the process cannot touch any GPU.
pub fn llamacpp_cpu_env() -> Vec<(String, String)> {
    vec![
        ("CUDA_VISIBLE_DEVICES".to_string(), String::new()),
        ("HIP_VISIBLE_DEVICES".to_string(), String::new()),
        ("ROCR_VISIBLE_DEVICES".to_string(), String::new()),
        ("GGML_VK_VISIBLE_DEVICES".to_string(), String::new()),
    ]
}

pub fn llamacpp_gpu_env(cfg: &Config) -> Vec<(String, String)> {
    if cfg.no_gpu_pinning {
        return Vec::new();
    }
    let gpus = if !cfg.gpus.is_empty() {
        &cfg.gpus
    } else if cfg.slots.len() == 1 && !cfg.slots[0].gpus.is_empty() {
        &cfg.slots[0].gpus
    } else {
        return Vec::new();
    };
    let ids = gpus.iter().map(fmt_ini_value).collect::<Vec<_>>().join(",");
    vec![
        ("CUDA_VISIBLE_DEVICES".to_string(), ids.clone()),
        ("HIP_VISIBLE_DEVICES".to_string(), ids.clone()),
        ("ROCR_VISIBLE_DEVICES".to_string(), ids.clone()),
        ("GGML_VK_VISIBLE_DEVICES".to_string(), ids),
    ]
}

pub fn slot_gpu_env(cfg: &Config, slot_idx: usize, slot: &SlotConfig) -> Vec<(String, String)> {
    if cfg.no_gpu_pinning {
        return Vec::new();
    }
    let ids = if !slot.gpus.is_empty() {
        slot.gpus
            .iter()
            .map(fmt_ini_value)
            .collect::<Vec<_>>()
            .join(",")
    } else if cfg.slots.len() >= 2 {
        let count = (slot.tensor_parallel_size.max(1) * slot.pipeline_parallel_size.max(1)).max(1);
        (0..count)
            .map(|k| (slot_idx * count + k).to_string())
            .collect::<Vec<_>>()
            .join(",")
    } else {
        return Vec::new();
    };
    vec![
        ("CUDA_VISIBLE_DEVICES".to_string(), ids.clone()),
        ("HIP_VISIBLE_DEVICES".to_string(), ids.clone()),
        ("ROCR_VISIBLE_DEVICES".into(), ids),
    ]
}

#[path = "builders_alt.rs"]
mod builders_alt;
pub use builders_alt::{mlx_argv, sglang_argv, vllm_argv};
