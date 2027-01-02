// crates/locaility-domain/src/finder/fit_tiers.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! 4-tier execution fit planner (`gpu`, `hybrid`, `cpu`, `nvme`), MoE/layer
//! auto-preset generator, curated model/library catalog, and `llm-find fit`.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::bandit_priors::estimate_physics_prior_tok_s;
use crate::config::{Config, ExecutionMode, ModelSpec};
use crate::finder::actions::{load_state_config, machine_state};
use crate::finder::gguf_header::{extract_gguf_arch_meta, GgufArchMeta};
use crate::finder::FindError;
use crate::hardware::{self, HardwareInfo, GIB};
use crate::hardware_storage::{measure_file_read_mb_s, CpuCaps, StorageTier};

const GPU_SCRATCH_GIB: f64 = 0.8;
const CPU_SCRATCH_GIB: f64 = 1.2;
const NVME_WORKING_FLOOR_GIB: f64 = 2.0;
const MOE_EXPERT_WEIGHT_SHARE: f64 = 0.82;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TierFitOption {
    pub mode: String,
    pub fits: bool,
    pub vram_need_gib: f64,
    pub ram_need_gib: f64,
    pub disk_need_gib: f64,
    pub est_tok_s: f64,
    pub recommended_runtime: String,
    pub preset: BTreeMap<String, Value>,
    pub rationale: String,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[allow(clippy::too_many_arguments)]
pub fn plan_four_tier_fits(
    weight_gib: f64,
    kv_gib: f64,
    params_b: Option<f64>,
    is_ternary_hint: bool,
    arch: &GgufArchMeta,
    vram_budget_gib: f64,
    ram_budget_gib: f64,
    usable_disk_gib: f64,
    storage_tier: StorageTier,
    read_mb_s: f64,
    cpu_caps: &CpuCaps,
    hw: Option<&HardwareInfo>,
) -> Vec<TierFitOption> {
    let w = weight_gib.max(0.1);
    let kv = kv_gib.max(0.2);
    let blocks = arch.block_count.unwrap_or(40).max(1);
    let moe = arch.is_moe();
    let act_ratio = arch.active_ratio();
    let implied_params = params_b.unwrap_or_else(|| (w / 0.55).max(0.5));
    let active_b = (implied_params * act_ratio).max(0.2);
    let is_ternary = is_ternary_hint || params_b.is_some_and(|p| p > 0.5 && (w / p) <= 0.30);
    let disk_need = round2(w * 1.03);
    let disk_ok = usable_disk_gib <= 0.0 || disk_need <= usable_disk_gib;

    let synth_spec = |vram_need: Option<f64>, ram_need: Option<f64>| ModelSpec {
        source: is_ternary.then(|| "bitnet-b1.58".to_string()),
        memory_gib: w + kv,
        size_gib: Some(w),
        params_b: Some(implied_params),
        active_params_b: Some(active_b),
        vram_need_gib: vram_need,
        ram_need_gib: ram_need,
        ..ModelSpec::default()
    };

    let mut out = Vec::with_capacity(4);

    // 1. GPU-resident tier.
    let gpu_vram = round2(w + kv + GPU_SCRATCH_GIB);
    let gpu_ram = round2(1.2 + kv * 0.15);
    let gpu_fits = vram_budget_gib > 0.0 && gpu_vram <= vram_budget_gib && disk_ok;
    let (gpu_tok, _) = estimate_physics_prior_tok_s(
        ExecutionMode::Gpu,
        &synth_spec(Some(gpu_vram), Some(gpu_ram)),
        hw,
        "llamacpp",
    );
    out.push(TierFitOption {
        mode: "gpu".to_string(),
        fits: gpu_fits,
        vram_need_gib: gpu_vram,
        ram_need_gib: gpu_ram,
        disk_need_gib: disk_need,
        est_tok_s: if gpu_fits { round2(gpu_tok) } else { 0.0 },
        recommended_runtime: "llamacpp".to_string(),
        preset: BTreeMap::from([
            ("n-gpu-layers".to_string(), json!(999)),
            ("flash-attn".to_string(), json!("on")),
        ]),
        rationale: if gpu_fits {
            format!("full weights + KV ({gpu_vram:.1} GiB) fit within {vram_budget_gib:.1} GiB VRAM budget")
        } else {
            format!("requires {gpu_vram:.1} GiB VRAM (budget {vram_budget_gib:.1} GiB)")
        },
    });

    // 2. Hybrid GPU + CPU RAM tier (MoE expert offload or dense layer split).
    let vram_avail_for_weights = (vram_budget_gib - kv - GPU_SCRATCH_GIB).max(0.0);
    let per_block_gib = (w / f64::from(blocks)).max(0.01);
    let (hyb_fits, hyb_vram, hyb_ram, hyb_rt, hyb_preset, hyb_why) = if vram_budget_gib < 2.0 {
        (
            false,
            0.0,
            round2(w + kv),
            "llamacpp".to_string(),
            BTreeMap::new(),
            "no discrete GPU VRAM budget available for hybrid split".to_string(),
        )
    } else if moe {
        let shared_gib = w * (1.0 - MOE_EXPERT_WEIGHT_SHARE);
        let experts_gib = w * MOE_EXPERT_WEIGHT_SHARE;
        let per_block_exp = (experts_gib / f64::from(blocks)).max(0.01);
        let gpu_exp_budget = (vram_avail_for_weights - shared_gib).max(0.0);
        let gpu_moe_blocks = ((gpu_exp_budget / per_block_exp).floor() as u32).min(blocks);
        let cpu_moe_blocks = blocks.saturating_sub(gpu_moe_blocks).max(1);
        let v_need = round2(
            (shared_gib + f64::from(gpu_moe_blocks) * per_block_exp + kv + GPU_SCRATCH_GIB)
                .min(vram_budget_gib.max(shared_gib + kv)),
        );
        let r_need = round2(f64::from(cpu_moe_blocks) * per_block_exp + CPU_SCRATCH_GIB);
        let fits = shared_gib + kv + GPU_SCRATCH_GIB <= vram_budget_gib
            && r_need <= ram_budget_gib
            && disk_ok;
        let rt = if cpu_caps.amx_int8 || cpu_caps.avx512f {
            "ktransformers"
        } else {
            "ik_llamacpp"
        };
        let preset = BTreeMap::from([
            ("n-gpu-layers".to_string(), json!(999)),
            ("n-cpu-moe".to_string(), json!(cpu_moe_blocks)),
            ("override-tensor".to_string(), json!(".ffn_.*_exps.=CPU")),
            ("flash-attn".to_string(), json!("on")),
        ]);
        let why = if fits {
            format!(
                "MoE split keeps attention+KV ({v_need:.1} GiB) in VRAM and offloads {cpu_moe_blocks}/{blocks} expert blocks ({r_need:.1} GiB) to system RAM"
            )
        } else {
            format!(
                "MoE hybrid needs {v_need:.1} GiB VRAM + {r_need:.1} GiB RAM (budgets {vram_budget_gib:.1} / {ram_budget_gib:.1} GiB)"
            )
        };
        (fits, v_need, r_need, rt.to_string(), preset, why)
    } else {
        let gpu_layers = ((vram_avail_for_weights / per_block_gib).floor() as u32).min(blocks);
        let v_need = round2(f64::from(gpu_layers) * per_block_gib + kv + GPU_SCRATCH_GIB);
        let r_need = round2((w - f64::from(gpu_layers) * per_block_gib).max(0.0) + CPU_SCRATCH_GIB);
        let fits =
            gpu_layers > 0 && v_need <= vram_budget_gib && r_need <= ram_budget_gib && disk_ok;
        let preset = BTreeMap::from([
            ("n-gpu-layers".to_string(), json!(gpu_layers)),
            ("flash-attn".to_string(), json!("on")),
        ]);
        let why = if fits {
            format!(
                "layer split places {gpu_layers}/{blocks} blocks + KV ({v_need:.1} GiB) in VRAM and {r_need:.1} GiB in system RAM"
            )
        } else {
            format!(
                "hybrid split needs {v_need:.1} GiB VRAM + {r_need:.1} GiB RAM (budgets {vram_budget_gib:.1} / {ram_budget_gib:.1} GiB)"
            )
        };
        (fits, v_need, r_need, "llamacpp".to_string(), preset, why)
    };
    let (hyb_tok, _) = estimate_physics_prior_tok_s(
        ExecutionMode::Hybrid,
        &synth_spec(Some(hyb_vram), Some(hyb_ram)),
        hw,
        &hyb_rt,
    );
    out.push(TierFitOption {
        mode: "hybrid".to_string(),
        fits: hyb_fits,
        vram_need_gib: hyb_vram,
        ram_need_gib: hyb_ram,
        disk_need_gib: disk_need,
        est_tok_s: if hyb_fits { round2(hyb_tok) } else { 0.0 },
        recommended_runtime: hyb_rt,
        preset: hyb_preset,
        rationale: hyb_why,
    });

    // 3. Pure CPU RAM-resident tier.
    let cpu_ram = round2(w + kv + CPU_SCRATCH_GIB);
    let cpu_fits = cpu_ram <= ram_budget_gib && disk_ok;
    let cpu_rt = if is_ternary {
        "bitnet"
    } else if cpu_caps.avx512f || cpu_caps.amx_int8 || cpu_caps.i8mm {
        "ik_llamacpp"
    } else {
        "llamacpp"
    };
    let (cpu_tok, _) = estimate_physics_prior_tok_s(
        ExecutionMode::Cpu,
        &synth_spec(None, Some(cpu_ram)),
        hw,
        cpu_rt,
    );
    let threads = cpu_caps.physical_cores.max(1);
    out.push(TierFitOption {
        mode: "cpu".to_string(),
        fits: cpu_fits,
        vram_need_gib: 0.0,
        ram_need_gib: cpu_ram,
        disk_need_gib: disk_need,
        est_tok_s: if cpu_fits { round2(cpu_tok) } else { 0.0 },
        recommended_runtime: cpu_rt.to_string(),
        preset: BTreeMap::from([
            ("n-gpu-layers".to_string(), json!(0)),
            ("threads".to_string(), json!(threads)),
        ]),
        rationale: if cpu_fits {
            format!(
                "RAM-resident on CPU ({cpu_ram:.1} / {ram_budget_gib:.1} GiB RAM, {threads} physical cores, engine={cpu_rt})"
            )
        } else {
            format!("requires {cpu_ram:.1} GiB system RAM (budget {ram_budget_gib:.1} GiB)")
        },
    });

    // 4. NVMe drive-streamed tier.
    let nvme_ram = round2(NVME_WORKING_FLOOR_GIB + kv + (w * 0.04).clamp(0.5, 6.0));
    let rotational = storage_tier.is_rotational();
    let slow_disk = !rotational && storage_tier != StorageTier::Unknown && read_mb_s < 400.0;
    let nvme_fits = !rotational && !slow_disk && nvme_ram <= ram_budget_gib && disk_ok;
    let mut nvme_spec = synth_spec(None, Some(nvme_ram));
    if hw.is_none() {
        nvme_spec.size_gib = Some(w);
    }
    let eff_nvme_tok = if nvme_fits {
        let active_gib = (w * act_ratio).max(0.25);
        round2(((read_mb_s.max(400.0) / 1024.0) * 0.42 / active_gib).clamp(0.15, 18.0))
    } else {
        0.0
    };
    out.push(TierFitOption {
        mode: "nvme".to_string(),
        fits: nvme_fits,
        vram_need_gib: 0.0,
        ram_need_gib: nvme_ram,
        disk_need_gib: disk_need,
        est_tok_s: eff_nvme_tok,
        recommended_runtime: "llamacpp".to_string(),
        preset: BTreeMap::from([
            ("parallel".to_string(), json!(1)),
            ("no-warmup".to_string(), json!(true)),
            ("ubatch-size".to_string(), json!(256)),
        ]),
        rationale: if rotational {
            "refused by thrash guard: rotational HDD cannot stream LLM weights safely".to_string()
        } else if slow_disk {
            format!("refused by thrash guard: storage read speed {read_mb_s:.0} MB/s < 400 MB/s")
        } else if !disk_ok {
            format!("requires {disk_need:.1} GiB free NVMe disk (usable {usable_disk_gib:.1} GiB)")
        } else if nvme_ram > ram_budget_gib {
            format!("working set {nvme_ram:.1} GiB exceeds {ram_budget_gib:.1} GiB RAM budget")
        } else {
            format!(
                "NVMe streamed ({storage_tier} ~{read_mb_s:.0} MB/s, working-set {nvme_ram:.1} GiB RAM, parallel=1)"
            )
        },
    });

    out
}

/// Vetted reference catalog of CPU-bound, sparse-MoE hybrid, and NVMe-streamable models & engines.
pub fn curated_four_tier_catalog() -> Vec<Value> {
    vec![
        json!({
            "id": "bitnet-b1.58-2b",
            "repo": "microsoft/bitnet-b1.58-2B-4T-gguf",
            "tier_focus": "cpu",
            "engine": "bitnet",
            "weight_gib": 0.6,
            "params_b": 2.4,
            "active_params_b": 2.4,
            "ternary": true,
            "summary": "1.58-bit ternary CPU specialist for ultra-low-RAM triage, drafting, and offline laptops"
        }),
        json!({
            "id": "qwen3-30b-a3b-moe",
            "repo": "unsloth/Qwen3-30B-A3B-GGUF:IQ4_NL",
            "tier_focus": "hybrid",
            "engine": "ik_llamacpp",
            "weight_gib": 16.2,
            "params_b": 30.5,
            "active_params_b": 3.3,
            "experts": [128, 8],
            "summary": "Sparse MoE (3.3B active) ideal for pure CPU RAM or 6-8 GiB VRAM + system RAM hybrid split"
        }),
        json!({
            "id": "qwen3-235b-a22b-moe",
            "repo": "unsloth/Qwen3-235B-A22B-GGUF:Q4_K_M",
            "tier_focus": "nvme",
            "engine": "ktransformers",
            "weight_gib": 132.0,
            "params_b": 235.0,
            "active_params_b": 22.0,
            "experts": [128, 8],
            "summary": "Flagship 235B MoE (22B active) for high-RAM KTransformers hybrid or fast PCIe4/5 NVMe streaming"
        }),
        json!({
            "id": "llama-3.3-70b-nvme",
            "repo": "bartowski/Llama-3.3-70B-Instruct-GGUF:Q4_K_M",
            "tier_focus": "nvme",
            "engine": "airllm",
            "weight_gib": 39.6,
            "params_b": 70.0,
            "active_params_b": 70.0,
            "summary": "Dense 70B reasoning/review model runnable via llama.cpp NVMe mmap or AirLLM shard streaming"
        }),
    ]
}

/// Build a structured 4-tier fleet fit report across local + configured worker nodes.
pub fn build_fleet_fit_report(
    cfg: &Config,
    state_dir: &Path,
    target: Option<&str>,
    weight_override_gib: Option<f64>,
    moe_override: Option<(u32, u32)>,
) -> Value {
    let raw_cfg = load_state_config(state_dir);
    let ms = machine_state(&raw_cfg, state_dir, None);
    let hw = hardware::detect_info().unwrap_or_default();
    let reserves = cfg.reserves();
    let ram_total_gib = hw.ram_total_bytes as f64 / (GIB as f64);
    let ram_budget_gib = (ram_total_gib - reserves.ram.gib(ram_total_gib)).max(2.0);
    let vram_total_gib: f64 = hw
        .gpus
        .iter()
        .map(|g| g.vram_total_mib as f64 / 1024.0)
        .sum();
    let vram_budget_gib = if vram_total_gib > 0.0 {
        (vram_total_gib - reserves.vram.gib(vram_total_gib)).max(0.0)
    } else {
        0.0
    };
    let mut vol = hw.storage.first().cloned().unwrap_or_default();

    let inspect_local_gguf = |src_opt: Option<&str>| -> Option<GgufArchMeta> {
        let src = src_opt?;
        let p = Path::new(src);
        if p.is_file() {
            extract_gguf_arch_meta(p)
        } else {
            None
        }
    };
    if vol.est_read_mb_s <= 0.0 {
        for spec in cfg.models.values() {
            if let Some(src) = spec.source.as_deref() {
                let p = Path::new(src);
                if p.is_file() {
                    if let Some(mb_s) = measure_file_read_mb_s(p, 4 * 1024 * 1024) {
                        vol.est_read_mb_s = mb_s;
                        break;
                    }
                }
            }
        }
    }

    let mut targets: Vec<(String, f64, Option<f64>, bool, GgufArchMeta)> = Vec::new();
    if let Some(t) = target.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(spec) = cfg.models.get(t) {
            let w = weight_override_gib
                .or(spec.size_gib)
                .unwrap_or_else(|| spec.memory_gib.max(4.0));
            let mut arch = inspect_local_gguf(spec.source.as_deref()).unwrap_or_default();
            if let Some((e, u)) = moe_override {
                arch.expert_count = Some(e);
                arch.expert_used_count = Some(u);
            } else if arch.expert_count.is_none() {
                if let (Some(a), Some(tot)) = (spec.active_params_b, spec.params_b) {
                    if a > 0.0 && a < tot {
                        arch.expert_count = Some(64);
                        arch.expert_used_count = Some(((a / tot) * 64.0).round().max(1.0) as u32);
                    }
                }
            }
            targets.push((t.to_string(), w, spec.params_b, false, arch));
        } else {
            let w = weight_override_gib.unwrap_or(16.0);
            let mut arch = inspect_local_gguf(Some(t)).unwrap_or_default();
            if let Some((e, u)) = moe_override {
                arch.expert_count = Some(e);
                arch.expert_used_count = Some(u);
            }
            targets.push((
                t.to_string(),
                w,
                None,
                t.to_ascii_lowercase().contains("bitnet"),
                arch,
            ));
        }
    } else {
        for (name, spec) in &cfg.models {
            let w = spec.size_gib.unwrap_or_else(|| spec.memory_gib.max(2.0));
            let mut arch = inspect_local_gguf(spec.source.as_deref()).unwrap_or_default();
            if arch.expert_count.is_none() {
                if let (Some(a), Some(tot)) = (spec.active_params_b, spec.params_b) {
                    if a > 0.0 && a < tot {
                        arch.expert_count = Some(64);
                        arch.expert_used_count = Some(((a / tot) * 64.0).round().max(1.0) as u32);
                    }
                }
            }
            targets.push((name.clone(), w, spec.params_b, false, arch));
        }
        if targets.is_empty() {
            for item in curated_four_tier_catalog() {
                let id = item["id"].as_str().unwrap_or("model").to_string();
                let w = item["weight_gib"].as_f64().unwrap_or(8.0);
                let pb = item["params_b"].as_f64();
                let tern = item["ternary"].as_bool().unwrap_or(false);
                let mut arch = GgufArchMeta::default();
                if let Some(arr) = item["experts"].as_array() {
                    arch.expert_count = arr.first().and_then(Value::as_u64).map(|x| x as u32);
                    arch.expert_used_count = arr.get(1).and_then(Value::as_u64).map(|x| x as u32);
                }
                targets.push((id, w, pb, tern, arch));
            }
        }
    }

    let mut node_entries = vec![(
        "local".to_string(),
        vram_budget_gib,
        ram_budget_gib,
        ms.usable_disk_gib,
        vol.tier,
        vol.est_read_mb_s.max(100.0),
        hw.cpu_caps.clone(),
        Some(hw.clone()),
    )];
    for node_name in cfg.nodes.keys() {
        let remote_vram: f64 = cfg
            .slots
            .iter()
            .filter(|s| {
                s.node.as_deref() == Some(node_name.as_str()) && !crate::device::explicit_cpu(s)
            })
            .map(|s| s.memory_gib)
            .sum();
        let remote_ram: f64 = cfg
            .slots
            .iter()
            .filter(|s| {
                s.node.as_deref() == Some(node_name.as_str()) && crate::device::explicit_cpu(s)
            })
            .map(|s| s.memory_gib)
            .sum::<f64>()
            .max(16.0);
        node_entries.push((
            node_name.clone(),
            remote_vram,
            remote_ram,
            ms.usable_disk_gib.max(100.0),
            StorageTier::Nvme,
            3000.0,
            CpuCaps {
                avx2: true,
                physical_cores: 8,
                numa_nodes: 1,
                est_ram_bw_gb_s: 44.0,
                ..CpuCaps::default()
            },
            None,
        ));
    }

    let mut matrix = Vec::new();
    for (n_name, n_vram, n_ram, n_disk, n_st, n_mb, n_caps, n_hw) in &node_entries {
        for (m_name, w_gib, pb, tern, arch) in &targets {
            let tiers = plan_four_tier_fits(
                *w_gib,
                1.5,
                *pb,
                *tern,
                arch,
                *n_vram,
                *n_ram,
                *n_disk,
                *n_st,
                *n_mb,
                n_caps,
                n_hw.as_ref(),
            );
            matrix.push(json!({
                "node": n_name,
                "model": m_name,
                "weight_gib": round2(*w_gib),
                "is_moe": arch.is_moe(),
                "storage_tier": n_st.as_str(),
                "storage_read_mb_s": n_mb,
                "vram_budget_gib": round2(*n_vram),
                "ram_budget_gib": round2(*n_ram),
                "usable_disk_gib": round2(*n_disk),
                "tiers": tiers,
            }));
        }
    }

    crate::finder::pooled::append_cluster_sharded_fit_rows(
        cfg,
        &targets,
        &hw,
        ms.usable_disk_gib,
        &mut matrix,
    );

    json!({
        "local_cpu_caps": hw.cpu_caps,
        "local_storage": hw.storage,
        "curated_catalog": curated_four_tier_catalog(),
        "matrix": matrix,
    })
}

