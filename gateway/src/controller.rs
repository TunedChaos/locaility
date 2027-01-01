// gateway/src/controller.rs
//! How models get loaded into slots (spec 2). Two flavors:
//!
//! - Static: models already run somewhere else; model.url is the backend base
//!   URL, load_delay_ms simulates load time, and fail_load forces a failure.
//! - Hook: optional override when env LOCAILITY_RUNTIME_HOOK is set.
//!   The gateway runs that external command once per load or unload.
//!   The command prints one JSON line {"url": "...", "api_model": "..."} and
//!   exits non-zero on failure.
//!
//! Loads and unloads are async and run with the scheduler lock released.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::{Config, ModelSpec};
use crate::http_client;
use crate::runtime;

/// What a successful load produced: the backend base URL and, when the runtime
/// serves the model under a different name, the API model name that replaces
/// "model" in the forwarded body.
#[derive(Debug, Clone)]
pub struct LoadOutcome {
    pub base_url: String,
    pub api_model: Option<String>,
    pub shard_plan: Option<crate::sharding::ShardPlan>,
}

/// The controller flavor, chosen from the config "runtime" key.
#[derive(Clone)]
pub enum Controller {
    /// runtime == "static": models have a url in the config already.
    Static,
    /// Explicit override via LOCAILITY_RUNTIME_HOOK.
    Hook {
        command: Vec<String>,
        config_path: Option<PathBuf>,
    },
    /// Default for real runtimes: in-process Rust backend + remote node HTTP.
    Native {
        cfg: Arc<RwLock<Config>>,
        state_dir: PathBuf,
    },
}

