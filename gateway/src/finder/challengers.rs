// gateway/src/finder/challengers.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! External challenger model discovery (`llm-find challengers`, issue #38).
//!
//! Compares external model candidates (Hugging Face, Ollama, public benchmark
//! leaderboards, or a custom feed) against installed incumbents and local
//! `locaility.db` benchmark history while checking slot memory and disk
//! budgets. Nothing is downloaded or promoted automatically.

#[path = "challengers_sources.rs"]
mod sources;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use self::sources::{
    builtin_leaderboard_entries, collect_hf_entries, collect_ollama_entries,
    collect_openrouter_entries, compare_candidates, load_json_entries, resolve_target_env,
    seed_installed_weak_priors, split_sources, RawEntry,
};
use crate::bench::speed_store::{
    latest_by_model as latest_speed_runs, open as open_speed_store, SpeedBenchRow,
};
use crate::bench::store::{open as open_bench_store, recent_runs};
use crate::cli_kit::take_opt_val;
use crate::finder::actions::{derive_name, load_state_config};
use crate::finder::estimate::SlotBudget;
use crate::finder::hf::model_caps;
use crate::finder::{fmt_gib, FindError};

const DEFAULT_ROLES: [&str; 4] = ["code", "triage", "writing", "reasoning"];

const APPROVAL_NOTICE: &str = "Nothing is downloaded or promoted automatically. Before any download, \
present the target node, download size, estimated memory vs slot budget, and free disk space to the user \
and obtain explicit approval. Promote a challenger only after it wins `locaility bench` on this hardware.";

#[derive(Debug, Clone)]
pub struct ChallengerOpts {
    pub role: Option<String>,
    pub source: String,
    pub node: Option<String>,
    pub limit: usize,
    pub max_gb: Option<f64>,
    pub seed_priors: bool,
}

