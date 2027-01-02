// crates/locaility-server/src/bench/calibrate_record.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Scorecard persistence helpers for `locaility bench calibrate`, ascending
//! quick-bench ladders, and cooperative specialty idle micro-calibration probes.

use std::path::Path;

use serde_json::Value;

use crate::bench::stream::CaseResult;
use crate::config::Config;
use crate::scorecard::store::{apply_task_outcome, open_readwrite};
use crate::scorecard::{ScorecardKey, TaskOutcome};

/// True when a benchmark case failed before generating any tokens due to an HTTP,
/// load, or hardware-capacity refusal rather than a model answer failure.
fn is_pre_inference_transport_error(r: &CaseResult) -> bool {
    !r.passed && r.error.is_some() && r.completion_tokens == 0
}

/// Record benchmark case outcomes into `model_scorecards` and, when `role` maps to
/// a canonical specialty facet, into `facet_scorecards` across its ancestor lineage.
pub fn record_bench_cases_with_role(
    state_dir: &Path,
    cfg: &Config,
    base_key: &ScorecardKey,
    role: Option<&str>,
    results: &[CaseResult],
    energy_json: Option<&Value>,
) {
    let evaluable: Vec<&CaseResult> = results
        .iter()
        .filter(|r| !is_pre_inference_transport_error(r))
        .collect();
    if evaluable.is_empty() {
        return;
    }
    let Ok(conn) = open_readwrite(state_dir) else {
        return;
    };
    let total_wh = energy_json
        .and_then(|e| {
            e.get("net_wh")
                .and_then(Value::as_f64)
                .or_else(|| e.get("total_wh").and_then(Value::as_f64))
        })
        .filter(|v| v.is_finite() && *v >= 0.0);
    let per_case_wh = total_wh.map(|w| w / (evaluable.len() as f64));
    let canonical_facet =
        role.and_then(crate::bench::auto_probe_facets::bench_role_to_canonical_facet);
    let skip_base_card = cfg
        .models
        .get(&base_key.model_id)
        .is_some_and(|s| crate::runtime::engines::is_dedicated_media_runtime(s.runtime.as_deref()));
    for r in evaluable {
        let latency_ms = (r.elapsed_ms > 0.0).then_some(r.elapsed_ms);
        let tok_s = (r.tok_s > 0.0).then_some(r.tok_s);
        if !skip_base_card {
            let _ = apply_task_outcome(
                &conn,
                &TaskOutcome {
                    key: base_key.clone(),
                    local_passed: r.passed,
                    cloud_reviews: 0,
                    escalated_to_cloud: false,
                    latency_ms,
                    tok_s,
                    measured_wh: per_case_wh,
                    is_bootstrap_seed: true,
                    prior_source: Some("bench_calibrate".to_string()),
                },
                &cfg.router,
            );
        }
        if let Some(ref facet) = canonical_facet {
            let _ = crate::scorecard::facet_store::record_facet_lineage_outcome(
                &conn,
                &base_key.node_id,
                &base_key.hardware_fingerprint,
                &base_key.model_id,
                Some(facet.as_str()),
                base_key.task_tier,
                r.passed,
                false,
                latency_ms,
                tok_s,
                per_case_wh,
                &cfg.router,
            );
        }
    }
}

/// Record specialty idle-probe case outcomes strictly into `facet_scorecards` so
/// cross-tier specialty probing updates Empirical-Bayes facet posteriors without
/// skewing out-of-tier `model_scorecards` escalation thresholds.
pub fn record_facet_only_cases(
    state_dir: &Path,
    cfg: &Config,
    base_key: &ScorecardKey,
    role_or_facet: &str,
    results: &[CaseResult],
) {
    let evaluable: Vec<&CaseResult> = results
        .iter()
        .filter(|r| !is_pre_inference_transport_error(r))
        .collect();
    if evaluable.is_empty() {
        return;
    }
    let Some(facet) = crate::bench::auto_probe_facets::bench_role_to_canonical_facet(role_or_facet)
    else {
        return;
    };
    let Ok(conn) = open_readwrite(state_dir) else {
        return;
    };
    for r in evaluable {
        let latency_ms = (r.elapsed_ms > 0.0).then_some(r.elapsed_ms);
        let tok_s = (r.tok_s > 0.0).then_some(r.tok_s);
        let _ = crate::scorecard::facet_store::record_facet_lineage_outcome(
            &conn,
            &base_key.node_id,
            &base_key.hardware_fingerprint,
            &base_key.model_id,
            Some(facet.as_str()),
            base_key.task_tier,
            r.passed,
            false,
            latency_ms,
            tok_s,
            None,
            &cfg.router,
        );
    }
}
