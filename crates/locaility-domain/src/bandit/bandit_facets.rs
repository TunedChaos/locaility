// crates/locaility-domain/src/bandit/bandit_facets.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hierarchical Empirical-Bayes parent-to-leaf Beta posterior shrinkage across
//! `facet_scorecards` (`root -> subdomain -> leaf`) combined with decayed
//! model-card / GGUF / LoRA specialty affinity priors.

use crate::config::ModelSpec;
use crate::facets::{
    effective_model_facets, facet_affinity_score, resolve_freeform_facet, FacetPath, Modality,
};
use crate::scorecard::cache::CachedScorecards;
use crate::scorecard::facet_store::FacetScorecardKey;
use crate::scorecard::{ModelScorecard, MIN_POSTERIOR_PARAM};
use crate::selector::Tier;

/// Empirical-Bayes shrinkage pseudo-count controlling how quickly a sub-facet
/// leaf (`code/systems/rust`, `business/accounting/reconciliation`,
/// `spatial-3d/scene/openusd`) overrides its parent domain posterior (`tau = 5.0`
/// gives 50% leaf weight at 5 runs, 67% at 10 runs, and 83% at 25 runs).
pub const FACET_SHRINKAGE_TAU: f64 = 5.0;

/// Maximum cold-start pseudo-count nudge granted to an exact leaf specialty
/// declared in a model's harvested model-card / GGUF / config facets.
pub const MAX_FACET_AFFINITY_WEIGHT: f64 = 3.5;

/// Resolve an explicit `facet_hint` or fallback `role_hint` into a non-generic `FacetPath`.
pub fn resolve_target_facet(
    facet_hint: Option<&str>,
    role_hint: Option<&str>,
) -> Option<FacetPath> {
    for raw in [facet_hint, role_hint].into_iter().flatten() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || Tier::parse(trimmed).is_some() {
            continue;
        }
        if let Some((fp, _)) = resolve_freeform_facet(trimmed) {
            if fp.as_str() != "general" {
                return Some(fp);
            }
        }
    }
    None
}

fn model_avoids_modality(spec: Option<&ModelSpec>, required_modalities: &[Modality]) -> bool {
    let Some(avoid) = spec
        .and_then(|s| s.profile.as_ref())
        .map(|p| p.avoid_tasks.as_slice())
    else {
        return false;
    };
    if required_modalities.contains(&Modality::ToolCalling)
        && avoid.iter().any(|t| t.eq_ignore_ascii_case("tool_calling"))
    {
        return true;
    }
    if required_modalities.contains(&Modality::StructuredJson)
        && avoid.iter().any(|t| t.eq_ignore_ascii_case("strict_json"))
    {
        return true;
    }
    false
}

/// Look up an empirical (`total_runs > 0`) `FacetScorecard`, preferring an exact
/// `:mode:runtime` arm-suffixed fingerprint when present and falling back cleanly
/// to the node's bare `<base_fp>` row (as recorded by `bench calibrate` and
/// worker `/health` `facet_scorecard_summaries` sync).
pub fn lookup_empirical_facet_card<'a>(
    snap: &'a CachedScorecards,
    node_id: &str,
    arm_fp: &str,
    model_name: &str,
    facet: &str,
    tier: Tier,
) -> Option<&'a crate::scorecard::facet_store::FacetScorecard> {
    let exact = FacetScorecardKey::new(node_id, arm_fp, model_name, facet, tier);
    if let Some(fc) = snap.get_facet(&exact).filter(|c| c.total_runs > 0) {
        return Some(fc);
    }
    if let Some(base_fp) = arm_fp.split(':').next().filter(|b| *b != arm_fp) {
        let bare = FacetScorecardKey::new(node_id, base_fp, model_name, facet, tier);
        if let Some(fc) = snap.get_facet(&bare).filter(|c| c.total_runs > 0) {
            return Some(fc);
        }
    }
    None
}

/// True when `snap` has at least one empirical (`total_runs > 0`) `FacetScorecard`
/// for any candidate `(node, arm_fp, model)` across `target_facet`'s ancestor lineage.
pub fn has_any_empirical_facet_card(
    snap: &CachedScorecards,
    arm_triples: &[(String, String, String)],
    target_facet: Option<&FacetPath>,
    tier: Tier,
) -> bool {
    let Some(fp) = target_facet.filter(|f| f.as_str() != "general") else {
        return false;
    };
    let ancestors = fp.ancestors_root_to_leaf();
    arm_triples.iter().any(|(node, arm_fp, model)| {
        ancestors.iter().any(|anc| {
            lookup_empirical_facet_card(snap, node, arm_fp, model, anc.as_str(), tier).is_some()
        })
    })
}

