// crates/locaility-cli/src/bench/cloud.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-provider deterministic benchmark runner (`locaility bench cloud`),
//! measuring SSE TTFT, throughput, thinking tokens, spend caps, and wall-power windows.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use serde_json::{json, Map, Value};

use crate::bench::cloud_args::{
    append_ledger, load_tasks, read_ledger_spend, resolve_bench_repo_root, USAGE,
};
pub use crate::bench::cloud_args::{assert_expected_slot, parse_args};
use crate::bench::cloud_energy::{
    probe_idle_energy_tare, resolve_bench_cost_per_kwh, resolve_target_node_for_slot,
    summarize_run_energy, summarize_tier, TaskEnergyWindow,
};
use crate::bench::cloud_profiles::{
    compute_cost_usd, resolve_rates, resolve_task_params, would_exceed_budget, TaskParamDefaults,
};
use crate::bench::cloud_providers::{call_provider, release_local_task, ProviderCallOpts};
use crate::bench::cloud_selftest::run_self_test;
use crate::bench::task_verify::verify_task;
use crate::clock;

fn median_f64(vals: &[f64]) -> f64 {
    let mut clean: Vec<f64> = vals.iter().copied().filter(|v| v.is_finite()).collect();
    if clean.is_empty() {
        return 0.0;
    }
    clean.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    let mid = clean.len() / 2;
    if clean.len() % 2 == 1 {
        clean[mid]
    } else {
        (((clean[mid - 1] + clean[mid]) / 2.0) * 10.0).round() / 10.0
    }
}

fn round4(n: f64) -> f64 {
    (n * 10_000.0).round() / 10_000.0
}

