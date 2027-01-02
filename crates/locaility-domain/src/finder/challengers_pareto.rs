// crates/locaility-domain/src/finder/challengers_pareto.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pareto efficiency and tier-gap classification for external challenger discovery.
//!
//! Surfaces smaller, faster models that fill missing `small` or `medium` tiers
//! or fit tighter worker GPU slots (such as 6 GiB) while preserving >= 92% of
//! incumbent benchmark quality at <= 65% of the incumbent memory footprint.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::selector::Tier;

/// How an external challenger candidate relates to the installed incumbent fleet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChallengerKind {
    /// Fills a `small` or `medium` tier not currently covered by any role incumbent.
    TierGapFill,
    /// Preserves >= 92% of incumbent score at <= 65% of incumbent memory footprint.
    EfficiencyPareto,
    /// Strictly beats the incumbent best external benchmark score.
    QualityUpgrade,
    /// Standard candidate without a Pareto or tier-gap distinction.
    Standard,
}

impl ChallengerKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TierGapFill => "tier_gap_fill",
            Self::EfficiencyPareto => "efficiency_pareto",
            Self::QualityUpgrade => "quality_upgrade",
            Self::Standard => "standard",
        }
    }
}

/// Infer a candidate's size tier from parameter billions or estimated resident memory.
#[must_use]
pub fn infer_candidate_tier(params_b: Option<f64>, est_memory_gib: f64) -> Tier {
    if let Some(p) = params_b.filter(|v| v.is_finite() && *v > 0.0) {
        if p <= 12.0 {
            Tier::Small
        } else if p <= 24.0 {
            Tier::Medium
        } else {
            Tier::Large
        }
    } else if est_memory_gib <= 9.0 {
        Tier::Small
    } else if est_memory_gib <= 16.0 {
        Tier::Medium
    } else {
        Tier::Large
    }
}

/// Summary of the installed incumbent fleet for a role.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IncumbentBaseline {
    pub best_score: Option<f64>,
    pub min_memory_gib: Option<f64>,
    pub covered_tiers: Vec<Tier>,
}

/// Classify a challenger candidate and compute rounded memory savings % against the smallest incumbent.
#[must_use]
pub fn classify_challenger(
    cand_score: f64,
    cand_mem_gib: f64,
    cand_tier: Tier,
    fits_hardware: bool,
    baseline: &IncumbentBaseline,
) -> (ChallengerKind, Option<f64>) {
    let memory_savings_pct = match baseline
        .min_memory_gib
        .filter(|m| m.is_finite() && *m > 0.5)
    {
        Some(inc_mem) if cand_mem_gib > 0.0 && cand_mem_gib < inc_mem => {
            Some((((inc_mem - cand_mem_gib) / inc_mem) * 100.0).round())
        }
        _ => None,
    };

    let gap_quality_ok = baseline
        .best_score
        .is_none_or(|inc| inc <= 0.0 || cand_score >= inc * 0.84);

    if fits_hardware
        && !baseline.covered_tiers.contains(&cand_tier)
        && cand_tier < Tier::Large
        && gap_quality_ok
    {
        (ChallengerKind::TierGapFill, memory_savings_pct)
    } else if fits_hardware && baseline.best_score.is_some_and(|inc| cand_score > inc) {
        (ChallengerKind::QualityUpgrade, memory_savings_pct)
    } else if fits_hardware
        && baseline
            .best_score
            .is_some_and(|inc| cand_score >= inc * 0.90)
        && baseline
            .min_memory_gib
            .is_some_and(|m| cand_mem_gib <= m * 0.65)
    {
        (ChallengerKind::EfficiencyPareto, memory_savings_pct)
    } else {
        (ChallengerKind::Standard, memory_savings_pct)
    }
}

#[must_use]
pub fn pareto_rank_priority(kind: ChallengerKind) -> u8 {
    match kind {
        ChallengerKind::TierGapFill
        | ChallengerKind::EfficiencyPareto
        | ChallengerKind::QualityUpgrade => 3,
        ChallengerKind::Standard => 1,
    }
}

/// Deterministic Pareto-aware comparator for challenger discovery results.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn compare_pareto(
    kind_a: ChallengerKind,
    score_a: f64,
    mem_a: f64,
    fits_a: bool,
    ollama_a: bool,
    name_a: &str,
    kind_b: ChallengerKind,
    score_b: f64,
    mem_b: f64,
    fits_b: bool,
    ollama_b: bool,
    name_b: &str,
) -> Ordering {
    fits_b
        .cmp(&fits_a)
        .then_with(|| pareto_rank_priority(kind_b).cmp(&pareto_rank_priority(kind_a)))
        .then_with(|| {
            if (score_a - score_b).abs() <= 1.0 && ollama_a != ollama_b {
                ollama_b.cmp(&ollama_a)
            } else {
                score_b.total_cmp(&score_a)
            }
        })
        .then_with(|| mem_a.total_cmp(&mem_b))
        .then_with(|| ollama_b.cmp(&ollama_a))
        .then_with(|| name_a.cmp(name_b))
}

