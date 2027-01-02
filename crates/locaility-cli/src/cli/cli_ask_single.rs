// crates/locaility-cli/src/cli/cli_ask_single.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Single-prompt execution helper (`ask_single`) shared with `locaility_ask` MCP.

use std::path::Path;
use std::time::Instant;

use serde_json::{json, Value};

use super::parse::{
    new_task_id, read_text, resolve_agent, resolve_step_model, split_think, strip_json_fence,
    system_text, task_headers,
};
use super::{stream_http, DEFAULT_MAX_TOKENS, TIMEOUT_S};
use crate::cli_use;
use crate::clock;
use crate::config::Config;
use crate::http_client;
use crate::runtime::NativeRuntime;
use crate::selector::Tier;
use crate::usage::{UsageDb, UsageRecord};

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
    let remote_active =
        crate::lan::ask_bridge::is_remote_coordinator_active(state_dir, &cfg, None, None)?;
    let gw = !remote_active && cli_use::gateway_is_up(&cfg).await;
    let agent = resolve_agent(p.agent.as_deref(), "locaility-mcp");
    let resolved_model = if remote_active {
        p.model.clone()
    } else {
        resolve_step_model(
            &cfg,
            &rt,
            gw,
            &p.model,
            p.task.as_deref(),
            p.tier,
            p.allow_swap,
        )
        .await?
    };

    let mut files_txt = String::new();
    for f in &p.files {
        let txt = read_text(f, "file")?;
        files_txt.push_str(&format!("--- file: {f} ---\n{txt}\n--- end file ---\n\n"));
    }
    let prompt_msg = format!("{files_txt}{}", p.prompt);
    let sys_txt = system_text(p.system.as_deref())?;

    let (endpoint, api_model) = if remote_active || gw {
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
    if !gw && !remote_active {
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
    if gw || remote_active {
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
    let (status, res, resp_hdrs) = if let Some(rem) =
        crate::lan::ask_bridge::maybe_post_remote_chat(
            state_dir, &cfg, None, None, &hdrs, &body, TIMEOUT_S,
        )
        .await
    {
        rem?
    } else {
        let url = format!("{endpoint}/v1/chat/completions");
        stream_http::post_chat_stream_or_json(&url, &hdrs, &body, TIMEOUT_S).await?
    };
    if let Some(reason) = http_client::cancelled_prompt_reason(status, &resp_hdrs, &res) {
        return Err(format!(
            "prompt_cancelled_by_user (reason: {reason}): {}",
            crate::error::CANCELLED_PROMPT_MESSAGE
        ));
    }
    if status >= 400 || res.get("error").is_some_and(|v| !v.is_null()) {
        return Err(format!("HTTP {status}: {res}"));
    }
    if !gw && !remote_active {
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
    if p.down && !remote_active {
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
