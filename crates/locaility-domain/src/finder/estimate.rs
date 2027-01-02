// crates/locaility-domain/src/finder/estimate.rs
//! Memory estimation (weights + KV + overhead + MoE offload) and quiet-hours window helpers.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::finder::GIB;
use crate::planner::{kv_gib, weight_gib, OVERHEAD_FRACTION, OVERHEAD_GIB};

const DEFAULT_PARAMS_B: f64 = 8.0;
const OFFLOAD_RESIDENT_FRACTION: f64 = 0.10;

#[derive(Debug, Clone, Default)]
pub struct ParamsInfo {
    pub total_b: Option<f64>,
    pub active_b: Option<f64>,
    pub moe: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemEstimate {
    pub weights_gib: f64,
    pub kv_gib: f64,
    pub total_gib: f64,
    pub offload_vram_gib: f64,
    pub method: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FitResult {
    pub slot: Option<String>,
    pub role: Option<String>,
    pub fits: String,
}

#[derive(Debug, Clone, Default)]
pub struct SlotBudget {
    pub name: String,
    pub role: String,
    pub memory_gib: Option<f64>,
    pub sharded: bool,
}

impl SlotBudget {
    pub fn single(name: String, role: String, memory_gib: Option<f64>) -> Self {
        Self {
            name,
            role,
            memory_gib,
            sharded: false,
        }
    }

    pub fn sharded_pool(name: String, role: String, memory_gib: Option<f64>) -> Self {
        Self {
            name,
            role,
            memory_gib,
            sharded: true,
        }
    }
}

pub fn bpw_for(label: &str) -> Option<f64> {
    match label.trim().to_ascii_uppercase().as_str() {
        "Q2_K" => Some(2.6),
        "Q3_K_S" => Some(3.5),
        "Q3_K_M" => Some(3.9),
        "Q3_K_L" => Some(4.3),
        "IQ3_XS" => Some(3.3),
        "IQ4_XS" => Some(4.25),
        "Q4_0" => Some(4.5),
        "Q4_K_S" => Some(4.6),
        "Q4_K_M" => Some(4.85),
        "UD-Q4_K_XL" => Some(5.0),
        "Q5_K_S" => Some(5.5),
        "Q5_K_M" => Some(5.7),
        "UD-Q5_K_XL" => Some(5.9),
        "Q6_K" => Some(6.6),
        "Q8_0" => Some(8.5),
        "BF16" | "F16" => Some(16.0),
        "F32" => Some(32.0),
        "FP8" | "INT8" => Some(8.0),
        "INT4" | "AWQ" | "GPTQ" => Some(4.25),
        _ => None,
    }
}

fn parse_b_val(val: Option<&Value>) -> Option<f64> {
    let v = val?;
    if let Some(f) = v.as_f64() {
        return (f > 0.0).then_some(f);
    }
    let s = v.as_str()?.trim().to_ascii_uppercase();
    s.trim_end_matches('B')
        .parse::<f64>()
        .ok()
        .filter(|&f| f > 0.0)
}

fn total_from_meta(meta: &Value) -> Option<f64> {
    if let Some(t) = meta
        .pointer("/gguf/total")
        .and_then(|v| parse_b_val(Some(v)))
    {
        // The Hub reports gguf.total as a raw parameter count (for example 596049920).
        return Some(if t > 1e5 { t / 1e9 } else { t });
    }
    if let Some(count) = meta.pointer("/safetensors/total").and_then(Value::as_f64) {
        if count > 0.0 {
            return Some(count / 1e9);
        }
    }
    None
}

fn parse_mult_from_name(name: &str) -> Option<(f64, bool)> {
    let lower = name.to_ascii_lowercase();
    for tok in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '.') {
        if let Some((left, right)) = tok.split_once('x') {
            let Some(num_str) = right.strip_suffix('b') else {
                continue;
            };
            if let (Ok(c), Ok(sz)) = (left.parse::<f64>(), num_str.parse::<f64>()) {
                if c > 0.0 && sz > 0.0 {
                    return Some((c * sz, true));
                }
            }
        }
    }
    None
}

fn total_from_name(repo_id: &str) -> (Option<f64>, bool) {
    let name = repo_id.rsplit('/').next().unwrap_or(repo_id);
    if let Some((tot, moe)) = parse_mult_from_name(name) {
        return (Some(tot), moe);
    }
    (crate::selector::parse_params_b_from_text(name), false)
}

fn active_from_name(repo_id: &str) -> Option<f64> {
    let name = repo_id
        .rsplit('/')
        .next()
        .unwrap_or(repo_id)
        .to_ascii_lowercase();
    for tok in name.split(|c: char| !c.is_ascii_alphanumeric() && c != '.') {
        if let Some(rest) = tok.strip_prefix('a').and_then(|s| s.strip_suffix('b')) {
            if let Ok(v) = rest.parse::<f64>() {
                if v > 0.0 {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn active_from_config(meta: &Value, total_b: Option<f64>) -> Option<f64> {
    let tot = total_b.filter(|&v| v > 0.0)?;
    let cfg = meta.get("config").filter(|v| v.is_object()).unwrap_or(meta);
    let experts = cfg
        .get("num_experts")
        .or_else(|| cfg.get("n_routed_experts"))
        .and_then(Value::as_f64)?;
    let per_tok = cfg
        .get("num_experts_per_tok")
        .or_else(|| cfg.get("num_experts_selected"))
        .and_then(Value::as_f64)?;
    if experts <= 0.0 || per_tok <= 0.0 {
        return None;
    }
    Some((tot * per_tok / experts * 1.10).min(tot))
}

pub fn parse_params(repo_id: &str, meta: &Value) -> ParamsInfo {
    let mut total_b = total_from_meta(meta);
    let mut moe_hint = false;
    if total_b.is_none() {
        let (t, mh) = total_from_name(repo_id);
        total_b = t;
        moe_hint = mh;
    }
    let active_b = active_from_name(repo_id).or_else(|| active_from_config(meta, total_b));
    let moe = matches!((active_b, total_b), (Some(a), Some(t)) if a < t) || moe_hint;
    ParamsInfo {
        total_b,
        active_b,
        moe,
    }
}

pub fn estimate(
    total_b: Option<f64>,
    bpw: f64,
    context: usize,
    active_b: Option<f64>,
    kv_factor: f64,
    file_bytes: Option<u64>,
) -> Result<MemEstimate, String> {
    let (weights, kv, method) = if let Some(tb) = total_b.filter(|&v| v > 0.0) {
        (
            weight_gib(tb, bpw),
            kv_gib(tb, context, kv_factor),
            "params",
        )
    } else if let Some(fb) = file_bytes.filter(|&v| v > 0) {
        (
            fb as f64 / GIB,
            kv_gib(DEFAULT_PARAMS_B, context, kv_factor),
            "file-size",
        )
    } else {
        return Err("estimate needs total_b or file_bytes".to_string());
    };

    let total_gib = weights * (1.0 + OVERHEAD_FRACTION) + OVERHEAD_GIB + kv;
    let mut offload_vram_gib = total_gib;
    if let (Some(ab), Some(tb)) = (active_b, total_b) {
        if ab < tb {
            let offload_w = weight_gib(ab, bpw) + OFFLOAD_RESIDENT_FRACTION * weights;
            offload_vram_gib = offload_w * (1.0 + OVERHEAD_FRACTION) + OVERHEAD_GIB + kv;
        }
    }
    Ok(MemEstimate {
        weights_gib: weights,
        kv_gib: kv,
        total_gib,
        offload_vram_gib,
        method: method.to_string(),
    })
}

pub fn fit(est: &MemEstimate, slots: &[SlotBudget], ram_free_gib: f64) -> FitResult {
    let total = est.total_gib;
    let fitting_single: Vec<&SlotBudget> = slots
        .iter()
        .filter(|s| !s.sharded && s.memory_gib.is_none_or(|m| m >= total))
        .collect();
    if let Some(best) = fitting_single.into_iter().min_by(|a, b| {
        a.memory_gib
            .unwrap_or(0.0)
            .total_cmp(&b.memory_gib.unwrap_or(0.0))
    }) {
        return FitResult {
            slot: Some(best.name.clone()),
            role: Some(best.role.clone()),
            fits: "slot".to_string(),
        };
    }
    let fitting_sharded: Vec<&SlotBudget> = slots
        .iter()
        .filter(|s| s.sharded && s.memory_gib.is_none_or(|m| m >= total))
        .collect();
    if let Some(best) = fitting_sharded.into_iter().min_by(|a, b| {
        a.memory_gib
            .unwrap_or(0.0)
            .total_cmp(&b.memory_gib.unwrap_or(0.0))
    }) {
        return FitResult {
            slot: Some(best.name.clone()),
            role: Some(best.role.clone()),
            fits: "sharded".to_string(),
        };
    }
    let offload = est.offload_vram_gib;
    if offload > 0.0 && offload < total {
        let offload_slots: Vec<&SlotBudget> = slots
            .iter()
            .filter(|s| !s.sharded && s.memory_gib.is_none_or(|m| m >= offload))
            .collect();
        if !offload_slots.is_empty() && (total - offload) <= ram_free_gib.max(0.0) {
            let best = offload_slots
                .into_iter()
                .min_by(|a, b| {
                    a.memory_gib
                        .unwrap_or(0.0)
                        .total_cmp(&b.memory_gib.unwrap_or(0.0))
                })
                .unwrap();
            return FitResult {
                slot: Some(best.name.clone()),
                role: Some(best.role.clone()),
                fits: "offload".to_string(),
            };
        }
    }
    FitResult {
        slot: None,
        role: None,
        fits: "no".to_string(),
    }
}

pub fn parse_window(spec: &str) -> Option<(u32, u32)> {
    let (lhs, rhs) = spec.trim().split_once('-')?;
    let (h1, m1) = parse_hhmm(lhs)?;
    let (h2, m2) = parse_hhmm(rhs)?;
    Some((h1 * 60 + m1, h2 * 60 + m2))
}

fn parse_hhmm(s: &str) -> Option<(u32, u32)> {
    let (h_s, m_s) = s.trim().split_once(':')?;
    if m_s.len() != 2 || h_s.is_empty() || h_s.len() > 2 {
        return None;
    }
    let h: u32 = h_s.parse().ok()?;
    let m: u32 = m_s.parse().ok()?;
    (h <= 23 && m <= 59).then_some((h, m))
}

pub fn in_window_hm(hour: u32, minute: u32, spec: &str) -> bool {
    let Some((start, end)) = parse_window(spec) else {
        return false;
    };
    let t = hour * 60 + minute;
    if start == end {
        return true;
    }
    if start < end {
        t >= start && t < end
    } else {
        t >= start || t < end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_params_and_estimates_fit() {
        let p1 = parse_params("mistralai/Mixtral-8x7B-v0.1", &Value::Null);
        assert_eq!(p1.total_b, Some(56.0));
        assert!(p1.moe);

        let p2 = parse_params("unsloth/Qwen4-35B-A3B-GGUF", &Value::Null);
        assert_eq!(p2.total_b, Some(35.0));
        assert_eq!(p2.active_b, Some(3.0));
        assert!(p2.moe);

        let est = estimate(Some(35.0), 4.25, 32768, Some(3.0), 0.5, None).unwrap();
        assert!(est.offload_vram_gib < est.total_gib);
        let slots = vec![SlotBudget::single(
            "slot1".into(),
            "general".into(),
            Some(20.4),
        )];
        let fr = fit(&est, &slots, 64.0);
        assert_eq!(fr.fits, "offload");
    }

    #[test]
    fn quiet_hours_handles_wrap_and_all_day() {
        assert!(in_window_hm(3, 0, "02:00-08:00"));
        assert!(!in_window_hm(10, 0, "02:00-08:00"));
        assert!(in_window_hm(23, 30, "22:00-06:00"));
        assert!(in_window_hm(12, 0, "00:00-00:00"));
        assert!(!in_window_hm(3, 0, "invalid"));
    }
}
