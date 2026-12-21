// gateway/src/cli_use.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native Rust `llm-use` CLI: load, unload, status, list, up, down, and gateway control.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::config::{Config, SlotConfig};
use crate::http_client;
use crate::runtime::{self, NativeRuntime};
use crate::selector::{self, PickRequest, SlotSnapshot, Tier};

const USAGE: &str = "llm-use: load, unload, and inspect local models within the configured slot budget.

  llm-use list                     configured models, downloaded or not, where loaded, tier, tags, pick hint
  llm-use status                   runtime, gateway, slots and what each holds, queue
  llm-use pick [TASK] [opts]       pick the best model for TASK (--tier small|medium|large --allow-swap --json)
  llm-use load NAME [--slot S]     load NAME into a slot (prints the API model id)
  llm-use NAME                     same as load
  llm-use unload [NAME]            unload one model, or all models
  llm-use release TASK             end a task's slot hold (frees the slot it claimed)
  llm-use up | down [opts]         start the backend (and gateway if enabled) | release holds, unload everything, stop backends
  llm-use run [opts] -- CMD...     unload models, run CMD niced, save output to log file
  llm-use top [--once] [--interval N]  live terminal view of gateway health, slots, queue, usage
  llm-use wait [opts]              block until a gateway event matches (--for open|idle|ready|drained|done|completed|failed|TYPES --model --node --task --timeout SECS --since SEQ --no-immediate --stream --json --on-event CMD)
  llm-use gateway start|stop|status";

const COMMANDS: &[&str] = &[
    "list", "status", "pick", "load", "unload", "release", "up", "down", "run", "top", "wait",
    "gateway", "-h", "--help", "help",
];

