// crates/locaility-cli/src/bench/ab.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reproducible real-task A/B benchmark harness (`locaility bench ab`),
//! driving deterministic local iterate vs cloud comparison runs with zero shell or jq dependency.

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use serde_json::{json, Value};

use crate::bench::cloud_http::{request_json, truncate_utf8};
use crate::bench::cloud_providers::bench_task_tag;
use crate::bench::task_verify::verify_task;
use crate::cli_kit::take_opt_val;
use crate::kit::SecureTempDir;

const USAGE: &str = "Usage: locaility bench ab [options]

Options:
  --mode local|cloud       Arm to run (default: local)
  --tasks <path>           Task JSON file (default: docs/benchmarks/ab-tasks.json)
  --gateway-url <url>      Local gateway URL (default: http://127.0.0.1:18765)
  --model <name>           Local model name (required for --mode local unless auto-picked)
  --cloud-url <url>        OpenAI-compatible cloud base URL (for --mode cloud or escalations)
  --cloud-model <name>     Cloud model id (for --mode cloud or escalations)
  --cloud-key-env <var>    Env var holding cloud bearer key (default: OPENAI_API_KEY)
  --max-rounds <n>         Max local iterate fix rounds per task (default: 5)
  --max-tokens <n>         Max completion tokens per call (default: 1200)
  --input-rate <usd>       Reference cloud input USD per 1M tokens (default: 3.0)
  --output-rate <usd>      Reference cloud output USD per 1M tokens (default: 15.0)
  --task <id>              Run only one task id (optional)
  --out <path>             Write full JSON report to path
  -h, --help               Show this help";

struct AbOpts {
    mode: String,
    tasks_file: PathBuf,
    gateway_url: String,
    model: String,
    cloud_url: String,
    cloud_model: String,
    cloud_key_env: String,
    max_rounds: usize,
    max_tokens: u64,
    in_rate: f64,
    out_rate: f64,
    out_json: Option<PathBuf>,
    task_filter: Option<String>,
}

fn parse_args(argv: &[String]) -> Result<Option<AbOpts>, String> {
    let mut opts = AbOpts {
        mode: "local".into(),
        tasks_file: PathBuf::from("docs/benchmarks/ab-tasks.json"),
        gateway_url: std::env::var("LOCAILITY_GATEWAY_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:18765".into()),
        model: String::new(),
        cloud_url: String::new(),
        cloud_model: String::new(),
        cloud_key_env: "OPENAI_API_KEY".into(),
        max_rounds: 5,
        max_tokens: 1200,
        in_rate: 3.0,
        out_rate: 15.0,
        out_json: None,
        task_filter: None,
    };

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--mode" => opts.mode = take_opt_val(argv, &mut i, inline, k)?,
            "--tasks" => opts.tasks_file = PathBuf::from(take_opt_val(argv, &mut i, inline, k)?),
            "--gateway-url" => opts.gateway_url = take_opt_val(argv, &mut i, inline, k)?,
            "--model" => opts.model = take_opt_val(argv, &mut i, inline, k)?,
            "--cloud-url" => opts.cloud_url = take_opt_val(argv, &mut i, inline, k)?,
            "--cloud-model" => opts.cloud_model = take_opt_val(argv, &mut i, inline, k)?,
            "--cloud-key-env" => opts.cloud_key_env = take_opt_val(argv, &mut i, inline, k)?,
            "--max-rounds" => {
                opts.max_rounds = take_opt_val(argv, &mut i, inline, k)?
                    .parse::<usize>()
                    .map_err(|_| "--max-rounds must be a positive integer".to_string())?
                    .max(1);
            }
            "--max-tokens" => {
                opts.max_tokens = take_opt_val(argv, &mut i, inline, k)?
                    .parse::<u64>()
                    .map_err(|_| "--max-tokens must be an integer".to_string())?;
            }
            "--input-rate" => {
                opts.in_rate = take_opt_val(argv, &mut i, inline, k)?
                    .parse::<f64>()
                    .map_err(|_| "--input-rate must be a number".to_string())?;
            }
            "--output-rate" => {
                opts.out_rate = take_opt_val(argv, &mut i, inline, k)?
                    .parse::<f64>()
                    .map_err(|_| "--output-rate must be a number".to_string())?;
            }
            "--task" => opts.task_filter = Some(take_opt_val(argv, &mut i, inline, k)?),
            "--out" => opts.out_json = Some(PathBuf::from(take_opt_val(argv, &mut i, inline, k)?)),
            "-h" | "--help" | "help" => return Ok(None),
            other => return Err(format!("unknown flag: {other}")),
        }
        i += 1;
    }

    if !matches!(opts.mode.as_str(), "local" | "cloud") {
        return Err(format!(
            "--mode must be local or cloud, got '{}'",
            opts.mode
        ));
    }
    if opts.mode == "cloud" && (opts.cloud_url.is_empty() || opts.cloud_model.is_empty()) {
        return Err("--mode cloud requires --cloud-url and --cloud-model".into());
    }
    Ok(Some(opts))
}

