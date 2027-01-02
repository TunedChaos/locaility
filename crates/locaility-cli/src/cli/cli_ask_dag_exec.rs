// crates/locaility-cli/src/cli/cli_ask_dag_exec.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Concurrent `tokio::JoinSet` DAG wave scheduler and HTTP step runner for
//! `crate::cli_ask::dag`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::time::Instant;

use serde_json::{json, Value};
use tokio::task::JoinSet;

use super::{
    mark_skipped, plan_batch, release_batch, resp_header_str, validate_dag, DagExecContext,
    DagRunReport, DagSpec, DagStep, DagStepOutcome,
};
use crate::cli_ask::parse::{
    new_task_id, read_text, resolve_step_model, system_text, task_headers,
};
use crate::cli_ask::{split_think, strip_json_fence, DEFAULT_MAX_TOKENS, TIMEOUT_S};
use crate::cli_use::gateway_url;
use crate::config::Config;
use crate::http_client;
use crate::placement::PlacementPlan;
use crate::runtime::NativeRuntime;
use crate::selector::{self, Tier};

#[allow(clippy::too_many_arguments)]
async fn run_single_step(
    endpoint: String,
    gw: bool,
    batch_id: String,
    step: DagStep,
    api_model: String,
    target_node: Option<String>,
    target_slot: Option<String>,
    allow_downgrade: bool,
    parent_outputs: BTreeMap<String, (String, String, String)>,
    ctx: DagExecContext,
    state_dir: std::path::PathBuf,
    cfg: Config,
) -> DagStepOutcome {
    let t0 = Instant::now();
    let mut step_files = ctx.shared_files_txt.clone();
    for f in &step.files {
        match read_text(f, "file") {
            Ok(txt) => {
                step_files.push_str(&format!("--- file: {f} ---\n{txt}\n--- end file ---\n\n"))
            }
            Err(e) => {
                return DagStepOutcome {
                    id: step.id,
                    status: "failed".into(),
                    model: api_model,
                    node: target_node.unwrap_or_default(),
                    slot: target_slot.unwrap_or_default(),
                    output: String::new(),
                    error: Some(e),
                    do_not_retry: false,
                    latency_ms: 0,
                };
            }
        }
    }
    let sys_txt = match system_text(step.system.as_deref().or(ctx.shared_system.as_deref())) {
        Ok(s) => s,
        Err(e) => {
            return DagStepOutcome {
                id: step.id,
                status: "failed".into(),
                model: api_model,
                node: target_node.unwrap_or_default(),
                slot: target_slot.unwrap_or_default(),
                output: String::new(),
                error: Some(e),
                do_not_retry: false,
                latency_ms: 0,
            };
        }
    };

    let mut dep_block = String::new();
    for dep_id in &step.depends_on {
        if let Some((dep_model, dep_node, dep_out)) = parent_outputs.get(dep_id) {
            let where_label = if dep_node.is_empty() {
                dep_model.clone()
            } else {
                format!("{dep_model} on {dep_node}")
            };
            dep_block.push_str(&format!(
                "## Dependency {dep_id} ({where_label})\n{dep_out}\n\n"
            ));
        }
    }
    let input_block = ctx
        .task_input
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|t| format!("{}\n\n", t.trim()))
        .unwrap_or_default();
    let prompt_msg = if dep_block.is_empty() {
        format!("{step_files}{input_block}{}", step.prompt)
    } else {
        format!(
            "{step_files}{input_block}Upstream dependency outputs:\n{dep_block}Your instruction for step '{}':\n{}",
            step.id, step.prompt
        )
    };

    let mut msgs = Vec::new();
    if let Some(s) = sys_txt {
        msgs.push(json!({"role": "system", "content": s}));
    }
    msgs.push(json!({"role": "user", "content": prompt_msg}));

    let task_hint = step.task.as_deref().or(step.role.as_deref());
    let resolved_profile = crate::profiles::resolve_for_config(
        &cfg,
        Some(&state_dir),
        &api_model,
        task_hint,
        None,
        None,
    );
    let eff_max_tokens = step
        .max_tokens
        .or(ctx.default_max_tokens)
        .or_else(|| resolved_profile.params.max_tokens.map(u64::from))
        .unwrap_or(DEFAULT_MAX_TOKENS);
    let mut body = json!({
        "model": api_model,
        "messages": msgs,
        "max_tokens": eff_max_tokens,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    if let Some(t) = step
        .temp
        .or(ctx.default_temp)
        .or(resolved_profile.params.temperature)
    {
        body["temperature"] = json!(t);
    }
    if ctx.json_mode {
        body["response_format"] = json!({"type": "json_object"});
    }

    let sub_task_id = format!("{batch_id}:{}", step.id);
    let mut hdrs = vec![
        ("Authorization", "Bearer local".to_string()),
        ("X-LOCAILITY-Agent", ctx.agent.clone()),
    ];
    if let Some(t) = &ctx.tag {
        hdrs.push(("X-LOCAILITY-Tag", t.clone()));
    }
    if let Some(tk) = task_hint {
        hdrs.push(("X-LOCAILITY-Task-Kind", tk.to_string()));
    }
    if gw {
        hdrs.extend(task_headers(&sub_task_id, 1, 1));
        if let Some(ref n) = target_node {
            hdrs.push(("X-LOCAILITY-Node", n.clone()));
        }
        if let Some(ref s) = target_slot {
            hdrs.push(("X-LOCAILITY-Slot", s.clone()));
        }
        if step.strict_pin {
            hdrs.push(("X-LOCAILITY-Pin-Mode", "strict".to_string()));
        }
        if allow_downgrade {
            hdrs.push(("X-LOCAILITY-Allow-Tier-Downgrade", "true".to_string()));
        }
    }

    let url = format!("{endpoint}/v1/chat/completions");
    let (status, res, resp_hdrs) =
        match crate::cli_ask::stream_http::post_chat_stream_or_json(&url, &hdrs, &body, TIMEOUT_S)
            .await
        {
            Ok(triple) => triple,
            Err(e) => {
                return DagStepOutcome {
                    id: step.id,
                    status: "failed".into(),
                    model: api_model,
                    node: target_node.unwrap_or_default(),
                    slot: target_slot.unwrap_or_default(),
                    output: String::new(),
                    error: Some(e),
                    do_not_retry: false,
                    latency_ms: t0.elapsed().as_millis() as u64,
                };
            }
        };

    let actual_node = resp_header_str(&resp_hdrs, "x-locaility-node")
        .or(target_node)
        .unwrap_or_else(|| "local".to_string());
    let actual_slot = resp_header_str(&resp_hdrs, "x-locaility-slot")
        .or(target_slot)
        .unwrap_or_default();
    let actual_model = resp_header_str(&resp_hdrs, "x-locaility-model").unwrap_or(api_model);

    if let Some(reason) = http_client::cancelled_prompt_reason(status, &resp_hdrs, &res) {
        return DagStepOutcome {
            id: step.id,
            status: "cancelled".into(),
            model: actual_model,
            node: actual_node,
            slot: actual_slot,
            output: String::new(),
            error: Some(format!("prompt_cancelled_by_user ({reason})")),
            do_not_retry: true,
            latency_ms: t0.elapsed().as_millis() as u64,
        };
    }
    if status >= 400 || res.get("error").is_some_and(|v| !v.is_null()) {
        let msg = res
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("HTTP {status}: {res}"));
        return DagStepOutcome {
            id: step.id,
            status: "failed".into(),
            model: actual_model,
            node: actual_node,
            slot: actual_slot,
            output: String::new(),
            error: Some(msg),
            do_not_retry: false,
            latency_ms: t0.elapsed().as_millis() as u64,
        };
    }

    let raw_content = res
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (mut answer, _) = split_think(raw_content);
    if ctx.json_mode {
        answer = strip_json_fence(&answer);
    }
    if answer.is_empty() {
        return DagStepOutcome {
            id: step.id,
            status: "failed".into(),
            model: actual_model,
            node: actual_node,
            slot: actual_slot,
            output: String::new(),
            error: Some("empty answer".into()),
            do_not_retry: false,
            latency_ms: t0.elapsed().as_millis() as u64,
        };
    }

    DagStepOutcome {
        id: step.id,
        status: "ok".into(),
        model: actual_model,
        node: actual_node,
        slot: actual_slot,
        output: answer,
        error: None,
        do_not_retry: false,
        latency_ms: t0.elapsed().as_millis() as u64,
    }
}

