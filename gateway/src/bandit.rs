// gateway/src/bandit.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust Thompson Sampling + expected-cost probabilistic model router with
//! strict 4-tier failover to legacy benchmark selection.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;

use crate::clock;
use crate::config::{Config, CostProfile};
use crate::energy;
use crate::scorecard::fingerprint::build_node_fingerprints;
use crate::scorecard::store::{load_for_feasible, open_readonly, LoadScorecardsError};
use crate::scorecard::{ModelScorecard, RoutingSource, ScorecardKey};
use crate::selector::rank::{app_note_for, finish_pick_with_telemetry, Candidate, PlacementKind};
use crate::selector::{BanditContext, PickResult, SlotSnapshot, Tier};
use crate::usage::price_local_savings;

const GAMMA_MAX_ROUNDS: u32 = 512;
const DEFAULT_TOK_S: f64 = 25.0;
const DEFAULT_TTFT_S: f64 = 0.60;
const CLOUD_REF_TOK_S: f64 = 80.0;
const CLOUD_REF_TTFT_S: f64 = 0.80;
const EMPTY_LOAD_S_PER_GIB: f64 = 0.60;
const SWAP_EVICT_S_PER_GIB: f64 = 0.85;
const CLOUD_REVIEW_COST_RATIO: f64 = 0.30;

static ENTROPY_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Injectable pseudorandom bit source so CI and unit tests run with fixed seeds.
pub trait RngSource {
    fn next_u64(&mut self) -> u64;

    /// Strictly open interval `(0.0, 1.0)`: never `0.0`, never `1.0`.
    fn next_f64_open01(&mut self) -> f64 {
        const INV_2_POW_53: f64 = 1.0 / 9_007_199_254_740_992.0;
        let bits = (self.next_u64() >> 11) as f64;
        (bits + 0.5) * INV_2_POW_53
    }
}

impl<T: RngSource + ?Sized> RngSource for &mut T {
    fn next_u64(&mut self) -> u64 {
        (*self).next_u64()
    }
}

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// Deterministic `Xoshiro256**` PRNG initialized via `SplitMix64`.
#[derive(Clone, Copy, Debug)]
pub struct SeededRng {
    state: [u64; 4],
}

impl SeededRng {
    pub fn new(seed: u64) -> Self {
        let mut mixer = SplitMix64 { state: seed };
        let mut state = [0u64; 4];
        for word in &mut state {
            *word = mixer.next();
        }
        if state.iter().all(|&w| w == 0) {
            state[0] = 0xa076_1d64_78bd_642f;
        }
        Self { state }
    }

    pub fn from_system_entropy() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x517c_c1b7_2722_0a95);
        let seq = ENTROPY_COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
        let addr_mix = (&nanos as *const u64 as usize) as u64;
        Self::new(nanos ^ seq ^ addr_mix.rotate_left(19))
    }
}

impl RngSource for SeededRng {
    fn next_u64(&mut self) -> u64 {
        let s = &mut self.state;
        let result = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }
}

/// Box-Muller standard normal draw (`mean = 0.0, std = 1.0`).
pub fn sample_standard_normal<R: RngSource + ?Sized>(rng: &mut R) -> f64 {
    let u1 = rng.next_f64_open01();
    let u2 = rng.next_f64_open01();
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

fn sample_gamma_ge_1<R: RngSource + ?Sized>(rng: &mut R, shape: f64) -> f64 {
    let d = shape - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    for _ in 0..GAMMA_MAX_ROUNDS {
        let x = sample_standard_normal(rng);
        let w = 1.0 + c * x;
        if w <= 0.0 {
            continue;
        }
        let v = w * w * w;
        let u = rng.next_f64_open01();
        if u < 1.0 - 0.0331 * x * x * x * x {
            return (d * v).max(0.0);
        }
        if u.ln() < 0.5 * x * x + d * (1.0 - v + v.ln()) {
            return (d * v).max(0.0);
        }
    }
    shape
}

/// Marsaglia-Tsang Gamma(`shape`, `scale = 1.0`) with Ahrens-Dieter boost for `0 < shape < 1`.
pub fn sample_gamma<R: RngSource + ?Sized>(rng: &mut R, shape: f64) -> Option<f64> {
    if !shape.is_finite() || shape <= 0.0 {
        return None;
    }
    if shape < 1.0 {
        let boosted = sample_gamma_ge_1(rng, shape + 1.0);
        if !boosted.is_finite() {
            return None;
        }
        let val = boosted * rng.next_f64_open01().powf(1.0 / shape);
        return val.is_finite().then_some(val.max(0.0));
    }
    let val = sample_gamma_ge_1(rng, shape);
    val.is_finite().then_some(val.max(0.0))
}

/// Sample `p ~ Beta(alpha, beta)` in `[0.0, 1.0]`. Returns `None` on invalid parameters.
pub fn sample_beta<R: RngSource + ?Sized>(rng: &mut R, alpha: f64, beta: f64) -> Option<f64> {
    if !alpha.is_finite() || !beta.is_finite() || alpha <= 0.0 || beta <= 0.0 {
        return None;
    }
    let x = sample_gamma(rng, alpha)?;
    let y = sample_gamma(rng, beta)?;
    let sum = x + y;
    if !sum.is_finite() || sum <= 0.0 {
        return Some((alpha / (alpha + beta)).clamp(0.0, 1.0));
    }
    let p = x / sum;
    p.is_finite().then_some(p.clamp(0.0, 1.0))
}

/// Slot placement disposition for a feasible `(model, slot)` pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmPlacement {
    WarmIdle,
    WarmBusy,
    EmptyIdle,
    Swap,
    NoSlots,
}

