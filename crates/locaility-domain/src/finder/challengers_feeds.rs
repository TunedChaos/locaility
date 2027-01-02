// crates/locaility-domain/src/finder/challengers_feeds.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Ollama and OpenRouter external challenger metadata collection, weak-prior
//! seeding, and Pareto candidate comparator.

use std::path::Path;

use serde_json::Value;

use super::{RawEntry, DEFAULT_OLLAMA_API, OLLAMA_TIMEOUT_SECS};
use crate::config::Config;
use crate::finder::actions::derive_name;
use crate::finder::challengers::{match_external_score, pareto, ChallengerCandidate};
use crate::finder::GIB;
use crate::http_client;

pub(in crate::finder) async fn collect_ollama_entries(
    cfg_val: &Value,
    roles: &[String],
) -> Result<Vec<RawEntry>, String> {
    let api = std::env::var("LOCAILITY_OLLAMA_API")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_OLLAMA_API.to_string());
    let parsed_cfg = Config::from_value(cfg_val).unwrap_or_default();
    crate::finder::trust::validate_discovery_url(
        &api,
        crate::finder::trust::DiscoveryRole::LocalArtifactAndCatalog,
        &parsed_cfg.router.discovery,
    )?;
    // Never transmit local admin headers to external endpoints.
    let (status, val) = http_client::get_json(&api, &[], OLLAMA_TIMEOUT_SECS).await?;
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status} from {api}"));
    }
    let mut out = Vec::new();
    if let Some(arr) = val.get("models").and_then(Value::as_array) {
        for m in arr {
            let name = m.get("name").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            let harvested = crate::facets::harvest_from_ollama_entry(m);
            let h_facets: Vec<crate::facets::FacetPath> = harvested
                .facets
                .iter()
                .filter_map(|s| crate::facets::FacetPath::parse(s))
                .collect();
            let matched_role = roles.iter().find(|r| {
                let by_facet = crate::facets::resolve_freeform_facet(r).is_some_and(|(fp, _)| {
                    crate::facets::facet_affinity_score(&fp, &h_facets) >= 0.45
                });
                by_facet
                    || match r.as_str() {
                        "code" => lower.contains("code") || lower.contains("devstral"),
                        "reasoning" => {
                            lower.contains("r1")
                                || lower.contains("reason")
                                || lower.contains("think")
                        }
                        "triage" => {
                            lower.contains("mini")
                                || lower.contains("small")
                                || lower.contains("8b")
                        }
                        "writing" => {
                            lower.contains("mistral")
                                || lower.contains("gemma")
                                || lower.contains("llama")
                        }
                        other => lower.contains(other),
                    }
            });
            let Some(role) = matched_role else {
                continue;
            };
            let dl_gib = m.get("size").and_then(Value::as_u64).unwrap_or(0) as f64 / GIB;
            out.push(RawEntry {
                id: Some(format!("ollama/{name}")),
                name: Some(name.to_string()),
                role: Some(role.clone()),
                roles: Some(vec![role.clone()]),
                source: Some("ollama".to_string()),
                hf_repo: None,
                quant: None,
                params_b: None,
                download_gib: Some((dl_gib * 100.0).round() / 100.0),
                est_memory_gib: Some(((dl_gib * 1.2 + 0.8) * 100.0).round() / 100.0),
                external_score: Some(68.0),
                benchmark_label: Some("Ollama library".to_string()),
                summary: Some(format!(
                    "Ollama catalog model '{name}' matched for role {role}."
                )),
            });
        }
    }
    Ok(out)
}

