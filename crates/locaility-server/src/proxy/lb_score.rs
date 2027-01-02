// crates/locaility-server/src/proxy/lb_score.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure EWMA telemetry updates, capacity-normalized utilization, predicted
//! completion ETA scoring, and scale-out gating for `crate::lb` (issue #78).

use serde::Serialize;

use super::LoadBalancingConfig;

/// Default rolling output length used before a slot observes completions.
pub const DEFAULT_OUTPUT_TOKENS: f64 = 256.0;
/// Neutral cold-start throughput assumption (tok/s) for ETA estimates.
pub const DEFAULT_COLD_TOK_S: f64 = 25.0;
/// Cold-load fallback multiplier in ms per GiB (matches placement::SWAP_SECONDS_PER_GIB = 0.6s/GiB).
pub const FALLBACK_LOAD_MS_PER_GIB: f64 = 600.0;
/// Conservative cold-load fallback (ms) when a model config omits `memory_gib`.
pub const DEFAULT_UNKNOWN_LOAD_MS: f64 = 2400.0;
/// Estimated prompt prefill throughput (tokens/sec) used for soft-stickiness budget.
const PREFILL_TOKENS_PER_SEC: f64 = 300.0;

/// Exponential moving average update; first sample seeds exact value.
pub fn ewma_update(prev: Option<f64>, sample: f64, alpha: f64) -> f64 {
    match prev {
        None => sample,
        Some(p) => alpha * sample + (1.0 - alpha) * p,
    }
}

/// Per-`(slot_name, model)` rolling telemetry.
#[derive(Debug, Clone, Serialize)]
pub struct SlotPerf {
    pub ewma_tok_s: Option<f64>,
    pub ewma_ttft_ms: Option<f64>,
    pub ewma_output_tokens: f64,
    pub ewma_load_ms: Option<f64>,
    pub ewma_cache_hit_ratio: Option<f64>,
    pub samples: u64,
    pub consecutive_errors: u32,
}

impl Default for SlotPerf {
    fn default() -> Self {
        Self {
            ewma_tok_s: None,
            ewma_ttft_ms: None,
            ewma_output_tokens: DEFAULT_OUTPUT_TOKENS,
            ewma_load_ms: None,
            ewma_cache_hit_ratio: None,
            samples: 0,
            consecutive_errors: 0,
        }
    }
}

impl SlotPerf {
    pub fn is_warm(&self, min_samples: u64) -> bool {
        self.samples >= min_samples && self.ewma_tok_s.is_some_and(|v| v > 0.0)
    }
}

/// One completed request sample fed back to `LoadBalancer`.
#[derive(Debug, Clone)]
pub struct CompletionSample {
    pub completion_tokens: u64,
    pub latency_ms: u64,
    pub ttft_ms: Option<u64>,
    pub prompt_tokens: Option<u64>,
    pub cached_prompt_tokens: Option<u64>,
    pub ok: bool,
}

/// Apply one completion sample to a `SlotPerf` entry.
pub fn apply_completion(
    perf: &SlotPerf,
    s: &CompletionSample,
    cfg: &LoadBalancingConfig,
) -> SlotPerf {
    let mut next = perf.clone();
    if !s.ok {
        next.consecutive_errors = next.consecutive_errors.saturating_add(1);
        return next;
    }
    next.consecutive_errors = 0;
    let alpha = cfg.ewma_alpha;
    if s.completion_tokens > 0 && s.latency_ms > 0 {
        let tok_s = (s.completion_tokens as f64 * 1000.0) / s.latency_ms as f64;
        next.ewma_tok_s = Some(ewma_update(next.ewma_tok_s, tok_s, alpha));
        let prev_out = if next.samples == 0 {
            None
        } else {
            Some(next.ewma_output_tokens)
        };
        next.ewma_output_tokens = ewma_update(prev_out, s.completion_tokens as f64, alpha);
    }
    if let Some(ttft) = s.ttft_ms {
        next.ewma_ttft_ms = Some(ewma_update(next.ewma_ttft_ms, ttft as f64, alpha));
    }
    if let (Some(prompt), Some(cached)) = (s.prompt_tokens, s.cached_prompt_tokens) {
        if prompt > 0 {
            let ratio = (cached.min(prompt) as f64) / prompt as f64;
            next.ewma_cache_hit_ratio = Some(ewma_update(next.ewma_cache_hit_ratio, ratio, alpha));
        }
    }
    next.samples = next.samples.saturating_add(1);
    next
}

