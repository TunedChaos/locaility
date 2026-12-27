// gateway/src/cli_use.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native Rust `llm-use` CLI: load, unload, status, list, up, down, and gateway control.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::http_client;
use crate::runtime::{self, NativeRuntime};
use crate::selector;

const USAGE: &str = "llm-use: load, unload, and inspect local models within the configured slot budget.

  llm-use list                     configured models, downloaded or not, where loaded, tier, tags, pick hint
  llm-use status                   runtime, gateway, slots and what each holds, queue
  llm-use pick [TASK] [opts]       pick the best model or strategy (--tier --prompt --ctx --subtasks --allow-chain --plan --allow-swap --json)
  llm-use plan-task [opts]         compute or apply dynamic per-subtask placement (--task --subtasks --allow-swap --allow-lan-stage --apply --release ID --json)
  llm-use load NAME [--slot S]     load NAME into a slot (prints the API model id)
  llm-use NAME                     same as load
  llm-use unload [NAME]            unload one model, or all models
  llm-use release TASK             end a task's slot hold (frees the slot it claimed)
  llm-use cancel REQUEST_ID [--reason R]  cancel a queued prompt before it starts running
  llm-use up | down [opts]         start the backend (and gateway if enabled) | release holds, unload everything, stop backends
  llm-use run [opts] -- CMD...     unload models, run CMD niced, save output to log file
  llm-use top [--once] [--interval N]  live terminal view of gateway health, slots, queue, usage
  llm-use wait [opts]              block until a gateway event matches (--for open|idle|ready|drained|done|completed|failed|cancelled|TYPES --model --node --task --timeout SECS --since SEQ --no-immediate --stream --json --on-event CMD)
  llm-use gateway start|stop|status";

const COMMANDS: &[&str] = &[
    "list",
    "status",
    "pick",
    "plan-task",
    "load",
    "unload",
    "release",
    "cancel",
    "up",
    "down",
    "run",
    "top",
    "wait",
    "gateway",
    "-h",
    "--help",
    "help",
];

#[path = "cli_use_gateway.rs"]
pub(crate) mod gw;

pub(crate) use gw::take_opt;
pub use gw::{
    admin_headers, collect_slot_snapshots, gateway_is_up, gateway_url, start_gateway_daemon,
};
use gw::{pick_slot, stop_gateway_daemon};

