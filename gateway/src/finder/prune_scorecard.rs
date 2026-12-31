// gateway/src/finder/prune_scorecard.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Scorecard-aware protection and dominated/high-escalation ranking for `llm-find prune`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use crate::config::Config;
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::store::{list_for_node_fingerprint, open_readonly};
use crate::scorecard::ModelScorecard;
use crate::selector::Tier;

pub const MIN_LEADER_POSTERIOR: f64 = 0.50;
pub const MAX_LEADER_ESCALATION: f64 = 0.50;
pub const FAIL_POSTERIOR_THRESHOLD: f64 = 0.40;
pub const DOMINATION_PASS_MARGIN: f64 = 0.10;
pub const MIN_DOMINATION_RUNS: u64 = 5;

/// Empirical scorecard evaluation for one configured model during `llm-find prune`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelPruneEval {
    pub top_tier_kept: Option<String>,
    pub dominated_reason: Option<String>,
    pub empirical_pass_rate: Option<f64>,
    pub escalation_rate: Option<f64>,
    pub avg_wh: Option<f64>,
    pub dominated: bool,
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn fmt_metrics(card: &ModelScorecard) -> String {
    let pass_pct = card.posterior_mean() * 100.0;
    let esc_pct = card.escalation_rate() * 100.0;
    if card.ewma_wh > 0.0 {
        format!(
            "pass {pass_pct:.0}%, esc {esc_pct:.0}%, {:.3} Wh",
            card.ewma_wh
        )
    } else {
        format!("pass {pass_pct:.0}%, esc {esc_pct:.0}%, 0.000 Wh")
    }
}

fn eligible_leader(card: &ModelScorecard) -> bool {
    (card.is_seeded || card.total_runs > 0)
        && card.posterior_mean() >= MIN_LEADER_POSTERIOR
        && card.escalation_rate() < MAX_LEADER_ESCALATION
}

fn pick_tier_leader<'a>(cards: &[&'a ModelScorecard]) -> Option<&'a ModelScorecard> {
    cards
        .iter()
        .copied()
        .filter(|c| eligible_leader(c))
        .max_by(|a, b| {
            a.posterior_mean()
                .total_cmp(&b.posterior_mean())
                .then_with(|| b.total_runs.cmp(&a.total_runs))
                .then_with(|| b.key.model_id.cmp(&a.key.model_id))
        })
}

fn mature_for_domination(card: &ModelScorecard) -> bool {
    card.total_runs >= MIN_DOMINATION_RUNS || (card.is_seeded && card.total_runs >= 3)
}

fn peer_covers_roles(peer_roles: &[String], target_roles: &[String]) -> bool {
    if target_roles.is_empty() {
        return true;
    }
    target_roles
        .iter()
        .all(|r| peer_roles.iter().any(|p| p.eq_ignore_ascii_case(r)))
}

