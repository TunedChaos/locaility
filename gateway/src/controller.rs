// gateway/src/controller.rs
//! How models get loaded into slots (spec 2). Two flavors:
//!
//! - Static: models already run somewhere else; model.url is the backend base
//!   URL, load_delay_ms simulates load time, and fail_load forces a failure.
//! - Hook: any other runtime. The gateway runs an external command
//!   (env LOCAILITY_RUNTIME_HOOK, default python3 -m locaility.runtime_hook)
//!   once per load or unload. The command prints one JSON line
//!   {"url": "...", "api_model": "..."} and exits non-zero on failure.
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
    /// name for the hook flavor). Any failure becomes a 502 in the scheduler.
    pub async fn load(
        &self,
        model_name: &str,
        model: &ModelSpec,
        slot_name: &str,
    ) -> Result<LoadOutcome, String> {
        match self {
            Self::Static => {
                if model.fail_load {
                    return Err(format!("simulated load failure for model '{}'", model_name));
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
                    .ok_or_else(|| format!("model '{}' has no url", model_name))?;
                Ok(LoadOutcome {
                    base_url: url.to_string(),
                    api_model: None,
                })
            }
            Self::Hook {
                command,
                config_path,
            } => {
                let config_path = config_path
                    .as_deref()
                    .ok_or_else(|| "hook runtime needs a config file path".to_string())?;
                let stdout = run_hook(
                    command,
                    "load",
                    Some(model_name),
                    Some(slot_name),
                    config_path,
                )
                .await?;
                parse_load_line(&stdout)
            }
            Self::Native { cfg, state_dir } => {
                let (cfg_snap, node_name, remote) = {
                    let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
                    let slot_cfg = guard.slots.iter().find(|s| s.name == slot_name).cloned();
                    let node_name = slot_cfg
                        .as_ref()
                        .and_then(|s| s.node.clone())
                        .unwrap_or_else(|| "local".to_string());
                    let remote = if node_name != "local" {
                        let node = guard
                            .nodes
                            .get(&node_name)
                            .ok_or_else(|| {
                                format!("slot '{slot_name}' references unknown node '{node_name}'")
                            })?
                            .clone();
                        Some((node, slot_cfg))
                    } else {
                        None
                    };
                    (guard.clone(), node_name, remote)
                };
                if let Some((node, slot_cfg)) = remote {
                    let mut payload = serde_json::Map::new();
                    payload.insert("model".into(), json!(model_name));
                    payload.insert("slot".into(), json!(slot_name));
                    if !model.raw.is_null() {
                        payload.insert("model_spec".into(), model.raw.clone());
                    }
                    if let Some(s) = slot_cfg {
                        payload.insert(
                            "slot_spec".into(),
                            json!({
                                "name": s.name,
                                "role": s.role,
                                "gpus": s.gpus,
                                "memory_gib": s.memory_gib,
                                "max_concurrency": s.max_concurrency,
                                "tensor_parallel_size": s.tensor_parallel_size,
                                "pipeline_parallel_size": s.pipeline_parallel_size,
                            }),
                        );
                    }
                    let url = format!("{}/load", node.url.trim_end_matches('/'));
                    crate::node_transport::validate_node_transport_url(
                        &node.url,
                        node.allow_plaintext,
                    )?;
                    let payload = Value::Object(payload);
                    let payload_bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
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
                    .await?;
                    if status == 401 || status == 403 {
                        // Log the auth failure with node name only; never tokens.
                        eprintln!(
                            "locaility-gateway: node '{node_name}' rejected the load request (HTTP {status})"
                        );
                        return Err(format!(
                            "node '{node_name}' rejected the request: HTTP {status}"
                        ));
                    }
                    if status >= 400 {
                        return Err(format!("node HTTP {status}: {body}"));
                    }
                    if let Err(e) = crate::node_auth::verify_worker_identity(
                        node.node_id.as_deref(),
                        None,
                        body.get("node_id").and_then(Value::as_str),
                        &node_name,
                    ) {
                        eprintln!("locaility-gateway: {e}");
                        return Err(e);
                    }
                    let backend_url = body
                        .get("url")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "node /load returned no url".to_string())?
                        .to_string();
                    let api_model = body
                        .get("api_model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    return Ok(LoadOutcome {
                        base_url: backend_url,
                        api_model,
                    });
                }
                let rt = runtime::NativeRuntime::new(cfg_snap, state_dir.clone());
                let target = rt.load_slot(model_name, slot_name, false).await?;
                Ok(LoadOutcome {
                    base_url: target.url,
                    api_model: target.api_model,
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
                let (cfg_snap, node_name, remote) = {
                    let guard = cfg.read().unwrap_or_else(|e| e.into_inner());
                    let node_name = guard
                        .slots
                        .iter()
                        .find(|s| s.name == slot_name)
                        .and_then(|s| s.node.clone())
                        .unwrap_or_else(|| "local".to_string());
                    let remote = if node_name != "local" {
                        guard.nodes.get(&node_name).cloned()
                    } else {
                        None
                    };
                    (guard.clone(), node_name, remote)
                };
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
        });
    }
    fallback.ok_or_else(|| "hook load printed no JSON line with a url".to_string())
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
        assert!(err.contains("simulated load failure"));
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
}