pub fn cmd_bench_cloud(argv: &[String], state_dir: PathBuf) -> i32 {
    let repo_root = resolve_bench_repo_root();
    if argv.iter().any(|a| a == "--self-test") {
        return match run_self_test(repo_root.as_deref(), &state_dir) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("bench-cloud --self-test FAILED: {e}");
                1
            }
        };
    }

    let cfg = match parse_args(argv, repo_root.as_deref(), &state_dir) {
        Ok(Some(c)) => c,
        Ok(None) => {
            println!("{USAGE}");
            return 0;
        }
        Err(e) => {
            eprintln!("bench-cloud: {e}\n\n{USAGE}");
            return 2;
        }
    };

    let root = repo_root.unwrap_or_else(|| PathBuf::from("."));
    let tasks = match load_tasks(&root, &cfg.suite, cfg.task_filter.as_deref()) {
        Ok(t) if !t.is_empty() => t,
        Ok(_) => {
            eprintln!("bench-cloud: no matching tasks found");
            return 1;
        }
        Err(e) => {
            eprintln!("bench-cloud: {e}");
            return 1;
        }
    };

    let rates = resolve_rates(
        &cfg.provider,
        &cfg.model,
        cfg.in_rate,
        cfg.out_rate,
        cfg.profile_applied
            .as_ref()
            .and_then(|p| p.pricing.as_ref()),
        cfg.profile_applied
            .as_ref()
            .map(|p| p.pattern.as_str())
            .unwrap_or(""),
    );
    let esc_rates = resolve_rates(
        &cfg.escalate_provider,
        &cfg.escalate_model,
        None,
        None,
        cfg.escalate_profile
            .as_ref()
            .and_then(|p| p.pricing.as_ref()),
        cfg.escalate_profile
            .as_ref()
            .map(|p| p.pattern.as_str())
            .unwrap_or(""),
    );

    let workdir = match crate::kit::SecureTempDir::new("locaility-bench-cloud") {
        Ok(d) => d,
        Err(e) => {
            eprintln!("bench-cloud: {e}");
            return 1;
        }
    };

    let energy_node = if cfg.provider == "local" {
        resolve_target_node_for_slot(&cfg.gateway_url, &cfg.expect_slot, &cfg.model)
    } else {
        "local".into()
    };
    let idle_energy = if cfg.provider == "local" {
        probe_idle_energy_tare(&cfg.gateway_url, &energy_node, 4, 950)
    } else {
        crate::bench::cloud_energy::IdleEnergyProbe {
            available: false,
            tare: Default::default(),
            cost_per_kwh: None,
        }
    };
    let (eff_kwh, kwh_source) =
        resolve_bench_cost_per_kwh(cfg.cost_per_kwh, idle_energy.cost_per_kwh);

    let run_start = Instant::now();
    let mut results = Vec::new();
    let mut task_energies = Vec::new();
    let mut served_slots = BTreeSet::new();
    let mut run_cost_usd = 0.0f64;
    let mut budget_halted = false;
    let mut effective_effort = cfg.effort.clone();

    for (tier, task) in &tasks {
        let tid = task.get("id").and_then(Value::as_str).unwrap_or("");
        let category = task.get("category").and_then(Value::as_str).unwrap_or("");
        let prompt = task.get("prompt").and_then(Value::as_str).unwrap_or("");
        let tr = resolve_task_params(
            &TaskParamDefaults {
                max_tokens: cfg.max_tokens,
                max_tokens_explicit: cfg.max_tokens_explicit,
                effort: &cfg.effort,
                effort_explicit: cfg.effort_explicit,
            },
            cfg.profile_applied.as_ref(),
            tier,
            category,
            tid,
        );
        let task_max_rounds = if cfg.provider == "local" {
            tr.max_rounds
                .map_or(cfg.max_rounds, |mr| cfg.max_rounds.min(mr))
        } else {
            cfg.max_rounds
        };
        let prior_spend = read_ledger_spend(cfg.ledger_path.as_deref()).max(run_cost_usd);
        if cfg.provider != "local" {
            let (halt, est_worst) = would_exceed_budget(
                prior_spend,
                cfg.budget_usd,
                prompt.len(),
                tr.max_tokens,
                rates,
            );
            if halt {
                eprintln!(
                    "bench-cloud: BUDGET HALT before {tid}: spent ${prior_spend:.4} + worst-case ${est_worst:.4} > limit ${:.2}",
                    cfg.budget_usd
                );
                budget_halted = true;
                break;
            }
        }

        let task_start = Instant::now();
        let energy_win = TaskEnergyWindow::start(
            &cfg.gateway_url,
            &energy_node,
            idle_energy.tare,
            Some(eff_kwh),
            1000,
            idle_energy.available,
        );

        let mut messages = vec![json!({"role": "user", "content": prompt})];
        let (mut passed, mut passed_fp, mut escalated, mut think_est) =
            (false, false, false, false);
        let mut rounds = 0usize;
        let mut last_err = String::new();
        let (mut fp_in, mut fp_out, mut fp_vis, mut fp_thk, mut fp_ch) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        let (mut rt_in, mut rt_out, mut rt_vis, mut rt_thk) = (0u64, 0u64, 0u64, 0u64);
        let (mut cl_in, mut cl_out, mut cl_vis, mut cl_thk, mut cl_ch) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut task_cost = 0.0f64;
        let (
            mut first_ttft,
            mut first_vis_ttft,
            mut first_tps,
            mut first_ov_tps,
            mut first_vis_tps,
        ) = (0.0, 0.0, 0.0, 0.0, 0.0);
        let mut first_slot: Option<String> = None;

        for round in 1..=task_max_rounds {
            if round > 1 && cfg.provider != "local" {
                let cur_spend = read_ledger_spend(cfg.ledger_path.as_deref()).max(run_cost_usd);
                let msg_chars: usize = messages
                    .iter()
                    .map(|m| m["content"].as_str().map_or(0, str::len))
                    .sum();
                let (halt, est_worst) =
                    would_exceed_budget(cur_spend, cfg.budget_usd, msg_chars, tr.max_tokens, rates);
                if halt {
                    eprintln!(
                        "bench-cloud: BUDGET HALT before {tid} round {round}: spent ${cur_spend:.4} + worst-case ${est_worst:.4} > limit ${:.2}",
                        cfg.budget_usd
                    );
                    budget_halted = true;
                    break;
                }
            }
            rounds = round;
            let res = match call_provider(&ProviderCallOpts {
                provider: &cfg.provider,
                gateway_url: &cfg.gateway_url,
                gemini_base_url: None,
                api_key_override: None,
                model: &cfg.model,
                messages: &messages,
                max_tokens: tr.max_tokens,
                effort: &tr.effort,
                task_id: tid,
                profile_header: if cfg.use_profile { &cfg.posture } else { "off" },
                task_kind: tr.task_kind,
            }) {
                Ok(r) => r,
                Err(e) => {
                    last_err = format!("api error: {e}");
                    break;
                }
            };
            if cfg.provider == "local" {
                if let Err(slot_err) =
                    assert_expected_slot(&cfg.expect_slot, res.served_slot.as_deref())
                {
                    release_local_task(&cfg.gateway_url, tid);
                    eprintln!("bench-cloud: fatal: {slot_err}");
                    return 1;
                }
                if let Some(s) = &res.served_slot {
                    served_slots.insert(s.clone());
                    if round == 1 {
                        first_slot = Some(s.clone());
                    }
                }
            }
            effective_effort = res.effective_effort.clone();
            if res.thinking_estimated {
                think_est = true;
            }
            let call_cost = compute_cost_usd(
                res.input_tokens,
                res.cached_tokens,
                res.billed_output_tokens,
                rates,
            );
            task_cost += call_cost;
            run_cost_usd += call_cost;
            if cfg.provider != "local" {
                append_ledger(
                    cfg.ledger_path.as_deref(),
                    &json!({
                        "ts": clock::utc_now_iso(),
                        "provider": cfg.provider,
                        "model": cfg.model,
                        "task": tid,
                        "round": round,
                        "cost_usd": call_cost,
                        "input_tokens": res.input_tokens,
                        "billed_output_tokens": res.billed_output_tokens,
                    }),
                );
            }
            if round == 1 {
                first_ttft = res.ttft_ms;
                first_vis_ttft = res.ttft_visible_ms;
                first_tps = res.predicted_tps.unwrap_or(res.eff_tok_per_sec);
                first_ov_tps = res.overall_tok_per_sec;
                first_vis_tps = res.visible_stream_tok_per_sec;
            }
            if cfg.provider == "local" {
                if round == 1 {
                    fp_in += res.input_tokens;
                    fp_out += res.billed_output_tokens;
                    fp_vis += res.visible_output_tokens;
                    fp_thk += res.thinking_tokens;
                    fp_ch += res.cached_tokens;
                } else {
                    rt_in += res.input_tokens;
                    rt_out += res.billed_output_tokens;
                    rt_vis += res.visible_output_tokens;
                    rt_thk += res.thinking_tokens;
                }
            } else {
                cl_in += res.input_tokens;
                cl_out += res.billed_output_tokens;
                cl_vis += res.visible_output_tokens;
                cl_thk += res.thinking_tokens;
                cl_ch += res.cached_tokens;
            }
            let v = verify_task(task, &res.text, Some(&workdir.path.join(tid)));
            if v.ok {
                passed = true;
                if round == 1 {
                    passed_fp = true;
                }
                last_err.clear();
                break;
            }
            last_err = v.error;
            messages.push(json!({"role": "assistant", "content": res.text}));
            messages.push(json!({
                "role": "user",
                "content": format!("Verification failed:\n{last_err}\nFix the issue and return ONLY the corrected output."),
            }));
        }

        if cfg.provider == "local" {
            release_local_task(&cfg.gateway_url, tid);
        }
        let task_en = energy_win.finish(fp_out + rt_out);
        if let Some(te) = &task_en {
            task_energies.push(te.clone());
        }

        if cfg.arm == "hybrid"
            && !passed
            && !cfg.escalate_provider.is_empty()
            && !cfg.escalate_model.is_empty()
        {
            let esc_prompt = format!(
                "{prompt}\n\nLocal iterate attempt failed deterministic verification with:\n{last_err}\nProvide ONLY the fixed final answer."
            );
            let er = resolve_task_params(
                &TaskParamDefaults {
                    max_tokens: cfg
                        .escalate_profile
                        .as_ref()
                        .and_then(|p| p.max_tokens)
                        .unwrap_or(8192),
                    max_tokens_explicit: false,
                    effort: &cfg.escalate_effort,
                    effort_explicit: cfg.escalate_effort_explicit,
                },
                cfg.escalate_profile.as_ref(),
                tier,
                category,
                tid,
            );
            let cur_spend = read_ledger_spend(cfg.ledger_path.as_deref()).max(run_cost_usd);
            let (esc_halt, esc_worst) = would_exceed_budget(
                cur_spend,
                cfg.budget_usd,
                esc_prompt.len(),
                er.max_tokens,
                esc_rates,
            );
            if esc_halt {
                eprintln!(
                    "bench-cloud: BUDGET HALT before hybrid escalation on {tid}: spent ${cur_spend:.4} + worst-case ${esc_worst:.4} > limit ${:.2}",
                    cfg.budget_usd
                );
                budget_halted = true;
            } else {
                escalated = true;
                let esc_id = format!("{tid}-esc");
                match call_provider(&ProviderCallOpts {
                    provider: &cfg.escalate_provider,
                    gateway_url: &cfg.gateway_url,
                    gemini_base_url: None,
                    api_key_override: None,
                    model: &cfg.escalate_model,
                    messages: &[json!({"role": "user", "content": esc_prompt})],
                    max_tokens: er.max_tokens,
                    effort: &er.effort,
                    task_id: &esc_id,
                    profile_header: "off",
                    task_kind: er.task_kind,
                }) {
                    Ok(eres) => {
                        let esc_cost = compute_cost_usd(
                            eres.input_tokens,
                            eres.cached_tokens,
                            eres.billed_output_tokens,
                            esc_rates,
                        );
                        task_cost += esc_cost;
                        run_cost_usd += esc_cost;
                        append_ledger(
                            cfg.ledger_path.as_deref(),
                            &json!({
                                "ts": clock::utc_now_iso(),
                                "provider": cfg.escalate_provider,
                                "model": cfg.escalate_model,
                                "task": esc_id,
                                "round": 1,
                                "cost_usd": esc_cost,
                                "input_tokens": eres.input_tokens,
                                "billed_output_tokens": eres.billed_output_tokens,
                            }),
                        );
                        cl_in += eres.input_tokens;
                        cl_out += eres.billed_output_tokens;
                        cl_vis += eres.visible_output_tokens;
                        cl_thk += eres.thinking_tokens;
                        cl_ch += eres.cached_tokens;
                        let ev = verify_task(task, &eres.text, Some(&workdir.path.join(&esc_id)));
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
        }

        let wall_ms = task_start.elapsed().as_millis() as u64;
        let mut row = json!({
            "id": tid,
            "tier": tier,
            "category": category,
            "passed": passed,
            "passed_first_pass": passed_fp,
            "escalated": escalated,
            "rounds": rounds,
            "ttft_ms": first_ttft,
            "ttft_visible_ms": first_vis_ttft,
            "eff_tok_per_sec": first_tps,
            "overall_tok_per_sec": first_ov_tps,
            "visible_stream_tok_per_sec": first_vis_tps,
            "wall_ms": wall_ms,
            "local_fp_in": fp_in,
            "local_fp_out": fp_out,
            "local_fp_visible": fp_vis,
            "local_fp_thinking": fp_thk,
            "local_fp_cached": fp_ch,
            "local_retry_in": rt_in,
            "local_retry_out": rt_out,
            "local_retry_visible": rt_vis,
            "local_retry_thinking": rt_thk,
            "cloud_in": cl_in,
            "cloud_out": cl_out,
            "cloud_visible": cl_vis,
            "cloud_thinking": cl_thk,
            "cloud_cached": cl_ch,
            "thinking_estimated": think_est,
            "cost_usd": round4(task_cost),
            "error": last_err,
        });
        if let Some(s) = first_slot {
            row["served_slot"] = json!(s);
        }
        if let Some(te) = task_en {
            row["mean_wall_w"] = json!(te.mean_wall_w);
            row["active_wall_w"] = json!(te.active_wall_w);
            row["wall_joules"] = json!(te.wall_joules);
            row["wall_wh"] = json!(te.wall_wh);
            row["active_wall_wh"] = json!(te.active_wall_wh);
            if let Some(eu) = te.electricity_cost_usd {
                row["electricity_cost_usd"] = json!(eu);
            }
        }
        results.push(row);
        if budget_halted {
            break;
        }
    }

    drop(workdir);
    let total_wall_ms = run_start.elapsed().as_millis() as u64;
    let sum_u = |keys: &[&str]| -> u64 {
        results
            .iter()
            .map(|r| {
                keys.iter()
                    .filter_map(|k| r.get(*k).and_then(Value::as_u64))
                    .sum::<u64>()
            })
            .sum()
    };
    let local_out = sum_u(&["local_fp_out", "local_retry_out"]);
    let mut summary_map = Map::new();
    summary_map.insert("combined".into(), summarize_tier(&results, None));
    summary_map.insert("routine".into(), summarize_tier(&results, Some("routine")));
    summary_map.insert("hard".into(), summarize_tier(&results, Some("hard")));
    summary_map.insert("total_rounds".into(), json!(sum_u(&["rounds"])));
    summary_map.insert(
        "retry_rounds".into(),
        json!(results
            .iter()
            .filter_map(|r| r["rounds"].as_u64())
            .map(|n| n.saturating_sub(1))
            .sum::<u64>()),
    );
    for (out_k, row_k) in [
        ("median_ttft_ms", "ttft_ms"),
        ("median_ttft_visible_ms", "ttft_visible_ms"),
        ("median_eff_tok_per_sec", "eff_tok_per_sec"),
        ("median_overall_tok_per_sec", "overall_tok_per_sec"),
        (
            "median_visible_stream_tok_per_sec",
            "visible_stream_tok_per_sec",
        ),
    ] {
        let vals: Vec<f64> = results.iter().filter_map(|r| r[row_k].as_f64()).collect();
        summary_map.insert(out_k.into(), json!(median_f64(&vals)));
    }
    summary_map.insert("total_wall_ms".into(), json!(total_wall_ms));
    summary_map.insert(
        "tokens_in".into(),
        json!(sum_u(&["local_fp_in", "local_retry_in", "cloud_in"])),
    );
    summary_map.insert(
        "tokens_out_total".into(),
        json!(sum_u(&["local_fp_out", "local_retry_out", "cloud_out"])),
    );
    summary_map.insert(
        "tokens_visible".into(),
        json!(sum_u(&[
            "local_fp_visible",
            "local_retry_visible",
            "cloud_visible"
        ])),
    );
    summary_map.insert(
        "tokens_thinking".into(),
        json!(sum_u(&[
            "local_fp_thinking",
            "local_retry_thinking",
            "cloud_thinking"
        ])),
    );
    summary_map.insert(
        "thinking_estimated".into(),
        json!(results.iter().any(|r| r["thinking_estimated"] == true)),
    );
    summary_map.insert("total_cost_usd".into(), json!(round4(run_cost_usd)));
    for (k, v) in summarize_run_energy(
        &task_energies,
        idle_energy.tare,
        local_out,
        Some(eff_kwh),
        Some(kwh_source),
    ) {
        summary_map.insert(k, v);
    }

    let profile_applied_val = cfg
        .profile_applied
        .as_ref()
        .map(|p| json!({"pattern": p.pattern, "posture": p.posture}))
        .unwrap_or(Value::Null);
    let mut report = json!({
        "arm": cfg.arm,
        "provider": cfg.provider,
        "model": cfg.model,
        "escalate_provider": if cfg.escalate_provider.is_empty() { Value::Null } else { json!(cfg.escalate_provider) },
        "escalate_model": if cfg.escalate_model.is_empty() { Value::Null } else { json!(cfg.escalate_model) },
        "suite": cfg.suite,
        "effort_requested": cfg.effort,
        "effort_effective": effective_effort,
        "max_rounds": cfg.max_rounds,
        "max_tokens": cfg.max_tokens,
        "profile_applied": profile_applied_val,
        "rates_usd_per_1m": {"input": rates.in_rate, "output": rates.out_rate},
        "measured_at": clock::utc_now_iso(),
        "budget_halted": budget_halted,
        "summary": Value::Object(summary_map),
        "tasks": results,
    });
    if !cfg.label_tag.is_empty() {
        report["label_tag"] = json!(cfg.label_tag);
    }
    if !cfg.expect_slot.is_empty() {
        report["expected_slot"] = json!(cfg.expect_slot);
    }
    if !served_slots.is_empty() {
        report["served_slots"] = json!(served_slots.into_iter().collect::<Vec<_>>());
    }

    let rendered = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into());
    if let Some(op) = &cfg.out_path {
        if let Some(parent) = op.parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Err(e) = fs::create_dir_all(parent) {
                eprintln!("bench-cloud: cannot create {}: {e}", parent.display());
                return 1;
            }
        }
        if let Err(e) = fs::write(op, format!("{rendered}\n")) {
            eprintln!("bench-cloud: cannot write {}: {e}", op.display());
            return 1;
        }
    }
    println!("{rendered}");
    if budget_halted {
        3
    } else {
        0
    }
}
