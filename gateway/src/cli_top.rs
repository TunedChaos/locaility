// gateway/src/cli_top.rs
//! `llm-use top [--once] [--interval N]`: a terminal live view of the gateway.
//! Polls the same four endpoints the dashboard uses and prints a compact
//! summary of health, slots, queue, and usage ROI.

use std::time::Duration;

use serde_json::Value;

use crate::cli_use::{admin_headers, gateway_url};
use crate::config::Config;
use crate::http_client;

const USAGE: &str = "llm-use top [--once] [--interval N]: live gateway view.

  --once          print one snapshot and exit
  --interval N    seconds between refreshes (default 2, minimum 1)";

/// One poll of the four gateway endpoints. Each field is None when the
/// endpoint was unreachable or returned a non-2xx status.
#[derive(Debug, Default)]
pub struct Snapshot {
    pub health: Option<Value>,
    pub slots: Option<Value>,
    pub queue: Option<Value>,
    pub usage: Option<Value>,
}

pub async fn cmd_top(argv: &[String], cfg: &Config) -> i32 {
    if argv
        .iter()
        .any(|a| a == "-h" || a == "--help" || a == "help")
    {
        println!("{USAGE}");
        return 0;
    }
    let mut once = false;
    let mut interval_s: u64 = 2;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--once" => once = true,
            "--interval" if i + 1 < argv.len() => {
                match argv[i + 1].parse::<u64>() {
                    Ok(n) if n >= 1 => interval_s = n,
                    _ => {
                        eprintln!("llm-use top: --interval must be an integer >= 1");
                        return 2;
                    }
                }
                i += 1;
            }
            other => {
                eprintln!("llm-use top: unknown option {other}\n{USAGE}");
                return 2;
            }
        }
        i += 1;
    }

    let base = gateway_url(cfg);
    let headers = admin_headers(cfg);
    if once {
        let snap = poll(&base, &headers).await;
        print!("{}", render_top(&snap));
        return i32::from(snap.health.is_none());
    }
    loop {
        let snap = poll(&base, &headers).await;
        // Clear the screen and home the cursor for a stable redraw.
        print!("\u{1b}[2J\u{1b}[H{}", render_top(&snap));
        tokio::time::sleep(Duration::from_secs(interval_s)).await;
    }
}

async fn poll(base: &str, headers: &[(&str, String)]) -> Snapshot {
    Snapshot {
        health: fetch(base, headers, "/health").await,
        slots: fetch(base, headers, "/admin/slots").await,
        queue: fetch(base, headers, "/admin/queue").await,
        usage: fetch(base, headers, "/admin/usage").await,
    }
}

async fn fetch(base: &str, headers: &[(&str, String)], path: &str) -> Option<Value> {
    let url = format!("{base}{path}");
    match http_client::get_json(&url, headers, 3.0).await {
        Ok((200..=299, v)) => Some(v),
        _ => None,
    }
}

/// Render one snapshot as a plain-text block. Pure so tests can drive it
/// without a gateway.
pub fn render_top(snap: &Snapshot) -> String {
    let mut out = String::new();
    match snap.health.as_ref() {
        Some(h) => {
            let version = h.get("version").and_then(Value::as_str).unwrap_or("?");
            let queued = h.get("queued").and_then(Value::as_i64).unwrap_or(0);
            out.push_str(&format!(
                "locaility gateway up (v{version}), {} queued\n\n",
                queued
            ));
        }
        None => out.push_str("locaility gateway DOWN (no response from /health)\n\n"),
    }
    render_slots(&mut out, snap.slots.as_ref());
    render_queue(&mut out, snap.queue.as_ref());
    render_usage(&mut out, snap.usage.as_ref());
    out
}

