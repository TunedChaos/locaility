// gateway/src/proxy/lb.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! LLM-aware adaptive load balancing: EWMA per-(slot, model) telemetry,
//! privacy-safe KV-prefix affinity, predicted completion ETA scoring, and
//! queue-ETA vs cold-load replica scale-out gating (issue #78).
//!
//! All state is bounded and strictly in-memory: raw prompt text is hashed to a
//! 64-bit integer and dropped immediately in `lb_hint`, so no prompt bytes are
//! ever stored or logged.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[path = "lb_hint.rs"]
mod hint;
#[path = "lb_score.rs"]
mod score;

#[cfg(test)]
use hint::SESSION_MIN_PREFIX_TOKENS;
pub use hint::{extract_routing_hint, extract_target_pin, RoutingHint};
pub(crate) use hint::{record_usage_feedback, seed_from_usage_db, stamp_lb_headers};
pub use score::{
    adaptive_score_ms, apply_completion, est_request_ms, est_wait_ms, ewma_update,
    fallback_load_ms, node_util, prefill_saving_ms, should_scale_out, slot_util, CompletionSample,
    SlotPerf, DEFAULT_OUTPUT_TOKENS,
};

/// Route label emitted in the `X-LOCAILITY-Route` response header.
pub const ROUTE_ADAPTIVE: &str = "adaptive";
pub const ROUTE_AFFINITY: &str = "affinity";
pub const ROUTE_WEIGHTED: &str = "weighted";
pub const ROUTE_POOL_OVERFLOW: &str = "pool-overflow";
pub const ROUTE_SINGLE_SLOT: &str = "single-slot";

// -- configuration ------------------------------------------------------------

/// Configuration for `gateway.load_balancing` (additive, schema v1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LoadBalancingConfig {
    /// Dispatch mode: "adaptive" (default) or "weighted".
    pub mode: String,
    /// Smoothing factor in (0.0, 1.0] for EWMA throughput and latency updates.
    pub ewma_alpha: f64,
    /// Minimum observed completions per competing slot before adaptive ETA activates.
    pub min_samples: u64,
    /// Enable privacy-safe KV-prefix affinity across warm replicas.
    pub prefix_affinity: bool,
    /// Maximum prefix bytes hashed per request when deriving automatic prefix affinity.
    pub prefix_bytes: usize,
    /// Time-to-live in seconds for in-memory affinity bindings.
    pub affinity_ttl_s: u64,
    /// Maximum number of `(model, prefix_hash)` entries kept in the affinity map.
    pub affinity_max_entries: usize,
    /// Maximum extra wait (ms) tolerated to stay on a warm KV-affine replica.
    pub affinity_max_wait_ms: u64,
    /// Scale out onto an empty slot only when `best_ready_wait_ms > est_load_ms * factor`.
    pub scale_out_load_factor: f64,
    /// Also allow scale-out when queued waiters strictly exceed this depth.
    pub scale_out_queue_depth: u32,
}

impl Default for LoadBalancingConfig {
    fn default() -> Self {
        Self {
            mode: "adaptive".to_string(),
            ewma_alpha: 0.25,
            min_samples: 3,
            prefix_affinity: true,
            prefix_bytes: 2048,
            affinity_ttl_s: 600,
            affinity_max_entries: 512,
            affinity_max_wait_ms: 1500,
            scale_out_load_factor: 1.0,
            scale_out_queue_depth: 2,
        }
    }
}

impl LoadBalancingConfig {
    pub fn is_adaptive(&self) -> bool {
        self.mode == "adaptive"
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.mode != "adaptive" && self.mode != "weighted" {
            return Err(format!(
                "gateway.load_balancing.mode must be 'adaptive' or 'weighted', got '{}'",
                self.mode
            ));
        }
        if !self.ewma_alpha.is_finite() || self.ewma_alpha <= 0.0 || self.ewma_alpha > 1.0 {
            return Err(format!(
                "gateway.load_balancing.ewma_alpha must be in (0.0, 1.0], got {}",
                self.ewma_alpha
            ));
        }
        if !self.scale_out_load_factor.is_finite() || self.scale_out_load_factor < 0.0 {
            return Err(format!(
                "gateway.load_balancing.scale_out_load_factor must be >= 0.0, got {}",
                self.scale_out_load_factor
            ));
        }
        Ok(())
    }
}

