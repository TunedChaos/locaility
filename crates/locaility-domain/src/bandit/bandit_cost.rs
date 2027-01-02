// crates/locaility-domain/src/bandit/bandit_cost.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Token, swap/run latency, and expected USD cost estimators for Tier 2
//! Thompson-sampling bandit arms.

use super::{ArmPlacement, FeasibleArm};
use crate::bandit_priors::{
    estimate_physics_prior_tok_s, estimate_sharded_prior_tok_s_and_swap, estimate_tier_load_s,
};
use crate::config::{Config, ExecutionMode, ModelSpec};
use crate::hardware::HardwareInfo;
use crate::scorecard::ModelScorecard;
use crate::selector::Tier;

const DEFAULT_TOK_S: f64 = 25.0;
const DEFAULT_TTFT_S: f64 = 0.60;
pub(super) const CLOUD_REF_TOK_S: f64 = 80.0;
pub(super) const CLOUD_REF_TTFT_S: f64 = 0.80;
const EMPTY_LOAD_S_PER_GIB: f64 = 0.60;
const SWAP_EVICT_S_PER_GIB: f64 = 0.85;
pub(super) const CLOUD_REVIEW_COST_RATIO: f64 = 0.30;

pub(super) fn tier_token_estimates(tier: Tier, explicit_input: Option<usize>) -> (i64, i64) {
    let (def_in, def_out) = match tier {
        Tier::Small => (1_024_i64, 256_i64),
        Tier::Medium => (4_096_i64, 768_i64),
        Tier::Large => (12_288_i64, 1_536_i64),
    };
    let in_tok = explicit_input
        .filter(|&n| n > 0)
        .map(|n| n as i64)
        .unwrap_or(def_in);
    (in_tok, def_out)
}

