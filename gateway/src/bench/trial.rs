// gateway/src/bench/trial.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Weekly and on-demand Pareto challenger model trial runner (`locaility bench trial`):
//! selects worthy uninstalled candidates within VRAM/RAM and free-disk reserves,
//! runs load + 1-turn health smoke and 2-3 deterministic micro-benchmark cases
//! when approved (`--apply --yes` or `preferences.auto_trial = "all"`), and
//! auto-cleans losing trial weights.

#[cfg(test)]
#[path = "trial_tests.rs"]
mod tests;

use std::cmp::Ordering;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::bench::calibrate::{record_bench_cases_with_role, role_to_tier};
use crate::bench::ladder::select_cases_for_tier;
use crate::bench::promote::{promote_role, stats_note};
use crate::bench::stream::{run_case, CaseResult};
use crate::bench::suites::load_suites;
use crate::bench::verify::challenger_wins;
use crate::cli_kit::take_opt_val;
use crate::cli_use;
use crate::config::Config;
use crate::finder::actions::{
    load_state_config, notify_gateway, repo_slug, save_config_with_backup, sync_harness_msg,
};
use crate::finder::challengers::pareto::ChallengerKind;
use crate::finder::challengers::{
    discover_challengers, ChallengerCandidate, ChallengerOpts, IncumbentSummary,
};
use crate::finder::get::{execute_get, GetRequest};
use crate::runtime::{self, NativeRuntime};
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::ScorecardKey;
use crate::state::build_backend_client;

const TRIAL_USAGE: &str = "usage: locaility bench trial [options]

Options:
  --role ROLE            restrict to one role (code | triage | writing | reasoning)
  --repo HF_REPO         target a specific Hugging Face GGUF repository
  --cases N              micro-benchmark cases per trial (1..=3, default: 2)
  --apply                download, load-smoke, and micro-benchmark the top candidate
  --yes                  confirm download without interactive prompt
  --now                  run immediately even if another model slot is busy
  --promote              promote a winning challenger onto the target role
  --keep-loser           retain weights and config entry even if the challenger loses
  --accept-license       acknowledge restricted/non-commercial upstream model terms
  --json                 emit structured JSON output";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelTrialOutcome {
    pub candidate_name: String,
    pub hf_repo: String,
    pub role: String,
    pub download_gib: f64,
    pub est_memory_gib: f64,
    pub dry_run: bool,
    pub downloaded: bool,
    pub load_smoke_ok: bool,
    pub cases_run: usize,
    pub cases_passed: usize,
    pub challenger_pass_rate: f64,
    pub challenger_tok_s: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incumbent_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incumbent_pass_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incumbent_tok_s: Option<f64>,
    pub won: bool,
    pub promoted: bool,
    pub cleaned_up_loser: bool,
    pub summary: String,
}

fn kind_priority(c: &ChallengerCandidate) -> u8 {
    match c.challenger_kind {
        Some(ChallengerKind::TierGapFill) => 0,
        Some(ChallengerKind::EfficiencyPareto) => 1,
        Some(ChallengerKind::QualityUpgrade) => 2,
        _ if c.beats_incumbent_claim => 2,
        _ => 3,
    }
}

pub fn select_worthy_challengers(candidates: Vec<ChallengerCandidate>) -> Vec<ChallengerCandidate> {
    let mut worthy: Vec<ChallengerCandidate> = candidates
        .into_iter()
        .filter(|c| {
            !c.already_installed
                && c.fits_memory
                && c.fits_disk
                && c.hf_repo.as_deref().is_some_and(|r| !r.trim().is_empty())
                && (c.beats_incumbent_claim
                    || matches!(
                        c.challenger_kind,
                        Some(
                            ChallengerKind::TierGapFill
                                | ChallengerKind::EfficiencyPareto
                                | ChallengerKind::QualityUpgrade
                        )
                    ))
        })
        .collect();

    worthy.sort_by(|a, b| {
        kind_priority(a)
            .cmp(&kind_priority(b))
            .then_with(|| {
                b.external_score
                    .partial_cmp(&a.external_score)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| {
                a.est_memory_gib
                    .partial_cmp(&b.est_memory_gib)
                    .unwrap_or(Ordering::Equal)
            })
    });

    let mut seen_repos = Vec::new();
    worthy.retain(|c| {
        let key = c
            .hf_repo
            .as_deref()
            .unwrap_or(c.id.as_str())
            .to_ascii_lowercase();
        if seen_repos.contains(&key) {
            false
        } else {
            seen_repos.push(key);
            true
        }
    });
    worthy
}

pub fn evaluate_trial_verdict(
    load_smoke_ok: bool,
    c_pass_rate: f64,
    c_tok_s: f64,
    incumbent_stats: Option<(f64, f64)>,
) -> bool {
    if !load_smoke_ok {
        return false;
    }
    match incumbent_stats {
        Some((inc_pass, inc_tok_s)) => challenger_wins(inc_pass, c_pass_rate, inc_tok_s, c_tok_s),
        None => c_pass_rate >= 0.66,
    }
}

fn role_to_capability(role: &str) -> &'static str {
    match role {
        "code" | "coding" => "coding",
        "reasoning" => "reasoning",
        "writing" => "writing",
        "triage" => "triage",
        _ => "general",
    }
}