fn render_slots(out: &mut String, slots: Option<&Value>) {
    out.push_str("SLOTS\n");
    let Some(arr) = slots.and_then(|v| v.get("slots")).and_then(Value::as_array) else {
        out.push_str("  (unreachable)\n\n");
        return;
    };
    if arr.is_empty() {
        out.push_str("  (no slots configured)\n\n");
        return;
    }
    out.push_str(&format!(
        "  {:<12} {:<28} {:<10} {:>9} {:>9}\n",
        "slot", "model", "state", "in-flight", "idle"
    ));
    for s in arr {
        let name = s.get("name").and_then(Value::as_str).unwrap_or("?");
        let model = s.get("model").and_then(Value::as_str).unwrap_or("-");
        let state = s.get("state").and_then(Value::as_str).unwrap_or("?");
        let in_flight = s.get("in_flight").and_then(Value::as_i64).unwrap_or(0);
        let idle = s.get("idle_for_s").and_then(Value::as_i64).unwrap_or(0);
        let mut extra = String::new();
        let mode_tag = crate::mode_display::format_cli_mode_tag(
            s.get("execution_mode")
                .and_then(Value::as_str)
                .or_else(|| s.get("device").and_then(Value::as_str)),
            s.get("runtime").and_then(Value::as_str),
        );
        if !mode_tag.is_empty() {
            extra.push_str(&format!("  {mode_tag}"));
        }
        if let Some(tps) = s.get("ewma_tok_s").and_then(Value::as_f64) {
            extra.push_str(&format!("  {tps:.1} tok/s"));
        }
        if let Some(wait) = s.get("est_wait_ms").and_then(Value::as_u64) {
            if wait > 0 {
                extra.push_str(&format!("  wait {wait}ms"));
            }
        }
        out.push_str(&format!(
            "  {name:<12} {model:<28} {state:<10} {in_flight:>9} {idle:>8}s{extra}\n"
        ));
    }
    out.push('\n');
}

fn render_queue(out: &mut String, queue: Option<&Value>) {
    out.push_str("QUEUE\n");
    let Some(models) = queue
        .and_then(|v| v.get("models"))
        .and_then(Value::as_object)
    else {
        out.push_str("  (unreachable)\n\n");
        return;
    };
    let mut busy = 0;
    for (model, m) in models {
        let waiting = m.get("waiting").and_then(Value::as_i64).unwrap_or(0);
        let in_flight = m.get("in_flight").and_then(Value::as_i64).unwrap_or(0);
        let oldest = m.get("oldest_wait_ms").and_then(Value::as_i64).unwrap_or(0);
        if waiting > 0 || in_flight > 0 {
            busy += 1;
            let first_mode = m
                .get("execution_modes")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .or_else(|| {
                    m.get("eligible_modes")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(Value::as_str)
                });
            let mtag = crate::mode_display::format_cli_mode_tag(
                first_mode,
                m.get("runtime").and_then(Value::as_str),
            );
            let suffix = if mtag.is_empty() {
                String::new()
            } else {
                format!(" {mtag}")
            };
            out.push_str(&format!(
                "  {model:<28} waiting {waiting:<5} in-flight {in_flight:<5} oldest {oldest}ms{suffix}\n"
            ));
        }
    }
    if busy == 0 {
        out.push_str("  (queue empty)\n");
    }
    if let Some(lb) = queue
        .and_then(|v| v.get("load_balancing"))
        .and_then(Value::as_object)
    {
        let mode = lb.get("mode").and_then(Value::as_str).unwrap_or("adaptive");
        let hits = lb.get("affinity_hits").and_then(Value::as_u64).unwrap_or(0);
        let misses = lb
            .get("affinity_misses")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let spills = lb
            .get("affinity_spills")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let overflows = lb
            .get("pool_overflows")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let skips = lb
            .get("scale_out_skips")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mut lb_extra = String::new();
        if let Some(urg) = lb.get("default_urgency").and_then(Value::as_str) {
            lb_extra.push_str(&format!(", urgency={urg}"));
        }
        if let Some(prof) = lb.get("cost_profile").and_then(Value::as_str) {
            lb_extra.push_str(&format!(", profile={prof}"));
        }
        out.push_str(&format!(
            "  lb: mode={mode}, affinity={hits}/{}, spills={spills}, overflows={overflows}, scale_out_skips={skips}{lb_extra}\n",
            hits + misses + spills
        ));
    }
    if let Some(pools) = queue
        .and_then(|v| v.get("pools"))
        .and_then(Value::as_object)
    {
        for (pname, pv) in pools {
            let strat = pv
                .get("strategy")
                .and_then(Value::as_str)
                .unwrap_or("quality_first");
            let members: Vec<String> = pv
                .get("members")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| {
                            let mn = m.get("model")?.as_str()?;
                            let mtag = crate::mode_display::format_cli_mode_tag(
                                m.get("execution_mode").and_then(Value::as_str),
                                m.get("runtime").and_then(Value::as_str),
                            );
                            let tag_part = if mtag.is_empty() {
                                String::new()
                            } else {
                                format!(" {mtag}")
                            };
                            let w = m
                                .get("est_wait_ms")
                                .and_then(Value::as_u64)
                                .filter(|&v| v > 0)
                                .map(|v| format!(" {v}ms"))
                                .unwrap_or_default();
                            Some(format!("{mn}{tag_part}{w}"))
                        })
                        .collect()
                })
                .unwrap_or_default();
            out.push_str(&format!(
                "  pool {pname} ({strat}): {}\n",
                members.join(", ")
            ));
        }
    }
    if let Some(holds) = queue.and_then(|v| v.get("holds")).and_then(Value::as_array) {
        for h in holds {
            let task = h.get("task").and_then(Value::as_str).unwrap_or("?");
            let slot = h.get("slot").and_then(Value::as_str).unwrap_or("-");
            let node = h.get("node").and_then(Value::as_str).unwrap_or("local");
            let model = h.get("model").and_then(Value::as_str).unwrap_or("-");
            let rounds = h.get("rounds").and_then(Value::as_u64).unwrap_or(0);
            let age = h.get("age_s").and_then(Value::as_u64).unwrap_or(0);
            let mtag = crate::mode_display::format_cli_mode_tag(
                h.get("execution_mode").and_then(Value::as_str),
                h.get("runtime").and_then(Value::as_str),
            );
            let tag_part = if mtag.is_empty() {
                String::new()
            } else {
                format!(" {mtag}")
            };
            out.push_str(&format!(
                "  hold {task} on {slot}@{node} model={model}{tag_part} rounds={rounds} age={age}s\n"
            ));
        }
    }
    out.push('\n');
}

