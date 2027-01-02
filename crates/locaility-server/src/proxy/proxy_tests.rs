// crates/locaility-server/src/proxy/proxy_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::time::Instant;

use super::*;

#[test]
fn scans_sse_usage_line() {
    let mut rec = UsageRecord::default();
    let started = Instant::now();
    scan_usage_line(b"data: [DONE]\n", &mut rec, started);
    assert_eq!(rec.prompt_tokens, None);
    scan_usage_line(
        b"data: {\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5}}\n",
        &mut rec,
        started,
    );
    assert_eq!(rec.prompt_tokens, Some(3));
    assert_eq!(rec.completion_tokens, Some(5));
}

#[test]
fn records_ttft_on_first_content_chunk_only() {
    let mut rec = UsageRecord::default();
    let started = Instant::now();
    // Role-only and empty deltas must not start the clock.
    scan_usage_line(
        b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n",
        &mut rec,
        started,
    );
    scan_usage_line(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"\"}}]}\n",
        &mut rec,
        started,
    );
    assert_eq!(rec.ttft_ms, None);
    scan_usage_line(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n",
        &mut rec,
        started,
    );
    let first = rec.ttft_ms.expect("ttft set on first content chunk");
    // A later content chunk must not overwrite the first measurement.
    scan_usage_line(
        b"data: {\"choices\":[{\"delta\":{\"content\":\" there\"}}]}\n",
        &mut rec,
        started,
    );
    assert_eq!(rec.ttft_ms, Some(first));
    // Completions-style chunks count too.
    let mut rec2 = UsageRecord::default();
    scan_usage_line(b"data: {\"text\":\"hello\"}\n", &mut rec2, started);
    assert!(rec2.ttft_ms.is_some());
    scan_usage_line(b"data: {\"text\":\"\"}\n", &mut rec2, started);
    let mut rec3 = UsageRecord::default();
    scan_usage_line(b"data: {\"text\":\"\"}\n", &mut rec3, started);
    assert_eq!(rec3.ttft_ms, None);
}

#[test]
fn chunk_has_content_cases() {
    assert!(chunk_has_content(&serde_json::json!({
        "choices": [{"delta": {"content": "x"}}]
    })));
    assert!(chunk_has_content(&serde_json::json!({
        "choices": [{"text": "x"}]
    })));
    assert!(chunk_has_content(&serde_json::json!({
        "choices": [{"delta": {"text": "x"}}]
    })));
    assert!(!chunk_has_content(&serde_json::json!({
        "choices": [{"delta": {"role": "assistant"}}]
    })));
    assert!(!chunk_has_content(&serde_json::json!({
        "choices": [{"delta": {"content": ""}}]
    })));
    assert!(!chunk_has_content(
        &serde_json::json!({"usage": {"prompt_tokens": 1}})
    ));
    assert!(!chunk_has_content(&serde_json::json!({"choices": []})));
}

#[test]
fn task_header_trimmed_and_capped() {
    let mut headers = HeaderMap::new();
    assert_eq!(extract_task(&headers), None);
    headers.insert("X-LOCAILITY-Task", "  my-task  ".parse().unwrap());
    assert_eq!(extract_task(&headers).as_deref(), Some("my-task"));
    headers.insert("X-LOCAILITY-Task", "   ".parse().unwrap());
    assert_eq!(extract_task(&headers), None);
    let long: String = "t".repeat(200);
    headers.insert("X-LOCAILITY-Task", long.parse().unwrap());
    assert_eq!(extract_task(&headers).map(|t| t.len()), Some(128));
}

