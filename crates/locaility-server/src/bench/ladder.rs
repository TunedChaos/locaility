// crates/locaility-server/src/bench/ladder.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Ascending smallest-to-largest verification ladder (`locaility bench challenge`).
//!
//! Evaluates installed feasible models in ascending active-compute and memory
//! order against tier-stratified deterministic cases, updates `model_scorecards`
//! (`is_seeded = true`), identifies the minimal-sufficient winner per role, and
//! optionally promotes winning smaller/faster challengers without quality loss.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::bandit_rightsize::{estimate_active_compute_gib, estimate_arm_memory_gib};
use crate::bench::calibrate::{
    pick_calibration_models, record_bench_cases_with_role, role_to_tier, UninstalledSuggestion,
};
use crate::bench::energy_window;
use crate::bench::promote::{promote_role, stats_note};
use crate::bench::report::aggregate;
use crate::bench::speed_safety;
use crate::bench::stream::{build_bench_case_headers, run_case_with_headers, CaseResult};
use crate::bench::suites::{load_suites, BenchCase};
use crate::cli_kit::take_opt_val;
use crate::cli_use;
use crate::config::Config;
use crate::finder::actions::{load_state_config, machine_state};
use crate::finder::challengers::{discover_challengers, ChallengerOpts};
use crate::runtime::NativeRuntime;
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::ScorecardKey;
use crate::selector::{infer_tier, SlotSnapshot, Tier};
use crate::state::build_backend_client;

const CHALLENGE_USAGE: &str =
    "locaility bench challenge: run ascending smallest-to-largest quick-bench tournament.

  locaility bench challenge [--role all|ROLE] [--cases N] [--quality-floor 0..1]
                            [--full] [--promote] [--now] [--dry-run] [--json]

Walks installed feasible models from smallest active footprint to largest per role,
records empirical pass/fail, tok/s, and Wh into `model_scorecards`, and identifies
the minimal-sufficient model clearing `--quality-floor` (default 0.90).";

const ALL_ROLES: [&str; 4] = ["triage", "writing", "code", "reasoning"];
const SPECIALTY_ROLES: [&str; 5] = [
    "openusd-3d",
    "gui-control",
    "vector-2d",
    "analytics",
    "accounting",
];
const DEFAULT_SECONDARY_BUDGET_GIB: f64 = 6.5;

#[derive(Debug, Clone)]
pub struct ChallengeOpts {
    pub role: String,
    pub max_cases: Option<usize>,
    pub full: bool,
    pub promote: bool,
    pub now: bool,
    pub dry_run: bool,
    pub json_out: bool,
    pub quality_floor: f64,
}