pub async fn execute_dag(
    cfg: &Config,
    rt: &NativeRuntime,
    gw: bool,
    state_dir: &Path,
    mut spec: DagSpec,
    ctx: DagExecContext,
) -> Result<DagRunReport, String> {
    validate_dag(&mut spec)?;
    let started = Instant::now();
    let batch_id = spec
        .task_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| new_task_id("batch"));

    let root_count = spec
        .steps
        .iter()
        .filter(|s| s.depends_on.is_empty())
        .count();
    let plan = if gw && (root_count >= 2 || spec.steps.len() >= 2) {
        plan_batch(cfg, &batch_id, &spec).await
    } else {
        None
    };

    let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut remaining: HashMap<String, usize> = HashMap::new();
    for step in &spec.steps {
        remaining.insert(step.id.clone(), step.depends_on.len());
        for dep in &step.depends_on {
            children
                .entry(dep.clone())
                .or_default()
                .push(step.id.clone());
        }
    }

    let mut outcomes: HashMap<String, DagStepOutcome> = HashMap::new();
    let mut skipped: BTreeSet<String> = BTreeSet::new();
    let mut spawned: BTreeSet<String> = BTreeSet::new();
    let mut cancelled = false;
    let mut do_not_retry = false;
    let mut halt_spawning = false;
    let mut set: JoinSet<DagStepOutcome> = JoinSet::new();

    for idx in 0..spec.steps.len() {
        if spec.steps[idx].depends_on.is_empty() {
            spawn_one(
                idx,
                &spec,
                plan.as_ref(),
                cfg,
                rt,
                gw,
                state_dir,
                &batch_id,
                &ctx,
                &outcomes,
                &children,
                &mut spawned,
                &mut skipped,
                &mut set,
            )
            .await;
        }
    }

    while let Some(joined) = set.join_next().await {
        let outcome = match joined {
            Ok(o) => o,
            Err(e) => DagStepOutcome {
                id: String::new(),
                status: "cancelled".into(),
                model: String::new(),
                node: String::new(),
                slot: String::new(),
                output: String::new(),
                error: Some(format!("subtask aborted: {e}")),
                do_not_retry: false,
                latency_ms: 0,
            },
        };
        let ok = outcome.status == "ok";
        if outcome.status == "cancelled" {
            cancelled = true;
        }
        if outcome.do_not_retry {
            do_not_retry = true;
        }
        if !ok && spec.fail_fast && !halt_spawning {
            halt_spawning = true;
            set.abort_all();
        }
        let finished_id = outcome.id.clone();
        if !finished_id.is_empty() {
            outcomes.insert(finished_id.clone(), outcome);
        }
        if let Some(kids) = children.get(&finished_id).cloned() {
            for kid in kids {
                if ok && !halt_spawning {
                    if let Some(rem) = remaining.get_mut(&kid) {
                        *rem = rem.saturating_sub(1);
                        if *rem == 0 && !spawned.contains(&kid) && !skipped.contains(&kid) {
                            if let Some(k_idx) = spec.steps.iter().position(|s| s.id == kid) {
                                spawn_one(
                                    k_idx,
                                    &spec,
                                    plan.as_ref(),
                                    cfg,
                                    rt,
                                    gw,
                                    state_dir,
                                    &batch_id,
                                    &ctx,
                                    &outcomes,
                                    &children,
                                    &mut spawned,
                                    &mut skipped,
                                    &mut set,
                                )
                                .await;
                            }
                        }
                    }
                } else {
                    mark_skipped(&kid, &children, &mut skipped);
                }
            }
        }
    }

    if gw && plan.is_some() {
        release_batch(cfg, &batch_id).await;
    }

    let mut nodes = BTreeSet::new();
    let mut steps_out = Vec::with_capacity(spec.steps.len());
    for step in &spec.steps {
        let out = if let Some(o) = outcomes.remove(&step.id) {
            if !o.node.is_empty() {
                nodes.insert(o.node.clone());
            }
            o
        } else if skipped.contains(&step.id) {
            DagStepOutcome {
                id: step.id.clone(),
                status: "skipped_dependency_failed".into(),
                model: step.model.clone(),
                node: String::new(),
                slot: String::new(),
                output: String::new(),
                error: Some(
                    "skipped because an upstream dependency failed or was cancelled".into(),
                ),
                do_not_retry: false,
                latency_ms: 0,
            }
        } else {
            DagStepOutcome {
                id: step.id.clone(),
                status: "cancelled".into(),
                model: step.model.clone(),
                node: String::new(),
                slot: String::new(),
                output: String::new(),
                error: Some("aborted by fail_fast before completion".into()),
                do_not_retry: false,
                latency_ms: 0,
            }
        };
        steps_out.push(out);
    }

    let all_ok = steps_out.iter().all(|o| o.status == "ok");
    let exit_code = if do_not_retry {
        6
    } else if all_ok {
        0
    } else {
        4
    };
    Ok(DagRunReport {
        task_id: batch_id,
        ok: all_ok,
        cancelled,
        do_not_retry,
        exit_code,
        wall_ms: started.elapsed().as_millis() as u64,
        parallel_nodes_used: nodes.into_iter().collect(),
        steps: steps_out,
    })
}

