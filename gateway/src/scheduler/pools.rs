// gateway/src/scheduler/pools.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Heterogeneous virtual model pools (issue #78): map a logical model id such
//! as `"pool:code"` across an ordered list of concrete models deployed on
//! asymmetric hardware. Supports `quality_first`, `fastest`, and `weighted`
//! strategies, mid-request pool failover, `/v1/models` advertisement, and
//! `/admin/queue` runtime status summaries.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::ModelSpec;
use crate::error::GatewayError;
use crate::state::AppState;

static WEIGHTED_SEQ: AtomicU64 = AtomicU64::new(0);

// -- configuration ------------------------------------------------------------

/// Routing strategy for a virtual model pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolStrategy {
    #[default]
    QualityFirst,
    Fastest,
    Weighted,
}

impl PoolStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            PoolStrategy::QualityFirst => "quality_first",
            PoolStrategy::Fastest => "fastest",
            PoolStrategy::Weighted => "weighted",
        }
    }
}

/// Top-level `pools.<name>` config entry (additive, schema v1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PoolConfig {
    pub models: Vec<String>,
    pub strategy: PoolStrategy,
    pub overflow_wait_ms: u64,
    pub advertise_in_models: bool,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            models: Vec::new(),
            strategy: PoolStrategy::QualityFirst,
            overflow_wait_ms: 5000,
            advertise_in_models: true,
        }
    }
}

