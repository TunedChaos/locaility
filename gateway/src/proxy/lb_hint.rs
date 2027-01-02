// gateway/src/proxy/lb_hint.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Privacy-safe KV-prefix routing hints and AppState feedback/header helpers
//! for `crate::lb` (issue #78). Raw prompt text is hashed into a 64-bit integer
//! and dropped immediately before returning a `RoutingHint`.

use axum::http::{HeaderMap, HeaderValue};
use serde_json::Value;

use crate::state::AppState;
use crate::usage::UsageRecord;

use super::{fallback_load_ms, CompletionSample, LoadBalancer, LoadBalancingConfig};

/// Minimum prefix token estimate when an explicit X-LOCAILITY-Session header is set.
pub(super) const SESSION_MIN_PREFIX_TOKENS: u32 = 256;

/// Privacy-safe routing hint derived from a request before dispatch.
/// Stores only a 64-bit hash, token estimate, and optional node/slot target pin;
/// never retains raw prompt text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoutingHint {
    pub prefix_hash: Option<u64>,
    pub prefix_tokens_est: u32,
    pub target_node: Option<String>,
    pub target_slot: Option<String>,
    pub strict_pin: bool,
    pub calling_agent: Option<String>,
}

impl RoutingHint {
    pub fn has_target(&self) -> bool {
        self.target_node.is_some() || self.target_slot.is_some()
    }

    /// Return a copy with node/slot target pinning cleared for non-strict failover retries.
    pub fn without_target(&self) -> Self {
        Self {
            prefix_hash: self.prefix_hash,
            prefix_tokens_est: self.prefix_tokens_est,
            target_node: None,
            target_slot: None,
            strict_pin: false,
            calling_agent: self.calling_agent.clone(),
        }
    }
}

fn clean_header_token(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(name)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    Some(raw.chars().take(128).collect())
}

/// Extract optional request-level `X-LOCAILITY-Node`, `X-LOCAILITY-Slot`, and
/// `X-LOCAILITY-Pin-Mode` (`strict` vs `preferred`, default `preferred`).
pub fn extract_target_pin(headers: &HeaderMap) -> (Option<String>, Option<String>, bool) {
    let target_node = clean_header_token(headers, "X-LOCAILITY-Node");
    let target_slot = clean_header_token(headers, "X-LOCAILITY-Slot");
    let strict_pin = clean_header_token(headers, "X-LOCAILITY-Pin-Mode")
        .is_some_and(|m| m.eq_ignore_ascii_case("strict"));
    (target_node, target_slot, strict_pin)
}

/// 64-bit FNV-1a hash over raw bytes.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

fn content_to_text(content: &Value) -> Option<String> {
    match content {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Array(blocks) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(""))
            }
        }
        _ => None,
    }
}

fn push_normalized(buf: &mut String, text: &str, max_bytes: usize) {
    let mut prev_ws = buf.is_empty() || buf.ends_with('\n');
    for ch in text.chars() {
        if buf.len() >= max_bytes {
            break;
        }
        if ch.is_whitespace() {
            if !prev_ws {
                if buf.len() + 1 > max_bytes {
                    break;
                }
                buf.push(' ');
                prev_ws = true;
            }
        } else {
            let need = ch.len_utf8();
            if buf.len() + need > max_bytes {
                break;
            }
            buf.push(ch);
            prev_ws = false;
        }
    }
}