impl Default for ChallengeOpts {
    fn default() -> Self {
        Self {
            role: "all".to_string(),
            max_cases: Some(3),
            full: false,
            promote: false,
            now: false,
            dry_run: false,
            json_out: false,
            quality_floor: 0.90,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LadderRunEntry {
    pub model: String,
    pub model_tier: String,
    pub target_tier: String,
    pub active_compute_gib: f64,
    pub est_memory_gib: f64,
    pub cases_run: usize,
    pub cases_passed: usize,
    pub pass_rate: f64,
    pub tok_s: f64,
    pub measured_wh: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoleLadderReport {
    pub role: String,
    pub target_tier: String,
    pub ordered_models: Vec<String>,
    pub runs: Vec<LadderRunEntry>,
    pub minimal_sufficient_winner: Option<String>,
    pub incumbent: Option<String>,
    pub promoted: bool,
    pub uninstalled_challengers: Vec<UninstalledSuggestion>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChallengeReport {
    pub dry_run: bool,
    pub quality_floor: f64,
    pub roles: Vec<RoleLadderReport>,
}

pub fn parse_challenge_args(argv: &[String]) -> Result<ChallengeOpts, String> {
    let mut opts = ChallengeOpts::default();
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--role" => {
                let r = take_opt_val(argv, &mut i, inline, k)?;
                if r.trim().is_empty() {
                    return Err("--role requires a non-empty role name or 'all'".to_string());
                }
                opts.role = r.trim().to_ascii_lowercase();
            }
            "--cases" => {
                let s = take_opt_val(argv, &mut i, inline, k)?;
                let n: usize = s
                    .parse()
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or_else(|| format!("--cases must be >= 1, got '{s}'"))?;
                opts.max_cases = Some(n);
            }
            "--quality-floor" => {
                let s = take_opt_val(argv, &mut i, inline, k)?;
                let v: f64 = s
                    .parse()
                    .ok()
                    .filter(|f: &f64| f.is_finite() && (0.50..=1.0).contains(f))
                    .ok_or_else(|| {
                        format!("--quality-floor must be between 0.50 and 1.0, got '{s}'")
                    })?;
                opts.quality_floor = v;
            }
            "--full" => opts.full = true,
            "--promote" => opts.promote = true,
            "--now" => opts.now = true,
            "--dry-run" => opts.dry_run = true,
            "--json" => opts.json_out = true,
            other => return Err(format!("unknown challenge option '{other}'")),
        }
        i += 1;
    }
    Ok(opts)
}

fn smallest_secondary_budget(slots: &[SlotSnapshot]) -> f64 {
    let budgets: Vec<f64> = slots
        .iter()
        .map(|s| s.memory_gib)
        .filter(|b| b.is_finite() && *b > 0.5)
        .collect();
    if budgets.len() < 2 {
        return DEFAULT_SECONDARY_BUDGET_GIB;
    }
    let max_b = budgets.iter().copied().fold(0.0_f64, f64::max);
    let smaller: Vec<f64> = budgets.into_iter().filter(|&b| b < max_b).collect();
    if smaller.is_empty() {
        DEFAULT_SECONDARY_BUDGET_GIB
    } else {
        smaller.into_iter().fold(f64::INFINITY, f64::min)
    }
}

/// Order installed candidate models from smallest active/offloadable footprint to largest.
pub fn order_models_ascending(
    cfg: &Config,
    slots: &[SlotSnapshot],
    models: &[String],
) -> Vec<String> {
    let sec_budget = smallest_secondary_budget(slots);
    let mut rows: Vec<(u8, f64, f64, String)> = models
        .iter()
        .map(|name| {
            let spec = cfg.models.get(name).cloned().unwrap_or_default();
            let tier = infer_tier(name, &spec);
            let mem = estimate_arm_memory_gib(name, &spec, tier, None);
            let act = estimate_active_compute_gib(name, &spec, tier, mem);
            let offload_rank = u8::from(mem > sec_budget);
            (offload_rank, act, mem, name.clone())
        })
        .collect();
    rows.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.total_cmp(&b.1))
            .then_with(|| a.2.total_cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });
    rows.into_iter().map(|r| r.3).collect()
}

/// Select tier-matched verification cases, falling back cleanly to untagged or all cases.
pub fn select_cases_for_tier(
    cases: &[BenchCase],
    target_tier: Tier,
    max_cases: Option<usize>,
) -> Vec<BenchCase> {
    let limit = max_cases.unwrap_or(cases.len()).max(1);
    let mut out: Vec<BenchCase> = cases
        .iter()
        .filter(|c| c.tier == Some(target_tier))
        .cloned()
        .collect();
    if out.len() < limit {
        for c in cases.iter().filter(|c| c.tier.is_none()) {
            if out.len() >= limit {
                break;
            }
            out.push(c.clone());
        }
    }
    if out.len() < limit {
        for c in cases {
            if out.len() >= limit {
                break;
            }
            if !out.iter().any(|x| x.id == c.id) {
                out.push(c.clone());
            }
        }
    }
    out.truncate(limit);
    out
}

fn find_role_incumbent(cfg: &Config, role: &str) -> Option<String> {
    cfg.models
        .iter()
        .find(|(_, m)| m.roles.iter().any(|r| r.eq_ignore_ascii_case(role)))
        .map(|(n, _)| n.clone())
}

async fn role_uninstalled_challengers(role: &str, state_dir: &Path) -> Vec<UninstalledSuggestion> {
    let ch_opts = ChallengerOpts {
        role: Some(role.to_string()),
        source: "leaderboard".to_string(),
        node: None,
        limit: 4,
        max_gb: None,
        seed_priors: false,
    };
    let Ok(rep) = discover_challengers(&ch_opts, state_dir).await else {
        return Vec::new();
    };
    rep.roles
        .into_iter()
        .flat_map(|r| r.candidates)
        .filter(|c| c.fits_memory && c.fits_disk && !c.already_installed)
        .take(3)
        .map(|c| UninstalledSuggestion {
            name: c.name,
            source: c.source,
            hf_repo: c.hf_repo,
            download_gib: c.download_gib,
            est_memory_gib: c.est_memory_gib,
            requires_user_confirmation: true,
            dry_run_command: c.dry_run_command,
        })
        .collect()
}

