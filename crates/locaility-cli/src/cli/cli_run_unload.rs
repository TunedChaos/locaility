// crates/locaility-cli/src/cli/cli_run_unload.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Clean local-host drain and model unload helper for `llm-use run` / `locaility_run`.
//!
//! Waits via `/events/wait` (bounded timeout, zero polling loops) if an inference
//! request is actively running or loading on a local-host slot, then unloads all
//! idle local-host model servers regardless of the 15-minute `recently_used`
//! contention window while preserving the gateway daemon, task holds, and remote
//! worker nodes.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::bench::speed_safety::{snapshot_local_loaded_slots, unload_local_slots, LoadedSlot};
use crate::cli_use::{admin_headers, gateway_is_up, gateway_url};
use crate::config::Config;
use crate::http_client::get_json;
use crate::runtime::NativeRuntime;

const DEFAULT_DRAIN_TIMEOUT_S: u64 = 60;
const STATUS_TIMEOUT_S: f64 = 10.0;
const MAX_WAIT_CHUNK_S: f64 = 30.0;

fn drain_timeout() -> Duration {
    let secs = std::env::var("LOCAILITY_RUN_DRAIN_TIMEOUT_S")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_DRAIN_TIMEOUT_S);
    Duration::from_secs(secs)
}

fn is_local_node(node: Option<&Value>) -> bool {
    match node.and_then(Value::as_str) {
        None | Some("") | Some("local") => true,
        Some(_) => false,
    }
}

fn local_inference_active(slots_json: &Value, queue_json: &Value) -> bool {
    let mut local_models = BTreeSet::new();
    if let Some(arr) = slots_json.get("slots").and_then(Value::as_array) {
        for slot in arr {
            if !is_local_node(slot.get("node")) {
                continue;
            }
            if let Some(m) = slot.get("model").and_then(Value::as_str) {
                if !m.trim().is_empty() {
                    local_models.insert(m);
                }
            }
            let state = slot.get("state").and_then(Value::as_str).unwrap_or("");
            if matches!(state, "loading" | "unloading") {
                return true;
            }
            if slot.get("in_flight").and_then(Value::as_u64).unwrap_or(0) > 0 {
                return true;
            }
        }
    }
    if let Some(models) = queue_json.get("models").and_then(Value::as_object) {
        for (model_name, entry) in models {
            if !local_models.contains(model_name.as_str()) {
                continue;
            }
            if entry.get("waiting").and_then(Value::as_u64).unwrap_or(0) > 0 {
                return true;
            }
        }
    }
    false
}

fn snapshot_idle_local_slots(slots_json: &Value) -> Vec<LoadedSlot> {
    let mut idle_names = BTreeSet::new();
    if let Some(arr) = slots_json.get("slots").and_then(Value::as_array) {
        for slot in arr {
            if !is_local_node(slot.get("node")) {
                continue;
            }
            if slot.get("in_flight").and_then(Value::as_u64).unwrap_or(0) == 0 {
                if let Some(name) = slot.get("name").and_then(Value::as_str) {
                    idle_names.insert(name.to_string());
                }
            }
        }
    }
    snapshot_local_loaded_slots(slots_json)
        .into_iter()
        .filter(|s| idle_names.contains(&s.slot))
        .collect()
}

