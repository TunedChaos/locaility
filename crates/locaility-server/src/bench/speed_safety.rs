// crates/locaility-server/src/bench/speed_safety.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Safety rails for `locaility bench speed` (issue #85):
//!
//! 1. Default overnight execution window (overridden with `--now`).
//! 2. `nice -n` priority lowering for `llama-bench` subprocesses.
//! 3. Chunked `/events/wait` busy-wait loop (`<= 300s` per call) that never
//!    cancels or interrupts in-flight requests.
//! 4. Local-only (`node == "local"`) slot snapshot, unload, and restore by
//!    explicit slot name (never `{"all": true}`).

use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::bench::speed_served::BENCH_AGENT;
use crate::config::BenchSpeedConfig;
use crate::http_client::{get_json, post_json};
use crate::setup::enforce;

/// Upper bound enforced by `events_http::WAIT_TIMEOUT_MAX`, in seconds.
pub const MAX_EVENT_WAIT_S: f64 = 300.0;
const STATUS_TIMEOUT_S: f64 = 10.0;
const UNLOAD_TIMEOUT_S: f64 = 30.0;
const LOAD_TIMEOUT_S: f64 = 120.0;
const LOCAL_NODE: &str = "local";

/// A `(slot, model)` pair loaded locally before a benchmark run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSlot {
    pub slot: String,
    pub model: String,
}

/// Parse `"HH:MM"` into minutes since midnight (`0..1440`).
pub fn parse_hm(s: &str) -> Result<u32, String> {
    let s = s.trim();
    let (h, m) = s
        .split_once(':')
        .ok_or_else(|| format!("expected HH:MM, got '{s}'"))?;
    let hour: u32 = h
        .trim()
        .parse()
        .map_err(|_| format!("invalid hour in '{s}'"))?;
    let minute: u32 = m
        .trim()
        .parse()
        .map_err(|_| format!("invalid minute in '{s}'"))?;
    if hour > 23 {
        return Err(format!("hour out of range in '{s}'"));
    }
    if minute > 59 {
        return Err(format!("minute out of range in '{s}'"));
    }
    Ok(hour * 60 + minute)
}

/// True when `now_min` falls inside `[start_hm, end_hm)`.
/// Handles wrap-around windows such as `22:00..06:00` and open windows (`start == end`).
pub fn in_window(now_min: u32, start_hm: &str, end_hm: &str) -> Result<bool, String> {
    let now = now_min.min(1439);
    let start = parse_hm(start_hm)?;
    let end = parse_hm(end_hm)?;
    if start == end {
        return Ok(true);
    }
    if start < end {
        Ok(now >= start && now < end)
    } else {
        Ok(now >= start || now < end)
    }
}

/// Evaluate the execution window at an explicit minute, honoring `--now`.
pub fn check_window_at(
    now_min: u32,
    start_hm: &str,
    end_hm: &str,
    override_now: bool,
) -> Result<(), String> {
    if override_now {
        return Ok(());
    }
    if in_window(now_min, start_hm, end_hm)? {
        Ok(())
    } else {
        Err(format!(
            "outside benchmark window {start_hm}..{end_hm} (pass --now to override)"
        ))
    }
}

/// Current local time in minutes since midnight, using the cross-platform
/// `clock::local_hh_mm()` helper.
pub fn current_local_minutes() -> u32 {
    let (h, m) = crate::clock::local_hh_mm();
    h * 60 + m
}

/// Evaluate the effective overnight window at an explicit minute of day
/// against saved preferences and `bench.speed` config.
pub fn effective_window_check_at(
    state_dir: &Path,
    scfg: &BenchSpeedConfig,
    override_now: bool,
    now_min: u32,
) -> Result<(), String> {
    if override_now || enforce::pref_str(state_dir, "heavy_gpu") == "anytime" {
        return Ok(());
    }
    let defaults = BenchSpeedConfig::default();
    let custom_bench_window =
        scfg.window_start != defaults.window_start || scfg.window_end != defaults.window_end;
    if custom_bench_window {
        check_window_at(now_min, &scfg.window_start, &scfg.window_end, false)
    } else {
        enforce::check_heavy_with_hint(state_dir, "bench speed", false, now_min, "pass --now")
    }
}