pub async fn run_challenge_ladder(
    opts: &ChallengeOpts,
    state_dir: &Path,
    cfg: &Config,
) -> Result<ChallengeReport, String> {
    let suites = load_suites(state_dir, None)?;
    let roles: Vec<String> = match opts.role.as_str() {
        "all" => ALL_ROLES.iter().map(|s| (*s).to_string()).collect(),
        "specialties" => SPECIALTY_ROLES.iter().map(|s| (*s).to_string()).collect(),
        "all+specialties" => ALL_ROLES
            .iter()
            .chain(SPECIALTY_ROLES.iter())
            .map(|s| (*s).to_string())
            .collect(),
        _ => {
            let _ = suites.cases_for(&opts.role)?;
            vec![opts.role.clone()]
        }
    };
    let raw_cfg = load_state_config(state_dir);
    let ms = machine_state(&raw_cfg, state_dir, None);
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    let gw_up = cli_use::gateway_is_up(cfg).await;
    let snaps = cli_use::collect_slot_snapshots(cfg, &rt, gw_up).await;

    if !opts.dry_run {
        speed_safety::effective_window_check(state_dir, &cfg.bench.speed, opts.now)?;
        if !gw_up {
            return Err(format!(
                "gateway is not reachable at {}; start it with: llm-use up",
                cli_use::gateway_url(cfg)
            ));
        }
    }

    let gateway = cli_use::gateway_url(cfg);
    let client = build_backend_client();
    let admin_hdrs = cli_use::admin_headers(cfg);
    let hw_fp = local_hardware_fingerprint(cfg, &snaps);
    let mut role_reports = Vec::new();

    for role in roles {
        let target_tier = role_to_tier(&role);
        let all_installed: Vec<String> = cfg
            .models
            .iter()
            .filter(|(n, m)| {
                crate::bench::calibrate::model_eligible_for_bench_role(&role, n, m)
                    && (cfg.runtime == "static"
                        || m.url.is_some()
                        || crate::runtime::is_downloaded(m))
            })
            .map(|(n, _)| n.clone())
            .collect();
        let candidates = if all_installed.is_empty() {
            pick_calibration_models(cfg, &role, &[], 3, ms.memory_budget_gib).unwrap_or_default()
        } else {
            all_installed
        };
        let ordered = order_models_ascending(cfg, &snaps, &candidates);
        let incumbent = find_role_incumbent(cfg, &role);
        let uninstalled = role_uninstalled_challengers(&role, state_dir).await;

        if opts.dry_run {
            role_reports.push(RoleLadderReport {
                role,
                target_tier: target_tier.as_str().to_string(),
                ordered_models: ordered,
                runs: Vec::new(),
                minimal_sufficient_winner: None,
                incumbent,
                promoted: false,
                uninstalled_challengers: uninstalled,
            });
            continue;
        }

        let role_cases = suites.cases_for(&role)?;
        let cases = select_cases_for_tier(role_cases, target_tier, opts.max_cases);
        let mut runs: Vec<LadderRunEntry> = Vec::new();

        for model in &ordered {
            let spec = cfg.models.get(model).cloned().unwrap_or_default();
            let m_tier = infer_tier(model, &spec);
            let est_mem = estimate_arm_memory_gib(model, &spec, m_tier, None);
            let act_gib = estimate_active_compute_gib(model, &spec, m_tier, est_mem);
            let target_node = energy_window::resolve_target_node(cfg, model);
            let (tare, rate) =
                energy_window::measure_http_idle_tare(&gateway, &admin_hdrs, &target_node, 2).await;
            let pwin = energy_window::HttpPowerWindow::start(
                &gateway,
                &admin_hdrs,
                &target_node,
                tare,
                rate,
            )
            .await;

            let case_hdrs =
                build_bench_case_headers(&admin_hdrs, None, None, Some(target_node.as_str()));
            let mut case_results: Vec<CaseResult> = Vec::with_capacity(cases.len());
            for case in &cases {
                case_results
                    .push(run_case_with_headers(&client, &gateway, &case_hdrs, model, case).await);
            }
            let stats = aggregate(&case_results);
            let energy = pwin
                .finish(stats.total_tokens)
                .await
                .and_then(|e| serde_json::to_value(e).ok());
            let measured_wh = energy
                .as_ref()
                .and_then(|e| {
                    e.get("net_wh")
                        .and_then(serde_json::Value::as_f64)
                        .or_else(|| e.get("total_wh").and_then(serde_json::Value::as_f64))
                })
                .filter(|v| v.is_finite() && *v >= 0.0);

            let key = ScorecardKey::new(&target_node, &hw_fp, model, target_tier);
            record_bench_cases_with_role(
                state_dir,
                cfg,
                &key,
                Some(&role),
                &case_results,
                energy.as_ref(),
            );

            runs.push(LadderRunEntry {
                model: model.clone(),
                model_tier: m_tier.as_str().to_string(),
                target_tier: target_tier.as_str().to_string(),
                active_compute_gib: (act_gib * 100.0).round() / 100.0,
                est_memory_gib: (est_mem * 100.0).round() / 100.0,
                cases_run: stats.total,
                cases_passed: stats.passed,
                pass_rate: (stats.pass_rate * 10000.0).round() / 10000.0,
                tok_s: (stats.tok_s * 10.0).round() / 10.0,
                measured_wh,
            });

            if !opts.full && target_tier < Tier::Large && stats.pass_rate >= 1.0 {
                break;
            }
        }

        let winner_entry = runs
            .iter()
            .find(|r| r.pass_rate >= opts.quality_floor)
            .or_else(|| {
                runs.iter().max_by(|a, b| {
                    a.pass_rate
                        .total_cmp(&b.pass_rate)
                        .then_with(|| b.active_compute_gib.total_cmp(&a.active_compute_gib))
                })
            })
            .cloned();
        let minimal_sufficient_winner = winner_entry.as_ref().map(|w| w.model.clone());
        let mut promoted = false;
        if opts.promote {
            if let (Some(ref inc), Some(ref win)) = (&incumbent, &winner_entry) {
                let inc_run = runs.iter().find(|r| &r.model == inc);
                let inc_pass = inc_run.map_or(opts.quality_floor, |r| r.pass_rate);
                let inc_tok = inc_run.map_or(0.0, |r| r.tok_s);
                if &win.model != inc
                    && win.pass_rate >= opts.quality_floor
                    && win.pass_rate + 0.02 >= inc_pass
                {
                    let note = stats_note(inc_pass, win.pass_rate, inc_tok, win.tok_s);
                    if promote_role(state_dir, &role, inc, &win.model, &note).is_ok() {
                        promoted = true;
                    }
                }
            }
        }

        role_reports.push(RoleLadderReport {
            role,
            target_tier: target_tier.as_str().to_string(),
            ordered_models: ordered,
            runs,
            minimal_sufficient_winner,
            incumbent,
            promoted,
            uninstalled_challengers: uninstalled,
        });
    }

    Ok(ChallengeReport {
        dry_run: opts.dry_run,
        quality_floor: opts.quality_floor,
        roles: role_reports,
    })
}

