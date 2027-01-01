// gateway/src/runtime/cpu_slot.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dedicated per-slot CPU llama-server logic for issue #27.
//!
//! Slots with an explicit `device: "cpu"` run on their own llama-server
//! process (`server-<slot>` on `backend_port + idx`) with `--n-gpu-layers 0`
//! and every GPU visibility variable empty, so they can never touch a GPU and
//! never evict a warm model from the shared GPU router. This module holds the
//! llamacpp runtime helpers that span both the GPU router and those CPU slot
//! servers: status polling, the load wait loop, running/healthy/assignments
//! aggregation, and the CPU slot spawn itself.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{
    engines::{
        airllm_argv, is_llamacpp_family, isolated_llamacpp_argv, ktransformers_argv,
        render_isolated_models_ini, resolve_effective_runtime, resolve_storage_pool, RT_AIRLLM,
        RT_KTRANSFORMERS, RT_MLX, RT_PIPER, RT_SDCPP, RT_SGLANG, RT_VLLM, RT_WHISPERCPP,
    },
    llamacpp_cpu_env,
    lora_media::{sdcpp_argv, whispercpp_argv},
    mlx_argv,
    piper_tts::piper_bridge_argv,
    render_slot_models_ini, sglang_argv, slot_gpu_env, slots_or_default, thrash_guard, vllm_argv,
    NativeRuntime, RuntimeTarget,
};
use crate::config::{ExecutionMode, SlotConfig};
use crate::http_client;

/// RAII guard releasing a slot's per-drive NVMe I/O stream lease on error or task cancellation.
pub(super) struct DriveLeaseGuard<'a> {
    slot_name: Option<&'a str>,
}

impl<'a> DriveLeaseGuard<'a> {
    pub(super) fn new(slot_name: &'a str) -> Self {
        Self {
            slot_name: Some(slot_name),
        }
    }

    pub(super) fn disarm(&mut self) {
        self.slot_name = None;
    }
}

impl Drop for DriveLeaseGuard<'_> {
    fn drop(&mut self) {
        if let Some(slot) = self.slot_name.take() {
            crate::reserve_gate::release_drive_slot(slot);
        }
    }
}

struct IsolatedSpawnGuard<'a> {
    rt: &'a NativeRuntime,
    key: String,
    slot_name: &'a str,
    armed: bool,
}

impl<'a> IsolatedSpawnGuard<'a> {
    fn new(rt: &'a NativeRuntime, key: String, slot_name: &'a str) -> Self {
        Self {
            rt,
            key,
            slot_name,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for IsolatedSpawnGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.rt.stop_proc(&self.key);
            crate::reserve_gate::release_drive_slot(self.slot_name);
        }
    }
}

/// Compute the port offset from `backend_port` for an isolated slot server.
/// Offset `0` (`backend_port`) is reserved for the shared GPU router, and
/// offsets `1..total_slots` belong to `idx = 1..total_slots`, so an `idx == 0`
/// isolated slot binds `total_slots.max(1)` (staying inside contiguous worker
/// firewall blocks such as `18771..=18778`).
pub(crate) fn isolated_slot_port_offset(idx: usize, total_slots: usize) -> u16 {
    if idx == 0 {
        (total_slots.max(1)) as u16
    } else {
        idx as u16
    }
}

