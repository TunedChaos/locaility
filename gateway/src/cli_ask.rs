// gateway/src/cli_ask.rs
//! Native Rust `llm-ask` CLI: single prompts, `--then` / `chain` pipelines, `skip`, `cloud`, and `usage`.

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{json, Value};

use crate::cli_usage::{cmd_cloud, cmd_skip, cmd_usage};
use crate::cli_use;
use crate::clock;
use crate::config::Config;
use crate::http_client;
use crate::runtime::NativeRuntime;
use crate::selector::{self, Tier};
use crate::strategy::{self, PlanRequest};
use crate::strategy_history;
use crate::usage::{UsageDb, UsageRecord};

const DEFAULT_MAX_TOKENS: u64 = 8192;
const TIMEOUT_S: f64 = 1800.0;

const USAGE: &str = "llm-ask: send a prompt to the LOCAL model server and print only the answer.

  llm-ask MODEL|auto[:TASK] [-s system|@file] [-f file]... [-t max_tokens] [--temp X] [--json]
          [--task TASK] [--tier small|medium|large] [--node NODE] [--slot SLOT] [--strict-pin]
          [--allow-swap] [--plan] [--allow-chain] [--agent NAME] [--show-thinking] [--tag label]
          [--down] [--notify-url URL] [--on-done CMD] [--then MODEL \"instruction\"]... \"prompt\"
  llm-ask batch [--task-id ID] --subtask SPEC [--subtask SPEC]... [options]
  llm-ask chain SPEC.json [options] [\"task input\"]
  llm-ask skip --agent NAME --reason REASON [--tag label]
  llm-ask cloud --agent NAME --task-id T --tokens-in N --tokens-out M [--cached N] [--model M] [--tag label] [--reason R]
  llm-ask usage [--since 7d] [--days N]

--agent NAME tags requests as the calling agent (X-LOCAILITY-Agent header); falls back to LOCAILITY_AGENT, then llm-ask.
--notify-url URL POSTs task outcome on completion; --on-done CMD runs a shell hook with LOCAILITY_TASK_* env vars.";

#[path = "cli_ask_dag.rs"]
pub mod dag;
#[path = "cli_ask_parse.rs"]
mod parse;
#[path = "cli_ask_http.rs"]
pub(crate) mod stream_http;

#[cfg(test)]
pub(crate) use parse::parse_ask_args;
#[cfg(not(test))]
use parse::parse_ask_args;
use parse::{
    new_task_id, read_prompt, read_text, resolve_agent, resolve_step_model,
    resolve_step_model_pair, system_text, task_headers,
};
pub use parse::{split_think, strip_json_fence};

struct Step {
    model: String,
    prompt: String,
    system: Option<String>,
    max_tokens: Option<u64>,
    temp: Option<f64>,
    role_tag: Option<String>,
}

pub async fn run(argv: Vec<String>, default_state_dir: PathBuf) -> i32 {
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return 0;
    }
    let db = match UsageDb::new(&default_state_dir) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("llm-ask: {e}");
            return 2;
        }
    };
    if argv[0] == "skip" {
        return cmd_skip(&argv[1..], &db);
    }
    if argv[0] == "cloud" {
        return cmd_cloud(&argv[1..], &db);
    }
    if argv[0] == "usage" {
        return cmd_usage(&argv[1..], &db);
    }
    if argv[0] == "batch" {
        return dag::cmd_batch(&argv[1..], &default_state_dir).await;
    }
    let is_chain = argv[0] == "chain";
    let slice = if is_chain { &argv[1..] } else { &argv[..] };
    let opts = match parse_ask_args(slice) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("llm-ask: {e}");
            return 2;
        }
    };
    if is_chain && !opts.then_steps.is_empty() {
        eprintln!("llm-ask: --then cannot be combined with a chain spec");
        return 2;
    }
    // Issue #19: tag requests with the calling agent (flag, env, or default).
    let agent = resolve_agent(opts.agent.as_deref(), "llm-ask");
    let cfg = match Config::load(&default_state_dir.join("config.json")) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("llm-ask: {e}");
            return 2;
        }
    };
    let rt = NativeRuntime::new(cfg.clone(), default_state_dir.clone());
    let gw = cli_use::gateway_is_up(&cfg).await;
    if !gw && opts.notify_url.is_some() {
        eprintln!("llm-ask: --notify-url ignored: gateway is not up");
    }

    let (steps, task_input) = if is_chain {
        let Ok(raw) = read_text(&opts.target, "chain spec") else {
            eprintln!("llm-ask: cannot read chain spec {}", opts.target);
            return 2;
        };
        let Ok(spec) = serde_json::from_str::<Value>(&raw) else {
            eprintln!("llm-ask: chain spec is not valid JSON");
            return 2;
        };
        let ti = read_prompt(opts.prompt.as_deref(), false).unwrap_or(None);
        if dag::is_dag_spec(&spec) {
            return dag::cmd_dag_value(spec, &opts, &agent, &cfg, &rt, gw, &default_state_dir, ti)
                .await;
        }
        let Some(arr) = spec
            .get("steps")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        else {
            eprintln!("llm-ask: chain spec needs a non-empty \"steps\" list");
            return 2;
        };
        let mut out = Vec::new();
        for s in arr {
            let m = s.get("model").and_then(Value::as_str).unwrap_or("");
            let p = s.get("prompt").and_then(Value::as_str).unwrap_or("");
            if m.is_empty() || p.trim().is_empty() {
                eprintln!("llm-ask: chain step needs string fields \"model\" and \"prompt\"");
                return 2;
            }
            out.push(Step {
                model: m.to_string(),
                prompt: p.to_string(),
                system: s.get("system").and_then(Value::as_str).map(str::to_string),
                max_tokens: s.get("max_tokens").and_then(Value::as_u64),
                temp: s.get("temp").and_then(Value::as_f64),
                role_tag: None,
            });
        }
        (out, ti)
    } else {
        let p = match read_prompt(opts.prompt.as_deref(), true) {
            Ok(Some(p)) => p,
            Ok(None) => return 2,
            Err(e) => {
                eprintln!("llm-ask: {e}");
                return 2;
            }
        };
        let mut out = vec![Step {
            model: opts.target.clone(),
            prompt: p,
            system: None,
            max_tokens: None,
            temp: None,
            role_tag: None,
        }];
        for (m, ins) in &opts.then_steps {
            out.push(Step {
                model: m.clone(),
                prompt: ins.clone(),
                system: None,
                max_tokens: None,
                temp: None,
                role_tag: None,
            });
        }
        (out, None)
    };

    let mut files_txt = String::new();
    for f in &opts.files {
        match read_text(f, "file") {
            Ok(txt) => {
                files_txt.push_str(&format!("--- file: {f} ---\n{txt}\n--- end file ---\n\n"))
            }
            Err(e) => {
                eprintln!("llm-ask: {e}");
                return 2;
            }
        }
    }
    let first = format!(
        "{files_txt}{}{}",
        task_input
            .as_deref()
            .map(|t| format!("{}\n\n", t.trim()))
            .unwrap_or_default(),
        steps[0].prompt
    );

    // Issue #30: when --plan or --allow-chain is passed with an `auto` target,
    // expand into the selected single-model or multi-step chain strategy.
    let mut steps = steps;
    if !is_chain && opts.then_steps.is_empty() && (opts.plan || opts.allow_chain) {
        if let Some((inline_task, inline_tier)) = selector::parse_auto_target(&opts.target) {
            let snaps = cli_use::collect_slot_snapshots(&cfg, &rt, gw).await;
            let history = strategy_history::load_model_perf_from_state_dir(&default_state_dir);
            let plan_req = PlanRequest {
                task: opts.task.clone().or(inline_task),
                prompt: first.clone(),
                tier: opts.tier.or(inline_tier),
                min_context: None,
                allow_swap: opts.allow_swap,
                allow_chain: opts.allow_chain,
                require_downloaded: true,
                subtasks: Vec::new(),
                history: Some(history),
                ..PlanRequest::default()
            };
            match strategy::select_plan(&cfg, &snaps, &crate::runtime::is_downloaded, &plan_req) {
                Ok(plan) => {
                    eprintln!(
                        "llm-ask: plan -> {} ({} step(s), {})",
                        plan.strategy.as_str(),
                        plan.steps.len(),
                        plan.rationale
                    );
                    steps = plan
                        .steps
                        .into_iter()
                        .enumerate()
                        .map(|(idx, ps)| {
                            let step_prompt = if idx == 0 {
                                steps[0].prompt.clone()
                            } else {
                                match ps.role.as_str() {
                                    "critique" => "Critique the previous draft for bugs, edge cases, and missing requirements.".to_string(),
                                    "revise" => "Revise the draft to resolve every issue raised in the critique.".to_string(),
                                    _ => ps.rationale.clone(),
                                }
                            };
                            let role_tag = matches!(
                                ps.role.as_str(),
                                "critique" | "render_critic"
                            )
                            .then(|| "critique".to_string());
                            Step {
                                model: ps.model,
                                prompt: step_prompt,
                                system: None,
                                max_tokens: None,
                                temp: None,
                                role_tag,
                            }
                        })
                        .collect();
                }
                Err(e) => {
                    eprintln!("llm-ask: plan failed: {e}");
                    return 3;
                }
            }
        }
    }

    let mut outputs: Vec<String> = Vec::new();
    let mut last_reasoning = String::new();
    // Last resolved model of the invocation, for the --on-done hook (issue #34).
    let mut last_model = String::new();
    let mut was_cancelled = false;
    // Issue #16: one task id for the whole invocation so a chain keeps the
    // same slot claim across its steps; the gateway releases it when the
    // declared steps are done (or the fix-round cap is reached).
    let task_id = new_task_id("ask");
    let code = 'run: {
        for (i, st) in steps.iter().enumerate() {
            if steps.len() > 1 {
                eprintln!("llm-ask: step {}/{} model {}", i + 1, steps.len(), st.model);
            }
            let prompt_msg = if i == 0 {
                first.clone()
            } else {
                let mut prev = String::new();
                for (j, o) in outputs.iter().enumerate() {
                    prev.push_str(&format!("## Step {} ({})\n{o}\n\n", j + 1, steps[j].model));
                }
                format!("Original request:\n{first}\n\nPrevious step outputs:\n{prev}\nYour instruction for this step:\n{}", st.prompt)
            };
            let sys_txt = match system_text(st.system.as_deref().or(opts.system.as_deref())) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("llm-ask: {e}");
                    break 'run 2;
                }
            };
            let (resolved_model, gw_model) = match resolve_step_model_pair(
                &cfg,
                &rt,
                gw,
                &st.model,
                opts.task.as_deref(),
                opts.tier,
                opts.allow_swap,
            )
            .await
            {
                Ok(pair) => pair,
                Err(e) => {
                    eprintln!("llm-ask: {e}");
                    break 'run 3;
                }
            };
            last_model = resolved_model.clone();
            let (endpoint, api_model) = if gw {
                (cli_use::gateway_url(&cfg), gw_model)
            } else {
                let slot = cfg
                    .slots
                    .first()
                    .map(|s| s.name.as_str())
                    .unwrap_or("slot1");
                match rt.load_slot(&resolved_model, slot, false).await {
                    Ok(t) => (
                        t.url,
                        t.api_model.unwrap_or_else(|| rt.api_model(&resolved_model)),
                    ),
                    Err(e) => {
                        eprintln!("llm-ask: could not load model '{}': {e}", resolved_model);
                        break 'run 3;
                    }
                }
            };
            let mut msgs = Vec::new();
            if let Some(s) = sys_txt {
                msgs.push(json!({"role": "system", "content": s}));
            }
            msgs.push(json!({"role": "user", "content": prompt_msg}));
            let resolved_profile = crate::profiles::resolve_for_config(
                &cfg,
                Some(&default_state_dir),
                &resolved_model,
                opts.task.as_deref(),
                None,
                None,
            );
            let eff_max_tokens = st
                .max_tokens
                .or_else(|| opts.max_tokens_explicit.then_some(opts.max_tokens))
                .or_else(|| resolved_profile.params.max_tokens.map(u64::from))
                .unwrap_or(DEFAULT_MAX_TOKENS);
            let mut body = json!({
                "model": api_model,
                "messages": msgs,
                "max_tokens": eff_max_tokens,
                "stream": true,
                "stream_options": {"include_usage": true},
            });
            if let Some(t) = st.temp.or(opts.temp) {
                body["temperature"] = json!(t);
            }
            if !gw {
                let _ = crate::profiles::apply_to_chat_body(&mut body, &resolved_profile);
            } else if body.get("temperature").is_none() {
                if let Some(t) = resolved_profile.params.temperature {
                    body["temperature"] = json!(t);
                }
            }
            if opts.json_mode && i + 1 == steps.len() {
                body["response_format"] = json!({"type": "json_object"});
            }
            let mut hdrs = vec![
                ("Authorization", "Bearer local".to_string()),
                ("X-LOCAILITY-Agent", agent.clone()),
            ];
            let eff_step_tag = st.role_tag.as_ref().or(opts.tag.as_ref());
            if let Some(t) = eff_step_tag {
                hdrs.push(("X-LOCAILITY-Tag", t.clone()));
            }
            if let Some(tk) = &opts.task {
                hdrs.push(("X-LOCAILITY-Task-Kind", tk.clone()));
            }
            if let Some(urg) = opts.urgency {
                hdrs.push(("X-LOCAILITY-Urgency", urg.as_str().to_string()));
            }
            if let Some(opt) = opts.optimize {
                hdrs.push(("X-LOCAILITY-Optimize", opt.as_str().to_string()));
            }
            if gw {
                hdrs.extend(task_headers(&task_id, steps.len(), i + 1));
                if let Some(n) = &opts.node {
                    hdrs.push(("X-LOCAILITY-Node", n.clone()));
                }
                if let Some(s) = &opts.slot {
                    hdrs.push(("X-LOCAILITY-Slot", s.clone()));
                }
                if opts.strict_pin {
                    hdrs.push(("X-LOCAILITY-Pin-Mode", "strict".to_string()));
                }
                if let Some(url) = &opts.notify_url {
                    hdrs.push(("X-LOCAILITY-Callback-Url", url.clone()));
                }
            }
            let t0 = Instant::now();
            let url = format!("{endpoint}/v1/chat/completions");
            let (status, res, resp_hdrs) =
                match stream_http::post_chat_stream_or_json(&url, &hdrs, &body, TIMEOUT_S).await {
                    Ok(triple) => triple,
                    Err(e) => {
                        eprintln!("llm-ask: server not reachable: {e}");
                        eprintln!(
                            "llm-ask: {}",
                            crate::setup::enforce::cloud_fallback_hint(&default_state_dir)
                        );
                        break 'run 4;
                    }
                };
            if let Some(reason) = http_client::cancelled_prompt_reason(status, &resp_hdrs, &res) {
                was_cancelled = true;
                eprintln!(
                    "llm-ask: queued prompt cancelled by user (reason: {reason}). {}",
                    crate::error::CANCELLED_PROMPT_MESSAGE
                );
                break 'run 6;
            }
            if status >= 400 || res.get("error").is_some_and(|v| !v.is_null()) {
                eprintln!("llm-ask: HTTP {status}: {res}");
                eprintln!(
                    "llm-ask: {}",
                    crate::setup::enforce::cloud_fallback_hint(&default_state_dir)
                );
                break 'run 4;
            }
            if !gw {
                let usage = res.get("usage");
                let mut rec = UsageRecord {
                    ts: Some(clock::utc_now_iso()),
                    kind: "local".to_string(),
                    agent: Some(agent.clone()),
                    tag: eff_step_tag.cloned(),
                    model: Some(resolved_model.clone()),
                    endpoint: Some("/v1/chat/completions".to_string()),
                    status: Some(status as i64),
                    outcome: Some("ok".to_string()),
                    prompt_tokens: usage
                        .and_then(|u| u.get("prompt_tokens"))
                        .and_then(Value::as_i64),
                    completion_tokens: usage
                        .and_then(|u| u.get("completion_tokens"))
                        .and_then(Value::as_i64),
                    latency_ms: Some(t0.elapsed().as_millis() as i64),
                    ..UsageRecord::default()
                };
                let _ = db.append_record_sync(&mut rec);
            }
            let choice = res
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|a| a.first());
            let content = choice
                .and_then(|c| c.pointer("/message/content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let (answer, inline) = split_think(content);
            let reason_field = choice
                .and_then(|c| {
                    c.pointer("/message/reasoning_content")
                        .or_else(|| c.pointer("/message/reasoning"))
                })
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            last_reasoning = if reason_field.is_empty() {
                inline
            } else {
                reason_field
            };
            let finish = choice
                .and_then(|c| c.get("finish_reason"))
                .and_then(Value::as_str);
            if answer.is_empty() {
                eprintln!(
                    "llm-ask: {}",
                    if finish == Some("length") {
                        "output hit the token limit before an answer; raise -t"
                    } else {
                        "empty answer"
                    }
                );
                break 'run 5;
            }
            if finish == Some("length") {
                eprintln!(
                    "llm-ask: output was cut at the token limit; raise -t for a complete answer"
                );
            }
            if st.role_tag.as_deref() == Some("critique") {
                if let Ok(cwd) = std::env::current_dir() {
                    let author_hint = (i > 0)
                        .then(|| steps[0].model.as_str())
                        .filter(|m| *m != resolved_model);
                    crate::hooks::state::record_cwd_critic_audit(
                        &default_state_dir,
                        &cwd,
                        &resolved_model,
                        author_hint,
                    );
                }
            }
            outputs.push(answer);
        }
        let mut final_out = outputs.pop().unwrap_or_default();
        if opts.json_mode {
            final_out = strip_json_fence(&final_out);
            if serde_json::from_str::<Value>(&final_out).is_err() {
                eprintln!("llm-ask: the answer is not valid JSON");
            }
        }
        if opts.show_thinking && !last_reasoning.is_empty() {
            println!("<think>\n{last_reasoning}\n</think>\n\n{final_out}");
        } else {
            println!("{final_out}");
        }
        0
    };

    if opts.down {
        if gw {
            let agent = std::env::var("LOCAILITY_AGENT").ok();
            crate::cli_use::gw::cooperative_down(&cfg, &rt, None, agent.as_deref()).await;
        } else {
            rt.down();
        }
    }
    // Issue #34: local completion hook, best-effort and never affecting the
    // exit code.
    if let Some(hook) = opts.on_done.as_deref() {
        let status_label = if code == 0 {
            "ok"
        } else if was_cancelled {
            "cancelled"
        } else {
            "error"
        };
        stream_http::run_on_done(hook, status_label, &last_model, &task_id);
    }
    code
}