/// Evaluate the effective overnight window against saved preferences and
/// `bench.speed` config. Used identically by `--dry-run` and live runs so
/// dry-run never disagrees with execution.
pub fn effective_window_check(
    state_dir: &Path,
    scfg: &BenchSpeedConfig,
    override_now: bool,
) -> Result<(), String> {
    effective_window_check_at(state_dir, scfg, override_now, current_local_minutes())
}

/// Effective window label shown in `--dry-run` output.
pub fn effective_window_label(state_dir: &Path, scfg: &BenchSpeedConfig) -> String {
    if enforce::pref_str(state_dir, "heavy_gpu") == "anytime" {
        return "anytime".to_string();
    }
    let defaults = BenchSpeedConfig::default();
    let custom_bench_window =
        scfg.window_start != defaults.window_start || scfg.window_end != defaults.window_end;
    if custom_bench_window {
        format!("{}..{}", scfg.window_start, scfg.window_end)
    } else {
        enforce::pref_str(state_dir, "quiet_hours").replace('-', "..")
    }
}

/// Run `bin argv...` wrapped in `nice -n <nice_level>` when supported.
pub fn exec_llama_bench_niced(
    bin: &Path,
    argv: &[String],
    nice_level: i32,
) -> Result<String, String> {
    let mut cmd = if use_nice(nice_level) {
        let mut c = Command::new("nice");
        c.arg("-n").arg(nice_level.to_string()).arg(bin);
        c
    } else {
        Command::new(bin)
    };
    cmd.args(argv);
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run {}: {e}", bin.display()))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success() {
        Ok(stdout)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let msg = if stderr.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        Err(format!(
            "llama-bench exited with {}: {}",
            out.status,
            msg.trim()
        ))
    }
}

fn use_nice(nice_level: i32) -> bool {
    #[cfg(unix)]
    {
        nice_level > 0 && find_in_path("nice").is_some()
    }
    #[cfg(not(unix))]
    {
        let _ = nice_level;
        false
    }
}

#[cfg(unix)]
fn find_in_path(prog: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(prog))
        .find(|p| p.is_file())
}

fn is_local_node(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty() || s.eq_ignore_ascii_case(LOCAL_NODE),
        _ => false,
    }
}

fn slots_array(slots_json: &Value) -> &[Value] {
    if let Some(arr) = slots_json.as_array() {
        arr.as_slice()
    } else if let Some(arr) = slots_json.get("slots").and_then(Value::as_array) {
        arr.as_slice()
    } else {
        &[]
    }
}

/// True when any local slot has `in_flight > 0`, any queue model has waiting
/// or in-flight requests, or any local hold is active.
pub fn is_gateway_busy(slots_json: &Value, queue_json: &Value) -> bool {
    for slot in slots_array(slots_json) {
        if !is_local_node(slot.get("node")) {
            continue;
        }
        if slot.get("in_flight").and_then(Value::as_u64).unwrap_or(0) > 0 {
            return true;
        }
    }
    if let Some(models) = queue_json.get("models").and_then(Value::as_object) {
        for entry in models.values() {
            let waiting = entry.get("waiting").and_then(Value::as_u64).unwrap_or(0);
            let in_flight = entry.get("in_flight").and_then(Value::as_u64).unwrap_or(0);
            if waiting > 0 || in_flight > 0 {
                return true;
            }
        }
    }
    if let Some(holds) = queue_json.get("holds").and_then(Value::as_array) {
        if holds.iter().any(|h| is_local_node(h.get("node"))) {
            return true;
        }
    }
    false
}