fn release_task(gateway_url: &str, tid: &str) {
    let mut hdrs = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Ok(tok) = std::env::var("LOCAILITY_ADMIN_TOKEN") {
        if !tok.is_empty() {
            hdrs.push(("Authorization".into(), format!("Bearer {tok}")));
        }
    }
    let tag = bench_task_tag(tid);
    let url = format!(
        "{}/admin/tasks/{tag}/release",
        gateway_url.trim_end_matches('/')
    );
    let _ = request_json(&url, "POST", &hdrs, Some(&json!({})), 5);
}

fn call_endpoint(
    base_url: &str,
    model: &str,
    messages: &[Value],
    task_id: &str,
    max_tokens: u64,
    bearer_token: Option<&str>,
) -> Result<Value, String> {
    let mut hdrs = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("X-LOCAILITY-Agent".to_string(), "bench-ab".to_string()),
        ("X-LOCAILITY-Task".to_string(), bench_task_tag(task_id)),
    ];
    if let Some(tok) = bearer_token.filter(|s| !s.is_empty()) {
        hdrs.push(("Authorization".into(), format!("Bearer {tok}")));
    }
    let body = json!({
        "model": model,
        "temperature": 0.0,
        "max_tokens": max_tokens,
        "messages": messages,
    });
    let url = format!("{}/v1/chat/completions", base_url.trim_end_matches('/'));
    let (status, raw) = request_json(&url, "POST", &hdrs, Some(&body), 240)?;
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}: {}", truncate_utf8(&raw, 300)));
    }
    serde_json::from_str(&raw).map_err(|e| format!("invalid JSON response: {e}"))
}

fn price_usd(in_tok: u64, cached_tok: u64, out_tok: u64, in_rate: f64, out_rate: f64) -> f64 {
    let uncached = in_tok.saturating_sub(cached_tok) as f64;
    let raw = (uncached / 1_000_000.0 * in_rate)
        + (cached_tok as f64 / 1_000_000.0 * in_rate * 0.1)
        + (out_tok as f64 / 1_000_000.0 * out_rate);
    (raw * 10000.0).round() / 10000.0
}

