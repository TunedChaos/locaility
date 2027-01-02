// crates/locaility-server/src/runtime/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native Rust backend process manager for llamacpp, vllm, sglang, and mlx.
//! Replaces python3 -m locaility.runtime_hook on the hot path with zero Python
//! subprocesses; LOCAILITY_RUNTIME_HOOK still overrides when explicitly set.

mod adopt;
pub mod builders;
mod cpu_slot;
mod engines_argv;
pub mod engines {
    pub use super::engines_argv::*;
}
mod load;
pub mod lora_media;
pub mod piper_tts;
mod proc;
mod slot_port;
#[cfg(test)]
mod tests;
pub mod thrash_guard;
pub mod tool_media;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use proc::stop_pid;
pub use proc::{pid_alive, track_child};

use serde_json::{json, Value};

use crate::config::Config;
use crate::http_client;

pub use builders::{
    expand_home, hf_hub_dir, is_downloaded, llamacpp_argv, llamacpp_cpu_env, llamacpp_gpu_env,
    mlx_argv, probe_cached_gguf_path, probe_cached_model_size_gib, render_models_ini,
    render_slot_models_ini, sglang_argv, slot_gpu_env, slots_or_default, vllm_argv,
};
pub use slot_port::pick_isolated_slot_port;
#[cfg(test)]
pub use slot_port::{isolated_runtime_health_path, isolated_slot_port_offset};

#[derive(Debug, Clone)]
pub struct RuntimeTarget {
    pub url: String,
    pub api_model: Option<String>,
}

/// Issue #60 (milestone 0.7.1 pass 1): why a load failed. `HardwareCapacity`
/// means the pre-load check proved the model can never fit this node's memory
/// (HTTP 413 with the capacity payload); `Other` covers every other failure
/// (unknown model, download required, backend errors) and keeps the plain
/// message so existing callers and HTTP 502 handling stay unchanged.
#[derive(Debug, Clone)]
pub enum LoadError {
    HardwareCapacity(crate::resources::HardwareCapacityError),
    Other(String),
}

