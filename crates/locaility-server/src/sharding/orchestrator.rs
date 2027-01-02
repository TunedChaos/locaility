// crates/locaility-server/src/sharding/orchestrator.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Coordinator-side Mode B sharded `llama.cpp` RPC session orchestrator:
//! signed `/rpc/start` fan-out with RAII rollback, loopback `RpcTunnelForwarder`
//! startup, isolated `llama-server --rpc --tensor-split` launch, and clean teardown.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex};

use super::split::{
    compute_shard_plan, derive_node_budget_from_hardware, normalize_shard_nodes,
    probe_gguf_block_count, NodeDeviceBudget, ShardPlan,
};
use crate::config::{Config, ExecutionMode, ModelSpec, NodeConfig, SlotConfig};
use crate::hardware_caps::NodeCapabilities;
use crate::http_client;
use crate::node_auth::verify_worker_identity;
use crate::node_busy::RpcStartRequest;
use crate::node_rpc::RpcStartResponse;
use crate::node_transport::{coordinator_headers, generate_nonce};
use crate::resources::ResourceNeed;
use crate::rpc_tunnel::client::{RpcTunnelForwarder, TunnelClientConfig};
use crate::rpc_tunnel::protocol::{validate_rpc_tunnel_node_url, HEADER_COORDINATOR_ID};
use crate::runtime::engines::{
    is_llamacpp_family, isolated_llamacpp_argv, render_isolated_models_ini,
    resolve_effective_runtime, resolve_storage_pool,
};
use crate::runtime::{
    effective_load_memory_gib, llamacpp_cpu_env, llamacpp_gpu_env, pick_isolated_slot_port,
    slots_or_default, LoadError, NativeRuntime, RuntimeTarget,
};

struct ActiveCoordinatorShard {
    session_id: String,
    state_dir: PathBuf,
    forwarders: Vec<Arc<RpcTunnelForwarder>>,
    remote_workers: Vec<(String, NodeConfig)>,
}

static ACTIVE_SHARDS: OnceLock<Mutex<HashMap<String, ActiveCoordinatorShard>>> = OnceLock::new();

fn active_shards() -> &'static Mutex<HashMap<String, ActiveCoordinatorShard>> {
    ACTIVE_SHARDS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub async fn has_active_sharded_slot(slot_name: &str) -> bool {
    active_shards().lock().await.contains_key(slot_name)
        || super::distributed_exec::has_active_experimental_slot(slot_name).await
}

pub fn try_active_session_id(slot_name: &str) -> Option<String> {
    active_shards()
        .try_lock()
        .ok()
        .and_then(|guard| guard.get(slot_name).map(|s| s.session_id.clone()))
}

pub(super) async fn snapshot_active_shards(
) -> Vec<(String, String, PathBuf, Vec<(String, NodeConfig)>)> {
    active_shards()
        .lock()
        .await
        .iter()
        .map(|(slot, s)| {
            let _min_hb = s
                .forwarders
                .iter()
                .map(|f| f.last_heartbeat_epoch_ms())
                .min()
                .unwrap_or(0);
            (
                slot.clone(),
                s.session_id.clone(),
                s.state_dir.clone(),
                s.remote_workers.clone(),
            )
        })
        .collect()
}

