// gateway/src/cli_use_gateway.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Gateway lifecycle, admin headers, and slot snapshot helpers for `llm-use`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::config::{Config, SlotConfig};
use crate::http_client;
use crate::runtime::{self, NativeRuntime};
use crate::selector::SlotSnapshot;

pub fn gateway_url(cfg: &Config) -> String {
    if let Ok(env) = std::env::var("LOCAILITY_GATEWAY_URL") {
        let trimmed = env.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    format!("http://{}:{}", cfg.gateway.host, cfg.gateway.port)
}

pub fn admin_headers(cfg: &Config) -> Vec<(&'static str, String)> {
    http_client::bearer_headers(&cfg.gateway.admin_token_env)
}

pub async fn gateway_is_up(cfg: &Config) -> bool {
    let url = format!("{}/health", gateway_url(cfg));
    matches!(
        http_client::get_json(&url, &[], 2.0).await,
        Ok((200..=299, v)) if v.get("status").and_then(Value::as_str) == Some("ok")
    )
}

pub async fn start_gateway_daemon(
    cfg: &Config,
    config_path: &Path,
    state_dir: &Path,
) -> Result<String, String> {
    if gateway_is_up(cfg).await {
        return Ok(gateway_url(cfg));
    }
    fs::create_dir_all(state_dir).map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate binary: {e}"))?;
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(state_dir.join("gateway.log"))
        .map_err(|e| format!("cannot open gateway.log: {e}"))?;
    let log_err = log_file.try_clone().map_err(|e| e.to_string())?;

    let args = vec![
        "--config".to_string(),
        config_path.to_string_lossy().to_string(),
        "--state-dir".to_string(),
        state_dir.to_string_lossy().to_string(),
    ];
    let mut cmd = if runtime::which("nice").is_some() {
        let mut c = Command::new("nice");
        c.arg("-n").arg("5").arg(&exe).args(&args);
        c
    } else {
        let mut c = Command::new(&exe);
        c.args(&args);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start gateway: {e}"))?;
    let pid = child.id() as i64;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let pidfile = state_dir.join("gateway.json");
    let _ = fs::write(
        &pidfile,
        serde_json::to_string_pretty(&json!({"pid": pid, "started": now})).unwrap_or_default(),
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        if gateway_is_up(cfg).await {
            std::mem::forget(child);
            return Ok(gateway_url(cfg));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    Err(format!(
        "gateway did not start; see {}",
        state_dir.join("gateway.log").display()
    ))
}

pub(super) fn stop_gateway_daemon(state_dir: &Path) -> bool {
    let pidfile = state_dir.join("gateway.json");
    let pid = fs::read_to_string(&pidfile)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("pid").and_then(Value::as_i64));
    let _ = fs::remove_file(&pidfile);
    if let Some(p) = pid {
        runtime::stop_pid(p);
        return true;
    }
    false
}

pub(super) fn pick_slot<'a>(
    slots: &'a [SlotConfig],
    model_name: &str,
    mem: f64,
    wanted: Option<&str>,
    assignments: &BTreeMap<String, String>,
) -> Result<(&'a SlotConfig, Option<String>), String> {
    if let Some(w) = wanted {
        let s = slots
            .iter()
            .find(|s| s.name == w)
            .ok_or_else(|| format!("unknown slot '{w}'"))?;
        if s.memory_gib < mem {
            return Err(format!(
                "model '{model_name}' needs {mem} GiB but slot '{w}' has {} GiB",
                s.memory_gib
            ));
        }
        return Ok((s, assignments.get(&s.name).cloned()));
    }
    let fitting: Vec<&SlotConfig> = slots.iter().filter(|s| s.memory_gib >= mem).collect();
    if fitting.is_empty() {
        return Err(format!(
            "model '{model_name}' ({mem} GiB) does not fit any slot"
        ));
    }
    if let Some(empty) = fitting
        .iter()
        .copied()
        .filter(|s| !assignments.contains_key(&s.name))
        .min_by(|a, b| a.memory_gib.total_cmp(&b.memory_gib))
    {
        return Ok((empty, None));
    }
    let chosen = fitting[0];
    Ok((chosen, assignments.get(&chosen.name).cloned()))
}

pub(crate) fn take_opt(argv: &mut Vec<String>, flag: &str) -> Result<Option<String>, String> {
    if let Some(pos) = argv.iter().position(|a| a == flag) {
        if pos + 1 >= argv.len() {
            return Err(format!("{flag} needs a value"));
        }
        let val = argv[pos + 1].clone();
        argv.drain(pos..=pos + 1);
        return Ok(Some(val));
    }
    Ok(None)
}

pub async fn collect_slot_snapshots(
    cfg: &Config,
    rt: &NativeRuntime,
    gw: bool,
) -> Vec<SlotSnapshot> {
    if gw {
        let url = format!("{}/admin/slots", gateway_url(cfg));
        if let Ok((200..=299, body)) = http_client::get_json(&url, &admin_headers(cfg), 10.0).await
        {
            if let Some(arr) = body.get("slots").and_then(Value::as_array) {
                return arr
                    .iter()
                    .map(|s| SlotSnapshot {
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
    runtime::slots_or_default(cfg)
        .into_iter()
        .map(|s| {
            let model = held.get(&s.name).cloned();
            let ready = model.is_some();
            let device =
                crate::device::effective_device(&s, &crate::hardware::cached_profile()).to_string();
            SlotSnapshot {
                name: s.name,
                memory_gib: s.memory_gib,
                model,
                ready,
                device,
            }
        })
        .collect()
}
