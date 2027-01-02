// crates/locaility-domain/src/bandit/bandit_joint.rs
//! Hierarchical 3-layer joint `(model, harness, task_tier)` Thompson Sampling
//! router combining decayed external intelligence priors (`4.0 * exp(-runs / 5.0)`),
//! `model_scorecards` shrinkage, and `harness_scorecards` empirical outcomes.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::bandit_facets::{fuse_hierarchical_facet_posterior, resolve_target_facet};
use crate::bandit_priors::{sample_beta, SeededRng};
use crate::config::{Config, ModelSpec};
use crate::facets::extract::RequestFacetAnalysis;
use crate::facets::{
    effective_model_facets, effective_model_modalities, facet_affinity_score,
    model_satisfies_modalities, Modality,
};
use crate::harness::auto_select::{format_harness_cmd_hint, AutoHarnessIntent};
use crate::harness::bridges::{load_bridges, BridgeEntry, BridgeExecutionMode};
use crate::harness::bridges_detect::{
    detect_host_binary_in_dirs, is_bridge_wired_in_harness, platform_search_roots,
    resolve_bridge_mode,
};
use crate::harness::intel_sync::load_verified_harness_intel;
use crate::harness::{AutonomyTier, HarnessEntry, RecoveryTier};
use crate::profiles::model_intel::{load_verified_model_intel, lookup_model_intel};
use crate::scorecard::cache::snapshot_cached;
use crate::scorecard::fingerprint::build_node_fingerprints;
use crate::scorecard::harness_store::HarnessScorecardKey;
use crate::scorecard::{ModelScorecard, ScorecardKey, MIN_POSTERIOR_PARAM};
use crate::selector::rank::slot_fits_model;
use crate::selector::{infer_tier, SlotSnapshot, Tier};
use crate::usage::price_local_savings;

#[path = "bandit_joint_priors.rs"]
mod priors;
use priors::{
    apply_cold_facet_affinity, best_cloud_recommendation, estimate_model_params_b,
    harness_pairing_prior_01, model_supports_strong_tools, project_model_quality_01,
};
#[allow(unused_imports)]
pub use priors::{decayed_external_weight, fuse_model_external_prior};

#[cfg(test)]
#[path = "bandit_joint_tests.rs"]
mod tests;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JointArmChoice {
    pub model: String,
    pub harness: String,
    pub node: String,
    pub slot: Option<String>,
    pub device: String,
    pub sampled_p_success: f64,
    pub mean_p_success: f64,
    pub expected_cost_usd: f64,
    pub direct_cloud_cost_usd: f64,
    pub cloud_bypass: bool,
    pub recommended_cloud_model: Option<String>,
    pub fallback_reason: Option<String>,
    pub cmd_hint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_mode: Option<crate::harness::bridges::BridgeExecutionMode>,
}