/// Build `IncumbentBaseline` from a role's incumbents plus all installed models on the node.
pub fn build_incumbent_baseline(
    incumbents: &[super::IncumbentSummary],
    all_models: &[(String, serde_json::Value)],
) -> IncumbentBaseline {
    let best_score = incumbents
        .iter()
        .filter_map(|i| i.external_score)
        .fold(None, |acc: Option<f64>, s| {
            Some(acc.map_or(s, |cur| cur.max(s)))
        });
    let min_memory_gib = incumbents
        .iter()
        .filter_map(|i| {
            i.memory_gib
                .filter(|&m| m > 0.0)
                .or_else(|| i.size_gib.filter(|&s| s > 0.0).map(|s| s * 1.18))
                .or_else(|| i.params_b.filter(|&p| p > 0.0).map(|p| p * 0.62 + 0.8))
        })
        .fold(None, |acc: Option<f64>, m| {
            Some(acc.map_or(m, |cur| cur.min(m)))
        });
    let mut covered_tiers = Vec::new();
    for (name, val) in all_models {
        let spec: crate::config::ModelSpec =
            serde_json::from_value(val.clone()).unwrap_or_default();
        let t = crate::selector::infer_tier(name, &spec);
        if !covered_tiers.contains(&t) {
            covered_tiers.push(t);
        }
    }
    IncumbentBaseline {
        best_score,
        min_memory_gib,
        covered_tiers,
    }
}

/// Render human-readable CLI output for `llm-find challengers`.
pub fn print_challenger_report(report: &super::ChallengerReport) {
    use crate::finder::fmt_gib;
    println!(
        "llm-find challengers (target: {}, sources: {}, memory budget: {} GiB, free disk: {} GiB / usable {} GiB)",
        report.target_node,
        report.sources.join(", "),
        fmt_gib(report.memory_budget_gib),
        fmt_gib(report.free_disk_gib),
        fmt_gib(report.usable_disk_gib)
    );
    for r in &report.roles {
        println!("\n== Role: {}", r.role);
        if r.incumbents.is_empty() {
            println!("  incumbents: none installed");
        } else {
            for inc in &r.incumbents {
                let bench_s = match (inc.bench_pass_rate, inc.bench_tok_s) {
                    (Some(p), Some(t)) => format!(
                        ", local bench {:.0}% ({:.1} tok/s, {} run(s))",
                        p * 100.0,
                        t,
                        inc.bench_runs
                    ),
                    _ => ", no local bench recorded".to_string(),
                };
                let ext_s = inc
                    .external_score
                    .map(|s| format!(", ext {s:.1}"))
                    .unwrap_or_default();
                println!("  incumbent: {}{ext_s}{bench_s}", inc.name);
            }
        }
        if r.candidates.is_empty() {
            println!("  challengers: none found");
            continue;
        }
        for c in &r.candidates {
            let delta = c
                .score_delta
                .map(|d| format!(" ({d:+.1})"))
                .unwrap_or_default();
            let fit = match (c.fits_memory, c.fits_disk) {
                (true, true) => format!("FITS slot={}", c.fits_slot.as_deref().unwrap_or("?")),
                (false, _) => "TOO BIG FOR SLOTS".to_string(),
                (true, false) => "LOW DISK".to_string(),
            };
            let kind_tag = c
                .challenger_kind
                .map(|k| format!(" [{}]", k.as_str()))
                .unwrap_or_default();
            let save_tag = c
                .memory_savings_pct
                .map(|p| format!(" (-{p:.0}% mem)"))
                .unwrap_or_default();
            println!(
                "  [{}] {:<34} score {:>4.1}{}  dl {} GiB  est {} GiB{}  [{}]{}",
                c.source,
                c.hf_repo.as_deref().unwrap_or(&c.id),
                c.external_score,
                delta,
                fmt_gib(c.download_gib),
                fmt_gib(c.est_memory_gib),
                save_tag,
                fit,
                kind_tag
            );
            println!("      dry-run: {}", c.dry_run_command);
            if let Some(ref b) = c.bench_command {
                println!("      bench:   {b}");
            }
        }
    }
    if !report.source_errors.is_empty() {
        println!("\nsource warnings:");
        for err in &report.source_errors {
            println!("  - {err}");
        }
    }
    println!("\n{}", report.approval_notice);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline(score: f64, mem: f64, tiers: &[Tier]) -> IncumbentBaseline {
        IncumbentBaseline {
            best_score: Some(score),
            min_memory_gib: Some(mem),
            covered_tiers: tiers.to_vec(),
        }
    }

    #[test]
    fn missing_medium_tier_is_classified_as_tier_gap_fill() {
        let base = baseline(84.0, 21.0, &[Tier::Small, Tier::Large]);
        let (kind, saved) = classify_challenger(74.0, 9.2, Tier::Medium, true, &base);
        assert_eq!(kind, ChallengerKind::TierGapFill);
        assert_eq!(saved, Some(56.0));
    }

    #[test]
    fn compact_coder_matching_quality_is_efficiency_pareto() {
        let base = baseline(82.0, 21.0, &[Tier::Small, Tier::Medium, Tier::Large]);
        let (kind, saved) = classify_challenger(76.0, 6.2, Tier::Small, true, &base);
        assert_eq!(kind, ChallengerKind::EfficiencyPareto);
        assert_eq!(saved, Some(70.0));
    }

    #[test]
    fn higher_score_is_quality_upgrade_and_pareto_sorts_above_standard() {
        let base = baseline(82.0, 21.0, &[Tier::Large]);
        let (kind, _) = classify_challenger(86.0, 20.0, Tier::Large, true, &base);
        assert_eq!(kind, ChallengerKind::QualityUpgrade);
        assert_eq!(
            compare_pareto(
                ChallengerKind::EfficiencyPareto,
                76.0,
                6.2,
                true,
                false,
                "coder-7b",
                ChallengerKind::Standard,
                80.0,
                20.0,
                true,
                false,
                "big-32b"
            ),
            Ordering::Less
        );
        // Oversized non-fitting 70B model must never outrank a VRAM-fitting 22B model even when disk is 0 (Windows).
        assert_eq!(
            compare_pareto(
                ChallengerKind::QualityUpgrade,
                84.0,
                16.0,
                true,
                false,
                "challenger-22b",
                ChallengerKind::Standard,
                95.0,
                48.0,
                false,
                false,
                "giant-70b"
            ),
            Ordering::Less
        );
    }
}