#[test]
fn target_pin_headers_extracted_even_when_affinity_disabled() {
    let mut headers = HeaderMap::new();
    headers.insert("X-LOCAILITY-Node", "  worker-a  ".parse().unwrap());
    headers.insert("X-LOCAILITY-Slot", "  slot-w1 ".parse().unwrap());
    headers.insert("X-LOCAILITY-Pin-Mode", "STRICT".parse().unwrap());
    let cfg = crate::lb::LoadBalancingConfig {
        prefix_affinity: false,
        ..Default::default()
    };
    let hint = crate::lb::extract_routing_hint(&headers, &serde_json::json!({}), &cfg);
    assert_eq!(hint.target_node.as_deref(), Some("worker-a"));
    assert_eq!(hint.target_slot.as_deref(), Some("slot-w1"));
    assert!(hint.strict_pin);
    let cleared = hint.without_target();
    assert!(!cleared.has_target());
    assert!(!cleared.strict_pin);
}

#[test]
fn sibling_batch_task_holds_match_same_batch_and_reject_others() {
    use crate::scheduler::same_or_sibling_task;
    assert!(same_or_sibling_task("batch-99:sub-1", "batch-99:sub-2"));
    assert!(same_or_sibling_task("batch-99:sub-1", "batch-99:sub-1"));
    assert!(!same_or_sibling_task("batch-99:sub-1", "batch-100:sub-1"));
    assert!(!same_or_sibling_task("batch-99:sub-1", "plain-task"));
    assert!(!same_or_sibling_task(":sub-1", ":sub-2"));
}

#[test]
fn absorbs_buffered_usage() {
    let mut rec = UsageRecord::default();
    absorb_usage(
        br#"{"usage": {"prompt_tokens": 7, "completion_tokens": 1}}"#,
        &mut rec,
    );
    assert_eq!(rec.prompt_tokens, Some(7));
    assert_eq!(rec.completion_tokens, Some(1));
    assert_eq!(rec.cached_prompt_tokens, None);
}

#[test]
fn absorbs_cached_tokens_from_usage_and_timings() {
    // OpenAI-style prompt_tokens_details.cached_tokens.
    let mut rec = UsageRecord::default();
    absorb_usage(
        br#"{"usage": {"prompt_tokens": 100, "completion_tokens": 5,
                       "prompt_tokens_details": {"cached_tokens": 40}}}"#,
        &mut rec,
    );
    assert_eq!(rec.prompt_tokens, Some(100));
    assert_eq!(rec.cached_prompt_tokens, Some(40));
    // Flat usage.cached_tokens.
    let mut rec = UsageRecord::default();
    absorb_usage(
        br#"{"usage": {"prompt_tokens": 10, "cached_tokens": 3}}"#,
        &mut rec,
    );
    assert_eq!(rec.cached_prompt_tokens, Some(3));
    // llama.cpp timings.cache_n, with no usage object at all.
    let mut rec = UsageRecord::default();
    absorb_usage(
        br#"{"timings": {"prompt_n": 100, "cached_n": 0, "cache_n": 60}}"#,
        &mut rec,
    );
    assert_eq!(rec.cached_prompt_tokens, Some(60));
    assert_eq!(rec.prompt_tokens, None);
    // A negative cache_n (llama.cpp "no cache") records as zero cached.
    let mut rec = UsageRecord::default();
    absorb_usage(br#"{"timings": {"cache_n": -1}}"#, &mut rec);
    assert_eq!(rec.cached_prompt_tokens, Some(0));
    // Cached counts above the prompt total clamp down.
    let mut rec = UsageRecord::default();
    absorb_usage(
        br#"{"usage": {"prompt_tokens": 5, "prompt_tokens_details": {"cached_tokens": 99}}}"#,
        &mut rec,
    );
    assert_eq!(rec.cached_prompt_tokens, Some(5));
}

#[test]
fn agent_falls_back_to_user_then_unknown() {
    let headers = HeaderMap::new();
    assert_eq!(
        extract_agent(&headers, &serde_json::json!({"user": "bob"})),
        "bob"
    );
    assert_eq!(extract_agent(&headers, &serde_json::json!({})), "unknown");
}

#[test]
fn backend_url_keeps_authority() {
    assert_eq!(
        backend_url("http://127.0.0.1:9000/v1", "/v1/chat/completions").as_deref(),
        Some("http://127.0.0.1:9000/v1/chat/completions")
    );
}
