// gateway/src/bench/auto_probe.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cooperative idle micro-calibration prober (with accelerated quiet-hours cadence)
//! and proactive Challenger Radar pain-signal detector (`locaility bench radar`).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::bench::auto_probe_facets::find_uncalibrated_specialty_arms;
use crate::bench::calibrate::{
    record_bench_cases_with_role, record_facet_only_cases, role_to_tier,
};
use crate::bench::ladder::{order_models_ascending, select_cases_for_tier};
use crate::bench::stream::{run_case, CaseResult};
use crate::bench::suites::load_suites;
use crate::cli_use;
use crate::clock;
use crate::config::Config;
use crate::finder::challengers::{discover_challengers, ChallengerCandidate, ChallengerOpts};
use crate::optimization::resolve_optimization_policy;
use crate::runtime::NativeRuntime;
use crate::scorecard::cache::snapshot_cached;
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::ScorecardKey;
use crate::selector::rank::slot_fits_model;
use crate::selector::{infer_tier, SlotSnapshot, Tier};
use crate::state::build_backend_client;

const ROLE_TIERS: [(&str, Tier); 3] = [
    ("triage", Tier::Small),
    ("writing", Tier::Medium),
    ("code", Tier::Large),
];

const RADAR_USAGE: &str =
    "locaility bench radar: inspect fleet calibration gaps, pain signals, and idle micro-probing.

  locaility bench radar [--probe] [--json]

Reports active optimization profile, empirical arm calibration coverage, detected
fleet pain signals (`missing_tier`, `high_escalation`, `worker_slot_underutilized`),
and Pareto challenger suggestions. With `--probe`, runs one cooperative micro-bench
case on the next uncalibrated installed arm.";