fn confirm_cli(prompt: &str) -> bool {
    if !std::io::stdin().is_terminal() {
        return false;
    }
    print!("{prompt} [y/N]: ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

pub fn discover_worthy_challengers_cached(state_dir: &Path) -> Vec<ChallengerCandidate> {
    let sd = state_dir.to_path_buf();
    let source = if cfg!(test) {
        "leaderboard".to_string()
    } else {
        "leaderboard,hf".to_string()
    };
    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let opts = ChallengerOpts {
            role: None,
            source,
            node: None,
            limit: 5,
            max_gb: None,
            seed_priors: false,
        };
        let rep = rt.block_on(discover_challengers(&opts, &sd)).ok()?;
        let flat: Vec<ChallengerCandidate> =
            rep.roles.into_iter().flat_map(|r| r.candidates).collect();
        Some(select_worthy_challengers(flat))
    });
    handle.join().ok().flatten().unwrap_or_default()
}

pub fn run_auto_trial_once_if_idle(
    state_dir: &Path,
    cand: &ChallengerCandidate,
) -> Option<ModelTrialOutcome> {
    let sd = state_dir.to_path_buf();
    let cand_clone = cand.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        rt.block_on(execute_single_trial(
            &sd,
            &cand_clone,
            &[],
            2,
            false,
            false,
            false,
            false,
        ))
        .ok()
    })
    .join()
    .ok()
    .flatten()
}

async fn run_one_turn_load_smoke(gateway: &str, model_name: &str) -> Result<(), String> {
    let url = format!("{}/v1/chat/completions", gateway.trim_end_matches('/'));
    let body = json!({
        "model": model_name,
        "messages": [{"role": "user", "content": "Reply with the single word READY."}],
        "max_tokens": 16,
        "temperature": 0.0,
        "stream": false
    });
    let (status, payload) = crate::http_client::http_json("POST", &url, &[], Some(&body), 180.0)
        .await
        .map_err(|e| format!("load smoke HTTP error: {e}"))?;
    if !(200..300).contains(&status) {
        let detail = payload
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("non-200 status");
        return Err(format!("load smoke failed (HTTP {status}): {detail}"));
    }
    let content = payload
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("");
    let reasoning = payload
        .pointer("/choices/0/message/reasoning_content")
        .and_then(Value::as_str)
        .unwrap_or("");
    if content.trim().is_empty() && reasoning.trim().is_empty() {
        return Err("load smoke returned empty completion".to_string());
    }
    Ok(())
}

async fn unload_trial_model(cfg: &Config, model_name: &str) {
    let url = format!(
        "{}/admin/unload",
        cli_use::gateway_url(cfg).trim_end_matches('/')
    );
    let headers = cli_use::admin_headers(cfg);
    let body = json!({"model": model_name});
    let _ = crate::http_client::http_json("POST", &url, &headers, Some(&body), 15.0).await;
}