/// One Tier-1-verified feasible local routing arm passed into `try_select_feasible`.
pub struct FeasibleArm<'a> {
    pub cand_idx: usize,
    pub model_name: &'a str,
    pub cap_score: u8,
    pub history_tok_s: Option<f64>,
    pub history_ttft_ms: Option<f64>,
    pub mem_gib: f64,
    pub slot: Option<&'a SlotSnapshot>,
    pub placement: ArmPlacement,
}

/// Selected arm + probabilistic telemetry returned when Tier 2 succeeds.
#[derive(Debug, Clone)]
pub struct BanditChoice {
    pub cand_idx: usize,
    pub placement: ArmPlacement,
    pub routing_source: RoutingSource,
    pub expected_cost_usd: f64,
    pub direct_cloud_cost_usd: f64,
    pub cloud_bypass: bool,
    pub sampled_p_success: f64,
    pub mean_p_success: f64,
}

/// Outcome of Tier 2 evaluation: either a chosen arm (including cloud-bypass flag)
/// or an explicit Tier 3 failover reason code.
#[derive(Debug, Clone)]
pub enum BanditOutcome {
    Selected(BanditChoice),
    Fallback(RoutingSource),
}

fn tier_token_estimates(tier: Tier, explicit_input: Option<usize>) -> (i64, i64) {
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

fn profile_weights(profile: CostProfile) -> (f64, f64) {
    match profile {
        CostProfile::Cheapest => (0.00015, 1.25),
        CostProfile::Balanced => (0.00080, 1.00),
        CostProfile::Fastest => (0.00350, 0.50),
    }
}

fn live_node_watts(conn: Option<&Connection>, node_id: &str, device: &str) -> Option<f64> {
    let conn = conn?;
    let w: Option<f64> = if node_id == "local" {
        conn.query_row(
            "SELECT COALESCE(wall_w, total_w, gpu_w + COALESCE(cpu_w, 0.0), gpu_w, cpu_w)
             FROM energy_samples ORDER BY ts DESC LIMIT 1",
            [],
            |r| r.get::<_, Option<f64>>(0),
        )
        .ok()
        .flatten()
    } else {
        conn.query_row(
            "SELECT COALESCE(wall_w, total_w, gpu_w + COALESCE(cpu_w, 0.0), gpu_w, cpu_w)
             FROM node_energy_samples WHERE node = ?1 ORDER BY ts DESC LIMIT 1",
            rusqlite::params![node_id],
            |r| r.get::<_, Option<f64>>(0),
        )
        .ok()
        .flatten()
    };
    if let Some(valid) = w.filter(|v| v.is_finite() && *v > 0.0) {
        return Some(valid);
    }
    // Clean profile/device estimate when live sensors are absent; returns None
    // if unknown so `C_kwh` degrades cleanly to `0.0`.
    let _ = device;
    None
}

fn estimate_swap_and_run_s(
    arm: &FeasibleArm<'_>,
    card: &ModelScorecard,
    output_tokens: i64,
) -> (f64, f64) {
    let tok_s = if card.ewma_tok_s > 0.5 {
        card.ewma_tok_s
    } else {
        arm.history_tok_s
            .filter(|v| v.is_finite() && *v > 0.5)
            .unwrap_or(DEFAULT_TOK_S)
    };
    let ttft_s = if card.ewma_latency_ms > 0.0 && card.ewma_tok_s <= 0.5 {
        (card.ewma_latency_ms / 1000.0).min(30.0)
    } else {
        arm.history_ttft_ms
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|ms| (ms / 1000.0).min(15.0))
            .unwrap_or(DEFAULT_TTFT_S)
    };
    let t_run = ((output_tokens.max(1) as f64) / tok_s + ttft_s).max(0.05);

    let gib = arm.mem_gib.clamp(0.5, 256.0);
    let t_swap = match arm.placement {
        ArmPlacement::WarmIdle | ArmPlacement::NoSlots => 0.0,
        ArmPlacement::WarmBusy => {
            let inflight = arm.slot.map_or(1, |s| s.in_flight.max(1)) as f64;
            let cap = arm.slot.map_or(1, |s| s.max_concurrency.max(1)) as f64;
            ((inflight / cap) * t_run * 0.5).max(0.25)
        }
        ArmPlacement::EmptyIdle => gib * EMPTY_LOAD_S_PER_GIB,
        ArmPlacement::Swap => gib * SWAP_EVICT_S_PER_GIB,
    };
    (t_swap, t_run)
}