/// Fuse a candidate arm's tier-level `ModelScorecard` with its hierarchical
/// `facet_scorecards` lineage (`root -> subdomain -> leaf`) using convex
/// Empirical-Bayes shrinkage (preventing double-counted sample-size inflation)
/// plus an exponentially decaying model-card specialty affinity prior.
pub fn fuse_hierarchical_facet_posterior(
    base_card: &ModelScorecard,
    snap: &CachedScorecards,
    model_name: &str,
    spec: Option<&ModelSpec>,
    target_facet: Option<&FacetPath>,
    required_modalities: &[Modality],
    tier: Tier,
) -> ModelScorecard {
    let mut out = base_card.clone();

    if model_avoids_modality(spec, required_modalities) {
        out.beta = (out.beta + 2.5).max(MIN_POSTERIOR_PARAM);
    }

    let Some(fp) = target_facet.filter(|f| f.as_str() != "general") else {
        return out;
    };

    let mut leaf_runs = 0_u64;
    for anc in fp.ancestors_root_to_leaf() {
        let Some(fc) = lookup_empirical_facet_card(
            snap,
            &base_card.key.node_id,
            &base_card.key.hardware_fingerprint,
            model_name,
            anc.as_str(),
            tier,
        ) else {
            continue;
        };
        let runs_f = fc.total_runs as f64;
        let lam = (runs_f / (runs_f + FACET_SHRINKAGE_TAU)).clamp(0.0, 0.98);
        out.alpha = ((1.0 - lam) * out.alpha + lam * fc.alpha).max(MIN_POSTERIOR_PARAM);
        out.beta = ((1.0 - lam) * out.beta + lam * fc.beta).max(MIN_POSTERIOR_PARAM);
        if fc.ewma_tok_s > 0.5 {
            out.ewma_tok_s = if out.ewma_tok_s > 0.5 {
                (1.0 - lam) * out.ewma_tok_s + lam * fc.ewma_tok_s
            } else {
                fc.ewma_tok_s
            };
        }
        if fc.ewma_latency_ms > 0.0 {
            out.ewma_latency_ms = if out.ewma_latency_ms > 0.0 {
                (1.0 - lam) * out.ewma_latency_ms + lam * fc.ewma_latency_ms
            } else {
                fc.ewma_latency_ms
            };
        }
        if fc.ewma_wh > 0.0 {
            out.ewma_wh = if out.ewma_wh > 0.0 {
                (1.0 - lam) * out.ewma_wh + lam * fc.ewma_wh
            } else {
                fc.ewma_wh
            };
        }
        if &anc == fp {
            leaf_runs = fc.total_runs;
            out.total_runs = out.total_runs.max(fc.total_runs);
        }
    }

    if let Some(sp) = spec {
        let model_facets = effective_model_facets(model_name, sp);
        let aff = facet_affinity_score(fp, &model_facets);
        if aff > 0.0 {
            let decay = (-(leaf_runs as f64) / FACET_SHRINKAGE_TAU).exp();
            let w_aff = MAX_FACET_AFFINITY_WEIGHT * aff * decay;
            if w_aff > 1e-3 {
                let p_spec = (0.58 + 0.30 * aff).clamp(0.55, 0.88);
                out.alpha = (out.alpha + w_aff * p_spec).max(MIN_POSTERIOR_PARAM);
                out.beta = (out.beta + w_aff * (1.0 - p_spec)).max(MIN_POSTERIOR_PARAM);
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::test_env::unique_temp_dir;
    use crate::scorecard::cache::snapshot_cached;
    use crate::scorecard::facet_store::record_facet_lineage_outcome;
    use crate::scorecard::store::open_readwrite;
    use crate::scorecard::ScorecardKey;

    #[test]
    fn specialist_model_card_prior_yields_to_empirical_leaf_outcomes_without_variance_explosion() {
        let dir = unique_temp_dir("bandit-facet-shrinkage");
        let conn = open_readwrite(&dir).unwrap();
        let rcfg = crate::config::RouterConfig::default();

        // Record 10 strong passes on `spatial-3d/scene/openusd` for `usd-14b`,
        // while `general-35b` fails 6 of 8 runs on `spatial-3d/scene/openusd`.
        for _ in 0..10 {
            record_facet_lineage_outcome(
                &conn,
                "local",
                "fp_test",
                "usd-14b",
                Some("spatial-3d/scene/openusd"),
                Tier::Large,
                true,
                false,
                Some(420.0),
                Some(78.0),
                Some(0.04),
                &rcfg,
            )
            .unwrap();
        }
        for i in 0..8 {
            record_facet_lineage_outcome(
                &conn,
                "local",
                "fp_test",
                "general-35b",
                Some("spatial-3d/scene/openusd"),
                Tier::Large,
                i < 2,
                false,
                Some(900.0),
                Some(45.0),
                Some(0.11),
                &rcfg,
            )
            .unwrap();
        }
        drop(conn);

        let snap = snapshot_cached(&dir).unwrap().unwrap();
        let target = FacetPath::parse("spatial-3d/scene/openusd").unwrap();

        let gen_base = ModelScorecard {
            key: ScorecardKey::new("local", "fp_test", "general-35b", Tier::Large),
            alpha: 18.0,
            beta: 3.0,
            ewma_latency_ms: 800.0,
            ewma_tok_s: 50.0,
            ewma_wh: 0.10,
            ewma_cloud_reviews: 0.0,
            total_runs: 16,
            escalations: 0,
            is_seeded: true,
            prior_source: "bench".into(),
            last_used_at: None,
            updated_at: "2026-12-31T00:00:00Z".into(),
        };
        let usd_base = ModelScorecard {
            key: ScorecardKey::new("local", "fp_test", "usd-14b", Tier::Large),
            alpha: 8.0,
            beta: 4.0,
            ewma_latency_ms: 450.0,
            ewma_tok_s: 75.0,
            ewma_wh: 0.05,
            ewma_cloud_reviews: 0.0,
            total_runs: 7,
            escalations: 0,
            is_seeded: true,
            prior_source: "bench".into(),
            last_used_at: None,
            updated_at: "2026-12-31T00:00:00Z".into(),
        };
        let usd_spec = ModelSpec {
            facets: vec!["spatial-3d/scene/openusd".into()],
            ..ModelSpec::default()
        };
        let gen_spec = ModelSpec {
            facets: vec!["code".into()],
            ..ModelSpec::default()
        };

        let fused_usd = fuse_hierarchical_facet_posterior(
            &usd_base,
            &snap,
            "usd-14b",
            Some(&usd_spec),
            Some(&target),
            &[Modality::Text, Modality::ToolCalling],
            Tier::Large,
        );
        let fused_gen = fuse_hierarchical_facet_posterior(
            &gen_base,
            &snap,
            "general-35b",
            Some(&gen_spec),
            Some(&target),
            &[Modality::Text, Modality::ToolCalling],
            Tier::Large,
        );

        assert!(
            fused_usd.posterior_mean() > fused_gen.posterior_mean() + 0.20,
            "specialist={} generalist={}",
            fused_usd.posterior_mean(),
            fused_gen.posterior_mean()
        );
        // Convex shrinkage keeps effective sample size bounded (no 3x ancestor inflation).
        assert!(fused_usd.effective_samples() < 25.0);

        // A brand-new sibling leaf (`spatial-3d/scene/materialx`) with 0 leaf runs
        // inherits the strong `spatial-3d/scene` parent posterior automatically!
        let sibling = FacetPath::parse("spatial-3d/scene/materialx").unwrap();
        let fused_sibling = fuse_hierarchical_facet_posterior(
            &usd_base,
            &snap,
            "usd-14b",
            Some(&usd_spec),
            Some(&sibling),
            &[Modality::Text],
            Tier::Large,
        );
        assert!(fused_sibling.posterior_mean() > usd_base.posterior_mean());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn media_bandit_uses_bare_fingerprint_facet_scorecards_without_base_model_scorecards_and_dedups_summaries(
    ) {
        let _env = crate::kit::test_env::lock_env();
        let dir = unique_temp_dir("bandit-media-bare-fp");
        let cfg_val = serde_json::json!({
            "runtime": "llamacpp",
            "slots": [{"name": "cpu0", "device": "cpu", "memory_gib": 16.0}],
            "models": {
                "piper-fast": {
                    "runtime": "piper",
                    "tier": "small",
                    "memory_gib": 0.5,
                    "modalities": ["audio_out"],
                    "facets": ["audio/speech/tts"]
                },
                "piper-flaky": {
                    "runtime": "piper",
                    "tier": "small",
                    "memory_gib": 0.5,
                    "modalities": ["audio_out"],
                    "facets": ["audio/speech/tts"]
                }
            }
        });
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&cfg_val).unwrap(),
        )
        .unwrap();
        let mut cfg = crate::config::Config::from_value(&cfg_val).unwrap();
        cfg.source_path = Some(dir.join("config.json"));
        let slots = vec![crate::selector::SlotSnapshot {
            name: "cpu0".into(),
            memory_gib: 16.0,
            device: "cpu".into(),
            node: "local".into(),
            node_healthy: true,
            ..crate::selector::SlotSnapshot::default()
        }];
        let base_fp = crate::scorecard::fingerprint::local_hardware_fingerprint(&cfg, &slots);

        let conn = open_readwrite(&dir).unwrap();
        // Seed bare `<base_fp>` facet_scorecards ONLY (zero rows in base `model_scorecards`,
        // matching `bench calibrate` and worker `/health` `facet_scorecard_summaries`).
        for _ in 0..6 {
            record_facet_lineage_outcome(
                &conn,
                "local",
                &base_fp,
                "piper-fast",
                Some("audio/speech/tts"),
                Tier::Small,
                true,
                false,
                Some(180.0),
                Some(115.0),
                Some(0.004),
                &cfg.router,
            )
            .unwrap();
            record_facet_lineage_outcome(
                &conn,
                "local",
                &base_fp,
                "piper-flaky",
                Some("audio/speech/tts"),
                Tier::Small,
                false,
                false,
                Some(1900.0),
                Some(8.0),
                Some(0.05),
                &cfg.router,
            )
            .unwrap();
        }
        drop(conn);
        crate::scorecard::cache::invalidate_state_dir(&dir);

        // 1. With ONLY bare `<base_fp>` facet_scorecards (and zero base `model_scorecards`),
        // `select_model_with_bandit` must route via `BanditPrimary` to `piper-fast`.
        let req = crate::selector::PickRequest {
            task: Some("audio/speech/tts".into()),
            facet: Some("audio/speech/tts".into()),
            required_modalities: vec![Modality::AudioOut],
            strict_modality_gate: true,
            ..crate::selector::PickRequest::default()
        };
        let bctx = crate::selector::BanditContext {
            state_dir: Some(dir.clone()),
            rng_seed: Some(42),
            ..crate::selector::BanditContext::default()
        };
        let pick = crate::selector::select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx)
            .unwrap();
        assert_eq!(
            pick.routing_source,
            Some(crate::scorecard::RoutingSource::BanditPrimary),
            "media pool with empirical facet_scorecards must route via BanditPrimary, not FallbackColdStart"
        );
        assert_eq!(pick.model, "piper-fast");

        // 2. Also insert a worse arm-suffixed row for `piper-fast` and verify `/health`
        // summary export deduplicates by `model_id` while keeping the best arm (total_runs == 6).
        let conn2 = open_readwrite(&dir).unwrap();
        record_facet_lineage_outcome(
            &conn2,
            "local",
            &format!("{base_fp}:cpu:piper"),
            "piper-fast",
            Some("audio/speech/tts"),
            Tier::Small,
            false,
            false,
            Some(900.0),
            Some(20.0),
            None,
            &cfg.router,
        )
        .unwrap();
        drop(conn2);
        crate::scorecard::cache::invalidate_state_dir(&dir);

        let summaries = crate::scorecard::cache::top_facet_summaries_for_node_cached(
            &dir, "local", &base_fp, 4,
        );
        let fast_entries: Vec<_> = summaries
            .iter()
            .filter(|s| s.facet == "audio/speech/tts" && s.model_id == "piper-fast")
            .collect();
        assert_eq!(
            fast_entries.len(),
            1,
            "top_facet_summaries_for_node_cached must deduplicate arms by model_id, got: {summaries:?}"
        );
        assert_eq!(fast_entries[0].total_runs, 6);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