pub(super) fn resolve_arm_mode_and_runtime<'a>(
    cfg: &'a Config,
    arm: &FeasibleArm<'_>,
) -> (ExecutionMode, String, Option<&'a ModelSpec>) {
    let spec = cfg.models.get(arm.model_name);
    let slot_dev = arm.slot.map_or("gpu", |s| s.device.as_str());
    let slot_cfg = arm
        .slot
        .and_then(|sn| cfg.slots.iter().find(|s| s.name == sn.name));
    match spec {
        Some(m) => {
            let mode = crate::device::resolve_arm_mode(m, slot_dev);
            let (rt, _) = crate::runtime::engines::resolve_effective_runtime(cfg, slot_cfg, m);
            (mode, rt, Some(m))
        }
        None => (
            ExecutionMode::parse(slot_dev).unwrap_or(ExecutionMode::Gpu),
            cfg.runtime.clone(),
            None,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn estimate_swap_and_run_s(
    cfg: &Config,
    arm: &FeasibleArm<'_>,
    card: &ModelScorecard,
    output_tokens: i64,
    mode: ExecutionMode,
    runtime: &str,
    spec: Option<&ModelSpec>,
    hw: Option<&HardwareInfo>,
) -> (f64, f64) {
    let slot_cfg = arm
        .slot
        .and_then(|sn| cfg.slots.iter().find(|s| s.name == sn.name));
    let shard_count = slot_cfg
        .filter(|s| s.is_sharded())
        .map(|s| crate::sharding::split::normalize_shard_nodes(&s.shard_nodes).len())
        .unwrap_or(0);
    let non_gpu_mode = !matches!(mode, ExecutionMode::Auto | ExecutionMode::Gpu)
        || runtime != "static"
            && matches!(
                runtime,
                "bitnet" | "ktransformers" | "airllm" | "ik_llamacpp"
            );
    let sharded_prior = (shard_count > 1)
        .then(|| {
            spec.map(|m| {
                estimate_sharded_prior_tok_s_and_swap(
                    m,
                    hw,
                    runtime,
                    shard_count,
                    1_000,
                    false,
                    matches!(arm.placement, ArmPlacement::Swap),
                )
            })
        })
        .flatten();
    let physics = if let Some((st, sttft, _)) = sharded_prior {
        Some((st, sttft))
    } else if non_gpu_mode {
        spec.map(|m| estimate_physics_prior_tok_s(mode, m, hw, runtime))
    } else {
        None
    };

    let tok_s = if card.ewma_tok_s > 0.5 {
        card.ewma_tok_s
    } else {
        arm.history_tok_s
            .filter(|v| v.is_finite() && *v > 0.5)
            .or_else(|| physics.map(|(t, _)| t))
            .unwrap_or(DEFAULT_TOK_S)
    };
    let ttft_s = if card.ewma_latency_ms > 0.0 && card.ewma_tok_s <= 0.5 {
        (card.ewma_latency_ms / 1000.0).min(30.0)
    } else {
        arm.history_ttft_ms
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|ms| (ms / 1000.0).min(15.0))
            .or_else(|| physics.map(|(_, ttft)| ttft))
            .unwrap_or(DEFAULT_TTFT_S)
    };
    let t_run = ((output_tokens.max(1) as f64) / tok_s + ttft_s).max(0.05);

    let gib = arm.mem_gib.clamp(0.5, 256.0);
    let read_mb_s = hw
        .and_then(|h| h.storage.first())
        .map_or(3000.0, |s| s.est_read_mb_s.max(100.0));
    let t_swap = match arm.placement {
        ArmPlacement::WarmIdle | ArmPlacement::NoSlots => 0.0,
        ArmPlacement::WarmBusy => {
            let inflight = arm.slot.map_or(1, |s| s.in_flight.max(1)) as f64;
            let cap = arm.slot.map_or(1, |s| s.max_concurrency.max(1)) as f64;
            ((inflight / cap) * t_run * 0.5).max(0.25)
        }
        ArmPlacement::EmptyIdle => {
            if let Some((_, _, s_swap)) = sharded_prior {
                s_swap
            } else if non_gpu_mode {
                estimate_tier_load_s(
                    mode,
                    false,
                    gib,
                    spec.and_then(|m| m.vram_need_gib),
                    spec.and_then(|m| m.ram_need_gib),
                    read_mb_s,
                )
            } else {
                gib * EMPTY_LOAD_S_PER_GIB
            }
        }
        ArmPlacement::Swap => {
            if let Some((_, _, s_swap)) = sharded_prior {
                s_swap
            } else if let Some(sp) = spec.filter(|sp| {
                crate::runtime::lora_media::is_hot_lora_sibling_on_slot(
                    cfg,
                    sp,
                    arm.slot.and_then(|s| s.model.as_deref()),
                )
            }) {
                crate::runtime::lora_media::hot_lora_swap_s(sp)
            } else if non_gpu_mode {
                estimate_tier_load_s(
                    mode,
                    true,
                    gib,
                    spec.and_then(|m| m.vram_need_gib),
                    spec.and_then(|m| m.ram_need_gib),
                    read_mb_s,
                )
            } else {
                gib * SWAP_EVICT_S_PER_GIB
            }
        }
    };
    (t_swap, t_run)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compute_expected_cost_usd(
    p_success: f64,
    card: &ModelScorecard,
    c_cloud_full: f64,
    c_cloud_review: f64,
    c_kwh: f64,
    t_swap_s: f64,
    t_run_s: f64,
    base_lambda: f64,
    power_w: f64,
    urgency_mult: f64,
) -> f64 {
    let p = if p_success.is_finite() {
        p_success.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let expected_retries = if card.total_runs > 0 && card.ewma_cloud_reviews.is_finite() {
        card.ewma_cloud_reviews.max(0.0)
    } else {
        (1.0 - p).max(0.0)
    };
    let lambda = base_lambda * urgency_mult;
    let cost = (1.0 - p) * c_cloud_full.max(0.0)
        + expected_retries * c_cloud_review.max(0.0)
        + power_w * c_kwh.max(0.0)
        + lambda * (t_swap_s.max(0.0) + t_run_s.max(0.0));
    if cost.is_finite() && cost >= 0.0 {
        cost
    } else {
        c_cloud_full.max(0.0)
    }
}

pub(super) fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}
