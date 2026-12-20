// gateway/src/cli_ask.rs
//! Native Rust `llm-ask` CLI: single prompts, `--then` / `chain` pipelines, `skip`, `cloud`, and `usage`.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{json, Value};

use crate::cli_usage::{cmd_cloud, cmd_skip, cmd_usage};
use crate::cli_use;
use crate::clock;
use crate::config::Config;
use crate::http_client;
use crate::runtime::NativeRuntime;
use crate::selector::{self, PickRequest, Tier};
use crate::usage::{UsageDb, UsageRecord};

const DEFAULT_MAX_TOKENS: u64 = 8192;
const TIMEOUT_S: f64 = 1800.0;

const USAGE: &str = "llm-ask: send a prompt to the LOCAL model server and print only the answer.

  llm-ask MODEL|auto[:TASK] [-s system|@file] [-f file]... [-t max_tokens] [--temp X] [--json]
          [--task TASK] [--tier small|medium|large] [--allow-swap] [--agent NAME]
          [--show-thinking] [--tag label] [--down] [--notify-url URL] [--on-done CMD]
          [--then MODEL \"instruction\"]... \"prompt\"
  llm-ask chain SPEC.json [options] [\"task input\"]
  llm-ask skip --agent NAME --reason REASON [--tag label]
  llm-ask cloud --agent NAME --task-id T --tokens-in N --tokens-out M [--cached N] [--model M] [--tag label] [--reason R]
  llm-ask usage [--since 7d] [--days N]

--agent NAME tags requests as the calling agent (X-LOCAILITY-Agent header and
the direct usage record); it falls back to LOCAILITY_AGENT, then llm-ask.
Empty names fall back to the default.

--notify-url URL asks the gateway (issue #34) to POST the task outcome event
(task.completed / task.failed) to this URL when each round of this invocation
finishes (one per chain step); plaintext is allowed for loopback hosts only.
--on-done CMD runs a shell command after the last step with
LOCAILITY_TASK_STATUS (ok/error), LOCAILITY_MODEL, and LOCAILITY_TASK_ID set.";

pub fn split_think(text: &str) -> (String, String) {
    let mut work = text.to_string();
    let mut parts = Vec::new();
    while let Some(start) = work.find("<think>") {
        let after = &work[start + 7..];
        if let Some(rel_end) = after.find("</think>") {
            let inside = after[..rel_end].trim().to_string();
            if !inside.is_empty() {
                parts.push(inside);
            }
            let tail = &after[rel_end + 8..];
            work = format!("{}{}", &work[..start], tail);
        } else {
            let rest = after.trim().to_string();
            if !rest.is_empty() {
                parts.push(rest);
            }
            work = work[..start].to_string();
            break;
        }
    }
    if let Some(pos) = work.rfind("</think>") {
        let before = work[..pos].trim().to_string();
        if !before.is_empty() {
            parts.push(before);
        }
        work = work[pos + 8..].to_string();
    }
    (work.trim().to_string(), parts.join("\n\n"))
}

pub fn strip_json_fence(text: &str) -> String {
    let t = text.trim();
    if let Some(rest) = t.strip_prefix("```") {
        let body = rest
            .strip_prefix("json")
            .unwrap_or(rest)
            .trim_start_matches(['\r', '\n']);
        if let Some(stripped) = body.strip_suffix("```") {
            return stripped.trim().to_string();
        }
    }
    t.to_string()
}

/// A unique task id for one llm-ask / MCP invocation (issue #16). The gateway
/// holds the model slot for the whole invocation under this id, keyed by the
/// owning pid for crash detection; a chain shares one id across its steps.
fn new_task_id(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{prefix}-{}-{nanos}", std::process::id())
}

/// Resolve the agent name used for X-LOCAILITY-Agent tagging (issue #19):
/// the explicit value (the --agent flag or an MCP argument) wins, then the
/// LOCAILITY_AGENT environment variable, then the caller's default. Empty
/// values (after trimming) are rejected and fall through to the next source.
fn resolve_agent(explicit: Option<&str>, default: &str) -> String {
    explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("LOCAILITY_AGENT")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| default.to_string())
}

/// The X-LOCAILITY-Task* headers that bind a request to a task hold
/// (issue #16): the id, the owning pid, the declared step count, and the
/// current (1-based) step. Emitted only when a gateway is in play, since the
/// hold lives in the gateway.
fn task_headers(task_id: &str, steps_total: usize, step: usize) -> Vec<(&'static str, String)> {
    vec![
        ("X-LOCAILITY-Task", task_id.to_string()),
        ("X-LOCAILITY-Task-Pid", std::process::id().to_string()),
        ("X-LOCAILITY-Task-Steps", steps_total.to_string()),
        ("X-LOCAILITY-Task-Step", step.to_string()),
    ]
}

pub(crate) struct AskOpts {
    pub(crate) target: String,
    pub(crate) prompt: Option<String>,
    pub(crate) system: Option<String>,
    pub(crate) files: Vec<String>,
    pub(crate) max_tokens: u64,
    pub(crate) temp: Option<f64>,
    pub(crate) json_mode: bool,
    pub(crate) show_thinking: bool,
    pub(crate) tag: Option<String>,
    pub(crate) task: Option<String>,
    pub(crate) tier: Option<Tier>,
    pub(crate) agent: Option<String>,
    pub(crate) allow_swap: bool,
    pub(crate) down: bool,
    /// One-shot callback URL for gateway task-outcome events (issue #34).
    pub(crate) notify_url: Option<String>,
    /// Shell command run after the last step (issue #34).
    pub(crate) on_done: Option<String>,
    pub(crate) then_steps: Vec<(String, String)>,
}

pub(crate) fn parse_ask_args(argv: &[String]) -> Result<AskOpts, String> {
    let mut pos = Vec::new();
    let mut opts = AskOpts {
        target: String::new(),
        prompt: None,
        system: None,
        files: Vec::new(),
        max_tokens: DEFAULT_MAX_TOKENS,
        temp: None,
        json_mode: false,
        show_thinking: false,
        tag: None,
        task: None,
        tier: None,
        agent: None,
        allow_swap: false,
        down: false,
        notify_url: None,
        on_done: None,
        then_steps: Vec::new(),
    };
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        match a.as_str() {
            "-s" | "--system" => {
                i += 1;
                opts.system = Some(argv.get(i).ok_or("--system needs a value")?.clone());
            }
            "-f" | "--file" => {
                i += 1;
                opts.files
                    .push(argv.get(i).ok_or("--file needs a value")?.clone());
            }
            "-t" | "--max-tokens" => {
                i += 1;
                opts.max_tokens = argv
                    .get(i)
                    .ok_or("--max-tokens needs a value")?
                    .parse()
                    .map_err(|_| "bad --max-tokens")?;
            }
            "--temp" => {
                i += 1;
                opts.temp = Some(
                    argv.get(i)
                        .ok_or("--temp needs a value")?
                        .parse()
                        .map_err(|_| "bad --temp")?,
                );
            }
            "--tag" => {
                i += 1;
                opts.tag = Some(argv.get(i).ok_or("--tag needs a value")?.clone());
            }
            "--task" => {
                i += 1;
                opts.task = Some(argv.get(i).ok_or("--task needs a value")?.clone());
            }
            "--agent" => {
                i += 1;
                opts.agent = Some(argv.get(i).ok_or("--agent needs a value")?.clone());
            }
            "--tier" => {
                i += 1;
                let raw = argv.get(i).ok_or("--tier needs a value")?;
                opts.tier =
                    Some(Tier::parse(raw).ok_or_else(|| {
                        format!("bad --tier '{raw}' (use small, medium, or large)")
                    })?);
            }
            "--allow-swap" => opts.allow_swap = true,
            "--json" => opts.json_mode = true,
            "--show-thinking" => opts.show_thinking = true,
            "--down" => opts.down = true,
            "--notify-url" => {
                let u = argv.get(i + 1).ok_or("--notify-url needs a value")?;
                let u = u.trim();
                if u.is_empty() {
                    return Err("--notify-url needs a value".into());
                }
                opts.notify_url = Some(u.to_string());
                i += 1;
            }
            "--on-done" => {
                opts.on_done = Some(argv.get(i + 1).ok_or("--on-done needs a value")?.clone());
                i += 1;
            }
            "--then" => {
                let m = argv
                    .get(i + 1)
                    .ok_or("--then needs MODEL and INSTRUCTION")?
                    .clone();
                let ins = argv
                    .get(i + 2)
                    .ok_or("--then needs MODEL and INSTRUCTION")?
                    .clone();
                opts.then_steps.push((m, ins));
                i += 2;
            }
            _ if a.starts_with('-') && a != "-" => return Err(format!("unknown option: {a}")),
            _ => pos.push(a.clone()),
        }
        i += 1;
    }
    if pos.is_empty() {
        return Err("missing model name".into());
    }
    opts.target = pos[0].clone();
    opts.prompt = pos.get(1).cloned();
    Ok(opts)
}

fn read_text(path: &str, what: &str) -> Result<String, String> {
    let p = crate::runtime::expand_home(path);
    fs::read_to_string(&p).map_err(|e| format!("cannot read {what} {path}: {e}"))
}

fn system_text(val: Option<&str>) -> Result<Option<String>, String> {
    let Some(v) = val else { return Ok(None) };
    if let Some(p) = v.strip_prefix('@') {
        read_text(p, "system prompt file").map(Some)
    } else {
        Ok(Some(v.to_string()))
    }
}

fn read_prompt(val: Option<&str>, required: bool) -> Result<Option<String>, String> {
    if let Some(v) = val.filter(|s| *s != "-") {
        return Ok(Some(v.to_string()));
    }
    if val.is_none() && !required {
        return Ok(None);
    }
    let mut buf = String::new();
    std::io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| format!("stdin error: {e}"))?;
    if buf.trim().is_empty() {
        return Err("no prompt given".into());
    }
    Ok(Some(buf))
}

