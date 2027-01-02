// crates/locaility-server/src/runtime/load.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Per-slot model loading and unloading orchestration for `NativeRuntime`.

use std::time::Duration;

use serde_json::{json, Value};

use super::{
    cpu_slot, engines, is_downloaded, mlx_argv, sglang_argv, slot_gpu_env, slots_or_default,
    thrash_guard, vllm_argv, LoadError, NativeRuntime, RuntimeTarget,
};
use crate::http_client;

impl NativeRuntime {
    /// Returns [`LoadError`] so a permanent hardware-capacity failure stays
    /// classified all the way to the HTTP layer (413 with the capacity payload)
    /// instead of being flattened to a plain string.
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