fn check_domination(
    card: &ModelScorecard,
    leader: Option<&ModelScorecard>,
    tier_cards: &[&ModelScorecard],
    roles_by_model: &BTreeMap<String, Vec<String>>,
) -> Option<String> {
    if leader.is_some_and(|l| l.key.model_id == card.key.model_id) {
        return None;
    }
    if !mature_for_domination(card) {
        return None;
    }
    let esc = card.escalation_rate();
    let mean = card.posterior_mean();
    if esc >= MAX_LEADER_ESCALATION {
        return Some(format!(
            "high cloud escalation on {} tier ({}, {} runs)",
            card.key.task_tier.as_str(),
            fmt_metrics(card),
            card.total_runs
        ));
    }
    if mean < FAIL_POSTERIOR_THRESHOLD {
        return Some(format!(
            "low empirical pass posterior on {} tier ({}, {} runs)",
            card.key.task_tier.as_str(),
            fmt_metrics(card),
            card.total_runs
        ));
    }
    let my_roles = roles_by_model
        .get(&card.key.model_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    for peer in tier_cards {
        if peer.key.model_id == card.key.model_id || !mature_for_domination(peer) {
            continue;
        }
        if peer.posterior_mean() < mean + DOMINATION_PASS_MARGIN {
            continue;
        }
        if peer.escalation_rate() > esc {
            continue;
        }
        // Do not call a low-energy helper dominated by a high-wattage model.
        if card.ewma_wh > 0.0 && peer.ewma_wh > card.ewma_wh * 1.15 {
            continue;
        }
        let peer_roles = roles_by_model
            .get(&peer.key.model_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if !peer_covers_roles(peer_roles, my_roles) {
            continue;
        }
        return Some(format!(
            "dominated by {} on {} tier ({}; peer pass {:.0}%, esc {:.0}%)",
            peer.key.model_id,
            card.key.task_tier.as_str(),
            fmt_metrics(card),
            peer.posterior_mean() * 100.0,
            peer.escalation_rate() * 100.0
        ));
    }
    None
}

/// Evaluate configured `models` (`(name, roles)`) against local empirical `scorecards`.
pub fn evaluate_prune_scorecards(
    models: &[(String, Vec<String>)],
    scorecards: &[ModelScorecard],
) -> BTreeMap<String, ModelPruneEval> {
    let mut out: BTreeMap<String, ModelPruneEval> = BTreeMap::new();
    let mut roles_by_model: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut configured: BTreeSet<&str> = BTreeSet::new();
    for (name, roles) in models {
        out.insert(name.clone(), ModelPruneEval::default());
        roles_by_model.insert(name.clone(), roles.clone());
        configured.insert(name.as_str());
    }

    let active_cards: Vec<&ModelScorecard> = scorecards
        .iter()
        .filter(|c| configured.contains(c.key.model_id.as_str()) && c.is_valid())
        .collect();
    if active_cards.is_empty() {
        return out;
    }

    let mut by_tier: BTreeMap<Tier, Vec<&ModelScorecard>> = BTreeMap::new();
    for card in &active_cards {
        by_tier.entry(card.key.task_tier).or_default().push(*card);
    }

    let mut leaders: BTreeMap<Tier, &ModelScorecard> = BTreeMap::new();
    for (tier, tier_cards) in &by_tier {
        if let Some(leader) = pick_tier_leader(tier_cards) {
            leaders.insert(*tier, leader);
            if let Some(entry) = out.get_mut(&leader.key.model_id) {
                if entry.top_tier_kept.is_none() {
                    entry.top_tier_kept = Some(format!(
                        "top empirical performer for {} tier ({})",
                        tier.as_str(),
                        fmt_metrics(leader)
                    ));
                }
            }
        }
    }

    // Aggregate per-model empirical metrics across tiers where the model ran.
    let mut sums: BTreeMap<&str, (f64, f64, f64, usize)> = BTreeMap::new();
    for card in &active_cards {
        if !card.is_seeded && card.total_runs == 0 {
            continue;
        }
        let acc = sums
            .entry(card.key.model_id.as_str())
            .or_insert((0.0, 0.0, 0.0, 0));
        acc.0 += card.posterior_mean();
        acc.1 = acc.1.max(card.escalation_rate());
        acc.2 += card.ewma_wh;
        acc.3 += 1;
    }
    for (model, (pass_sum, esc_max, wh_sum, count)) in sums {
        if count == 0 {
            continue;
        }
        if let Some(entry) = out.get_mut(model) {
            let n = count as f64;
            entry.empirical_pass_rate = Some(round3(pass_sum / n));
            entry.escalation_rate = Some(round3(esc_max));
            entry.avg_wh = Some(round3(wh_sum / n));
        }
    }

    for (tier, tier_cards) in &by_tier {
        let leader = leaders.get(tier).copied();
        for card in tier_cards {
            // Do not mark a model dominated if it is the protected #1 leader on another tier.
            if out
                .get(&card.key.model_id)
                .is_some_and(|e| e.top_tier_kept.is_some())
            {
                continue;
            }
            if let Some(reason) = check_domination(card, leader, tier_cards, &roles_by_model) {
                if let Some(entry) = out.get_mut(&card.key.model_id) {
                    entry.dominated = true;
                    if entry.dominated_reason.is_none() {
                        entry.dominated_reason = Some(reason);
                    }
                }
            }
        }
    }

    out
}

/// Best-effort loader for local `model_scorecards` matching the current hardware fingerprint.
pub fn load_local_scorecards_for_prune(state_dir: &Path, cfg_val: &Value) -> Vec<ModelScorecard> {
    let Ok(Some(conn)) = open_readonly(state_dir) else {
        return Vec::new();
    };
    let mut parsed = Config::from_value(cfg_val).unwrap_or_default();
    parsed.source_path = Some(state_dir.join("config.json"));
    let fp = local_hardware_fingerprint(&parsed, &[]);
    let cards = list_for_node_fingerprint(&conn, "local", &fp).unwrap_or_default();
    if !cards.is_empty() {
        return cards;
    }
    list_for_node_fingerprint(&conn, "local", "").unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finder::prune::{cmd_prune, plan_prune_with_scorecards};
    use crate::kit::test_env::unique_temp_dir;
    use crate::scorecard::store::{apply_task_outcome, open_readwrite};
    use crate::scorecard::{ScorecardKey, TaskOutcome};
    use serde_json::json;
    use std::fs;

    fn card(
        model: &str,
        tier: Tier,
        alpha: f64,
        beta: f64,
        runs: u64,
        escalations: u64,
        wh: f64,
    ) -> ModelScorecard {
        ModelScorecard {
            key: ScorecardKey::new("local", "fp_t", model, tier),
            alpha,
            beta,
            ewma_latency_ms: 800.0,
            ewma_tok_s: 95.0,
            ewma_wh: wh,
            ewma_cloud_reviews: 0.0,
            total_runs: runs,
            escalations,
            is_seeded: true,
            prior_source: "empirical".into(),
            last_used_at: Some("2026-12-30T00:00:00Z".into()),
            updated_at: "2026-12-30T00:00:00Z".into(),
        }
    }

    #[test]
    fn scorecard_prune_protects_tier_leader_and_sole_provider_and_ranks_dominated_first() {
        let cfg = json!({
            "default_model": "default-coder",
            "models_cleanup": {
                "prune_unused": true,
                "window_days": 30,
                "min_requests": 1,
                "keep_models": []
            },
            "models": {
                "default-coder": {"size_gib": 14.0, "capabilities": ["code", "reasoning"]},
                "tier-leader-idle": {"size_gib": 16.0, "capabilities": ["code", "reasoning"]},
                "high-esc-challenger": {"size_gib": 9.0, "capabilities": ["code"]},
                "dominated-challenger": {"size_gib": 11.0, "capabilities": ["code"]},
                "sole-vision-flaky": {"size_gib": 7.0, "capabilities": ["vision"]},
                "idle-unscored": {"size_gib": 22.0, "capabilities": ["code"]}
            }
        });
        let mut usage = BTreeMap::new();
        // Even with recent requests, dominated / high-escalation challengers should surface.
        usage.insert(
            "high-esc-challenger".to_string(),
            (6, Some("2026-12-29T00:00:00Z".into())),
        );
        usage.insert(
            "dominated-challenger".to_string(),
            (4, Some("2026-12-29T00:00:00Z".into())),
        );

        let cards = vec![
            card("tier-leader-idle", Tier::Large, 14.0, 2.0, 10, 0, 0.28),
            card("high-esc-challenger", Tier::Large, 3.0, 7.0, 8, 5, 0.35),
            card("dominated-challenger", Tier::Large, 5.0, 5.0, 6, 1, 0.32),
            card("sole-vision-flaky", Tier::Medium, 2.0, 8.0, 8, 6, 0.20),
        ];

        let report = plan_prune_with_scorecards(&cfg, &usage, &cards, None, None);
        let kept_names: Vec<&str> = report.kept.iter().map(|k| k.name.as_str()).collect();
        assert!(kept_names.contains(&"default-coder"));
        assert!(kept_names.contains(&"tier-leader-idle"));
        assert!(kept_names.contains(&"sole-vision-flaky"));

        let leader_entry = report
            .kept
            .iter()
            .find(|k| k.name == "tier-leader-idle")
            .unwrap();
        assert!(leader_entry
            .reason
            .contains("top empirical performer for large tier"));

        // Dominated models sort before merely idle models, ordered by escalation rate.
        let cand_names: Vec<&str> = report.candidates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            cand_names,
            vec![
                "high-esc-challenger",
                "dominated-challenger",
                "idle-unscored"
            ]
        );
        assert!(report.candidates[0].dominated);
        assert!(report.candidates[0]
            .reason
            .contains("high cloud escalation"));
        assert!(report.candidates[0].reason.contains("Wh"));
        assert!(report.candidates[1].dominated);
        assert!(report.candidates[1]
            .reason
            .contains("dominated by tier-leader-idle"));
        assert!(!report.candidates[2].dominated);
    }

    #[test]
    fn low_wattage_helper_is_not_dominated_by_higher_wattage_peer() {
        let models = vec![
            ("helper".to_string(), vec!["code".to_string()]),
            ("power-peer".to_string(), vec!["code".to_string()]),
        ];
        // helper: posterior 0.70, 0.05 Wh; peer: posterior 0.90 (>= 0.70 + 0.10 margin),
        // equal escalation, but 0.30 Wh > 0.05 * 1.15 so the wattage guard must apply.
        let cards = vec![
            card("helper", Tier::Large, 7.0, 3.0, 10, 0, 0.05),
            card("power-peer", Tier::Large, 9.0, 1.0, 10, 0, 0.30),
        ];
        let out = evaluate_prune_scorecards(&models, &cards);
        let helper = &out["helper"];
        assert!(!helper.dominated);
        assert!(helper.dominated_reason.is_none());
        // The high-wattage peer is the tier leader and is never dominated itself.
        assert!(out["power-peer"].top_tier_kept.is_some());
        assert!(!out["power-peer"].dominated);
    }

    #[test]
    fn small_tier_leader_is_never_marked_dominated_on_large_tier() {
        let models = vec![
            ("small-leader".to_string(), vec!["code".to_string()]),
            ("large-peer".to_string(), vec!["code".to_string()]),
        ];
        // small-leader is the #1 leader on Tier::Small (posterior 0.90) but has a
        // weaker Tier::Large card (posterior 0.45) that large-peer would otherwise
        // dominate (0.90 >= 0.45 + 0.10 margin, equal escalation, equal wattage).
        let cards = vec![
            card("small-leader", Tier::Small, 9.0, 1.0, 10, 0, 0.20),
            card("small-leader", Tier::Large, 4.5, 5.5, 10, 0, 0.20),
            card("large-peer", Tier::Large, 9.0, 1.0, 10, 0, 0.20),
        ];
        let out = evaluate_prune_scorecards(&models, &cards);
        let entry = &out["small-leader"];
        assert!(entry
            .top_tier_kept
            .as_deref()
            .is_some_and(|r| r.contains("small tier")));
        assert!(!entry.dominated);
        assert!(entry.dominated_reason.is_none());
    }

    #[test]
    fn cmd_prune_reads_sqlite_scorecards_and_enforces_yes_consent() {
        let _env = crate::kit::test_env::lock_env();
        let dir = unique_temp_dir("locaility-prune-scorecard-cli");
        let cfg_val = json!({
            "runtime": "static",
            "default_model": "default-coder",
            "models_cleanup": {"prune_unused": true, "window_days": 30, "min_requests": 1},
            "models": {
                "default-coder": {"size_gib": 12.0, "capabilities": ["code"]},
                "leader-coder": {"size_gib": 14.0, "capabilities": ["code"]},
                "bad-challenger": {"size_gib": 9.0, "capabilities": ["code"]}
            }
        });
        fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&cfg_val).unwrap(),
        )
        .unwrap();
        let mut parsed = Config::from_value(&cfg_val).unwrap();
        parsed.source_path = Some(dir.join("config.json"));
        let fp = local_hardware_fingerprint(&parsed, &[]);
        let conn = open_readwrite(&dir).unwrap();
        for _ in 0..6 {
            apply_task_outcome(
                &conn,
                &TaskOutcome {
                    key: ScorecardKey::new("local", &fp, "leader-coder", Tier::Large),
                    local_passed: true,
                    cloud_reviews: 0,
                    escalated_to_cloud: false,
                    latency_ms: Some(450.0),
                    tok_s: Some(110.0),
                    measured_wh: Some(0.22),
                    is_bootstrap_seed: false,
                    prior_source: None,
                },
                &parsed.router,
            )
            .unwrap();
            apply_task_outcome(
                &conn,
                &TaskOutcome {
                    key: ScorecardKey::new("local", &fp, "bad-challenger", Tier::Large),
                    local_passed: false,
                    cloud_reviews: 1,
                    escalated_to_cloud: true,
                    latency_ms: Some(900.0),
                    tok_s: Some(55.0),
                    measured_wh: Some(0.41),
                    is_bootstrap_seed: false,
                    prior_source: None,
                },
                &parsed.router,
            )
            .unwrap();
        }
        drop(conn);

        // Consent check: --apply without --yes refuses to mutate config.json.
        assert_eq!(cmd_prune(&["--apply".into()], &dir).unwrap(), 2);

        // Explicit --apply --yes removes only bad-challenger and preserves leader-coder.
        assert_eq!(
            cmd_prune(&["--apply".into(), "--yes".into()], &dir).unwrap(),
            0
        );
        let after: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
        let models = after["models"].as_object().unwrap();
        assert!(models.contains_key("default-coder"));
        assert!(models.contains_key("leader-coder"));
        assert!(!models.contains_key("bad-challenger"));
        let _ = fs::remove_dir_all(&dir);
    }
}