// -- stateful LoadBalancer ----------------------------------------------------

/// One ready candidate slot passed from `scheduler_dispatch::try_dispatch`.
#[derive(Debug, Clone)]
pub(crate) struct ReadyCandidate {
    pub slot_idx: usize,
    pub slot_name: String,
    pub in_flight: usize,
    pub max_concurrency: usize,
    pub node_weight: f64,
    pub node_priority: i32,
    pub own_held: bool,
}

#[derive(Debug, Clone)]
struct AffinityEntry {
    slot_name: String,
    updated_at_ms: u64,
    last_used_tick: u64,
}

/// Runtime load-balancing counters exposed via `GET /admin/queue`.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct LbCounters {
    pub affinity_hits: u64,
    pub affinity_misses: u64,
    pub affinity_spills: u64,
    pub pool_overflows: u64,
    pub scale_out_skips: u64,
}

#[derive(Debug, Default)]
struct LbInner {
    cfg: LoadBalancingConfig,
    perf: HashMap<(String, String), SlotPerf>,
    affinity: HashMap<(String, u64), AffinityEntry>,
    tick: u64,
    counters: LbCounters,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn round_1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[derive(Debug)]
pub struct LoadBalancer {
    inner: Mutex<LbInner>,
}

impl LoadBalancer {
    pub fn new(cfg: LoadBalancingConfig) -> Self {
        Self {
            inner: Mutex::new(LbInner {
                cfg,
                ..LbInner::default()
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LbInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn config(&self) -> LoadBalancingConfig {
        self.lock().cfg.clone()
    }

    pub fn update_config(&self, cfg: LoadBalancingConfig) {
        let mut inner = self.lock();
        inner.cfg = cfg;
        if !inner.cfg.prefix_affinity {
            inner.affinity.clear();
        }
    }

    pub fn record_completion(&self, slot: &str, model: &str, sample: &CompletionSample) {
        let mut inner = self.lock();
        let cfg = inner.cfg.clone();
        let key = (slot.to_string(), model.to_string());
        let next = {
            let entry = inner.perf.entry(key.clone()).or_default();
            apply_completion(entry, sample, &cfg)
        };
        inner.perf.insert(key, next);
    }

    pub fn record_error(&self, slot: &str, model: &str) {
        self.record_completion(
            slot,
            model,
            &CompletionSample {
                completion_tokens: 0,
                latency_ms: 0,
                ttft_ms: None,
                prompt_tokens: None,
                cached_prompt_tokens: None,
                ok: false,
            },
        );
    }

    pub fn record_load_ms(&self, slot: &str, model: &str, load_ms: f64) {
        if !load_ms.is_finite() || load_ms <= 0.0 {
            return;
        }
        let mut inner = self.lock();
        let alpha = inner.cfg.ewma_alpha;
        let entry = inner
            .perf
            .entry((slot.to_string(), model.to_string()))
            .or_default();
        entry.ewma_load_ms = Some(ewma_update(entry.ewma_load_ms, load_ms, alpha));
    }

    /// Seed cold entries from historical observed throughput without clobbering warm live stats.
    pub fn seed_perf(
        &self,
        slot: &str,
        model: &str,
        tok_s: f64,
        ttft_ms: f64,
        samples: u64,
        fallback_load: f64,
    ) {
        if tok_s <= 0.0 || samples == 0 {
            return;
        }
        let mut inner = self.lock();
        inner
            .perf
            .entry((slot.to_string(), model.to_string()))
            .or_insert_with(|| SlotPerf {
                ewma_tok_s: Some(tok_s),
                ewma_ttft_ms: (ttft_ms > 0.0).then_some(ttft_ms),
                ewma_output_tokens: DEFAULT_OUTPUT_TOKENS,
                ewma_load_ms: (fallback_load > 0.0).then_some(fallback_load),
                ewma_cache_hit_ratio: None,
                samples,
                consecutive_errors: 0,
            });
    }

    pub fn perf_snapshot(&self, slot: &str, model: &str) -> Option<SlotPerf> {
        self.lock()
            .perf
            .get(&(slot.to_string(), model.to_string()))
            .cloned()
    }

    pub fn slot_load_ms(&self, slot: &str, model: &str, memory_gib: f64) -> f64 {
        self.lock()
            .perf
            .get(&(slot.to_string(), model.to_string()))
            .and_then(|p| p.ewma_load_ms)
            .unwrap_or_else(|| fallback_load_ms(memory_gib))
    }

    pub fn note_pool_overflow(&self) {
        self.lock().counters.pool_overflows += 1;
    }

    pub fn invalidate_slot(&self, slot: &str) {
        self.lock().affinity.retain(|_, e| e.slot_name != slot);
    }

    pub fn invalidate_slots(&self, slots: &[String]) {
        if slots.is_empty() {
            return;
        }
        let drop_set: HashSet<&str> = slots.iter().map(String::as_str).collect();
        self.lock()
            .affinity
            .retain(|_, e| !drop_set.contains(e.slot_name.as_str()));
    }

    pub fn counters(&self) -> LbCounters {
        self.lock().counters.clone()
    }

    pub fn admin_summary(&self) -> Value {
        let inner = self.lock();
        json!({
            "mode": inner.cfg.mode,
            "affinity_hits": inner.counters.affinity_hits,
            "affinity_misses": inner.counters.affinity_misses,
            "affinity_spills": inner.counters.affinity_spills,
            "pool_overflows": inner.counters.pool_overflows,
            "scale_out_skips": inner.counters.scale_out_skips,
        })
    }

    /// Add optional EWMA telemetry fields onto one `GET /admin/slots` entry.
    pub fn enrich_slot_json(
        &self,
        entry: &mut Value,
        slot: &str,
        model: &str,
        in_flight: usize,
        max_concurrency: usize,
        queued_ahead_share: f64,
    ) {
        let Some(perf) = self.perf_snapshot(slot, model) else {
            return;
        };
        let Some(obj) = entry.as_object_mut() else {
            return;
        };
        if let Some(tok_s) = perf.ewma_tok_s {
            obj.insert("ewma_tok_s".into(), json!(round_1(tok_s)));
            let wait = est_wait_ms(&perf, in_flight, max_concurrency, queued_ahead_share);
            obj.insert("est_wait_ms".into(), json!(wait.round().max(0.0) as u64));
        }
        if let Some(ttft) = perf.ewma_ttft_ms {
            obj.insert("ewma_ttft_ms".into(), json!(round_1(ttft)));
        }
        if let Some(load) = perf.ewma_load_ms {
            obj.insert("ewma_load_ms".into(), json!(round_1(load)));
        }
        if perf.samples > 0 || perf.consecutive_errors > 0 {
            obj.insert("samples".into(), json!(perf.samples));
            obj.insert("consecutive_errors".into(), json!(perf.consecutive_errors));
        }
    }

    /// Check the scale-out gate for `model` across currently ready slots and a
    /// candidate empty target slot. Increments `scale_out_skips` when skipped.
    pub(crate) fn allow_scale_out(
        &self,
        model: &str,
        ready_slots: &[(String, usize, usize)],
        target_slot: &str,
        memory_gib: f64,
        queued_waiters: usize,
    ) -> bool {
        let mut inner = self.lock();
        let ready_n = ready_slots.len().max(1) as f64;
        let queued_share = queued_waiters as f64 / ready_n;
        let best_ready_wait = ready_slots
            .iter()
            .map(|(name, in_flight, max_conc)| {
                let perf = inner
                    .perf
                    .get(&(name.clone(), model.to_string()))
                    .cloned()
                    .unwrap_or_default();
                est_wait_ms(&perf, *in_flight, *max_conc, queued_share)
            })
            .fold(f64::INFINITY, f64::min);
        let cold_load = inner
            .perf
            .get(&(target_slot.to_string(), model.to_string()))
            .and_then(|p| p.ewma_load_ms)
            .unwrap_or_else(|| fallback_load_ms(memory_gib));
        if should_scale_out(best_ready_wait, cold_load, queued_waiters, &inner.cfg) {
            true
        } else {
            inner.counters.scale_out_skips += 1;
            false
        }
    }

    /// Pick the best ready slot from `free` given all ready healthy slots
    /// (`total_ready_names`), optional prefix `hint`, and queue depth.
    /// Returns `(slot_idx, route_kind)`.
    pub(crate) fn select_ready_slot(
        &self,
        model: &str,
        free: &[ReadyCandidate],
        total_ready_names: &[String],
        queued_ahead: usize,
        hint: Option<&RoutingHint>,
    ) -> Option<(usize, &'static str)> {
        if free.is_empty() {
            return None;
        }
        // Single-slot fast path: one ready replica in total -> bypass lock & scoring.
        if total_ready_names.len() <= 1 && free.len() == 1 {
            return Some((free[0].slot_idx, ROUTE_SINGLE_SLOT));
        }

        // Explicit X-LOCAILITY-Task own-held slots always take precedence over affinity.
        let own_held: Vec<&ReadyCandidate> = free.iter().filter(|c| c.own_held).collect();
        let pool: Vec<&ReadyCandidate> = if !own_held.is_empty() {
            own_held
        } else {
            free.iter().collect()
        };
        let has_own_hold = pool.first().is_some_and(|c| c.own_held);

        let mut inner = self.lock();
        let cfg = inner.cfg.clone();
        let queued_share = queued_ahead as f64 / total_ready_names.len().max(1) as f64;

        fn slot_perf(inner: &LbInner, slot_name: &str, model: &str) -> SlotPerf {
            inner
                .perf
                .get(&(slot_name.to_string(), model.to_string()))
                .cloned()
                .unwrap_or_default()
        }

        let use_adaptive = cfg.is_adaptive()
            && pool
                .iter()
                .all(|c| slot_perf(&inner, &c.slot_name, model).is_warm(cfg.min_samples));

        let score_of = |inner: &LbInner, c: &ReadyCandidate| -> f64 {
            let p = slot_perf(inner, &c.slot_name, model);
            adaptive_score_ms(
                &p,
                c.in_flight,
                c.max_concurrency,
                c.node_weight,
                queued_share,
            )
        };

        fn pick_best<'a>(
            inner: &LbInner,
            model: &str,
            candidates: &[&'a ReadyCandidate],
            use_adaptive: bool,
            queued_share: f64,
        ) -> &'a ReadyCandidate {
            if use_adaptive {
                candidates
                    .iter()
                    .copied()
                    .min_by(|a, b| {
                        let pa = slot_perf(inner, &a.slot_name, model);
                        let pb = slot_perf(inner, &b.slot_name, model);
                        let sa = adaptive_score_ms(
                            &pa,
                            a.in_flight,
                            a.max_concurrency,
                            a.node_weight,
                            queued_share,
                        );
                        let sb = adaptive_score_ms(
                            &pb,
                            b.in_flight,
                            b.max_concurrency,
                            b.node_weight,
                            queued_share,
                        );
                        sa.total_cmp(&sb)
                            .then_with(|| b.node_priority.cmp(&a.node_priority))
                            .then_with(|| {
                                crate::slot_identity::priority_node_cmp(&a.slot_name, &b.slot_name)
                            })
                    })
                    .unwrap()
            } else {
                candidates
                    .iter()
                    .copied()
                    .min_by(|a, b| {
                        let ua = slot_util(a.in_flight, a.max_concurrency, a.node_weight);
                        let ub = slot_util(b.in_flight, b.max_concurrency, b.node_weight);
                        ua.total_cmp(&ub)
                            .then_with(|| b.node_priority.cmp(&a.node_priority))
                            .then_with(|| a.in_flight.cmp(&b.in_flight))
                            .then_with(|| {
                                crate::slot_identity::priority_node_cmp(&a.slot_name, &b.slot_name)
                            })
                    })
                    .unwrap()
            }
        }

        let base_route = if use_adaptive {
            ROUTE_ADAPTIVE
        } else {
            ROUTE_WEIGHTED
        };
        let best_overall = pick_best(&inner, model, &pool, use_adaptive, queued_share);

        // Soft KV-prefix affinity (only when enabled, hash present, and not task-hold overridden).
        let Some(hash) = hint
            .and_then(|h| h.prefix_hash)
            .filter(|_| cfg.prefix_affinity && cfg.affinity_max_entries > 0 && !has_own_hold)
        else {
            return Some((best_overall.slot_idx, base_route));
        };

        let now = now_ms();
        let ttl_ms = cfg.affinity_ttl_s.saturating_mul(1000);
        let key = (model.to_string(), hash);
        let existing = inner.affinity.get(&key).cloned();

        let (chosen_idx, chosen_name, route) = match existing {
            Some(entry) if now.saturating_sub(entry.updated_at_ms) <= ttl_ms => {
                if let Some(affine_cand) = pool
                    .iter()
                    .copied()
                    .find(|c| c.slot_name == entry.slot_name)
                {
                    let others: Vec<&ReadyCandidate> = pool
                        .iter()
                        .copied()
                        .filter(|c| c.slot_name != entry.slot_name)
                        .collect();
                    if others.is_empty() {
                        inner.counters.affinity_hits += 1;
                        (
                            affine_cand.slot_idx,
                            affine_cand.slot_name.clone(),
                            ROUTE_AFFINITY,
                        )
                    } else {
                        let best_other =
                            pick_best(&inner, model, &others, use_adaptive, queued_share);
                        let affine_score = score_of(&inner, affine_cand);
                        let other_score = score_of(&inner, best_other);
                        let saving =
                            prefill_saving_ms(hint.map_or(0, |h| h.prefix_tokens_est), &cfg);
                        if affine_score <= other_score + saving {
                            inner.counters.affinity_hits += 1;
                            (
                                affine_cand.slot_idx,
                                affine_cand.slot_name.clone(),
                                ROUTE_AFFINITY,
                            )
                        } else {
                            inner.counters.affinity_spills += 1;
                            (
                                best_other.slot_idx,
                                best_other.slot_name.clone(),
                                base_route,
                            )
                        }
                    }
                } else if total_ready_names.iter().any(|n| n == &entry.slot_name) {
                    // Affine slot is Ready and healthy but saturated at max_concurrency -> spill.
                    inner.counters.affinity_spills += 1;
                    (
                        best_overall.slot_idx,
                        best_overall.slot_name.clone(),
                        base_route,
                    )
                } else {
                    inner.affinity.remove(&key);
                    inner.counters.affinity_misses += 1;
                    (
                        best_overall.slot_idx,
                        best_overall.slot_name.clone(),
                        base_route,
                    )
                }
            }
            Some(_) => {
                inner.affinity.remove(&key);
                inner.counters.affinity_misses += 1;
                (
                    best_overall.slot_idx,
                    best_overall.slot_name.clone(),
                    base_route,
                )
            }
            None => {
                inner.counters.affinity_misses += 1;
                (
                    best_overall.slot_idx,
                    best_overall.slot_name.clone(),
                    base_route,
                )
            }
        };

        store_affinity_locked(
            &mut inner,
            key,
            chosen_name,
            now,
            ttl_ms,
            cfg.affinity_max_entries,
        );
        Some((chosen_idx, route))
    }

    #[cfg(test)]
    pub(crate) fn affinity_len(&self) -> usize {
        self.lock().affinity.len()
    }
}

fn store_affinity_locked(
    inner: &mut LbInner,
    key: (String, u64),
    slot_name: String,
    now: u64,
    ttl_ms: u64,
    max_entries: usize,
) {
    if max_entries == 0 {
        return;
    }
    inner.tick = inner.tick.saturating_add(1);
    let tick = inner.tick;
    inner.affinity.insert(
        key,
        AffinityEntry {
            slot_name,
            updated_at_ms: now,
            last_used_tick: tick,
        },
    );
    if inner.affinity.len() > max_entries {
        let cutoff = now.saturating_sub(ttl_ms);
        inner.affinity.retain(|_, e| e.updated_at_ms >= cutoff);
    }
    while inner.affinity.len() > max_entries {
        let oldest = inner
            .affinity
            .iter()
            .min_by_key(|(_, e)| e.last_used_tick)
            .map(|(k, _)| k.clone());
        if let Some(k) = oldest {
            inner.affinity.remove(&k);
        } else {
            break;
        }
    }
}

#[cfg(test)]
#[path = "lb_tests.rs"]
mod tests;
