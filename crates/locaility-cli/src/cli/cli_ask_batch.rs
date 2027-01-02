// crates/locaility-cli/src/cli/cli_ask_batch.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI (`llm-ask batch`, `llm-ask chain` DAG detection) and MCP (`locaility_ask`
//! `subtasks`) adapters for `crate::cli_ask::dag`.

use std::path::Path;

use serde_json::{json, Value};

use super::{execute_dag, DagExecContext, DagRunReport, DagSpec, DagStep};
use crate::cli_ask::parse::{read_text, resolve_agent, AskOpts};
use crate::cli_use;
use crate::config::Config;
use crate::runtime::NativeRuntime;

/// True only when a `chain` JSON object opts into DAG/parallel execution via
/// `"mode": "dag" | "parallel"` or per-step `depends_on` / `node` / `slot` fields,
/// keeping legacy sequential `chain` specs 100% backward-compatible.
pub fn is_dag_spec(value: &Value) -> bool {
    let mode_dag = value
        .get("mode")
        .and_then(Value::as_str)
        .is_some_and(|m| matches!(m.trim().to_ascii_lowercase().as_str(), "dag" | "parallel"));
    if mode_dag {
        return true;
    }
    value
        .get("steps")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|s| {
                s.get("depends_on").is_some_and(|v| !v.is_null())
                    || s.get("node").is_some_and(|v| !v.is_null())
                    || s.get("slot").is_some_and(|v| !v.is_null())
            })
        })
}

/// Parse one `--subtask` CLI argument: a JSON object, `[id=]role:prompt`, or plain prompt.
pub fn parse_subtask_shorthand(raw: &str, idx: usize) -> Result<DagStep, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("subtask {idx}: empty subtask spec"));
    }
    if trimmed.starts_with('{') {
        let mut step: DagStep = serde_json::from_str(trimmed)
            .map_err(|e| format!("subtask {idx}: invalid JSON object: {e}"))?;
        if step.id.trim().is_empty() {
            step.id = format!("subtask-{idx}");
        }
        if step.model.trim().is_empty() {
            step.model = "auto".to_string();
        }
        if step.prompt.trim().is_empty() {
            return Err(format!("subtask {idx}: missing prompt"));
        }
        return Ok(step);
    }
    let mut step = DagStep {
        id: format!("subtask-{idx}"),
        ..DagStep::default()
    };
    if let Some((head, prompt)) = trimmed.split_once(':') {
        let head = head.trim();
        let prompt = prompt.trim();
        let valid_head = !head.is_empty()
            && !head.contains(char::is_whitespace)
            && head
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '='));
        if valid_head && !prompt.is_empty() {
            if let Some((id, role)) = head.split_once('=') {
                if !id.trim().is_empty() {
                    step.id = id.trim().to_string();
                }
                if !role.trim().is_empty() {
                    step.role = Some(role.trim().to_string());
                }
            } else {
                step.role = Some(head.to_string());
            }
            step.prompt = prompt.to_string();
            return Ok(step);
        }
    }
    step.prompt = trimmed.to_string();
    Ok(step)
}