/// True when `model_name` can only fit a Mode B sharded slot (or is pinned to one),
/// requiring `--mode served` instead of raw unauthenticated `llama-bench --rpc`.
pub fn model_requires_sharded_served_bench(
    cfg: &crate::config::Config,
    model_name: &str,
    spec: &crate::config::ModelSpec,
) -> bool {
    if cfg.slots.is_empty() || !cfg.slots.iter().any(crate::config::SlotConfig::is_sharded) {
        return false;
    }
    let need = cfg.model_mem(model_name).max(spec.memory_gib);
    let hw_prof = cfg.profile.as_deref().unwrap_or("gpu");
    let mut fits_single = false;
    let mut fits_sharded = false;
    for slot in &cfg.slots {
        let dev = crate::device::effective_device(slot, hw_prof);
        if !crate::device::model_fits_device(&spec.device, dev) {
            continue;
        }
        let node = slot.node.as_deref().unwrap_or("local");
        let tags = crate::sched_nodes::node_tags(cfg, node);
        if !crate::sched_nodes::pin_matches_slot(cfg, &slot.name, node, dev, tags, Some(spec)) {
            continue;
        }
        if !spec.bypasses_mem_cap(&cfg.runtime) && slot.memory_gib < need {
            continue;
        }
        if slot.is_sharded() {
            fits_sharded = true;
        } else {
            fits_single = true;
        }
    }
    fits_sharded && !fits_single
}

/// Snapshot `(slot, model)` pairs currently ready on the local host only.
/// Remote worker slots are never included.
pub fn snapshot_local_loaded_slots(slots_json: &Value) -> Vec<LoadedSlot> {
    let mut out = Vec::new();
    for slot in slots_array(slots_json) {
        if !is_local_node(slot.get("node")) {
            continue;
        }
        if slot.get("state").and_then(Value::as_str) != Some("ready") {
            continue;
        }
        let Some(name) = slot.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(model) = slot
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.trim().is_empty())
        else {
            continue;
        };
        out.push(LoadedSlot {
            slot: name.to_string(),
            model: model.to_string(),
        });
    }
    out.sort_by(|a, b| a.slot.cmp(&b.slot));
    out
}

/// Wait until the live gateway is idle using chunked `/events/wait` calls
/// (`<= 300s` per request) up to `busy_timeout_s`. Never cancels requests.
pub async fn wait_until_idle(
    gateway_url: &str,
    headers: &[(&str, String)],
    busy_timeout_s: u64,
) -> Result<(), String> {
    let base = gateway_url.trim_end_matches('/');
    let deadline = Instant::now() + Duration::from_secs(busy_timeout_s);
    loop {
        let (_, slots) =
            get_json(&format!("{base}/admin/slots"), headers, STATUS_TIMEOUT_S).await?;
        let (_, queue) =
            get_json(&format!("{base}/admin/queue"), headers, STATUS_TIMEOUT_S).await?;
        if !is_gateway_busy(&slots, &queue) {
            return Ok(());
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(format!(
                "gateway stayed busy for {busy_timeout_s}s; aborting without interrupting requests"
            ));
        }
        let remaining = deadline.saturating_duration_since(now).as_secs_f64();
        let chunk = remaining.clamp(0.05, MAX_EVENT_WAIT_S);
        let url =
            format!("{base}/events/wait?types=drained,idle&immediate=false&timeout_s={chunk:.2}");
        let _ = get_json(&url, headers, chunk + 5.0).await;
    }
}

/// Unload each named local slot individually (`{"slot": name}`), never `{"all": true}`.
pub async fn unload_local_slots(
    gateway_url: &str,
    headers: &[(&str, String)],
    slots: &[LoadedSlot],
) -> Result<(), String> {
    let base = gateway_url.trim_end_matches('/');
    for s in slots {
        let (status, _) = post_json(
            &format!("{base}/admin/unload"),
            headers,
            &json!({ "slot": s.slot }),
            UNLOAD_TIMEOUT_S,
        )
        .await?;
        if !(200..300).contains(&status) {
            return Err(format!("unload slot '{}' returned HTTP {status}", s.slot));
        }
    }
    Ok(())
}