pub fn cmd_bench_ab(argv: &[String], _state_dir: PathBuf) -> i32 {
    let mut opts = match parse_args(argv) {
        Ok(Some(o)) => o,
        Ok(None) => {
            println!("{USAGE}");
            return 0;
        }
        Err(e) => {
            eprintln!("bench-ab: {e}\n\n{USAGE}");
            return 2;
        }
    };

    if !opts.tasks_file.is_file() {
        eprintln!(
            "bench-ab: tasks file not found: {}",
            opts.tasks_file.display()
        );
        return 2;
    }
    if opts.mode == "local" && opts.model.is_empty() {
        let url = format!("{}/v1/models", opts.gateway_url.trim_end_matches('/'));
        if let Ok((200, raw)) = request_json(&url, "GET", &[], None, 5) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(first) = v.pointer("/data/0/id").and_then(Value::as_str) {
                    opts.model = first.to_string();
                }
            }
        }
        if opts.model.is_empty() {
            eprintln!("bench-ab: pass --model <name> or start local gateway");
            return 2;
        }
    }

    let raw_tasks = match fs::read_to_string(&opts.tasks_file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("bench-ab: cannot read {}: {e}", opts.tasks_file.display());
            return 1;
        }
    };
    let parsed_tasks: Value = match serde_json::from_str(&raw_tasks) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "bench-ab: invalid JSON in {}: {e}",
                opts.tasks_file.display()
            );
            return 1;
        }
    };
    let tasks = parsed_tasks
        .get("tasks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let workdir = match SecureTempDir::new("locaility-bench-ab") {
        Ok(d) => d,
        Err(e) => {
            eprintln!("bench-ab: {e}");
            return 1;
        }
    };

    let run_start = Instant::now();
    let mut results = Vec::new();
    let limit_rounds = if opts.mode == "cloud" {
        1
    } else {
        opts.max_rounds
    };

    for task in &tasks {
        let tid = task.get("id").and_then(Value::as_str).unwrap_or("");
        if let Some(filter) = &opts.task_filter {
            if tid != filter {
                continue;
            }
        }
        let category = task.get("category").and_then(Value::as_str).unwrap_or("");
        let prompt = task.get("prompt").and_then(Value::as_str).unwrap_or("");
        let t_start = Instant::now();

        let (mut fp_in, mut fp_out, mut fp_cached) = (0u64, 0u64, 0u64);
        let (mut retry_in, mut retry_out, mut retry_cached) = (0u64, 0u64, 0u64);
        let (mut cloud_in, mut cloud_out) = (0u64, 0u64);
        let mut rounds = 0usize;
        let mut passed = false;
        let mut passed_first_pass = false;
        let mut escalated = false;
        let mut last_err = String::new();
        let mut messages = vec![json!({"role": "user", "content": prompt})];

        for round in 1..=limit_rounds {
            rounds = round;
            let resp = if opts.mode == "local" {
                call_endpoint(
                    &opts.gateway_url,
                    &opts.model,
                    &messages,
                    tid,
                    opts.max_tokens,
                    None,
                )
            } else {
                let key = std::env::var(&opts.cloud_key_env).ok();
                call_endpoint(
                    &opts.cloud_url,
                    &opts.cloud_model,
                    &messages,
                    tid,
                    opts.max_tokens,
                    key.as_deref(),
                )
            };
            let resp = match resp {
                Ok(v) => v,
                Err(e) => {
                    last_err = e;
                    break;
                }
            };

            let reply_text = resp
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .unwrap_or("");
            let p_tok = resp
                .pointer("/usage/prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let c_tok = resp
                .pointer("/usage/completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let ch_tok = resp
                .pointer("/usage/prompt_tokens_details/cached_tokens")
                .or_else(|| resp.pointer("/timings/cache_n"))
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0) as u64;

            if opts.mode == "local" {
                if round == 1 {
                    fp_in += p_tok;
                    fp_out += c_tok;
                    fp_cached += ch_tok;
                } else {
                    retry_in += p_tok;
                    retry_out += c_tok;
                    retry_cached += ch_tok;
                }
            } else {
                cloud_in += p_tok;
                cloud_out += c_tok;
            }

            let v = verify_task(task, reply_text, Some(&workdir.path.join(tid)));
            if v.ok {
                passed = true;
                if round == 1 {
                    passed_first_pass = true;
                }
                last_err.clear();
                break;
            }
            last_err = v.error;
            messages.push(json!({"role": "assistant", "content": reply_text}));
            messages.push(json!({
                "role": "user",
                "content": format!("Verification failed:\n{last_err}\nFix the issue and return ONLY the corrected output."),
            }));
        }

        if opts.mode == "local" {
            release_task(&opts.gateway_url, tid);
        }

        if opts.mode == "local"
            && !passed
            && !opts.cloud_url.is_empty()
            && !opts.cloud_model.is_empty()
        {
            escalated = true;
            let key = std::env::var(&opts.cloud_key_env).ok();
            let esc_msgs = vec![json!({
                "role": "user",
                "content": format!("{prompt}\n\nLocal attempt failed deterministic verification with:\n{last_err}\nProvide the fixed final answer only."),
            })];
            match call_endpoint(
                &opts.cloud_url,
                &opts.cloud_model,
                &esc_msgs,
                &format!("{tid}-esc"),
                opts.max_tokens,
                key.as_deref(),
            ) {
                Ok(resp) => {
                    let reply_text = resp
                        .pointer("/choices/0/message/content")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    cloud_in = resp
                        .pointer("/usage/prompt_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    cloud_out = resp
                        .pointer("/usage/completion_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let ev = verify_task(
                        task,
                        reply_text,
                        Some(&workdir.path.join(format!("{tid}-esc"))),
                    );
                    if ev.ok {
                        passed = true;
                        last_err.clear();
                    } else {
                        last_err = ev.error;
                    }
                }
                Err(e) => {
                    last_err = format!("escalation api error: {e}");
                }
            }
        }

        let wall_ms = t_start.elapsed().as_millis() as u64;
        eprintln!(
            "bench-ab: {tid:<24} [{category:<11}] pass={passed:<5} rounds={rounds} fp={fp_in}/{fp_out} retry={retry_in}/{retry_out} cloud={cloud_in}/{cloud_out} wall={wall_ms}ms"
        );
        results.push(json!({
            "id": tid,
            "category": category,
            "passed": passed,
            "passed_first_pass": passed_first_pass,
            "escalated": escalated,
            "rounds": rounds,
            "first_pass_tokens_in": fp_in,
            "first_pass_tokens_out": fp_out,
            "first_pass_cached_tokens": fp_cached,
            "retry_tokens_in": retry_in,
            "retry_tokens_out": retry_out,
            "retry_cached_tokens": retry_cached,
            "cloud_tokens_in": cloud_in,
            "cloud_tokens_out": cloud_out,
            "wall_ms": wall_ms,
            "error": last_err,
        }));
    }

    drop(workdir);
    let total_wall_ms = run_start.elapsed().as_millis() as u64;
    let sum_u64 = |k: &str| -> u64 {
        results
            .iter()
            .filter_map(|r| r.get(k).and_then(Value::as_u64))
            .sum()
    };
    let fp_in_tot = sum_u64("first_pass_tokens_in");
    let fp_out_tot = sum_u64("first_pass_tokens_out");
    let fp_ch_tot = sum_u64("first_pass_cached_tokens");
    let rt_in_tot = sum_u64("retry_tokens_in");
    let rt_out_tot = sum_u64("retry_tokens_out");
    let rt_ch_tot = sum_u64("retry_cached_tokens");
    let cl_in_tot = sum_u64("cloud_tokens_in");
    let cl_out_tot = sum_u64("cloud_tokens_out");
    let model_label = if opts.model.is_empty() {
        &opts.cloud_model
    } else {
        &opts.model
    };

    let summary = json!({
        "mode": opts.mode,
        "model": model_label,
        "rates_usd_per_1m": {"input": opts.in_rate, "output": opts.out_rate},
        "total_tasks": results.len(),
        "passed_tasks": results.iter().filter(|r| r["passed"] == true).count(),
        "first_pass_passed": results.iter().filter(|r| r["passed_first_pass"] == true).count(),
        "escalated_tasks": results.iter().filter(|r| r["escalated"] == true).count(),
        "total_rounds": sum_u64("rounds"),
        "retry_rounds": results.iter().filter_map(|r| r["rounds"].as_u64()).map(|n| n.saturating_sub(1)).sum::<u64>(),
        "first_pass_tokens_in": fp_in_tot,
        "first_pass_tokens_out": fp_out_tot,
        "first_pass_cached_tokens": fp_ch_tot,
        "retry_tokens_in": rt_in_tot,
        "retry_tokens_out": rt_out_tot,
        "retry_cached_tokens": rt_ch_tot,
        "cloud_tokens_in": cl_in_tot,
        "cloud_tokens_out": cl_out_tot,
        "total_wall_ms": total_wall_ms,
        "est_first_pass_cloud_equiv_usd": price_usd(fp_in_tot, fp_ch_tot, fp_out_tot, opts.in_rate, opts.out_rate),
        "est_retry_churn_usd": price_usd(rt_in_tot, rt_ch_tot, rt_out_tot, opts.in_rate, opts.out_rate),
        "est_cloud_spend_usd": price_usd(cl_in_tot, 0, cl_out_tot, opts.in_rate, opts.out_rate),
        "tasks": results,
    });

    let rendered = serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".into());
    if let Some(out_path) = &opts.out_json {
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(e) = fs::write(out_path, format!("{rendered}\n")) {
            eprintln!("bench-ab: cannot write {}: {e}", out_path.display());
            return 1;
        }
    }
    println!("{rendered}");
    0
}