pub async fn drain_and_unload_local_for_run(state_dir: &Path) -> bool {
    let Ok(cfg) = Config::load(&state_dir.join("config.json")) else {
        return false;
    };
    if !gateway_is_up(&cfg).await {
        NativeRuntime::new(cfg, state_dir.to_path_buf()).down();
        eprintln!("llm-use: unloaded local models for task");
        return true;
    }

    let base = gateway_url(&cfg);
    let hdrs = admin_headers(&cfg);
    let timeout = drain_timeout();
    let deadline = Instant::now() + timeout;
    let mut final_slots = json!({});
    let mut stayed_busy = false;

    loop {
        let Ok((_, slots)) =
            get_json(&format!("{base}/admin/slots"), &hdrs, STATUS_TIMEOUT_S).await
        else {
            break;
        };
        let queue = get_json(&format!("{base}/admin/queue"), &hdrs, STATUS_TIMEOUT_S)
            .await
            .map(|(_, q)| q)
            .unwrap_or_else(|_| json!({}));
        final_slots = slots;

        if !local_inference_active(&final_slots, &queue) {
            stayed_busy = false;
            break;
        }

        let now = Instant::now();
        if now >= deadline {
            stayed_busy = true;
            break;
        }
        let rem = deadline.saturating_duration_since(now).as_secs_f64();
        let chunk = rem.clamp(0.05, MAX_WAIT_CHUNK_S);
        let wait_url =
            format!("{base}/events/wait?types=drained,idle&immediate=false&timeout_s={chunk:.2}");
        let _ = get_json(&wait_url, &hdrs, chunk + 5.0).await;
    }

    let idle_local = snapshot_idle_local_slots(&final_slots);
    if !stayed_busy {
        if let Some(arr) = final_slots.get("slots").and_then(Value::as_array) {
            let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
            for slot in arr {
                if !is_local_node(slot.get("node")) {
                    continue;
                }
                let is_empty = slot.get("model").is_none_or(Value::is_null)
                    && slot.get("state").and_then(Value::as_str) == Some("empty");
                if let (true, Some(name)) = (is_empty, slot.get("name").and_then(Value::as_str)) {
                    if state_dir.join(format!("server-{name}.json")).exists() {
                        let _ = rt.unload_slot(None, name).await;
                    }
                }
            }
        }
    }
    if idle_local.is_empty() {
        if stayed_busy {
            eprintln!(
                "llm-use: active local inference still running after {}s; keeping active slot(s) loaded and running niced",
                timeout.as_secs()
            );
            return false;
        }
        return true;
    }

    match unload_local_slots(&base, &hdrs, &idle_local).await {
        Ok(()) => {
            if stayed_busy {
                eprintln!(
                    "llm-use: unloaded {} idle local slot(s); left active in-flight slot(s) running",
                    idle_local.len()
                );
                false
            } else {
                eprintln!(
                    "llm-use: unloaded {} local model slot(s) for task",
                    idle_local.len()
                );
                true
            }
        }
        Err(e) => {
            eprintln!("llm-use: local slot unload error ({e}); running anyway");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    use crate::kit::test_env::unique_temp_dir;

    #[tokio::test]
    async fn drains_inflight_local_request_unloads_local_recently_used_and_skips_remote_workers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let slot_polls = Arc::new(AtomicUsize::new(0));
        let wait_calls = Arc::new(AtomicUsize::new(0));
        let unloaded_bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));

        let polls_c = Arc::clone(&slot_polls);
        let waits_c = Arc::clone(&wait_calls);
        let unloaded_c = Arc::clone(&unloaded_bodies);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let polls = Arc::clone(&polls_c);
                let waits = Arc::clone(&waits_c);
                let unloaded = Arc::clone(&unloaded_c);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("");

                    let (status, resp_body) = if first_line.starts_with("GET /health ") {
                        (200, json!({"status": "ok"}).to_string())
                    } else if first_line.starts_with("GET /admin/slots ") {
                        let c = polls.fetch_add(1, Ordering::SeqCst);
                        let inflight = if c == 0 { 1 } else { 0 };
                        (
                            200,
                            json!({
                                "slots": [
                                    {
                                        "name": "slot1",
                                        "node": "local",
                                        "state": "ready",
                                        "model": "qwen3-coder",
                                        "in_flight": inflight,
                                        "last_agent": "opencode",
                                        "held_by": "task-1"
                                    },
                                    {
                                        "name": "worker-slot",
                                        "node": "worker-a",
                                        "state": "ready",
                                        "model": "qwen3-4b",
                                        "in_flight": 0
                                    }
                                ]
                            })
                            .to_string(),
                        )
                    } else if first_line.starts_with("GET /admin/queue ") {
                        (
                            200,
                            json!({"models": {}, "holds": [{"slot": "slot1", "node": "local"}]})
                                .to_string(),
                        )
                    } else if first_line.starts_with("GET /events/wait") {
                        waits.fetch_add(1, Ordering::SeqCst);
                        (200, json!({"matched": true}).to_string())
                    } else if first_line.starts_with("POST /admin/unload ") {
                        if let Ok(val) = serde_json::from_str::<Value>(body_str) {
                            unloaded.lock().await.push(val);
                        }
                        (200, json!({"unloaded": true}).to_string())
                    } else {
                        (404, json!({"error": "not_found"}).to_string())
                    };

                    let reply = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = sock.write_all(reply.as_bytes()).await;
                });
            }
        });

        let state = unique_temp_dir("locaility-run-unload-test");
        std::fs::write(
            state.join("config.json"),
            json!({
                "runtime": "static",
                "gateway": {"host": "127.0.0.1", "port": port}
            })
            .to_string(),
        )
        .unwrap();

        let ok = drain_and_unload_local_for_run(&state).await;
        assert!(ok, "expected local slot unload to succeed");
        assert!(
            wait_calls.load(Ordering::SeqCst) >= 1,
            "expected /events/wait drain"
        );

        let payloads = unloaded_bodies.lock().await.clone();
        assert_eq!(payloads, vec![json!({"slot": "slot1"})]);

        server.abort();
        let _ = std::fs::remove_dir_all(&state);
    }
}