impl Controller {
    /// Build the controller for a config. "static" uses static URLs, a non-empty
    /// LOCAILITY_RUNTIME_HOOK uses the external hook, and everything else uses
    /// the native Rust controller (zero Python subprocesses).
    pub fn from_config(
        cfg: Arc<RwLock<Config>>,
        config_path: Option<&Path>,
        state_dir: PathBuf,
    ) -> Self {
        let runtime_kind = cfg
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .runtime
            .clone();
        if runtime_kind == "static" {
            return Self::Static;
        }
        if let Some(command) = std::env::var("LOCAILITY_RUNTIME_HOOK")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| v.split_whitespace().map(str::to_string).collect())
        {
            return Self::Hook {
                command,
                config_path: config_path.map(Path::to_path_buf),
            };
        }
        Self::Native { cfg, state_dir }
    }

    /// Load a model into a slot. Returns the backend base URL (and API model
    /// name for the hook flavor). Issue #60: failures stay classified as
    /// [`runtime::LoadError`]; a node that reports the model can never fit
    /// its memory surfaces as HardwareCapacity so the scheduler can answer
    /// 413 instead of 502.
    pub async fn load(
        &self,
        model_name: &str,
        model: &ModelSpec,
        slot_name: &str,
    ) -> Result<LoadOutcome, runtime::LoadError> {
        match self {
            Self::Static => {
                if model.fail_load {
                    return Err(runtime::LoadError::Other(format!(
                        "simulated load failure for model '{}'",
                        model_name
                    )));
                }
                if let Some(delay_ms) = model.load_delay_ms {
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                }
                let url = model
                    .url
                    .as_deref()
                    .filter(|u| !u.is_empty())
                    .ok_or_else(|| {
                        runtime::LoadError::Other(format!("model '{}' has no url", model_name))
                    })?;
                Ok(LoadOutcome {
                    base_url: url.to_string(),
                    api_model: None,
                    shard_plan: None,
                })
            }
            Self::Hook {
                command,
                config_path,
            } => {
                let config_path = config_path.as_deref().ok_or_else(|| {
                    runtime::LoadError::Other("hook runtime needs a config file path".to_string())
                })?;
                let stdout = run_hook(
                    command,
                    "load",
                    Some(model_name),
                    Some(slot_name),
                    config_path,
                )
                .await
                .map_err(runtime::LoadError::Other)?;
                parse_load_line(&stdout).map_err(runtime::LoadError::Other)
            }
            Self::Native { cfg, state_dir } => {
                if let Some(raw_url) = model.external_url() {
                    crate::node_transport::validate_node_transport_url(
                        raw_url,
                        model.allow_plaintext,
                    )
                    .map_err(runtime::LoadError::Other)?;
                    return Ok(LoadOutcome {
                        base_url: raw_url.trim_end_matches('/').to_string(),
                        api_model: model
                            .api_model
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string),
                        shard_plan: None,
                    });
                }
                let (cfg_snap, slot_cfg, node_name, remote) = {
                    let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
                    let slot_cfg = guard.slots.iter().find(|s| s.name == slot_name).cloned();
                    let is_sharded = slot_cfg
                        .as_ref()
                        .is_some_and(crate::config::SlotConfig::is_sharded);
                    let node_name = slot_cfg
                        .as_ref()
                        .and_then(|s| s.node.clone())
                        .unwrap_or_else(|| "local".to_string());
                    let remote = if !is_sharded && node_name != "local" {
                        let node = guard
                            .nodes
                            .get(&node_name)
                            .ok_or_else(|| {
                                runtime::LoadError::Other(format!(
                                    "slot '{slot_name}' references unknown node '{node_name}'"
                                ))
                            })?
                            .clone();
                        Some((node, slot_cfg.clone()))
                    } else {
                        None
                    };
                    (guard.clone(), slot_cfg, node_name, remote)
                };
                if let Some(ref s) = slot_cfg {
                    if s.is_sharded() {
                        let (target, plan) = crate::sharding::orchestrator::load_sharded_slot(
                            &cfg_snap, state_dir, None, model_name, model, slot_name, s,
                        )
                        .await?;
                        return Ok(LoadOutcome {
                            base_url: target.url,
                            api_model: target.api_model,
                            shard_plan: Some(plan),
                        });
                    }
                }
                if let Some((node, slot_cfg)) = remote {
                    let mut payload = serde_json::Map::new();
                    payload.insert("model".into(), json!(model_name));
                    payload.insert("slot".into(), json!(slot_name));
                    if !model.raw.is_null() {
                        payload.insert("model_spec".into(), model.raw.clone());
                    }
                    if let Some(s) = slot_cfg {
                        let mut slot_obj = serde_json::Map::new();
                        slot_obj.insert("name".into(), json!(s.name));
                        slot_obj.insert("role".into(), json!(s.role));
                        slot_obj.insert("gpus".into(), json!(s.gpus));
                        slot_obj.insert("memory_gib".into(), json!(s.memory_gib));
                        slot_obj.insert("max_concurrency".into(), json!(s.max_concurrency));
                        slot_obj
                            .insert("tensor_parallel_size".into(), json!(s.tensor_parallel_size));
                        slot_obj.insert(
                            "pipeline_parallel_size".into(),
                            json!(s.pipeline_parallel_size),
                        );
                        if let Some(ref dev) = s.device {
                            slot_obj.insert("device".into(), json!(dev));
                        }
                        if let Some(mode) = s.execution_mode {
                            slot_obj.insert("execution_mode".into(), json!(mode));
                        }
                        if let Some(ref rt) = s.runtime {
                            slot_obj.insert("runtime".into(), json!(rt));
                        }
                        if let Some(ref bin) = s.server_bin {
                            slot_obj.insert("server_bin".into(), json!(bin));
                        }
                        if let Some(ref pool) = s.storage_pool {
                            slot_obj.insert("storage_pool".into(), json!(pool));
                        }
                        payload.insert("slot_spec".into(), Value::Object(slot_obj));
                    }
                    let url = format!("{}/load", node.url.trim_end_matches('/'));
                    crate::node_transport::validate_node_transport_url(
                        &node.url,
                        node.allow_plaintext,
                    )
                    .map_err(runtime::LoadError::Other)?;
                    let payload = Value::Object(payload);
                    let payload_bytes = serde_json::to_vec(&payload)
                        .map_err(|e| runtime::LoadError::Other(e.to_string()))?;
                    let hdrs = crate::node_transport::coordinator_headers(
                        &node.token_env,
                        node.signing_key_env.as_deref(),
                        "POST",
                        &url,
                        &payload_bytes,
                    );
                    let (status, body) = http_client::http_json_ca(
                        "POST",
                        &url,
                        &hdrs,
                        payload_bytes,
                        node.timeout_s,
                        node.ca_cert.as_deref(),
                    )
                    .await
                    .map_err(runtime::LoadError::Other)?;
                    if status == 401 || status == 403 {
                        // Log the auth failure with node name only; never tokens.
                        eprintln!(
                            "locaility-gateway: node '{node_name}' rejected the load request (HTTP {status})"
                        );
                        return Err(runtime::LoadError::Other(format!(
                            "node '{node_name}' rejected the request: HTTP {status}"
                        )));
                    }
                    if status >= 400 {
                        // Issue #60: a 413 from the node carries the capacity
                        // payload; keep it classified instead of flattening to
                        // a generic backend error.
                        if let Some(cap) = hardware_capacity_from_node_error(&body) {
                            return Err(runtime::LoadError::HardwareCapacity(cap));
                        }
                        return Err(runtime::LoadError::Other(format!(
                            "node HTTP {status}: {body}"
                        )));
                    }
                    if let Err(e) = crate::node_auth::verify_worker_identity(
                        node.node_id.as_deref(),
                        None,
                        body.get("node_id").and_then(Value::as_str),
                        &node_name,
                    ) {
                        eprintln!("locaility-gateway: {e}");
                        return Err(runtime::LoadError::Other(e));
                    }
                    let backend_url = body
                        .get("url")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            runtime::LoadError::Other("node /load returned no url".to_string())
                        })?
                        .to_string();
                    let api_model = body
                        .get("api_model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    return Ok(LoadOutcome {
                        base_url: backend_url,
                        api_model,
                        shard_plan: None,
                    });
                }
                let rt = runtime::NativeRuntime::new(cfg_snap, state_dir.clone());
                let target = rt.load_slot(model_name, slot_name, false).await?;
                Ok(LoadOutcome {
                    base_url: target.url,
                    api_model: target.api_model,
                    shard_plan: None,
                })
            }
        }
    }

    /// Unload a model from a slot. Best effort: failures are ignored, matching
    /// the reference, because the slot is reset either way.
    pub async fn unload(&self, model_name: &str, slot_name: &str) {
        match self {
            Self::Static => {}
            Self::Hook {
                command,
                config_path,
            } => {
                if let Some(config_path) = config_path.as_deref() {
                    let _ = run_hook(
                        command,
                        "unload",
                        Some(model_name),
                        Some(slot_name),
                        config_path,
                    )
                    .await;
                }
            }
            Self::Native { cfg, state_dir } => {
                let (cfg_snap, is_external, is_sharded, node_name, remote) = {
                    let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
                    let is_external = guard
                        .models
                        .get(model_name)
                        .is_some_and(ModelSpec::has_external_url);
                    let slot_cfg = guard.slots.iter().find(|s| s.name == slot_name);
                    let is_sharded = slot_cfg.is_some_and(crate::config::SlotConfig::is_sharded);
                    let node_name = slot_cfg
                        .and_then(|s| s.node.clone())
                        .unwrap_or_else(|| "local".to_string());
                    let remote = if !is_external && !is_sharded && node_name != "local" {
                        guard.nodes.get(&node_name).cloned()
                    } else {
                        None
                    };
                    (guard.clone(), is_external, is_sharded, node_name, remote)
                };
                if is_external {
                    // External OpenAI servers are managed outside LocAIlity;
                    // clearing the slot leaves the remote server untouched.
                    return;
                }
                if is_sharded
                    || crate::sharding::orchestrator::has_active_sharded_slot(slot_name).await
                {
                    crate::sharding::orchestrator::unload_sharded_slot(
                        &cfg_snap, state_dir, slot_name,
                    )
                    .await;
                    return;
                }
                if let Some(node) = remote {
                    let url = format!("{}/unload", node.url.trim_end_matches('/'));
                    // Best effort, but auth failures and identity mismatches are
                    // logged so revocations are visible. Never log token values.
                    if let Err(e) = crate::node_transport::validate_node_transport_url(
                        &node.url,
                        node.allow_plaintext,
                    ) {
                        eprintln!("locaility-gateway: {e}");
                        return;
                    }
                    let payload_bytes =
                        serde_json::to_vec(&json!({"model": model_name, "slot": slot_name}))
                            .unwrap_or_default();
                    let hdrs = crate::node_transport::coordinator_headers(
                        &node.token_env,
                        node.signing_key_env.as_deref(),
                        "POST",
                        &url,
                        &payload_bytes,
                    );
                    if let Ok((status, body)) = http_client::http_json_ca(
                        "POST",
                        &url,
                        &hdrs,
                        payload_bytes,
                        120.0,
                        node.ca_cert.as_deref(),
                    )
                    .await
                    {
                        if status == 401 || status == 403 {
                            eprintln!(
                                "locaility-gateway: node '{node_name}' rejected the unload request (HTTP {status})"
                            );
                        } else if let Err(e) = crate::node_auth::verify_worker_identity(
                            node.node_id.as_deref(),
                            None,
                            body.get("node_id").and_then(Value::as_str),
                            &node_name,
                        ) {
                            eprintln!("locaility-gateway: {e}");
                        }
                    }
                } else {
                    let rt = runtime::NativeRuntime::new(cfg_snap, state_dir.clone());
                    let _ = rt.unload_slot(Some(model_name), slot_name).await;
                }
            }
        }
    }

    /// Unload a model (or reap an orphaned isolated local backend when
    /// `model_name` is `None`) for `slot_name`.
    pub async fn unload_or_reap(&self, model_name: Option<&str>, slot_name: &str) {
        if let Some(m) = model_name {
            self.unload(m, slot_name).await;
            return;
        }
        if let Self::Native { cfg, state_dir } = self {
            let (cfg_snap, is_sharded, is_local) = {
                let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
                let slot_cfg = guard.slots.iter().find(|s| s.name == slot_name);
                let is_sharded = slot_cfg.is_some_and(crate::config::SlotConfig::is_sharded);
                let is_local = slot_cfg
                    .and_then(|s| s.node.as_deref())
                    .is_none_or(|n| n.is_empty() || n == "local");
                (guard.clone(), is_sharded, is_local)
            };
            if is_sharded || crate::sharding::orchestrator::has_active_sharded_slot(slot_name).await
            {
                crate::sharding::orchestrator::unload_sharded_slot(&cfg_snap, state_dir, slot_name)
                    .await;
                return;
            }
            if is_local {
                let rt = runtime::NativeRuntime::new(cfg_snap, state_dir.clone());
                let _ = rt.unload_slot(None, slot_name).await;
            }
        }
    }

    /// Tell the runtime to forget everything (used after a config reload).
    pub async fn reset(&self) {
        if let Self::Hook {
            command,
            config_path,
        } = self
        {
            if let Some(config_path) = config_path.as_deref() {
                let _ = run_hook(command, "reset", None, None, config_path).await;
            }
        }
    }
}

