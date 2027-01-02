// crates/locaility-server/src/bench/speed_parse.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Parsers for `llama-bench` JSON (`-o json`) and Markdown (`-o md`) output,
//! architecture classification, and generic GPU class detection (issue #85).

use serde_json::{json, Map, Value};

use crate::bench::speed_raw::{llama_bench_argv, RawSettings, ResolvedGguf, RAW_MODE};
use crate::bench::speed_store::SpeedBenchRow;
use crate::finder::hf::find_quant_label;

/// Parsed raw throughput metrics from `llama-bench -o json`.
#[derive(Debug, Clone, PartialEq)]
pub struct RawMetrics {
    pub pp_tok_s: f64,
    pub tg_tok_s: f64,
    pub tg_stddev: Option<f64>,
    pub backend: Option<String>,
    pub backend_build: Option<String>,
    pub quant: Option<String>,
    pub arch: String,
    pub active_params_b: Option<f64>,
    pub model_size: Option<i64>,
    pub model_n_params: Option<u64>,
    pub gpu_class: Option<String>,
    pub gpu_memory_gib: Option<f64>,
    pub raw_payload: Value,
}

/// One parsed row from `llama-bench -o md`.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedMdRow {
    pub model: String,
    pub size_str: String,
    pub params_str: String,
    pub backend: String,
    pub ngl: i64,
    pub test: String,
    pub tok_s: f64,
    pub stddev: Option<f64>,
}