/// Capacity-normalized per-slot utilization: `in_flight / (max_concurrency * weight)`.
pub fn slot_util(in_flight: usize, max_concurrency: usize, node_weight: f64) -> f64 {
    let w = if node_weight > 0.0 { node_weight } else { 1.0 };
    (in_flight as f64) / (max_concurrency.max(1) as f64 * w)
}

/// Capacity-normalized per-node utilization:
/// `sum(in_flight) / (sum(max_concurrency) * weight)` across enabled, healthy slots.
pub fn node_util(total_in_flight: usize, total_max_concurrency: usize, node_weight: f64) -> f64 {
    if total_max_concurrency == 0 {
        return 0.0;
    }
    let w = if node_weight > 0.0 { node_weight } else { 1.0 };
    (total_in_flight as f64) / (total_max_concurrency as f64 * w)
}

/// Cold-load duration estimate in ms when no observed load exists yet.
pub fn fallback_load_ms(memory_gib: f64) -> f64 {
    if memory_gib <= 0.0 {
        DEFAULT_UNKNOWN_LOAD_MS
    } else {
        memory_gib * FALLBACK_LOAD_MS_PER_GIB
    }
}

/// Error penalty multiplier: `1.0 + 0.5 * min(consecutive_errors, 4)`.
pub fn error_penalty(consecutive_errors: u32) -> f64 {
    1.0 + 0.5 * (consecutive_errors.min(4) as f64)
}

/// Estimated single-request execution time in ms (`ewma_ttft_ms + est_gen_ms`).
pub fn est_request_ms(perf: &SlotPerf) -> f64 {
    let tok_s = perf.ewma_tok_s.unwrap_or(DEFAULT_COLD_TOK_S).max(1.0);
    let gen_ms = (perf.ewma_output_tokens.max(1.0) / tok_s) * 1000.0;
    perf.ewma_ttft_ms.unwrap_or(0.0).max(0.0) + gen_ms
}

/// Estimated wait time in ms before a new request starts executing on a slot.
pub fn est_wait_ms(
    perf: &SlotPerf,
    in_flight: usize,
    max_concurrency: usize,
    queued_ahead_share: f64,
) -> f64 {
    let concurrency = max_concurrency.max(1) as f64;
    let in_flight_pressure = (in_flight as f64) / concurrency;
    (in_flight_pressure + queued_ahead_share.max(0.0)) * est_request_ms(perf)
}

/// Predicted completion score in ms (lower is better).
pub fn adaptive_score_ms(
    perf: &SlotPerf,
    in_flight: usize,
    max_concurrency: usize,
    node_weight: f64,
    queued_ahead_share: f64,
) -> f64 {
    let w = if node_weight > 0.0 { node_weight } else { 1.0 };
    let req_ms = est_request_ms(perf);
    let wait_ms = est_wait_ms(perf, in_flight, max_concurrency, queued_ahead_share);
    ((wait_ms + req_ms) / w) * error_penalty(perf.consecutive_errors)
}

/// Prefill savings tolerance (ms) for soft KV-prefix stickiness.
pub fn prefill_saving_ms(prefix_tokens_est: u32, cfg: &LoadBalancingConfig) -> f64 {
    ((prefix_tokens_est as f64 / PREFILL_TOKENS_PER_SEC) * 1000.0)
        .min(cfg.affinity_max_wait_ms as f64)
}

/// Queue-ETA vs cold-load scale-out gate (Section 4.3).
pub fn should_scale_out(
    best_ready_wait_ms: f64,
    est_cold_load_ms: f64,
    queued_waiters: usize,
    cfg: &LoadBalancingConfig,
) -> bool {
    best_ready_wait_ms > est_cold_load_ms * cfg.scale_out_load_factor
        || queued_waiters > cfg.scale_out_queue_depth as usize
}
