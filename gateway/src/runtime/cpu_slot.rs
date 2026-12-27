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
    llamacpp_cpu_argv, llamacpp_cpu_env, render_slot_models_ini, slots_or_default, NativeRuntime,
    RuntimeTarget,
};
use crate::http_client;

impl NativeRuntime {
    /// Slot names that run on a dedicated CPU llama-server (issue #27).
    pub(super) fn cpu_slot_names(&self) -> BTreeSet<String> {
        slots_or_default(&self.cfg)
            .into_iter()
            .filter(crate::device::explicit_cpu)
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
            || slots_or_default(&self.cfg).iter().any(|s| {
                crate::device::explicit_cpu(s) && self.proc_running(&format!("server-{}", s.name))
            })
    }

    /// Health for the llamacpp runtime: the GPU router, or when it is not
    /// running, any dedicated CPU slot server (issue #27).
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
            if !crate::device::explicit_cpu(&s) {
                continue;
            }
            let key = format!("server-{}", s.name);
            if !self.proc_running(&key) {
                continue;
            }
            let Some(p) = self.proc_port(&key) else {
                continue;
            };
            let url = format!("http://{}:{p}/models", self.cfg.host);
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

    /// Ensure a dedicated CPU llama-server is up for a `device: "cpu"` slot,
    /// load the model into it, and return its target (issue #27). The server
    /// runs with no GPU layers and no visible GPU devices on a port derived
    /// from the slot index, niced like every other backend.
    pub(super) async fn load_cpu_slot(
        &self,
        model_name: &str,
        slot_name: &str,
        idx: usize,
    ) -> Result<RuntimeTarget, String> {
        let key = format!("server-{slot_name}");
        let port = self.cfg.backend_port + idx as u16;
        let url = format!("http://{}:{port}", self.cfg.host);
        // Already serving this model: just verify it answers.
        if self.proc_running(&key)
            && self.proc_state(&key).get("model").and_then(Value::as_str) == Some(model_name)
        {
            let probe = format!("{url}/v1/models");
            if matches!(
                http_client::get_json(&probe, &[], 3.0).await,
                Ok((200..=299, _))
            ) {
                return Ok(RuntimeTarget {
                    url,
                    api_model: Some(self.api_model(model_name)),
                });
            }
        }
        self.stop_proc(&key);
        let ini_path = self.state_dir.join(format!("models-{slot_name}.ini"));
        fs::write(&ini_path, render_slot_models_ini(&self.cfg, model_name))
            .map_err(|e| format!("write {}: {e}", ini_path.display()))?;
        let mut argv = llamacpp_cpu_argv(&self.cfg, &ini_path, port);
        // Cap CPU threads from the resource reserves unless the user set them.
        if !crate::resources::threads_set(&self.cfg.server_args) {
            let reserved = crate::resources::load(&self.state_dir).cpu_threads;
            let cpus = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(0);
            if let Some(t) = crate::resources::thread_limit(cpus, reserved) {
                argv.push("--threads".to_string());
                argv.push(t.to_string());
            }
        }
        self.spawn_proc(
            &key,
            argv,
            port,
            "/models",
            json!({"model": model_name, "slot": slot_name, "device": "cpu"}),
            llamacpp_cpu_env(),
        )
        .await?;
        self.wait_llamacpp_loaded(&url, model_name, &key).await?;
        Ok(RuntimeTarget {
            url,
            api_model: Some(self.api_model(model_name)),
        })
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
                is_local && !crate::device::explicit_cpu(s)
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
}