#[allow(clippy::too_many_arguments)]
async fn spawn_one(
    idx: usize,
    spec: &DagSpec,
    plan: Option<&PlacementPlan>,
    cfg: &Config,
    rt: &NativeRuntime,
    gw: bool,
    state_dir: &Path,
    batch_id: &str,
    ctx: &DagExecContext,
    outcomes: &HashMap<String, DagStepOutcome>,
    children: &BTreeMap<String, Vec<String>>,
    spawned: &mut BTreeSet<String>,
    skipped: &mut BTreeSet<String>,
    set: &mut JoinSet<DagStepOutcome>,
) {
    let step = spec.steps[idx].clone();
    spawned.insert(step.id.clone());
    let assigned = plan.and_then(|p| p.assignments.iter().find(|a| a.subtask_id == step.id));
    let target_node = step
        .node
        .clone()
        .or_else(|| assigned.map(|a| a.node.clone()).filter(|s| !s.is_empty()));
    let target_slot = step
        .slot
        .clone()
        .or_else(|| assigned.map(|a| a.slot.clone()).filter(|s| !s.is_empty()));

    let (endpoint, api_model) = if gw {
        let model_for_gw = if selector::parse_auto_target(&step.model).is_some() {
            assigned
                .map(|a| a.model.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| step.model.clone())
        } else {
            step.model.clone()
        };
        (gateway_url(cfg), model_for_gw)
    } else {
        let tier = step.tier.as_deref().and_then(Tier::parse);
        let resolved = match resolve_step_model(
            cfg,
            rt,
            false,
            &step.model,
            step.task.as_deref().or(step.role.as_deref()),
            tier,
            spec.allow_swap,
        )
        .await
        {
            Ok(m) => m,
            Err(e) => {
                let sid = step.id.clone();
                if let Some(kids) = children.get(&sid) {
                    for kid in kids {
                        mark_skipped(kid, children, skipped);
                    }
                }
                set.spawn(async move {
                    DagStepOutcome {
                        id: sid,
                        status: "failed".into(),
                        model: step.model,
                        node: String::new(),
                        slot: String::new(),
                        output: String::new(),
                        error: Some(e),
                        do_not_retry: false,
                        latency_ms: 0,
                    }
                });
                return;
            }
        };
        let slot_name = cfg
            .slots
            .first()
            .map(|s| s.name.as_str())
            .unwrap_or("slot1");
        match rt.load_slot(&resolved, slot_name, false).await {
            Ok(t) => (
                t.url,
                t.api_model.unwrap_or_else(|| rt.api_model(&resolved)),
            ),
            Err(e) => {
                let sid = step.id.clone();
                if let Some(kids) = children.get(&sid) {
                    for kid in kids {
                        mark_skipped(kid, children, skipped);
                    }
                }
                set.spawn(async move {
                    DagStepOutcome {
                        id: sid,
                        status: "failed".into(),
                        model: resolved,
                        node: String::new(),
                        slot: String::new(),
                        output: String::new(),
                        error: Some(format!("could not load model: {e}")),
                        do_not_retry: false,
                        latency_ms: 0,
                    }
                });
                return;
            }
        }
    };

    let mut parent_outputs = BTreeMap::new();
    for dep in &step.depends_on {
        if let Some(o) = outcomes.get(dep) {
            parent_outputs.insert(
                dep.clone(),
                (o.model.clone(), o.node.clone(), o.output.clone()),
            );
        }
    }

    set.spawn(run_single_step(
        endpoint,
        gw,
        batch_id.to_string(),
        step,
        api_model,
        target_node,
        target_slot,
        spec.allow_tier_downgrade,
        parent_outputs,
        ctx.clone(),
        state_dir.to_path_buf(),
        cfg.clone(),
    ));
}
