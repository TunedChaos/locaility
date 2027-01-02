// crates/locaility-server/src/sharding/distributed_exec.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 5 coordinator-side experimental `vLLM` + Ray and `SGLang`
//! multi-node sharded slot orchestration, all-node weight presence preflight,
//! RAII rollback, and synchronized rank-drop teardown.

use std::collections::HashMap;
use std::fs::OpenOptions;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::Mutex;

use super::health::{clear_shard_drop, record_shard_drop};
use super::split::{
    compute_shard_plan, derive_node_budget_from_hardware, normalize_shard_nodes, NodeDeviceBudget,
    ShardPlan,
};
use crate::config::{Config, ModelSpec, NodeConfig, SlotConfig};
use crate::hardware_caps::NodeCapabilities;
use crate::http_client;
use crate::node_auth::verify_worker_identity;
use crate::node_distributed::{DistributedStartRequest, DistributedStartResponse};
use crate::node_health::NodeHealth;
use crate::node_transport::{coordinator_headers, generate_nonce, validate_node_transport_url};
use crate::rpc_tunnel::protocol::HEADER_COORDINATOR_ID;
use crate::runtime::{
    effective_load_memory_gib, expand_home, is_downloaded, pick_isolated_slot_port, pid_alive,
    port_free, sglang_argv, slot_gpu_env, slots_or_default, stop_pid, track_child, vllm_argv,
    which, LoadError, NativeRuntime, RuntimeTarget,
};
use crate::scheduler::Scheduler;

#[derive(Clone)]
struct ActiveExpSession {
    session_id: String,
    state_dir: PathBuf,
    ray_head_pid: Option<i64>,
    remote_workers: Vec<(String, NodeConfig)>,
}

static ACTIVE_EXP_SESSIONS: OnceLock<Mutex<HashMap<String, ActiveExpSession>>> = OnceLock::new();

fn active_exp_sessions() -> &'static Mutex<HashMap<String, ActiveExpSession>> {
    ACTIVE_EXP_SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub async fn has_active_experimental_slot(slot_name: &str) -> bool {
    active_exp_sessions().lock().await.contains_key(slot_name)
}

async fn stop_remote_dist_workers(
    coordinator_id: &str,
    session_id: &str,
    workers: &[(String, NodeConfig)],
) {
    futures_util::future::join_all(workers.iter().map(|(_name, node)| async move {
        let url = format!("{}/distributed/stop", node.url.trim_end_matches('/'));
        let body = serde_json::to_vec(&json!({ "session_id": session_id })).unwrap_or_default();
        let mut hdrs = coordinator_headers(
            &node.token_env,
            node.signing_key_env.as_deref(),
            "POST",
            &url,
            &body,
        );
        hdrs.push((
            HEADER_COORDINATOR_ID.to_string(),
            coordinator_id.to_string(),
        ));
        let _ = http_client::http_json_ca("POST", &url, &hdrs, body, 2.0, node.ca_cert.as_deref())
            .await;
    }))
    .await;
}

async fn stop_ray_head_if_some(pid_opt: Option<i64>) {
    if let Some(pid) = pid_opt {
        tokio::task::spawn_blocking(move || stop_pid(pid))
            .await
            .ok();
    }
}

pub async fn unload_experimental_slot(cfg: &Config, state_dir: &Path, slot_name: &str) {
    let active = active_exp_sessions().lock().await.remove(slot_name);
    if let Some(sess) = active {
        let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
        rt.stop_proc(&format!("server-{slot_name}"));
        stop_ray_head_if_some(sess.ray_head_pid).await;
        let coord_id = cfg.host_uuid();
        stop_remote_dist_workers(&coord_id, &sess.session_id, &sess.remote_workers).await;
    }
}

pub async fn teardown_experimental_slots_for_node(cfg: &Config, state_dir: &Path, node_name: &str) {
    let matching_slots: Vec<String> = {
        let guard = active_exp_sessions().lock().await;
        guard
            .iter()
            .filter(|(_, sess)| sess.remote_workers.iter().any(|(n, _)| n == node_name))
            .map(|(slot, _)| slot.clone())
            .collect()
    };
    for slot_name in matching_slots {
        unload_experimental_slot(cfg, state_dir, &slot_name).await;
    }
}