async fn cleanup_losing_trial_model(state_dir: &Path, model_name: &str, hf_repo: &str) -> bool {
    let mut cfg = load_state_config(state_dir);
    let Some(models) = cfg.get_mut("models").and_then(Value::as_object_mut) else {
        return false;
    };
    let is_llm_find = models
        .get(model_name)
        .and_then(|e| e.get("added_by"))
        .and_then(Value::as_str)
        == Some("llm-find");
    if !is_llm_find {
        return false;
    }
    models.remove(model_name);

    let repo_prefix = format!("{hf_repo}:");
    let still_referenced = models.values().any(|entry| {
        entry
            .get("source")
            .and_then(Value::as_str)
            .is_some_and(|s| s == hf_repo || s.starts_with(&repo_prefix))
    });

    if save_config_with_backup(state_dir, &cfg).is_err() {
        return false;
    }
    let _ = sync_harness_msg(state_dir);
    if !still_referenced && !hf_repo.is_empty() {
        let hub_dir = runtime::hf_hub_dir().join(repo_slug(hf_repo));
        if hub_dir.is_dir() {
            let _ = std::fs::remove_dir_all(&hub_dir);
        }
    }
    notify_gateway(state_dir).await;
    true
}

fn best_incumbent_for_role(
    incumbents: &[IncumbentSummary],
) -> Option<(String, Option<(f64, f64)>)> {
    let best = incumbents.iter().max_by(|a, b| {
        a.bench_pass_rate
            .unwrap_or(-1.0)
            .partial_cmp(&b.bench_pass_rate.unwrap_or(-1.0))
            .unwrap_or(Ordering::Equal)
            .then_with(|| {
                a.external_score
                    .unwrap_or(0.0)
                    .partial_cmp(&b.external_score.unwrap_or(0.0))
                    .unwrap_or(Ordering::Equal)
            })
    })?;
    let stats = match (best.bench_pass_rate, best.bench_tok_s) {
        (Some(p), Some(t)) if best.bench_runs > 0 => Some((p, t)),
        _ => None,
    };
    Some((best.name.clone(), stats))
}