/// Validate all configured pools at startup and `/admin/reload`.
pub fn validate_pools(
    models: &BTreeMap<String, ModelSpec>,
    pools: &BTreeMap<String, PoolConfig>,
) -> Result<(), String> {
    let mut errors = Vec::new();
    for (name, pool) in pools {
        if name.trim().is_empty() {
            errors.push("pool name cannot be empty".to_string());
            continue;
        }
        if models.contains_key(name) {
            errors.push(format!("pool '{name}' collides with a configured model"));
        }
        if pool.models.is_empty() {
            errors.push(format!("pool '{name}' has an empty models list"));
        }
        for member in &pool.models {
            if !models.contains_key(member) {
                errors.push(format!("pool '{name}' references unknown model '{member}'"));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

// -- pure pool member selection -----------------------------------------------

/// Live scheduler readiness summary for one member model in a pool.
#[derive(Debug, Clone)]
pub struct PoolCandidate {
    pub model: String,
    /// True when at least one healthy, enabled, fitting slot exists.
    pub healthy: bool,
    /// True when at least one healthy Ready slot currently holds this model.
    pub ready: bool,
    /// Estimated wait time (ms) before serving, including cold load if unloaded.
    pub est_wait_ms: Option<f64>,
    /// Predicted total completion ETA (ms), including cold load if unloaded.
    pub est_completion_ms: Option<f64>,
    /// Sum of available weighted concurrency across healthy fitting slots.
    pub free_capacity: f64,
}

/// Outcome of resolving a virtual pool to a concrete member model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolPick {
    pub model: String,
    /// True when a `quality_first` pool overflowed past its primary member.
    pub overflowed: bool,
}

/// Pick one concrete model from a pool using the configured strategy.
/// `seq` drives deterministic weighted distribution. Returns `None` only when
/// zero members have any healthy fitting slot.
pub fn select_member(
    pool: &PoolConfig,
    candidates: &[PoolCandidate],
    seq: u64,
) -> Option<PoolPick> {
    let ordered: Vec<&PoolCandidate> = pool
        .models
        .iter()
        .filter_map(|m| candidates.iter().find(|c| c.model == *m && c.healthy))
        .collect();
    if ordered.is_empty() {
        return None;
    }
    let primary = pool.models.first().map(String::as_str);

    match pool.strategy {
        PoolStrategy::QualityFirst => {
            let mut best_fallback: Option<(&PoolCandidate, f64)> = None;
            for cand in &ordered {
                let wait = cand.est_wait_ms.unwrap_or(f64::MAX);
                if wait <= pool.overflow_wait_ms as f64 {
                    return Some(PoolPick {
                        overflowed: primary != Some(cand.model.as_str()),
                        model: cand.model.clone(),
                    });
                }
                if best_fallback.is_none_or(|(_, best)| wait < best) {
                    best_fallback = Some((cand, wait));
                }
            }
            best_fallback.map(|(cand, _)| PoolPick {
                overflowed: primary != Some(cand.model.as_str()),
                model: cand.model.clone(),
            })
        }
        PoolStrategy::Fastest => ordered
            .iter()
            .copied()
            .min_by(|a, b| {
                let ea = a.est_completion_ms.or(a.est_wait_ms).unwrap_or(f64::MAX);
                let eb = b.est_completion_ms.or(b.est_wait_ms).unwrap_or(f64::MAX);
                ea.total_cmp(&eb)
            })
            .map(|cand| PoolPick {
                model: cand.model.clone(),
                overflowed: false,
            }),
        PoolStrategy::Weighted => {
            let total: f64 = ordered.iter().map(|c| c.free_capacity.max(0.0)).sum();
            if total <= 0.0 {
                // Every healthy member is busy right now: fall back to lowest wait.
                return ordered
                    .iter()
                    .copied()
                    .min_by(|a, b| {
                        let wa = a.est_wait_ms.unwrap_or(f64::MAX);
                        let wb = b.est_wait_ms.unwrap_or(f64::MAX);
                        wa.total_cmp(&wb)
                    })
                    .map(|cand| PoolPick {
                        model: cand.model.clone(),
                        overflowed: false,
                    });
            }
            // Golden-ratio quasi-random sequence over [0, 1) for even weighted spread.
            let frac =
                ((seq.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 11) as f64) / ((1u64 << 53) as f64);
            let mut target = frac * total;
            for cand in &ordered {
                let cap = cand.free_capacity.max(0.0);
                if cap <= 0.0 {
                    continue;
                }
                if target < cap {
                    return Some(PoolPick {
                        model: cand.model.clone(),
                        overflowed: false,
                    });
                }
                target -= cap;
            }
            ordered.last().map(|cand| PoolPick {
                model: cand.model.clone(),
                overflowed: false,
            })
        }
    }
}

/// Ordered healthy fallback members of a pool after `failed_model` failed mid-request.
pub fn failover_candidates(
    pool: &PoolConfig,
    candidates: &[PoolCandidate],
    failed_model: &str,
) -> Vec<String> {
    pool.models
        .iter()
        .filter(|m| m.as_str() != failed_model)
        .filter(|m| candidates.iter().any(|c| c.model == **m && c.healthy))
        .cloned()
        .collect()
}

// -- gateway integration ------------------------------------------------------

/// Full result of resolving a client's `"model"` field (concrete, `auto`, or virtual pool).
#[derive(Debug, Clone)]
pub(crate) struct ResolvedTarget {
    pub model: String,
    pub pool: Option<String>,
    pub pool_overflowed: bool,
    pub resolved_via_alias_or_pool: bool,
    pub routing_source: Option<crate::scorecard::RoutingSource>,
    pub cloud_bypass: bool,
}

/// Resolve a virtual pool if `requested` matches a configured pool key.
/// Honors optional `X-LOCAILITY-Node` / `X-LOCAILITY-Slot` targeting headers
/// (with `X-LOCAILITY-Pin-Mode: strict` fast-fail or tier-safe fleet fallback).
/// Returns `Ok(None)` when `requested` is not a pool name.
pub(crate) fn resolve_if_pool(
    state: &AppState,
    requested: &str,
    headers: &axum::http::HeaderMap,
) -> Result<Option<ResolvedTarget>, GatewayError> {
    let (pool, cfg_clone) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        let Some(p) = cfg.pools.get(requested).cloned() else {
            return Ok(None);
        };
        (p, cfg.clone())
    };
    let (target_node, target_slot, strict_pin) = crate::lb::extract_target_pin(headers);
    let mut candidates = state.scheduler.pool_member_candidates(&pool.models);
    if target_node.is_some() || target_slot.is_some() {
        let snaps = state.scheduler.slot_snapshots();
        let target_snaps: Vec<_> = snaps
            .iter()
            .filter(|s| {
                s.node_healthy
                    && target_slot.as_deref().is_none_or(|ts| s.name == ts)
                    && target_node.as_deref().is_none_or(|tn| s.norm_node() == tn)
            })
            .collect();
        let scoped: Vec<PoolCandidate> = candidates
            .iter()
            .filter(|c| {
                let Some(spec) = cfg_clone.models.get(&c.model) else {
                    return false;
                };
                target_snaps.iter().any(|s| {
                    (spec.bypasses_mem_cap(&cfg_clone.runtime) || s.memory_gib >= spec.memory_gib)
                        && crate::device::model_fits_device(&spec.device, &s.device)
                        && crate::sched_nodes::pin_matches_slot(
                            &cfg_clone,
                            &s.name,
                            s.norm_node(),
                            &s.device,
                            &s.node_tags,
                            Some(spec),
                        )
                })
            })
            .cloned()
            .collect();
        if scoped.iter().any(|c| c.healthy) {
            candidates = scoped;
        } else if strict_pin {
            let label = target_slot
                .as_deref()
                .or(target_node.as_deref())
                .unwrap_or("target");
            return Err(GatewayError::node_unavailable(format!(
                "pool '{requested}' has no fitting member on strict target '{label}'"
            )));
        }
    }
    let seq = WEIGHTED_SEQ.fetch_add(1, Ordering::Relaxed);
    let Some(pick) = select_member(&pool, &candidates, seq) else {
        return Err(GatewayError::node_unavailable(format!(
            "pool '{requested}' has no healthy available member models"
        )));
    };
    if pick.overflowed {
        state.lb.note_pool_overflow();
    }
    Ok(Some(ResolvedTarget {
        model: pick.model,
        pool: Some(requested.to_string()),
        pool_overflowed: pick.overflowed,
        resolved_via_alias_or_pool: true,
        routing_source: None,
        cloud_bypass: false,
    }))
}

/// Pick the next healthy fallback member of `pool_name` after `failed_model` failed.
pub(crate) fn next_failover_member(
    state: &AppState,
    pool_name: &str,
    failed_model: &str,
) -> Option<String> {
    let pool = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        cfg.pools.get(pool_name).cloned()?
    };
    let candidates = state.scheduler.pool_member_candidates(&pool.models);
    failover_candidates(&pool, &candidates, failed_model)
        .into_iter()
        .next()
}

/// Append advertised virtual pool entries to `GET /v1/models` response data.
pub(crate) fn append_model_entries(state: &AppState, data: &mut Vec<Value>) {
    let pools: Vec<(String, PoolConfig)> = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        cfg.pools
            .iter()
            .filter(|(_, p)| p.advertise_in_models)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    for (name, pool) in pools {
        let loaded = pool
            .models
            .iter()
            .any(|m| state.scheduler.model_location(m).0);
        data.push(json!({
            "id": name,
            "object": "model",
            "owned_by": "local-pool",
            "loaded": loaded,
            "members": pool.models,
            "strategy": pool.strategy.as_str(),
        }));
    }
}

/// Build the `pools` runtime status object for `GET /admin/queue` and dashboard WS.
pub(crate) fn runtime_summary(
    pools: &BTreeMap<String, PoolConfig>,
    candidates_for: impl Fn(&[String]) -> Vec<PoolCandidate>,
) -> Value {
    let mut map = serde_json::Map::new();
    for (name, pool) in pools {
        let cands = candidates_for(&pool.models);
        let members: Vec<Value> = pool
            .models
            .iter()
            .map(|m| {
                let c = cands.iter().find(|c| c.model == *m);
                json!({
                    "model": m,
                    "healthy": c.is_some_and(|x| x.healthy),
                    "ready": c.is_some_and(|x| x.ready),
                    "est_wait_ms": c.and_then(|x| x.est_wait_ms).map(|w| w.round().max(0.0) as u64),
                })
            })
            .collect();
        map.insert(
            name.clone(),
            json!({
                "strategy": pool.strategy.as_str(),
                "overflow_wait_ms": pool.overflow_wait_ms,
                "advertise_in_models": pool.advertise_in_models,
                "members": members,
            }),
        );
    }
    Value::Object(map)
}

#[cfg(test)]
#[path = "pools_tests.rs"]
mod tests;