impl Default for ChallengerOpts {
    fn default() -> Self {
        Self {
            role: None,
            source: "all".to_string(),
            node: None,
            limit: 5,
            max_gb: None,
            seed_priors: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncumbentSummary {
    pub name: String,
    pub source: String,
    pub memory_gib: Option<f64>,
    pub size_gib: Option<f64>,
    pub params_b: Option<f64>,
    pub bench_pass_rate: Option<f64>,
    pub bench_tok_s: Option<f64>,
    pub bench_runs: usize,
    pub external_score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_served_tok_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_raw_tok_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_measured_at: Option<String>,
    #[serde(default)]
    pub speed_source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChallengerCandidate {
    pub id: String,
    pub name: String,
    pub source: String,
    pub role: String,
    pub hf_repo: Option<String>,
    pub quant: Option<String>,
    pub params_b: Option<f64>,
    pub download_gib: f64,
    pub est_memory_gib: f64,
    pub fits_memory: bool,
    pub fits_disk: bool,
    pub fits_slot: Option<String>,
    pub external_score: f64,
    pub benchmark_label: String,
    pub summary: String,
    pub beats_incumbent_claim: bool,
    pub score_delta: Option<f64>,
    pub already_installed: bool,
    pub dry_run_command: String,
    pub bench_command: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleChallengerReport {
    pub role: String,
    pub incumbents: Vec<IncumbentSummary>,
    pub candidates: Vec<ChallengerCandidate>,
    pub best_local_bench: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChallengerReport {
    pub target_node: String,
    pub sources: Vec<String>,
    pub memory_budget_gib: f64,
    pub free_disk_gib: f64,
    pub usable_disk_gib: f64,
    pub roles: Vec<RoleChallengerReport>,
    pub source_errors: Vec<String>,
    pub approval_notice: String,
}

fn target_roles(opts: &ChallengerOpts, models: &[(String, Value)]) -> Vec<String> {
    if let Some(ref role) = opts.role {
        return vec![role.trim().to_ascii_lowercase()];
    }
    let mut covered = BTreeSet::new();
    for (_, m) in models {
        for cap in model_caps(m) {
            if DEFAULT_ROLES.contains(&cap.as_str()) {
                covered.insert(cap);
            }
        }
    }
    if covered.is_empty() {
        DEFAULT_ROLES.iter().map(|r| (*r).to_string()).collect()
    } else {
        DEFAULT_ROLES
            .iter()
            .filter(|r| covered.contains(**r))
            .map(|r| (*r).to_string())
            .collect()
    }
}

fn load_bench_history(state_dir: &Path) -> Vec<Value> {
    if !state_dir.join("locaility.db").is_file() {
        return Vec::new();
    }
    let Ok(conn) = open_bench_store(state_dir) else {
        return Vec::new();
    };
    recent_runs(&conn, Some(500)).unwrap_or_default()
}

fn load_speed_history(state_dir: &Path) -> Vec<SpeedBenchRow> {
    if !state_dir.join("locaility.db").is_file() {
        return Vec::new();
    }
    let Ok(conn) = open_speed_store(state_dir) else {
        return Vec::new();
    };
    latest_speed_runs(&conn, None).unwrap_or_default()
}

fn model_speed_summary(
    rows: &[SpeedBenchRow],
    model: &str,
) -> (Option<f64>, Option<f64>, Option<String>, String) {
    let mut served: Option<f64> = None;
    let mut raw: Option<f64> = None;
    let mut ts: Option<String> = None;
    for r in rows {
        if r.model != model {
            continue;
        }
        if r.mode == "served" {
            served = r.tg_tok_s;
            ts = Some(r.measured_at.clone());
        } else if r.mode == "raw" {
            raw = r.tg_tok_s;
            if ts.is_none() {
                ts = Some(r.measured_at.clone());
            }
        }
    }
    let source = if served.is_some() || raw.is_some() {
        "measured".to_string()
    } else {
        "none".to_string()
    };
    (served, raw, ts, source)
}

fn model_bench_stats(
    history: &[Value],
    model: &str,
    role: &str,
) -> (Option<f64>, Option<f64>, usize) {
    let mut best_pass: Option<f64> = None;
    let mut best_tok: Option<f64> = None;
    let mut runs = 0usize;
    for row in history {
        if row.get("role").and_then(Value::as_str) != Some(role) {
            continue;
        }
        let sample = if row.get("incumbent").and_then(Value::as_str) == Some(model) {
            Some((
                row.get("incumbent_pass_rate").and_then(Value::as_f64),
                row.get("incumbent_tok_s").and_then(Value::as_f64),
            ))
        } else if row.get("challenger").and_then(Value::as_str) == Some(model) {
            Some((
                row.get("challenger_pass_rate").and_then(Value::as_f64),
                row.get("challenger_tok_s").and_then(Value::as_f64),
            ))
        } else {
            None
        };
        if let Some((pass, tok)) = sample {
            runs += 1;
            if let Some(p) = pass {
                if best_pass.is_none_or(|cur| p > cur) {
                    best_pass = Some(p);
                    best_tok = tok;
                }
            }
        }
    }
    (best_pass, best_tok, runs)
}

fn best_role_bench(history: &[Value], role: &str) -> Option<Value> {
    history
        .iter()
        .filter(|row| row.get("role").and_then(Value::as_str) == Some(role))
        .max_by(|a, b| {
            let sa = a
                .get("incumbent_pass_rate")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .max(
                    a.get("challenger_pass_rate")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                );
            let sb = b
                .get("incumbent_pass_rate")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .max(
                    b.get("challenger_pass_rate")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0),
                );
            sa.total_cmp(&sb)
        })
        .cloned()
}

fn normalize_family(s: &str) -> String {
    s.to_ascii_lowercase()
        .replace(['/', '_', ':', '.'], "-")
        .replace("-gguf", "")
        .replace("-instruct", "")
}

fn match_external_score(name: &str, source: &str, pool: &[RawEntry]) -> Option<f64> {
    let n_name = normalize_family(name);
    let n_src = normalize_family(source);
    let mut best: Option<f64> = None;
    for e in pool {
        let Some(score) = e.external_score else {
            continue;
        };
        let repo = e.hf_repo.as_deref().or(e.id.as_deref()).unwrap_or("");
        let n_repo = normalize_family(repo);
        if n_repo.is_empty() {
            continue;
        }
        let repo_leaf = repo
            .rsplit('/')
            .next()
            .map(normalize_family)
            .unwrap_or_default();
        let matched = (!n_src.is_empty()
            && (n_src.contains(&repo_leaf) || n_repo.contains(&n_src)))
            || (!n_name.is_empty()
                && n_name.len() >= 4
                && (n_repo.contains(&n_name) || repo_leaf.contains(&n_name)));
        if matched && best.is_none_or(|b| score > b) {
            best = Some(score);
        }
    }
    best
}

fn entry_roles(e: &RawEntry) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(ref r) = e.role {
        out.push(r.to_ascii_lowercase());
    }
    if let Some(ref rs) = e.roles {
        for r in rs {
            let low = r.to_ascii_lowercase();
            if !out.contains(&low) {
                out.push(low);
            }
        }
    }
    out
}

fn find_fitting_slot(slots: &[SlotBudget], est_gib: f64, role: &str) -> Option<String> {
    let mut role_match: Option<(&str, f64)> = None;
    let mut any_match: Option<(&str, f64)> = None;
    for s in slots {
        let Some(budget) = s.memory_gib else {
            continue;
        };
        if est_gib > budget {
            continue;
        }
        if s.role == role && role_match.is_none_or(|(_, b)| budget < b) {
            role_match = Some((s.name.as_str(), budget));
        }
        if any_match.is_none_or(|(_, b)| budget < b) {
            any_match = Some((s.name.as_str(), budget));
        }
    }
    role_match.or(any_match).map(|(n, _)| n.to_string())
}

fn is_already_installed(e: &RawEntry, models: &[(String, Value)]) -> bool {
    let repo = e.hf_repo.as_deref().unwrap_or("");
    let cand_id = e.id.as_deref().unwrap_or("");
    let cand_name = e.name.as_deref().unwrap_or("");
    let n_repo = normalize_family(repo);
    let n_name = normalize_family(cand_name);
    for (name, m) in models {
        let src = m.get("source").and_then(Value::as_str).unwrap_or("");
        if (!repo.is_empty()
            && src
                .to_ascii_lowercase()
                .contains(&repo.to_ascii_lowercase()))
            || (!cand_id.is_empty() && name.eq_ignore_ascii_case(cand_id))
            || (!cand_name.is_empty() && name.eq_ignore_ascii_case(cand_name))
            || (!n_repo.is_empty() && normalize_family(src) == n_repo)
            || (!n_name.is_empty() && n_name == normalize_family(name))
        {
            return true;
        }
    }
    false
}

/// Discover external challenger models for one or more roles against local or
/// remote worker budgets and recorded local benchmark history.
pub async fn discover_challengers(
    opts: &ChallengerOpts,
    state_dir: &Path,
) -> Result<ChallengerReport, FindError> {
    let cfg = load_state_config(state_dir);
    let env = resolve_target_env(&cfg, state_dir, opts).await?;
    let roles = target_roles(opts, &env.models);
    let requested_sources = split_sources(&opts.source)?;

    let mut source_errors = Vec::new();
    let mut pool = Vec::new();
    let fixture_path = std::env::var("LOCAILITY_CHALLENGER_FIXTURE")
        .ok()
        .filter(|s| !s.trim().is_empty());

    let effective_sources = if let Some(ref path) = fixture_path {
        let loaded = load_json_entries(path, "leaderboard").map_err(|e| FindError::new(e, 2))?;
        pool.extend(loaded);
        vec!["fixture".to_string()]
    } else {
        if requested_sources.contains(&"leaderboard".to_string()) {
            pool.extend(builtin_leaderboard_entries(&roles));
        }
        if requested_sources.contains(&"hf".to_string()) {
            match collect_hf_entries(&roles, &env, state_dir).await {
                Ok(rows) => pool.extend(rows),
                Err(e) => source_errors.push(format!("huggingface: {e}")),
            }
        }
        if requested_sources.contains(&"ollama".to_string()) {
            match collect_ollama_entries(&cfg, &roles).await {
                Ok(rows) => pool.extend(rows),
                Err(e) => source_errors.push(format!("ollama: {e}")),
            }
        }
        let has_or_fixture = std::env::var("LOCAILITY_OPENROUTER_FIXTURE")
            .ok()
            .is_some_and(|s| !s.trim().is_empty());
        if requested_sources.contains(&"openrouter".to_string()) || has_or_fixture {
            match collect_openrouter_entries(&cfg, &roles).await {
                Ok(rows) => pool.extend(rows),
                Err(e) => source_errors.push(format!("openrouter: {e}")),
            }
        }
        requested_sources
    };

    if let Ok(feed_path) = std::env::var("LOCAILITY_BENCHMARK_FEED") {
        if !feed_path.trim().is_empty() {
            match load_json_entries(&feed_path, "leaderboard") {
                Ok(rows) => pool.extend(rows),
                Err(e) => source_errors.push(format!("benchmark_feed: {e}")),
            }
        }
    }

    if opts.seed_priors && env.target_node == "local" {
        seed_installed_weak_priors(state_dir, &cfg, &env.models, &pool);
    }
    let history = load_bench_history(state_dir);
    let speed_history = load_speed_history(state_dir);
    let mut role_reports = Vec::new();

    for role in &roles {
        let mut incumbents = Vec::new();
        for (name, m) in &env.models {
            if !model_caps(m).contains(role) {
                continue;
            }
            let src = m
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let (bench_pass_rate, bench_tok_s, bench_runs) =
                model_bench_stats(&history, name, role);
            let external_score = match_external_score(name, &src, &pool);
            let (speed_served_tok_s, speed_raw_tok_s, speed_measured_at, speed_source) =
                model_speed_summary(&speed_history, name);
            incumbents.push(IncumbentSummary {
                name: name.clone(),
                source: src,
                memory_gib: m.get("memory_gib").and_then(Value::as_f64),
                size_gib: m.get("size_gib").and_then(Value::as_f64),
                params_b: m.get("params_b").and_then(Value::as_f64),
                bench_pass_rate,
                bench_tok_s,
                bench_runs,
                external_score,
                speed_served_tok_s,
                speed_raw_tok_s,
                speed_measured_at,
                speed_source,
            });
        }

        let primary_incumbent = incumbents.iter().max_by(|a, b| {
            a.bench_pass_rate
                .unwrap_or(-1.0)
                .total_cmp(&b.bench_pass_rate.unwrap_or(-1.0))
                .then_with(|| {
                    a.external_score
                        .unwrap_or(-1.0)
                        .total_cmp(&b.external_score.unwrap_or(-1.0))
                })
        });
        let inc_ext = primary_incumbent.and_then(|i| i.external_score);
        let inc_name = primary_incumbent.map(|i| i.name.as_str());

        let mut seen_ids: BTreeMap<String, ChallengerCandidate> = BTreeMap::new();
        for e in &pool {
            // OpenRouter is strictly for cloud baselines and weak priors, never local weight downloads.
            if e.source.as_deref() == Some("openrouter") {
                continue;
            }
            if !entry_roles(e).iter().any(|r| r == role) {
                continue;
            }
            let id =
                e.id.clone()
                    .or_else(|| e.hf_repo.clone())
                    .or_else(|| e.name.clone())
                    .unwrap_or_else(|| "unknown".to_string());
            let repo_or_id = e.hf_repo.as_deref().unwrap_or(&id);
            let name = e.name.clone().unwrap_or_else(|| derive_name(repo_or_id));
            let download_gib = e.download_gib.unwrap_or(0.0);
            let est_memory_gib = e.est_memory_gib.unwrap_or(download_gib * 1.2 + 0.8);
            let fits_slot = find_fitting_slot(&env.slots, est_memory_gib, role);
            let fits_memory = fits_slot.is_some();
            let fits_disk = download_gib <= env.usable_disk_gib;
            let external_score = e.external_score.unwrap_or(0.0);
            let score_delta = inc_ext.map(|inc| ((external_score - inc) * 10.0).round() / 10.0);
            let beats_incumbent_claim = score_delta
                .map(|d| d > 0.0)
                .unwrap_or(external_score >= 65.0);
            let already_installed = is_already_installed(e, &env.models);
            let mut dry_run_command = format!("llm-find get {repo_or_id} --capability {role}");
            if let Some(ref node) = opts.node {
                dry_run_command.push_str(&format!(" --node {node}"));
            }
            let bench_command =
                inc_name.map(|inc| format!("locaility bench {inc} {name} --role {role} --promote"));

            let dedup_key = normalize_family(repo_or_id);
            let cand = ChallengerCandidate {
                id,
                name,
                source: e
                    .source
                    .clone()
                    .unwrap_or_else(|| "leaderboard".to_string()),
                role: role.clone(),
                hf_repo: e.hf_repo.clone(),
                quant: e.quant.clone(),
                params_b: e.params_b,
                download_gib,
                est_memory_gib,
                fits_memory,
                fits_disk,
                fits_slot,
                external_score,
                benchmark_label: e
                    .benchmark_label
                    .clone()
                    .unwrap_or_else(|| "external benchmark".to_string()),
                summary: e.summary.clone().unwrap_or_default(),
                beats_incumbent_claim,
                score_delta,
                already_installed,
                dry_run_command,
                bench_command,
            };
            match seen_ids.get(&dedup_key) {
                Some(prev) if prev.external_score >= cand.external_score => {}
                _ => {
                    seen_ids.insert(dedup_key, cand);
                }
            }
        }

        let mut candidates: Vec<ChallengerCandidate> = seen_ids
            .into_values()
            .filter(|c| !c.already_installed)
            .collect();
        candidates.sort_by(compare_candidates);
        candidates.truncate(opts.limit.max(1));

        role_reports.push(RoleChallengerReport {
            role: role.clone(),
            incumbents,
            candidates,
            best_local_bench: best_role_bench(&history, role),
        });
    }

    Ok(ChallengerReport {
        target_node: env.target_node,
        sources: effective_sources,
        memory_budget_gib: env.memory_budget_gib,
        free_disk_gib: env.free_disk_gib,
        usable_disk_gib: env.usable_disk_gib,
        roles: role_reports,
        source_errors,
        approval_notice: APPROVAL_NOTICE.to_string(),
    })
}

pub async fn cmd_challengers(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    let mut opts = ChallengerOpts::default();
    let mut as_json = false;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--role" => {
                opts.role =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?);
            }
            "--source" => {
                opts.source =
                    take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?;
            }
            "--node" => {
                opts.node =
                    Some(take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?);
            }
            "--limit" => {
                let s = take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?;
                opts.limit = s
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| FindError::new(format!("bad --limit value '{s}'"), 2))?;
            }
            "--max-gb" => {
                let s = take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?;
                opts.max_gb = Some(
                    s.parse::<f64>()
                        .ok()
                        .filter(|&v| v > 0.0)
                        .ok_or_else(|| FindError::new(format!("bad --max-gb value '{s}'"), 2))?,
                );
            }
            "--json" => as_json = true,
            _ if k.starts_with('-') => {
                return Err(FindError::new(format!("unknown option {k}"), 2));
            }
            other => {
                return Err(FindError::new(format!("unexpected arg {other}"), 2));
            }
        }
        i += 1;
    }

    let report = discover_challengers(&opts, state_dir).await?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
        return Ok(0);
    }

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
                    (Some(p), Some(t)) => {
                        format!(
                            ", local bench {:.0}% ({:.1} tok/s, {} run(s))",
                            p * 100.0,
                            t,
                            inc.bench_runs
                        )
                    }
                    _ => ", no local bench recorded".to_string(),
                };
                let ext_s = inc
                    .external_score
                    .map(|s| format!(", ext {s:.1}"))
                    .unwrap_or_default();
                let mut speed_parts = Vec::new();
                if let Some(t) = inc.speed_served_tok_s {
                    speed_parts.push(format!("served {t:.1} tok/s"));
                }
                if let Some(t) = inc.speed_raw_tok_s {
                    speed_parts.push(format!("raw {t:.1} tok/s"));
                }
                let speed_s = if speed_parts.is_empty() {
                    String::new()
                } else {
                    let date = inc
                        .speed_measured_at
                        .as_deref()
                        .and_then(|s| s.get(..10))
                        .unwrap_or("");
                    if date.is_empty() {
                        format!(", speed {} [{}]", speed_parts.join(" / "), inc.speed_source)
                    } else {
                        format!(
                            ", speed {} [{} {}]",
                            speed_parts.join(" / "),
                            inc.speed_source,
                            date
                        )
                    }
                };
                println!("  incumbent: {}{ext_s}{bench_s}{speed_s}", inc.name);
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
            println!(
                "  [{}] {:<34} score {:>4.1}{}  dl {} GiB  est {} GiB  [{}]",
                c.source,
                c.hf_repo.as_deref().unwrap_or(&c.id),
                c.external_score,
                delta,
                fmt_gib(c.download_gib),
                fmt_gib(c.est_memory_gib),
                fit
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
    Ok(0)
}

#[cfg(test)]
#[path = "challengers_tests.rs"]
mod tests;
