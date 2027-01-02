// crates/locaility-server/src/node/node_distributed.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 5 experimental `vLLM` + Ray and `SGLang` multi-node worker
//! session manager (`/distributed/{start,stop,status}`) for `locaility-node`.

use std::fs::OpenOptions;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::config::Config;
use crate::node::{json_reply, reply, NodeState};
use crate::node_busy::{check_worker_busy_for_shard, RpcStartRequest};
use crate::node_rpc::{authorize_rpc_request, validate_session_id};
use crate::rpc_tunnel::server::now_epoch_ms;
use crate::runtime::{
    expand_home, is_downloaded, llamacpp_gpu_env, pid_alive, stop_pid, track_child, which,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistributedStartRequest {
    pub session_id: String,
    pub coordinator_id: String,
    pub runtime: String,
    pub model: String,
    pub source: String,
    #[serde(default = "default_two")]
    pub nnodes: usize,
    #[serde(default = "default_one")]
    pub node_rank: usize,
    #[serde(default)]
    pub dist_init_addr: Option<String>,
    #[serde(default = "default_one")]
    pub tp_size: usize,
    #[serde(default = "default_one")]
    pub pp_size: usize,
    #[serde(default)]
    pub context: Option<usize>,
    #[serde(default)]
    pub need_vram_gib: f64,
    #[serde(default)]
    pub need_ram_gib: f64,
    #[serde(default)]
    pub gpus: Vec<Value>,
    #[serde(default)]
    pub nccl_ifname: Option<String>,
    #[serde(default)]
    pub gloo_ifname: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DistributedStartResponse {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    pub runtime: String,
    pub experimental: bool,
    pub node_rank: usize,
    pub usable_vram_gib: f64,
    pub usable_ram_gib: f64,
}

fn default_one() -> usize {
    1
}

fn default_two() -> usize {
    2
}

struct ActiveDistSession {
    session_id: String,
    coordinator_id: String,
    runtime: String,
    model: String,
    node_rank: usize,
    pid: i64,
    started_at_ms: u64,
}

#[derive(Default)]
pub(crate) struct DistributedWorkerManager {
    cli_allow_experimental: bool,
    active: Mutex<Option<Arc<ActiveDistSession>>>,
}

impl DistributedWorkerManager {
    pub(crate) fn new(cli_allow_experimental: bool) -> Self {
        Self {
            cli_allow_experimental,
            active: Mutex::new(None),
        }
    }

    pub(crate) fn is_enabled(&self, config_path: &Path) -> bool {
        if self.cli_allow_experimental {
            return true;
        }
        let Ok(text) = std::fs::read_to_string(config_path) else {
            return false;
        };
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            return false;
        };
        val.get("allow_experimental_distributed")
            .and_then(Value::as_bool)
            .or_else(|| {
                val.get("node")
                    .and_then(|n| n.get("allow_experimental_distributed"))
                    .and_then(Value::as_bool)
            })
            .unwrap_or(false)
    }

    pub(crate) async fn has_active_session(&self) -> bool {
        let mut guard = self.active.lock().await;
        if let Some(sess) = guard.as_ref() {
            if pid_alive(sess.pid) {
                return true;
            }
            *guard = None;
        }
        false
    }

    pub(crate) async fn stop_all(&self) {
        let prev = self.active.lock().await.take();
        if let Some(sess) = prev {
            tokio::task::spawn_blocking(move || stop_pid(sess.pid))
                .await
                .ok();
        }
    }
}

fn resolve_worker_model_source(
    state: &NodeState,
    cfg_snap: &Config,
    req: &DistributedStartRequest,
) -> Option<String> {
    if let Some(spec) = cfg_snap.models.get(&req.model) {
        if is_downloaded(spec) {
            return spec
                .source
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    (!req.source.trim().is_empty()).then(|| req.source.trim().to_string())
                });
        }
    }
    let staged = state
        .state_dir
        .join("models")
        .join("staged")
        .join(&req.model);
    if staged.exists() {
        return Some(staged.to_string_lossy().to_string());
    }
    let raw_src = req.source.trim();
    if !raw_src.is_empty() {
        let expanded = expand_home(raw_src);
        if expanded.is_absolute_or_existing_fs_path(raw_src) {
            return Some(expanded.to_string_lossy().to_string());
        }
    }
    None
}

