// crates/locaility-server/src/bench/calibrate_fleet.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-node x 4-tier (`gpu`, `hybrid`, `cpu`, `nvme`) fleet calibration
//! matrix builder and `locaility-benchmarks` community export formatter.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::{Config, ExecutionMode};
use crate::finder::actions::{load_state_config, machine_state};
use crate::finder::fit_tiers::plan_four_tier_fits;
use crate::finder::gguf_header::GgufArchMeta;
use crate::hardware::{self, GIB};
use crate::hardware_storage::{CpuCaps, StorageTier};
use crate::runtime;
use crate::scorecard::fingerprint::{compute_arm_fingerprint, local_hardware_fingerprint};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetCalibrateCell {
    pub node: String,
    pub model: String,
    pub mode: String,
    pub runtime: String,
    pub arm_fingerprint: String,
    pub fits: bool,
    pub installed: bool,
    pub vram_need_gib: f64,
    pub ram_need_gib: f64,
    pub est_tok_s: f64,
    pub community_metadata: Value,
    pub skip_reason: Option<String>,
}

pub fn parse_modes_csv(raw: &str) -> Result<Vec<ExecutionMode>, String> {
    let mut out = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let mode = ExecutionMode::parse(part)
            .filter(|m| *m != ExecutionMode::Auto)
            .ok_or_else(|| {
                format!("invalid calibration mode '{part}' (use gpu, hybrid, cpu, or nvme)")
            })?;
        if !out.contains(&mode) {
            out.push(mode);
        }
    }
    if out.is_empty() {
        return Err("--modes requires at least one mode (gpu,hybrid,cpu,nvme)".to_string());
    }
    Ok(out)
}

