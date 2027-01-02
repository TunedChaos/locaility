// crates/locaility-cli/src/cli/cli_ask_parse.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Argument parsing, prompt/system loading, output sanitization, and auto-model resolution for `llm-ask`.

use std::fs;
use std::io::Read;

use crate::cli_use;
use crate::config::Config;
use crate::runtime::NativeRuntime;
use crate::selector::{self, PickRequest, Tier};

use super::DEFAULT_MAX_TOKENS;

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
pub(super) fn new_task_id(prefix: &str) -> String {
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
pub(super) fn resolve_agent(explicit: Option<&str>, default: &str) -> String {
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
pub(super) fn task_headers(
    task_id: &str,
    steps_total: usize,
    step: usize,
) -> Vec<(&'static str, String)> {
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
    pub(crate) max_tokens_explicit: bool,
    pub(crate) temp: Option<f64>,
    pub(crate) json_mode: bool,
    pub(crate) show_thinking: bool,
    pub(crate) tag: Option<String>,
    pub(crate) task: Option<String>,
    pub(crate) tier: Option<Tier>,
    pub(crate) urgency: Option<crate::config::RequestUrgency>,
    pub(crate) optimize: Option<crate::config::OptimizationProfile>,
    pub(crate) agent: Option<String>,
    pub(crate) coordinator: Option<String>,
    pub(crate) coordinator_fingerprint: Option<String>,
    pub(crate) node: Option<String>,
    pub(crate) slot: Option<String>,
    pub(crate) strict_pin: bool,
    pub(crate) allow_swap: bool,
    pub(crate) plan: bool,
    pub(crate) allow_chain: bool,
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
        max_tokens_explicit: false,
        temp: None,
        json_mode: false,
        show_thinking: false,
        tag: None,
        task: None,
        tier: None,
        urgency: None,
        optimize: None,
        agent: None,
        coordinator: None,
        coordinator_fingerprint: None,
        node: None,
        slot: None,
        strict_pin: false,
        allow_swap: false,
        plan: false,
        allow_chain: false,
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
                opts.max_tokens_explicit = true;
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
            "--coordinator" => {
                i += 1;
                opts.coordinator = Some(argv.get(i).ok_or("--coordinator needs a value")?.clone());
            }
            "--coordinator-fingerprint" => {
                i += 1;
                opts.coordinator_fingerprint = Some(
                    argv.get(i)
                        .ok_or("--coordinator-fingerprint needs a value")?
                        .clone(),
                );
            }
            "--node" => {
                i += 1;
                opts.node = Some(argv.get(i).ok_or("--node needs a value")?.clone());
            }
            "--slot" => {
                i += 1;
                opts.slot = Some(argv.get(i).ok_or("--slot needs a value")?.clone());
            }
            "--strict-pin" => opts.strict_pin = true,
            "--tier" => {
                i += 1;
                let raw = argv.get(i).ok_or("--tier needs a value")?;
                opts.tier =
                    Some(Tier::parse(raw).ok_or_else(|| {
                        format!("bad --tier '{raw}' (use small, medium, or large)")
                    })?);
            }
            "--urgency" => {
                i += 1;
                let raw = argv.get(i).ok_or("--urgency needs a value")?;
                opts.urgency =
                    Some(crate::config::RequestUrgency::parse(raw).ok_or_else(|| {
                        format!("bad --urgency '{raw}' (use interactive, normal, or background)")
                    })?);
            }
            "--optimize" => {
                i += 1;
                let raw = argv.get(i).ok_or("--optimize needs a value")?;
                opts.optimize = Some(crate::config::OptimizationProfile::parse(raw).ok_or_else(
                    || {
                        format!(
                            "bad --optimize '{raw}' (use accuracy, speed, cost, balanced, or eco)"
                        )
                    },
                )?);
            }
            "--allow-swap" => opts.allow_swap = true,
            "--plan" => opts.plan = true,
            "--allow-chain" => {
                opts.plan = true;
                opts.allow_chain = true;
            }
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

pub(super) fn read_text(path: &str, what: &str) -> Result<String, String> {
    let p = crate::runtime::expand_home(path);
    fs::read_to_string(&p).map_err(|e| format!("cannot read {what} {path}: {e}"))
}

pub(super) fn system_text(val: Option<&str>) -> Result<Option<String>, String> {
    let Some(v) = val else { return Ok(None) };
    if let Some(p) = v.strip_prefix('@') {
        read_text(p, "system prompt file").map(Some)
    } else {
        Ok(Some(v.to_string()))
    }
}

pub(super) fn read_prompt(val: Option<&str>, required: bool) -> Result<Option<String>, String> {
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

pub(super) async fn resolve_step_model(
    cfg: &Config,
    rt: &NativeRuntime,
    gw: bool,
    target: &str,
    task: Option<&str>,
    tier: Option<Tier>,
    allow_swap: bool,
) -> Result<String, String> {
    resolve_step_model_pair(cfg, rt, gw, target, task, tier, allow_swap)
        .await
        .map(|(m, _)| m)
}

pub(super) async fn resolve_step_model_pair(
    cfg: &Config,
    rt: &NativeRuntime,
    gw: bool,
    target: &str,
    task: Option<&str>,
    tier: Option<Tier>,
    allow_swap: bool,
) -> Result<(String, String), String> {
    let Some((inline_task, inline_tier)) = selector::parse_auto_target(target) else {
        return Ok((target.to_string(), target.to_string()));
    };
    let snaps = cli_use::collect_slot_snapshots(cfg, rt, gw).await;
    let eff_tier = tier.or(inline_tier);
    let req = PickRequest {
        task: task.map(str::to_string).or(inline_task),
        tier: eff_tier,
        allow_swap,
        require_downloaded: true,
        memory_budget_gib: None,
        ..PickRequest::default()
    };
    let pick = selector::select_model(cfg, &snaps, &crate::runtime::is_downloaded, &req)?;
    eprintln!(
        "llm-ask: auto -> {} ({}, {})",
        pick.model,
        pick.tier.as_str(),
        pick.reason
    );
    let gw_api_model = if gw && !allow_swap {
        match eff_tier {
            Some(t) if target.trim().eq_ignore_ascii_case("auto") => {
                format!("auto:{}", t.as_str())
            }
            _ => target.trim().to_string(),
        }
    } else {
        pick.model.clone()
    };
    Ok((pick.model, gw_api_model))
}