pub struct SingleAskParams {
    pub model: String,
    pub prompt: String,
    pub system: Option<String>,
    pub files: Vec<String>,
    pub max_tokens: Option<u64>,
    pub temp: Option<f64>,
    pub json_mode: bool,
    pub tag: Option<String>,
    pub task: Option<String>,
    pub tier: Option<Tier>,
    pub agent: Option<String>,
    pub node: Option<String>,
    pub slot: Option<String>,
    pub strict_pin: bool,
    pub allow_swap: bool,
    pub optimize: Option<crate::config::OptimizationProfile>,
    pub down: bool,
}

pub async fn ask_single(state_dir: &Path, p: SingleAskParams) -> Result<String, String> {
    let db = UsageDb::new(state_dir)?;
    let cfg = Config::load(&state_dir.join("config.json"))?;
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    let gw = cli_use::gateway_is_up(&cfg).await;
    // Issue #19: MCP asks are tagged locaility-mcp unless the caller names
    // itself (or LOCAILITY_AGENT overrides).
    let agent = resolve_agent(p.agent.as_deref(), "locaility-mcp");
    let resolved_model = resolve_step_model(
        &cfg,
        &rt,
        gw,
        &p.model,
        p.task.as_deref(),
        p.tier,
        p.allow_swap,
    )
    .await?;

    let mut files_txt = String::new();
    for f in &p.files {
        let txt = read_text(f, "file")?;
        files_txt.push_str(&format!("--- file: {f} ---\n{txt}\n--- end file ---\n\n"));
    }
    let prompt_msg = format!("{files_txt}{}", p.prompt);
    let sys_txt = system_text(p.system.as_deref())?;

    let (endpoint, api_model) = if gw {
        (cli_use::gateway_url(&cfg), resolved_model.clone())
    } else {
        let slot = cfg
            .slots
            .first()
            .map(|s| s.name.as_str())
            .unwrap_or("slot1");
        let t = rt
            .load_slot(&resolved_model, slot, false)
            .await
            .map_err(|e| format!("could not load model '{}': {e}", resolved_model))?;
        (
            t.url,
            t.api_model.unwrap_or_else(|| rt.api_model(&resolved_model)),
        )
    };

    let mut msgs = Vec::new();
    if let Some(s) = sys_txt {
        msgs.push(json!({"role": "system", "content": s}));
    }
    msgs.push(json!({"role": "user", "content": prompt_msg}));
    let resolved_profile = crate::profiles::resolve_for_config(
        &cfg,
        Some(state_dir),
        &resolved_model,
        p.task.as_deref(),
        None,
        None,
    );
    let eff_max_tokens = p
        .max_tokens
        .or_else(|| resolved_profile.params.max_tokens.map(u64::from))
        .unwrap_or(DEFAULT_MAX_TOKENS);
    let mut body = json!({
        "model": api_model,
        "messages": msgs,
        "max_tokens": eff_max_tokens,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    if let Some(t) = p.temp {
        body["temperature"] = json!(t);
    }
    if !gw {
        let _ = crate::profiles::apply_to_chat_body(&mut body, &resolved_profile);
    } else if body.get("temperature").is_none() {
        if let Some(t) = resolved_profile.params.temperature {
            body["temperature"] = json!(t);
        }
    }
    if p.json_mode {
        body["response_format"] = json!({"type": "json_object"});
    }
    let mut hdrs = vec![
        ("Authorization", "Bearer local".to_string()),
        ("X-LOCAILITY-Agent", agent.clone()),
    ];
    if let Some(t) = &p.tag {
        hdrs.push(("X-LOCAILITY-Tag", t.clone()));
    }
    if let Some(tk) = &p.task {
        hdrs.push(("X-LOCAILITY-Task-Kind", tk.clone()));
    }
    if let Some(opt) = p.optimize {
        hdrs.push(("X-LOCAILITY-Optimize", opt.as_str().to_string()));
    }
    if gw {
        hdrs.extend(task_headers(&new_task_id("mcp"), 1, 1));
        if let Some(n) = &p.node {
            hdrs.push(("X-LOCAILITY-Node", n.clone()));
        }
        if let Some(s) = &p.slot {
            hdrs.push(("X-LOCAILITY-Slot", s.clone()));
        }
        if p.strict_pin {
            hdrs.push(("X-LOCAILITY-Pin-Mode", "strict".to_string()));
        }
    }
    let t0 = Instant::now();
    let url = format!("{endpoint}/v1/chat/completions");
    let (status, res, resp_hdrs) =
        stream_http::post_chat_stream_or_json(&url, &hdrs, &body, TIMEOUT_S).await?;
    if let Some(reason) = http_client::cancelled_prompt_reason(status, &resp_hdrs, &res) {
        return Err(format!(
            "prompt_cancelled_by_user (reason: {reason}): {}",
            crate::error::CANCELLED_PROMPT_MESSAGE
        ));
    }
    if status >= 400 || res.get("error").is_some_and(|v| !v.is_null()) {
        return Err(format!("HTTP {status}: {res}"));
    }
    if !gw {
        let usage = res.get("usage");
        let mut rec = UsageRecord {
            ts: Some(clock::utc_now_iso()),
            kind: "local".to_string(),
            agent: Some(agent.clone()),
            tag: p.tag.clone(),
            model: Some(resolved_model.clone()),
            endpoint: Some("/v1/chat/completions".to_string()),
            status: Some(status as i64),
            outcome: Some("ok".to_string()),
            prompt_tokens: usage
                .and_then(|u| u.get("prompt_tokens"))
                .and_then(Value::as_i64),
            completion_tokens: usage
                .and_then(|u| u.get("completion_tokens"))
                .and_then(Value::as_i64),
            latency_ms: Some(t0.elapsed().as_millis() as i64),
            ..UsageRecord::default()
        };
        let _ = db.append_record_sync(&mut rec);
    }
    if p.down {
        if gw {
            let agent = std::env::var("LOCAILITY_AGENT").ok();
            crate::cli_use::gw::cooperative_down(&cfg, &rt, None, agent.as_deref()).await;
        } else {
            rt.down();
        }
    }
    let content = res
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (mut answer, _) = split_think(content);
    if answer.is_empty() {
        return Err("empty answer".to_string());
    }
    if p.json_mode {
        answer = strip_json_fence(&answer);
    }
    Ok(answer)
}

#[cfg(test)]
#[path = "cli_ask_tests.rs"]
mod tests;
