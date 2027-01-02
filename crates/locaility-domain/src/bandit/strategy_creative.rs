// crates/locaility-domain/src/bandit/strategy_creative.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-role creative 3D/DCC/shader/CAD render-critique chain planner
//! (`author -> [asset_gen] -> render_critic`) for `strategy::select_plan`.

use std::collections::BTreeMap;

use crate::config::{Config, ModelSpec};
use crate::facets::Modality;
use crate::selector::{self, PickResult, SlotSnapshot, Tier};
use crate::strategy_history::ModelPerfStats;

use super::{
    expected_gen_s, model_swap_s, round_1, ExecutionStrategy, PlanRequest, PlanStep, StrategyPlan,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn try_plan_creative_vlm_chain(
    cfg: &Config,
    slots: &[SlotSnapshot],
    is_downloaded: &dyn Fn(&ModelSpec) -> bool,
    req: &PlanRequest,
    primary: &PickResult,
    primary_dev: Option<String>,
    primary_swap: f64,
    primary_gen: f64,
    effective_tier: Tier,
    min_context: usize,
    base_signals: &[String],
    history: &BTreeMap<String, ModelPerfStats>,
) -> Option<StrategyPlan> {
    let facet_info = crate::facets::extract_prompt_facets(&req.prompt, None, req.task.as_deref());
    if !facet_info.prefers_vlm_critic {
        return None;
    }

    let slot_fits = |spec: &ModelSpec, s: &SlotSnapshot| -> bool {
        s.node_healthy
            && s.memory_gib >= spec.memory_gib
            && match spec.pin.as_ref() {
                None => true,
                Some(serde_json::Value::String(p)) => {
                    let pt = p.trim();
                    pt.is_empty() || pt.eq_ignore_ascii_case(&s.name)
                }
                Some(serde_json::Value::Array(arr)) => {
                    arr.is_empty()
                        || arr.iter().any(|v| {
                            v.as_str()
                                .is_some_and(|p| p.trim().eq_ignore_ascii_case(&s.name))
                        })
                }
                Some(_) => true,
            }
    };

    let find_modality_slot = |target_mod: Modality,
                              claimed_slots: &[&str]|
     -> Option<(String, Tier, Option<&SlotSnapshot>)> {
        cfg.models
            .iter()
            .filter(|(name, spec)| {
                (!req.require_downloaded || is_downloaded(spec))
                    && crate::facets::effective_model_modalities(name, spec).contains(&target_mod)
                    && (slots.is_empty() || slots.iter().any(|s| slot_fits(spec, s)))
            })
            .filter_map(|(name, spec)| {
                let warm = slots.iter().find(|s| {
                    slot_fits(spec, s)
                        && s.ready
                        && !s.is_busy()
                        && s.model.as_deref() == Some(name.as_str())
                });
                let empty = slots.iter().find(|s| {
                    slot_fits(spec, s)
                        && !s.is_busy()
                        && s.model.is_none()
                        && !claimed_slots.contains(&s.name.as_str())
                });
                let chosen = warm.or(empty);
                if chosen.is_none() && !req.allow_swap {
                    return None;
                }
                Some((name.clone(), selector::infer_tier(name, spec), chosen))
            })
            .min_by_key(|(name, _, s)| (s.is_none() as u8, name.clone()))
    };

    let mut claimed: Vec<&str> = primary.slot.as_deref().into_iter().collect();

    let lower_p = req.prompt.to_ascii_lowercase();
    let wants_tex = facet_info
        .secondary_facets
        .iter()
        .any(|f| f.root_domain() == "art-2d")
        || [
            "pbr texture",
            "normal map",
            "roughness map",
            "albedo",
            "seamless texture",
        ]
        .iter()
        .any(|k| lower_p.contains(k));
    let wants_mesh = facet_info
        .secondary_facets
        .iter()
        .any(|f| f.as_str() == "spatial-3d/mesh/generation")
        || [
            "image to 3d",
            "text to 3d",
            "3d mesh generation",
            "base mesh",
        ]
        .iter()
        .any(|k| lower_p.contains(k));

    let asset_step = if wants_mesh {
        find_modality_slot(Modality::Mesh3dOut, &claimed)
    } else if wants_tex {
        find_modality_slot(Modality::ImageOut, &claimed)
    } else {
        None
    };
    if let Some((_, _, Some(aslot))) = asset_step.as_ref() {
        claimed.push(aslot.name.as_str());
    }

    let (vlm_name, vlm_tier, vlm_slot) = find_modality_slot(Modality::ImageIn, &claimed)?;

    let author_hint = Some(crate::profiles::plan_hint_for_model(
        cfg,
        None,
        &primary.model,
        Some(facet_info.primary_facet.as_str()),
    ));
    let mut steps = vec![PlanStep {
        role: "author".to_string(),
        model: primary.model.clone(),
        tier: primary.tier,
        node: primary.node.clone(),
        slot: primary.slot.clone(),
        device: primary_dev,
        subtask: Some(format!(
            "author {} scene/script and render preview",
            facet_info.primary_facet.as_str()
        )),
        would_swap: primary.would_swap,
        rationale: primary.reason.clone(),
        profile_hint: author_hint,
        harness: None,
        harness_mode: None,
        harness_cmd_hint: None,
        critic_independence: None,
    }];
    let mut total_s = primary_swap + primary_gen;

    if let Some((asset_name, asset_tier, asset_slot)) = asset_step {
        let a_swap = model_swap_s(cfg, &asset_name, asset_slot.is_none());
        let a_gen = expected_gen_s(history.get(asset_name.as_str()));
        total_s += a_swap + a_gen;
        steps.push(PlanStep {
            role: "asset_gen".to_string(),
            model: asset_name,
            tier: asset_tier,
            node: asset_slot.map(|s| s.norm_node().to_string()),
            slot: asset_slot.map(|s| s.name.clone()),
            device: asset_slot.map(|s| s.device.clone()),
            subtask: Some("generate companion PBR texture or 3D mesh asset".to_string()),
            would_swap: asset_slot.is_none(),
            rationale: "dedicated generative media slot supplies textures or base mesh".to_string(),
            profile_hint: None,
            harness: None,
            harness_mode: None,
            harness_cmd_hint: None,
            critic_independence: None,
        });
    }

    let v_swap = model_swap_s(cfg, &vlm_name, vlm_slot.is_none());
    let v_gen = expected_gen_s(history.get(vlm_name.as_str()));
    total_s += v_swap + v_gen;
    let vlm_hint = Some(crate::profiles::plan_hint_for_model(
        cfg,
        None,
        &vlm_name,
        Some("vision/render-critique/qa"),
    ));
    steps.push(PlanStep {
        role: "render_critic".to_string(),
        model: vlm_name,
        tier: vlm_tier,
        node: vlm_slot.map(|s| s.norm_node().to_string()),
        slot: vlm_slot.map(|s| s.name.clone()),
        device: vlm_slot.map(|s| s.device.clone()),
        subtask: Some(
            "inspect rendered viewport/preview PNG for geometry, materials, and framing"
                .to_string(),
        ),
        would_swap: vlm_slot.is_none(),
        rationale: "VLM render-critic verifies visual viewport output".to_string(),
        profile_hint: vlm_hint,
        harness: None,
        harness_mode: None,
        harness_cmd_hint: None,
        critic_independence: Some("vlm_modality_critic".to_string()),
    });

    let mut signals = base_signals.to_vec();
    if !signals.iter().any(|s| s == "vlm_render_critic") {
        signals.push("vlm_render_critic".to_string());
    }
    Some(StrategyPlan {
        strategy: ExecutionStrategy::Chain,
        inferred_task: facet_info.primary_facet.as_str().to_string(),
        inferred_tier: effective_tier,
        min_context_tokens: min_context,
        signals,
        steps,
        estimated_latency_s: round_1(total_s),
        rationale: format!(
            "multi-role creative chain ({}) with VLM viewport render critique",
            facet_info.primary_facet.as_str()
        ),
        audit_trigger: Some("creative_vlm_render_critic".to_string()),
        routing_source: primary.routing_source,
        expected_cost_usd: primary.expected_cost_usd,
        cloud_bypass: primary.cloud_bypass,
        recommended_harness_install: None,
        recommended_bridge_install: None,
    })
}