pub fn gateway_url(cfg: &Config) -> String {
    if let Ok(env) = std::env::var("LOCAILITY_GATEWAY_URL") {
        let trimmed = env.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    format!("http://{}:{}", cfg.gateway.host, cfg.gateway.port)
}

pub fn admin_headers(cfg: &Config) -> Vec<(&'static str, String)> {
    http_client::bearer_headers(&cfg.gateway.admin_token_env)
}

pub async fn gateway_is_up(cfg: &Config) -> bool {
    let url = format!("{}/health", gateway_url(cfg));
    matches!(
        http_client::get_json(&url, &[], 2.0).await,
        Ok((200..=299, v)) if v.get("status").and_then(Value::as_str) == Some("ok")
    )
}

pub async fn start_gateway_daemon(
    cfg: &Config,
    config_path: &Path,
    state_dir: &Path,
) -> Result<String, String> {
    if gateway_is_up(cfg).await {
        return Ok(gateway_url(cfg));
    }
    fs::create_dir_all(state_dir).map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate binary: {e}"))?;
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(state_dir.join("gateway.log"))
        .map_err(|e| format!("cannot open gateway.log: {e}"))?;
    let log_err = log_file.try_clone().map_err(|e| e.to_string())?;

    let args = vec![
        "--config".to_string(),
        config_path.to_string_lossy().to_string(),
        "--state-dir".to_string(),
        state_dir.to_string_lossy().to_string(),
    ];
    let mut cmd = if runtime::which("nice").is_some() {
        let mut c = Command::new("nice");
        c.arg("-n").arg("5").arg(&exe).args(&args);
        c
    } else {
        let mut c = Command::new(&exe);
        c.args(&args);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start gateway: {e}"))?;
    let pid = child.id() as i64;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let pidfile = state_dir.join("gateway.json");
    let _ = fs::write(
        &pidfile,
        serde_json::to_string_pretty(&json!({"pid": pid, "started": now})).unwrap_or_default(),
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        if gateway_is_up(cfg).await {
            std::mem::forget(child);
            return Ok(gateway_url(cfg));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    Err(format!(
        "gateway did not start; see {}",
        state_dir.join("gateway.log").display()
    ))
}

fn stop_gateway_daemon(state_dir: &Path) -> bool {
    let pidfile = state_dir.join("gateway.json");
    let pid = fs::read_to_string(&pidfile)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("pid").and_then(Value::as_i64));
    let _ = fs::remove_file(&pidfile);
    if let Some(p) = pid {
        runtime::stop_pid(p);
        return true;
    }
    false
}

fn pick_slot<'a>(
    slots: &'a [SlotConfig],
    model_name: &str,
    mem: f64,
    wanted: Option<&str>,
    assignments: &BTreeMap<String, String>,
) -> Result<(&'a SlotConfig, Option<String>), String> {
    if let Some(w) = wanted {
        let s = slots
            .iter()
            .find(|s| s.name == w)
            .ok_or_else(|| format!("unknown slot '{w}'"))?;
        if s.memory_gib < mem {
            return Err(format!(
                "model '{model_name}' needs {mem} GiB but slot '{w}' has {} GiB",
                s.memory_gib
            ));
        }
        return Ok((s, assignments.get(&s.name).cloned()));
    }
    let fitting: Vec<&SlotConfig> = slots.iter().filter(|s| s.memory_gib >= mem).collect();
    if fitting.is_empty() {
        return Err(format!(
            "model '{model_name}' ({mem} GiB) does not fit any slot"
        ));
    }
    if let Some(empty) = fitting
        .iter()
        .copied()
        .filter(|s| !assignments.contains_key(&s.name))
        .min_by(|a, b| a.memory_gib.total_cmp(&b.memory_gib))
    {
        return Ok((empty, None));
    }
    let chosen = fitting[0];
    Ok((chosen, assignments.get(&chosen.name).cloned()))
}

pub(crate) fn take_opt(argv: &mut Vec<String>, flag: &str) -> Result<Option<String>, String> {
    if let Some(pos) = argv.iter().position(|a| a == flag) {
        if pos + 1 >= argv.len() {
            return Err(format!("{flag} needs a value"));
        }
        let val = argv[pos + 1].clone();
        argv.drain(pos..=pos + 1);
        return Ok(Some(val));
    }
    Ok(None)
}

pub async fn collect_slot_snapshots(
    cfg: &Config,
    rt: &NativeRuntime,
    gw: bool,
) -> Vec<SlotSnapshot> {
    if gw {
        let url = format!("{}/admin/slots", gateway_url(cfg));
        if let Ok((200..=299, body)) = http_client::get_json(&url, &admin_headers(cfg), 10.0).await
        {
            if let Some(arr) = body.get("slots").and_then(Value::as_array) {
                return arr
                    .iter()
                    .map(|s| SlotSnapshot {
                        name: s
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("slot")
                            .to_string(),
                        memory_gib: s.get("memory_gib").and_then(Value::as_f64).unwrap_or(0.0),
                        model: s.get("model").and_then(Value::as_str).map(str::to_string),
                        ready: s.get("state").and_then(Value::as_str) == Some("ready"),
                        device: s
                            .get("device")
                            .and_then(Value::as_str)
                            .unwrap_or("gpu")
                            .to_string(),
                    })
                    .collect();
            }
        }
    }
    let held = if rt.running() {
        rt.assignments().await
    } else {
        BTreeMap::new()
    };
    runtime::slots_or_default(cfg)
        .into_iter()
        .map(|s| {
            let model = held.get(&s.name).cloned();
            let ready = model.is_some();
            let device =
                crate::device::effective_device(&s, &crate::hardware::cached_profile()).to_string();
            SlotSnapshot {
                name: s.name,
                memory_gib: s.memory_gib,
                model,
                ready,
                device,
            }
        })
        .collect()
}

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
    let cfg = match Config::load(&config_path) {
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
            0
        }
        "pick" => {
            let allow_swap = argv.iter().any(|a| a == "--allow-swap");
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
            let task = argv
                .iter()
                .skip(1)
                .find(|a| *a != "--allow-swap" && *a != "--json")
                .cloned();
            let snaps = collect_slot_snapshots(&cfg, &rt, gw).await;
            let req = PickRequest {
                task,
                tier: tier_opt,
                allow_swap,
                require_downloaded: true,
                memory_budget_gib: None,
            };
            match selector::select_model(&cfg, &snaps, &runtime::is_downloaded, &req) {
                Ok(pick) => {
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
                            println!(
                                "  {}  role={}  budget={}G  cap={}  {}  {}  in_flight={}{}",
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
                            );
                        }
                    }
                }
                let mut waiting = Vec::new();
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
                }
                println!(
                    "queue: {}",
                    if waiting.is_empty() {
                        "empty".to_string()
                    } else {
                        waiting.join(", ")
                    }
                );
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
            let name = argv.get(1).map(String::as_str);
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
            // Issue #16: down releases task holds before unloading, so no slot
            // is left claimed. `--task <id>` releases just that task; bare
            // `down` releases every hold.
            let task = match take_opt(&mut argv, "--task") {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("llm-use: {e}");
                    return 2;
                }
            };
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

    #[test]
    fn take_opt_extracts_and_removes_flag() {
        let mut argv = vec![
            "load".into(),
            "qwen4".into(),
            "--slot".into(),
            "slot2".into(),
        ];
        assert_eq!(
            take_opt(&mut argv, "--slot").unwrap().as_deref(),
            Some("slot2")
        );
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
