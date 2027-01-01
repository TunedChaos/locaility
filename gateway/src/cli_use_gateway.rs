// gateway/src/cli_use_gateway.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Gateway lifecycle, admin headers, and slot snapshot helpers for `llm-use`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::config::{Config, SlotConfig};
use crate::http_client;
use crate::runtime::{self, NativeRuntime};
use crate::selector::SlotSnapshot;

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

pub(crate) fn stop_gateway_daemon(state_dir: &Path) -> bool {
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

pub(super) fn pick_slot<'a>(
    slots: &'a [SlotConfig],
    model_name: &str,
    mem: f64,
    wanted: Option<&str>,
    assignments: &BTreeMap<String, String>,
) -> Result<(&'a SlotConfig, Option<String>), String> {
    if let Some(w) = wanted {
        let s = slots
            .iter()
            .find(|s| {
                let u = s.uuid.as_deref().unwrap_or("");
                crate::slot_identity::matches_entity_ref(&s.name, u, w)
            })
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
        let base = gateway_url(cfg);
        let hdrs = admin_headers(cfg);
        let mut node_health: BTreeMap<String, bool> = BTreeMap::new();
        let mut node_tags: BTreeMap<String, Vec<String>> = BTreeMap::new();
        node_health.insert("local".to_string(), true);
        if let Ok((200..=299, nodes_body)) =
            http_client::get_json(&format!("{base}/admin/nodes"), &hdrs, 5.0).await
        {
            if let Some(nodes) = nodes_body.get("nodes").and_then(Value::as_array) {
                for n in nodes {
                    let Some(name) = n.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let state_ok = n.get("state").and_then(Value::as_str) != Some("down");
                    let enabled = n.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                    node_health.insert(name.to_string(), state_ok && enabled);
                    if let Some(tags) = n.get("tags").and_then(Value::as_array) {
                        node_tags.insert(
                            name.to_string(),
                            tags.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect(),
                        );
                    }
                }
            }
        }
        let url = format!("{base}/admin/slots");
        if let Ok((200..=299, body)) = http_client::get_json(&url, &hdrs, 10.0).await {
            if let Some(arr) = body.get("slots").and_then(Value::as_array) {
                return arr
                    .iter()
                    .map(|s| {
                        let node = s
                            .get("node")
                            .and_then(Value::as_str)
                            .filter(|v| !v.is_empty())
                            .unwrap_or("local")
                            .to_string();
                        let tags = node_tags
                            .get(&node)
                            .cloned()
                            .unwrap_or_else(|| crate::sched_nodes::node_tags(cfg, &node).to_vec());
                        SlotSnapshot {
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
                            in_flight: s.get("in_flight").and_then(Value::as_u64).unwrap_or(0)
                                as usize,
                            max_concurrency: s
                                .get("max_concurrency")
                                .and_then(Value::as_u64)
                                .unwrap_or(1)
                                .max(1) as usize,
                            node_healthy: node_health.get(&node).copied().unwrap_or(true),
                            node_tags: tags,
                            node,
                        }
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
            let node = s
                .node
                .as_deref()
                .filter(|v| !v.is_empty())
                .unwrap_or("local")
                .to_string();
            let node_healthy = cfg.nodes.get(&node).is_none_or(|n| n.enabled);
            let node_tags = crate::sched_nodes::node_tags(cfg, &node).to_vec();
            SlotSnapshot {
                name: s.name,
                memory_gib: s.memory_gib,
                model,
                ready,
                device,
                node,
                in_flight: 0,
                max_concurrency: s.max_concurrency.max(1),
                node_healthy,
                node_tags,
            }
        })
        .collect()
}

/// Outcome of a cooperative stop request.
pub struct CoopStop {
    /// Slots the gateway kept loaded because another user is using them.
    pub kept: Vec<String>,
    /// False when the gateway could not be asked; the caller must not stop
    /// the backend in that case.
    pub checked: bool,
}

/// Ask the gateway to unload cooperatively: slots another task or agent is
/// using stay loaded. `model` None means every model.
pub async fn cooperative_unload(
    cfg: &Config,
    model: Option<&str>,
    task: Option<&str>,
    agent: Option<&str>,
) -> CoopStop {
    let mut body = json!({"cooperative": true});
    match model {
        Some(m) => body["model"] = json!(m),
        None => body["all"] = json!(true),
    }
    if let Some(t) = task {
        body["task"] = json!(t);
    }
    if let Some(a) = agent {
        body["agent"] = json!(a);
    }
    let url = format!("{}/admin/unload", gateway_url(cfg));
    match http_client::post_json(&url, &admin_headers(cfg), &body, 1800.0).await {
        Ok((200..=299, res)) => {
            let kept = res
                .get("kept")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|k| {
                            format!(
                                "{} ({})",
                                k.get("model").and_then(Value::as_str).unwrap_or("?"),
                                k.get("reason").and_then(Value::as_str).unwrap_or("in use")
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            CoopStop {
                kept,
                checked: true,
            }
        }
        Ok((code, _)) => {
            eprintln!(
                "llm-use: gateway HTTP {code} on cooperative unload; leaving backends running"
            );
            CoopStop {
                kept: Vec::new(),
                checked: false,
            }
        }
        Err(e) => {
            eprintln!("llm-use: gateway: {e}; leaving backends running");
            CoopStop {
                kept: Vec::new(),
                checked: false,
            }
        }
    }
}

/// Release one task hold.
pub async fn release_task_hold(cfg: &Config, task: &str) {
    let url = format!(
        "{}/admin/tasks/{}/release",
        gateway_url(cfg),
        http_client::url_encode_component(task)
    );
    let _ = http_client::post_json(&url, &admin_headers(cfg), &json!({}), 30.0).await;
}

/// Release every task hold.
pub async fn release_all_holds(cfg: &Config) {
    let url = format!("{}/admin/tasks/release-all", gateway_url(cfg));
    let _ = http_client::post_json(&url, &admin_headers(cfg), &json!({}), 30.0).await;
}

/// Cooperative shutdown shared by llm-use down, llm-use run and llm-ask --down.
/// Returns true when the backends were stopped, false when they were left
/// running for other users.
pub async fn cooperative_down(
    cfg: &Config,
    rt: &NativeRuntime,
    task: Option<&str>,
    agent: Option<&str>,
) -> bool {
    if let Some(t) = task {
        release_task_hold(cfg, t).await;
    }
    let stop = cooperative_unload(cfg, None, task, agent).await;
    if !stop.checked {
        return false;
    }
    if !stop.kept.is_empty() {
        eprintln!(
            "llm-use: left loaded for other users: {}; the idle timeout unloads them later (use --force to stop anyway)",
            stop.kept.join(", ")
        );
        return false;
    }
    if task.is_none() {
        release_all_holds(cfg).await;
    }
    rt.down();
    true
}

/// Config for read-only llm-use views: defaults when the file is missing.
pub fn load_view_config(path: &std::path::Path, read_only: bool) -> Result<Config, String> {
    if read_only && !path.exists() {
        Ok(Config::default())
    } else {
        Config::load(path)
    }
}

/// Render `llm-use status` against the live gateway (slots, queue, LB, pools, and holds).
pub async fn print_gateway_status(cfg: &Config) {
    println!("gateway: {}/v1  (point agents here)", gateway_url(cfg));
    let hdrs = admin_headers(cfg);
    if let Ok((_, hv)) =
        http_client::get_json(&format!("{}/health", gateway_url(cfg)), &hdrs, 10.0).await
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
    if let Ok((_, slots_v)) =
        http_client::get_json(&format!("{}/admin/slots", gateway_url(cfg)), &hdrs, 10.0).await
    {
        if let Some(arr) = slots_v.get("slots").and_then(Value::as_array) {
            for s in arr {
                let mode_tag = crate::mode_display::format_cli_mode_tag(
                    s.get("execution_mode")
                        .and_then(Value::as_str)
                        .or_else(|| s.get("device").and_then(Value::as_str)),
                    s.get("runtime").and_then(Value::as_str),
                );
                let mode_part = if mode_tag.is_empty() {
                    String::new()
                } else {
                    format!("  {mode_tag}")
                };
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
                let uuid_part = s
                    .get("uuid")
                    .and_then(Value::as_str)
                    .filter(|u| !u.is_empty())
                    .map(|u| format!("  uuid={u}"))
                    .unwrap_or_default();
                println!(
                    "  {}{}  role={}{}  budget={}G  cap={}  {}  {}  in_flight={}{}{}{}",
                    s.get("name").and_then(Value::as_str).unwrap_or("-"),
                    uuid_part,
                    s.get("role").and_then(Value::as_str).unwrap_or("-"),
                    mode_part,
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
    let mut hold_lines: Vec<String> = Vec::new();
    if let Ok((_, qv)) =
        http_client::get_json(&format!("{}/admin/queue", gateway_url(cfg)), &hdrs, 10.0).await
    {
        if let Some(map) = qv.get("models").and_then(Value::as_object) {
            for (k, v) in map {
                let w = v.get("waiting").and_then(Value::as_u64).unwrap_or(0);
                if w > 0 {
                    let first_mode = v
                        .get("execution_modes")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(Value::as_str)
                        .or_else(|| {
                            v.get("eligible_modes")
                                .and_then(Value::as_array)
                                .and_then(|a| a.first())
                                .and_then(Value::as_str)
                        });
                    let mtag = crate::mode_display::format_cli_mode_tag(
                        first_mode,
                        v.get("runtime").and_then(Value::as_str),
                    );
                    waiting.push(format!("{k}{mtag}={w}"));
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
            if let Some(urg) = lb.get("default_urgency").and_then(Value::as_str) {
                parts.push(format!("urgency={urg}"));
            }
            if let Some(prof) = lb.get("cost_profile").and_then(Value::as_str) {
                parts.push(format!("profile={prof}"));
            }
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
                                let st = if m.get("ready").and_then(Value::as_bool) == Some(true) {
                                    "ready"
                                } else if m.get("healthy").and_then(Value::as_bool) == Some(true) {
                                    "idle"
                                } else {
                                    "down"
                                };
                                let mtag = crate::mode_display::format_cli_mode_tag(
                                    m.get("execution_mode").and_then(Value::as_str),
                                    m.get("runtime").and_then(Value::as_str),
                                );
                                Some(format!("{mn}{mtag}({st})"))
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
        if let Some(holds) = qv.get("holds").and_then(Value::as_array) {
            for h in holds {
                let task = h.get("task").and_then(Value::as_str).unwrap_or("?");
                let slot = h.get("slot").and_then(Value::as_str).unwrap_or("-");
                let node = h.get("node").and_then(Value::as_str).unwrap_or("local");
                let model = h.get("model").and_then(Value::as_str).unwrap_or("-");
                let mtag = crate::mode_display::format_cli_mode_tag(
                    h.get("execution_mode").and_then(Value::as_str),
                    h.get("runtime").and_then(Value::as_str),
                );
                let rounds = h.get("rounds").and_then(Value::as_u64).unwrap_or(0);
                hold_lines.push(format!(
                    "  {task}  slot={slot}@{node}  model={model}{mtag}  rounds={rounds}"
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
    if !hold_lines.is_empty() {
        println!("task holds:");
        for line in hold_lines {
            println!("{line}");
        }
    }
}