async fn start_one_dist_worker(
    node_name: &str,
    node: &NodeConfig,
    req: &DistributedStartRequest,
) -> Result<DistributedStartResponse, String> {
    let url = format!("{}/distributed/start", node.url.trim_end_matches('/'));
    let payload = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    let mut hdrs = coordinator_headers(
        &node.token_env,
        node.signing_key_env.as_deref(),
        "POST",
        &url,
        &payload,
    );
    hdrs.push((
        HEADER_COORDINATOR_ID.to_string(),
        req.coordinator_id.clone(),
    ));
    let (status, body) = http_client::http_json_ca(
        "POST",
        &url,
        &hdrs,
        payload,
        node.timeout_s.clamp(5.0, 30.0),
        node.ca_cert.as_deref(),
    )
    .await?;
    if status >= 400 {
        let code = body
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or("distributed_start_failed");
        let reason = body
            .pointer("/error/reason")
            .and_then(Value::as_str)
            .map(|r| format!(" ({r})"))
            .unwrap_or_default();
        let msg = body
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("worker rejected /distributed/start");
        return Err(format!(
            "experimental shard worker '{node_name}' HTTP {status} {code}{reason}: {msg}"
        ));
    }
    verify_worker_identity(
        node.node_id.as_deref(),
        None,
        body.get("node_id").and_then(Value::as_str),
        node_name,
    )?;
    serde_json::from_value::<DistributedStartResponse>(body)
        .map_err(|e| format!("invalid /distributed/start response from '{node_name}': {e}"))
}

fn pick_ephemeral_port(bind_host: &str) -> Result<u16, String> {
    let host = if bind_host.trim().is_empty() {
        "127.0.0.1"
    } else {
        bind_host.trim()
    };
    let l = std::net::TcpListener::bind((host, 0))
        .map_err(|e| format!("cannot allocate free port on {host}: {e}"))?;
    l.local_addr()
        .map(|a| a.port())
        .map_err(|e| format!("cannot inspect allocated port: {e}"))
}