fn format_dag_human(report: &DagRunReport) -> String {
    let mut blocks = Vec::new();
    for st in &report.steps {
        let loc = match (st.node.is_empty(), st.slot.is_empty()) {
            (false, false) => format!(" [{}/{}]", st.node, st.slot),
            (false, true) => format!(" [{}]", st.node),
            _ => String::new(),
        };
        if st.status == "ok" {
            blocks.push(format!(
                "=== {} ({}{}, {}ms) ===\n{}",
                st.id, st.model, loc, st.latency_ms, st.output
            ));
        } else {
            blocks.push(format!(
                "=== {} ({}{}, status={}) ===\n{}",
                st.id,
                st.model,
                loc,
                st.status,
                st.error.as_deref().unwrap_or("")
            ));
        }
    }
    blocks.join("\n\n")
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn cmd_dag_value(
    raw_spec: Value,
    opts: &AskOpts,
    agent: &str,
    cfg: &Config,
    rt: &NativeRuntime,
    gw: bool,
    state_dir: &Path,
    task_input: Option<String>,
) -> i32 {
    let mut spec: DagSpec = match serde_json::from_value(raw_spec) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("llm-ask: invalid DAG spec: {e}");
            return 2;
        }
    };
    if opts.allow_swap {
        spec.allow_swap = true;
    }
    let mut shared_files_txt = String::new();
    for f in &opts.files {
        match read_text(f, "file") {
            Ok(txt) => shared_files_txt
                .push_str(&format!("--- file: {f} ---\n{txt}\n--- end file ---\n\n")),
            Err(e) => {
                eprintln!("llm-ask: {e}");
                return 2;
            }
        }
    }
    let ctx = DagExecContext {
        shared_files_txt,
        task_input,
        shared_system: opts.system.clone(),
        default_max_tokens: opts.max_tokens_explicit.then_some(opts.max_tokens),
        default_temp: opts.temp,
        json_mode: opts.json_mode,
        agent: agent.to_string(),
        tag: opts.tag.clone(),
    };
    match execute_dag(cfg, rt, gw, state_dir, spec, ctx).await {
        Ok(rep) => {
            if rep.do_not_retry {
                eprintln!("llm-ask: {}", crate::error::CANCELLED_PROMPT_MESSAGE);
            }
            if opts.json_mode {
                println!("{}", serde_json::to_string(&rep).unwrap_or_default());
            } else {
                println!("{}", format_dag_human(&rep));
            }
            if opts.down {
                if gw {
                    let ag = std::env::var("LOCAILITY_AGENT").ok();
                    cli_use::gw::cooperative_down(cfg, rt, None, ag.as_deref()).await;
                } else {
                    rt.down();
                }
            }
            rep.exit_code
        }
        Err(e) => {
            eprintln!("llm-ask: {e}");
            2
        }
    }
}

pub async fn cmd_batch(argv: &[String], state_dir: &Path) -> i32 {
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        println!(
            "usage: llm-ask batch [--task-id ID] --subtask SPEC [--subtask SPEC]... [-f file]... [-s system] [-t max_tokens] [--temp X] [--agent NAME] [--tag LABEL] [--allow-swap] [--allow-lan-stage] [--allow-tier-downgrade] [--fail-fast] [--json] [--down]"
        );
        return 0;
    }
    let mut spec = DagSpec {
        mode: Some("parallel".into()),
        ..DagSpec::default()
    };
    let mut files = Vec::new();
    let mut system = None;
    let mut max_tokens = None;
    let mut temp = None;
    let mut agent = None;
    let mut tag = None;
    let mut json_mode = false;
    let mut down = false;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--task-id" => {
                i += 1;
                let Some(v) = argv.get(i) else {
                    eprintln!("llm-ask batch: --task-id needs a value");
                    return 2;
                };
                spec.task_id = Some(v.clone());
            }
            "--subtask" => {
                i += 1;
                let Some(v) = argv.get(i) else {
                    eprintln!("llm-ask batch: --subtask needs a value");
                    return 2;
                };
                match parse_subtask_shorthand(v, spec.steps.len() + 1) {
                    Ok(st) => spec.steps.push(st),
                    Err(e) => {
                        eprintln!("llm-ask batch: {e}");
                        return 2;
                    }
                }
            }
            "-f" | "--file" => {
                i += 1;
                let Some(v) = argv.get(i) else {
                    eprintln!("llm-ask batch: --file needs a value");
                    return 2;
                };
                files.push(v.clone());
            }
            "-s" | "--system" => {
                i += 1;
                let Some(v) = argv.get(i) else {
                    eprintln!("llm-ask batch: --system needs a value");
                    return 2;
                };
                system = Some(v.clone());
            }
            "-t" | "--max-tokens" => {
                i += 1;
                let Ok(n) = argv
                    .get(i)
                    .ok_or(())
                    .and_then(|s| s.parse::<u64>().map_err(|_| ()))
                else {
                    eprintln!("llm-ask batch: bad --max-tokens");
                    return 2;
                };
                max_tokens = Some(n);
            }
            "--temp" => {
                i += 1;
                let Ok(n) = argv
                    .get(i)
                    .ok_or(())
                    .and_then(|s| s.parse::<f64>().map_err(|_| ()))
                else {
                    eprintln!("llm-ask batch: bad --temp");
                    return 2;
                };
                temp = Some(n);
            }
            "--agent" => {
                i += 1;
                agent = argv.get(i).cloned();
            }
            "--tag" => {
                i += 1;
                tag = argv.get(i).cloned();
            }
            "--allow-swap" => spec.allow_swap = true,
            "--allow-lan-stage" => spec.allow_lan_stage = true,
            "--allow-tier-downgrade" => spec.allow_tier_downgrade = true,
            "--fail-fast" => spec.fail_fast = true,
            "--json" => json_mode = true,
            "--down" => down = true,
            other => {
                eprintln!("llm-ask batch: unknown option '{other}'");
                return 2;
            }
        }
        i += 1;
    }
    if spec.steps.is_empty() {
        eprintln!("llm-ask batch: provide at least one --subtask");
        return 2;
    }
    let cfg = match Config::load(&state_dir.join("config.json")) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("llm-ask batch: {e}");
            return 2;
        }
    };
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    let gw = cli_use::gateway_is_up(&cfg).await;
    let mut shared_files_txt = String::new();
    for f in &files {
        match read_text(f, "file") {
            Ok(txt) => shared_files_txt
                .push_str(&format!("--- file: {f} ---\n{txt}\n--- end file ---\n\n")),
            Err(e) => {
                eprintln!("llm-ask batch: {e}");
                return 2;
            }
        }
    }
    let ctx = DagExecContext {
        shared_files_txt,
        task_input: None,
        shared_system: system,
        default_max_tokens: max_tokens,
        default_temp: temp,
        json_mode,
        agent: resolve_agent(agent.as_deref(), "llm-ask"),
        tag,
    };
    match execute_dag(&cfg, &rt, gw, state_dir, spec, ctx).await {
        Ok(rep) => {
            if rep.do_not_retry {
                eprintln!("llm-ask batch: {}", crate::error::CANCELLED_PROMPT_MESSAGE);
            }
            if json_mode {
                println!("{}", serde_json::to_string(&rep).unwrap_or_default());
            } else {
                println!("{}", format_dag_human(&rep));
            }
            if down {
                if gw {
                    let ag = std::env::var("LOCAILITY_AGENT").ok();
                    cli_use::gw::cooperative_down(&cfg, &rt, None, ag.as_deref()).await;
                } else {
                    rt.down();
                }
            }
            rep.exit_code
        }
        Err(e) => {
            eprintln!("llm-ask batch: {e}");
            2
        }
    }
}

