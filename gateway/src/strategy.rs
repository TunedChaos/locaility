// gateway/src/strategy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Automatic per-task and per-step local model and multi-model strategy
//! selection (issue #30).
//!
//! Analyzes prompt complexity, context requirements, step hints, live slot
//! topology, and historical usage/benchmark performance to choose between:
//! single small model, single large model, sequential multi-model chain
//! (`draft -> critique -> revise`), or parallel multi-slot fan-out.

use std::collections::BTreeMap;

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{Config, ModelSpec, ProxyCloudBypassAction};
use crate::error::GatewayError;
use crate::scorecard::RoutingSource;
use crate::selector::{self, BanditContext, PickRequest, SlotSnapshot, Tier};
use crate::state::AppState;
use crate::strategy_history::{load_model_perf_stats, ModelPerfStats};

#[path = "strategy_signals.rs"]
mod signals;
use signals::OVERHEAD_TOKENS;
pub use signals::{analyze_prompt, analyze_request_body};

const DEFAULT_TOK_S: f64 = 25.0;
const DEFAULT_TTFT_MS: f64 = 600.0;
const SWAP_SECONDS_PER_GIB: f64 = 0.6;
const ESTIMATED_OUTPUT_TOKENS: f64 = 512.0;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionStrategy {
    SingleSmall,
    SingleLarge,
    Chain,
    Parallel,
}