fn hash_arm_seed(base_seed: u64, model_name: &str, harness_id: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ base_seed;
    for b in model_name
        .as_bytes()
        .iter()
        .chain(b":")
        .chain(harness_id.as_bytes())
    {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[allow(clippy::too_many_arguments)]
pub fn rank_joint_arms(
    cfg: &Config,
    slots: &[SlotSnapshot],
    pool_harnesses: &[HarnessEntry],
    state_dir: &Path,
    intent: AutoHarnessIntent,
    target_tier: Tier,
    role_hint: Option<&str>,
    read_only: bool,
    rng_seed: Option<u64>,
) -> Vec<JointArmChoice> {
    rank_joint_arms_for_facet(
        cfg,
        slots,
        pool_harnesses,
        state_dir,
        intent,
        target_tier,
        role_hint,
        None,
        read_only,
        rng_seed,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn rank_joint_arms_for_facet(
    cfg: &Config,
    slots: &[SlotSnapshot],
    pool_harnesses: &[HarnessEntry],
    state_dir: &Path,
    intent: AutoHarnessIntent,
    target_tier: Tier,
    role_hint: Option<&str>,
    facet_analysis: Option<&RequestFacetAnalysis>,
    read_only: bool,
    rng_seed: Option<u64>,
) -> Vec<JointArmChoice> {
    if cfg.models.is_empty() || pool_harnesses.is_empty() {
        return Vec::new();
    }

    let target_facet = facet_analysis
        .map(|fa| fa.primary_facet.clone())
        .filter(|fp| fp.as_str() != "general")
        .or_else(|| resolve_target_facet(None, role_hint));
    let req_mods: &[Modality] = facet_analysis.map_or(&[], |fa| fa.required_modalities.as_slice());
    let enforce_media_gate = facet_analysis.is_some_and(|fa| {
        fa.strict_modality_gate
            || fa
                .required_modalities
                .iter()
                .copied()
                .any(Modality::is_hard_media_gate)
    });

    let primary_bridge: Option<(BridgeEntry, bool)> = facet_analysis
        .filter(|fa| !fa.bridge_hints.is_empty())
        .and_then(|fa| {
            let bridges = load_bridges(state_dir).ok()?;
            fa.bridge_hints.iter().find_map(|hid| {
                let entry = bridges.iter().find(|b| &b.id == hid)?.clone();
                let roots = platform_search_roots(&entry);
                let host_ok =
                    detect_host_binary_in_dirs(&entry.host_binaries, &roots, true).is_some();
                Some((entry, host_ok))
            })
        });

    let model_intel = load_verified_model_intel(state_dir);
    let harness_intel = load_verified_harness_intel(state_dir);
    let sc_snap = snapshot_cached(state_dir).ok().flatten();
    let node_fps = build_node_fingerprints(cfg, slots, None);

    let eff_ro = read_only || intent == AutoHarnessIntent::Review;
    let any_ro_harness = pool_harnesses
        .iter()
        .any(|h| h.read_only_template.is_some() || h.capabilities.read_only_agent);
    let any_unattended_harness = pool_harnesses.iter().any(|h| {
        h.capabilities.non_interactive
            && h.rubric.autonomy >= AutonomyTier::Bounded
            && h.rubric.recovery >= RecoveryTier::Resumable
    });

    let candidate_harnesses: Vec<&HarnessEntry> = pool_harnesses
        .iter()
        .filter(|h| h.capabilities.non_interactive)
        .filter(|h| {
            !eff_ro
                || !any_ro_harness
                || h.read_only_template.is_some()
                || h.capabilities.read_only_agent
        })
        .filter(|h| {
            intent != AutoHarnessIntent::Unattended
                || !any_unattended_harness
                || (h.rubric.autonomy >= AutonomyTier::Bounded
                    && h.rubric.recovery >= RecoveryTier::Resumable)
        })
        .collect();
    if candidate_harnesses.is_empty() {
        return Vec::new();
    }

    let healthy_slots: Vec<&SlotSnapshot> = slots.iter().filter(|s| s.node_healthy).collect();
    let mut model_placements: Vec<(&str, &ModelSpec, Option<&SlotSnapshot>, bool)> = Vec::new();
    for (name, spec) in &cfg.models {
        if enforce_media_gate {
            let model_mods = effective_model_modalities(name, spec);
            if !model_satisfies_modalities(&model_mods, req_mods) {
                continue;
            }
        }
        if healthy_slots.is_empty() {
            model_placements.push((name.as_str(), spec, None, false));
            continue;
        }
        let compat: Vec<&SlotSnapshot> = healthy_slots
            .iter()
            .copied()
            .filter(|s| slot_fits_model(cfg, s, spec))
            .collect();
        if compat.is_empty() {
            continue;
        }
        if let Some(warm) = compat
            .iter()
            .copied()
            .find(|s| s.ready && s.model.as_deref() == Some(name.as_str()) && !s.is_busy())
        {
            model_placements.push((name.as_str(), spec, Some(warm), true));
        } else if let Some(best_slot) = compat
            .into_iter()
            .min_by(|a, b| crate::selector::rank::slot_order(a, b, target_tier))
        {
            let is_warm = best_slot.ready && best_slot.model.as_deref() == Some(name.as_str());
            model_placements.push((name.as_str(), spec, Some(best_slot), is_warm));
        }
    }
    if model_placements.is_empty() {
        return Vec::new();
    }

    let any_strong_tool_model = model_placements.iter().any(|(name, spec, _, _)| {
        let m_entry = model_intel.as_ref().and_then(|b| {
            lookup_model_intel(b, name, spec.api_model.as_deref(), spec.source.as_deref())
        });
        let pb = estimate_model_params_b(name, spec, m_entry);
        model_supports_strong_tools(name, spec, pb, m_entry)
    });

    let mut live_rng = rng_seed.is_none().then(SeededRng::from_system_entropy);
    let energy_cfg = crate::energy::load_config(Some(&state_dir.join("config.json")));
    let configured_kwh_rate = energy_cfg
        .cost_per_kwh
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(cfg.router.default_kwh_usd);

    let (prompt_tok, out_tok) = match target_tier {
        Tier::Small => (1024_i64, 256_i64),
        Tier::Medium => (4096_i64, 768_i64),
        Tier::Large => (12288_i64, 1536_i64),
    };
    let (in_rate, out_rate, _) = crate::profiles::resolve_pricing(
        cfg,
        Some(state_dir),
        None,
        cfg.gateway.cloud_input_usd_per_1m,
        cfg.gateway.cloud_output_usd_per_1m,
    );
    let c_cloud_direct = price_local_savings(prompt_tok, 0, out_tok, in_rate, out_rate).max(0.0);
    let rec_cloud = best_cloud_recommendation(model_intel.as_ref(), role_hint);

    let mut out = Vec::new();
    for (m_name, spec, slot_opt, is_warm) in &model_placements {
        let node = slot_opt
            .map(|s| s.norm_node().to_string())
            .unwrap_or_else(|| "local".to_string());
        let device = slot_opt
            .map(|s| s.device.clone())
            .unwrap_or_else(|| "gpu".to_string());
        let hw_fp = node_fps
            .get(&node)
            .cloned()
            .unwrap_or_else(|| "fp_default".to_string());

        let m_entry = model_intel.as_ref().and_then(|b| {
            lookup_model_intel(b, m_name, spec.api_model.as_deref(), spec.source.as_deref())
        });
        let params_b = estimate_model_params_b(m_name, spec, m_entry);
        let strong_tools = model_supports_strong_tools(m_name, spec, params_b, m_entry);
        let resolved_prof =
            crate::profiles::resolve_for_config(cfg, Some(state_dir), m_name, None, None, None);
        let m_hints = resolved_prof.harness_hints.as_ref();

        // Layer 2: model_scorecards posterior fused with hierarchical facet_scorecards + LoRA/card specialty.
        let raw_mcard = sc_snap
            .as_ref()
            .and_then(|s| {
                s.get_model(&ScorecardKey::new(&node, &hw_fp, *m_name, target_tier))
                    .cloned()
            })
            .unwrap_or_else(|| {
                ModelScorecard::ephemeral_neutral_prior(
                    ScorecardKey::new(&node, &hw_fp, *m_name, target_tier),
                    cfg.router.prior_strength,
                    "2026-01-01T00:00:00Z",
                )
            });
        let init_ab = (raw_mcard.alpha, raw_mcard.beta);
        let mut base_mcard = match sc_snap.as_ref() {
            Some(snap) => {
                let mut fused = fuse_hierarchical_facet_posterior(
                    &raw_mcard,
                    snap,
                    m_name,
                    Some(spec),
                    target_facet.as_ref(),
                    req_mods,
                    target_tier,
                );
                if spec.adapter_of.is_some() {
                    if let Some(ref fp) = target_facet {
                        let aff = facet_affinity_score(fp, &effective_model_facets(m_name, spec));
                        if aff >= 0.65 {
                            fused.alpha += 0.85;
                            fused.beta += 0.15;
                        }
                    }
                }
                if (fused.alpha - init_ab.0).abs() > 1e-6 || (fused.beta - init_ab.1).abs() > 1e-6 {
                    fused.is_seeded = true;
                }
                fused
            }
            None => {
                let mut cold = raw_mcard;
                apply_cold_facet_affinity(&mut cold, m_name, spec, target_facet.as_ref());
                cold
            }
        };
        let _ = &mut base_mcard;

        for harness in &candidate_harnesses {
            if !matches!(
                harness.protocol.as_str(),
                "openai" | "responses" | "anthropic"
            ) {
                continue;
            }
            if let Some(hints) = m_hints {
                if hints
                    .avoid_harnesses
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(&harness.id))
                {
                    continue;
                }
                if hints.open_source_harnesses_only == Some(true)
                    && harness.rubric.license_class != crate::harness::LicenseClass::OpenSource
                {
                    continue;
                }
            }
            let mut fallback_reason: Option<String> = None;
            if !strong_tools && !harness.capabilities.weak_tool_call_fallback {
                if any_strong_tool_model
                    && candidate_harnesses
                        .iter()
                        .any(|h| h.capabilities.weak_tool_call_fallback || strong_tools)
                {
                    continue;
                }
                fallback_reason = Some("weak_tool_call_fallback".to_string());
            }

            let hcard_opt = sc_snap.as_ref().and_then(|s| {
                s.get_harness(&HarnessScorecardKey::new(
                    &node,
                    &hw_fp,
                    *m_name,
                    &harness.id,
                    target_tier,
                ))
            });
            let h_runs = hcard_opt.as_ref().map_or(0, |h| h.total_runs);
            let total_runs = base_mcard.total_runs.saturating_add(h_runs);

            let p_model_ext = m_entry
                .and_then(|e| project_model_quality_01(e, role_hint))
                .unwrap_or_else(|| match infer_tier(m_name, spec) {
                    Tier::Small => 0.58,
                    Tier::Medium => 0.72,
                    Tier::Large => 0.84,
                });
            let remote_h_score = harness_intel
                .as_ref()
                .and_then(|hi| hi.remote_scores.get(&harness.id).copied());
            let mut p_harness_ext = harness_pairing_prior_01(
                harness,
                intent,
                params_b,
                &device,
                strong_tools,
                remote_h_score,
            );
            if let Some(hints) = m_hints {
                if hints
                    .recommended_harnesses
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(&harness.id))
                {
                    p_harness_ext = (p_harness_ext + 0.06).clamp(0.15, 0.94);
                }
                if let Some(ref pref_fmt) = hints.preferred_edit_format {
                    let h_fmt = harness.pairing_hints.edit_format.as_str();
                    let fmt_matches = (pref_fmt == "edit_diff"
                        && matches!(h_fmt, "edit_diff" | "hash_anchored"))
                        || (pref_fmt == "native_tools" && h_fmt == "tool_call");
                    if fmt_matches {
                        p_harness_ext = (p_harness_ext + 0.04).clamp(0.15, 0.94);
                    }
                }
            }

            let (bridge_id, bridge_mode) = match primary_bridge.as_ref() {
                Some((bridge, host_installed)) => {
                    let wired =
                        harness.capabilities.mcp && is_bridge_wired_in_harness(bridge, harness);
                    let m_mods = crate::facets::effective_model_modalities(m_name, spec);
                    let gui_ok = crate::harness::bridges_detect::host_gui_available()
                        && (m_mods.contains(&Modality::GuiGrounding)
                            || m_mods.contains(&Modality::ImageIn));
                    let mode = resolve_bridge_mode(
                        wired,
                        *host_installed,
                        bridge.batch_cli_hint.is_some(),
                        gui_ok,
                    );
                    match mode {
                        BridgeExecutionMode::WiredMcp => {
                            let boost = if strong_tools { 0.20 } else { 0.12 };
                            p_harness_ext = (p_harness_ext + boost).clamp(0.15, 0.96);
                        }
                        BridgeExecutionMode::HeadlessBatchCli => {
                            if harness.pairing_hints.edit_format == "chat_pipe" {
                                p_harness_ext = (p_harness_ext - 0.16).clamp(0.12, 0.95);
                            } else {
                                p_harness_ext = (p_harness_ext + 0.06).clamp(0.15, 0.95);
                            }
                        }
                        BridgeExecutionMode::GuiComputerUse
                        | BridgeExecutionMode::OfflineAuthoring => {}
                    }
                    (Some(bridge.id.clone()), Some(mode))
                }
                None => (None, None),
            };

            let p_joint_ext = (0.55 * p_model_ext + 0.45 * p_harness_ext).clamp(0.12, 0.95);
            let w_ext = decayed_external_weight(total_runs);

            let (m_emp_a, m_emp_b) = if base_mcard.total_runs == 0 && !base_mcard.is_seeded {
                (1.0, 1.0)
            } else if h_runs > 0 {
                (0.5 * base_mcard.alpha, 0.5 * base_mcard.beta)
            } else {
                (base_mcard.alpha, base_mcard.beta)
            };
            let (h_emp_a, h_emp_b) = match hcard_opt {
                Some(hc) => ((hc.alpha - 2.0).max(0.0), (hc.beta - 2.0).max(0.0)),
                None => (0.0, 0.0),
            };

            let alpha_l3 = (m_emp_a + h_emp_a + w_ext * p_joint_ext).max(MIN_POSTERIOR_PARAM);
            let beta_l3 =
                (m_emp_b + h_emp_b + w_ext * (1.0 - p_joint_ext)).max(MIN_POSTERIOR_PARAM);
            let (alpha, beta, joint_wh, joint_lat) =
                crate::scorecard::joint_arm_store::fuse_joint_arm_posterior(
                    sc_snap.as_deref(),
                    &node,
                    &hw_fp,
                    m_name,
                    &harness.id,
                    bridge_id.as_deref(),
                    target_facet.as_ref(),
                    target_tier,
                    alpha_l3,
                    beta_l3,
                );
            let mean_p = (alpha / (alpha + beta)).clamp(0.0, 1.0);
            let sampled_p = match rng_seed {
                Some(seed) => {
                    let mut arm_rng = SeededRng::new(hash_arm_seed(seed, m_name, &harness.id));
                    let draw = sample_beta(&mut arm_rng, alpha, beta).unwrap_or(mean_p);
                    0.75 * mean_p + 0.25 * draw
                }
                None => {
                    let rng = live_rng.as_mut().expect("live_rng");
                    sample_beta(rng, alpha, beta).unwrap_or(mean_p)
                }
            };

            let arm_wh = joint_wh
                .or_else(|| hcard_opt.as_ref().map(|hc| hc.ewma_wh).filter(|w| *w > 0.0))
                .or_else(|| (base_mcard.ewma_wh > 0.0).then_some(base_mcard.ewma_wh))
                .or_else(|| {
                    let est_secs = joint_lat
                        .map(|ms| ms / 1000.0)
                        .or_else(|| {
                            hcard_opt
                                .as_ref()
                                .map(|hc| hc.ewma_latency_ms / 1000.0)
                                .filter(|s| *s > 0.0)
                        })
                        .unwrap_or(8.0);
                    sc_snap
                        .as_ref()
                        .and_then(|s| s.live_watts(&node))
                        .map(|w| (w * (est_secs / 3600.0)).max(0.0))
                })
                .unwrap_or(0.0);
            let c_kwh =
                if arm_wh > 0.0 && configured_kwh_rate.is_finite() && configured_kwh_rate > 0.0 {
                    (arm_wh / 1000.0) * configured_kwh_rate
                } else {
                    0.0
                };

            let swap_penalty = if *is_warm {
                0.0
            } else {
                spec.memory_gib.clamp(1.0, 64.0) * 0.0004
            };
            let expected_cost =
                ((1.0 - sampled_p) * c_cloud_direct.max(0.02)) + c_kwh + swap_penalty;
            let mean_cost = ((1.0 - mean_p) * c_cloud_direct.max(0.02)) + c_kwh + swap_penalty;
            let cloud_bypass = cfg.router.cloud_bypass_enabled
                && total_runs >= cfg.router.min_bypass_samples
                && c_cloud_direct > 0.0
                && mean_cost > c_cloud_direct;
            if cloud_bypass && fallback_reason.is_none() {
                fallback_reason = Some("cloud_roi_escalation".to_string());
            }

            out.push(JointArmChoice {
                model: (*m_name).to_string(),
                harness: harness.id.clone(),
                node: node.clone(),
                slot: slot_opt.map(|s| s.name.clone()),
                device: device.clone(),
                sampled_p_success: (sampled_p * 1000.0).round() / 1000.0,
                mean_p_success: (mean_p * 1000.0).round() / 1000.0,
                expected_cost_usd: (expected_cost * 1_000_000.0).round() / 1_000_000.0,
                direct_cloud_cost_usd: (c_cloud_direct * 1_000_000.0).round() / 1_000_000.0,
                cloud_bypass,
                recommended_cloud_model: cloud_bypass.then(|| rec_cloud.clone()).flatten(),
                fallback_reason,
                cmd_hint: format_harness_cmd_hint(harness, m_name, eff_ro),
                facet: target_facet.as_ref().map(|f| f.as_str().to_string()),
                bridge_id,
                bridge_mode,
            });
        }
    }

    out.sort_by(|a, b| {
        a.expected_cost_usd
            .total_cmp(&b.expected_cost_usd)
            .then_with(|| b.mean_p_success.total_cmp(&a.mean_p_success))
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.harness.cmp(&b.harness))
    });
    out
}