pub fn build_calibration_matrix(
    cfg: &Config,
    state_dir: &Path,
    requested_nodes: &[String],
    requested_models: &[String],
    requested_modes: &[ExecutionMode],
) -> Vec<FleetCalibrateCell> {
    let raw_cfg = load_state_config(state_dir);
    let ms = machine_state(&raw_cfg, state_dir, None);
    let hw = hardware::detect_info().unwrap_or_default();
    let reserves = cfg.reserves();
    let ram_tot = (hw.ram_total_bytes as f64 / (GIB as f64)).max(8.0);
    let local_ram = (ram_tot - reserves.ram.gib(ram_tot)).max(2.0);
    let vram_tot: f64 = hw
        .gpus
        .iter()
        .map(|g| g.vram_total_mib as f64 / 1024.0)
        .sum();
    let local_vram = if vram_tot > 0.0 {
        (vram_tot - reserves.vram.gib(vram_tot)).max(0.0)
    } else {
        cfg.slots
            .iter()
            .filter(|s| {
                s.node.as_deref().unwrap_or("local") == "local" && !crate::device::explicit_cpu(s)
            })
            .map(|s| s.memory_gib)
            .fold(0.0_f64, f64::max)
    };
    let vol = hw.storage.first().cloned().unwrap_or_default();
    let local_base_fp = local_hardware_fingerprint(cfg, &[]);

    let nodes: Vec<String> = if requested_nodes.is_empty()
        || requested_nodes
            .iter()
            .any(|n| n.eq_ignore_ascii_case("all"))
    {
        let mut all = vec!["local".to_string()];
        for k in cfg.nodes.keys() {
            all.push(k.clone());
        }
        all
    } else {
        requested_nodes.to_vec()
    };

    let models: Vec<String> = if requested_models.is_empty() {
        cfg.models.keys().cloned().collect()
    } else {
        requested_models.to_vec()
    };

    let modes: Vec<ExecutionMode> = if requested_modes.is_empty() {
        vec![
            ExecutionMode::Gpu,
            ExecutionMode::Hybrid,
            ExecutionMode::Cpu,
            ExecutionMode::Nvme,
        ]
    } else {
        requested_modes.to_vec()
    };

    let mut out = Vec::new();
    for node in &nodes {
        let is_local = node == "local";
        if !is_local && !cfg.nodes.contains_key(node) {
            for m in &models {
                for mode in &modes {
                    out.push(FleetCalibrateCell {
                        node: node.clone(),
                        model: m.clone(),
                        mode: mode.as_str().to_string(),
                        runtime: cfg.runtime.clone(),
                        arm_fingerprint: "fp_unknown".to_string(),
                        fits: false,
                        installed: false,
                        vram_need_gib: 0.0,
                        ram_need_gib: 0.0,
                        est_tok_s: 0.0,
                        community_metadata: community_tier_metadata(
                            *mode,
                            &cfg.runtime,
                            0.0,
                            StorageTier::Unknown,
                            0.0,
                        ),
                        skip_reason: Some(format!("node '{node}' is not configured")),
                    });
                }
            }
            continue;
        }
        let (n_vram, n_ram, n_disk, n_tier, n_mb, n_caps, base_fp) = if is_local {
            (
                local_vram,
                local_ram,
                ms.usable_disk_gib.max(20.0),
                vol.tier,
                vol.est_read_mb_s.max(350.0),
                hw.cpu_caps.clone(),
                local_base_fp.clone(),
            )
        } else {
            let rv: f64 = cfg
                .slots
                .iter()
                .filter(|s| {
                    s.node.as_deref() == Some(node.as_str()) && !crate::device::explicit_cpu(s)
                })
                .map(|s| s.memory_gib)
                .sum();
            let rr: f64 = cfg
                .slots
                .iter()
                .filter(|s| {
                    s.node.as_deref() == Some(node.as_str()) && crate::device::explicit_cpu(s)
                })
                .map(|s| s.memory_gib)
                .sum::<f64>()
                .max(16.0);
            (
                rv,
                rr,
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
                format!("fp_remote_{node}"),
            )
        };

        for mname in &models {
            let Some(spec) = cfg.models.get(mname) else {
                for mode in &modes {
                    out.push(FleetCalibrateCell {
                        node: node.clone(),
                        model: mname.clone(),
                        mode: mode.as_str().to_string(),
                        runtime: cfg.runtime.clone(),
                        arm_fingerprint: base_fp.clone(),
                        fits: false,
                        installed: false,
                        vram_need_gib: 0.0,
                        ram_need_gib: 0.0,
                        est_tok_s: 0.0,
                        community_metadata: community_tier_metadata(
                            *mode,
                            &cfg.runtime,
                            n_vram,
                            n_tier,
                            n_mb,
                        ),
                        skip_reason: Some(format!("model '{mname}' not in config.json")),
                    });
                }
                continue;
            };
            let installed =
                cfg.runtime == "static" || spec.url.is_some() || runtime::is_downloaded(spec);
            let w_gib = spec.size_gib.unwrap_or(if spec.memory_gib > 0.0 {
                spec.memory_gib * 0.88
            } else {
                4.0
            });
            let mut arch = GgufArchMeta::default();
            if let (Some(a), Some(tot)) = (spec.active_params_b, spec.params_b) {
                if a > 0.0 && a < tot {
                    arch.expert_count = Some(64);
                    arch.expert_used_count = Some(((a / tot) * 64.0).round().max(1.0) as u32);
                }
            }
            let tier_plans = plan_four_tier_fits(
                w_gib,
                1.2,
                spec.params_b,
                false,
                &arch,
                n_vram,
                n_ram,
                n_disk,
                n_tier,
                n_mb,
                &n_caps,
                is_local.then_some(&hw),
            );
            for mode in &modes {
                let opt = tier_plans.iter().find(|p| p.mode == mode.as_str()).cloned();
                let (eff_rt, _) =
                    crate::runtime::engines::resolve_effective_runtime(cfg, None, spec);
                let chosen_rt = if spec.runtime.is_some() {
                    eff_rt
                } else {
                    opt.as_ref()
                        .map(|o| o.recommended_runtime.clone())
                        .unwrap_or(eff_rt)
                };
                let arm_fp = compute_arm_fingerprint(&base_fp, *mode, &chosen_rt, &cfg.runtime);
                let comm_meta = community_tier_metadata(*mode, &chosen_rt, n_vram, n_tier, n_mb);
                match opt {
                    Some(o) if o.fits => out.push(FleetCalibrateCell {
                        node: node.clone(),
                        model: mname.clone(),
                        mode: mode.as_str().to_string(),
                        runtime: chosen_rt,
                        arm_fingerprint: arm_fp,
                        fits: true,
                        installed,
                        vram_need_gib: o.vram_need_gib,
                        ram_need_gib: o.ram_need_gib,
                        est_tok_s: o.est_tok_s,
                        community_metadata: comm_meta,
                        skip_reason: (!installed).then(|| {
                            "weights not downloaded yet (confirm download first)".to_string()
                        }),
                    }),
                    Some(o) => out.push(FleetCalibrateCell {
                        node: node.clone(),
                        model: mname.clone(),
                        mode: mode.as_str().to_string(),
                        runtime: chosen_rt,
                        arm_fingerprint: arm_fp,
                        fits: false,
                        installed,
                        vram_need_gib: o.vram_need_gib,
                        ram_need_gib: o.ram_need_gib,
                        est_tok_s: 0.0,
                        community_metadata: comm_meta,
                        skip_reason: Some(o.rationale),
                    }),
                    None => {}
                }
            }
        }
    }
    out
}

