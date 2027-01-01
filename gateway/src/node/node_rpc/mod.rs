// gateway/src/node/node_rpc/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Loopback `rpc-server` process & tensor-cache manager for `locaility-node`
//! (Mode B cross-node model sharding). HTTP handlers live in `handlers.rs`.

mod handlers;

use std::fs::OpenOptions;
use std::net::TcpListener as StdTcpListener;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::config::Config;
use crate::node::NodeState;
use crate::node_busy::RpcStartRequest;
use crate::rpc_tunnel::server::now_epoch_ms;
use crate::runtime::{
    expand_home, llamacpp_cpu_env, llamacpp_gpu_env, pid_alive, port_free, stop_pid, track_child,
    which,
};

#[cfg(test)]
pub(crate) use handlers::rpc_start;
pub(crate) use handlers::{authorize_rpc_request, rpc_routes, validate_session_id};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcStartResponse {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    pub usable_vram_gib: f64,
    pub usable_ram_gib: f64,
    pub device: String,
    pub cache_enabled: bool,
    pub rpc_cache_bytes: u64,
}

pub(super) struct ActiveRpcSession {
    pub(super) session_id: String,
    pub(super) coordinator_id: String,
    pub(super) model: String,
    pub(super) device: String,
    pub(super) pid: i64,
    pub(super) rpc_port: u16,
    pub(super) cache_enabled: bool,
    pub(super) started_at_ms: u64,
    pub(super) last_heartbeat_ms: Arc<AtomicU64>,
    /// Serializes sequential `ggml-rpc` TCP connections for this session so a
    /// new connection never overlaps an exiting connection's EOF drain on `rpc-server`.
    pub(super) conn_mutex: Arc<Mutex<()>>,
}

#[derive(Default)]
pub(crate) struct RpcShardManager {
    pub(super) cli_allowed_coordinators: Vec<String>,
    pub(super) active: Mutex<Option<Arc<ActiveRpcSession>>>,
}

impl RpcShardManager {
    pub(crate) fn new(cli_allowed_coordinators: Vec<String>) -> Self {
        Self {
            cli_allowed_coordinators,
            active: Mutex::new(None),
        }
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

    pub(crate) async fn active_shard_count(&self) -> usize {
        usize::from(self.has_active_session().await)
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

pub(super) fn rpc_cache_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("cache").join("rpc")
}

fn sum_dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            total = total.saturating_add(sum_dir_bytes(&path));
        } else if meta.is_file() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

fn remove_dir_files(dir: &Path) -> Result<(usize, u64), String> {
    if !dir.exists() {
        return Ok((0, 0));
    }
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot read rpc cache dir {}: {e}", dir.display()))?;
    let mut count = 0usize;
    let mut reclaimed = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            let (c, b) = remove_dir_files(&path)?;
            count += c;
            reclaimed = reclaimed.saturating_add(b);
            let _ = std::fs::remove_dir(&path);
        } else if meta.is_file() {
            let len = meta.len();
            std::fs::remove_file(&path)
                .map_err(|e| format!("cannot remove cached tensor {}: {e}", path.display()))?;
            count += 1;
            reclaimed = reclaimed.saturating_add(len);
        }
    }
    Ok((count, reclaimed))
}

pub fn rpc_cache_bytes(state_dir: &Path) -> u64 {
    sum_dir_bytes(&rpc_cache_dir(state_dir))
}

pub fn prune_rpc_cache(state_dir: &Path) -> Result<(usize, u64), String> {
    remove_dir_files(&rpc_cache_dir(state_dir))
}