trait ExistingFsPathExt {
    fn is_absolute_or_existing_fs_path(&self, raw: &str) -> bool;
}

impl ExistingFsPathExt for Path {
    fn is_absolute_or_existing_fs_path(&self, raw: &str) -> bool {
        (self.is_absolute()
            || raw.starts_with("./")
            || raw.starts_with("../")
            || raw.starts_with('~'))
            && self.exists()
    }
}

fn resolve_ray_bin(config_path: &Path) -> Option<PathBuf> {
    if let Ok(ovr) = std::env::var("LOCAILITY_RAY_BIN") {
        let p = expand_home(ovr.trim());
        if !ovr.trim().is_empty() && p.is_file() {
            return Some(p);
        }
    }
    if let Ok(txt) = std::fs::read_to_string(config_path) {
        if let Ok(val) = serde_json::from_str::<Value>(&txt) {
            if let Some(rb) = val
                .pointer("/node/ray_bin")
                .or_else(|| val.get("ray_bin"))
                .and_then(Value::as_str)
            {
                let p = expand_home(rb.trim());
                if !rb.trim().is_empty() && p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    which("ray")
}

fn build_worker_argv(
    state: &NodeState,
    cfg_snap: &Config,
    req: &DistributedStartRequest,
    resolved_source: &str,
) -> Result<Vec<String>, String> {
    let rt = req.runtime.trim().to_ascii_lowercase();
    let dist_addr = req
        .dist_init_addr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "dist_init_addr is required for experimental distributed worker".to_string()
        })?;
    match rt.as_str() {
        "sglang" => {
            if req.nnodes < 2 || req.node_rank == 0 {
                return Err("SGLang worker requires nnodes >= 2 and node_rank >= 1".to_string());
            }
            let mut argv = if let Ok(sgl_bin) = std::env::var("LOCAILITY_SGLANG_BIN") {
                let p = expand_home(sgl_bin.trim());
                if !sgl_bin.trim().is_empty() && p.is_file() {
                    vec![p.to_string_lossy().to_string()]
                } else {
                    vec![
                        cfg_snap.python.as_deref().unwrap_or("python3").to_string(),
                        "-m".to_string(),
                        "sglang.launch_server".to_string(),
                    ]
                }
            } else {
                vec![
                    cfg_snap.python.as_deref().unwrap_or("python3").to_string(),
                    "-m".to_string(),
                    "sglang.launch_server".to_string(),
                ]
            };
            argv.extend([
                "--model-path".to_string(),
                resolved_source.to_string(),
                "--served-model-name".to_string(),
                req.model.clone(),
                "--tp-size".to_string(),
                req.tp_size.max(1).to_string(),
                "--nnodes".to_string(),
                req.nnodes.to_string(),
                "--node-rank".to_string(),
                req.node_rank.to_string(),
                "--dist-init-addr".to_string(),
                dist_addr.to_string(),
            ]);
            if req.pp_size > 1 {
                argv.push("--pp-size".to_string());
                argv.push(req.pp_size.to_string());
            }
            if let Some(ctx) = req.context {
                argv.push("--context-length".to_string());
                argv.push(ctx.to_string());
            }
            Ok(argv)
        }
        "vllm" | "ray" => {
            let Some(ray_bin) = resolve_ray_bin(&state.config_path) else {
                return Err(
                    "ray binary not found on worker; install ray or set node.ray_bin".to_string(),
                );
            };
            let mut argv = vec![
                ray_bin.to_string_lossy().to_string(),
                "start".to_string(),
                format!("--address={dist_addr}"),
                "--block".to_string(),
            ];
            if !req.gpus.is_empty() {
                argv.push(format!("--num-gpus={}", req.gpus.len()));
            }
            Ok(argv)
        }
        other => Err(format!(
            "unsupported experimental distributed runtime '{other}' (expected 'sglang' or 'vllm')"
        )),
    }
}

async fn distributed_start(State(state): State<NodeState>, req: Request<Body>) -> Response {
    let (_parts, body_bytes, _peer_ip, hdr_coord, _key) =
        match authorize_rpc_request(&state, req, "/distributed/start", true).await {
            Ok(res) => res,
            Err(resp) => return resp,
        };
    if !state.distributed.is_enabled(&state.config_path) {
        return json_reply(
            StatusCode::FORBIDDEN,
            json!({
                "error": {
                    "code": "experimental_distributed_disabled",
                    "type": "gateway",
                    "message": "worker has not opted into experimental multi-node execution; pass --allow-experimental-distributed to locaility-node or set node.allow_experimental_distributed: true"
                }
            }),
        );
    }
    let Ok(start_req) = serde_json::from_slice::<DistributedStartRequest>(&body_bytes) else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"code": "invalid_request", "message": "invalid JSON body"}}),
        );
    };
    let session_id = match validate_session_id(&start_req.session_id) {
        Ok(id) => id,
        Err(msg) => {
            return json_reply(
                StatusCode::BAD_REQUEST,
                json!({"error": {"code": "invalid_request", "message": msg}}),
            );
        }
    };
    if !start_req.coordinator_id.trim().is_empty() {
        if let Some(ref hc) = hdr_coord {
            if !hc.eq_ignore_ascii_case(start_req.coordinator_id.trim()) {
                return json_reply(
                    StatusCode::FORBIDDEN,
                    json!({
                        "error": {
                            "code": "coordinator_not_allowlisted",
                            "message": "body coordinator_id does not match signed X-Locaility-Coordinator-Id header"
                        }
                    }),
                );
            }
        }
    }

    let mut active_guard = state.distributed.active.lock().await;
    if let Some(existing) = active_guard.as_ref() {
        if pid_alive(existing.pid) {
            return json_reply(
                StatusCode::CONFLICT,
                json!({
                    "error": {
                        "code": "node_busy",
                        "reason": "distributed_shard_active",
                        "message": format!("worker is already serving experimental {} session for '{}'", existing.runtime, existing.model)
                    }
                }),
            );
        }
        *active_guard = None;
    }
    if state.rpc.has_active_session().await {
        return json_reply(
            StatusCode::CONFLICT,
            json!({
                "error": {
                    "code": "node_busy",
                    "reason": "rpc_shard_active",
                    "message": "worker is already serving a Mode B RPC shard"
                }
            }),
        );
    }

    let cfg_snap = state.rt.lock().await.cfg.clone();
    let node_label = state.node_id_opt().unwrap_or_else(|| "worker".to_string());
    let Some(resolved_source) = resolve_worker_model_source(&state, &cfg_snap, &start_req) else {
        return json_reply(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "error": {
                    "code": "weights_missing_on_worker",
                    "type": "gateway",
                    "message": format!(
                        "model '{}' weights are missing on worker '{node_label}'; stage weights over LAN via POST /admin/nodes/{node_label}/stage or run an approved download with llm-find get --node {node_label}",
                        start_req.model
                    )
                }
            }),
        );
    };

    let busy_probe = RpcStartRequest {
        session_id: session_id.clone(),
        coordinator_id: start_req.coordinator_id.clone(),
        model: start_req.model.clone(),
        need_vram_gib: start_req.need_vram_gib.max(0.25),
        need_ram_gib: start_req.need_ram_gib.max(0.25),
        device: "gpu".to_string(),
        gpus: start_req.gpus.clone(),
    };
    let budget = match check_worker_busy_for_shard(&state, &busy_probe).await {
        Ok(b) => b,
        Err(rej) => {
            return json_reply(
                StatusCode::CONFLICT,
                json!({
                    "error": {
                        "code": "node_busy",
                        "reason": rej.reason,
                        "message": rej.message,
                    }
                }),
            );
        }
    };

    let argv = match build_worker_argv(&state, &cfg_snap, &start_req, &resolved_source) {
        Ok(a) => a,
        Err(msg) => {
            return json_reply(
                StatusCode::BAD_GATEWAY,
                json!({"error": {"code": "backend_error", "message": msg}}),
            );
        }
    };
    let Some((prog, rest)) = argv.split_first() else {
        return json_reply(
            StatusCode::BAD_GATEWAY,
            json!({"error": {"code": "backend_error", "message": "empty worker argv"}}),
        );
    };

    let log_dir = state.state_dir.join("logs");
    let _ = std::fs::create_dir_all(&log_dir);
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("distributed-worker.log"))
        .ok();
    let mut cmd = Command::new(prog);
    cmd.args(rest);
    for (k, v) in llamacpp_gpu_env(&cfg_snap) {
        cmd.env(k, v);
    }
    if let Some(ref nccl) = start_req
        .nccl_ifname
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cmd.env("NCCL_SOCKET_IFNAME", nccl);
    }
    if let Some(ref gloo) = start_req
        .gloo_ifname
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cmd.env("GLOO_SOCKET_IFNAME", gloo);
    }
    cmd.stdin(Stdio::null());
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

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return json_reply(
                StatusCode::BAD_GATEWAY,
                json!({"error": {"code": "backend_error", "message": format!("failed to spawn {prog}: {e}")}}),
            );
        }
    };
    let pid = child.id() as i64;
    track_child(child);
    tokio::time::sleep(Duration::from_millis(60)).await;
    if !pid_alive(pid) {
        return json_reply(
            StatusCode::BAD_GATEWAY,
            json!({"error": {"code": "backend_error", "message": "experimental distributed worker exited immediately on startup"}}),
        );
    }

    let rt_norm = if start_req.runtime.eq_ignore_ascii_case("sglang") {
        "sglang".to_string()
    } else {
        "vllm".to_string()
    };
    let coord_id = hdr_coord.unwrap_or_else(|| start_req.coordinator_id.clone());
    *active_guard = Some(Arc::new(ActiveDistSession {
        session_id: session_id.clone(),
        coordinator_id: coord_id,
        runtime: rt_norm.clone(),
        model: start_req.model.clone(),
        node_rank: start_req.node_rank,
        pid,
        started_at_ms: now_epoch_ms(),
    }));
    drop(active_guard);

    let resp = DistributedStartResponse {
        session_id,
        node_id: state.node_id_opt(),
        runtime: rt_norm,
        experimental: true,
        node_rank: start_req.node_rank,
        usable_vram_gib: budget.usable_vram_gib,
        usable_ram_gib: budget.usable_ram_gib,
    };
    reply(
        &state,
        StatusCode::OK,
        serde_json::to_value(resp).unwrap_or_else(|_| json!({})),
    )
}