/// Check whether `(host, port)` can be bound WITHOUT `SO_REUSEADDR` so backends
/// using `cpp-httplib` default socket binds (`whisper-server`) never hit
/// `EADDRINUSE` against a recently vacated `TIME_WAIT` port.
#[cfg(unix)]
fn can_bind_without_reuseaddr(host: &str, port: u16) -> bool {
    use std::net::{SocketAddr, ToSocketAddrs};
    let bind_host = if host.trim().is_empty() {
        "127.0.0.1"
    } else {
        host.trim()
    };
    let Ok(mut addrs) = (bind_host, port).to_socket_addrs() else {
        return false;
    };
    let Some(addr) = addrs.next() else {
        return false;
    };
    unsafe {
        match addr {
            SocketAddr::V4(v4) => {
                let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
                if fd < 0 {
                    return false;
                }
                let mut sin: libc::sockaddr_in = std::mem::zeroed();
                sin.sin_family = libc::AF_INET as libc::sa_family_t;
                sin.sin_port = v4.port().to_be();
                sin.sin_addr.s_addr = u32::from_ne_bytes(v4.ip().octets());
                let ok = libc::bind(
                    fd,
                    (&raw const sin).cast::<libc::sockaddr>(),
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                ) == 0;
                libc::close(fd);
                ok
            }
            SocketAddr::V6(v6) => {
                let fd = libc::socket(libc::AF_INET6, libc::SOCK_STREAM, 0);
                if fd < 0 {
                    return false;
                }
                let mut sin6: libc::sockaddr_in6 = std::mem::zeroed();
                sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
                sin6.sin6_port = v6.port().to_be();
                sin6.sin6_flowinfo = v6.flowinfo();
                sin6.sin6_addr.s6_addr = v6.ip().octets();
                sin6.sin6_scope_id = v6.scope_id();
                let ok = libc::bind(
                    fd,
                    (&raw const sin6).cast::<libc::sockaddr>(),
                    std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                ) == 0;
                libc::close(fd);
                ok
            }
        }
    }
}

#[cfg(not(unix))]
fn can_bind_without_reuseaddr(host: &str, port: u16) -> bool {
    let bind_host = if host.trim().is_empty() {
        "127.0.0.1"
    } else {
        host.trim()
    };
    std::net::TcpListener::bind((bind_host, port)).is_ok()
}

/// Select a clean port inside the contiguous worker backend window
/// (`backend_port + 1..=backend_port + max(total_slots + 5, 7)`), preferring
/// `isolated_slot_port_offset(idx, total_slots)` and rotating past `TIME_WAIT`
/// or sibling-occupied ports without colliding with `backend_port` (`offset 0`).
pub(crate) fn pick_isolated_slot_port(
    host: &str,
    backend_port: u16,
    idx: usize,
    total_slots: usize,
    reserved_ports: &[u16],
) -> u16 {
    let preferred_off = isolated_slot_port_offset(idx, total_slots);
    let preferred = backend_port.saturating_add(preferred_off);
    if !reserved_ports.contains(&preferred) && can_bind_without_reuseaddr(host, preferred) {
        return preferred;
    }
    let max_slot_off = (total_slots.max(1)) as u16;
    let upper_off = max_slot_off.saturating_add(5).max(7);
    for off in (max_slot_off.saturating_add(1))..=upper_off {
        let cand = backend_port.saturating_add(off);
        if !reserved_ports.contains(&cand) && can_bind_without_reuseaddr(host, cand) {
            return cand;
        }
    }
    preferred
}

/// Canonical readiness probe path for an isolated per-slot runtime server.
pub(crate) fn isolated_runtime_health_path(eff_rt: &str) -> &'static str {
    if is_llamacpp_family(eff_rt) {
        "/models"
    } else if matches!(eff_rt, RT_WHISPERCPP | RT_PIPER) {
        "/health"
    } else {
        "/v1/models"
    }
}

impl NativeRuntime {
    /// Slot names that run on an isolated per-slot server process (`cpu`, `hybrid`,
    /// `nvme`, or per-slot runtime/binary override).
    pub(super) fn cpu_slot_names(&self) -> BTreeSet<String> {
        slots_or_default(&self.cfg)
            .into_iter()
            .filter(|s| {
                crate::device::isolated_slot(s) || self.proc_running(&format!("server-{}", s.name))
            })
            .map(|s| s.name)
            .collect()
    }