impl ExecutionStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            ExecutionStrategy::SingleSmall => "single-small",
            ExecutionStrategy::SingleLarge => "single-large",
            ExecutionStrategy::Chain => "chain",
            ExecutionStrategy::Parallel => "parallel",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PlanStep {
    pub role: String,
    pub model: String,
    pub tier: Tier,
    pub node: Option<String>,
    pub slot: Option<String>,
    pub device: Option<String>,
    pub subtask: Option<String>,
    pub would_swap: bool,
    pub rationale: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_hint: Option<crate::profiles::ProfilePlanHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_cmd_hint: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
pub struct StrategyPlan {
    pub strategy: ExecutionStrategy,
    pub inferred_task: String,
    pub inferred_tier: Tier,
    pub min_context_tokens: usize,
    pub signals: Vec<String>,
    pub steps: Vec<PlanStep>,
    pub estimated_latency_s: f64,
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_source: Option<RoutingSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_bypass: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct PlanRequest {
    pub task: Option<String>,
    pub tier: Option<Tier>,
    pub prompt: String,
    pub min_context: Option<usize>,
    pub allow_swap: bool,
    pub allow_chain: bool,
    pub require_downloaded: bool,
    pub subtasks: Vec<String>,
    pub step: Option<i64>,
    pub steps_declared: Option<i64>,
    pub memory_budget_gib: Option<f64>,
    pub history: Option<BTreeMap<String, ModelPerfStats>>,
    pub urgency: Option<crate::config::RequestUrgency>,
    pub max_latency_s: Option<f64>,
    pub optimize: Option<crate::config::OptimizationProfile>,
}

fn slot_device_for(slots: &[SlotSnapshot], slot_name: Option<&str>) -> Option<String> {
    let name = slot_name?;
    slots
        .iter()
        .find(|s| s.name == name)
        .map(|s| s.device.clone())
}

fn expected_gen_s(stats: Option<&ModelPerfStats>) -> f64 {
    let tok_s = stats
        .map(|s| s.avg_tok_s)
        .filter(|v| *v > 1.0)
        .unwrap_or(DEFAULT_TOK_S);
    let ttft = stats
        .map(|s| s.avg_ttft_ms)
        .filter(|v| *v > 0.0)
        .unwrap_or(DEFAULT_TTFT_MS);
    ESTIMATED_OUTPUT_TOKENS / tok_s + ttft / 1000.0
}

fn model_swap_s(cfg: &Config, model: &str, would_swap: bool) -> f64 {
    if !would_swap {
        return 0.0;
    }
    let gib = cfg
        .models
        .get(model)
        .map(|m| {
            if m.memory_gib > 0.0 {
                m.memory_gib
            } else {
                m.size_gib.unwrap_or(8.0)
            }
        })
        .unwrap_or(8.0);
    gib.max(1.0) * SWAP_SECONDS_PER_GIB
}

fn model_fits_context(spec: &ModelSpec, min_context: usize) -> bool {
    min_context == 0 || spec.context.is_none_or(|c| c >= min_context)
}

fn round_1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Select a complete per-task execution strategy (`single-small`,
/// `single-large`, `chain`, or `parallel`) from prompt signals, live slot
/// topology, and model performance history.
pub fn select_plan(
    cfg: &Config,
    slots: &[SlotSnapshot],
    is_downloaded: &dyn Fn(&ModelSpec) -> bool,
    req: &PlanRequest,
) -> Result<StrategyPlan, String> {
    let analysis = analyze_prompt(
        &req.prompt,
        None,
        req.task.as_deref(),
        req.step,
        req.steps_declared,
        None,
    );
    let effective_task = req
        .task
        .clone()
        .unwrap_or_else(|| analysis.inferred_task.clone());
    let effective_tier = req.tier.unwrap_or(analysis.inferred_tier);
    let min_context = req
        .min_context
        .unwrap_or(0)
        .max(if req.prompt.trim().is_empty() {
            0
        } else {
            analysis.min_context_tokens
        });
    let history = req.history.clone().unwrap_or_default();

    // 1. Parallel multi-slot / GPU+CPU / multi-node fan-out for independent subtasks.
    if req.subtasks.len() > 1 {
        let idle_slots: Vec<SlotSnapshot> = slots
            .iter()
            .filter(|s| s.node_healthy && !s.is_busy())
            .cloned()
            .collect();
        if idle_slots.len() >= 2 {
            let mut steps = Vec::new();
            let mut max_latency = 0.0f64;
            let mut nodes = std::collections::BTreeSet::new();
            let mut devices = std::collections::BTreeSet::new();
            for (i, subtask) in req.subtasks.iter().enumerate() {
                let target_slot = &idle_slots[i % idle_slots.len()];
                let single_slot = [target_slot.clone()];
                let sub_analysis = analyze_prompt(subtask, None, None, None, None, None);
                let pick_req = PickRequest {
                    task: Some(sub_analysis.inferred_task.clone()),
                    tier: req.tier.or(Some(sub_analysis.inferred_tier)),
                    allow_swap: req.allow_swap,
                    require_downloaded: req.require_downloaded,
                    memory_budget_gib: req.memory_budget_gib,
                    min_context: (min_context > 0).then_some(min_context),
                    history: (!history.is_empty()).then(|| history.clone()),
                    urgency: req.urgency,
                    max_latency_s: req.max_latency_s,
                    optimize: req.optimize,
                    disable_downtier: false,
                };
                if let Ok(pick) =
                    selector::select_model(cfg, &single_slot, is_downloaded, &pick_req)
                {
                    let dev = target_slot.device.clone();
                    nodes.insert(target_slot.norm_node().to_string());
                    devices.insert(dev.clone());
                    let step_lat = model_swap_s(cfg, &pick.model, pick.would_swap)
                        + expected_gen_s(history.get(&pick.model));
                    max_latency = max_latency.max(step_lat);
                    let profile_hint = Some(crate::profiles::plan_hint_for_model(
                        cfg,
                        None,
                        &pick.model,
                        Some(&sub_analysis.inferred_task),
                    ));
                    steps.push(PlanStep {
                        role: format!("subtask-{}", i + 1),
                        model: pick.model,
                        tier: pick.tier,
                        node: Some(target_slot.norm_node().to_string()),
                        slot: Some(target_slot.name.clone()),
                        device: Some(dev),
                        subtask: Some(subtask.clone()),
                        would_swap: pick.would_swap,
                        rationale: pick.reason,
                        profile_hint,
                        harness: None,
                        harness_mode: None,
                        harness_cmd_hint: None,
                    });
                }
            }
            if steps.len() == req.subtasks.len() {
                let topology = if nodes.len() > 1 {
                    "multi-node fan-out"
                } else if devices.contains("gpu") && devices.contains("cpu") {
                    "gpu+cpu split"
                } else {
                    "multi-slot fan-out"
                };
                return Ok(StrategyPlan {
                    strategy: ExecutionStrategy::Parallel,
                    inferred_task: effective_task,
                    inferred_tier: effective_tier,
                    min_context_tokens: min_context,
                    signals: analysis.signals,
                    steps,
                    estimated_latency_s: round_1(max_latency),
                    rationale: format!(
                        "{} independent subtasks scheduled via {}",
                        req.subtasks.len(),
                        topology
                    ),
                    routing_source: None,
                    expected_cost_usd: None,
                    cloud_bypass: None,
                });
            }
        }
    }

    // Primary single-model selection via the swap- and history-aware selector.
    let primary_req = PickRequest {
        task: Some(effective_task.clone()),
        tier: Some(effective_tier),
        allow_swap: req.allow_swap,
        require_downloaded: req.require_downloaded,
        memory_budget_gib: req.memory_budget_gib,
        min_context: (min_context > 0).then_some(min_context),
        history: (!history.is_empty()).then(|| history.clone()),
        urgency: req.urgency,
        max_latency_s: req.max_latency_s,
        optimize: req.optimize,
        disable_downtier: false,
    };
    let primary_bctx = BanditContext {
        state_dir: cfg
            .source_path
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf),
        input_tokens: (analysis.input_tokens > OVERHEAD_TOKENS).then_some(analysis.input_tokens),
        rng_seed: None,
        remote_fingerprints: None,
    };
    let primary =
        selector::select_model_with_bandit(cfg, slots, is_downloaded, &primary_req, &primary_bctx)?;
    let primary_dev = slot_device_for(slots, primary.slot.as_deref());
    let primary_swap = model_swap_s(cfg, &primary.model, primary.would_swap);
    let primary_gen = expected_gen_s(history.get(&primary.model));

    // 2. Chained multi-model pass (`draft -> critique -> revise`) for complex
    //    tasks when allowed and a distinct capable critic model is available
    //    without thrashing a busy single slot.
    let eff_allow_chain = req.allow_chain
        || crate::optimization::resolve_optimization_policy(
            cfg,
            Some(&effective_task),
            req.optimize,
            crate::energy::ups::latest_ups_snapshot().on_battery_active,
        )
        .allow_auto_chain;
    if eff_allow_chain && (analysis.is_complex() || effective_tier == Tier::Large) {
        let critic_candidates: Vec<(&String, &ModelSpec)> = cfg
            .models
            .iter()
            .filter(|(name, spec)| {
                name.as_str() != primary.model.as_str()
                    && (!req.require_downloaded || is_downloaded(spec))
                    && model_fits_context(spec, min_context)
                    && slots.iter().any(|s| {
                        s.node_healthy
                            && s.memory_gib >= spec.memory_gib
                            && crate::sched_nodes::pin_matches_slot(
                                cfg,
                                &s.name,
                                s.norm_node(),
                                &s.device,
                                &s.node_tags,
                                Some(spec),
                            )
                    })
            })
            .collect();

        if !critic_candidates.is_empty() {
            // Pick best critic: prefer warm-idle or empty-idle slot, then highest history score.
            let best_critic = critic_candidates
                .into_iter()
                .map(|(name, spec)| {
                    let warm = slots.iter().find(|s| {
                        s.node_healthy
                            && s.ready
                            && !s.is_busy()
                            && s.model.as_deref() == Some(name.as_str())
                    });
                    let empty = slots.iter().find(|s| {
                        s.node_healthy
                            && !s.is_busy()
                            && s.model.is_none()
                            && s.memory_gib >= spec.memory_gib
                            && Some(s.name.as_str()) != primary.slot.as_deref()
                    });
                    let chosen = warm.or(empty);
                    let swap_cost = if chosen.is_some() {
                        0.0
                    } else {
                        model_swap_s(cfg, name, true)
                    };
                    let score = history
                        .get(name.as_str())
                        .map(ModelPerfStats::composite_score)
                        .unwrap_or(0.0);
                    let tier = selector::infer_tier(name, spec);
                    (name, tier, chosen, swap_cost, score)
                })
                .min_by(|a, b| {
                    a.3.total_cmp(&b.3)
                        .then_with(|| b.4.total_cmp(&a.4))
                        .then_with(|| a.0.cmp(b.0))
                });

            if let Some((critic_name, critic_tier, critic_slot, critic_swap, critic_score)) =
                best_critic
            {
                let primary_score = history
                    .get(&primary.model)
                    .map(ModelPerfStats::composite_score)
                    .unwrap_or(0.0);
                let quality_gain = (critic_score - primary_score).max(0.10);
                let no_eviction = critic_slot.is_some() && !primary.would_swap;
                let swap_justified = req.allow_swap && (quality_gain * 80.0 >= critic_swap);
                if no_eviction || swap_justified {
                    let critic_gen = expected_gen_s(history.get(critic_name.as_str()));
                    let primary_hint = Some(crate::profiles::plan_hint_for_model(
                        cfg,
                        None,
                        &primary.model,
                        Some(&effective_task),
                    ));
                    let critic_hint = Some(crate::profiles::plan_hint_for_model(
                        cfg,
                        None,
                        critic_name,
                        Some("review"),
                    ));
                    let mut steps = vec![
                        PlanStep {
                            role: "draft".to_string(),
                            model: primary.model.clone(),
                            tier: primary.tier,
                            node: primary.node.clone(),
                            slot: primary.slot.clone(),
                            device: primary_dev.clone(),
                            subtask: None,
                            would_swap: primary.would_swap,
                            rationale: primary.reason.clone(),
                            profile_hint: primary_hint.clone(),
                            harness: None,
                            harness_mode: None,
                            harness_cmd_hint: None,
                        },
                        PlanStep {
                            role: "critique".to_string(),
                            model: critic_name.clone(),
                            tier: critic_tier,
                            node: critic_slot.map(|s| s.norm_node().to_string()),
                            slot: critic_slot.map(|s| s.name.clone()),
                            device: critic_slot.map(|s| s.device.clone()),
                            subtask: None,
                            would_swap: critic_slot.is_none(),
                            rationale: if critic_slot.is_some() {
                                "distinct critic model runs on idle slot without eviction"
                                    .to_string()
                            } else {
                                "distinct critic model swaps in because quality gain justifies swap"
                                    .to_string()
                            },
                            profile_hint: critic_hint,
                            harness: None,
                            harness_mode: None,
                            harness_cmd_hint: None,
                        },
                    ];
                    let mut total_s = primary_swap + primary_gen + critic_swap + critic_gen;
                    if matches!(effective_task.as_str(), "coding" | "reasoning" | "review") {
                        steps.push(PlanStep {
                            role: "revise".to_string(),
                            model: primary.model.clone(),
                            tier: primary.tier,
                            node: primary.node.clone(),
                            slot: primary.slot.clone(),
                            device: primary_dev,
                            subtask: None,
                            would_swap: critic_slot.is_none(),
                            rationale: "primary model incorporates critique feedback".to_string(),
                            profile_hint: primary_hint,
                            harness: None,
                            harness_mode: None,
                            harness_cmd_hint: None,
                        });
                        total_s += primary_gen
                            + if critic_slot.is_none() {
                                primary_swap
                            } else {
                                0.0
                            };
                    }
                    return Ok(StrategyPlan {
                        strategy: ExecutionStrategy::Chain,
                        inferred_task: effective_task,
                        inferred_tier: effective_tier,
                        min_context_tokens: min_context,
                        signals: analysis.signals,
                        steps,
                        estimated_latency_s: round_1(total_s),
                        rationale: if no_eviction {
                            "multi-model draft/critique chain using concurrent capacity without eviction"
                                .to_string()
                        } else {
                            "multi-model draft/critique chain justified by quality gain over swap cost"
                                .to_string()
                        },
                        routing_source: primary.routing_source,
                        expected_cost_usd: primary.expected_cost_usd,
                        cloud_bypass: primary.cloud_bypass,
                    });
                }
            }
        }
    }

    // 3. Default single-model execution.
    let strategy = match primary.tier {
        Tier::Small => ExecutionStrategy::SingleSmall,
        Tier::Medium | Tier::Large => ExecutionStrategy::SingleLarge,
    };
    let profile_hint = Some(crate::profiles::plan_hint_for_model(
        cfg,
        None,
        &primary.model,
        Some(&effective_task),
    ));
    Ok(StrategyPlan {
        strategy,
        inferred_task: effective_task,
        inferred_tier: effective_tier,
        min_context_tokens: min_context,
        signals: analysis.signals,
        steps: vec![PlanStep {
            role: "generate".to_string(),
            model: primary.model,
            tier: primary.tier,
            node: primary.node,
            slot: primary.slot,
            device: primary_dev,
            subtask: None,
            would_swap: primary.would_swap,
            rationale: primary.reason.clone(),
            profile_hint,
            harness: None,
            harness_mode: None,
            harness_cmd_hint: None,
        }],
        estimated_latency_s: round_1(primary_swap + primary_gen),
        rationale: primary.reason,
        routing_source: primary.routing_source,
        expected_cost_usd: primary.expected_cost_usd,
        cloud_bypass: primary.cloud_bypass,
    })
}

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
        let task_req = crate::proxy::extract_task_request(headers);
        let step = task_req.as_ref().and_then(|t| t.step);
        let steps_declared = task_req.as_ref().and_then(|t| t.steps_declared);
        let analysis =
            analyze_request_body(body_json, explicit_task.as_deref(), step, steps_declared);
        let history = state
            .usage
            .conn
            .lock()
            .ok()
            .map(|c| load_model_perf_stats(&c))
            .filter(|m| !m.is_empty());

        let effective_task = explicit_task.or_else(|| Some(analysis.inferred_task.clone()));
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
            if target_node.is_none() && target_slot.is_none() {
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

#[cfg(test)]
#[path = "strategy_tests.rs"]
mod tests;