async fn distributed_stop(State(state): State<NodeState>, req: Request<Body>) -> Response {
    let (_parts, body_bytes, _peer_ip, _hdr_coord, _key) =
        match authorize_rpc_request(&state, req, "/distributed/stop", true).await {
            Ok(res) => res,
            Err(resp) => return resp,
        };
    let want_session = serde_json::from_slice::<Value>(&body_bytes)
        .ok()
        .and_then(|v| {
            v.get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let mut active_guard = state.distributed.active.lock().await;
    let should_stop = match (&*active_guard, want_session.as_deref()) {
        (Some(sess), Some(want)) => sess.session_id == want,
        (Some(_), None) => true,
        (None, _) => false,
    };
    let stopped = if should_stop {
        if let Some(sess) = active_guard.take() {
            let pid = sess.pid;
            drop(active_guard);
            tokio::task::spawn_blocking(move || stop_pid(pid))
                .await
                .ok();
            true
        } else {
            false
        }
    } else {
        false
    };
    reply(
        &state,
        StatusCode::OK,
        json!({"ok": true, "stopped": stopped, "experimental": true}),
    )
}

async fn distributed_status(State(state): State<NodeState>, req: Request<Body>) -> Response {
    if let Err(resp) = authorize_rpc_request(&state, req, "/distributed/status", false).await {
        return resp;
    }
    let mut active_guard = state.distributed.active.lock().await;
    let Some(sess) = active_guard.as_ref().cloned() else {
        return reply(
            &state,
            StatusCode::OK,
            json!({
                "active": false,
                "alive": false,
                "pid_alive": false,
                "experimental": true,
            }),
        );
    };
    let alive = pid_alive(sess.pid);
    if !alive {
        *active_guard = None;
    }
    drop(active_guard);
    reply(
        &state,
        StatusCode::OK,
        json!({
            "active": alive,
            "alive": alive,
            "pid_alive": alive,
            "experimental": true,
            "session_id": sess.session_id,
            "coordinator_id": sess.coordinator_id,
            "runtime": sess.runtime,
            "model": sess.model,
            "node_rank": sess.node_rank,
            "started_at_ms": sess.started_at_ms,
        }),
    )
}

pub(crate) fn distributed_routes() -> Router<NodeState> {
    Router::new()
        .route("/distributed/start", post(distributed_start))
        .route("/distributed/stop", post(distributed_stop))
        .route("/distributed/status", get(distributed_status))
}