/// Run the hook command with action and optional --model/--slot/--config.
/// Returns stdout on success; the error carries stderr (or the exit status).
async fn run_hook(
    command: &[String],
    action: &str,
    model: Option<&str>,
    slot: Option<&str>,
    config_path: &Path,
) -> Result<String, String> {
    let Some((program, args)) = command.split_first() else {
        return Err("hook command is empty".to_string());
    };
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args).arg(action).arg("--config").arg(config_path);
    if let Some(model) = model {
        cmd.arg("--model").arg(model);
    }
    if let Some(slot) = slot {
        cmd.arg("--slot").arg(slot);
    }
    let output = cmd
        .output()
        .await
        .map_err(|e| format!("hook command {} failed to start: {}", program, e))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("hook {} exited with {}", action, output.status)
        } else {
            format!("hook {} failed: {}", action, detail)
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Parse the hook's JSON line. The last line that is a JSON object with a
/// "url" string wins; anything else is an error.
fn parse_load_line(stdout: &str) -> Result<LoadOutcome, String> {
    let mut fallback = None;
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(url) = value.get("url").and_then(Value::as_str) else {
            continue;
        };
        fallback = Some(LoadOutcome {
            base_url: url.to_string(),
            api_model: value
                .get("api_model")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .map(str::to_string),
            shard_plan: None,
        });
    }
    fallback.ok_or_else(|| "hook load printed no JSON line with a url".to_string())
}

