// gateway/src/hooks/probe.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Minimal synchronous HTTP/1.0 probes for `locaility hook` events (issue #63).
//!
//! Uses short TCP timeouts so hooks stay sub-millisecond offline and strictly
//! fail open whenever the gateway is stopped or unreachable.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::Value;

use crate::cli_use::gateway_url;
use crate::config::Config;
use crate::runtime;
use crate::selector::SlotSnapshot;

const PROBE_TIMEOUT: Duration = Duration::from_millis(800);

pub(crate) fn probe_live_slots(cfg: &Config) -> (bool, Vec<SlotSnapshot>) {
    let base = gateway_url(cfg);
    let token = std::env::var(&cfg.gateway.admin_token_env)
        .ok()
        .filter(|s| !s.is_empty());
    if let Some(body) = sync_get_json(&base, "/admin/slots", token.as_deref()) {
        if let Some(arr) = body.get("slots").and_then(Value::as_array) {
            let snaps = arr
                .iter()
                .map(|s| {
                    let node = s
                        .get("node")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                        .unwrap_or("local")
                        .to_string();
                    SlotSnapshot {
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
                        in_flight: s.get("in_flight").and_then(Value::as_u64).unwrap_or(0) as usize,
                        max_concurrency: s
                            .get("max_concurrency")
                            .and_then(Value::as_u64)
                            .unwrap_or(1)
                            .max(1) as usize,
                        node_healthy: true,
                        node_tags: crate::sched_nodes::node_tags(cfg, &node).to_vec(),
                        node,
                    }
                })
                .collect();
            return (true, snaps);
        }
    }
    // Fail open: synthesize offline slot list from config.
    let snaps = runtime::slots_or_default(cfg)
        .into_iter()
        .map(|s| {
            let node = s
                .node
                .as_deref()
                .filter(|v| !v.is_empty())
                .unwrap_or("local")
                .to_string();
            let node_tags = crate::sched_nodes::node_tags(cfg, &node).to_vec();
            SlotSnapshot {
                name: s.name,
                memory_gib: s.memory_gib,
                model: None,
                ready: false,
                device: s.device.unwrap_or_else(|| "gpu".to_string()),
                node,
                in_flight: 0,
                max_concurrency: s.max_concurrency.max(1),
                node_healthy: true,
                node_tags,
            }
        })
        .collect();
    (false, snaps)
}

/// Minimal synchronous HTTP/1.0 GET returning parsed JSON body on 2xx, or None
/// on any network/timeout/auth failure (keeps hook latency < 1 ms offline).
pub(crate) fn sync_get_json(base_url: &str, path: &str, bearer: Option<&str>) -> Option<Value> {
    let rest = base_url.strip_prefix("http://")?;
    let host_port = rest.split('/').next()?;
    let addr = host_port.to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).ok()?;
    stream.set_read_timeout(Some(PROBE_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(PROBE_TIMEOUT)).ok()?;
    let auth_hdr = bearer
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let req =
        format!("GET {path} HTTP/1.0\r\nHost: {host_port}\r\n{auth_hdr}Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).ok()?;
    let text = std::str::from_utf8(&buf).ok()?;
    let (head, body) = text.split_once("\r\n\r\n")?;
    let status = head
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    serde_json::from_str::<Value>(body.trim()).ok()
}