/// CLI handler for `llm-find fit [MODEL_OR_REPO] [--weight-gib X] [--moe E:K] [--json]`.
pub fn cmd_fit(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    let mut target: Option<String> = None;
    let mut weight_gib: Option<f64> = None;
    let mut moe: Option<(u32, u32)> = None;
    let mut json_out = false;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--json" => json_out = true,
            "--weight-gib" => {
                i += 1;
                let v = argv
                    .get(i)
                    .ok_or_else(|| FindError::new("--weight-gib requires a number", 2))?;
                weight_gib = Some(
                    v.parse::<f64>()
                        .ok()
                        .filter(|x| x.is_finite() && *x > 0.0)
                        .ok_or_else(|| FindError::new("invalid --weight-gib", 2))?,
                );
            }
            "--moe" => {
                i += 1;
                let v = argv
                    .get(i)
                    .ok_or_else(|| FindError::new("--moe requires TOTAL:USED (e.g. 128:8)", 2))?;
                let (e, u) = v
                    .split_once(':')
                    .ok_or_else(|| FindError::new("--moe format is TOTAL:USED", 2))?;
                let ep: u32 = e
                    .parse()
                    .map_err(|_| FindError::new("bad --moe total", 2))?;
                let up: u32 = u
                    .parse()
                    .map_err(|_| FindError::new("bad --moe active", 2))?;
                moe = Some((ep.max(2), up.clamp(1, ep.max(2))));
            }
            s if s.starts_with('-') => {
                return Err(FindError::new(format!("unknown fit flag '{s}'"), 2));
            }
            pos => target = Some(pos.to_string()),
        }
        i += 1;
    }
    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let report = build_fleet_fit_report(&cfg, state_dir, target.as_deref(), weight_gib, moe);
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
        return Ok(0);
    }
    if let Some(arr) = report["matrix"].as_array() {
        for cell in arr {
            println!(
                "node={} model={} ({} GiB, storage={} @ {:.0} MB/s)",
                cell["node"].as_str().unwrap_or("local"),
                cell["model"].as_str().unwrap_or("?"),
                cell["weight_gib"],
                cell["storage_tier"].as_str().unwrap_or("unknown"),
                cell["storage_read_mb_s"].as_f64().unwrap_or(0.0)
            );
            if let Some(tiers) = cell["tiers"].as_array() {
                for t in tiers {
                    let badge = if t["fits"].as_bool() == Some(true) {
                        "FIT "
                    } else {
                        "SKIP"
                    };
                    println!(
                        "  [{badge}] {:<6} engine={:<13} vram={:>5.1}G ram={:>5.1}G ~{:>5.1} tok/s | {}",
                        t["mode"].as_str().unwrap_or(""),
                        t["recommended_runtime"].as_str().unwrap_or(""),
                        t["vram_need_gib"].as_f64().unwrap_or(0.0),
                        t["ram_need_gib"].as_f64().unwrap_or(0.0),
                        t["est_tok_s"].as_f64().unwrap_or(0.0),
                        t["rationale"].as_str().unwrap_or("")
                    );
                }
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moe_hybrid_generates_kebab_case_cpu_expert_preset_and_nvme_blocks_hdd() {
        let arch = GgufArchMeta {
            arch: Some("qwen3moe".into()),
            block_count: Some(48),
            expert_count: Some(128),
            expert_used_count: Some(8),
            embedding_length: Some(2048),
        };
        let caps = CpuCaps {
            avx2: true,
            avx512f: true,
            physical_cores: 16,
            numa_nodes: 1,
            est_ram_bw_gb_s: 64.0,
            ..CpuCaps::default()
        };
        let fits = plan_four_tier_fits(
            24.0,
            1.5,
            Some(30.0),
            false,
            &arch,
            10.0,
            48.0,
            200.0,
            StorageTier::Nvme,
            3500.0,
            &caps,
            None,
        );
        assert_eq!(fits.len(), 4);
        assert!(
            !fits[0].fits,
            "24 GiB weights should not fit 10 GiB pure GPU"
        );
        assert!(
            fits[1].fits,
            "MoE hybrid should fit 10 GiB VRAM + 48 GiB RAM: {:?}",
            fits[1]
        );
        assert_eq!(
            fits[1].preset["override-tensor"],
            json!(".ffn_.*_exps.=CPU")
        );
        assert!(fits[1].preset["n-cpu-moe"].as_u64().unwrap() > 0);
        assert!(fits[2].fits, "CPU RAM tier should fit 48 GiB RAM");
        assert!(fits[3].fits, "NVMe tier should fit non-rotational NVMe");

        let hdd = plan_four_tier_fits(
            24.0,
            1.5,
            Some(30.0),
            false,
            &arch,
            10.0,
            48.0,
            200.0,
            StorageTier::RotationalHdd,
            140.0,
            &caps,
            None,
        );
        assert!(
            !hdd[3].fits,
            "Rotational HDD must be refused for NVMe streaming"
        );
    }
}