pub async fn mcp_ask_dag(args: &Value, state_dir: &Path) -> Value {
    let err = |m: String| json!({"content": [{"type": "text", "text": m}], "isError": true});
    let cfg = match Config::load(&state_dir.join("config.json")) {
        Ok(c) => c,
        Err(e) => return err(e),
    };
    let Some(arr) = args.get("subtasks").and_then(Value::as_array) else {
        return err("subtasks must be a non-empty array".into());
    };
    let mut steps = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let step = if let Some(raw) = item.as_str() {
            match parse_subtask_shorthand(raw, idx + 1) {
                Ok(s) => s,
                Err(e) => return err(e),
            }
        } else {
            match serde_json::from_value::<DagStep>(item.clone()) {
                Ok(s) => s,
                Err(e) => return err(format!("subtask {}: {e}", idx + 1)),
            }
        };
        steps.push(step);
    }
    let spec = DagSpec {
        mode: Some("dag".into()),
        task_id: args
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        fail_fast: args
            .get("fail_fast")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        allow_swap: args
            .get("allow_swap")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        allow_lan_stage: args
            .get("allow_lan_stage")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        allow_tier_downgrade: args
            .get("allow_tier_downgrade")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        steps,
    };
    let mut shared_files_txt = String::new();
    if let Some(files) = args.get("files").and_then(Value::as_array) {
        for f in files.iter().filter_map(Value::as_str) {
            match read_text(f, "file") {
                Ok(txt) => shared_files_txt
                    .push_str(&format!("--- file: {f} ---\n{txt}\n--- end file ---\n\n")),
                Err(e) => return err(e),
            }
        }
    }
    let ctx = DagExecContext {
        shared_files_txt,
        task_input: args
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
        shared_system: args
            .get("system")
            .and_then(Value::as_str)
            .map(str::to_string),
        default_max_tokens: args.get("max_tokens").and_then(Value::as_u64),
        default_temp: args.get("temp").and_then(Value::as_f64),
        json_mode: args
            .get("json_mode")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        agent: resolve_agent(args.get("agent").and_then(Value::as_str), "locaility-mcp"),
        tag: args.get("tag").and_then(Value::as_str).map(str::to_string),
    };
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    let gw = cli_use::gateway_is_up(&cfg).await;
    match execute_dag(&cfg, &rt, gw, state_dir, spec, ctx).await {
        Ok(rep) => {
            let text = serde_json::to_string(&rep).unwrap_or_default();
            json!({"content": [{"type": "text", "text": text}], "isError": !rep.ok})
        }
        Err(e) => err(e),
    }
}
