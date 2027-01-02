// crates/locaility-cli/src/tui/facets_tui.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Specialty facet leaderboard collection and one-key (`[h]`) local GGUF facet
//! backfill helper for `locaility tui` Tab `2:Models & ROI`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::config::{Config, ModelSpec};
use crate::facets::harvest::harvest_from_model_spec;
#[cfg(unix)]
use crate::finder::harvest_cmd::{plan_and_apply_harvest, HarvestOpts};
use crate::scorecard::facet_coalesce::coalesce_facet_cards;
use crate::scorecard::facet_store::{list_for_node_base_fingerprint, FacetScorecard};
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::store::open_readonly;

#[derive(Debug, Clone)]
pub struct TuiFacetLeader {
    pub facet: String,
    pub domain_pill: &'static str,
    pub leader_model: String,
    pub mean_pct: f64,
    pub tok_s: f64,
    pub runs: u64,
    pub source: &'static str,
}

/// Classify a canonical facet path into a compact macro-domain pill for TUI and CLI views.
pub fn facet_macro_domain_pill(facet: &str) -> &'static str {
    let norm = facet.trim().to_ascii_lowercase();
    let mut segs = norm.split('/');
    let root = segs.next().unwrap_or("");
    let sub = segs.next().unwrap_or("");
    match (root, sub) {
        ("spatial-3d", _) => "3d-dcc",
        ("engineering", _) => "engineering",
        ("code", "game") => "game",
        ("code", "security") => "security-re",
        ("code" | "safety", _) => "code",
        ("vision" | "art-2d", _) => "vision-2d",
        ("music" | "audio" | "video" | "multimodal", _) => "media",
        ("control", _) => "control",
        ("research" | "analytics" | "retrieval", _) => "science-data",
        ("office", _) => "office",
        ("business", _) => "business",
        ("writing" | "triage", _) => "writing",
        _ => "other",
    }
}

/// Format a compact comma-joined summary of a model's top specialty facets and non-text modalities.
pub fn summarize_model_facets(name: &str, spec: &ModelSpec) -> String {
    let h = harvest_from_model_spec(name, spec);
    let mut parts: Vec<String> = h
        .modalities
        .into_iter()
        .filter(|m| m != "text")
        .take(2)
        .collect();
    for f in h.facets.into_iter().filter(|f| f != "general").take(3) {
        parts.push(f);
    }
    if parts.is_empty() {
        "text".to_string()
    } else {
        parts.join(", ")
    }
}

/// Collect up to 8 top specialty facet leaders from `facet_scorecards` and configured models.
pub fn collect_tui_facet_leaders(state_dir: &Path, cfg: &Config) -> Vec<TuiFacetLeader> {
    let fp = local_hardware_fingerprint(cfg, &[]);
    let raw_cards: Vec<(FacetScorecard, &str)> = open_readonly(state_dir)
        .ok()
        .flatten()
        .and_then(|conn| list_for_node_base_fingerprint(&conn, "local", &fp).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|c| (c, "sqlite"))
        .collect();
    let base_fps = BTreeMap::from([("local".to_string(), fp)]);
    let cards: Vec<FacetScorecard> = coalesce_facet_cards(cfg, raw_cards, &base_fps)
        .into_iter()
        .map(|c| c.card)
        .collect();

    let mut grouped: BTreeMap<String, Vec<&FacetScorecard>> = BTreeMap::new();
    for c in &cards {
        if c.key.facet != "general" {
            grouped.entry(c.key.facet.clone()).or_default().push(c);
        }
    }

    let mut out: Vec<TuiFacetLeader> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (facet, group) in &grouped {
        if let Some(best) = group.iter().copied().max_by(|a, b| {
            a.posterior_mean()
                .partial_cmp(&b.posterior_mean())
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.total_runs.cmp(&b.total_runs))
        }) {
            seen.insert(facet.clone());
            out.push(TuiFacetLeader {
                domain_pill: facet_macro_domain_pill(facet),
                facet: facet.clone(),
                leader_model: best.key.model_id.clone(),
                mean_pct: (best.posterior_mean() * 1000.0).round() / 10.0,
                tok_s: best.ewma_tok_s,
                runs: best.total_runs,
                source: if best.total_runs >= 5 {
                    "empirical"
                } else if best.total_runs > 0 {
                    "warming"
                } else {
                    "prior"
                },
            });
        }
    }

    for (name, spec) in &cfg.models {
        let h = harvest_from_model_spec(name, spec);
        for f in h.facets {
            if f != "general" && seen.insert(f.clone()) {
                out.push(TuiFacetLeader {
                    domain_pill: facet_macro_domain_pill(&f),
                    facet: f,
                    leader_model: name.clone(),
                    mean_pct: 65.0,
                    tok_s: 0.0,
                    runs: 0,
                    source: "affinity",
                });
            }
        }
    }

    out.sort_by(|a, b| {
        (b.runs > 0)
            .cmp(&(a.runs > 0))
            .then_with(|| b.runs.cmp(&a.runs))
            .then_with(|| {
                b.mean_pct
                    .partial_cmp(&a.mean_pct)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| a.facet.cmp(&b.facet))
    });
    out.truncate(8);
    out
}

/// Execute a local O(1)-memory GGUF header facet backfill from `locaility tui` (`[h]`).
#[cfg(unix)]
pub fn apply_local_facet_harvest(state_dir: &Path) -> String {
    let opts = HarvestOpts {
        target_model: None,
        apply: true,
        remote: false,
    };
    match plan_and_apply_harvest(state_dir, &opts) {
        Ok(rep) => format!(
            "Harvested {} model(s) ({} GGUF headers scanned, {} updated)",
            rep.total_models, rep.gguf_headers_scanned, rep.changed_models
        ),
        Err(e) => format!("Harvest failed: {}", e.msg),
    }
}