/// Hardware bracket token matching `locaility-benchmarks` `benchmark-run.v1.schema.json`.
pub fn benchmark_bracket_for_mode(mode: ExecutionMode, vram_gib: f64) -> &'static str {
    match mode {
        ExecutionMode::Hybrid => "gpu-ram-hybrid",
        ExecutionMode::Nvme => "nvme-offload",
        ExecutionMode::Cpu => "cpu-only",
        ExecutionMode::Auto | ExecutionMode::Gpu => {
            if vram_gib >= 40.0 {
                "gpu-48g+"
            } else if vram_gib >= 20.0 {
                "gpu-24g"
            } else if vram_gib >= 14.0 {
                "gpu-16g"
            } else if vram_gib >= 10.0 {
                "gpu-12g"
            } else if vram_gib >= 6.0 {
                "gpu-8g"
            } else {
                "cpu-only"
            }
        }
    }
}

/// Build numbers-only metadata fields matching `locaility-benchmarks` v1 for export.
pub fn community_tier_metadata(
    mode: ExecutionMode,
    runtime: &str,
    vram_gib: f64,
    storage_tier: StorageTier,
    storage_read_mb_s: f64,
) -> Value {
    json!({
        "hardware_bracket": benchmark_bracket_for_mode(mode, vram_gib),
        "runtime": runtime,
        "execution_mode": mode.as_str(),
        "storage_tier": storage_tier.bench_token(),
        "storage_read_mb_s": (storage_read_mb_s * 10.0).round() / 10.0,
    })
}

/// Validate and normalize `--nodes` target names (`"all"` expands to `"local"`
/// plus every configured remote worker). Empty slice returns an empty Vec so
/// default single-node model affinity routing is preserved.
pub fn resolve_calibration_target_nodes(
    cfg: &Config,
    requested_nodes: &[String],
) -> Result<Vec<String>, String> {
    if requested_nodes.is_empty() {
        return Ok(Vec::new());
    }
    if requested_nodes
        .iter()
        .any(|n| n.eq_ignore_ascii_case("all"))
    {
        let mut all = vec!["local".to_string()];
        for k in cfg.nodes.keys() {
            if k != "local" && !all.contains(k) {
                all.push(k.clone());
            }
        }
        return Ok(all);
    }
    let mut out = Vec::new();
    for raw in requested_nodes {
        let name = raw.trim();
        if name.is_empty() {
            continue;
        }
        if name != "local" && !cfg.nodes.contains_key(name) {
            return Err(format!("node '{name}' is not configured in config.json"));
        }
        if !out.iter().any(|x| x == name) {
            out.push(name.to_string());
        }
    }
    Ok(out)
}

/// True when `spec` fits at least one slot belonging to `node`.
pub fn model_fits_target_node(
    cfg: &Config,
    node: &str,
    spec: &crate::config::ModelSpec,
    fallback_budget_gib: f64,
) -> bool {
    if spec.bypasses_mem_cap(&cfg.runtime)
        || matches!(
            spec.effective_execution_mode(),
            ExecutionMode::Hybrid | ExecutionMode::Cpu | ExecutionMode::Nvme
        )
    {
        return true;
    }
    let sz = spec.size_gib.unwrap_or(0.0);
    let need = if spec.memory_gib > 0.0 {
        spec.memory_gib
    } else if sz > 0.0 {
        sz
    } else {
        0.0
    };
    if need <= 0.0 {
        return true;
    }
    let node_slots: Vec<_> = cfg
        .slots
        .iter()
        .filter(|s| s.node.as_deref().unwrap_or("local") == node)
        .collect();
    if node_slots.is_empty() {
        return fallback_budget_gib <= 0.0 || need <= fallback_budget_gib;
    }
    node_slots
        .iter()
        .any(|s| s.memory_gib <= 0.0 || need <= s.memory_gib)
}