/// Parse `llama-bench -o json` output into `RawMetrics`.
pub fn parse_llama_bench_json(text: &str) -> Result<RawMetrics, String> {
    let parsed: Value =
        serde_json::from_str(text.trim()).map_err(|e| format!("invalid llama-bench JSON: {e}"))?;
    let rows = parsed
        .as_array()
        .ok_or_else(|| "llama-bench JSON must be an array of test objects".to_string())?;
    if rows.is_empty() {
        return Err("llama-bench JSON array is empty".to_string());
    }

    let mut pp_tok_s: Option<f64> = None;
    let mut tg_tok_s: Option<f64> = None;
    let mut tg_stddev: Option<f64> = None;
    let mut backend: Option<String> = None;
    let mut backend_build: Option<String> = None;
    let mut model_type = String::new();
    let mut model_filename = String::new();
    let mut model_size: Option<i64> = None;
    let mut model_n_params: Option<u64> = None;
    let mut gpu_info = String::new();

    for row in rows {
        let n_prompt = row.get("n_prompt").and_then(Value::as_u64).unwrap_or(0);
        let n_gen = row.get("n_gen").and_then(Value::as_u64).unwrap_or(0);
        let avg_ts = row.get("avg_ts").and_then(Value::as_f64);
        let stddev_ts = row.get("stddev_ts").and_then(Value::as_f64);
        if n_prompt > 0 && n_gen == 0 {
            pp_tok_s = avg_ts;
        } else if n_gen > 0 && n_prompt == 0 {
            tg_tok_s = avg_ts;
            tg_stddev = stddev_ts;
        }
        if backend.is_none() {
            backend = row
                .get("backends")
                .or_else(|| row.get("backend"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if backend_build.is_none() {
            if let Some(n) = row.get("build_number").and_then(Value::as_u64) {
                backend_build = Some(n.to_string());
            } else if let Some(s) = row.get("build_commit").and_then(Value::as_str) {
                if !s.trim().is_empty() {
                    backend_build = Some(s.trim().to_string());
                }
            }
        }
        if model_type.is_empty() {
            model_type = row
                .get("model_type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
        if model_filename.is_empty() {
            model_filename = row
                .get("model_filename")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
        if model_size.is_none() {
            model_size = row.get("model_size").and_then(Value::as_i64);
        }
        if model_n_params.is_none() {
            model_n_params = row.get("model_n_params").and_then(Value::as_u64);
        }
        if gpu_info.is_empty() {
            gpu_info = row
                .get("gpu_info")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
    }

    let pp =
        pp_tok_s.ok_or_else(|| "llama-bench JSON missing pp row (n_prompt > 0)".to_string())?;
    let tg = tg_tok_s.ok_or_else(|| "llama-bench JSON missing tg row (n_gen > 0)".to_string())?;
    let quant = find_quant_label(&model_type)
        .or_else(|| find_quant_label(&model_filename))
        .filter(|s| !s.is_empty());
    let arch = infer_arch(&model_filename, &model_type);
    let active_params_b =
        extract_active_params_b(&model_filename).or_else(|| extract_active_params_b(&model_type));
    let (gpu_class, gpu_memory_gib) = generic_hardware_from_gpu_info(&gpu_info);

    Ok(RawMetrics {
        pp_tok_s: pp,
        tg_tok_s: tg,
        tg_stddev,
        backend,
        backend_build,
        quant,
        arch,
        active_params_b,
        model_size,
        model_n_params,
        gpu_class,
        gpu_memory_gib,
        raw_payload: parsed,
    })
}

/// Parse `llama-bench -o md` table output into `ParsedMdRow` entries.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_llama_bench_markdown(text: &str) -> Result<Vec<ParsedMdRow>, String> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        let cols: Vec<&str> = trimmed
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect();
        if cols.len() < 7 {
            continue;
        }
        if cols[0].eq_ignore_ascii_case("model")
            || cols[0].chars().all(|c| c == '-' || c == ':' || c == ' ')
        {
            continue;
        }
        let ngl: i64 = cols[4].parse().unwrap_or(0);
        let (tok_s, stddev) = parse_md_tok_s(cols[6])?;
        rows.push(ParsedMdRow {
            model: cols[0].to_string(),
            size_str: cols[1].to_string(),
            params_str: cols[2].to_string(),
            backend: cols[3].to_string(),
            ngl,
            test: cols[5].to_string(),
            tok_s,
            stddev,
        });
    }
    if rows.is_empty() {
        return Err("no data rows found in llama-bench markdown output".to_string());
    }
    Ok(rows)
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_md_tok_s(cell: &str) -> Result<(f64, Option<f64>), String> {
    let parts: Vec<&str> = if cell.contains('\u{00b1}') {
        cell.split('\u{00b1}').collect()
    } else if cell.contains("+/-") {
        cell.split("+/-").collect()
    } else {
        vec![cell]
    };
    let clean = |s: &str| s.trim().replace(',', "");
    let avg = clean(parts[0])
        .parse::<f64>()
        .map_err(|e| format!("invalid tok/s value '{}': {e}", parts[0].trim()))?;
    let std = parts.get(1).and_then(|s| clean(s).parse::<f64>().ok());
    Ok((avg, std))
}

/// Infer `"moe"` vs `"dense"` from model name and llama-bench `model_type`.
pub fn infer_arch(model_name: &str, model_type: &str) -> String {
    let combined = format!("{model_name} {model_type}").to_ascii_lowercase();
    if combined.contains("moe") || extract_active_params_b(&combined).is_some() {
        "moe".to_string()
    } else {
        "dense".to_string()
    }
}

/// Extract active parameter count in billions from tags like `35B-A3B` or
/// `A3.5B`. Returns `None` when no well-formed tag is present.
pub fn extract_active_params_b(text: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for i in 0..bytes.len() {
        let prev_ok =
            i == 0 || matches!(bytes[i - 1], b'-' | b'_' | b' ' | b'.' | b'/' | b'(' | b')');
        if !prev_ok || bytes[i] != b'a' {
            continue;
        }
        let num_start = i + 1;
        let mut j = num_start;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
            j += 1;
        }
        if j <= num_start || j >= bytes.len() || bytes[j] != b'b' {
            continue;
        }
        let next_ok =
            j + 1 == bytes.len() || matches!(bytes[j + 1], b'-' | b'_' | b' ' | b'.' | b'/' | b')');
        if !next_ok {
            continue;
        }
        let num = &lower[num_start..j];
        if num.starts_with('.') || num.ends_with('.') {
            continue;
        }
        if let Ok(v) = num.parse::<f64>() {
            if v.is_finite() && v > 0.0 {
                return Some(v);
            }
        }
    }
    None
}

/// Best-effort generic local GPU class and VRAM GiB from hardware detection
/// (never includes hostnames).
pub fn local_hardware_summary() -> (Option<String>, Option<f64>) {
    let Ok(info) = crate::hardware::detect_info() else {
        return (None, None);
    };
    let Some(gpu) = info.gpus.iter().max_by_key(|g| g.vram_total_mib) else {
        return (None, None);
    };
    let (class, _) = generic_hardware_from_gpu_info(&gpu.name);
    let class = class.or_else(|| match gpu.vendor.as_str() {
        "nvidia" => Some("CUDA".to_string()),
        "apple" => Some("Apple".to_string()),
        "amd" => Some("AMD".to_string()),
        _ => None,
    });
    let gib = (gpu.vram_total_mib > 0).then(|| {
        let raw = gpu.vram_total_mib as f64 / 1024.0;
        (raw * 10.0).round() / 10.0
    });
    (class, gib)
}

/// Map `llama-bench` `gpu_info` to a generic GPU class (never a hostname).
pub fn generic_hardware_from_gpu_info(gpu_info: &str) -> (Option<String>, Option<f64>) {
    let lower = gpu_info.to_ascii_lowercase();
    let class = if lower.contains("navi3") || lower.contains("7900") || lower.contains("rdna3") {
        Some("RDNA3".to_string())
    } else if lower.contains("navi4") || lower.contains("9070") || lower.contains("rdna4") {
        Some("RDNA4".to_string())
    } else if lower.contains("navi2") || lower.contains("6800") || lower.contains("6900") {
        Some("RDNA2".to_string())
    } else if lower.contains("nvidia")
        || lower.contains("rtx")
        || lower.contains("gtx")
        || lower.contains("cuda")
    {
        Some("CUDA".to_string())
    } else if lower.contains("apple") || lower.contains("metal") {
        Some("Apple".to_string())
    } else if lower.contains("vulkan") || lower.contains("radv") {
        Some("Vulkan".to_string())
    } else {
        None
    };
    (class, None)
}

/// Build a `SpeedBenchRow` ready for insertion into `speed_benchmarks`.
#[allow(clippy::too_many_arguments)]
pub fn build_speed_row(
    model: &str,
    measured_at: &str,
    resolved: &ResolvedGguf,
    metrics: &RawMetrics,
    ctx: Option<i64>,
    profile: Option<String>,
    settings: &RawSettings,
    local_gpu_class: Option<String>,
    gpu_memory_gib: Option<f64>,
) -> SpeedBenchRow {
    let mut settings_map = Map::new();
    settings_map.insert("ngl".to_string(), json!(settings.ngl));
    settings_map.insert("device".to_string(), json!(settings.device));
    settings_map.insert("threads".to_string(), json!(settings.threads));
    settings_map.insert("pp".to_string(), json!(settings.pp));
    settings_map.insert("tg".to_string(), json!(settings.tg));
    settings_map.insert("repeats".to_string(), json!(settings.repeats));
    if !settings.override_tensor.is_empty() {
        settings_map.insert(
            "override-tensor".to_string(),
            json!(settings.override_tensor),
        );
    }
    for (k, v) in [
        ("flash-attn", settings.flash_attn.as_deref()),
        ("cache-type-k", settings.cache_type_k.as_deref()),
        ("cache-type-v", settings.cache_type_v.as_deref()),
        ("load-mode", settings.load_mode.as_deref()),
        ("lazy-mode", settings.lazy_mode.as_deref()),
    ] {
        if let Some(val) = v.map(str::trim).filter(|s| !s.is_empty()) {
            settings_map.insert(k.to_string(), json!(val));
        }
    }
    if let Some(n) = settings.n_cpu_moe {
        settings_map.insert("n-cpu-moe".to_string(), json!(n));
    }
    let settings_json = Value::Object(settings_map);
    let details = json!({
        "settings": settings_json,
        "raw_flags": llama_bench_argv(&resolved.path, settings),
        "raw_metrics": {
            "model_n_params": metrics.model_n_params,
            "model_size": metrics.model_size,
        },
    });
    SpeedBenchRow {
        id: None,
        measured_at: measured_at.to_string(),
        mode: RAW_MODE.to_string(),
        model: model.to_string(),
        hf_repo: resolved.hf_repo.clone(),
        quant: resolved.quant.clone().or_else(|| metrics.quant.clone()),
        file_bytes: Some(resolved.file_bytes),
        arch: Some(metrics.arch.clone()),
        active_params_b: metrics.active_params_b,
        ctx,
        backend: metrics.backend.clone(),
        device: settings.device.clone(),
        backend_build: metrics.backend_build.clone(),
        profile,
        gpu_class: metrics.gpu_class.clone().or(local_gpu_class),
        gpu_memory_gib: gpu_memory_gib.or(metrics.gpu_memory_gib),
        pp_tok_s: Some(metrics.pp_tok_s),
        tg_tok_s: Some(metrics.tg_tok_s),
        tg_stddev: metrics.tg_stddev,
        ttft_ms: None,
        repeats: i64::from(settings.repeats),
        details,
    }
}