impl LoadError {
    pub fn is_hardware_capacity(&self) -> bool {
        matches!(self, Self::HardwareCapacity(_))
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HardwareCapacity(cap) => f.write_str(&cap.message),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<String> for LoadError {
    fn from(msg: String) -> Self {
        Self::Other(msg)
    }
}

impl From<crate::resources::LoadCheckError> for LoadError {
    fn from(e: crate::resources::LoadCheckError) -> Self {
        match e {
            crate::resources::LoadCheckError::HardwareCapacity(cap) => Self::HardwareCapacity(cap),
            crate::resources::LoadCheckError::TransientContention(msg) => Self::Other(msg),
        }
    }
}

/// Issue #60: the memory estimate a load needs, preferring the model's
/// `memory_gib` (the runtime footprint) over `size_gib` (the download size).
/// When neither is set the check cannot verify the model size and this
/// returns None, which the reserve gate treats as a 0 GiB need; warn on
/// stderr so operators know the check is not really guarding this model.
pub fn effective_load_memory_gib(model_name: &str, m: &crate::config::ModelSpec) -> Option<f64> {
    if m.memory_gib.is_finite() && m.memory_gib > 0.0 {
        return Some(m.memory_gib);
    }
    if let Some(size) = m.size_gib {
        if size.is_finite() && size > 0.0 {
            return Some(size);
        }
    }
    if let Some(probed) = probe_cached_model_size_gib(m) {
        if probed.is_finite() && probed > 0.0 {
            return Some(probed);
        }
    }
    eprintln!(
        "locaility-gateway: warning: model '{model_name}' has neither memory_gib nor size_gib set; \
         pre-load memory check cannot verify model size"
    );
    None
}

pub use locaility_core::fs_paths::which;

pub fn port_free(host: &str, port: u16) -> bool {
    TcpListener::bind((host, port)).is_ok()
}

pub struct NativeRuntime {
    pub cfg: Config,
    pub state_dir: PathBuf,
}

impl NativeRuntime {
    pub fn new(cfg: Config, state_dir: PathBuf) -> Self {
        Self { cfg, state_dir }
    }

    fn proc_state(&self, key: &str) -> Value {
        let p = self.state_dir.join(format!("{key}.json"));
        fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    }

    fn proc_running(&self, key: &str) -> bool {
        self.proc_state(key)
            .get("pid")
            .and_then(Value::as_i64)
            .is_some_and(proc::pid_or_pgid_alive)
    }

    pub fn proc_port(&self, key: &str) -> Option<u16> {
        self.proc_state(key)
            .get("port")
            .and_then(Value::as_u64)
            .map(|p| p as u16)
    }

    pub fn stop_proc(&self, key: &str) {
        if let Some(pid) = self.proc_state(key).get("pid").and_then(Value::as_i64) {
            stop_pid(pid);
        }
        let _ = fs::remove_file(self.state_dir.join(format!("{key}.json")));
    }

    pub async fn spawn_proc(
        &self,
        key: &str,
        argv: Vec<String>,
        port: u16,
        health_path: &str,
        extra: Value,
        env_extra: Vec<(String, String)>,
    ) -> Result<(), String> {
        let default_timeout = if key == "server" { 60.0 } else { 900.0 };
        let Some((prog, rest)) = argv.split_first() else {
            return Err("empty server argv".to_string());
        };
        let Some(resolved_prog) = which(prog) else {
            return Err(format!(
                "'{prog}' not found on PATH; install the runtime for this profile (see docs/profiles/)"
            ));
        };
        if !port_free(&self.cfg.host, port) {
            if key == "server" && self.adopt_running_router(port).await {
                return Ok(());
            }
            return Err(format!(
                "port {port} is in use; change backend_port in config.json"
            ));
        }
        fs::create_dir_all(&self.state_dir).map_err(|e| e.to_string())?;
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.state_dir.join(format!("{key}.log")))
            .map_err(|e| format!("cannot open log file: {e}"))?;
        let log_err = log_file.try_clone().map_err(|e| e.to_string())?;

        let mut cmd = if let Some(nice_bin) = which("nice") {
            let mut c = Command::new(nice_bin);
            c.arg("-n")
                .arg(self.cfg.nice.unwrap_or(10).to_string())
                .arg(&resolved_prog)
                .args(rest);
            c
        } else {
            let mut c = Command::new(&resolved_prog);
            c.args(rest);
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err));
        if let Some(t) = self.cfg.threads {
            if std::env::var_os("OMP_NUM_THREADS").is_none() {
                cmd.env("OMP_NUM_THREADS", t.to_string());
            }
        }
        for (k, v) in env_extra {
            cmd.env(k, v);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn {prog}: {e}"))?;
        let pid = child.id() as i64;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut st = serde_json::Map::new();
        st.insert("pid".into(), json!(pid));
        st.insert("port".into(), json!(port));
        st.insert("started".into(), json!(now));
        if let Value::Object(map) = extra {
            for (k, v) in map {
                st.insert(k, v);
            }
        }
        let state_path = self.state_dir.join(format!("{key}.json"));
        let tmp = self.state_dir.join(format!(".{key}.json.tmp"));
        fs::write(
            &tmp,
            serde_json::to_string_pretty(&Value::Object(st)).unwrap_or_default(),
        )
        .map_err(|e| e.to_string())?;
        fs::rename(&tmp, &state_path).map_err(|e| e.to_string())?;

        let timeout = self.cfg.start_timeout.unwrap_or(default_timeout);
        let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(timeout.max(1.0));
        let health_url = format!("http://{}:{}{}", self.cfg.host, port, health_path);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                let _ = fs::remove_file(&state_path);
                return Err(format!(
                    "server exited early; see {}",
                    self.state_dir.join(format!("{key}.log")).display()
                ));
            }
            if matches!(
                http_client::get_json(&health_url, &[], 3.0).await,
                Ok((200..=299, _))
            ) {
                track_child(child);
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        track_child(child);
        stop_pid(pid);
        let _ = fs::remove_file(&state_path);
        Err(format!(
            "server did not become healthy in time; see {}",
            self.state_dir.join(format!("{key}.log")).display()
        ))
    }

    pub fn base_url(&self) -> String {
        if self.cfg.runtime == "llamacpp" {
            let port = self.proc_port("server").unwrap_or(self.cfg.backend_port);
            return format!("http://{}:{port}", self.cfg.host);
        }
        for s in slots_or_default(&self.cfg) {
            let key = format!("server-{}", s.name);
            if self.proc_running(&key) {
                if let Some(p) = self.proc_port(&key) {
                    return format!("http://{}:{p}", self.cfg.host);
                }
            }
        }
        format!("http://{}:{}", self.cfg.host, self.cfg.backend_port)
    }

    pub fn running(&self) -> bool {
        if self.cfg.runtime == "llamacpp" {
            return self.llamacpp_running();
        }
        slots_or_default(&self.cfg)
            .iter()
            .any(|s| self.proc_running(&format!("server-{}", s.name)))
    }

    pub async fn healthy(&self) -> bool {
        if self.cfg.runtime == "llamacpp" {
            return self.llamacpp_healthy().await;
        }
        let mut live = Vec::new();
        for s in slots_or_default(&self.cfg) {
            let key = format!("server-{}", s.name);
            if self.proc_running(&key) {
                let st = self.proc_state(&key);
                if let Some(p) = st.get("port").and_then(Value::as_u64).map(|v| v as u16) {
                    let hp = st
                        .get("health_path")
                        .and_then(Value::as_str)
                        .filter(|s| s.starts_with('/'))
                        .unwrap_or("/v1/models");
                    live.push(format!("http://{}:{p}{hp}", self.cfg.host));
                }
            }
        }
        if live.is_empty() {
            return false;
        }
        for url in live {
            if !matches!(
                http_client::get_json(&url, &[], 3.0).await,
                Ok((200..=299, _))
            ) {
                return false;
            }
        }
        true
    }

    pub fn api_model(&self, name: &str) -> String {
        if self.cfg.runtime == "mlx" {
            return self
                .cfg
                .models
                .get(name)
                .and_then(|m| m.source.clone())
                .unwrap_or_else(|| name.to_string());
        }
        name.to_string()
    }

    async fn llamacpp_statuses(&self) -> BTreeMap<String, String> {
        if !self.proc_running("server") {
            return BTreeMap::new();
        }
        self.statuses_from(&self.base_url()).await
    }

    pub async fn assignments(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        if self.cfg.runtime == "llamacpp" {
            return self.llamacpp_assignments().await;
        }
        for s in slots_or_default(&self.cfg) {
            let key = format!("server-{}", s.name);
            if self.proc_running(&key) {
                if let Some(m) = self.proc_state(&key).get("model").and_then(Value::as_str) {
                    out.insert(s.name, m.to_string());
                }
            }
        }
        out
    }

    async fn up_llamacpp(&self) -> Result<(), String> {
        if self.proc_running("server") && self.healthy().await {
            return Ok(());
        }
        self.stop_proc("server");
        fs::create_dir_all(&self.state_dir).map_err(|e| e.to_string())?;
        let ini_path = self.state_dir.join("models.ini");
        fs::write(&ini_path, render_models_ini(&self.cfg)).map_err(|e| e.to_string())?;
        let argv = llamacpp_argv(&self.cfg, &ini_path);
        let mut argv = argv;
        let reserved = crate::resources::load(&self.state_dir).cpu_threads;
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0);
        if !crate::resources::threads_set(&self.cfg.server_args) {
            if let Some(t) = crate::resources::thread_limit(cpus, reserved) {
                argv.push("--threads".to_string());
                argv.push(t.to_string());
            }
        }
        let env_extra = llamacpp_gpu_env(&self.cfg);
        self.spawn_proc(
            "server",
            argv,
            self.cfg.backend_port,
            "/models",
            json!({}),
            env_extra,
        )
        .await
    }