pub async fn run(mut argv: Vec<String>, default_state_dir: PathBuf) -> i32 {
    if argv.first().map(String::as_str) == Some("run") {
        return crate::cli_run::cmd_run(&argv[1..], &default_state_dir).await;
    }
    let allow_download = argv.iter().any(|a| a == "--allow-download");
    argv.retain(|a| a != "--allow-download");
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return 0;
    }
    if !COMMANDS.contains(&argv[0].as_str()) {
        argv.insert(0, "load".to_string());
    }
    let cmd = argv[0].clone();
    let slot = match take_opt(&mut argv, "--slot") {
        Ok(s) => s,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    let config_path = default_state_dir.join("config.json");
    let read_only = matches!(cmd.as_str(), "status" | "list" | "top");
    let loaded = gw::load_view_config(&config_path, read_only);
    let cfg = match loaded {
        Ok(c) => c,
        Err(e) => {
            eprintln!("llm-use: {e}");
            return 2;
        }
    };
    let rt = NativeRuntime::new(cfg.clone(), default_state_dir.clone());
    let gw = gateway_is_up(&cfg).await;

    match cmd.as_str() {
        "list" => {
            let mut loaded: BTreeMap<String, String> = BTreeMap::new();
            if gw {
                let url = format!("{}/admin/slots", gateway_url(&cfg));
                if let Ok((200..=299, body)) =
                    http_client::get_json(&url, &admin_headers(&cfg), 10.0).await
                {
                    if let Some(arr) = body.get("slots").and_then(Value::as_array) {
                        for s in arr {
                            if let (Some(m), Some(sn)) = (
                                s.get("model").and_then(Value::as_str),
                                s.get("name").and_then(Value::as_str),
                            ) {
                                loaded.insert(m.to_string(), sn.to_string());
                            }
                        }
                    }
                }
            } else if rt.running() {
                for (s, m) in rt.assignments().await {
                    loaded.insert(m, s);
                }
            }
            if cfg.models.is_empty() {
                println!(
                    "no models configured; add them to {} (see profiles/)",
                    config_path.display()
                );
            }
            for (name, m) in &cfg.models {
                let state = if let Some(s) = loaded.get(name) {
                    format!("loaded in {s}")
                } else if m.has_external_url() {
                    "external".to_string()
                } else if runtime::is_downloaded(m) {
                    "downloaded".to_string()
                } else {
                    "NOT DOWNLOADED".to_string()
                };
                let ctx = m.context.map_or("?".to_string(), |c| c.to_string());
                let mem = if m.memory_gib > 0.0 {
                    format!("{}", m.memory_gib)
                } else {
                    "?".to_string()
                };
                let tier = selector::infer_tier(name, m).as_str();
                let sz = m.size_gib.map_or("?".to_string(), |s| format!("{s}"));
                println!("{name}  [{state}]  tier={tier}  ctx={ctx}  memory~{mem}G  size~{sz}G");
                if !m.roles.is_empty() || !m.tags.is_empty() {
                    let all: Vec<String> = m.roles.iter().chain(m.tags.iter()).cloned().collect();
                    println!("  roles/tags: {}", all.join(", "));
                }
                if let Some(pick) = &m.pick {
                    println!("  pick: {pick}");
                }
            }
            if !cfg.pools.is_empty() {
                for (name, pool) in &cfg.pools {
                    println!(
                        "{name}  [pool]  strategy={}  overflow={}ms  models={}",
                        pool.strategy.as_str(),
                        pool.overflow_wait_ms,
                        pool.models.join(", ")
                    );
                }
            }
            0
        }
        "pick" => crate::cli_plan::cmd_pick(argv, &cfg, &rt, gw, &default_state_dir).await,
        "plan-task" => crate::cli_plan::cmd_plan_task(argv, &cfg, &rt, gw).await,
        "status" => {
            let up = rt.running() && rt.healthy().await;
            println!(
                "runtime: {} ({})",
                cfg.runtime,
                if up { "up" } else { "down" }
            );
            if gw {
                println!("gateway: {}/v1  (point agents here)", gateway_url(&cfg));
                let hdrs = admin_headers(&cfg);
                if let Ok((_, hv)) =
                    http_client::get_json(&format!("{}/health", gateway_url(&cfg)), &hdrs, 10.0)
                        .await
                {
                    if let Some(t) = hv.get("idle_timeout_s").and_then(Value::as_u64) {
                        println!(
                            "idle auto-unload: {}",
                            if t == 0 {
                                "disabled".to_string()
                            } else {
                                format!("{t}s")
                            }
                        );
                    }
                }
                if let Ok((_, slots_v)) = http_client::get_json(
                    &format!("{}/admin/slots", gateway_url(&cfg)),
                    &hdrs,
                    10.0,
                )
                .await
                {
                    if let Some(arr) = slots_v.get("slots").and_then(Value::as_array) {
                        for s in arr {
                            let idle = s
                                .get("idle_for_s")
                                .and_then(Value::as_u64)
                                .map(|i| format!("  idle={i}s"))
                                .unwrap_or_default();
                            let tps = s
                                .get("ewma_tok_s")
                                .and_then(Value::as_f64)
                                .map(|v| format!("  tok/s={v:.1}"))
                                .unwrap_or_default();
                            let wait = s
                                .get("est_wait_ms")
                                .and_then(Value::as_u64)
                                .filter(|&w| w > 0)
                                .map(|w| format!("  wait={w}ms"))
                                .unwrap_or_default();
                            println!(
                                "  {}  role={}  budget={}G  cap={}  {}  {}  in_flight={}{}{}{}",
                                s.get("name").and_then(Value::as_str).unwrap_or("-"),
                                s.get("role").and_then(Value::as_str).unwrap_or("-"),
                                s.get("memory_gib")
                                    .map(|v| v.to_string())
                                    .unwrap_or_else(|| "-".into()),
                                s.get("max_concurrency")
                                    .map(|v| v.to_string())
                                    .unwrap_or_else(|| "-".into()),
                                s.get("state").and_then(Value::as_str).unwrap_or("-"),
                                s.get("model").and_then(Value::as_str).unwrap_or("-"),
                                s.get("in_flight").and_then(Value::as_u64).unwrap_or(0),
                                idle,
                                tps,
                                wait,
                            );
                        }
                    }
                }
                let mut waiting = Vec::new();
                let mut lb_line: Option<String> = None;
                let mut pool_lines: Vec<String> = Vec::new();
                if let Ok((_, qv)) = http_client::get_json(
                    &format!("{}/admin/queue", gateway_url(&cfg)),
                    &hdrs,
                    10.0,
                )
                .await
                {
                    if let Some(map) = qv.get("models").and_then(Value::as_object) {
                        for (k, v) in map {
                            let w = v.get("waiting").and_then(Value::as_u64).unwrap_or(0);
                            if w > 0 {
                                waiting.push(format!("{k}={w}"));
                            }
                        }
                    }
                    if let Some(lb) = qv.get("load_balancing").and_then(Value::as_object) {
                        let mode = lb.get("mode").and_then(Value::as_str).unwrap_or("adaptive");
                        let hits = lb.get("affinity_hits").and_then(Value::as_u64).unwrap_or(0);
                        let misses = lb
                            .get("affinity_misses")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let spills = lb
                            .get("affinity_spills")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let overflows = lb
                            .get("pool_overflows")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let skips = lb
                            .get("scale_out_skips")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let mut parts = vec![format!("mode={mode}")];
                        if hits + misses + spills > 0 {
                            parts.push(format!("affinity={hits}/{}", hits + misses + spills));
                        }
                        if spills > 0 {
                            parts.push(format!("spills={spills}"));
                        }
                        if overflows > 0 {
                            parts.push(format!("overflows={overflows}"));
                        }
                        if skips > 0 {
                            parts.push(format!("scale_out_skips={skips}"));
                        }
                        lb_line = Some(parts.join("  "));
                    }
                    if let Some(pools) = qv.get("pools").and_then(Value::as_object) {
                        for (pname, pv) in pools {
                            let strat = pv
                                .get("strategy")
                                .and_then(Value::as_str)
                                .unwrap_or("quality_first");
                            let members: Vec<String> = pv
                                .get("members")
                                .and_then(Value::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|m| {
                                            let mn = m.get("model")?.as_str()?;
                                            let st = if m.get("ready").and_then(Value::as_bool)
                                                == Some(true)
                                            {
                                                "ready"
                                            } else if m.get("healthy").and_then(Value::as_bool)
                                                == Some(true)
                                            {
                                                "idle"
                                            } else {
                                                "down"
                                            };
                                            Some(format!("{mn}({st})"))
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            pool_lines.push(format!(
                                "  {pname}  strategy={strat}  members={}",
                                members.join(", ")
                            ));
                        }
                    }
                }
                println!(
                    "queue: {}",
                    if waiting.is_empty() {
                        "empty".to_string()
                    } else {
                        waiting.join(", ")
                    }
                );
                if let Some(line) = lb_line {
                    println!("load balancing: {line}");
                }
                if !pool_lines.is_empty() {
                    println!("pools:");
                    for line in pool_lines {
                        println!("{line}");
                    }
                }
            } else {
                println!("gateway: not running");
                println!("endpoint: {}/v1", rt.base_url());
                let held = if up {
                    rt.assignments().await
                } else {
                    BTreeMap::new()
                };
                for s in runtime::slots_or_default(&cfg) {
                    println!(
                        "  {}  role={}  budget={}G  cap={}  {}",
                        s.name,
                        s.role,
                        s.memory_gib,
                        s.max_concurrency,
                        held.get(&s.name).map(String::as_str).unwrap_or("-")
                    );
                }
            }
            0
        }
        "load" => {
            let Some(name) = argv.get(1) else {
                eprintln!("llm-use: usage: llm-use load NAME [--slot S]");
                return 2;
            };
            let Some(m) = cfg.models.get(name) else {
                eprintln!("llm-use: unknown model '{name}' (see: llm-use list)");
                return 2;
            };
            if !allow_download && !runtime::is_downloaded(m) {
                eprintln!("llm-use: '{name}' is not downloaded yet; re-run with --allow-download");
                return 3;
            }
            if gw {
                let mut body = json!({"model": name});
                if let Some(s) = &slot {
                    body["slot"] = Value::String(s.clone());
                }
                let url = format!("{}/admin/load", gateway_url(&cfg));
                let timeout = cfg.load_timeout.unwrap_or(900.0) + 60.0;
                match http_client::post_json(&url, &admin_headers(&cfg), &body, timeout).await {
                    Ok((200..=299, res)) => {
                        let sname = res.get("name").and_then(Value::as_str).unwrap_or("a slot");
                        eprintln!(
                            "llm-use: {name} ready in {sname}; use {}/v1",
                            gateway_url(&cfg)
                        );
                        println!("{}", rt.api_model(name));
                        0
                    }
                    Ok((code, res)) => {
                        let msg = res
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        eprintln!("llm-use: gateway: HTTP {code} {msg}");
                        if matches!(code, 400 | 404 | 413) {
                            2
                        } else {
                            5
                        }
                    }
                    Err(e) => {
                        eprintln!("llm-use: gateway: {e}");
                        5
                    }
                }
            } else {
                let assignments = rt.assignments().await;
                if let Some((existing_slot, _)) = assignments
                    .iter()
                    .find(|(_, mod_name)| mod_name.as_str() == name)
                {
                    eprintln!(
                        "llm-use: {name} ready in {existing_slot} at {}/v1",
                        rt.base_url()
                    );
                    println!("{}", rt.api_model(name));
                    return 0;
                }
                let slots = runtime::slots_or_default(&cfg);
                let wanted = slot
                    .as_deref()
                    .or_else(|| m.pin.as_ref().and_then(Value::as_str));
                let (target, evict) =
                    match pick_slot(&slots, name, m.memory_gib, wanted, &assignments) {
                        Ok(pair) => pair,
                        Err(e) => {
                            eprintln!("llm-use: {e}");
                            return 2;
                        }
                    };
                if let Some(prev) = evict {
                    let _ = rt.unload_slot(Some(&prev), &target.name).await;
                }
                match rt.load_slot(name, &target.name, allow_download).await {
                    Ok(res) => {
                        eprintln!("llm-use: {name} ready in {} at {}/v1", target.name, res.url);
                        println!("{}", res.api_model.unwrap_or_else(|| rt.api_model(name)));
                        0
                    }
                    Err(e) => {
                        eprintln!("llm-use: {e}");
                        5
                    }
                }
            }
        }
        "unload" => {
            let force = argv.iter().any(|a| a == "--force");
            let agent = take_opt(&mut argv, "--agent").ok().flatten().or_else(|| {
                std::env::var("LOCAILITY_AGENT")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
            let task = take_opt(&mut argv, "--task").ok().flatten();
            let name = argv
                .iter()
                .skip(1)
                .find(|a| !a.starts_with("--"))
                .map(String::as_str);
            if gw && !force {
                let stop =
                    gw::cooperative_unload(&cfg, name, task.as_deref(), agent.as_deref()).await;
                if !stop.kept.is_empty() {
                    eprintln!(
                        "llm-use: left loaded for other users: {}; use --force to unload anyway",
                        stop.kept.join(", ")
                    );
                    return 0;
                }
                if !stop.checked {
                    return 5;
                }
                eprintln!("llm-use: unloaded {}", name.unwrap_or("all models"));
                return 0;
            }
            if gw {
                let body = match name {
                    Some(n) => json!({"model": n}),
                    None => json!({"all": true}),
                };
                let url = format!("{}/admin/unload", gateway_url(&cfg));
                match http_client::post_json(&url, &admin_headers(&cfg), &body, 1800.0).await {
                    Ok((200..=299, _)) => {}
                    Ok((code, _)) => {
                        eprintln!("llm-use: gateway HTTP {code}");
                        return 5;
                    }
                    Err(e) => {
                        eprintln!("llm-use: gateway: {e}");
                        return 5;
                    }
                }
            } else {
                for (s, m) in rt.assignments().await {
                    if name.is_none() || name == Some(m.as_str()) {
                        let _ = rt.unload_slot(Some(&m), &s).await;
                    }
                }
            }
            eprintln!("llm-use: unloaded {}", name.unwrap_or("all models"));
            0
        }
        "cancel" => {
            let reason = match take_opt(&mut argv, "--reason") {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("llm-use: {e}");
                    return 2;
                }
            };
            let Some(request_id) = argv.get(1).map(String::as_str) else {
                eprintln!("llm-use: cancel needs a queued request_id");
                return 2;
            };
            if !gw {
                eprintln!("llm-use: gateway is not up; nothing to cancel");
                return 5;
            }
            let url = format!(
                "{}/admin/queue/{}/cancel",
                gateway_url(&cfg),
                http_client::url_encode_component(request_id)
            );
            let body = match reason {
                Some(r) => json!({"reason": r}),
                None => json!({}),
            };
            match http_client::post_json(&url, &admin_headers(&cfg), &body, 30.0).await {
                Ok((200..=299, res)) => {
                    let model = res.get("model").and_then(Value::as_str).unwrap_or("?");
                    let r = res
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("user_cancelled");
                    eprintln!(
                        "llm-use: cancelled queued prompt {request_id} (model: {model}, reason: {r})"
                    );
                    0
                }
                Ok((409, _)) => {
                    eprintln!(
                        "llm-use: prompt {request_id} is already running and cannot be cancelled via queue cancel"
                    );
                    1
                }
                Ok((404, _)) => {
                    eprintln!("llm-use: no queued prompt with request_id '{request_id}'");
                    2
                }
                Ok((code, res)) => {
                    let msg = res
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    eprintln!("llm-use: gateway HTTP {code} {msg}");
                    5
                }
                Err(e) => {
                    eprintln!("llm-use: gateway: {e}");
                    5
                }
            }
        }
        "release" => {
            let Some(task) = argv.get(1).map(String::as_str) else {
                eprintln!("llm-use: release needs a task id");
                return 2;
            };
            if !gw {
                eprintln!("llm-use: gateway is not up; nothing to release");
                return 5;
            }
            let url = format!("{}/admin/tasks/{}/release", gateway_url(&cfg), task);
            match http_client::post_json(&url, &admin_headers(&cfg), &json!({}), 30.0).await {
                Ok((200..=299, body)) => {
                    let freed = body
                        .get("released")
                        .and_then(Value::as_array)
                        .map_or(0, |a| a.len());
                    if freed == 0 {
                        eprintln!("llm-use: no task hold for {task}");
                    } else {
                        eprintln!("llm-use: released task {task} ({freed} slot hold(s) freed)");
                    }
                    0
                }
                Ok((code, _)) => {
                    eprintln!("llm-use: gateway HTTP {code}");
                    5
                }
                Err(e) => {
                    eprintln!("llm-use: gateway: {e}");
                    5
                }
            }
        }
        "up" => {
            if cfg.runtime == "llamacpp" {
                if let Err(e) = rt.up().await {
                    eprintln!("llm-use: {e}");
                    return 5;
                }
            }
            if !gw {
                if let Err(e) = start_gateway_daemon(&cfg, &config_path, &default_state_dir).await {
                    eprintln!("llm-use: {e}");
                    return 5;
                }
            }
            let endpoint = if gateway_is_up(&cfg).await {
                gateway_url(&cfg)
            } else {
                rt.base_url()
            };
            eprintln!("llm-use: ready; point agents at {endpoint}/v1");
            0
        }
        "down" => {
            // Cross-agent contention: unless --force is given, down is
            // cooperative. It releases only the caller's own task hold and
            // leaves loaded any model another task or agent is using (in
            // flight, held, or used recently). The idle timeout reclaims it.
            // --force restores the full stop: release holds, unload all,
            // stop backends.
            let force = argv.iter().any(|a| a == "--force");
            let agent = take_opt(&mut argv, "--agent").ok().flatten().or_else(|| {
                std::env::var("LOCAILITY_AGENT")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
            let task = match take_opt(&mut argv, "--task") {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("llm-use: {e}");
                    return 2;
                }
            };
            if gw && !force {
                let stopped =
                    gw::cooperative_down(&cfg, &rt, task.as_deref(), agent.as_deref()).await;
                if stopped {
                    eprintln!("llm-use: models unloaded and backends stopped; the gateway stays up (llm-use gateway stop)");
                } else {
                    eprintln!("llm-use: backends left running for other users");
                }
                return 0;
            }
            if gw {
                let release_url = match &task {
                    Some(t) => format!("{}/admin/tasks/{}/release", gateway_url(&cfg), t),
                    None => format!("{}/admin/tasks/release-all", gateway_url(&cfg)),
                };
                if let Err(e) =
                    http_client::post_json(&release_url, &admin_headers(&cfg), &json!({}), 30.0)
                        .await
                {
                    eprintln!("llm-use: task hold release failed ({e}); continuing");
                }
                let url = format!("{}/admin/unload", gateway_url(&cfg));
                if let Err(e) = http_client::post_json(
                    &url,
                    &admin_headers(&cfg),
                    &json!({"all": true}),
                    1800.0,
                )
                .await
                {
                    eprintln!("llm-use: gateway unload failed ({e}); stopping backends anyway");
                }
            }
            rt.down();
            let held = match &task {
                Some(t) => format!("task {t}'s holds, "),
                None => "all task holds, ".to_string(),
            };
            let note = if gw {
                "; the gateway stays up (llm-use gateway stop)"
            } else {
                ""
            };
            eprintln!("llm-use: released {held}models unloaded and backends stopped{note}");
            0
        }
        "top" => crate::cli_top::cmd_top(&argv[1..], &cfg).await,
        "wait" => crate::cli_wait::cmd_wait(&argv[1..], &cfg, slot).await,
        "gateway" => {
            let sub = argv.get(1).map(String::as_str).unwrap_or("status");
            match sub {
                "start" => match start_gateway_daemon(&cfg, &config_path, &default_state_dir).await
                {
                    Ok(u) => {
                        println!("{u}/v1");
                        0
                    }
                    Err(e) => {
                        eprintln!("llm-use: {e}");
                        5
                    }
                },
                "stop" => {
                    if stop_gateway_daemon(&default_state_dir) {
                        eprintln!("llm-use: gateway stopped");
                    } else {
                        eprintln!("llm-use: no gateway started by llm-use");
                    }
                    0
                }
                _ => {
                    if gw {
                        println!("up at {}/v1", gateway_url(&cfg));
                    } else {
                        println!("not running");
                    }
                    0
                }
            }
        }
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn take_opt_extracts_and_removes_flag() {
        let mut argv = vec![
            "load".into(),
            "qwen4".into(),
            "--slot".into(),
            "slot2".into(),
        ];
        let got = take_opt(&mut argv, "--slot").unwrap();
        assert_eq!(got.as_deref(), Some("slot2"));
        assert_eq!(argv, vec!["load", "qwen4"]);
    }

    #[test]
    fn gateway_url_respects_env_override() {
        let _lock = crate::kit::test_env::lock_env();
        let cfg = Config::default();
        let _url =
            crate::kit::test_env::EnvGuard::set("LOCAILITY_GATEWAY_URL", "http://127.0.0.1:19999/");
        assert_eq!(gateway_url(&cfg), "http://127.0.0.1:19999");
    }
}