#[allow(clippy::too_many_arguments)]
async fn execute_single_trial(
    state_dir: &Path,
    cand: &ChallengerCandidate,
    incumbents: &[IncumbentSummary],
    cases_budget: usize,
    force_now: bool,
    promote: bool,
    keep_loser: bool,
    accept_license: bool,
) -> Result<ModelTrialOutcome, String> {
    let hf_repo = cand
        .hf_repo
        .clone()
        .ok_or_else(|| format!("candidate '{}' has no Hugging Face GGUF repo", cand.name))?;
    let cfg_before = Config::load(&state_dir.join("config.json")).map_err(|e| e.to_string())?;
    if !cli_use::gateway_is_up(&cfg_before).await {
        return Err("gateway is not running; start it first before running --apply trial".into());
    }
    let rt_before = NativeRuntime::new(cfg_before.clone(), state_dir.to_path_buf());
    let snaps_before = cli_use::collect_slot_snapshots(&cfg_before, &rt_before, true).await;
    if !force_now && snaps_before.iter().any(|s| s.in_flight > 0) {
        return Err("gateway has active in-flight inference; pass --now or wait for idle".into());
    }

    let get_req = GetRequest {
        repo: hf_repo.clone(),
        capability: role_to_capability(&cand.role).to_string(),
        quant: cand.quant.clone(),
        download: true,
        now: true,
        yes: true,
        accept_license,
        ..GetRequest::default()
    };
    let get_out = execute_get(&get_req, state_dir)
        .await
        .map_err(|e| format!("download failed: {}", e.msg))?;
    if !get_out.downloaded || !get_out.registered {
        let reason = get_out
            .blocked
            .first()
            .map(|b| b.message.clone())
            .unwrap_or_else(|| "candidate download was blocked by policy".to_string());
        return Err(reason);
    }

    let model_name = get_out.name.clone();
    let cfg = Config::load(&state_dir.join("config.json")).map_err(|e| e.to_string())?;
    let gateway = cli_use::gateway_url(&cfg);
    let client = build_backend_client();

    let smoke_res = run_one_turn_load_smoke(&gateway, &model_name).await;
    let load_smoke_ok = smoke_res.is_ok();

    let mut results: Vec<CaseResult> = Vec::new();
    let target_tier = cand.target_tier.unwrap_or_else(|| role_to_tier(&cand.role));
    if load_smoke_ok {
        let suites = load_suites(state_dir, None)?;
        let role_cases = suites.cases_for(&cand.role)?;
        let cases = select_cases_for_tier(role_cases, target_tier, Some(cases_budget.clamp(1, 3)));
        for case in &cases {
            results.push(run_case(&client, &gateway, &model_name, case).await);
        }
        if !results.is_empty() {
            let hw_fp = local_hardware_fingerprint(&cfg, &snaps_before);
            let node = crate::bench::energy_window::resolve_target_node(&cfg, &model_name);
            let key = ScorecardKey::new(&node, &hw_fp, &model_name, target_tier);
            record_bench_cases_with_role(state_dir, &cfg, &key, Some(&cand.role), &results, None);
        }
    }

    unload_trial_model(&cfg, &model_name).await;

    let cases_run = results.len();
    let cases_passed = results.iter().filter(|r| r.passed).count();
    let c_pass_rate = if cases_run == 0 {
        0.0
    } else {
        (cases_passed as f64) / (cases_run as f64)
    };
    let c_tok_s = if cases_run == 0 {
        0.0
    } else {
        results.iter().map(|r| r.tok_s).sum::<f64>() / (cases_run as f64)
    };

    let inc_info = best_incumbent_for_role(incumbents);
    let inc_name = inc_info.as_ref().map(|(n, _)| n.clone());
    let inc_stats = inc_info.and_then(|(_, st)| st);
    let won = evaluate_trial_verdict(load_smoke_ok, c_pass_rate, c_tok_s, inc_stats);

    let mut promoted = false;
    let mut cleaned_up_loser = false;
    if won && promote {
        if let Some(ref inc) = inc_name {
            let (i_pass, i_tok_s) = inc_stats.unwrap_or((0.0, 0.0));
            let note = stats_note(i_pass, c_pass_rate, i_tok_s, c_tok_s);
            if promote_role(state_dir, &cand.role, inc, &model_name, &note).is_ok() {
                notify_gateway(state_dir).await;
                promoted = true;
            }
        }
    } else if !won && !keep_loser {
        cleaned_up_loser = cleanup_losing_trial_model(state_dir, &model_name, &hf_repo).await;
    }

    let summary = if let Err(ref smoke_err) = smoke_res {
        format!(
            "trial FAILED load smoke for '{model_name}': {smoke_err} (cleaned_up={cleaned_up_loser})"
        )
    } else if won {
        format!(
            "trial WON: '{model_name}' passed {cases_passed}/{cases_run} ({:.0}%, {:.1} tok/s, promoted={promoted})",
            c_pass_rate * 100.0,
            c_tok_s
        )
    } else {
        format!(
            "trial LOST: '{model_name}' passed {cases_passed}/{cases_run} ({:.0}%, {:.1} tok/s, cleaned_up={cleaned_up_loser})",
            c_pass_rate * 100.0,
            c_tok_s
        )
    };

    Ok(ModelTrialOutcome {
        candidate_name: model_name,
        hf_repo,
        role: cand.role.clone(),
        download_gib: cand.download_gib,
        est_memory_gib: cand.est_memory_gib,
        dry_run: false,
        downloaded: true,
        load_smoke_ok,
        cases_run,
        cases_passed,
        challenger_pass_rate: c_pass_rate,
        challenger_tok_s: (c_tok_s * 10.0).round() / 10.0,
        incumbent_name: inc_name,
        incumbent_pass_rate: inc_stats.map(|(p, _)| p),
        incumbent_tok_s: inc_stats.map(|(_, t)| t),
        won,
        promoted,
        cleaned_up_loser,
        summary,
    })
}

