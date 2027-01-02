// crates/locaility-cli/src/bench/cloud_args.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI argument parser, benchmark task suite loader, and JSONL spend ledger
//! helpers for `locaility bench cloud`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::bench::cloud_profiles::{resolve_model_profile, ResolvedBenchProfile};
use crate::cli_kit::take_opt_val;

pub const USAGE: &str = "Usage: locaility bench cloud --arm local|cloud|hybrid --provider local|gemini|openai|anthropic|openrouter --model <id> [options]
       locaility bench cloud --self-test

Options:
  --suite routine|hard|both      Task suite (default: both)
  --effort low|medium|high|none  Reasoning effort (default: medium)
  --gateway-url <url>            Local gateway URL (default: http://127.0.0.1:18765)
  --max-rounds <n>               Max rounds (default: 5 local, 1 cloud)
  --max-tokens <n>               Max output tokens per call (default: 4096)
  --use-profile                  Seed defaults from rules/model_profiles.json
  --posture eco|balanced|quality Profile posture when --use-profile is set
  --budget-usd <usd>             Hard cumulative spend limit (default: 5.00)
  --ledger <path>                Shared JSONL spend ledger across models
  --task <id>                    Run only a single task id
  --escalate-provider <p>        Cloud provider for hybrid escalation
  --escalate-model <m>           Cloud model for hybrid escalation
  --escalate-effort <e>          Reasoning effort for hybrid escalation
  --in-rate <usd>                Override input USD per 1M tokens
  --out-rate <usd>               Override output USD per 1M tokens
  --expect-slot <slot>           Require local gateway X-LOCAILITY-Slot match
  --cost-per-kwh <usd>           Electricity rate for wall-power cost (default: gateway config or $0.16/kWh)
  --label-tag <tag>              Optional chart/report label tag
  --out <path>                   Write JSON report to file
  --self-test                    Run deterministic 12-group self-test suite
  -h, --help                     Show this help";

pub struct CloudBenchCfg {
    pub arm: String,
    pub provider: String,
    pub model: String,
    pub suite: String,
    pub effort: String,
    pub effort_explicit: bool,
    pub gateway_url: String,
    pub max_rounds: usize,
    pub max_tokens: u64,
    pub max_tokens_explicit: bool,
    pub use_profile: bool,
    pub posture: String,
    pub budget_usd: f64,
    pub ledger_path: Option<PathBuf>,
    pub task_filter: Option<String>,
    pub escalate_provider: String,
    pub escalate_model: String,
    pub escalate_effort: String,
    pub escalate_effort_explicit: bool,
    pub in_rate: Option<f64>,
    pub out_rate: Option<f64>,
    pub cost_per_kwh: Option<f64>,
    pub expect_slot: String,
    pub label_tag: String,
    pub out_path: Option<PathBuf>,
    pub profile_applied: Option<ResolvedBenchProfile>,
    pub escalate_profile: Option<ResolvedBenchProfile>,
}

pub fn resolve_bench_repo_root() -> Option<PathBuf> {
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("docs/benchmarks/ab-tasks.json").is_file() {
            return Some(cwd);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if anc.join("docs/benchmarks/ab-tasks.json").is_file() {
                return Some(anc.to_path_buf());
            }
        }
    }
    None
}