#[allow(clippy::too_many_arguments)]
fn compute_expected_cost_usd(
    p_success: f64,
    card: &ModelScorecard,
    c_cloud_full: f64,
    c_cloud_review: f64,
    c_kwh: f64,
    t_swap_s: f64,
    t_run_s: f64,
    profile: CostProfile,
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
    let (lambda, power_w) = profile_weights(profile);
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

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

/// Evaluate Tier 2 probabilistic expected-cost routing across Tier-1-verified `arms`.
/// Never samples infeasible models; degrades cleanly to Tier 3 on every failure condition.
pub fn try_select_feasible(
    cfg: &Config,
    slots: &[SlotSnapshot],
    arms: &[FeasibleArm<'_>],
    target_tier: Tier,
    bandit_ctx: &BanditContext,
) -> BanditOutcome {
    if !cfg.router.enabled {
        return BanditOutcome::Fallback(RoutingSource::FallbackDisabled);
    }
    if arms.is_empty() {
        return BanditOutcome::Fallback(RoutingSource::FallbackColdStart);
    }

    let effective_state_dir = bandit_ctx
        .state_dir
        .as_deref()
        .map(Path::to_path_buf)
        .or_else(|| {
            cfg.source_path
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        })
        .unwrap_or_else(crate::resources::state_dir);

    let conn_opt = match open_readonly(&effective_state_dir) {
        Ok(Some(c)) => Some(c),
        Ok(None) => return BanditOutcome::Fallback(RoutingSource::FallbackColdStart),
        Err(msg) => {
            eprintln!("locaility-gateway: bandit scorecard open failed ({msg}); falling back");
            return BanditOutcome::Fallback(RoutingSource::FallbackStoreError);
        }
    };
    let Some(conn) = conn_opt else {
        return BanditOutcome::Fallback(RoutingSource::FallbackColdStart);
    };

    let node_fps = build_node_fingerprints(cfg, slots, bandit_ctx.remote_fingerprints.as_ref());
    let mut unique_pairs: Vec<(String, String)> = Vec::new();
    for arm in arms {
        let node = arm
            .slot
            .map_or("local", SlotSnapshot::norm_node)
            .to_string();
        let pair = (node, arm.model_name.to_string());
        if !unique_pairs.contains(&pair) {
            unique_pairs.push(pair);
        }
    }

    let loaded_cards = match load_for_feasible(&conn, &node_fps, target_tier, &unique_pairs) {
        Ok(m) => m,
        Err(LoadScorecardsError::StaleHardware) => {
            return BanditOutcome::Fallback(RoutingSource::FallbackStaleHardware);
        }
        Err(LoadScorecardsError::InvalidPosterior(msg)) => {
            eprintln!("locaility-gateway: {msg}; falling back to legacy selector");
            return BanditOutcome::Fallback(RoutingSource::FallbackInvalidPosterior);
        }
        Err(LoadScorecardsError::StoreError(msg)) => {
            eprintln!("locaility-gateway: {msg}; falling back to legacy selector");
            return BanditOutcome::Fallback(RoutingSource::FallbackStoreError);
        }
    };

    if loaded_cards.is_empty() {
        return BanditOutcome::Fallback(RoutingSource::FallbackColdStart);
    }

    let mut rng = match bandit_ctx.rng_seed {
        Some(seed) => SeededRng::new(seed),
        None => SeededRng::from_system_entropy(),
    };

    let (prompt_tok, output_tok) = tier_token_estimates(target_tier, bandit_ctx.input_tokens);
    let in_rate = if cfg.gateway.cloud_input_usd_per_1m.is_finite()
        && cfg.gateway.cloud_input_usd_per_1m >= 0.0
    {
        cfg.gateway.cloud_input_usd_per_1m
    } else {
        3.0
    };
    let out_rate = if cfg.gateway.cloud_output_usd_per_1m.is_finite()
        && cfg.gateway.cloud_output_usd_per_1m >= 0.0
    {
        cfg.gateway.cloud_output_usd_per_1m
    } else {
        15.0
    };
    let c_cloud_full = price_local_savings(prompt_tok, 0, output_tok, in_rate, out_rate).max(0.0);
    let c_cloud_review = (CLOUD_REVIEW_COST_RATIO * c_cloud_full).max(0.0);
    let (lambda, _) = profile_weights(cfg.router.cost_profile);
    let t_cloud_est = (output_tok.max(1) as f64) / CLOUD_REF_TOK_S + CLOUD_REF_TTFT_S;
    let c_cloud_direct = (c_cloud_full + lambda * t_cloud_est).max(0.0);

    let energy_cfg = energy::load_config(Some(&effective_state_dir.join("config.json")));
    let configured_kwh_rate = energy_cfg
        .cost_per_kwh
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(cfg.router.default_kwh_usd);

    let max_explore_tier = Tier::parse(&cfg.router.exploration_max_tier).unwrap_or(Tier::Medium);
    let has_mature_candidate = loaded_cards
        .values()
        .any(|c| c.is_seeded || c.effective_samples() >= cfg.router.min_mature_samples);
    let restrict_exploration = target_tier > max_explore_tier
        && has_mature_candidate
        && (cfg.router.exploration_budget_ratio <= 0.0
            || rng.next_f64_open01() >= cfg.router.exploration_budget_ratio);

    let now_iso = clock::utc_now_iso();
    // Draw one Thompson sample per unique `(node, model)` so multiple slots on
    // the same node share one posterior draw while comparing slot swap penalties.
    let mut sampled_probs: BTreeMap<(String, String), (f64, ModelScorecard)> = BTreeMap::new();
    for (node, model) in &unique_pairs {
        let fp = node_fps
            .get(node)
            .cloned()
            .unwrap_or_else(|| "fp_default".to_string());
        let card = loaded_cards
            .get(&(node.clone(), model.clone()))
            .cloned()
            .unwrap_or_else(|| {
                ModelScorecard::ephemeral_neutral_prior(
                    ScorecardKey::new(node.clone(), fp, model.clone(), target_tier),
                    cfg.router.prior_strength,
                    &now_iso,
                )
            });
        let is_mature = card.is_seeded || card.effective_samples() >= cfg.router.min_mature_samples;
        let p_draw = if restrict_exploration && !is_mature {
            (card.posterior_mean() - card.posterior_std()).clamp(0.05, 0.95)
        } else {
            match sample_beta(&mut rng, card.alpha, card.beta) {
                Some(p) => p,
                None => return BanditOutcome::Fallback(RoutingSource::FallbackInvalidPosterior),
            }
        };
        sampled_probs.insert((node.clone(), model.clone()), (p_draw, card));
    }

    let mut best: Option<(f64, usize, &FeasibleArm<'_>, &ModelScorecard, f64, f64)> = None;
    for (idx, arm) in arms.iter().enumerate() {
        let node = arm.slot.map_or("local", SlotSnapshot::norm_node);
        let Some((p_draw, card)) =
            sampled_probs.get(&(node.to_string(), arm.model_name.to_string()))
        else {
            continue;
        };
        let (t_swap, t_run) = estimate_swap_and_run_s(arm, card, output_tok);
        let wh = if card.ewma_wh > 0.0 {
            card.ewma_wh
        } else {
            let dev = arm.slot.map_or("gpu", |s| s.device.as_str());
            live_node_watts(Some(&conn), node, dev)
                .map(|w| (w * (t_run / 3600.0)).max(0.0))
                .unwrap_or(0.0)
        };
        let c_kwh = if wh > 0.0 && configured_kwh_rate.is_finite() && configured_kwh_rate > 0.0 {
            (wh / 1000.0) * configured_kwh_rate
        } else {
            0.0
        };
        let mut sampled_cost = compute_expected_cost_usd(
            *p_draw,
            card,
            c_cloud_full,
            c_cloud_review,
            c_kwh,
            t_swap,
            t_run,
            cfg.router.cost_profile,
        );
        // Tiny deterministic capability bonus so exact cost ties prefer explicit role matches.
        if arm.cap_score >= 2 {
            sampled_cost = (sampled_cost - 1e-7).max(0.0);
        }

        let mean_cost = compute_expected_cost_usd(
            card.posterior_mean(),
            card,
            c_cloud_full,
            c_cloud_review,
            c_kwh,
            t_swap,
            t_run,
            cfg.router.cost_profile,
        );

        let replace = match best {
            None => true,
            Some((best_cost, _, best_arm, _, _, _)) => sampled_cost
                .total_cmp(&best_cost)
                .then_with(|| best_arm.cap_score.cmp(&arm.cap_score))
                .then_with(|| arm.mem_gib.total_cmp(&best_arm.mem_gib))
                .then_with(|| arm.model_name.cmp(best_arm.model_name))
                .is_lt(),
        };
        if replace {
            let _ = idx;
            best = Some((sampled_cost, arm.cand_idx, arm, card, *p_draw, mean_cost));
        }
    }

    let Some((_, cand_idx, chosen_arm, chosen_card, sampled_p, mean_cost)) = best else {
        return BanditOutcome::Fallback(RoutingSource::FallbackColdStart);
    };

    // Refinement #1: Decouple cloud bypass from Thompson noise! Evaluate bypass
    // using the chosen candidate's posterior mean cost against direct cloud utility cost
    // (`C_cloud_full + lambda * T_cloud_est`) and only once `total_runs >= min_bypass_samples`.
    let cloud_bypass = cfg.router.cloud_bypass_enabled
        && chosen_card.total_runs >= cfg.router.min_bypass_samples
        && c_cloud_direct > 0.0
        && mean_cost > c_cloud_direct;

    let routing_source = if cloud_bypass {
        RoutingSource::BanditCloudBypass
    } else {
        RoutingSource::BanditPrimary
    };

    BanditOutcome::Selected(BanditChoice {
        cand_idx,
        placement: chosen_arm.placement,
        routing_source,
        expected_cost_usd: round6(mean_cost),
        direct_cloud_cost_usd: round6(c_cloud_direct),
        cloud_bypass,
        sampled_p_success: (sampled_p * 1000.0).round() / 1000.0,
        mean_p_success: (chosen_card.posterior_mean() * 1000.0).round() / 1000.0,
    })
}

/// Bridge Tier-1-filtered `Candidate` entries from `selector_score.rs` into
/// strictly feasible `FeasibleArm`s and evaluate Tier 2 probabilistic routing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_candidates<'a>(
    cfg: &Config,
    slots: &'a [SlotSnapshot],
    active: &[&'a Candidate<'a>],
    has_slots: bool,
    target_tier: Tier,
    allow_swap: bool,
    min_context: Option<usize>,
    app_budget: Option<f64>,
    app_note: Option<&str>,
    bandit_ctx: &BanditContext,
) -> Result<PickResult, RoutingSource> {
    if !cfg.router.enabled {
        return Err(RoutingSource::FallbackDisabled);
    }

    let any_non_swap = active
        .iter()
        .any(|c| c.warm_idle.is_some() || c.empty_idle.is_some() || c.warm_busy.is_some());
    let mut arms: Vec<FeasibleArm<'a>> = Vec::new();
    let mut arm_slots: Vec<Option<&'a SlotSnapshot>> = Vec::new();

    for (cand_idx, c) in active.iter().enumerate() {
        // Hard context feasibility check: never sample an under-context model in Tier 2.
        if let Some(req_ctx) = min_context.filter(|&n| n > 0) {
            if c.spec.context.is_some_and(|ctx| ctx < req_ctx) {
                continue;
            }
        }
        // Hard app-guard VRAM check when enforced.
        if let Some(bud) = app_budget {
            if !c.spec.bypasses_mem_cap(&cfg.runtime) && c.spec.memory_gib > bud {
                continue;
            }
        }
        // Tier alignment: prefer candidates >= target_tier unless only smaller candidates exist.
        let any_meets_tier = active.iter().any(|x| x.tier >= target_tier);
        if any_meets_tier && c.tier < target_tier {
            continue;
        }

        let mut push_arm = |slot: Option<&'a SlotSnapshot>, placement: ArmPlacement| {
            arms.push(FeasibleArm {
                cand_idx,
                model_name: c.name,
                cap_score: c.cap_score,
                history_tok_s: c.history_tok_s,
                history_ttft_ms: c.history_ttft_ms,
                mem_gib: c.mem_key,
                slot,
                placement,
            });
            arm_slots.push(slot);
        };

        if let Some(s) = c.warm_idle {
            push_arm(Some(s), ArmPlacement::WarmIdle);
        }
        if target_tier == Tier::Small {
            if let Some(s) = c.cpu_warm_idle {
                if c.warm_idle.map(|w| w.name.as_str()) != Some(s.name.as_str()) {
                    push_arm(Some(s), ArmPlacement::WarmIdle);
                }
            }
            if let Some(s) = c.cpu_empty_idle {
                if c.empty_idle.map(|e| e.name.as_str()) != Some(s.name.as_str()) {
                    push_arm(Some(s), ArmPlacement::EmptyIdle);
                }
            }
        }
        if let Some(s) = c.empty_idle {
            push_arm(Some(s), ArmPlacement::EmptyIdle);
        }
        if let Some(s) = c.warm_busy {
            push_arm(Some(s), ArmPlacement::WarmBusy);
        }
        if c.warm_idle.is_none() && c.empty_idle.is_none() && c.warm_busy.is_none() {
            if !has_slots {
                push_arm(None, ArmPlacement::NoSlots);
            } else if allow_swap || !any_non_swap {
                if let Some(s) = c.swap_slot {
                    push_arm(Some(s), ArmPlacement::Swap);
                }
            }
        }
    }

    match try_select_feasible(cfg, slots, &arms, target_tier, bandit_ctx) {
        BanditOutcome::Fallback(source) => Err(source),
        BanditOutcome::Selected(choice) => {
            let chosen_cand = active[choice.cand_idx];
            let chosen_arm_pos = arms
                .iter()
                .position(|a| a.cand_idx == choice.cand_idx && a.placement == choice.placement)
                .unwrap_or(0);
            let chosen_slot = arm_slots.get(chosen_arm_pos).copied().flatten();
            let p_kind = match choice.placement {
                ArmPlacement::WarmIdle | ArmPlacement::WarmBusy => PlacementKind::Warm,
                ArmPlacement::EmptyIdle => PlacementKind::Empty,
                ArmPlacement::Swap => PlacementKind::Swap,
                ArmPlacement::NoSlots => PlacementKind::NoSlots,
            };
            let reason = if choice.cloud_bypass {
                format!(
                    "bandit_cloud_bypass: local expected cost ${:.4} exceeds direct cloud ${:.4} (mean pass {:.0}%)",
                    choice.expected_cost_usd,
                    choice.direct_cloud_cost_usd,
                    choice.mean_p_success * 100.0
                )
            } else {
                let where_s = match chosen_slot {
                    Some(s) => format!(" in {} on {}", s.name, s.norm_node()),
                    None => String::new(),
                };
                format!(
                    "bandit_primary: lowest expected cost ${:.4}{} (sampled pass {:.0}%, mean {:.0}%, profile={})",
                    choice.expected_cost_usd,
                    where_s,
                    choice.sampled_p_success * 100.0,
                    choice.mean_p_success * 100.0,
                    cfg.router.cost_profile.as_str()
                )
            };
            Ok(finish_pick_with_telemetry(
                chosen_cand,
                chosen_slot,
                p_kind,
                reason,
                app_note_for(chosen_cand.mem_key, app_budget, app_note),
                Some(choice.routing_source),
                Some(choice.expected_cost_usd),
                Some(choice.direct_cloud_cost_usd),
                Some(choice.cloud_bypass),
            ))
        }
    }
}

#[cfg(test)]
#[path = "bandit_tests.rs"]
mod tests;