    /// Model statuses from any llama-server compatible endpoint (`base` is
    /// the scheme://host:port root). Shared by the GPU router and the
    /// dedicated CPU slot servers (issue #27).
    pub(super) async fn statuses_from(&self, base: &str) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let url = format!("{base}/models");
        let Ok((200..=299, body)) = http_client::get_json(&url, &[], 5.0).await else {
            return out;
        };
        if let Some(items) = body.get("data").and_then(Value::as_array) {
            for m in items {
                let Some(id) = m.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let status = match m.get("status") {
                    Some(Value::Object(obj)) => obj
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_string(),
                    Some(Value::String(s)) => s.clone(),
                    _ => "unknown".to_string(),
                };
                out.insert(id.to_string(), status);
            }
        }
        out
    }

    /// POST /models/load at a llama-server compatible endpoint and poll its
    /// /models status until the model reports loaded. Shared by the GPU
    /// router and the dedicated CPU slot servers (issue #27); `key` names the
    /// process whose log file to point at on failure.
    pub(super) async fn wait_llamacpp_loaded(
        &self,
        base: &str,
        model_name: &str,
        key: &str,
    ) -> Result<(), String> {
        let load_url = format!("{base}/models/load");
        let (code, body) =
            http_client::post_json(&load_url, &[], &json!({"model": model_name}), 30.0).await?;
        if code >= 400 {
            return Err(format!("backend /models/load returned HTTP {code}: {body}"));
        }
        let timeout = self.cfg.load_timeout.unwrap_or(900.0);
        let started = Instant::now();
        let deadline = started + Duration::from_secs_f64(timeout.max(1.0));
        while Instant::now() < deadline {
            let st = self.statuses_from(base).await;
            match st.get(model_name).map(String::as_str) {
                Some("loaded") => return Ok(()),
                Some("unloaded") if started.elapsed() > Duration::from_secs(5) => {
                    return Err(format!(
                        "'{model_name}' failed to load; see {}",
                        self.state_dir.join(format!("{key}.log")).display()
                    ));
                }
                _ => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
        Err(format!("timeout loading '{model_name}'"))
    }

    /// Issue #27: the shared GPU router or any dedicated CPU slot server
    /// counts as running for the llamacpp runtime.
    pub(super) fn llamacpp_running(&self) -> bool {
        self.proc_running("server")
            || slots_or_default(&self.cfg)
                .iter()
                .any(|s| self.proc_running(&format!("server-{}", s.name)))
    }

    /// Health for the llamacpp runtime: the GPU router, or when it is not
    /// running, any dedicated isolated slot server.
    pub(super) async fn llamacpp_healthy(&self) -> bool {
        if self.proc_running("server") {
            let Some(port) = self.proc_port("server") else {
                return false;
            };
            if !self.proc_running("server") {
                return false;
            }
            let url = format!("http://{}:{port}/models", self.cfg.host);
            return matches!(
                http_client::get_json(&url, &[], 3.0).await,
                Ok((200..=299, _))
            );
        }
        for s in slots_or_default(&self.cfg) {
            let key = format!("server-{}", s.name);
            if !self.proc_running(&key) {
                continue;
            }
            let Some(p) = self.proc_port(&key) else {
                continue;
            };
            let health_path = self
                .proc_state(&key)
                .get("health_path")
                .and_then(Value::as_str)
                .unwrap_or("/models")
                .to_string();
            let url = format!("http://{}:{p}{health_path}", self.cfg.host);
            if matches!(
                http_client::get_json(&url, &[], 3.0).await,
                Ok((200..=299, _))
            ) {
                return true;
            }
        }
        false
    }

    /// Slot-to-model map for the llamacpp runtime (issue #27): CPU slot
    /// servers report their model in the process state, GPU router models
    /// come from /models plus the slots.json table written by the scheduler.
    pub(super) async fn llamacpp_assignments(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let cpu_slots = self.cpu_slot_names();
        for s in slots_or_default(&self.cfg) {
            if !cpu_slots.contains(&s.name) {
                continue;
            }
            let key = format!("server-{}", s.name);
            if self.proc_running(&key) {
                if let Some(m) = self.proc_state(&key).get("model").and_then(Value::as_str) {
                    out.insert(s.name, m.to_string());
                }
            }
        }
        let loaded: Vec<String> = self
            .llamacpp_statuses()
            .await
            .into_iter()
            .filter(|(_, st)| matches!(st.as_str(), "loaded" | "loading" | "sleeping"))
            .map(|(k, _)| k)
            .collect();
        let slots_path = self.state_dir.join("slots.json");
        let saved: Value = fs::read_to_string(&slots_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        if let Some(map) = saved.as_object() {
            for (slot, entry) in map {
                // CPU slots already reported above; their mapping lives in
                // the process state, not in slots.json.
                if cpu_slots.contains(slot.as_str()) {
                    continue;
                }
                if let Some(m) = entry.get("model").and_then(Value::as_str) {
                    if loaded.iter().any(|l| l == m) {
                        out.insert(slot.clone(), m.to_string());
                    }
                }
            }
        }
        let assigned: Vec<String> = out.values().cloned().collect();
        for m in loaded.into_iter().filter(|m| !assigned.contains(m)) {
            if let Some(free) = slots_or_default(&self.cfg)
                .into_iter()
                .filter(|s| !cpu_slots.contains(&s.name))
                .find(|s| !out.contains_key(&s.name))
            {
                out.insert(free.name, m);
            }
        }
        out
    }

    /// Launch an isolated 4-tier slot server (`cpu`, `hybrid`, `nvme`, or a
    /// specialized engine such as `ik_llamacpp`, `bitnet`, `ktransformers`, or `airllm`).
    pub(super) async fn load_isolated_slot(
        &self,
        model_name: &str,
        slot_name: &str,
        idx: usize,
        slot: &SlotConfig,
        mode: ExecutionMode,
    ) -> Result<RuntimeTarget, String> {
        let Some(model) = self.cfg.models.get(model_name) else {
            return Err(format!("unknown model '{model_name}'"));
        };
        let (eff_rt, eff_bin) = resolve_effective_runtime(&self.cfg, Some(slot), model);
        let key = format!("server-{slot_name}");
        let all_slots = slots_or_default(&self.cfg);
        let total_slots = all_slots.len();
        if self.proc_running(&key)
            && self.proc_state(&key).get("model").and_then(Value::as_str) == Some(model_name)
        {
            if let Some(active_port) = self.proc_port(&key) {
                let active_url = format!("http://{}:{active_port}", self.cfg.host);
                let probe = format!("{active_url}{}", isolated_runtime_health_path(&eff_rt));
                if matches!(
                    http_client::get_json(&probe, &[], 3.0).await,
                    Ok((200..=299, _))
                ) {
                    return Ok(RuntimeTarget {
                        url: active_url,
                        api_model: Some(self.api_model_for(&eff_rt, model_name)),
                    });
                }
            }
        }
        self.stop_proc(&key);
        let reserved_ports: Vec<u16> = all_slots
            .iter()
            .filter(|s| s.name != slot_name)
            .filter_map(|s| self.proc_port(&format!("server-{}", s.name)))
            .collect();
        let port = pick_isolated_slot_port(
            &self.cfg.host,
            self.cfg.backend_port,
            idx,
            total_slots,
            &reserved_ports,
        );
        let url = format!("http://{}:{port}", self.cfg.host);
        let storage_dir =
            resolve_storage_pool(&self.cfg, Some(slot), model).map(|(_, _, path)| path);
        let reserved = crate::resources::load(&self.state_dir).cpu_threads;
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0);
        let thread_cap = if !crate::resources::threads_set(&self.cfg.server_args) {
            crate::resources::thread_limit(cpus, reserved).or(self.cfg.threads)
        } else {
            self.cfg.threads
        };

        let (mut argv, health_path, needs_llamacpp_load) = if is_llamacpp_family(&eff_rt) {
            let ini_path = self.state_dir.join(format!("models-{slot_name}.ini"));
            let ini = if mode == ExecutionMode::Cpu && storage_dir.is_none() {
                render_slot_models_ini(&self.cfg, model_name)
            } else {
                render_isolated_models_ini(&self.cfg, model_name, mode, storage_dir.as_deref())
            };
            fs::write(&ini_path, ini).map_err(|e| format!("write {}: {e}", ini_path.display()))?;
            let mut a =
                isolated_llamacpp_argv(&self.cfg, eff_bin.as_deref(), &ini_path, port, mode);
            if !crate::resources::threads_set(&self.cfg.server_args) {
                if let Some(t) = crate::resources::thread_limit(cpus, reserved) {
                    a.push("--threads".to_string());
                    a.push(t.to_string());
                }
            }
            (a, "/models", true)
        } else {
            let (a, hp) = match eff_rt.as_str() {
                RT_KTRANSFORMERS => (
                    ktransformers_argv(
                        &self.cfg,
                        &self.state_dir,
                        model_name,
                        model,
                        port,
                        thread_cap,
                    ),
                    "/v1/models",
                ),
                RT_AIRLLM => (
                    airllm_argv(
                        &self.cfg,
                        &self.state_dir,
                        model_name,
                        model,
                        slot,
                        port,
                        storage_dir.as_deref(),
                    ),
                    "/v1/models",
                ),
                RT_VLLM => (
                    vllm_argv(&self.cfg, model_name, model, port, slot),
                    "/v1/models",
                ),
                RT_SGLANG => (
                    sglang_argv(&self.cfg, model_name, model, port, slot),
                    "/v1/models",
                ),
                RT_MLX => (mlx_argv(&self.cfg, model, port), "/v1/models"),
                RT_SDCPP => (
                    sdcpp_argv(
                        &self.cfg,
                        eff_bin.as_deref(),
                        model,
                        port,
                        storage_dir.as_deref(),
                        thread_cap,
                    ),
                    "/v1/models",
                ),
                RT_WHISPERCPP => (
                    whispercpp_argv(
                        &self.cfg,
                        eff_bin.as_deref(),
                        model,
                        port,
                        storage_dir.as_deref(),
                        matches!(mode, ExecutionMode::Cpu | ExecutionMode::Nvme),
                        thread_cap,
                    ),
                    "/health",
                ),
                RT_PIPER => {
                    let raw_piper = eff_bin.as_deref().unwrap_or("piper");
                    let resolved_piper = super::which(raw_piper).ok_or_else(|| {
                        format!(
                            "'{raw_piper}' not found on PATH; install piper under ~/.local/bin (see docs/model-finder.md)"
                        )
                    })?;
                    let gw_exe = std::env::current_exe()
                        .map_err(|e| format!("cannot locate locaility-gateway binary: {e}"))?;
                    (
                        piper_bridge_argv(
                            &gw_exe,
                            &resolved_piper.to_string_lossy(),
                            &self.cfg,
                            model_name,
                            model,
                            port,
                            storage_dir.as_deref(),
                        ),
                        "/health",
                    )
                }
                other => return Err(format!("unknown runtime '{other}'")),
            };
            (a, hp, false)
        };

        if mode == ExecutionMode::Nvme || model.allow_disk_offload {
            argv = thrash_guard::wrap_nvme_argv_live(argv, &self.state_dir);
        }
        let env_extra = if matches!(mode, ExecutionMode::Cpu | ExecutionMode::Nvme) {
            llamacpp_cpu_env()
        } else {
            slot_gpu_env(&self.cfg, idx, slot)
        };
        let dev_str = mode.as_str();
        self.spawn_proc(
            &key,
            argv,
            port,
            health_path,
            json!({
                "model": model_name,
                "slot": slot_name,
                "device": dev_str,
                "execution_mode": dev_str,
                "runtime": eff_rt,
                "health_path": health_path,
            }),
            env_extra,
        )
        .await?;
        let mut spawn_guard = IsolatedSpawnGuard::new(self, key.clone(), slot_name);
        if needs_llamacpp_load {
            self.wait_llamacpp_loaded(&url, model_name, &key).await?;
        }
        spawn_guard.disarm();
        Ok(RuntimeTarget {
            url,
            api_model: Some(self.api_model_for(&eff_rt, model_name)),
        })
    }

    pub(super) fn api_model_for(&self, runtime: &str, name: &str) -> String {
        if runtime == RT_MLX {
            return self
                .cfg
                .models
                .get(name)
                .and_then(|m| m.source.clone())
                .unwrap_or_else(|| name.to_string());
        }
        name.to_string()
    }

    /// Count configured local GPU slots that share the single llamacpp GPU router.
    pub(super) fn local_gpu_slot_count(&self) -> usize {
        slots_or_default(&self.cfg)
            .into_iter()
            .filter(|s| {
                let is_local = s
                    .node
                    .as_deref()
                    .is_none_or(|n| n.trim().is_empty() || n.eq_ignore_ascii_case("local"));
                is_local && !crate::device::isolated_slot(s)
            })
            .count()
    }

    /// When a host has only one local GPU slot on the shared llamacpp router,
    /// any other model still active in the router is orphaned or being replaced
    /// by `slot_name`. Unload it before checking the resource reserve so its
    /// VRAM is reclaimed instead of deadlocking `reserve_gate::acquire_for`.
    pub(super) async fn unload_stale_llamacpp_gpu_models(
        &self,
        keep_model: &str,
        slot_name: &str,
        statuses: &BTreeMap<String, String>,
    ) {
        if self.local_gpu_slot_count() > 1 {
            return;
        }
        for (other, status) in statuses {
            if other != keep_model && matches!(status.as_str(), "loaded" | "loading" | "sleeping") {
                eprintln!(
                    "locaility-gateway: unloading stale llamacpp model '{other}' before loading '{keep_model}' on '{slot_name}'"
                );
                let _ = self.unload_slot(Some(other), slot_name).await;
            }
        }
    }

    /// Reconcile shared-router vs isolated-server handoffs on a GPU slot before
    /// checking VRAM reserves (stopping an old `server-<slot>` when returning to
    /// `llama-server`, or unloading stale `llamacpp` models when launching `sdcpp`).
    pub(super) async fn reconcile_gpu_slot_handoff(
        &self,
        model_name: &str,
        slot_name: &str,
        use_isolated: bool,
        slot_dev: &str,
    ) {
        if !use_isolated {
            self.stop_proc(&format!("server-{slot_name}"));
        } else if self.cfg.runtime == "llamacpp" && slot_dev == "gpu" {
            let st = self.llamacpp_statuses().await;
            self.unload_stale_llamacpp_gpu_models(model_name, slot_name, &st)
                .await;
        }
    }

    /// Subset of `assignments()` whose backend slot is actively loading or
    /// processing tokens right now (idle warm models in VRAM are excluded).
    pub async fn active_busy_assignments(&self) -> BTreeMap<String, String> {
        let all = self.assignments().await;
        if all.is_empty() {
            return BTreeMap::new();
        }
        let is_slot_array_busy = |arr: &[Value]| {
            arr.iter().any(|item| {
                item.get("is_processing").and_then(Value::as_bool) == Some(true)
                    || item.get("state").and_then(Value::as_u64) == Some(1)
            })
        };
        let mut busy = BTreeMap::new();
        if self.cfg.runtime == "llamacpp" {
            let statuses = self.llamacpp_statuses().await;
            let cpu_slots = self.cpu_slot_names();
            let base = self.base_url();
            for (slot_name, model_name) in all {
                if cpu_slots.contains(&slot_name) {
                    let key = format!("server-{slot_name}");
                    if let Some(p) = self.proc_port(&key) {
                        let url = format!("http://{}:{p}/slots", self.cfg.host);
                        if let Ok((200..=299, Value::Array(arr))) =
                            http_client::get_json(&url, &[], 0.5).await
                        {
                            if is_slot_array_busy(&arr) {
                                busy.insert(slot_name, model_name);
                            }
                        }
                    }
                    continue;
                }
                if statuses.get(&model_name).map(String::as_str) == Some("loading") {
                    busy.insert(slot_name, model_name);
                    continue;
                }
                let q_url = format!(
                    "{}/slots?model={model_name}&autoload=false",
                    base.trim_end_matches('/')
                );
                let resp = match http_client::get_json(&q_url, &[], 0.5).await {
                    Ok((200..=299, Value::Array(arr))) => Some(arr),
                    _ => match http_client::get_json(
                        &format!("{}/slots", base.trim_end_matches('/')),
                        &[],
                        0.5,
                    )
                    .await
                    {
                        Ok((200..=299, Value::Array(arr))) => Some(arr),
                        _ => None,
                    },
                };
                if resp.as_deref().is_some_and(is_slot_array_busy) {
                    busy.insert(slot_name, model_name);
                }
            }
            return busy;
        }
        for (slot_name, model_name) in all {
            let key = format!("server-{slot_name}");
            if let Some(p) = self.proc_port(&key) {
                let url = format!("http://{}:{p}/slots", self.cfg.host);
                if let Ok((200..=299, Value::Array(arr))) =
                    http_client::get_json(&url, &[], 0.5).await
                {
                    if is_slot_array_busy(&arr) {
                        busy.insert(slot_name, model_name);
                    }
                }
            }
        }
        busy
    }
}