/// Extract a bounded normalized prefix (system prompt, sorted tool names,
/// initial user message) into a temporary string, hash it to `u64`, and drop
/// the temporary string immediately.
pub fn extract_routing_hint(
    headers: &HeaderMap,
    body_json: &Value,
    cfg: &LoadBalancingConfig,
) -> RoutingHint {
    let (target_node, target_slot, strict_pin) = extract_target_pin(headers);
    let calling_agent = clean_header_token(headers, "X-LOCAILITY-Agent");
    if !cfg.prefix_affinity || cfg.prefix_bytes == 0 {
        return RoutingHint {
            target_node,
            target_slot,
            strict_pin,
            calling_agent,
            ..RoutingHint::default()
        };
    }
    let cap = cfg.prefix_bytes;
    let mut prefix = String::with_capacity(cap.min(2048));

    if let Some(sys) = body_json.get("system").and_then(content_to_text) {
        push_normalized(&mut prefix, &sys, cap);
    }
    if let Some(msgs) = body_json.get("messages").and_then(Value::as_array) {
        for msg in msgs {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
            if role == "system" || role == "developer" {
                if let Some(txt) = msg.get("content").and_then(content_to_text) {
                    if !prefix.is_empty() && prefix.len() < cap {
                        prefix.push('\n');
                    }
                    push_normalized(&mut prefix, &txt, cap);
                }
            }
        }
    }
    if let Some(tools) = body_json.get("tools").and_then(Value::as_array) {
        let mut names: Vec<&str> = tools
            .iter()
            .filter_map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .or_else(|| t.get("name").and_then(Value::as_str))
            })
            .filter(|n| !n.is_empty())
            .collect();
        names.sort_unstable();
        names.dedup();
        if !names.is_empty() && prefix.len() < cap {
            if !prefix.is_empty() {
                prefix.push('\n');
            }
            push_normalized(&mut prefix, "tools:", cap);
            push_normalized(&mut prefix, &names.join(","), cap);
        }
    }
    // Only include the first user message when system prompt + tools are absent
    // or tiny (< 64 bytes); otherwise system+tools alone is stable across both
    // multi-turn continuations and sibling single-turn agent calls.
    if prefix.len() < 64 && prefix.len() < cap {
        let first_user = body_json
            .get("messages")
            .and_then(Value::as_array)
            .and_then(|msgs| {
                msgs.iter()
                    .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
                    .and_then(|m| m.get("content"))
                    .and_then(content_to_text)
            })
            .or_else(|| {
                body_json
                    .get("prompt")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        if let Some(user_text) = first_user {
            if !prefix.is_empty() {
                prefix.push('\n');
            }
            push_normalized(&mut prefix, &user_text, cap);
        }
    }

    let prompt_bytes = prefix.trim().len();
    let prompt_tokens = (prompt_bytes / 4) as u32;

    // Explicit X-LOCAILITY-Session header takes precedence as the affinity key.
    if let Some(sess) = headers
        .get("X-LOCAILITY-Session")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut tagged = Vec::with_capacity(8 + sess.len());
        tagged.extend_from_slice(b"session\0");
        tagged.extend_from_slice(sess.as_bytes());
        let hash = fnv1a_64(&tagged);
        drop(tagged);
        drop(prefix);
        return RoutingHint {
            prefix_hash: Some(hash),
            prefix_tokens_est: prompt_tokens.max(SESSION_MIN_PREFIX_TOKENS),
            target_node,
            target_slot,
            strict_pin,
            calling_agent,
        };
    }

    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return RoutingHint {
            target_node,
            target_slot,
            strict_pin,
            calling_agent,
            ..RoutingHint::default()
        };
    }
    let hash = fnv1a_64(trimmed.as_bytes());
    drop(prefix);
    RoutingHint {
        prefix_hash: Some(hash),
        prefix_tokens_est: prompt_tokens.max(1),
        target_node,
        target_slot,
        strict_pin,
        calling_agent,
    }
}

/// Bootstrap cold EWMA entries from SQLite usage history on startup or reload.
pub(crate) fn seed_from_usage_db(state: &AppState) {
    let slots = state.scheduler.slot_snapshots();
    if slots.is_empty() {
        return;
    }
    let observed = match state.usage.conn.lock() {
        Ok(conn) => crate::strategy_history::load_observed_throughput(&conn, &slots),
        Err(_) => return,
    };
    if observed.is_empty() {
        return;
    }
    let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
    for row in &observed {
        let load_est = fallback_load_ms(cfg.model_mem(&row.model));
        for slot in &slots {
            if slot.norm_node() == row.node && slot.device.eq_ignore_ascii_case(&row.device) {
                state.lb.seed_perf(
                    &slot.name,
                    &row.model,
                    row.tok_per_s,
                    row.ttft_ms,
                    row.samples,
                    load_est,
                );
            }
        }
    }
}

/// Record one finished request's usage metrics into `LoadBalancer`.
pub(crate) fn record_usage_feedback(
    lb: &LoadBalancer,
    slot: &str,
    model: &str,
    record: &UsageRecord,
    failed: bool,
) {
    let ok = !failed && record.status.is_none_or(|s| s < 500);
    let completion_tokens = record.completion_tokens.unwrap_or(0).max(0) as u64;
    let raw_latency = record.latency_ms.unwrap_or(0).max(0) as u64;
    let latency_ms = if ok && completion_tokens > 0 && raw_latency == 0 {
        1
    } else {
        raw_latency
    };
    let sample = CompletionSample {
        completion_tokens,
        latency_ms,
        ttft_ms: record.ttft_ms.filter(|t| *t >= 0).map(|t| t as u64),
        prompt_tokens: record.prompt_tokens.filter(|p| *p > 0).map(|p| p as u64),
        cached_prompt_tokens: record
            .cached_prompt_tokens
            .filter(|c| *c >= 0)
            .map(|c| c as u64),
        ok,
    };
    lb.record_completion(slot, model, &sample);
}

/// Stamp additive LB/pool headers onto a proxied response (`X-LOCAILITY-Route`,
/// optional `X-LOCAILITY-Pool`, optional `X-LOCAILITY-Resolved-Model`).
pub(crate) fn stamp_lb_headers(
    resp_headers: &mut HeaderMap,
    route: &str,
    pool: Option<&str>,
    resolved_model: Option<&str>,
) {
    if !route.is_empty() {
        let _ = resp_headers.insert(
            "X-LOCAILITY-Route",
            HeaderValue::from_str(route).unwrap_or_else(|_| HeaderValue::from_static("")),
        );
    }
    if let Some(pool_name) = pool {
        let _ = resp_headers.insert(
            "X-LOCAILITY-Pool",
            HeaderValue::from_str(pool_name).unwrap_or_else(|_| HeaderValue::from_static("")),
        );
    }
    if let Some(concrete) = resolved_model {
        let _ = resp_headers.insert(
            "X-LOCAILITY-Resolved-Model",
            HeaderValue::from_str(concrete).unwrap_or_else(|_| HeaderValue::from_static("")),
        );
    }
}