/// Restore the pre-benchmark local slots, unloading any slot whose loaded model
/// changed during the run. Returns warnings (empty on full success).
pub async fn restore_local_slots(
    gateway_url: &str,
    headers: &[(&str, String)],
    before: &[LoadedSlot],
    current_slots_json: &Value,
) -> Vec<String> {
    let base = gateway_url.trim_end_matches('/');
    let mut warnings = Vec::new();
    let current = snapshot_local_loaded_slots(current_slots_json);
    let stale: Vec<LoadedSlot> = current
        .into_iter()
        .filter(|cur| {
            before
                .iter()
                .find(|b| b.slot == cur.slot)
                .is_none_or(|b| b.model != cur.model)
        })
        .collect();
    if let Err(e) = unload_local_slots(base, headers, &stale).await {
        warnings.push(format!("cleanup unload failed: {e}"));
    }
    for s in before {
        match post_json(
            &format!("{base}/admin/load"),
            headers,
            &json!({ "model": s.model, "slot": s.slot }),
            LOAD_TIMEOUT_S,
        )
        .await
        {
            Ok((status, _)) if (200..300).contains(&status) => {}
            Ok((status, _)) => warnings.push(format!(
                "restore slot '{}' ({}) returned HTTP {status}",
                s.slot, s.model
            )),
            Err(e) => warnings.push(format!(
                "restore slot '{}' ({}) failed: {e}",
                s.slot, s.model
            )),
        }
    }
    warnings
}

/// Cooperatively unload any local slot still loaded by `locaility-bench` when
/// the rig started with zero local models loaded. Never sends `{"all": true}`
/// and leaves alone any slot another user claimed in the meantime.
pub async fn cleanup_bench_local_slots(
    gateway_url: &str,
    headers: &[(&str, String)],
    current_slots_json: &Value,
) -> Vec<String> {
    let base = gateway_url.trim_end_matches('/');
    let mut warnings = Vec::new();
    for s in snapshot_local_loaded_slots(current_slots_json) {
        match post_json(
            &format!("{base}/admin/unload"),
            headers,
            &json!({
                "slot": s.slot,
                "cooperative": true,
                "agent": BENCH_AGENT,
            }),
            UNLOAD_TIMEOUT_S,
        )
        .await
        {
            Ok((status, _)) if (200..300).contains(&status) => {}
            Ok((status, _)) => warnings.push(format!(
                "cleanup cooperative unload of slot '{}' returned HTTP {status}",
                s.slot
            )),
            Err(e) => warnings.push(format!(
                "cleanup cooperative unload of slot '{}' failed: {e}",
                s.slot
            )),
        }
    }
    warnings
}

/// Atomically wait for the local gateway to go idle and acquire an exclusive
/// local task hold (`POST /admin/tasks/{task_id}/hold`) so other agents queue
/// cleanly instead of loading models onto the local GPU during `llama-bench`
/// or evicting models mid-repetition. Returns `Ok(true)` when held, `Ok(false)`
/// on older gateways that return HTTP 404 for `/hold`.
pub async fn acquire_local_bench_hold(
    gateway_url: &str,
    headers: &[(&str, String)],
    task_id: &str,
    steps: Option<u32>,
    busy_timeout_s: u64,
) -> Result<bool, String> {
    let base = gateway_url.trim_end_matches('/');
    let deadline = Instant::now() + Duration::from_secs(busy_timeout_s);
    let mut payload = json!({
        "local_only": true,
        "pid": std::process::id(),
    });
    if let Some(n) = steps {
        payload["steps"] = json!(n);
    }
    loop {
        let rem = deadline.saturating_duration_since(Instant::now()).as_secs();
        wait_until_idle(base, headers, rem).await?;
        let (status, _) = post_json(
            &format!("{base}/admin/tasks/{task_id}/hold"),
            headers,
            &payload,
            STATUS_TIMEOUT_S,
        )
        .await?;
        if (200..300).contains(&status) {
            return Ok(true);
        }
        if status == 404 {
            return Ok(false);
        }
        if status != 409 {
            return Err(format!(
                "hold task '{task_id}' returned unexpected HTTP {status}"
            ));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "gateway local slots stayed busy for {busy_timeout_s}s; aborting without interrupting requests"
            ));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Best-effort release of a benchmark task hold (`POST /admin/tasks/{task_id}/release`).
pub async fn release_bench_hold(gateway_url: &str, headers: &[(&str, String)], task_id: &str) {
    let base = gateway_url.trim_end_matches('/');
    let _ = post_json(
        &format!("{base}/admin/tasks/{task_id}/release"),
        headers,
        &json!({}),
        STATUS_TIMEOUT_S,
    )
    .await;
}

#[cfg(test)]
#[path = "speed_safety_tests.rs"]
mod tests;