pub fn cmd_bench_trial(argv: &[String], state_dir: PathBuf) -> i32 {
    let mut role: Option<String> = None;
    let mut repo_filter: Option<String> = None;
    let mut cases_budget: usize = 2;
    let mut apply = false;
    let mut yes = false;
    let mut force_now = false;
    let mut promote = false;
    let mut keep_loser = false;
    let mut accept_license = false;
    let mut as_json = false;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "-h" | "--help" | "help" => {
                println!("{TRIAL_USAGE}");
                return 0;
            }
            "--role" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => role = Some(v),
                Err(e) => {
                    eprintln!("locaility bench trial: {e}");
                    return 2;
                }
            },
            "--repo" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => repo_filter = Some(v),
                Err(e) => {
                    eprintln!("locaility bench trial: {e}");
                    return 2;
                }
            },
            "--cases" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => match v.parse::<usize>() {
                    Ok(n) if (1..=3).contains(&n) => cases_budget = n,
                    _ => {
                        eprintln!("locaility bench trial: --cases expects 1..=3");
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility bench trial: {e}");
                    return 2;
                }
            },
            "--apply" => apply = true,
            "--yes" => yes = true,
            "--now" => force_now = true,
            "--promote" => promote = true,
            "--keep-loser" => keep_loser = true,
            "--accept-license" => accept_license = true,
            "--json" => as_json = true,
            other => {
                eprintln!("locaility bench trial: unknown option '{other}'\n{TRIAL_USAGE}");
                return 2;
            }
        }
        i += 1;
    }

    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 1;
    };

    rt.block_on(async {
        let c_opts = ChallengerOpts {
            role: role.clone(),
            source: "all".to_string(),
            node: None,
            limit: 6,
            max_gb: None,
            seed_priors: false,
        };
        let rep = match discover_challengers(&c_opts, &state_dir).await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("locaility bench trial: {}", e.msg);
                return e.code;
            }
        };
        let mut flat = Vec::new();
        for r in &rep.roles {
            for c in &r.candidates {
                if repo_filter.as_deref().is_none_or(|rf| {
                    c.hf_repo
                        .as_deref()
                        .is_some_and(|hr| hr.eq_ignore_ascii_case(rf))
                        || c.id.eq_ignore_ascii_case(rf)
                }) {
                    flat.push(c.clone());
                }
            }
        }
        let worthy = select_worthy_challengers(flat);

        if !apply {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "dry_run": true,
                        "target_node": rep.target_node,
                        "memory_budget_gib": rep.memory_budget_gib,
                        "usable_disk_gib": rep.usable_disk_gib,
                        "worthy_candidates": worthy,
                    }))
                    .unwrap_or_default()
                );
            } else if worthy.is_empty() {
                println!(
                    "bench trial (dry run): 0 uninstalled Pareto challengers fit current slot VRAM/RAM ({:.1} GiB) and disk ({:.1} GiB) budgets",
                    rep.memory_budget_gib, rep.usable_disk_gib
                );
            } else {
                println!(
                    "== Worthy Pareto Challenger Trials (dry run, {} candidate(s))",
                    worthy.len()
                );
                for c in &worthy {
                    let repo = c.hf_repo.as_deref().unwrap_or("-");
                    let kind = c.challenger_kind.map_or("pareto", |k| k.as_str());
                    println!(
                        "  {:<24} [{kind}] role={} dl={:.1}G mem={:.1}G score={:.1}\n    run: locaility bench trial --role {} --repo {repo} --apply --yes",
                        c.name, c.role, c.download_gib, c.est_memory_gib, c.external_score, c.role
                    );
                }
            }
            return 0;
        }

        let Some(top) = worthy.first() else {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "dry_run": false,
                        "worthy_candidates": [],
                        "summary": "no fitting Pareto challenger found to trial",
                    }))
                    .unwrap_or_default()
                );
            } else {
                println!("bench trial: no fitting Pareto challenger found to trial");
            }
            return 0;
        };

        if !yes {
            let repo = top.hf_repo.as_deref().unwrap_or(&top.id);
            let prompt = format!(
                "Download and trial '{}' ({repo}, {:.1} GiB download, {:.1} GiB RAM/VRAM) on role '{}'?",
                top.name, top.download_gib, top.est_memory_gib, top.role
            );
            if !confirm_cli(&prompt) {
                eprintln!("locaility bench trial: declined; pass --yes to approve headlessly");
                return 2;
            }
        }

        let role_incumbents: Vec<IncumbentSummary> = rep
            .roles
            .iter()
            .find(|r| r.role == top.role)
            .map(|r| r.incumbents.clone())
            .unwrap_or_default();

        match execute_single_trial(
            &state_dir,
            top,
            &role_incumbents,
            cases_budget,
            force_now,
            promote,
            keep_loser,
            accept_license,
        )
        .await
        {
            Ok(outcome) => {
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&outcome).unwrap_or_default()
                    );
                } else {
                    println!("{}", outcome.summary);
                }
                0
            }
            Err(e) => {
                eprintln!("locaility bench trial: {e}");
                1
            }
        }
    })
}