async fn resolve_step_model(
    cfg: &Config,
    rt: &NativeRuntime,
    gw: bool,
    target: &str,
    task: Option<&str>,
    tier: Option<Tier>,
    allow_swap: bool,
) -> Result<String, String> {
    let Some((inline_task, inline_tier)) = selector::parse_auto_target(target) else {
        return Ok(target.to_string());
    };
    let snaps = cli_use::collect_slot_snapshots(cfg, rt, gw).await;
    let req = PickRequest {
        task: task.map(str::to_string).or(inline_task),
        tier: tier.or(inline_tier),
        allow_swap,
        require_downloaded: true,
        memory_budget_gib: None,
    };
    let pick = selector::select_model(cfg, &snaps, &crate::runtime::is_downloaded, &req)?;
    eprintln!(
        "llm-ask: auto -> {} ({}, {})",
        pick.model,
        pick.tier.as_str(),
        pick.reason
    );
    Ok(pick.model)
}

struct Step {
    model: String,
    prompt: String,
    system: Option<String>,
    max_tokens: Option<u64>,
    temp: Option<f64>,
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
            });
        }
        let ti = read_prompt(opts.prompt.as_deref(), false).unwrap_or(None);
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
        }];
        for (m, ins) in &opts.then_steps {
            out.push(Step {
                model: m.clone(),
                prompt: ins.clone(),
                system: None,
                max_tokens: None,
                temp: None,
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

    let mut outputs: Vec<String> = Vec::new();
    let mut last_reasoning = String::new();
    // Last resolved model of the invocation, for the --on-done hook (issue #34).
    let mut last_model = String::new();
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
            let resolved_model = match resolve_step_model(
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
                Ok(m) => m,
                Err(e) => {
                    eprintln!("llm-ask: {e}");
                    break 'run 3;
                }
            };
            last_model = resolved_model.clone();
            let (endpoint, api_model) = if gw {
                (cli_use::gateway_url(&cfg), resolved_model.clone())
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
            let mut body = json!({
                "model": api_model,
                "messages": msgs,
                "max_tokens": st.max_tokens.unwrap_or(opts.max_tokens),
                "stream": false,
            });
            if let Some(t) = st.temp.or(opts.temp) {
                body["temperature"] = json!(t);
            }
            if opts.json_mode && i + 1 == steps.len() {
                body["response_format"] = json!({"type": "json_object"});
            }
            let mut hdrs = vec![
                ("Authorization", "Bearer local".to_string()),
                ("X-LOCAILITY-Agent", agent.clone()),
            ];
            if let Some(t) = &opts.tag {
                hdrs.push(("X-LOCAILITY-Tag", t.clone()));
            }
            if gw {
                hdrs.extend(task_headers(&task_id, steps.len(), i + 1));
                // Issue #34: the gateway posts the task outcome event to the
                // one-shot callback URL when this round finishes.
                if let Some(url) = &opts.notify_url {
                    hdrs.push(("X-LOCAILITY-Callback-Url", url.clone()));
                }
            }
            let t0 = Instant::now();
            let url = format!("{endpoint}/v1/chat/completions");
            let (status, res) = match http_client::post_json(&url, &hdrs, &body, TIMEOUT_S).await {
                Ok(pair) => pair,
                Err(e) => {
                    eprintln!("llm-ask: server not reachable: {e}");
                    break 'run 4;
                }
            };
            if status >= 400 || res.get("error").is_some_and(|v| !v.is_null()) {
                eprintln!("llm-ask: HTTP {status}: {res}");
                break 'run 4;
            }
            if !gw {
                let usage = res.get("usage");
                let mut rec = UsageRecord {
                    ts: Some(clock::utc_now_iso()),
                    kind: "local".to_string(),
                    agent: Some(agent.clone()),
                    tag: opts.tag.clone(),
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
            let _ = http_client::post_json(
                &format!("{}/admin/unload", cli_use::gateway_url(&cfg)),
                &cli_use::admin_headers(&cfg),
                &json!({"all": true}),
                1800.0,
            )
            .await;
        }
        rt.down();
    }
    // Issue #34: local completion hook, best-effort and never affecting the
    // exit code.
    if let Some(hook) = opts.on_done.as_deref() {
        run_on_done(hook, code, &last_model, &task_id);
    }
    code
}

/// Run the --on-done shell command after the invocation finishes (issue
/// #34): `sh -c` on Unix, `cmd /C` on Windows, with the task status, model,
/// and task id in the environment. A hook failure is logged, never fatal.
fn run_on_done(hook: &str, code: i32, model: &str, task_id: &str) {
    #[cfg(unix)]
    let mut c = {
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg(hook);
        cmd
    };
    #[cfg(windows)]
    let mut c = {
        let mut cmd = std::process::Command::new("cmd");
        use std::os::windows::process::CommandExt;
        cmd.arg("/C").raw_arg(format!("\"{hook}\""));
        cmd
    };
    c.env(
        "LOCAILITY_TASK_STATUS",
        if code == 0 { "ok" } else { "error" },
    )
    .env("LOCAILITY_MODEL", model)
    .env("LOCAILITY_TASK_ID", task_id);
    match c.spawn() {
        Ok(mut child) => {
            if let Ok(st) = child.wait() {
                if !st.success() {
                    eprintln!("llm-ask: --on-done hook exited {st}");
                }
            }
        }
        Err(e) => eprintln!("llm-ask: --on-done hook failed to start: {e}"),
    }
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
    /// Calling-agent name for X-LOCAILITY-Agent tagging (issue #19); None
    /// falls back to LOCAILITY_AGENT, then "locaility-mcp".
    pub agent: Option<String>,
    pub allow_swap: bool,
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
    let mut body = json!({
        "model": api_model,
        "messages": msgs,
        "max_tokens": p.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
        "stream": false,
    });
    if let Some(t) = p.temp {
        body["temperature"] = json!(t);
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
    if gw {
        // Issue #16: a single-shot MCP ask is its own one-step task, so the
        // slot is claimed for the request and released when it finishes.
        hdrs.extend(task_headers(&new_task_id("mcp"), 1, 1));
    }
    let t0 = Instant::now();
    let url = format!("{endpoint}/v1/chat/completions");
    let (status, res) = http_client::post_json(&url, &hdrs, &body, TIMEOUT_S).await?;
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
            let _ = http_client::post_json(
                &format!("{}/admin/unload", cli_use::gateway_url(&cfg)),
                &cli_use::admin_headers(&cfg),
                &json!({"all": true}),
                1800.0,
            )
            .await;
        }
        rt.down();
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
mod tests {
    use super::*;

    #[test]
    fn splits_think_blocks_and_json_fences() {
        let (ans, think) = split_think("<think>plan</think>\nfinal answer");
        assert_eq!(ans, "final answer");
        assert_eq!(think, "plan");
        assert_eq!(
            strip_json_fence("```json\n{\"ok\":true}\n```"),
            "{\"ok\":true}"
        );
    }

    #[test]
    fn parses_agent_flag() {
        let argv: Vec<String> = ["qwen4", "--agent", "my-agent", "hi"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let opts = parse_ask_args(&argv).unwrap();
        assert_eq!(opts.agent.as_deref(), Some("my-agent"));
        // Without the flag the agent stays unset for later resolution.
        let argv: Vec<String> = ["qwen4", "hi"].iter().map(|s| s.to_string()).collect();
        assert_eq!(parse_ask_args(&argv).unwrap().agent, None);
    }

    #[test]
    fn resolve_agent_flag_env_then_default() {
        // One test owns LOCAILITY_AGENT so parallel tests never race on it.
        std::env::remove_var("LOCAILITY_AGENT");
        // Explicit value wins over everything.
        assert_eq!(resolve_agent(Some("flag-agent"), "llm-ask"), "flag-agent");
        // Empty or whitespace-only explicit values fall through.
        assert_eq!(resolve_agent(Some(""), "llm-ask"), "llm-ask");
        assert_eq!(resolve_agent(Some("  "), "llm-ask"), "llm-ask");
        // Env wins over the default when no explicit value.
        std::env::set_var("LOCAILITY_AGENT", "env-agent");
        assert_eq!(resolve_agent(None, "llm-ask"), "env-agent");
        // Explicit still beats env.
        assert_eq!(resolve_agent(Some("flag-agent"), "llm-ask"), "flag-agent");
        // Empty explicit falls back to env.
        assert_eq!(resolve_agent(Some(""), "llm-ask"), "env-agent");
        // An empty env value falls through to the default.
        std::env::set_var("LOCAILITY_AGENT", "");
        assert_eq!(resolve_agent(None, "llm-ask"), "llm-ask");
        std::env::remove_var("LOCAILITY_AGENT");
    }
}