/// Collect OpenRouter metadata entries strictly for cloud baseline comparison and weak priors.
pub(in crate::finder) async fn collect_openrouter_entries(
    cfg_val: &Value,
    roles: &[String],
) -> Result<Vec<RawEntry>, String> {
    let parsed_cfg = Config::from_value(cfg_val).unwrap_or_default();
    let priors =
        crate::finder::trust::collect_openrouter_priors(&parsed_cfg.router.discovery).await?;
    let mut out = Vec::new();
    for p in priors {
        let lower = p.id.to_ascii_lowercase();
        let p_facets: Vec<crate::facets::FacetPath> = p
            .facets
            .iter()
            .filter_map(|s| crate::facets::FacetPath::parse(s))
            .collect();
        let matched_role = roles.iter().find(|r| {
            let by_facet = crate::facets::resolve_freeform_facet(r)
                .is_some_and(|(fp, _)| crate::facets::facet_affinity_score(&fp, &p_facets) >= 0.45);
            by_facet
                || match r.as_str() {
                    "code" => {
                        lower.contains("code") || lower.contains("qwen") || lower.contains("claude")
                    }
                    "reasoning" => {
                        lower.contains("r1") || lower.contains("reason") || lower.contains("think")
                    }
                    "triage" => {
                        lower.contains("mini") || lower.contains("flash") || lower.contains("8b")
                    }
                    "writing" => {
                        lower.contains("mistral")
                            || lower.contains("llama")
                            || lower.contains("gemma")
                    }
                    other => lower.contains(other),
                }
        });
        let Some(role) = matched_role else {
            continue;
        };
        out.push(RawEntry {
            id: Some(p.id.clone()),
            name: Some(derive_name(&p.id)),
            role: Some(role.clone()),
            roles: Some(vec![role.clone()]),
            source: Some("openrouter".to_string()),
            hf_repo: None,
            quant: None,
            params_b: None,
            download_gib: None,
            est_memory_gib: None,
            external_score: Some(p.weak_prior_score),
            benchmark_label: Some(format!(
                "OpenRouter metadata (ctx={}, tools={})",
                p.context_length, p.supports_tools
            )),
            summary: Some(
                "Cloud metadata/weak-prior signal only (never a local weight source)".to_string(),
            ),
        });
    }
    Ok(out)
}

/// Seed weak priors (`alpha + beta = router.prior_strength`, `is_seeded = false`) into
/// `model_scorecards` for configured local models matching external discovery metadata.
pub(in crate::finder) fn seed_installed_weak_priors(
    state_dir: &Path,
    cfg_val: &Value,
    models: &[(String, Value)],
    pool: &[RawEntry],
) {
    if models.is_empty() || pool.is_empty() {
        return;
    }
    let mut parsed_cfg = Config::from_value(cfg_val).unwrap_or_default();
    if !parsed_cfg.router.enabled {
        return;
    }
    parsed_cfg.source_path = Some(state_dir.join("config.json"));
    let _ = crate::scorecard::community_priors::seed_priors_from_cached_bundle(
        state_dir,
        &parsed_cfg,
        false,
    );
    let Ok(conn) = crate::scorecard::store::open_readwrite(state_dir) else {
        return;
    };
    let hw_fp = crate::scorecard::fingerprint::local_hardware_fingerprint(&parsed_cfg, &[]);
    let now_iso = crate::clock::utc_now_iso();
    for (name, m) in models {
        let src = m.get("source").and_then(Value::as_str).unwrap_or("");
        let probe = if src.is_empty() { name.as_str() } else { src };
        let Some(score_100) = match_external_score(name, src, pool).or_else(|| {
            crate::finder::challengers_intel::lookup_cached_quality_score(state_dir, probe, "code")
        }) else {
            continue;
        };
        let spec: crate::config::ModelSpec = serde_json::from_value(m.clone()).unwrap_or_default();
        let tier = crate::selector::infer_tier(name, &spec);
        let card = crate::scorecard::ModelScorecard::weak_prior_from_score(
            crate::scorecard::ScorecardKey::new("local", &hw_fp, name, tier),
            (score_100 / 100.0).clamp(0.10, 0.90),
            parsed_cfg.router.prior_strength,
            "challengers_weak_prior",
            &now_iso,
        );
        let _ = crate::scorecard::store::seed_prior_if_absent(&conn, &card);
    }
}

pub(in crate::finder) fn compare_candidates(
    a: &ChallengerCandidate,
    b: &ChallengerCandidate,
) -> std::cmp::Ordering {
    (b.fits_memory && b.fits_disk)
        .cmp(&(a.fits_memory && a.fits_disk))
        .then_with(|| b.fits_memory.cmp(&a.fits_memory))
        .then_with(|| b.beats_incumbent_claim.cmp(&a.beats_incumbent_claim))
        .then_with(|| {
            pareto::compare_pareto(
                a.challenger_kind
                    .unwrap_or(pareto::ChallengerKind::Standard),
                a.external_score,
                a.est_memory_gib,
                a.fits_memory,
                a.source == "ollama",
                &a.name,
                b.challenger_kind
                    .unwrap_or(pareto::ChallengerKind::Standard),
                b.external_score,
                b.est_memory_gib,
                b.fits_memory,
                b.source == "ollama",
                &b.name,
            )
        })
}