pub(crate) async fn worker_sharding_control_summary(state: &NodeState, cfg_json: &Value) -> Value {
    let allowed = handlers::effective_allowed_coordinators(state);
    let exp_enabled = state.distributed.is_enabled(&state.config_path);
    let cfg_server_bin = cfg_json
        .get("server_bin")
        .and_then(Value::as_str)
        .or_else(|| {
            cfg_json
                .get("llamacpp")
                .and_then(|l| l.get("server_bin"))
                .and_then(Value::as_str)
        });
    let resolved_rpc = resolve_rpc_server_bin(state, cfg_server_bin);
    let protected: Vec<String> = cfg_json
        .get("node")
        .and_then(|n| n.get("protected_processes"))
        .or_else(|| cfg_json.get("protected_processes"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    serde_json::json!({
        "allowed_coordinators": allowed,
        "allow_experimental_distributed": exp_enabled,
        "rpc_server_available": resolved_rpc.is_some(),
        "rpc_server_bin": resolved_rpc.map(|p| p.to_string_lossy().to_string()),
        "rpc_cache_bytes": rpc_cache_bytes(&state.state_dir),
        "active_rpc_shards": state.rpc.active_shard_count().await,
        "protected_processes": protected,
    })
}

pub(super) fn read_worker_cfg_val(config_path: &Path) -> Value {
    std::fs::read_to_string(config_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(Value::Null)
}

pub(crate) const RPC_SERVER_BIN_NAMES: &[&str] =
    &["rpc-server", "ggml-rpc-server", "llama-rpc-server"];

pub(crate) fn find_rpc_server_on_host(
    custom_bins: &[Option<&str>],
    cfg_server_bin: Option<&str>,
) -> Option<PathBuf> {
    if let Ok(ovr) = std::env::var("LOCAILITY_RPC_SERVER_BIN") {
        let t = ovr.trim();
        if !t.is_empty() {
            let p = expand_home(t);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    for custom in custom_bins.iter().copied().flatten() {
        let t = custom.trim();
        if !t.is_empty() {
            let p = expand_home(t);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    if let Some(sb) = cfg_server_bin.map(str::trim).filter(|s| !s.is_empty()) {
        let sb_path = expand_home(sb);
        if let Some(parent) = sb_path.parent() {
            for base in RPC_SERVER_BIN_NAMES {
                let cand = if cfg!(windows) {
                    parent.join(format!("{base}.exe"))
                } else {
                    parent.join(base)
                };
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    for base in RPC_SERVER_BIN_NAMES {
        if let Some(found) = which(base) {
            return Some(found);
        }
    }
    let user_local = expand_home("~/.local/bin");
    for base in RPC_SERVER_BIN_NAMES {
        let cand = if cfg!(windows) {
            user_local.join(format!("{base}.exe"))
        } else {
            user_local.join(base)
        };
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

pub(super) fn resolve_rpc_server_bin(
    state: &NodeState,
    cfg_server_bin: Option<&str>,
) -> Option<PathBuf> {
    let val = read_worker_cfg_val(&state.config_path);
    let custom = [
        val.get("node")
            .and_then(|n| n.get("rpc_server_bin"))
            .and_then(Value::as_str),
        val.get("rpc_server_bin").and_then(Value::as_str),
    ];
    find_rpc_server_on_host(&custom, cfg_server_bin)
}

fn pick_ephemeral_loopback_port() -> Result<u16, String> {
    let l = StdTcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("cannot allocate loopback port for rpc-server: {e}"))?;
    let p = l
        .local_addr()
        .map_err(|e| format!("cannot inspect loopback port for rpc-server: {e}"))?
        .port();
    Ok(p)
}

pub(super) async fn spawn_loopback_rpc_session(
    state: &NodeState,
    cfg_snap: &Config,
    rpc_bin: &Path,
    start_req: &RpcStartRequest,
    session_id: String,
    coordinator_id: String,
    cache_enabled: bool,
) -> Result<Arc<ActiveRpcSession>, String> {
    let device = if start_req.device.trim().eq_ignore_ascii_case("cpu") {
        "cpu".to_string()
    } else {
        "gpu".to_string()
    };
    let log_dir = state.state_dir.join("logs");
    let _ = std::fs::create_dir_all(&log_dir);
    let env_pairs = if device == "cpu" {
        llamacpp_cpu_env()
    } else if !start_req.gpus.is_empty() && !cfg_snap.no_gpu_pinning {
        let ids = start_req
            .gpus
            .iter()
            .filter_map(|v| {
                v.as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(str::to_string))
            })
            .collect::<Vec<_>>()
            .join(",");
        vec![
            ("CUDA_VISIBLE_DEVICES".to_string(), ids.clone()),
            ("HIP_VISIBLE_DEVICES".to_string(), ids.clone()),
            ("ROCR_VISIBLE_DEVICES".to_string(), ids.clone()),
            ("GGML_VK_VISIBLE_DEVICES".to_string(), ids),
        ]
    } else {
        llamacpp_gpu_env(cfg_snap)
    };

    for attempt in 0..3 {
        let rpc_port = pick_ephemeral_loopback_port()?;
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_dir.join("rpc-server.log"))
            .ok();

        let mut cmd = Command::new(rpc_bin);
        cmd.arg("-H")
            .arg("127.0.0.1")
            .arg("-p")
            .arg(rpc_port.to_string());
        if cache_enabled {
            let cdir = rpc_cache_dir(&state.state_dir);
            let _ = std::fs::create_dir_all(&cdir);
            cmd.arg("-c");
            cmd.env("LLAMA_CACHE", &cdir);
        }
        for (k, v) in &env_pairs {
            cmd.env(k, v);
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

        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn rpc-server: {e}"))?;
        let pid = child.id() as i64;
        track_child(child);

        // Yield briefly before the first bind-availability probe so `port_free`
        // (which binds 127.0.0.1:<rpc_port> momentarily) does not race `rpc-server`'s
        // initial `bind()` syscall, and retry with a fresh ephemeral port if another
        // concurrent process claimed `rpc_port` first.
        tokio::time::sleep(Duration::from_millis(40)).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut ready = false;
        while Instant::now() < deadline {
            if !pid_alive(pid) {
                break;
            }
            if !port_free("127.0.0.1", rpc_port) {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        if ready && pid_alive(pid) {
            let now_ms = now_epoch_ms();
            return Ok(Arc::new(ActiveRpcSession {
                session_id,
                coordinator_id,
                model: start_req.model.clone(),
                device,
                pid,
                rpc_port,
                cache_enabled,
                started_at_ms: now_ms,
                last_heartbeat_ms: Arc::new(AtomicU64::new(now_ms)),
                conn_mutex: Arc::new(Mutex::new(())),
            }));
        }
        tokio::task::spawn_blocking(move || stop_pid(pid))
            .await
            .ok();
        if attempt == 2 {
            break;
        }
    }

    Err("rpc-server exited or failed to bind loopback port within 10s".to_string())
}