pub fn parse_args(
    argv: &[String],
    repo_root: Option<&Path>,
    state_dir: &Path,
) -> Result<Option<CloudBenchCfg>, String> {
    let mut arm = "cloud".to_string();
    let mut provider = "gemini".to_string();
    let mut model = String::new();
    let mut suite = "both".to_string();
    let mut effort = "medium".to_string();
    let mut effort_explicit = false;
    let mut gateway_url = std::env::var("LOCAILITY_GATEWAY_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:18765".into());
    let mut max_rounds_opt: Option<usize> = None;
    let mut max_tokens = 4096u64;
    let mut max_tokens_explicit = false;
    let mut use_profile = false;
    let mut posture = "balanced".to_string();
    let mut budget_usd = 5.0f64;
    let mut ledger_path = None;
    let mut task_filter = None;
    let mut escalate_provider = String::new();
    let mut escalate_model = String::new();
    let mut escalate_effort = "medium".to_string();
    let mut escalate_effort_explicit = false;
    let mut in_rate = None;
    let mut out_rate = None;
    let mut cost_per_kwh = None;
    let mut expect_slot = String::new();
    let mut label_tag = String::new();
    let mut out_path = None;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--arm" => arm = take_opt_val(argv, &mut i, inline, k)?,
            "--provider" => provider = take_opt_val(argv, &mut i, inline, k)?,
            "--model" => model = take_opt_val(argv, &mut i, inline, k)?,
            "--suite" => suite = take_opt_val(argv, &mut i, inline, k)?,
            "--effort" => {
                effort = take_opt_val(argv, &mut i, inline, k)?;
                effort_explicit = true;
            }
            "--gateway-url" => gateway_url = take_opt_val(argv, &mut i, inline, k)?,
            "--max-rounds" => {
                max_rounds_opt = Some(
                    take_opt_val(argv, &mut i, inline, k)?
                        .parse::<usize>()
                        .map_err(|_| "--max-rounds must be an integer".to_string())?
                        .max(1),
                );
            }
            "--max-tokens" => {
                max_tokens = take_opt_val(argv, &mut i, inline, k)?
                    .parse::<u64>()
                    .map_err(|_| "--max-tokens must be an integer".to_string())?;
                max_tokens_explicit = true;
            }
            "--use-profile" => use_profile = true,
            "--posture" => posture = take_opt_val(argv, &mut i, inline, k)?,
            "--budget-usd" => {
                budget_usd = take_opt_val(argv, &mut i, inline, k)?
                    .parse::<f64>()
                    .map_err(|_| "--budget-usd must be a number".to_string())?;
            }
            "--ledger" => ledger_path = Some(PathBuf::from(take_opt_val(argv, &mut i, inline, k)?)),
            "--task" => task_filter = Some(take_opt_val(argv, &mut i, inline, k)?),
            "--escalate-provider" => escalate_provider = take_opt_val(argv, &mut i, inline, k)?,
            "--escalate-model" => escalate_model = take_opt_val(argv, &mut i, inline, k)?,
            "--escalate-effort" => {
                escalate_effort = take_opt_val(argv, &mut i, inline, k)?;
                escalate_effort_explicit = true;
            }
            "--in-rate" => {
                in_rate = Some(
                    take_opt_val(argv, &mut i, inline, k)?
                        .parse::<f64>()
                        .map_err(|_| "--in-rate must be a number".to_string())?,
                );
            }
            "--out-rate" => {
                out_rate = Some(
                    take_opt_val(argv, &mut i, inline, k)?
                        .parse::<f64>()
                        .map_err(|_| "--out-rate must be a number".to_string())?,
                );
            }
            "--cost-per-kwh" => {
                cost_per_kwh = Some(
                    take_opt_val(argv, &mut i, inline, k)?
                        .parse::<f64>()
                        .map_err(|_| "--cost-per-kwh must be a number".to_string())?,
                );
            }
            "--expect-slot" => expect_slot = take_opt_val(argv, &mut i, inline, k)?,
            "--label-tag" => label_tag = take_opt_val(argv, &mut i, inline, k)?,
            "--out" => out_path = Some(PathBuf::from(take_opt_val(argv, &mut i, inline, k)?)),
            "-h" | "--help" | "help" => return Ok(None),
            other => return Err(format!("unknown option: {other}")),
        }
        i += 1;
    }

    if model.is_empty() {
        return Err("--model is required".into());
    }
    if matches!(arm.as_str(), "local" | "hybrid") {
        provider = "local".into();
    }
    let profile_applied = if use_profile {
        resolve_model_profile(&model, &posture, repo_root, state_dir)
    } else {
        None
    };
    if let Some(p) = &profile_applied {
        if !effort_explicit {
            if let Some(re) = &p.reasoning_effort {
                effort = re.clone();
            } else if p.thinking_model == Some(false) {
                effort = "none".into();
            }
        }
        if !max_tokens_explicit {
            if let Some(mt) = p.max_tokens {
                max_tokens = mt;
            }
        }
        if max_rounds_opt.is_none() && provider == "local" {
            max_rounds_opt = p.max_rounds;
        }
    }
    let escalate_profile = if use_profile && !escalate_model.is_empty() {
        let ep = resolve_model_profile(&escalate_model, &posture, repo_root, state_dir);
        if let Some(p) = &ep {
            if !escalate_effort_explicit {
                if let Some(re) = &p.reasoning_effort {
                    escalate_effort = re.clone();
                } else if p.thinking_model == Some(false) {
                    escalate_effort = "none".into();
                }
            }
        }
        ep
    } else {
        None
    };
    let max_rounds = max_rounds_opt.unwrap_or(if provider == "local" { 5 } else { 1 });

    Ok(Some(CloudBenchCfg {
        arm,
        provider,
        model,
        suite,
        effort,
        effort_explicit,
        gateway_url,
        max_rounds,
        max_tokens,
        max_tokens_explicit,
        use_profile,
        posture,
        budget_usd,
        ledger_path,
        task_filter,
        escalate_provider,
        escalate_model,
        escalate_effort,
        escalate_effort_explicit,
        in_rate,
        out_rate,
        cost_per_kwh,
        expect_slot,
        label_tag,
        out_path,
        profile_applied,
        escalate_profile,
    }))
}

pub fn assert_expected_slot(expect_slot: &str, served_slot: Option<&str>) -> Result<(), String> {
    if !expect_slot.is_empty() && served_slot != Some(expect_slot) {
        return Err(format!(
            "expected served slot '{expect_slot}', got '{}'",
            served_slot.unwrap_or("none")
        ));
    }
    Ok(())
}

pub fn load_tasks(
    root: &Path,
    suite: &str,
    filter: Option<&str>,
) -> Result<Vec<(String, Value)>, String> {
    let mut files = Vec::new();
    if matches!(suite, "routine" | "both") {
        files.push(("routine", root.join("docs/benchmarks/ab-tasks.json")));
    }
    if matches!(suite, "hard" | "both") {
        files.push(("hard", root.join("docs/benchmarks/ab-tasks-hard.json")));
    }
    if files.is_empty() {
        return Err(format!("invalid --suite: {suite}"));
    }
    let mut out = Vec::new();
    for (tier, path) in files {
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let parsed: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?;
        if let Some(arr) = parsed.get("tasks").and_then(Value::as_array) {
            for t in arr {
                let tid = t.get("id").and_then(Value::as_str).unwrap_or("");
                if filter.is_some_and(|f| f != tid) {
                    continue;
                }
                out.push((tier.to_string(), t.clone()));
            }
        }
    }
    Ok(out)
}

pub fn read_ledger_spend(path: Option<&Path>) -> f64 {
    let Some(p) = path.filter(|p| p.is_file()) else {
        return 0.0;
    };
    fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v.get("cost_usd").and_then(Value::as_f64))
        .sum()
}

pub fn append_ledger(path: Option<&Path>, row: &Value) {
    let Some(p) = path else {
        return;
    };
    if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{row}");
    }
}