fn node_allows_and_fits_model(
    cfg: &Config,
    node: &str,
    model_name: &str,
    spec: &crate::config::ModelSpec,
    fallback_budget_gib: f64,
) -> bool {
    if node != "local" {
        if let Some(ncfg) = cfg.nodes.get(node) {
            if !ncfg.models.is_empty() && !ncfg.models.iter().any(|m| m == model_name) {
                return false;
            }
        }
    }
    model_fits_target_node(cfg, node, spec, fallback_budget_gib)
}

/// One `(model_id, target_node, strict_pin)` calibration probe target.
pub type CalibrationWorkPair = (String, String, bool);

/// Select calibrated model names and `(model, target_node, strict_pin)` work pairs,
/// applying the `1 + max_challengers` cap per target node when `--nodes` is set.
pub fn select_node_calibration_plan(
    cfg: &Config,
    role: &str,
    explicit_models: &[String],
    explicit_nodes: &[String],
    max_challengers: usize,
    fallback_budget_gib: f64,
) -> Result<(Vec<String>, Vec<CalibrationWorkPair>), String> {
    if explicit_nodes.is_empty() {
        let selected = crate::bench::calibrate::pick_calibration_models(
            cfg,
            role,
            explicit_models,
            max_challengers,
            fallback_budget_gib,
        )?;
        let pairs = selected
            .iter()
            .map(|m| {
                (
                    m.clone(),
                    crate::bench::energy_window::resolve_target_node(cfg, m),
                    false,
                )
            })
            .collect();
        return Ok((selected, pairs));
    }

    for m in explicit_models {
        if !cfg.models.contains_key(m) {
            return Err(format!("model '{m}' is not configured in config.json"));
        }
    }

    let tier = crate::bench::calibrate::role_to_tier(role);
    let max_total = 1 + max_challengers.clamp(1, 3);
    let mut selected = Vec::new();
    let mut pairs = Vec::new();

    for node in explicit_nodes {
        let node_models: Vec<String> = if !explicit_models.is_empty() {
            explicit_models
                .iter()
                .filter(|m| {
                    cfg.models.get(*m).is_some_and(|spec| {
                        node_allows_and_fits_model(cfg, node, m, spec, fallback_budget_gib)
                    })
                })
                .cloned()
                .collect()
        } else {
            let mut eligible: Vec<(bool, bool, String)> = Vec::new();
            for (name, spec) in &cfg.models {
                if !crate::bench::calibrate::model_eligible_for_bench_role(role, name, spec) {
                    continue;
                }
                if !node_allows_and_fits_model(cfg, node, name, spec, fallback_budget_gib) {
                    continue;
                }
                if node == "local"
                    && cfg.runtime != "static"
                    && spec.url.is_none()
                    && !runtime::is_downloaded(spec)
                {
                    continue;
                }
                let is_default = cfg.default_model.as_deref() == Some(name.as_str());
                let role_match =
                    crate::bench::calibrate::model_matches_role(name, spec, role, tier);
                eligible.push((is_default, role_match, name.clone()));
            }
            eligible.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            eligible
                .into_iter()
                .take(max_total)
                .map(|(_, _, n)| n)
                .collect()
        };

        for m in node_models {
            if !selected.contains(&m) {
                selected.push(m.clone());
            }
            pairs.push((m, node.clone(), true));
        }
    }

    if !explicit_models.is_empty() && pairs.is_empty() {
        return Err(format!(
            "requested model(s) [{}] do not fit or are not allowed on target node(s) [{}]",
            explicit_models.join(", "),
            explicit_nodes.join(", ")
        ));
    }

    Ok((selected, pairs))
}