/// Issue #60: pull the capacity payload out of a node's error body when the
/// node refused the load with code "hardware_capacity_exceeded" (its /load
/// handler answers HTTP 413 for that). Falls back to a zeroed payload that
/// keeps the node's message so the caller still classifies the failure.
fn hardware_capacity_from_node_error(
    body: &Value,
) -> Option<crate::resources::HardwareCapacityError> {
    let error = body.get("error")?;
    if error.get("code").and_then(Value::as_str) != Some("hardware_capacity_exceeded") {
        return None;
    }
    let cap = error.get("capacity").and_then(|v| {
        serde_json::from_value::<crate::resources::HardwareCapacityError>(v.clone()).ok()
    });
    cap.or_else(|| {
        Some(crate::resources::HardwareCapacityError {
            need_gib: 0.0,
            live_total_gib: 0.0,
            reserve_gib: 0.0,
            device: String::new(),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("node reported a hardware capacity failure")
                .to_string(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_controller_uses_config_url() {
        // Static load is async (it may sleep), so drive it on a tiny runtime.
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let model = ModelSpec {
            url: Some("http://backend:1234".to_string()),
            memory_gib: 8.0,
            ..Default::default()
        };
        let outcome = rt
            .block_on(Controller::Static.load("alpha", &model, "slot1"))
            .unwrap();
        assert_eq!(outcome.base_url, "http://backend:1234");
        assert_eq!(outcome.api_model, None);
    }

    #[test]
    fn static_controller_fail_load() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let model = ModelSpec {
            url: Some("http://backend:1234".to_string()),
            memory_gib: 8.0,
            fail_load: true,
            ..Default::default()
        };
        let err = rt
            .block_on(Controller::Static.load("broken", &model, "slot1"))
            .unwrap_err();
        assert!(err.to_string().contains("simulated load failure"));
    }

    #[test]
    fn hardware_capacity_from_node_error_parses_full_and_partial() {
        // Full payload: code matches and capacity fields deserialize.
        let body = json!({
            "error": {
                "message": "needs 40 GiB, only 16 GiB usable",
                "type": "gateway",
                "code": "hardware_capacity_exceeded",
                "capacity": {
                    "need_gib": 40.0,
                    "live_total_gib": 32.0,
                    "reserve_gib": 16.0,
                    "device": "cuda0",
                    "message": "needs 40 GiB, only 16 GiB usable",
                },
            }
        });
        let cap = hardware_capacity_from_node_error(&body).expect("capacity payload");
        assert_eq!(cap.need_gib, 40.0);
        assert_eq!(cap.live_total_gib, 32.0);
        assert_eq!(cap.reserve_gib, 16.0);
        assert_eq!(cap.device, "cuda0");
        assert_eq!(cap.message, "needs 40 GiB, only 16 GiB usable");

        // Partial payload: code matches but capacity is missing/invalid, so we
        // fall back to a zeroed payload that keeps the node's message.
        let partial = json!({
            "error": {
                "message": "node refused: cannot fit",
                "type": "gateway",
                "code": "hardware_capacity_exceeded",
            }
        });
        let cap = hardware_capacity_from_node_error(&partial).expect("fallback payload");
        assert_eq!(cap.need_gib, 0.0);
        assert_eq!(cap.live_total_gib, 0.0);
        assert_eq!(cap.reserve_gib, 0.0);
        assert_eq!(cap.device, "");
        assert_eq!(cap.message, "node refused: cannot fit");

        // A different error code is not a hardware-capacity failure.
        let other = json!({
            "error": { "message": "boom", "type": "gateway", "code": "backend_error" }
        });
        assert!(hardware_capacity_from_node_error(&other).is_none());
    }

    #[test]
    fn parses_hook_output_line() {
        let outcome =
            parse_load_line("{\"url\": \"http://x:1\", \"api_model\": \"real\"}\n").unwrap();
        assert_eq!(outcome.base_url, "http://x:1");
        assert_eq!(outcome.api_model.as_deref(), Some("real"));
        let outcome = parse_load_line("noise\n{\"url\": \"http://y:2\"}\n").unwrap();
        assert_eq!(outcome.base_url, "http://y:2");
        assert_eq!(outcome.api_model, None);
        assert!(parse_load_line("no json here").is_err());
    }

    #[test]
    fn from_config_picks_native_by_default_and_hook_when_env_set() {
        let _lock = crate::kit::test_env::lock_env();
        let cfg = Arc::new(RwLock::new(Config {
            runtime: "llamacpp".into(),
            ..Default::default()
        }));
        {
            let _no_hook = crate::kit::test_env::EnvGuard::remove("LOCAILITY_RUNTIME_HOOK");
            assert!(matches!(
                Controller::from_config(cfg.clone(), None, PathBuf::from("/tmp")),
                Controller::Native { .. }
            ));
        }
        {
            let _hook = crate::kit::test_env::EnvGuard::set("LOCAILITY_RUNTIME_HOOK", "echo hook");
            assert!(matches!(
                Controller::from_config(cfg, None, PathBuf::from("/tmp")),
                Controller::Hook { .. }
            ));
        }
    }

    #[test]
    fn native_controller_routes_external_url_and_validates_transport() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut cfg = Config {
            runtime: "llamacpp".into(),
            ..Default::default()
        };
        let ext_loopback = ModelSpec {
            url: Some("http://127.0.0.1:11434/".to_string()),
            api_model: Some("qwen2.5-coder:32b".to_string()),
            ..Default::default()
        };
        cfg.models
            .insert("ollama-coder".into(), ext_loopback.clone());
        let shared = Arc::new(RwLock::new(cfg));
        let ctrl = Controller::Native {
            cfg: Arc::clone(&shared),
            state_dir: PathBuf::from("/nonexistent-state-dir"),
        };

        // Loopback HTTP succeeds and strips trailing slash while keeping api_model.
        let outcome = rt
            .block_on(ctrl.load("ollama-coder", &ext_loopback, "primary"))
            .expect("loopback external url should load");
        assert_eq!(outcome.base_url, "http://127.0.0.1:11434");
        assert_eq!(outcome.api_model.as_deref(), Some("qwen2.5-coder:32b"));

        // HTTPS external endpoint succeeds without allow_plaintext.
        let ext_https = ModelSpec {
            url: Some("https://inference.example.test:8443/".to_string()),
            api_model: Some("deepseek-r1".to_string()),
            ..Default::default()
        };
        let https_outcome = rt
            .block_on(ctrl.load("remote-https", &ext_https, "primary"))
            .expect("https external url should load");
        assert_eq!(
            https_outcome.base_url,
            "https://inference.example.test:8443"
        );
        assert_eq!(https_outcome.api_model.as_deref(), Some("deepseek-r1"));

        // Off-host plaintext HTTP is rejected by default.
        let ext_plain = ModelSpec {
            url: Some("http://198.51.100.20:8000".to_string()),
            ..Default::default()
        };
        let err = rt
            .block_on(ctrl.load("lan-plain", &ext_plain, "primary"))
            .expect_err("off-host plaintext http should fail by default");
        assert!(err.to_string().contains("allow_plaintext"));

        // Opting into allow_plaintext allows the off-host HTTP endpoint.
        let ext_plain_opt = ModelSpec {
            allow_plaintext: true,
            ..ext_plain
        };
        let opt_outcome = rt
            .block_on(ctrl.load("lan-plain", &ext_plain_opt, "primary"))
            .expect("allow_plaintext=true should allow off-host http");
        assert_eq!(opt_outcome.base_url, "http://198.51.100.20:8000");

        // Unloading an external URL model is a clean no-op (never spawns or errors).
        rt.block_on(ctrl.unload("ollama-coder", "primary"));
    }
}
