// crates/locaility-server/src/bench/trial_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for Pareto challenger trial candidate filtering and win/cleanup verdicts.

use super::{evaluate_trial_verdict, select_worthy_challengers};
use crate::finder::challengers::pareto::ChallengerKind;
use crate::finder::challengers::ChallengerCandidate;
use crate::selector::Tier;

fn sample_candidate(
    id: &str,
    fits_mem: bool,
    fits_disk: bool,
    installed: bool,
    beats: bool,
    kind: Option<ChallengerKind>,
    score: f64,
) -> ChallengerCandidate {
    ChallengerCandidate {
        id: id.to_string(),
        name: id.to_string(),
        source: "hf".to_string(),
        role: "code".to_string(),
        hf_repo: Some(format!("Qwen/{id}-GGUF")),
        quant: Some("Q4_K_M".to_string()),
        params_b: Some(14.0),
        download_gib: 8.5,
        est_memory_gib: 10.2,
        fits_memory: fits_mem,
        fits_disk,
        fits_slot: Some("slot1".to_string()),
        external_score: score,
        benchmark_label: "LiveCodeBench".to_string(),
        summary: "test".to_string(),
        beats_incumbent_claim: beats,
        score_delta: Some(4.5),
        already_installed: installed,
        dry_run_command: format!("llm-find get Qwen/{id}-GGUF --capability coding"),
        bench_command: None,
        challenger_kind: kind,
        target_tier: Some(Tier::Medium),
        memory_savings_pct: None,
    }
}

#[test]
fn worthy_filter_rejects_installed_or_unfitting_and_ranks_pareto_winners_first() {
    let list = vec![
        sample_candidate("already-here", true, true, true, true, None, 95.0),
        sample_candidate("too-big-vram", false, true, false, true, None, 99.0),
        sample_candidate("no-disk", true, false, false, true, None, 98.0),
        sample_candidate("weaker-non-pareto", true, true, false, false, None, 60.0),
        sample_candidate("quality-up", true, true, false, true, None, 86.0),
        sample_candidate(
            "tier-gap",
            true,
            true,
            false,
            false,
            Some(ChallengerKind::TierGapFill),
            82.0,
        ),
    ];

    let worthy = select_worthy_challengers(list);
    let ids: Vec<&str> = worthy.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, vec!["tier-gap", "quality-up"]);
}

#[test]
fn trial_verdict_requires_load_smoke_and_strict_bench_win_or_gap_fill_floor() {
    // Load smoke failure always loses even if bench numbers were non-zero.
    assert!(!evaluate_trial_verdict(false, 1.0, 120.0, None));

    // Empty tier gap (no incumbent): passes when load smoke ok and >= 66% micro-bench pass rate.
    assert!(evaluate_trial_verdict(true, 0.67, 45.0, None));
    assert!(!evaluate_trial_verdict(true, 0.34, 45.0, None));

    // Against incumbent (0.67 pass rate, 50 tok/s): wins on higher pass rate or equal + 10% tok/s.
    assert!(evaluate_trial_verdict(true, 1.0, 40.0, Some((0.67, 50.0))));
    assert!(evaluate_trial_verdict(true, 0.67, 56.0, Some((0.67, 50.0))));
    assert!(!evaluate_trial_verdict(
        true,
        0.67,
        52.0,
        Some((0.67, 50.0))
    ));
}
