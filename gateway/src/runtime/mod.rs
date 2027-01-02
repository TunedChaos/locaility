// gateway/src/runtime/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native Rust backend process manager for llamacpp, vllm, sglang, and mlx.
//! Replaces python3 -m locaility.runtime_hook on the hot path with zero Python
//! subprocesses; LOCAILITY_RUNTIME_HOOK still overrides when explicitly set.

mod adopt;
pub(crate) mod builders;
mod cpu_slot;
pub(crate) mod engines;
pub(crate) mod lora_media;
pub(crate) mod piper_tts;
mod proc;
mod slot_port;
#[cfg(test)]
mod tests;
pub(crate) mod thrash_guard;
pub(crate) mod tool_media;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use proc::stop_pid;
pub(crate) use proc::{pid_alive, track_child};

use serde_json::{json, Value};

use crate::config::Config;
use crate::http_client;

pub use builders::{
    expand_home, hf_hub_dir, is_downloaded, llamacpp_argv, llamacpp_cpu_env, llamacpp_gpu_env,
    mlx_argv, probe_cached_gguf_path, probe_cached_model_size_gib, render_models_ini,
    render_slot_models_ini, sglang_argv, slot_gpu_env, slots_or_default, vllm_argv,
};
pub(crate) use slot_port::pick_isolated_slot_port;
#[cfg(test)]
pub(crate) use slot_port::{isolated_runtime_health_path, isolated_slot_port_offset};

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