async fn spawn_local_ray_head(state_dir: &Path, bind_host: &str) -> Result<(String, i64), String> {
    let ray_bin = std::env::var("LOCAILITY_RAY_BIN")
        .ok()
        .map(|s| expand_home(s.trim()))
        .filter(|p| p.is_file())
        .or_else(|| which("ray"))
        .ok_or_else(|| {
            "ray binary not found on coordinator; install ray or set distributed.ray_address"
                .to_string()
        })?;
    let port = pick_ephemeral_port(bind_host)?;
    let log_dir = state_dir.join("logs");
    let _ = std::fs::create_dir_all(&log_dir);
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("ray-head.log"))
        .ok();
    let mut cmd = Command::new(&ray_bin);
    cmd.arg("start")
        .arg("--head")
        .arg(format!("--port={port}"))
        .arg("--block")
        .stdin(Stdio::null());
    match log_file {
        Some(f) => {
            let err_f = f.try_clone().ok();
            cmd.stdout(Stdio::from(f));
            cmd.stderr(err_f.map(Stdio::from).unwrap_or_else(Stdio::null));
        }
        None => {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    #[cfg(unix)]
    cmd.process_group(0);
    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn ray head: {e}"))?;
    let pid = child.id() as i64;
    track_child(child);

    let host = if bind_host.trim().is_empty() {
        "127.0.0.1"
    } else {
        bind_host.trim()
    };
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if !pid_alive(pid) {
            break;
        }
        if !port_free(host, port) {
            return Ok((format!("{host}:{port}"), pid));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::task::spawn_blocking(move || stop_pid(pid))
        .await
        .ok();
    Err("ray head exited or failed to bind port within 8s".to_string())
}

struct LeaderArgvSpec<'a> {
    cfg: &'a Config,
    eff_rt: &'a str,
    eff_bin: Option<&'a str>,
    model_name: &'a str,
    model: &'a ModelSpec,
    slot: &'a SlotConfig,
    port: u16,
    nnodes: usize,
    dist_addr: &'a str,
}

fn build_leader_argv(spec: LeaderArgvSpec<'_>) -> Vec<String> {
    let LeaderArgvSpec {
        cfg,
        eff_rt,
        eff_bin,
        model_name,
        model,
        slot,
        port,
        nnodes,
        dist_addr,
    } = spec;
    if eff_rt == "sglang" {
        let mut slot_with_dist = slot.clone();
        slot_with_dist.distributed = Some(json!({
            "nnodes": nnodes,
            "node_rank": 0,
            "dist_init_addr": dist_addr,
        }));
        let mut model_clean = model.clone();
        model_clean.distributed = None;
        let mut argv = sglang_argv(cfg, model_name, &model_clean, port, &slot_with_dist);
        let custom_bin = std::env::var("LOCAILITY_SGLANG_BIN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| eff_bin.map(str::to_string));
        if let Some(bin) = custom_bin {
            if expand_home(bin.trim()).is_file() && argv.len() >= 3 && argv[1] == "-m" {
                let mut replaced = vec![bin];
                replaced.extend_from_slice(&argv[3..]);
                argv = replaced;
            }
        }
        return argv;
    }

    let mut slot_ray = slot.clone();
    slot_ray.distributed_executor_backend = Some("ray".to_string());
    slot_ray.pipeline_parallel_size = model
        .pipeline_parallel_size
        .unwrap_or(slot.pipeline_parallel_size)
        .max(nnodes);
    let mut model_ray = model.clone();
    model_ray.pipeline_parallel_size = None;
    model_ray.distributed_executor_backend = Some("ray".to_string());
    let mut cfg_for_vllm = cfg.clone();
    if let Ok(vb) = std::env::var("LOCAILITY_VLLM_BIN") {
        if !vb.trim().is_empty() {
            cfg_for_vllm.server_bin = Some(vb);
        }
    } else if let Some(b) = eff_bin {
        cfg_for_vllm.server_bin = Some(b.to_string());
    }
    let mut argv = vllm_argv(&cfg_for_vllm, model_name, &model_ray, port, &slot_ray);
    if let Some(ref sb) = cfg_for_vllm.server_bin {
        if expand_home(sb).is_file() && argv.len() >= 2 && argv[1] == "serve" {
            // Keep `serve <source> ...` intact for standard vllm CLI and fake binaries alike.
            argv[0] = sb.clone();
        }
    }
    argv
}

#[allow(clippy::too_many_arguments)]
pub async fn load_experimental_distributed_slot(
    cfg: &Config,
    state_dir: &Path,
    node_caps: Option<&NodeCapabilities>,
    model_name: &str,
    model: &ModelSpec,
    slot_name: &str,
    slot: &SlotConfig,
    eff_rt: &str,
    eff_bin: Option<&str>,
) -> Result<(RuntimeTarget, ShardPlan), LoadError> {
    if eff_rt == "vllm" {
        let backend = model
            .distributed_executor_backend
            .as_deref()
            .or(slot.distributed_executor_backend.as_deref())
            .unwrap_or("");
        if !backend.eq_ignore_ascii_case("ray") {
            return Err(LoadError::Other(format!(
                "experimental multi-node vLLM slot '{slot_name}' requires distributed_executor_backend = 'ray'"
            )));
        }
    }

    let shard_nodes = normalize_shard_nodes(&slot.shard_nodes);
    let mut remote_specs: Vec<(String, NodeConfig)> = Vec::new();
    for node_name in &shard_nodes {
        if node_name == "local" {
            continue;
        }
        let Some(ncfg) = cfg.nodes.get(node_name) else {
            return Err(LoadError::Other(format!(
                "sharded slot '{slot_name}' references unknown node '{node_name}'"
            )));
        };
        if !ncfg.enabled {
            return Err(LoadError::Other(format!(
                "sharded slot '{slot_name}' references disabled node '{node_name}'"
            )));
        };
        validate_node_transport_url(&ncfg.url, ncfg.allow_plaintext).map_err(LoadError::Other)?;
        remote_specs.push((node_name.clone(), ncfg.clone()));
    }
    if remote_specs.is_empty() {
        return Err(LoadError::Other(format!(
            "experimental distributed slot '{slot_name}' requires at least one remote worker in shard_nodes"
        )));
    }

    if !is_downloaded(model) {
        return Err(LoadError::Other(format!(
            "model '{model_name}' weights are missing on coordinator; download first via llm-find get"
        )));
    }

    super::orchestrator::unload_sharded_slot(cfg, state_dir, slot_name).await;

    let need_gib = effective_load_memory_gib(model_name, model)
        .unwrap_or(model.memory_gib)
        .max(0.25);
    let heavy_size = model.memory_gib.max(model.size_gib.unwrap_or(0.0));
    if heavy_size >= 20.0 {
        let forced = std::env::var_os("LOCAILITY_FORCE_HEAVY").is_some();
        if let Err(msg) = crate::setup::enforce::check_heavy_with_hint(
            state_dir,
            &format!("experimental distributed loading {model_name} ({heavy_size:.1} GiB)"),
            forced,
            crate::setup::enforce::local_minute_of_day(),
            "set LOCAILITY_FORCE_HEAVY=1",
        ) {
            return Err(LoadError::Other(msg));
        }
    }

    let dist_obj = model
        .distributed
        .as_ref()
        .or(slot.distributed.as_ref())
        .and_then(Value::as_object);
    let nccl_if = dist_obj
        .and_then(|d| d.get("nccl_ifname"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let gloo_if = dist_obj
        .and_then(|d| d.get("gloo_ifname"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let (dist_addr, ray_head_pid) = if eff_rt == "vllm" {
        if let Some(addr) = dist_obj
            .and_then(|d| d.get("ray_address").or_else(|| d.get("head_addr")))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            (addr.trim().to_string(), None)
        } else {
            let (addr, pid) = spawn_local_ray_head(state_dir, &cfg.host)
                .await
                .map_err(LoadError::Other)?;
            (addr, Some(pid))
        }
    } else if let Some(addr) = dist_obj
        .and_then(|d| d.get("dist_init_addr"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        (addr.trim().to_string(), None)
    } else {
        let p = pick_ephemeral_port(&cfg.host).map_err(LoadError::Other)?;
        let h = if cfg.host.trim().is_empty() {
            "127.0.0.1"
        } else {
            cfg.host.trim()
        };
        (format!("{h}:{p}"), None)
    };

    let coordinator_id = cfg.host_uuid();
    let session_id = generate_nonce();
    let nnodes = 1 + remote_specs.len();
    let tp = model
        .tensor_parallel_size
        .unwrap_or(slot.tensor_parallel_size)
        .max(1);
    let pp = model
        .pipeline_parallel_size
        .unwrap_or(slot.pipeline_parallel_size)
        .max(1);
    let per_node_need = (need_gib / (nnodes as f64)).max(0.25);

    let mut started_remotes: Vec<(String, NodeConfig)> = Vec::new();
    let mut remote_resps: HashMap<String, DistributedStartResponse> = HashMap::new();
    for (idx, (rname, rcfg)) in remote_specs.iter().enumerate() {
        let req = DistributedStartRequest {
            session_id: session_id.clone(),
            coordinator_id: coordinator_id.clone(),
            runtime: eff_rt.to_string(),
            model: model_name.to_string(),
            source: model.source.clone().unwrap_or_default(),
            nnodes,
            node_rank: idx + 1,
            dist_init_addr: Some(dist_addr.clone()),
            tp_size: tp,
            pp_size: pp,
            context: model.context,
            need_vram_gib: per_node_need,
            need_ram_gib: 0.25,
            gpus: Vec::new(),
            nccl_ifname: nccl_if.clone(),
            gloo_ifname: gloo_if.clone(),
        };
        match start_one_dist_worker(rname, rcfg, &req).await {
            Ok(resp) => {
                started_remotes.push((rname.clone(), rcfg.clone()));
                remote_resps.insert(rname.clone(), resp);
            }
            Err(err_msg) => {
                stop_remote_dist_workers(&coordinator_id, &session_id, &started_remotes).await;
                stop_ray_head_if_some(ray_head_pid).await;
                return Err(LoadError::Other(err_msg));
            }
        }
    }

    let reserves = crate::resources::load(state_dir);
    let local_hw = crate::hardware::detect_info().unwrap_or_else(|_| crate::hardware::detect(None));
    let local_budget =
        derive_node_budget_from_hardware("local", false, &local_hw, &reserves, slot, false);
    let mut budgets: Vec<NodeDeviceBudget> = Vec::with_capacity(shard_nodes.len());
    for node_name in &shard_nodes {
        if node_name == "local" {
            budgets.push(local_budget.clone());
        } else if let Some(resp) = remote_resps.get(node_name) {
            let cap_override = node_caps
                .and_then(|c| c.get_snapshot(node_name))
                .filter(|s| s.verified)
                .map(|s| {
                    derive_node_budget_from_hardware(
                        node_name, true, &s.info, &reserves, slot, false,
                    )
                    .usable_gib
                });
            let usable = cap_override.unwrap_or_else(|| resp.usable_vram_gib.max(1.0));
            budgets.push(NodeDeviceBudget {
                node: node_name.clone(),
                is_remote: true,
                device: "gpu".to_string(),
                usable_gib: usable,
                per_device_gib: vec![usable],
                cache_enabled: true,
            });
        }
    }

    let mut plan = match compute_shard_plan(&budgets, need_gib, None, session_id.clone(), &[]) {
        Ok(p) => p,
        Err(e) => {
            stop_remote_dist_workers(&coordinator_id, &session_id, &started_remotes).await;
            stop_ray_head_if_some(ray_head_pid).await;
            return Err(e);
        }
    };
    plan.runtime = eff_rt.to_string();
    plan.experimental = true;

    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    let key = format!("server-{slot_name}");
    let all_slots = slots_or_default(cfg);
    let slot_idx = all_slots
        .iter()
        .position(|s| s.name == slot_name)
        .unwrap_or(0);
    let reserved_ports: Vec<u16> = all_slots
        .iter()
        .filter(|s| s.name != slot_name)
        .filter_map(|s| rt.proc_port(&format!("server-{}", s.name)))
        .collect();
    let preferred_port = pick_isolated_slot_port(
        &cfg.host,
        cfg.backend_port,
        slot_idx,
        all_slots.len(),
        &reserved_ports,
    );
    let port = if port_free(&cfg.host, preferred_port) {
        preferred_port
    } else {
        pick_ephemeral_port(&cfg.host).unwrap_or(preferred_port)
    };
    let argv = build_leader_argv(LeaderArgvSpec {
        cfg,
        eff_rt,
        eff_bin,
        model_name,
        model,
        slot,
        port,
        nnodes,
        dist_addr: &dist_addr,
    });
    let mut env_extra = slot_gpu_env(cfg, slot_idx, slot);
    if eff_rt == "vllm" {
        env_extra.push(("RAY_ADDRESS".to_string(), dist_addr.clone()));
    }
    if let Some(nccl) = nccl_if {
        env_extra.push(("NCCL_SOCKET_IFNAME".to_string(), nccl));
    }
    if let Some(gloo) = gloo_if {
        env_extra.push(("GLOO_SOCKET_IFNAME".to_string(), gloo));
    }

    if let Err(err_msg) = rt
        .spawn_proc(
            &key,
            argv,
            port,
            "/v1/models",
            json!({
                "model": model_name,
                "slot": slot_name,
                "device": "sharded",
                "execution_mode": "sharded",
                "runtime": eff_rt,
                "experimental": true,
                "health_path": "/v1/models",
                "session_id": session_id,
            }),
            env_extra,
        )
        .await
    {
        stop_remote_dist_workers(&coordinator_id, &session_id, &started_remotes).await;
        stop_ray_head_if_some(ray_head_pid).await;
        return Err(LoadError::Other(err_msg));
    }

    clear_shard_drop(slot_name);
    active_exp_sessions().lock().await.insert(
        slot_name.to_string(),
        ActiveExpSession {
            session_id,
            state_dir: state_dir.to_path_buf(),
            ray_head_pid,
            remote_workers: started_remotes,
        },
    );

    Ok((
        RuntimeTarget {
            url: format!("http://{}:{port}", cfg.host),
            api_model: Some(model_name.to_string()),
        },
        plan,
    ))
}

async fn probe_one_dist_worker(
    coordinator_id: &str,
    session_id: &str,
    node_name: &str,
    node: &NodeConfig,
) -> Result<(), String> {
    let url = format!("{}/distributed/status", node.url.trim_end_matches('/'));
    let mut hdrs = coordinator_headers(
        &node.token_env,
        node.signing_key_env.as_deref(),
        "GET",
        &url,
        &[],
    );
    hdrs.push((
        HEADER_COORDINATOR_ID.to_string(),
        coordinator_id.to_string(),
    ));
    let (status, body) =
        http_client::http_json_ca("GET", &url, &hdrs, Vec::new(), 3.0, node.ca_cert.as_deref())
            .await
            .map_err(|e| format!("worker '{node_name}' /distributed/status failed: {e}"))?;
    if status != 200 {
        return Err(format!(
            "worker '{node_name}' /distributed/status HTTP {status}"
        ));
    }
    let active = body.get("active").and_then(Value::as_bool).unwrap_or(false);
    let alive = body
        .get("pid_alive")
        .or_else(|| body.get("alive"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let reported_sid = body.get("session_id").and_then(Value::as_str).unwrap_or("");
    if !active || !alive || reported_sid != session_id {
        return Err(format!(
            "worker '{node_name}' experimental distributed rank exited (active={active}, alive={alive})"
        ));
    }
    Ok(())
}

/// Synchronized rank-drop teardown for experimental `SGLang` and `vLLM`+Ray sessions.
pub async fn probe_active_experimental_sessions(
    cfg: &Config,
    scheduler: &Scheduler,
    health: &NodeHealth,
) {
    let snapshots: Vec<(String, ActiveExpSession)> = active_exp_sessions()
        .lock()
        .await
        .iter()
        .map(|(slot, s)| (slot.clone(), s.clone()))
        .collect();
    if snapshots.is_empty() {
        return;
    }
    let coord_id = cfg.host_uuid();
    for (slot_name, snap) in snapshots {
        for (rname, rcfg) in &snap.remote_workers {
            let probe_res = if health.is_node_down(rname) {
                Err(format!("worker '{rname}' is marked down"))
            } else {
                probe_one_dist_worker(&coord_id, &snap.session_id, rname, rcfg).await
            };
            if let Err(reason) = probe_res {
                record_shard_drop(&slot_name, rname, &reason);
                if health.is_node_down(rname) {
                    scheduler.mark_node_down(rname);
                }
                let matched = {
                    let mut guard = active_exp_sessions().lock().await;
                    if guard
                        .get(&slot_name)
                        .is_some_and(|s| s.session_id == snap.session_id)
                    {
                        guard.remove(&slot_name)
                    } else {
                        None
                    }
                };
                if let Some(sess) = matched {
                    let rt = NativeRuntime::new(cfg.clone(), snap.state_dir.clone());
                    rt.stop_proc(&format!("server-{slot_name}"));
                    stop_ray_head_if_some(sess.ray_head_pid).await;
                    let surviving: Vec<(String, NodeConfig)> = sess
                        .remote_workers
                        .into_iter()
                        .filter(|(n, _)| n != rname)
                        .collect();
                    if !surviving.is_empty() {
                        stop_remote_dist_workers(&coord_id, &sess.session_id, &surviving).await;
                    }
                }
                scheduler.invalidate_slot(&slot_name);
                break;
            }
        }
    }
}