pub fn cmd_bench_challenge(argv: &[String], state_dir: PathBuf) -> i32 {
    if argv
        .iter()
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{CHALLENGE_USAGE}");
        return 0;
    }
    let opts = match parse_challenge_args(argv) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("locaility: {e}\n\n{CHALLENGE_USAGE}");
            return 2;
        }
    };
    let cfg_path = state_dir.join("config.json");
    let cfg = match Config::load(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("locaility: cannot load {}: {e}", cfg_path.display());
            return 1;
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility: runtime error: {e}");
            return 1;
        }
    };
    match rt.block_on(run_challenge_ladder(&opts, &state_dir, &cfg)) {
        Ok(rep) => {
            if opts.json_out {
                println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
            } else {
                for r in &rep.roles {
                    println!(
                        "== {} (tier={}, floor={:.0}%): ladder [{}]",
                        r.role,
                        r.target_tier,
                        rep.quality_floor * 100.0,
                        r.ordered_models.join(" -> ")
                    );
                    for run in &r.runs {
                        println!(
                            "   - {:<16} tier={:<6} act={:>4.1}G  pass={:.0}% ({}/{})  {:.1} tok/s",
                            run.model,
                            run.model_tier,
                            run.active_compute_gib,
                            run.pass_rate * 100.0,
                            run.cases_passed,
                            run.cases_run,
                            run.tok_s
                        );
                    }
                    if let Some(ref w) = r.minimal_sufficient_winner {
                        println!(
                            "   winner: {}{}",
                            w,
                            if r.promoted { " [PROMOTED]" } else { "" }
                        );
                    }
                }
            }
            0
        }
        Err(e) => {
            eprintln!("locaility: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ModelSpec;

    #[test]
    fn ascending_order_puts_offloadable_and_moe_ahead_of_heavy_dense() {
        let mut cfg = Config::default();
        cfg.models.insert(
            "qwen3-0.6b".into(),
            ModelSpec {
                memory_gib: 2.6,
                params_b: Some(0.6),
                ..ModelSpec::default()
            },
        );
        cfg.models.insert(
            "coder-7b".into(),
            ModelSpec {
                memory_gib: 5.8,
                params_b: Some(7.0),
                ..ModelSpec::default()
            },
        );
        cfg.models.insert(
            "qwen4-moe".into(),
            ModelSpec {
                source: Some("unsloth/Qwen4-35B-A3B-GGUF".into()),
                memory_gib: 19.5,
                ..ModelSpec::default()
            },
        );
        cfg.models.insert(
            "dense-32b".into(),
            ModelSpec {
                memory_gib: 20.0,
                params_b: Some(32.0),
                ..ModelSpec::default()
            },
        );
        let slots = vec![
            SlotSnapshot {
                name: "slot1".into(),
                memory_gib: 20.4,
                ..SlotSnapshot::default()
            },
            SlotSnapshot {
                name: "worker-gpu".into(),
                node: "worker-3900x".into(),
                memory_gib: 6.0,
                ..SlotSnapshot::default()
            },
        ];
        let ordered = order_models_ascending(
            &cfg,
            &slots,
            &[
                "dense-32b".into(),
                "qwen4-moe".into(),
                "coder-7b".into(),
                "qwen3-0.6b".into(),
            ],
        );
        assert_eq!(
            ordered,
            vec!["qwen3-0.6b", "coder-7b", "qwen4-moe", "dense-32b"]
        );
    }

    #[test]
    fn parse_challenge_args_accepts_flags() {
        let opts = parse_challenge_args(&[
            "--role".into(),
            "code".into(),
            "--cases=2".into(),
            "--quality-floor".into(),
            "0.95".into(),
            "--promote".into(),
            "--dry-run".into(),
        ])
        .unwrap();
        assert_eq!(opts.role, "code");
        assert_eq!(opts.max_cases, Some(2));
        assert!((opts.quality_floor - 0.95).abs() < 1e-6);
        assert!(opts.promote);
        assert!(opts.dry_run);
    }

    #[tokio::test]
    async fn challenge_dry_run_filters_dedicated_media_runtimes_by_role_modality() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-ladder-media-filter");
        let cfg_val = serde_json::json!({
            "runtime": "static",
            "default_model": "qwen3-4b",
            "slots": [{"name": "gpu0", "memory_gib": 24.0}],
            "models": {
                "qwen3-4b": {"memory_gib": 3.5, "capabilities": ["code"]},
                "piper-lessac": {
                    "runtime": "piper",
                    "memory_gib": 0.5,
                    "modalities": ["audio_out"],
                    "facets": ["audio/speech/tts"]
                },
                "whisper-turbo": {
                    "runtime": "whispercpp",
                    "memory_gib": 1.5,
                    "modalities": ["audio_in"],
                    "facets": ["audio/stt"]
                },
                "sd15-q4": {
                    "runtime": "sdcpp",
                    "memory_gib": 3.5,
                    "modalities": ["image_out"],
                    "facets": ["creative/image_gen"]
                }
            }
        });
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&cfg_val).unwrap(),
        )
        .unwrap();
        let cfg = Config::from_value(&cfg_val).unwrap();

        let code_opts =
            parse_challenge_args(&["--role".into(), "code".into(), "--dry-run".into()]).unwrap();
        let code_rep = run_challenge_ladder(&code_opts, &dir, &cfg).await.unwrap();
        assert_eq!(
            code_rep.roles[0].ordered_models,
            vec!["qwen3-4b".to_string()],
            "chat role ladder must exclude piper/whispercpp/sdcpp dedicated media runtimes"
        );

        let tts_opts =
            parse_challenge_args(&["--role".into(), "audio-tts".into(), "--dry-run".into()])
                .unwrap();
        let tts_rep = run_challenge_ladder(&tts_opts, &dir, &cfg).await.unwrap();
        assert_eq!(
            tts_rep.roles[0].ordered_models,
            vec!["piper-lessac".to_string()],
            "audio-tts ladder must include only audio_out piper runtime models"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