pub fn which(bin: &str) -> Option<PathBuf> {
    lora_media::resolve_binary_on_path_or_user_local(bin)
}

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

    pub(crate) fn proc_port(&self, key: &str) -> Option<u16> {
        self.proc_state(key)
            .get("port")
            .and_then(Value::as_u64)
            .map(|p| p as u16)
    }

    pub(crate) fn stop_proc(&self, key: &str) {
        if let Some(pid) = self.proc_state(key).get("pid").and_then(Value::as_i64) {
            stop_pid(pid);
        }
        let _ = fs::remove_file(self.state_dir.join(format!("{key}.json")));
    }

    pub(crate) async fn spawn_proc(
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

    /// Issue #60: returns [`LoadError`] so a permanent hardware-capacity
    /// failure stays classified all the way to the HTTP layer (413 with the
    /// capacity payload) instead of being flattened to a plain string.
    pub async fn load_slot(
        &self,
        model_name: &str,
        slot_name: &str,
        allow_download: bool,
    ) -> Result<RuntimeTarget, LoadError> {
        let model = self.cfg.models.get(model_name).ok_or_else(|| {
            LoadError::Other(format!("unknown model '{model_name}' (see: llm-use list)"))
        })?;
        if let Some(raw_url) = model.external_url() {
            crate::node_transport::validate_node_transport_url(raw_url, model.allow_plaintext)
                .map_err(LoadError::Other)?;
            return Ok(RuntimeTarget {
                url: raw_url.trim_end_matches('/').to_string(),
                api_model: model
                    .api_model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            });
        }
        let base_missing = model
            .adapter_of
            .as_deref()
            .and_then(|b| self.cfg.models.get(b.trim()))
            .is_some_and(|base_spec| !is_downloaded(base_spec));
        if !allow_download && (!is_downloaded(model) || base_missing) {
            let size = model
                .size_gib
                .map(|s| format!(" (about {s} GiB)"))
                .unwrap_or_default();
            return Err(LoadError::Other(format!(
                "'{model_name}' is not downloaded yet{size}. Ask the user first, check free disk, \
                 then re-run with --allow-download (one download at a time)."
            )));
        }

        // Issue #27: a slot explicitly pinned to the CPU (`device: "cpu"`)
        // runs on its own llama-server process and only enforces the RAM
        // reserve; every other slot stays on the shared GPU router. The
        // reserve gate queues per device, so CPU loads never wait behind GPU
        // VRAM waiters. `queue_timeout_s` is the default bound;
        // `resources.load_queue_timeout_s` overrides it. Issue #60: the gate
        // need is the model's memory estimate (memory_gib, else size_gib) and
        // a permanent capacity failure is returned before any queueing.
        let found = slots_or_default(&self.cfg)
            .into_iter()
            .enumerate()
            .find(|(_, s)| s.name == slot_name);
        let slot_ref = found.as_ref().map(|(_, s)| s);
        let hw_prof = crate::hardware::cached_profile();
        let slot_dev = slot_ref
            .map(|s| crate::device::effective_device(s, &hw_prof))
            .unwrap_or("gpu");
        let arm_mode = crate::device::resolve_arm_mode(model, slot_dev);
        let (eff_rt, eff_bin) = engines::resolve_effective_runtime(&self.cfg, slot_ref, model);
        let use_isolated = slot_ref.is_some_and(crate::device::isolated_slot)
            || matches!(
                arm_mode,
                crate::config::ExecutionMode::Cpu | crate::config::ExecutionMode::Hybrid
            )
            || (arm_mode == crate::config::ExecutionMode::Nvme
                && slot_ref
                    .is_some_and(|s| s.execution_mode.is_some() || s.storage_pool.is_some()))
            || model.runtime.is_some()
            || model.server_bin.is_some()
            || eff_bin != self.cfg.server_bin;

        let is_nvme = arm_mode == crate::config::ExecutionMode::Nvme || model.allow_disk_offload;
        let (drive_id, max_drive_streams) = if is_nvme {
            eprintln!(
                "locaility-gateway: loading '{model_name}' in nvme streaming mode (NVMe SSD recommended)"
            );
            let (did, cap) =
                thrash_guard::validate_and_resolve_nvme_lane(&self.cfg, slot_ref, model)
                    .map_err(LoadError::HardwareCapacity)?;
            (Some(did), cap)
        } else {
            (None, 1)
        };
        let split_need = engines::build_split_resource_need(
            model_name,
            model,
            slot_ref,
            slot_dev,
            arm_mode,
            drive_id,
            max_drive_streams,
        );

        self.reconcile_gpu_slot_handoff(model_name, slot_name, use_isolated, slot_dev)
            .await;
        if eff_rt == "llamacpp" && !use_isolated {
            let st = self.llamacpp_statuses().await;
            if st.get(model_name).map(String::as_str) == Some("loaded") {
                return Ok(RuntimeTarget {
                    url: self.base_url(),
                    api_model: Some(self.api_model(model_name)),
                });
            }
            self.unload_stale_llamacpp_gpu_models(model_name, slot_name, &st)
                .await;
        }
        crate::reserve_gate::acquire_for_need(
            &self.state_dir,
            model_name,
            slot_name,
            &split_need,
            self.cfg.gateway.queue_timeout_s,
        )
        .await?;
        let mut lease_guard = cpu_slot::DriveLeaseGuard::new(slot_name);
        let res: Result<RuntimeTarget, LoadError> = async {
            let heavy_size = model.memory_gib.max(model.size_gib.unwrap_or(0.0));
            if heavy_size >= 20.0 {
                let forced = std::env::var_os("LOCAILITY_FORCE_HEAVY").is_some();
                if let Err(msg) = crate::setup::enforce::check_heavy_with_hint(
                    &self.state_dir,
                    &format!("loading {model_name} ({heavy_size:.1} GiB)"),
                    forced,
                    crate::setup::enforce::local_minute_of_day(),
                    "set LOCAILITY_FORCE_HEAVY=1",
                ) {
                    return Err(LoadError::Other(msg));
                }
            }
            if use_isolated || (self.cfg.runtime == "llamacpp" && eff_rt != "llamacpp") {
                let (idx, slot) = found
                    .clone()
                    .unwrap_or_else(|| (0, crate::config::SlotConfig::default()));
                return self
                    .load_isolated_slot(model_name, slot_name, idx, &slot, arm_mode)
                    .await
                    .map_err(LoadError::Other);
            }
            if self.cfg.runtime == "llamacpp" {
                self.up_llamacpp().await.map_err(LoadError::Other)?;
                let st = self.llamacpp_statuses().await;
                if st.get(model_name).map(String::as_str) == Some("loaded") {
                    return Ok(RuntimeTarget {
                        url: self.base_url(),
                        api_model: Some(self.api_model(model_name)),
                    });
                }
                if !st.contains_key(model_name) {
                    let any_loaded = st
                        .values()
                        .any(|v| matches!(v.as_str(), "loaded" | "loading" | "sleeping"));
                    if any_loaded {
                        return Err(LoadError::Other(format!(
                            "'{model_name}' is new since the router started; unload other models first"
                        )));
                    }
                    self.stop_proc("server");
                    self.up_llamacpp().await.map_err(LoadError::Other)?;
                }
                self.wait_llamacpp_loaded(&self.base_url(), model_name, "server")
                    .await
                    .map_err(LoadError::Other)?;
                return Ok(RuntimeTarget {
                    url: self.base_url(),
                    api_model: Some(self.api_model(model_name)),
                });
            }

            let Some((idx, slot)) = found else {
                return Err(LoadError::Other(format!("unknown slot '{slot_name}'")));
            };
            if !matches!(eff_rt.as_str(), "vllm" | "sglang" | "mlx") {
                return self
                    .load_isolated_slot(model_name, slot_name, idx, &slot, arm_mode)
                    .await
                    .map_err(LoadError::Other);
            }
            let key = format!("server-{slot_name}");
            if self.proc_running(&key)
                && self.proc_state(&key).get("model").and_then(Value::as_str) == Some(model_name)
            {
                if let Some(p) = self.proc_port(&key) {
                    let u = format!("http://{}:{p}/v1/models", self.cfg.host);
                    if matches!(
                        http_client::get_json(&u, &[], 3.0).await,
                        Ok((200..=299, _))
                    ) {
                        return Ok(RuntimeTarget {
                            url: format!("http://{}:{p}", self.cfg.host),
                            api_model: Some(self.api_model(model_name)),
                        });
                    }
                }
            }
            self.stop_proc(&key);
            let port = self.cfg.backend_port + idx as u16;
            let argv = match self.cfg.runtime.as_str() {
                "vllm" => vllm_argv(&self.cfg, model_name, model, port, &slot),
                "sglang" => sglang_argv(&self.cfg, model_name, model, port, &slot),
                "mlx" => mlx_argv(&self.cfg, model, port),
                other => return Err(LoadError::Other(format!("unknown runtime '{other}'"))),
            };
            let env_extra = slot_gpu_env(&self.cfg, idx, &slot);
            self.spawn_proc(
                &key,
                argv,
                port,
                "/v1/models",
                json!({"model": model_name, "slot": slot_name}),
                env_extra,
            )
            .await
            .map_err(LoadError::Other)?;
            Ok(RuntimeTarget {
                url: format!("http://{}:{port}", self.cfg.host),
                api_model: Some(self.api_model(model_name)),
            })
        }
        .await;
        if res.is_ok() {
            lease_guard.disarm();
        }
        res
    }

    pub async fn unload_slot(
        &self,
        model_name: Option<&str>,
        slot_name: &str,
    ) -> Result<(), String> {
        crate::reserve_gate::release_drive_slot(slot_name);
        let key = format!("server-{slot_name}");
        let is_isolated = self.cfg.runtime != "llamacpp"
            || slots_or_default(&self.cfg)
                .into_iter()
                .find(|s| s.name == slot_name)
                .is_some_and(|s| crate::device::isolated_slot(&s))
            || self.proc_running(&key)
            || self.state_dir.join(format!("{key}.json")).exists();
        if is_isolated {
            let held = self
                .proc_state(&key)
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string);
            if model_name.is_none() || held.is_none() || held.as_deref() == model_name {
                self.stop_proc(&key);
            }
            return Ok(());
        }
        let Some(name) = model_name else {
            return Ok(());
        };
        let st = self.llamacpp_statuses().await;
        if !matches!(
            st.get(name).map(String::as_str),
            Some("loaded" | "loading" | "sleeping")
        ) {
            return Ok(());
        }
        let busy_limit = self.cfg.busy_timeout.unwrap_or(600);
        let mut waited = 0_u64;
        while waited < busy_limit {
            let q_url = format!("{}/slots?model={name}&autoload=false", self.base_url());
            let Ok((200..=299, Value::Array(arr))) = http_client::get_json(&q_url, &[], 3.0).await
            else {
                break;
            };
            if !arr
                .iter()
                .any(|s| s.get("is_processing").and_then(Value::as_bool) == Some(true))
            {
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            waited += 2;
        }
        let unload_url = format!("{}/models/unload", self.base_url());
        let _ = http_client::post_json(&unload_url, &[], &json!({"model": name}), 120.0).await;
        for _ in 0..120 {
            let st = self.llamacpp_statuses().await;
            if !matches!(
                st.get(name).map(String::as_str),
                Some("loaded" | "loading" | "sleeping")
            ) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Err(format!("model '{name}' did not unload"))
    }
}