#[derive(Debug, Clone, Serialize)]
pub struct AutoProbeSummary {
    pub ts: String,
    pub model: String,
    pub role: String,
    pub target_tier: String,
    pub cases_run: usize,
    pub cases_passed: usize,
    pub tok_s: f64,
    pub quiet_hours_boost: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RadarPainSignal {
    pub kind: String,
    pub tier: String,
    pub role: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChallengerRadarReport {
    pub effective_profile: String,
    pub auto_eco_active: bool,
    pub quiet_hours_active: bool,
    pub auto_probe_idle: bool,
    pub calibrated_arms: usize,
    pub total_installed_arms: usize,
    pub uncalibrated_arms: Vec<String>,
    pub calibrated_specialty_arms: usize,
    pub total_specialty_arms: usize,
    pub uncalibrated_specialty_arms: Vec<String>,
    pub last_auto_probe: Option<AutoProbeSummary>,
    pub pain_signals: Vec<RadarPainSignal>,
    pub recommendations: Vec<ChallengerCandidate>,
}

static LAST_PROBE: Mutex<(u64, Option<AutoProbeSummary>)> = Mutex::new((0, None));

pub fn now_epoch_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn last_probe_state() -> (u64, Option<AutoProbeSummary>) {
    LAST_PROBE.lock().map(|g| g.clone()).unwrap_or((0, None))
}

pub fn note_probe(summary: AutoProbeSummary) {
    if let Ok(mut g) = LAST_PROBE.lock() {
        *g = (now_epoch_s(), Some(summary));
    }
}

pub fn is_quiet_hours_now(state_dir: &Path) -> bool {
    let window = crate::setup::enforce::pref_str(state_dir, "quiet_hours");
    let now_s = now_epoch_s();
    let minute_of_day = ((now_s % 86_400) / 60) as u32;
    crate::setup::enforce::in_window(&window, minute_of_day)
}

/// True when any slot snapshot is currently loading or unloading weights,
/// during which background idle micro-probes must yield.
pub fn any_slot_transitioning(slot_rows: &[serde_json::Value]) -> bool {
    slot_rows.iter().any(|s| {
        matches!(
            s.get("state").and_then(serde_json::Value::as_str),
            Some("loading" | "unloading")
        )
    })
}

/// Evaluate whether an idle micro-calibration probe may run now, returning the
/// case budget (`1` in normal hours, `2` during configured quiet hours).
#[allow(clippy::too_many_arguments)]
pub fn check_idle_probe_eligibility(
    cfg: &Config,
    in_flight_total: usize,
    queue_depth: usize,
    active_holds: usize,
    last_activity_age_s: u64,
    ups_on_battery: bool,
    quiet_hours: bool,
    now_s: u64,
    last_probe_s: u64,
    force: bool,
) -> Result<usize, &'static str> {
    if ups_on_battery {
        return Err("ups_on_battery");
    }
    if in_flight_total > 0 || queue_depth > 0 {
        return Err("traffic_active");
    }
    if !force && !cfg.router.auto_probe_idle {
        return Err("auto_probe_disabled");
    }
    if !force && active_holds > 0 {
        return Err("task_hold_active");
    }
    let min_idle = if quiet_hours {
        (cfg.router.auto_probe_min_idle_s / 2).max(15)
    } else {
        cfg.router.auto_probe_min_idle_s
    };
    if !force && last_activity_age_s < min_idle {
        return Err("recently_active");
    }
    let cooldown = if quiet_hours {
        cfg.router.auto_probe_quiet_cooldown_s
    } else {
        cfg.router.auto_probe_cooldown_s
    };
    if !force && last_probe_s > 0 && now_s.saturating_sub(last_probe_s) < cooldown {
        return Err("cooldown_active");
    }
    Ok(if quiet_hours { 2 } else { 1 })
}

/// Inspect installed models and return `(calibrated_count, total_arms, uncalibrated_triples)`,
/// ordering already-warm models first and smallest ascending models next.
pub fn find_uncalibrated_arms(
    cfg: &Config,
    slots: &[SlotSnapshot],
    state_dir: &Path,
) -> (usize, usize, Vec<(String, String, Tier)>) {
    let installed_names: Vec<String> = cfg
        .models
        .iter()
        .filter(|(_, m)| {
            cfg.runtime == "static" || m.url.is_some() || crate::runtime::is_downloaded(m)
        })
        .map(|(n, _)| n.clone())
        .collect();
    if installed_names.is_empty() {
        return (0, 0, Vec::new());
    }
    let asc = order_models_ascending(cfg, slots, &installed_names);
    let mut ordered = Vec::with_capacity(asc.len());
    for m in &asc {
        if slots
            .iter()
            .any(|s| s.ready && s.model.as_deref() == Some(m.as_str()))
        {
            ordered.push(m.clone());
        }
    }
    for m in asc {
        if !ordered.contains(&m) {
            ordered.push(m);
        }
    }

    let sc_snap = snapshot_cached(state_dir).ok().flatten();
    let hw_fp = local_hardware_fingerprint(cfg, slots);
    let mut calibrated = 0usize;
    let mut total = 0usize;
    let mut uncalibrated = Vec::new();

    for model in &ordered {
        let Some(spec) = cfg.models.get(model) else {
            continue;
        };
        if matches!(
            spec.runtime
                .as_deref()
                .and_then(crate::runtime::engines::canonical_runtime),
            Some("whispercpp" | "sdcpp" | "piper")
        ) {
            continue;
        }
        let m_tier = infer_tier(model, spec);
        for (role, tier) in ROLE_TIERS {
            let role_relevant = m_tier == tier
                || spec
                    .roles
                    .iter()
                    .chain(spec.capabilities.iter())
                    .any(|r| r.eq_ignore_ascii_case(role) || (role == "code" && r == "coding"));
            if !role_relevant {
                continue;
            }
            total += 1;
            let node = crate::bench::energy_window::resolve_target_node(cfg, model);
            let key = ScorecardKey::new(&node, &hw_fp, model, tier);
            let is_cal = sc_snap
                .as_ref()
                .and_then(|s| s.get_model(&key))
                .is_some_and(|card| card.is_seeded || card.total_runs > 0);
            if is_cal {
                calibrated += 1;
            } else {
                uncalibrated.push((model.clone(), role.to_string(), tier));
            }
        }
    }
    (calibrated, total, uncalibrated)
}

pub fn detect_pain_signals(
    cfg: &Config,
    slots: &[SlotSnapshot],
    state_dir: &Path,
) -> Vec<RadarPainSignal> {
    let mut signals = Vec::new();
    let installed: Vec<(&String, &crate::config::ModelSpec)> = cfg
        .models
        .iter()
        .filter(|(_, m)| {
            cfg.runtime == "static" || m.url.is_some() || crate::runtime::is_downloaded(m)
        })
        .collect();

    if !installed.is_empty() {
        let has_large = installed
            .iter()
            .any(|(n, m)| infer_tier(n, m) == Tier::Large);
        let has_medium = installed
            .iter()
            .any(|(n, m)| infer_tier(n, m) == Tier::Medium);
        if has_large && !has_medium {
            signals.push(RadarPainSignal {
                kind: "missing_tier".to_string(),
                tier: "medium".to_string(),
                role: "writing".to_string(),
                summary:
                    "No medium-tier (7B-14B) model is installed; routine medium prompts fall up to large models."
                        .to_string(),
            });
        }
    }

    for s in slots {
        if s.norm_node() != "local" && s.memory_gib > 0.5 && s.memory_gib <= 8.5 {
            let any_coder_or_writer = installed.iter().any(|(_, m)| {
                slot_fits_model(cfg, s, m)
                    && m.roles
                        .iter()
                        .chain(m.capabilities.iter())
                        .any(|r| matches!(r.as_str(), "writing" | "code" | "coding"))
            });
            if !any_coder_or_writer {
                signals.push(RadarPainSignal {
                    kind: "worker_slot_underutilized".to_string(),
                    tier: "small".to_string(),
                    role: "code".to_string(),
                    summary: format!(
                        "Worker slot '{}' on '{}' ({:.1} GiB) has no fitting compact writing/code model.",
                        s.name,
                        s.norm_node(),
                        s.memory_gib
                    ),
                });
            }
        }
    }

    if let Some(snap) = snapshot_cached(state_dir).ok().flatten() {
        let all_local = snap.list_for_node("local", "");
        let hw_fp = local_hardware_fingerprint(cfg, slots);
        let fp_prefix = format!("{hw_fp}:");
        let local_cards = all_local
            .into_iter()
            .filter(|c| {
                c.is_valid()
                    && c.total_runs >= 5
                    && (c.key.hardware_fingerprint == hw_fp
                        || c.key.hardware_fingerprint.starts_with(&fp_prefix))
            })
            .collect::<Vec<_>>();

        for (role, tier) in ROLE_TIERS {
            let mut best_native: Option<(&str, &crate::scorecard::ModelScorecard)> = None;
            let mut emitted_escalation = false;

            for (name, spec) in &installed {
                let targets = crate::finder::prune_scorecard::target_tiers_for_model(
                    name,
                    Some(*spec),
                    &spec.roles,
                );
                if !targets.contains(&tier) {
                    continue;
                }
                let best_arm_for_model = local_cards
                    .iter()
                    .filter(|c| c.key.model_id == **name && c.key.task_tier == tier)
                    .max_by(|a, b| a.posterior_mean().total_cmp(&b.posterior_mean()));
                let Some(card) = best_arm_for_model else {
                    continue;
                };
                if card.escalation_rate() > 0.15 {
                    emitted_escalation = true;
                    signals.push(RadarPainSignal {
                        kind: "high_escalation".to_string(),
                        tier: tier.as_str().to_string(),
                        role: role.to_string(),
                        summary: format!(
                            "Model '{}' on {} tier has {:.0}% pass mean and {:.0}% escalation rate across {} runs.",
                            name,
                            tier.as_str(),
                            card.posterior_mean() * 100.0,
                            card.escalation_rate() * 100.0,
                            card.total_runs
                        ),
                    });
                }
                if best_native.is_none_or(|(_, prev)| card.posterior_mean() > prev.posterior_mean())
                {
                    best_native = Some((name.as_str(), card));
                }
            }

            if !emitted_escalation {
                if let Some((best_name, best_card)) = best_native {
                    if best_card.posterior_mean() < 0.80 {
                        signals.push(RadarPainSignal {
                            kind: "high_escalation".to_string(),
                            tier: tier.as_str().to_string(),
                            role: role.to_string(),
                            summary: format!(
                                "Best calibrated {} model '{}' has {:.0}% pass mean (< 80% target) across {} runs.",
                                tier.as_str(),
                                best_name,
                                best_card.posterior_mean() * 100.0,
                                best_card.total_runs
                            ),
                        });
                    }
                }
            }
        }

        // Demand-driven facet gap detection: filter to currently installed models,
        // flag any installed model actively escalating (> 20%), and only flag low
        // posterior mean (< 75%) when no installed model covers that (facet, tier).
        let mut by_facet_tier: std::collections::BTreeMap<
            (&str, Tier),
            Vec<&crate::scorecard::facet_store::FacetScorecard>,
        > = std::collections::BTreeMap::new();
        for fc in snap.facet_cards().values() {
            let is_installed = installed.iter().any(|(n, _)| **n == fc.key.model_id);
            if is_installed
                && fc.key.node_id == "local"
                && (fc.key.hardware_fingerprint == hw_fp
                    || fc.key.hardware_fingerprint.starts_with(&fp_prefix))
                && fc.total_runs >= 5
                && fc.key.facet.contains('/')
            {
                by_facet_tier
                    .entry((fc.key.facet.as_str(), fc.key.task_tier))
                    .or_default()
                    .push(fc);
            }
        }
        for ((facet_name, tier), cards) in by_facet_tier {
            let mut emitted_esc = false;
            for fc in &cards {
                if fc.escalation_rate() > 0.20 {
                    emitted_esc = true;
                    signals.push(RadarPainSignal {
                        kind: "facet_high_escalation".to_string(),
                        tier: tier.as_str().to_string(),
                        role: facet_name.to_string(),
                        summary: format!(
                            "Model '{}' on facet '{}' ({}) has {:.0}% pass mean and {:.0}% escalation rate across {} runs.",
                            fc.key.model_id,
                            facet_name,
                            tier.as_str(),
                            fc.posterior_mean() * 100.0,
                            fc.escalation_rate() * 100.0,
                            fc.total_runs
                        ),
                    });
                }
            }
            if !emitted_esc {
                if let Some(best_fc) = cards
                    .into_iter()
                    .max_by(|a, b| a.posterior_mean().total_cmp(&b.posterior_mean()))
                {
                    if best_fc.posterior_mean() < 0.75 {
                        signals.push(RadarPainSignal {
                            kind: "facet_high_escalation".to_string(),
                            tier: tier.as_str().to_string(),
                            role: facet_name.to_string(),
                            summary: format!(
                                "Best calibrated model '{}' on facet '{}' ({}) has {:.0}% pass mean (< 75% target) across {} runs.",
                                best_fc.key.model_id,
                                facet_name,
                                tier.as_str(),
                                best_fc.posterior_mean() * 100.0,
                                best_fc.total_runs
                            ),
                        });
                    }
                }
            }
        }
    }
    signals
}

pub async fn build_radar_report(
    cfg: &Config,
    slots: &[SlotSnapshot],
    state_dir: &Path,
) -> ChallengerRadarReport {
    let ups_ob = crate::energy::ups::latest_ups_snapshot().on_battery_active;
    let policy = resolve_optimization_policy(cfg, None, None, ups_ob);
    let quiet_hours_active = is_quiet_hours_now(state_dir);
    let (calibrated_arms, total_installed_arms, uncal) =
        find_uncalibrated_arms(cfg, slots, state_dir);
    let (calibrated_specialty_arms, total_specialty_arms, uncal_spec) =
        find_uncalibrated_specialty_arms(cfg, slots, state_dir);
    let (_, last_auto_probe) = last_probe_state();
    let pain_signals = detect_pain_signals(cfg, slots, state_dir);

    let target_role = pain_signals.first().map(|p| p.role.clone());
    let ch_opts = ChallengerOpts {
        role: target_role,
        source: "leaderboard".to_string(),
        node: None,
        limit: 3,
        max_gb: None,
        seed_priors: false,
    };
    let recommendations = discover_challengers(&ch_opts, state_dir)
        .await
        .map(|rep| {
            rep.roles
                .into_iter()
                .flat_map(|r| r.candidates)
                .filter(|c| c.fits_memory && !c.already_installed)
                .take(4)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    ChallengerRadarReport {
        effective_profile: policy.profile.as_str().to_string(),
        auto_eco_active: policy.auto_eco_triggered,
        quiet_hours_active,
        auto_probe_idle: cfg.router.auto_probe_idle,
        calibrated_arms,
        total_installed_arms,
        uncalibrated_arms: uncal
            .into_iter()
            .map(|(m, r, t)| format!("{m}:{r}:{}", t.as_str()))
            .collect(),
        calibrated_specialty_arms,
        total_specialty_arms,
        uncalibrated_specialty_arms: uncal_spec
            .into_iter()
            .map(|(m, _, f, t)| format!("{m}:{f}:{}", t.as_str()))
            .collect(),
        last_auto_probe,
        pain_signals,
        recommendations,
    }
}

/// Execute at most `cases_budget` deterministic verification cases on the top uncalibrated arm.
pub async fn run_one_micro_probe(
    state_dir: &Path,
    cfg: &Config,
    slots: &[SlotSnapshot],
    cases_budget: usize,
    quiet_hours: bool,
) -> Result<Option<AutoProbeSummary>, String> {
    if !cfg!(test) {
        crate::harness::intel_sync::maybe_trigger_weekly_intel_background(state_dir);
    }
    let (_, _, uncal) = find_uncalibrated_arms(cfg, slots, state_dir);
    let (model, role, tier, facet_only) = if let Some((m, r, t)) = uncal.first().cloned() {
        (m, r, t, false)
    } else {
        let (_, _, spec_uncal) = find_uncalibrated_specialty_arms(cfg, slots, state_dir);
        let Some((m, r, _, t)) = spec_uncal.first().cloned() else {
            return Ok(None);
        };
        (m, r, t, true)
    };
    let suites = load_suites(state_dir, None)?;
    let role_cases = suites.cases_for(&role)?;
    let cases = select_cases_for_tier(role_cases, tier, Some(cases_budget.clamp(1, 2)));
    if cases.is_empty() {
        return Ok(None);
    }
    let gateway = cli_use::gateway_url(cfg);
    if !cli_use::gateway_is_up(cfg).await {
        return Err("gateway is not running".to_string());
    }
    let client = build_backend_client();
    let mut results: Vec<CaseResult> = Vec::with_capacity(cases.len());
    for case in &cases {
        results.push(run_case(&client, &gateway, &model, case).await);
    }
    let passed = results.iter().filter(|r| r.passed).count();
    let avg_tok_s = if results.is_empty() {
        0.0
    } else {
        results.iter().map(|r| r.tok_s).sum::<f64>() / (results.len() as f64)
    };
    let hw_fp = local_hardware_fingerprint(cfg, slots);
    let node = crate::bench::energy_window::resolve_target_node(cfg, &model);
    let key = ScorecardKey::new(&node, &hw_fp, &model, tier);
    if facet_only {
        record_facet_only_cases(state_dir, cfg, &key, &role, &results);
    } else {
        record_bench_cases_with_role(state_dir, cfg, &key, Some(&role), &results, None);
    }

    let summary = AutoProbeSummary {
        ts: clock::utc_now_iso(),
        model,
        role: role.clone(),
        target_tier: tier.as_str().to_string(),
        cases_run: results.len(),
        cases_passed: passed,
        tok_s: (avg_tok_s * 10.0).round() / 10.0,
        quiet_hours_boost: quiet_hours,
    };
    note_probe(summary.clone());
    let _ = role_to_tier(&role);
    Ok(Some(summary))
}

pub fn cmd_bench_radar(argv: &[String], state_dir: PathBuf) -> i32 {
    if argv
        .iter()
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{RADAR_USAGE}");
        return 0;
    }
    let do_probe = argv.iter().any(|a| a == "--probe");
    let as_json = argv.iter().any(|a| a == "--json");
    let cfg = match Config::load(&state_dir.join("config.json")) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 1;
        }
    };
    let Ok(rt_tok) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 1;
    };
    rt_tok.block_on(async {
        let rt = NativeRuntime::new(cfg.clone(), state_dir.clone());
        let gw = cli_use::gateway_is_up(&cfg).await;
        let snaps = cli_use::collect_slot_snapshots(&cfg, &rt, gw).await;
        if do_probe {
            let qh = is_quiet_hours_now(&state_dir);
            let _ = run_one_micro_probe(&state_dir, &cfg, &snaps, if qh { 2 } else { 1 }, qh).await;
        }
        let rep = build_radar_report(&cfg, &snaps, &state_dir).await;
        if as_json {
            println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
        } else {
            println!(
                "challenger radar (profile={}, calibrated={}/{} arms, quiet_hours={})",
                rep.effective_profile,
                rep.calibrated_arms,
                rep.total_installed_arms,
                rep.quiet_hours_active
            );
            for sig in &rep.pain_signals {
                println!(
                    "  [{}] {} ({}): {}",
                    sig.kind, sig.role, sig.tier, sig.summary
                );
            }
            for rec in &rep.recommendations {
                println!("  recommend: {} -> {}", rec.name, rec.dry_run_command);
            }
        }
        0
    })
}

#[cfg(test)]
#[path = "auto_probe_tests.rs"]
mod tests;