fn render_usage(out: &mut String, usage: Option<&Value>) {
    out.push_str("USAGE\n");
    let Some(u) = usage else {
        out.push_str("  (unreachable)\n");
        return;
    };
    let local = u.get("local_requests").and_then(Value::as_i64).unwrap_or(0);
    let skipped = u.get("skipped").and_then(Value::as_i64).unwrap_or(0);
    let ratio = u.get("local_ratio").and_then(Value::as_f64).unwrap_or(0.0);
    let tok_s = u.get("avg_tok_s").and_then(Value::as_f64).unwrap_or(0.0);
    let warm = u.get("warm_hit_pct").and_then(Value::as_f64).unwrap_or(0.0);
    let saved = u
        .get("est_cloud_saved_usd")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    out.push_str(&format!(
        "  local {local}, skipped {skipped}, local share {:.1}%\n",
        ratio * 100.0
    ));
    out.push_str(&format!(
        "  avg {tok_s:.1} tok/s, warm-hit {warm:.0}%, est. cloud saved ${saved:.4}\n"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn renders_gateway_down_without_endpoints() {
        let snap = Snapshot::default();
        let text = render_top(&snap);
        assert!(text.contains("gateway DOWN"));
        assert!(text.contains("(unreachable)"));
    }

    #[test]
    fn renders_full_snapshot() {
        let snap = Snapshot {
            health: Some(json!({"status": "ok", "version": "0.2.8", "queued": 2})),
            slots: Some(json!({"slots": [
                {"name": "large", "model": "qwen4", "state": "ready", "in_flight": 1, "idle_for_s": 12},
                {"name": "small", "model": null, "state": "empty", "in_flight": 0, "idle_for_s": 0}
            ]})),
            queue: Some(json!({"models": {
                "qwen4": {"waiting": 2, "in_flight": 1, "oldest_wait_ms": 350},
                "qwen": {"waiting": 0, "in_flight": 0, "oldest_wait_ms": 0}
            }})),
            usage: Some(json!({
                "local_requests": 42, "skipped": 3, "local_ratio": 0.933,
                "avg_tok_s": 38.25, "warm_hit_pct": 81.0, "est_cloud_saved_usd": 0.1234
            })),
        };
        let text = render_top(&snap);
        assert!(text.contains("gateway up (v0.2.8), 2 queued"));
        assert!(text.contains("large"));
        assert!(text.contains("qwen4"));
        assert!(text.contains("ready"));
        assert!(text.contains("waiting 2"));
        assert!(
            !text.contains("qwen  "),
            "idle models should not list in queue"
        );
        assert!(text.contains("local 42, skipped 3, local share 93.3%"));
        assert!(text.contains("avg 38.2 tok/s, warm-hit 81%, est. cloud saved $0.1234"));
    }

    #[test]
    fn renders_empty_queue_and_no_slots() {
        let snap = Snapshot {
            health: Some(json!({"status": "ok", "version": "0.2.8", "queued": 0})),
            slots: Some(json!({"slots": []})),
            queue: Some(json!({"models": {}})),
            usage: None,
        };
        let text = render_top(&snap);
        assert!(text.contains("no slots configured"));
        assert!(text.contains("queue empty"));
        assert!(text.contains("(unreachable)"));
    }

    #[test]
    fn renders_lb_telemetry_and_pools() {
        let snap = Snapshot {
            health: Some(json!({"status": "ok", "version": "0.9.4", "queued": 0})),
            slots: Some(json!({"slots": [
                {"name": "gpu0", "model": "qwen4", "state": "ready", "in_flight": 1, "idle_for_s": 0, "ewma_tok_s": 118.4, "est_wait_ms": 240}
            ]})),
            queue: Some(json!({
                "models": {},
                "load_balancing": {
                    "mode": "adaptive",
                    "affinity_hits": 7,
                    "affinity_misses": 2,
                    "affinity_spills": 1,
                    "pool_overflows": 2,
                    "scale_out_skips": 3
                },
                "pools": {
                    "pool:code": {
                        "strategy": "quality_first",
                        "members": [
                            {"model": "qwen4", "ready": true, "healthy": true, "est_wait_ms": 240},
                            {"model": "qwen-small", "ready": true, "healthy": true, "est_wait_ms": 40}
                        ]
                    }
                }
            })),
            usage: None,
        };
        let text = render_top(&snap);
        assert!(text.contains("118.4 tok/s"));
        assert!(text.contains("wait 240ms"));
        assert!(text.contains(
            "lb: mode=adaptive, affinity=7/10, spills=1, overflows=2, scale_out_skips=3"
        ));
        assert!(text.contains("pool pool:code (quality_first): qwen4 240ms, qwen-small 40ms"));
    }

    #[test]
    fn renders_mode_engine_urgency_and_holds() {
        let snap = Snapshot {
            health: Some(json!({"status": "ok", "version": "0.17.1", "queued": 1})),
            slots: Some(json!({"slots": [
                {
                    "name": "gpu0",
                    "model": "qwen-moe",
                    "state": "ready",
                    "execution_mode": "hybrid",
                    "runtime": "ktransformers",
                    "in_flight": 1,
                    "idle_for_s": 0
                }
            ]})),
            queue: Some(json!({
                "models": {
                    "qwen-moe": {
                        "waiting": 1,
                        "in_flight": 1,
                        "oldest_wait_ms": 180,
                        "execution_modes": ["hybrid"],
                        "runtime": "ktransformers"
                    }
                },
                "holds": [
                    {
                        "task": "task-42",
                        "slot": "gpu0",
                        "node": "local",
                        "model": "qwen-moe",
                        "execution_mode": "hybrid",
                        "runtime": "ktransformers",
                        "rounds": 2,
                        "age_s": 14
                    }
                ],
                "load_balancing": {
                    "mode": "adaptive",
                    "default_urgency": "background",
                    "cost_profile": "fastest",
                    "affinity_hits": 1,
                    "affinity_misses": 0,
                    "affinity_spills": 0,
                    "pool_overflows": 0,
                    "scale_out_skips": 0
                },
                "pools": {
                    "pool:code": {
                        "strategy": "quality_first",
                        "members": [
                            {
                                "model": "qwen-moe",
                                "ready": true,
                                "healthy": true,
                                "execution_mode": "hybrid",
                                "runtime": "ktransformers",
                                "est_wait_ms": 120
                            }
                        ]
                    }
                }
            })),
            usage: None,
        };
        let text = render_top(&snap);
        assert!(
            text.contains("[hybrid/ktransformers]"),
            "missing slot/queue mode tag: {text}"
        );
        assert!(
            text.contains("urgency=background"),
            "missing lb urgency: {text}"
        );
        assert!(
            text.contains("profile=fastest"),
            "missing lb cost_profile: {text}"
        );
        assert!(
            text.contains("hold task-42"),
            "missing task hold line: {text}"
        );
    }
}