    pub async fn up(&self) -> Result<(), String> {
        if self.cfg.runtime != "llamacpp" {
            if self.running() {
                return Ok(());
            }
            let Some(default) = self
                .cfg
                .default_model
                .as_deref()
                .filter(|m| crate::selector::parse_auto_target(m).is_none())
            else {
                return Err(
                    "this runtime serves one model per process; run: llm-use load NAME".into(),
                );
            };
            let slot = slots_or_default(&self.cfg)[0].name.clone();
            self.load_slot(default, &slot, false)
                .await
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
        self.up_llamacpp().await
    }

    pub fn down(&self) {
        if self.cfg.runtime == "llamacpp" {
            self.stop_untracked_router();
            self.stop_proc("server");
        }
        for s in slots_or_default(&self.cfg) {
            self.stop_proc(&format!("server-{}", s.name));
            crate::reserve_gate::release_drive_slot(&s.name);
        }
        let _ = fs::write(self.state_dir.join("slots.json"), "{}\n");
    }
}

pub async fn collect_slot_snapshots(
    cfg: &Config,
    rt: &NativeRuntime,
    gw: bool,
) -> Vec<crate::selector::SlotSnapshot> {
    if gw {
        let base = locaility_core::cli_primitives::gateway_url(cfg);
        let hdrs = locaility_core::cli_primitives::admin_headers(cfg);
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
                        crate::selector::SlotSnapshot {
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
    slots_or_default(cfg)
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
            crate::selector::SlotSnapshot {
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
