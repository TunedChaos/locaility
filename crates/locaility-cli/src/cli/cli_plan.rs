// crates/locaility-cli/src/cli/cli_plan.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native CLI helpers for `llm-use pick --plan` (issue #30) and
//! `llm-use plan-task` (issue #48).

use std::path::Path;

use serde_json::{json, Value};

use crate::cli_use::{admin_headers, collect_slot_snapshots, gateway_url, take_opt};
use crate::config::Config;
use crate::http_client;
use crate::placement::{compute_placement, NodeProfile, PlacementRequest, SubtaskSpec};
use crate::runtime::{self, NativeRuntime};
use crate::selector::{self, PickRequest, Tier};
use crate::strategy::{select_plan, PlanRequest};
use crate::strategy_history::load_model_perf_from_state_dir;

/// Execute `llm-use pick [TASK] [--tier ...] [--allow-swap] [--plan]
/// [--prompt TEXT] [--ctx N] [--subtasks A,B] [--allow-chain] [--json]`.
pub(crate) async fn cmd_pick(
    mut argv: Vec<String>,
    cfg: &Config,
    rt: &NativeRuntime,
    gw: bool,
    state_dir: &Path,
) -> i32 {
    let allow_swap = argv.iter().any(|a| a == "--allow-swap");
    let allow_chain = argv.iter().any(|a| a == "--allow-chain");
    let plan_mode = argv.iter().any(|a| a == "--plan");
    let explain_mode = argv.iter().any(|a| a == "--explain");
    let json_out = argv.iter().any(|a| a == "--json");

    let tier_opt = match take_opt(&mut argv, "--tier") {
        Ok(Some(raw)) => match Tier::parse(&raw) {
            Some(t) => Some(t),
            None => {
                eprintln!("llm-use: invalid --tier '{raw}' (use small, medium, or large)");
                return 2;
            }
        },
        Ok(None) => None,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    let prompt_opt = match take_opt(&mut argv, "--prompt") {
        Ok(v) => v,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    let harness_opt = match take_opt(&mut argv, "--harness") {
        Ok(v) => v,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    let min_ctx = match take_opt(&mut argv, "--ctx") {
        Ok(Some(raw)) => match raw.parse::<usize>() {
            Ok(n) => Some(n),
            Err(_) => {
                eprintln!("llm-use: invalid --ctx '{raw}'");
                return 2;
            }
        },
        Ok(None) => None,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    let subtasks_raw = match take_opt(&mut argv, "--subtasks") {
        Ok(v) => v,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    let urgency = match take_opt(&mut argv, "--urgency") {
        Ok(Some(raw)) => match crate::config::RequestUrgency::parse(&raw) {
            Some(u) => Some(u),
            None => {
                eprintln!(
                    "llm-use: invalid --urgency '{raw}' (use interactive, normal, or background)"
                );
                return 2;
            }
        },
        Ok(None) => None,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    let optimize = match take_opt(&mut argv, "--optimize") {
        Ok(Some(raw)) => match crate::config::OptimizationProfile::parse(&raw) {
            Some(p) => Some(p),
            None => {
                eprintln!(
                    "llm-use: invalid --optimize '{raw}' (use accuracy, speed, cost, balanced, or eco)"
                );
                return 2;
            }
        },
        Ok(None) => None,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    let max_latency_s = match take_opt(&mut argv, "--max-latency-s") {
        Ok(Some(raw)) => match raw.parse::<f64>() {
            Ok(v) if v.is_finite() && v > 0.0 => Some(v),
            _ => {
                eprintln!("llm-use: invalid --max-latency-s '{raw}'");
                return 2;
            }
        },
        Ok(None) => None,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    let subtasks: Vec<String> = subtasks_raw
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let task = argv.iter().skip(1).find(|a| !a.starts_with("--")).cloned();
    let snaps = collect_slot_snapshots(cfg, rt, gw).await;
    let history = load_model_perf_from_state_dir(state_dir);

    if explain_mode {
        let exp = crate::bandit_rightsize::explain_decision(
            cfg,
            &snaps,
            state_dir,
            prompt_opt.as_deref().unwrap_or(""),
            task.as_deref(),
            tier_opt,
            urgency,
            optimize,
            allow_swap,
        );
        if json_out {
            println!("{}", serde_json::to_string_pretty(&exp).unwrap_or_default());
        } else {
            println!(
                "decision: {} (task={}, tier={}, floor={:.0}%, source={})",
                exp.selected_model.as_deref().unwrap_or("none"),
                exp.inferred_task,
                exp.inferred_tier,
                exp.quality_floor * 100.0,
                exp.routing_source
            );
            println!("  reason: {}", exp.reason);
            if let Some(ref crit) = exp.recommended_critic {
                println!(
                    "  critic: {} ({})",
                    crit,
                    exp.critic_independence
                        .as_deref()
                        .unwrap_or("distinct_checkpoint")
                );
            }
            for a in &exp.arms {
                println!(
                    "  - {:<16} node={:<12} tier={:<6} act={:>4.1}G  qual={:<20} mean={:.0}% lcb={:.0}% {:>5.1} tok/s swap={:.1}s cost=${:.4}{}",
                    a.model,
                    a.node,
                    a.model_tier,
                    a.active_compute_gib,
                    if a.qualifies { "yes" } else { a.qualify_note.as_str() },
                    a.posterior_mean * 100.0,
                    a.posterior_lcb * 100.0,
                    a.est_tok_s,
                    a.t_swap_s,
                    a.expected_cost_usd,
                    if a.selected { " [SELECTED]" } else { "" }
                );
            }
        }
        return if exp.selected_model.is_some() { 0 } else { 2 };
    }

    if plan_mode || allow_chain || !subtasks.is_empty() || prompt_opt.is_some() {
        let req = PlanRequest {
            task,
            tier: tier_opt,
            prompt: prompt_opt.unwrap_or_default(),
            min_context: min_ctx,
            allow_swap,
            allow_chain,
            require_downloaded: true,
            subtasks,
            step: None,
            steps_declared: None,
            memory_budget_gib: None,
            history: (!history.is_empty()).then_some(history),
            urgency,
            max_latency_s,
            optimize,
        };
        return match select_plan(cfg, &snaps, &runtime::is_downloaded, &req) {
            Ok(mut plan) => {
                crate::harness::auto_select::enrich_plan_steps(
                    &mut plan,
                    cfg,
                    &snaps,
                    state_dir,
                    harness_opt.as_deref(),
                );
                if json_out {
                    println!("{}", serde_json::to_string(&plan).unwrap_or_default());
                } else {
                    let trig_tag = plan
                        .audit_trigger
                        .as_deref()
                        .map(|t| format!(", audit_trigger={t}"))
                        .unwrap_or_default();
                    println!(
                        "strategy: {} (task={}, tier={}, est={:.1}s{trig_tag})",
                        serde_json::to_value(plan.strategy)
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_else(|| "single-small".to_string()),
                        plan.inferred_task,
                        plan.inferred_tier.as_str(),
                        plan.estimated_latency_s
                    );
                    for s in &plan.steps {
                        let h_tag = s
                            .harness
                            .as_deref()
                            .map(|h| format!(", harness={h}"))
                            .unwrap_or_default();
                        let ind_tag = s
                            .critic_independence
                            .as_deref()
                            .map(|ind| format!(", independence={ind}"))
                            .unwrap_or_default();
                        println!(
                            "  - {}: {} (slot={}, node={}, device={}{h_tag}{ind_tag}) {}",
                            s.role,
                            s.model,
                            s.slot.as_deref().unwrap_or("none"),
                            s.node.as_deref().unwrap_or("local"),
                            s.device.as_deref().unwrap_or("gpu"),
                            s.rationale
                        );
                    }
                }
                0
            }
            Err(e) => {
                eprintln!("llm-use: {e}");
                2
            }
        };
    }

    let req = PickRequest {
        task,
        tier: tier_opt,
        allow_swap,
        require_downloaded: true,
        memory_budget_gib: None,
        min_context: min_ctx,
        history: (!history.is_empty()).then_some(history),
        urgency,
        max_latency_s,
        optimize,
        disable_downtier: false,
        ..PickRequest::default()
    };
    let bctx = selector::BanditContext {
        state_dir: Some(state_dir.to_path_buf()),
        ..selector::BanditContext::default()
    };
    match selector::select_model_with_bandit(cfg, &snaps, &runtime::is_downloaded, &req, &bctx) {
        Ok(mut pick) => {
            crate::harness::auto_select::attach_harness_to_pick(
                &mut pick,
                cfg,
                &snaps,
                state_dir,
                harness_opt.as_deref(),
                req.task.as_deref(),
                None,
                false,
            );
            if json_out {
                println!("{}", serde_json::to_string(&pick).unwrap_or_default());
            } else {
                println!("{}", pick.model);
            }
            0
        }
        Err(e) => {
            eprintln!("llm-use: {e}");
            2
        }
    }
}

fn parse_subtasks_arg(raw: &str) -> Result<Vec<SubtaskSpec>, String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        return serde_json::from_str::<Vec<SubtaskSpec>>(trimmed)
            .map_err(|e| format!("invalid --subtasks JSON array: {e}"));
    }
    let mut out = Vec::new();
    for (idx, item) in trimmed
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .enumerate()
    {
        let (role, model) = match item.split_once(':') {
            Some((r, m)) if !m.trim().is_empty() => (r.trim(), Some(m.trim().to_string())),
            _ => (item, None),
        };
        out.push(SubtaskSpec {
            id: format!("subtask-{}", idx + 1),
            role: role.to_string(),
            model,
            parallelizable: true,
            ..SubtaskSpec::default()
        });
    }
    Ok(out)
}

/// Execute `llm-use plan-task [--task T] [--subtasks JSON|role[:model],...]
/// [--task-id ID] [--allow-swap] [--allow-lan-stage] [--apply] [--ttl S]
/// [--release TASK_ID] [--json]`.
pub(crate) async fn cmd_plan_task(
    mut argv: Vec<String>,
    cfg: &Config,
    rt: &NativeRuntime,
    gw: bool,
) -> i32 {
    let allow_swap = argv.iter().any(|a| a == "--allow-swap");
    let allow_lan_stage = argv.iter().any(|a| a == "--allow-lan-stage");
    let allow_tier_downgrade = argv.iter().any(|a| a == "--allow-tier-downgrade");
    let apply = argv.iter().any(|a| a == "--apply");
    let json_out = argv.iter().any(|a| a == "--json");

    let release_id = match take_opt(&mut argv, "--release") {
        Ok(v) => v,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    if let Some(tid) = release_id {
        if !gw {
            eprintln!("llm-use: gateway is not up; cannot release placement lease '{tid}'");
            return 2;
        }
        let url = format!(
            "{}/admin/plan/{}/release",
            gateway_url(cfg),
            http_client::url_encode_component(&tid)
        );
        return match http_client::post_json(&url, &admin_headers(cfg), &json!({}), 30.0).await {
            Ok((200..=299, body)) => {
                if json_out {
                    println!("{}", serde_json::to_string(&body).unwrap_or_default());
                } else {
                    println!("released placement leases for task '{tid}'");
                }
                0
            }
            Ok((status, body)) => {
                eprintln!("llm-use: release failed (HTTP {status}): {body}");
                2
            }
            Err(e) => {
                eprintln!("llm-use: {e}");
                2
            }
        };
    }

    let task = take_opt(&mut argv, "--task").ok().flatten();
    let task_id = take_opt(&mut argv, "--task-id").ok().flatten();
    let ttl_s = match take_opt(&mut argv, "--ttl") {
        Ok(Some(raw)) => match raw.parse::<u64>() {
            Ok(v) => Some(v),
            Err(_) => {
                eprintln!("llm-use: invalid --ttl '{raw}'");
                return 2;
            }
        },
        Ok(None) => None,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    let subtasks = match take_opt(&mut argv, "--subtasks") {
        Ok(Some(raw)) => match parse_subtasks_arg(&raw) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("llm-use: {e}");
                return 2;
            }
        },
        Ok(None) => Vec::new(),
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };

    let req = PlacementRequest {
        task_id,
        task: task.or_else(|| argv.iter().skip(1).find(|a| !a.starts_with("--")).cloned()),
        subtasks,
        allow_swap,
        allow_lan_stage,
        allow_tier_downgrade,
        apply,
        ttl_s,
        overrides: None,
    };

    if gw {
        let url = format!("{}/admin/plan", gateway_url(cfg));
        let body_val = serde_json::to_value(&req).unwrap_or_else(|_| json!({}));
        return match http_client::post_json(&url, &admin_headers(cfg), &body_val, 60.0).await {
            Ok((200..=299, resp)) => {
                if json_out {
                    println!("{}", serde_json::to_string(&resp).unwrap_or_default());
                } else {
                    print_plan_human(resp.get("plan").unwrap_or(&resp));
                }
                0
            }
            Ok((status, resp)) => {
                eprintln!("llm-use: plan-task failed (HTTP {status}): {resp}");
                2
            }
            Err(e) => {
                eprintln!("llm-use: {e}");
                2
            }
        };
    }

    if apply {
        eprintln!("llm-use: --apply requires a running gateway");
        return 2;
    }
    let snaps = collect_slot_snapshots(cfg, rt, false).await;
    let profiles: Vec<NodeProfile> = cfg
        .nodes
        .iter()
        .map(|(name, ncfg)| {
            let gpu_b: f64 = snaps
                .iter()
                .filter(|s| s.norm_node() == name && !s.device.eq_ignore_ascii_case("cpu"))
                .map(|s| s.memory_gib)
                .sum();
            let cpu_b: f64 = snaps
                .iter()
                .filter(|s| s.norm_node() == name && s.device.eq_ignore_ascii_case("cpu"))
                .map(|s| s.memory_gib)
                .sum();
            NodeProfile {
                name: name.clone(),
                healthy: true,
                enabled: ncfg.enabled,
                cpu_count: 0,
                ram_total_gib: cpu_b,
                gpu_budget_gib: gpu_b,
                cpu_budget_gib: cpu_b,
                disk_free_gib: 100.0,
                disk_reserve_gib: 20.0,
                installed_models: crate::admin_plan::merge_remote_inventory(
                    cfg, name, &snaps, None,
                ),
                throughput: Vec::new(),
            }
        })
        .collect();
    match compute_placement(cfg, &snaps, &profiles, &req) {
        Ok(plan) => {
            if json_out {
                println!("{}", serde_json::to_string(&plan).unwrap_or_default());
            } else {
                print_plan_human(&serde_json::to_value(&plan).unwrap_or_default());
            }
            0
        }
        Err(e) => {
            eprintln!("llm-use: {e}");
            2
        }
    }
}

fn print_plan_human(plan: &Value) {
    println!(
        "mode: {}  split: {}  parallel_slots: {}  est_speedup: {}x",
        plan["mode"].as_str().unwrap_or("single-device"),
        plan["split_strategy"].as_str().unwrap_or("single-slot"),
        plan["parallel_slots_used"].as_u64().unwrap_or(0),
        plan["estimated_speedup"].as_f64().unwrap_or(1.0),
    );
    if let Some(arr) = plan["assignments"].as_array() {
        for a in arr {
            println!(
                "  - {} ({}): {} -> {} [{} / {}] action={} ({})",
                a["subtask_id"].as_str().unwrap_or(""),
                a["role"].as_str().unwrap_or(""),
                a["model"].as_str().unwrap_or(""),
                a["slot"].as_str().unwrap_or(""),
                a["node"].as_str().unwrap_or("local"),
                a["device"].as_str().unwrap_or("gpu"),
                a["action"].as_str().unwrap_or(""),
                a["reason"].as_str().unwrap_or(""),
            );
        }
    }
    if let Some(arr) = plan["download_approvals_required"].as_array() {
        for d in arr {
            println!(
                "  ! download approval required: {} on {} ({:.1} GiB; {})",
                d["model"].as_str().unwrap_or(""),
                d["target_node"].as_str().unwrap_or("local"),
                d["estimated_download_gib"].as_f64().unwrap_or(0.0),
                d["reason"].as_str().unwrap_or(""),
            );
        }
    }
}