/// Resolve `node -> hardware_fingerprint` map using `GET /admin/nodes` for
/// live remote workers, falling back to deterministic slot fingerprints.
pub async fn fetch_node_fingerprints(
    gateway_url: &str,
    admin_hdrs: &[(&str, String)],
    cfg: &Config,
    local_fp: &str,
) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    out.insert("local".to_string(), local_fp.to_string());
    let url = format!("{}/admin/nodes", gateway_url.trim_end_matches('/'));
    if let Ok((200..=299, body)) = crate::http_client::get_json(&url, admin_hdrs, 5.0).await {
        let arr = body
            .get("nodes")
            .and_then(Value::as_array)
            .or_else(|| body.as_array());
        if let Some(items) = arr {
            for item in items {
                let Some(name) = item.get("name").and_then(Value::as_str).map(str::trim) else {
                    continue;
                };
                if let Some(fp) = item
                    .get("hardware_fingerprint")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.insert(name.to_string(), fp.to_string());
                }
            }
        }
    }
    for name in cfg.nodes.keys() {
        out.entry(name.clone()).or_insert_with(|| {
            let remote_slots: Vec<crate::selector::SlotSnapshot> = cfg
                .slots
                .iter()
                .filter(|s| s.node.as_deref() == Some(name.as_str()))
                .map(|s| crate::selector::SlotSnapshot {
                    name: s.name.clone(),
                    memory_gib: s.memory_gib,
                    device: s.device.clone().unwrap_or_else(|| "gpu".to_string()),
                    node: name.clone(),
                    ..crate::selector::SlotSnapshot::default()
                })
                .collect();
            let refs: Vec<&_> = remote_slots.iter().collect();
            crate::scorecard::fingerprint::compute_hardware_fingerprint(&cfg.runtime, None, &refs)
        });
    }
    out
}

/// Query uninstalled hardware-eligible leaderboard challengers for `role`.
pub async fn collect_uninstalled_suggestions(
    role: &str,
    max_challengers: usize,
    seed_priors: bool,
    state_dir: &Path,
) -> Vec<crate::bench::calibrate::UninstalledSuggestion> {
    let ch_opts = crate::finder::challengers::ChallengerOpts {
        role: Some(role.to_string()),
        source: "leaderboard".to_string(),
        node: None,
        limit: max_challengers,
        max_gb: None,
        seed_priors,
    };
    let Ok(rep) = crate::finder::challengers::discover_challengers(&ch_opts, state_dir).await
    else {
        return Vec::new();
    };
    rep.roles
        .into_iter()
        .flat_map(|r| r.candidates)
        .filter(|c| c.fits_memory && c.fits_disk && !c.already_installed)
        .take(max_challengers)
        .map(|c| crate::bench::calibrate::UninstalledSuggestion {
            name: c.name,
            source: c.source,
            hf_repo: c.hf_repo,
            download_gib: c.download_gib,
            est_memory_gib: c.est_memory_gib,
            requires_user_confirmation: true,
            dry_run_command: c.dry_run_command,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_multi_node_four_tier_matrix_and_isolates_arm_fingerprints() {
        let _env = crate::kit::test_env::lock_env();
        let dir = crate::kit::test_env::unique_temp_dir("locaility-cal-fleet");
        let cfg = Config::from_value(&json!({
            "runtime": "static",
            "nodes": {
                "worker-1": {"url": "https://worker1.example.test:18765"}
            },
            "slots": [
                {"name": "gpu0", "node": "local", "memory_gib": 16.0, "device": "gpu"},
                {"name": "w-gpu", "node": "worker-1", "memory_gib": 8.0, "device": "gpu"}
            ],
            "models": {
                "moe-30b": {
                    "source": "unsloth/Qwen3-30B-A3B-GGUF:Q4_K_M",
                    "memory_gib": 18.0,
                    "size_gib": 16.0,
                    "params_b": 30.0,
                    "active_params_b": 3.0
                }
            }
        }))
        .unwrap();
        let modes = parse_modes_csv("gpu,hybrid,cpu,nvme").unwrap();
        let cells = build_calibration_matrix(&cfg, &dir, &["all".into()], &[], &modes);
        assert_eq!(cells.len(), 8, "2 nodes x 1 model x 4 modes = 8 cells");
        let local_fps: std::collections::BTreeSet<_> = cells
            .iter()
            .filter(|c| c.node == "local")
            .map(|c| c.arm_fingerprint.clone())
            .collect();
        assert_eq!(
            local_fps.len(),
            4,
            "each execution mode must get a distinct arm fingerprint"
        );
        assert_eq!(
            benchmark_bracket_for_mode(ExecutionMode::Hybrid, 16.0),
            "gpu-ram-hybrid"
        );
        assert_eq!(
            benchmark_bracket_for_mode(ExecutionMode::Nvme, 16.0),
            "nvme-offload"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