async fn stop_remote_workers(
    coordinator_id: &str,
    session_id: &str,
    workers: &[(String, NodeConfig)],
) {
    futures_util::future::join_all(workers.iter().map(|(_name, node)| async move {
        let url = format!("{}/rpc/stop", node.url.trim_end_matches('/'));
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

pub(super) async fn teardown_session_if_matches(
    cfg: &Config,
    state_dir: &Path,
    slot_name: &str,
    expected_session_id: &str,
) {
    let matched = {
        let mut guard = active_shards().lock().await;
        if guard
            .get(slot_name)
            .is_some_and(|s| s.session_id == expected_session_id)
        {
            guard.remove(slot_name)
        } else {
            None
        }
    };
    let Some(sess) = matched else {
        return;
    };
    for fwd in &sess.forwarders {
        fwd.stop();
    }
    crate::reserve_gate::release_drive_slot(slot_name);
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    rt.stop_proc(&format!("server-{slot_name}"));
    let coord_id = cfg.host_uuid();
    stop_remote_workers(&coord_id, &sess.session_id, &sess.remote_workers).await;
}

async fn start_one_remote_worker(
    node_name: &str,
    node: &NodeConfig,
    req: &RpcStartRequest,
) -> Result<RpcStartResponse, String> {
    let url = format!("{}/rpc/start", node.url.trim_end_matches('/'));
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
            .unwrap_or("rpc_start_failed");
        let reason = body
            .pointer("/error/reason")
            .and_then(Value::as_str)
            .map(|r| format!(" ({r})"))
            .unwrap_or_default();
        let msg = body
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("worker rejected /rpc/start");
        return Err(format!(
            "shard worker '{node_name}' HTTP {status} {code}{reason}: {msg}"
        ));
    }
    verify_worker_identity(
        node.node_id.as_deref(),
        None,
        body.get("node_id").and_then(Value::as_str),
        node_name,
    )?;
    serde_json::from_value::<RpcStartResponse>(body)
        .map_err(|e| format!("invalid /rpc/start response from '{node_name}': {e}"))
}

pub async fn unload_sharded_slot(cfg: &Config, state_dir: &Path, slot_name: &str) {
    crate::reserve_gate::release_drive_slot(slot_name);
    super::distributed_exec::unload_experimental_slot(cfg, state_dir, slot_name).await;
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    rt.stop_proc(&format!("server-{slot_name}"));
    let active = active_shards().lock().await.remove(slot_name);
    if let Some(sess) = active {
        for fwd in &sess.forwarders {
            fwd.stop();
        }
        let coord_id = cfg.host_uuid();
        stop_remote_workers(&coord_id, &sess.session_id, &sess.remote_workers).await;
    }
}

/// Tear down any active Mode B sharded or experimental distributed slots that
/// include `node_name` among their remote workers (issue #168 M4 revocation).
pub async fn teardown_sharded_slots_for_node(cfg: &Config, state_dir: &Path, node_name: &str) {
    super::distributed_exec::teardown_experimental_slots_for_node(cfg, state_dir, node_name).await;
    let matching_slots: Vec<String> = {
        let guard = active_shards().lock().await;
        guard
            .iter()
            .filter(|(_, sess)| sess.remote_workers.iter().any(|(n, _)| n == node_name))
            .map(|(slot, _)| slot.clone())
            .collect()
    };
    for slot_name in matching_slots {
        unload_sharded_slot(cfg, state_dir, &slot_name).await;
    }
}

pub async fn load_sharded_slot(
    cfg: &Config,
    state_dir: &Path,
    node_caps: Option<&NodeCapabilities>,
    model_name: &str,
    model: &ModelSpec,
    slot_name: &str,
    slot: &SlotConfig,
) -> Result<(RuntimeTarget, ShardPlan), LoadError> {
    let (eff_rt, eff_bin) = resolve_effective_runtime(cfg, Some(slot), model);
    if matches!(eff_rt.as_str(), "sglang" | "vllm") {
        return super::distributed_exec::load_experimental_distributed_slot(
            cfg,
            state_dir,
            node_caps,
            model_name,
            model,
            slot_name,
            slot,
            &eff_rt,
            eff_bin.as_deref(),
        )
        .await;
    }
    if !is_llamacpp_family(&eff_rt) {
        return Err(LoadError::Other(format!(
            "sharded slot '{slot_name}' uses unsupported sharding runtime '{eff_rt}' (expected llamacpp family, sglang, or vllm)"
        )));
    }
    let shard_nodes = normalize_shard_nodes(&slot.shard_nodes);
    if shard_nodes.is_empty() {
        return Err(LoadError::Other(format!(
            "slot '{slot_name}' has empty shard_nodes"
        )));
    }

    // 1. Fail-fast config & transport validation BEFORE touching any worker.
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
        }
        validate_rpc_tunnel_node_url(&ncfg.url, ncfg.allow_plaintext).map_err(LoadError::Other)?;
        remote_specs.push((node_name.clone(), ncfg.clone()));
    }
    if remote_specs.is_empty() {
        return Err(LoadError::Other(format!(
            "sharded slot '{slot_name}' requires at least one remote worker in shard_nodes"
        )));
    }

    // 2. Clean any stale session on this slot before starting a new session.
    unload_sharded_slot(cfg, state_dir, slot_name).await;

    let need_gib = effective_load_memory_gib(model_name, model)
        .unwrap_or(model.memory_gib)
        .max(0.25);
    let heavy_size = model.memory_gib.max(model.size_gib.unwrap_or(0.0));
    if heavy_size >= 20.0 {
        let forced = std::env::var_os("LOCAILITY_FORCE_HEAVY").is_some();
        if let Err(msg) = crate::setup::enforce::check_heavy_with_hint(
            state_dir,
            &format!("sharded loading {model_name} ({heavy_size:.1} GiB)"),
            forced,
            crate::setup::enforce::local_minute_of_day(),
            "set LOCAILITY_FORCE_HEAVY=1",
        ) {
            return Err(LoadError::Other(msg));
        }
    }

    let coordinator_id = cfg.host_uuid();
    let session_id = generate_nonce();
    let reserves = crate::resources::load(state_dir);
    let local_hw = crate::hardware::detect_info().unwrap_or_else(|_| crate::hardware::detect(None));
    let local_budget =
        derive_node_budget_from_hardware("local", false, &local_hw, &reserves, slot, false);

    // 3. Start remote loopback rpc-server instances with RAII rollback on any failure.
    let mut started_remotes: Vec<(String, NodeConfig)> = Vec::new();
    let mut remote_responses: HashMap<String, RpcStartResponse> = HashMap::new();
    let want_device = if crate::device::explicit_cpu(slot) {
        "cpu"
    } else {
        "gpu"
    };
    let min_probe_vram = if want_device == "cpu" { 0.0 } else { 0.25 };

    for (rname, rcfg) in &remote_specs {
        let prelim_vram = node_caps
            .and_then(|caps| caps.get_snapshot(rname))
            .filter(|c| c.verified)
            .map(|c| {
                let b =
                    derive_node_budget_from_hardware(rname, true, &c.info, &reserves, slot, false);
                (b.usable_gib * 0.5).clamp(min_probe_vram, need_gib)
            })
            .unwrap_or(min_probe_vram);
        let start_req = RpcStartRequest {
            session_id: session_id.clone(),
            coordinator_id: coordinator_id.clone(),
            model: model_name.to_string(),
            need_vram_gib: prelim_vram,
            need_ram_gib: 0.25,
            device: want_device.to_string(),
            gpus: Vec::new(),
        };
        match start_one_remote_worker(rname, rcfg, &start_req).await {
            Ok(resp) => {
                started_remotes.push((rname.clone(), rcfg.clone()));
                remote_responses.insert(rname.clone(), resp);
            }
            Err(err_msg) => {
                stop_remote_workers(&coordinator_id, &session_id, &started_remotes).await;
                return Err(LoadError::Other(err_msg));
            }
        }
    }

    // 4. Start coordinator loopback ChaCha20-Poly1305 tunnel forwarders with dead-peer channel.
    let (hb_interval, dead_peer_timeout) = super::health::effective_heartbeat_and_dead_peer();
    let (drop_tx, mut drop_rx) = mpsc::unbounded_channel::<(String, String)>();
    let mut forwarders: Vec<Arc<RpcTunnelForwarder>> = Vec::new();
    let mut rpc_endpoints: Vec<String> = Vec::new();
    for (rname, rcfg) in &started_remotes {
        match RpcTunnelForwarder::start(
            TunnelClientConfig {
                node_name: rname.clone(),
                node_url: rcfg.url.clone(),
                allow_plaintext: rcfg.allow_plaintext,
                token_env: rcfg.token_env.clone(),
                signing_key_env: rcfg.signing_key_env.clone(),
                expected_node_id: rcfg.node_id.clone(),
                coordinator_id: coordinator_id.clone(),
                session_id: session_id.clone(),
                heartbeat_interval: hb_interval,
                dead_peer_timeout,
            },
            Some(drop_tx.clone()),
        )
        .await
        {
            Ok(fwd) => {
                rpc_endpoints.push(fwd.local_endpoint());
                forwarders.push(fwd);
            }
            Err(err_msg) => {
                for f in &forwarders {
                    f.stop();
                }
                stop_remote_workers(&coordinator_id, &session_id, &started_remotes).await;
                return Err(LoadError::Other(err_msg));
            }
        }
    }

    // 5. Build NodeDeviceBudget list in slot.shard_nodes order and compute RPC-first ShardPlan.
    let mut budgets: Vec<NodeDeviceBudget> = Vec::with_capacity(shard_nodes.len());
    for node_name in &shard_nodes {
        if node_name == "local" {
            budgets.push(local_budget.clone());
        } else if let Some(resp) = remote_responses.get(node_name) {
            let usable = if resp.device.eq_ignore_ascii_case("cpu") || slot.allow_cpu_shards {
                resp.usable_vram_gib + resp.usable_ram_gib
            } else if resp.usable_vram_gib > 0.0 {
                resp.usable_vram_gib
            } else {
                resp.usable_ram_gib
            };
            budgets.push(NodeDeviceBudget {
                node: node_name.clone(),
                is_remote: true,
                device: resp.device.clone(),
                usable_gib: usable,
                per_device_gib: vec![usable],
                cache_enabled: resp.cache_enabled,
            });
        }
    }

    let total_layers = probe_gguf_block_count(cfg, model);
    let plan = match compute_shard_plan(
        &budgets,
        need_gib,
        total_layers,
        session_id.clone(),
        &rpc_endpoints,
    ) {
        Ok(p) => p,
        Err(load_err) => {
            for f in &forwarders {
                f.stop();
            }
            stop_remote_workers(&coordinator_id, &session_id, &started_remotes).await;
            return Err(load_err);
        }
    };

    // 6. Check local reserve gate strictly for local's allocated slice (not the whole cluster model!).
    if let Some(local_slice) = plan
        .slices
        .iter()
        .find(|s| !s.is_remote && s.allocated_gib > 0.0)
    {
        let local_need = if local_slice.device == "cpu" {
            ResourceNeed {
                vram_gib: None,
                ram_gib: Some(local_slice.allocated_gib),
                drive_id: None,
                max_drive_streams: 1,
                device: "cpu".to_string(),
            }
        } else {
            ResourceNeed {
                vram_gib: Some(local_slice.allocated_gib),
                ram_gib: Some((local_slice.allocated_gib * 0.15).clamp(0.5, 1.5)),
                drive_id: None,
                max_drive_streams: 1,
                device: "gpu".to_string(),
            }
        };
        if let Err(e) = crate::reserve_gate::acquire_for_need(
            state_dir,
            model_name,
            slot_name,
            &local_need,
            cfg.gateway.queue_timeout_s,
        )
        .await
        {
            for f in &forwarders {
                f.stop();
            }
            stop_remote_workers(&coordinator_id, &session_id, &started_remotes).await;
            return Err(LoadError::from(e));
        }
    }

    // 7. Spawn isolated coordinator llama-server (`server-<slot_name>`) with
    //    `GGML_RPC_NO_COMM=1`, `--split-mode layer`, `--rpc`, and RPC-first `--tensor-split`.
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
    let port = if crate::runtime::port_free(&cfg.host, preferred_port) {
        preferred_port
    } else {
        let bind_host = if cfg.host.trim().is_empty() {
            "127.0.0.1"
        } else {
            cfg.host.trim()
        };
        std::net::TcpListener::bind((bind_host, 0))
            .ok()
            .and_then(|l| l.local_addr().ok().map(|a| a.port()))
            .filter(|p| !reserved_ports.contains(p))
            .unwrap_or(preferred_port)
    };
    let url = format!("http://{}:{port}", cfg.host);
    let storage_dir = resolve_storage_pool(cfg, Some(slot), model).map(|(_, _, p)| p);
    let ini_path = state_dir.join(format!("models-{slot_name}.ini"));
    let ini =
        render_isolated_models_ini(cfg, model_name, ExecutionMode::Gpu, storage_dir.as_deref());
    if let Err(e) = fs::write(&ini_path, ini) {
        for f in &forwarders {
            f.stop();
        }
        stop_remote_workers(&coordinator_id, &session_id, &started_remotes).await;
        return Err(LoadError::Other(format!(
            "write {}: {e}",
            ini_path.display()
        )));
    }

    let mut argv =
        isolated_llamacpp_argv(cfg, eff_bin.as_deref(), &ini_path, port, ExecutionMode::Gpu);
    argv.push("--split-mode".to_string());
    argv.push("layer".to_string());
    argv.push("--rpc".to_string());
    argv.push(plan.rpc_arg.clone());
    if !plan.tensor_split_arg.is_empty() {
        argv.push("--tensor-split".to_string());
        argv.push(plan.tensor_split_arg.clone());
    }

    let local_has_gpu = plan
        .slices
        .iter()
        .any(|s| !s.is_remote && s.device == "gpu" && s.allocated_gib > 0.0);
    let mut env_extra = if local_has_gpu {
        llamacpp_gpu_env(cfg)
    } else {
        llamacpp_cpu_env()
    };
    // Prevent ggml-rpc from attempting unauthenticated direct peer sockets (`port0 + 1000`).
    env_extra.push(("GGML_RPC_NO_COMM".to_string(), "1".to_string()));

    let spawn_res = rt
        .spawn_proc(
            &key,
            argv,
            port,
            "/models",
            json!({
                "model": model_name,
                "slot": slot_name,
                "device": "sharded",
                "execution_mode": "sharded",
                "runtime": eff_rt,
                "health_path": "/models",
                "session_id": session_id,
            }),
            env_extra,
        )
        .await;
    if let Err(err_msg) = spawn_res {
        for f in &forwarders {
            f.stop();
        }
        stop_remote_workers(&coordinator_id, &session_id, &started_remotes).await;
        return Err(LoadError::Other(err_msg));
    }

    if let Err(err_msg) = rt.wait_llamacpp_loaded(&url, model_name, &key).await {
        rt.stop_proc(&key);
        for f in &forwarders {
            f.stop();
        }
        stop_remote_workers(&coordinator_id, &session_id, &started_remotes).await;
        return Err(LoadError::Other(err_msg));
    }

    drop(drop_tx);
    super::health::clear_shard_drop(slot_name);
    active_shards().lock().await.insert(
        slot_name.to_string(),
        ActiveCoordinatorShard {
            session_id: session_id.clone(),
            state_dir: state_dir.to_path_buf(),
            forwarders,
            remote_workers: started_remotes,
        },
    );
    let slot_watch = slot_name.to_string();
    let sess_watch = session_id;
    let cfg_watch = cfg.clone();
    let sdir_watch = state_dir.to_path_buf();
    tokio::spawn(async move {
        if let Some((dropped_node, reason)) = drop_rx.recv().await {
            super::health::record_shard_drop(&slot_watch, &dropped_node, &reason);
            teardown_session_if_matches(&cfg_watch, &sdir_watch, &slot_watch, &sess_watch).await;
        }
    });

    Ok((
        RuntimeTarget {
            url,
            api_model: Some(model_name.to_string()),
        },
        plan,
    ))
}
