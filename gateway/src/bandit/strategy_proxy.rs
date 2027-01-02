// gateway/src/bandit/strategy_proxy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live `/v1/*` proxy auto-model target resolution (`model: "auto"` and
//! `model: "auto:<task|tier>"`), extracted from `strategy.rs` to keep planning
//! and live proxy dispatch modular.

use axum::http::HeaderMap;
use serde_json::Value;

use crate::config::ProxyCloudBypassAction;
use crate::error::GatewayError;
use crate::scorecard::RoutingSource;
use crate::selector::{self, BanditContext, PickRequest, SlotSnapshot, Tier};
use crate::state::AppState;
use crate::strategy_history::load_model_perf_stats;

use super::analyze_request_body;
use super::signals::OVERHEAD_TOKENS;

/// Resolved auto-routing metadata for `/v1/*` proxy endpoints.
#[derive(Debug, Clone)]
pub(crate) struct AutoModelResolution {
    pub model: String,
    pub routing_source: Option<RoutingSource>,
    pub cloud_bypass: bool,
}

/// Resolve `model` for a live gateway proxy request, returning the concrete model
/// plus probabilistic routing source and cloud-bypass recommendation.
pub(crate) fn resolve_auto_target_for_request(
    state: &AppState,
    headers: &HeaderMap,
    body_json: &mut Value,
) -> Result<AutoModelResolution, GatewayError> {
    let mut model = match body_json.get("model").and_then(Value::as_str) {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => {
            return Err(GatewayError::invalid_request(
                "request body has no \"model\"",
            ))
        }
    };
    let mut routing_source = None;
    let mut cloud_bypass = false;
    if let Some((explicit_task, explicit_tier)) = selector::parse_auto_target(&model) {
        let header_facet = headers
            .get("X-LOCAILITY-Facet")
            .or_else(|| headers.get("X-LOCAILITY-Task-Kind"))
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let hint = header_facet.as_deref().or(explicit_task.as_deref());
        let task_req = crate::proxy::extract_task_request(headers);
        let step = task_req.as_ref().and_then(|t| t.step);
        let steps_declared = task_req.as_ref().and_then(|t| t.steps_declared);
        let analysis = analyze_request_body(body_json, hint, step, steps_declared);
        let history = state
            .usage
            .conn
            .lock()
            .ok()
            .map(|c| load_model_perf_stats(&c))
            .filter(|m| !m.is_empty());

        let effective_task = explicit_task
            .or_else(|| header_facet.clone())
            .or_else(|| Some(analysis.inferred_task.clone()));
        let effective_facet = header_facet.or_else(|| {
            (analysis.inferred_facet != "general").then(|| analysis.inferred_facet.clone())
        });
        let parsed_modalities: Vec<crate::facets::Modality> = analysis
            .required_modalities
            .iter()
            .filter_map(|m| crate::facets::Modality::parse(m))
            .collect();
        let mut effective_tier = explicit_tier.or(Some(analysis.inferred_tier));
        let mut min_tier = effective_tier.unwrap_or(Tier::Medium);
        let min_context =
            (analysis.input_tokens > OVERHEAD_TOKENS).then_some(analysis.min_context_tokens);
        let (target_node, mut target_slot, strict_pin) = crate::lb::extract_target_pin(headers);
        let mut allow_downgrade = headers
            .get("X-LOCAILITY-Allow-Tier-Downgrade")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("true"));
        let urgency = headers
            .get("X-LOCAILITY-Urgency")
            .and_then(|v| v.to_str().ok())
            .and_then(crate::config::RequestUrgency::parse);
        let optimize = crate::optimization::parse_optimize_header(headers);
        let explicit_retry = headers
            .get("X-LOCAILITY-Retry")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
            });
        let max_latency_s = headers
            .get("X-LOCAILITY-Max-Latency-Ms")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|&ms| ms.is_finite() && ms > 0.0)
            .map(|ms| ms / 1000.0);

        let (pick, bypass_action) = {
            let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
            let slots = state.scheduler.slot_snapshots();
            let mut disable_downtier = false;
            if target_node.is_none() && target_slot.is_none() && !analysis.strict_modality_gate {
                let held_snap = task_req.as_ref().and_then(|tr| {
                    state.task_holds.held_snapshot_sync(&tr.id).or_else(|| {
                        let sname = state.scheduler.held_slot_for_task(&tr.id)?;
                        let mdl = slots
                            .iter()
                            .find(|s| s.name == sname)
                            .and_then(|s| s.model.clone())
                            .unwrap_or_default();
                        Some(crate::strategy_hybrid::HeldTaskSnapshot {
                            slot_name: sname,
                            model: mdl,
                            steps_done: 0,
                            rounds: 0,
                        })
                    })
                });
                let hybrid = crate::strategy_hybrid::evaluate_hybrid_task_prompt(
                    &cfg,
                    &slots,
                    held_snap.as_ref(),
                    min_tier,
                    step,
                    explicit_retry,
                );
                target_slot = hybrid.target_slot_override;
                min_tier = hybrid.min_tier_floor;
                if hybrid.disable_downtier {
                    effective_tier = Some(min_tier);
                    disable_downtier = true;
                }
                if hybrid.reason == "task_anchor_warm" && !hybrid.disable_downtier {
                    allow_downgrade = true;
                }
            }
            let req = PickRequest {
                task: effective_task,
                tier: effective_tier,
                allow_swap: false,
                require_downloaded: false,
                memory_budget_gib: None,
                min_context,
                history,
                urgency,
                max_latency_s,
                optimize,
                disable_downtier,
                facet: effective_facet,
                required_modalities: parsed_modalities,
                strict_modality_gate: analysis.strict_modality_gate,
            };
            let bctx = BanditContext {
                state_dir: Some(state.usage.state_dir.clone()),
                input_tokens: (analysis.input_tokens > OVERHEAD_TOKENS)
                    .then_some(analysis.input_tokens),
                rng_seed: None,
                remote_fingerprints: Some(state.node_health.remote_fingerprints()),
            };
            let resolved_pick = if target_node.is_some() || target_slot.is_some() {
                let scoped: Vec<SlotSnapshot> = slots
                    .iter()
                    .filter(|s| {
                        s.node_healthy
                            && target_slot.as_deref().is_none_or(|ts| s.name == ts)
                            && target_node.as_deref().is_none_or(|tn| s.norm_node() == tn)
                    })
                    .cloned()
                    .collect();
                if !scoped.is_empty() {
                    if let Ok(scoped_pick) =
                        selector::select_model_with_bandit(&cfg, &scoped, &|_| true, &req, &bctx)
                    {
                        if allow_downgrade || scoped_pick.tier >= min_tier {
                            Ok(scoped_pick)
                        } else if strict_pin {
                            return Err(GatewayError::node_unavailable(format!(
                                "strict target cannot satisfy '{}' tier floor",
                                min_tier.as_str()
                            )));
                        } else {
                            selector::select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx)
                        }
                    } else if strict_pin {
                        return Err(GatewayError::node_unavailable(
                            "strict target node/slot cannot fit any configured model".to_string(),
                        ));
                    } else {
                        selector::select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx)
                    }
                } else if strict_pin {
                    let label = target_slot
                        .as_deref()
                        .or(target_node.as_deref())
                        .unwrap_or("target");
                    return Err(GatewayError::node_unavailable(format!(
                        "strict target '{label}' is unavailable or unhealthy"
                    )));
                } else {
                    selector::select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx)
                }
            } else {
                selector::select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx)
            };
            (resolved_pick, cfg.router.proxy_cloud_bypass_action)
        };
        match pick {
            Ok(picked) => {
                routing_source = picked.routing_source;
                cloud_bypass = picked.cloud_bypass.unwrap_or(false);
                if cloud_bypass && bypass_action == ProxyCloudBypassAction::Reject {
                    let skip_rec = crate::usage::UsageRecord {
                        kind: "skip".to_string(),
                        model: Some(picked.model),
                        reason: Some(RoutingSource::BanditCloudBypass.as_str().to_string()),
                        status: Some(503),
                        outcome: Some("cloud_bypass".to_string()),
                        ..crate::usage::UsageRecord::default()
                    };
                    let _ = state.usage.append_sync(&skip_rec);
                    return Err(GatewayError {
                        status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        code: "bandit_cloud_bypass",
                        err_type: "gateway",
                        retry_after: None,
                        message: picked.reason,
                        capacity: None,
                        cancel_reason: None,
                    });
                }
                model = picked.model;
                if let Some(obj) = body_json.as_object_mut() {
                    obj.insert("model".to_string(), Value::String(model.clone()));
                }
            }
            Err(msg) => return Err(GatewayError::unknown_model(msg)),
        }
    }
    Ok(AutoModelResolution {
        model,
        routing_source,
        cloud_bypass,
    })
}
