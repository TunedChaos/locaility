// crates/locaility-server/src/proxy/loop_guard_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `crate::loop_guard`: periodic reasoning loops, inline `<think>`
//! chunk boundary splitting, 85% reasoning-starvation cap, bypass headers, and
//! false-positive resistance on tables, JSON arrays, hex dumps, and Rust code.

use axum::http::{HeaderMap, HeaderValue};
use serde_json::json;

use super::{
    find_periodic_tail_repeat, loop_guard_bypassed, openai_loop_error_sse, split_inline_think,
    LoopGuardConfig, LoopTripKind, StreamLoopWatchdog,
};

fn sse_reasoning_chunk(text: &str) -> Vec<u8> {
    let payload = json!({
        "choices": [{
            "index": 0,
            "delta": { "reasoning_content": text }
        }]
    });
    format!("data: {payload}\n").into_bytes()
}

fn sse_content_chunk(text: &str) -> Vec<u8> {
    let payload = json!({
        "choices": [{
            "index": 0,
            "delta": { "content": text }
        }]
    });
    format!("data: {payload}\n").into_bytes()
}

#[test]
fn periodic_tail_repeat_catches_phrase_loops_and_ignores_low_diversity_borders() {
    let phrase = "Wait, let me re-verify the dimensions carefully. ";
    let repeated = phrase.repeat(4);
    assert_eq!(
        find_periodic_tail_repeat(&repeated, 24, 512, 4, 3),
        Some(phrase.len())
    );

    // Pure Markdown table border repetition has 0 alphanumeric words and must not trip.
    let table_sep = "| --- | --- | --- | --- | ".repeat(8);
    assert_eq!(find_periodic_tail_repeat(&table_sep, 20, 512, 4, 3), None);
}

#[test]
fn split_inline_think_handles_fragmented_tags_across_chunks() {
    let mut in_think = false;
    let mut pending = String::new();

    let (r1, c1) = split_inline_think("<thi", &mut in_think, &mut pending);
    assert_eq!((r1.as_str(), c1.as_str()), ("", ""));
    assert!(!in_think);

    let (r2, c2) = split_inline_think("nk>step one ", &mut in_think, &mut pending);
    assert!(in_think);
    assert_eq!(r2, "step one ");
    assert_eq!(c2, "");

    let (r3, c3) = split_inline_think("step two</th", &mut in_think, &mut pending);
    assert!(in_think);
    assert_eq!(r3, "step two");
    assert_eq!(c3, "");

    let (r4, c4) = split_inline_think("ink>final answer", &mut in_think, &mut pending);
    assert!(!in_think);
    assert_eq!(r4, "");
    assert_eq!(c4, "final answer");
}

#[test]
fn watchdog_aborts_qwen3_reasoning_content_repetition_loop_early() {
    let mut wd = StreamLoopWatchdog::new(
        LoopGuardConfig::default(),
        &HeaderMap::new(),
        Some(4096),
        true,
    );

    let loop_sentence = "Wait, let me double check whether the flange offset is 12mm or 14mm.\n";
    let mut tripped = None;
    for i in 0..40 {
        for word in loop_sentence.split_inclusive(' ') {
            if let Some(t) = wd.inspect_sse_line(&sse_reasoning_chunk(word), None) {
                tripped = Some((i, t));
                break;
            }
        }
        if tripped.is_some() {
            break;
        }
    }

    let (iter_idx, trip) = tripped.expect("expected reasoning loop to trip watchdog");
    assert_eq!(trip.kind, LoopTripKind::RepetitionLoop);
    assert!(
        iter_idx < 15,
        "expected early abort well before max_tokens, tripped at iter {iter_idx}"
    );
    assert!(trip.total_tokens() < 400);

    let sse = String::from_utf8(openai_loop_error_sse(&trip).to_vec()).unwrap();
    assert!(sse.contains("\"code\":\"loop_aborted\""));
    assert!(sse.contains("\"reason\":\"repetition_loop\""));
}

#[test]
fn watchdog_aborts_inline_think_tag_loops_in_delta_content() {
    let mut wd = StreamLoopWatchdog::new(
        LoopGuardConfig::default(),
        &HeaderMap::new(),
        Some(4096),
        true,
    );

    assert!(wd
        .inspect_sse_line(&sse_content_chunk("<think>Starting analysis.\n"), None)
        .is_none());

    let sentence = "Perhaps we should check the constraint solver matrix again before answering. ";
    let mut tripped = None;
    for _ in 0..30 {
        for tok in sentence.split_inclusive(' ') {
            if let Some(t) = wd.inspect_sse_line(&sse_content_chunk(tok), None) {
                tripped = Some(t);
                break;
            }
        }
        if tripped.is_some() {
            break;
        }
    }
    let trip = tripped.expect("inline <think> repetition must trip");
    assert_eq!(trip.kind, LoopTripKind::RepetitionLoop);
    assert_eq!(trip.content_tokens, 0);
    assert!(trip.reasoning_tokens >= 128);
}

#[test]
fn watchdog_enforces_reasoning_starvation_cap_only_when_no_answer_started() {
    let mut wd = StreamLoopWatchdog::new(
        LoopGuardConfig::default(),
        &HeaderMap::new(),
        Some(2000),
        true,
    );

    // Non-repeating reasoning lines: should trip at ceil(2000 * 0.85) = 1700 tokens.
    let mut tripped = None;
    for i in 0..2000u64 {
        let unique_tok = format!("step_{i} ");
        if let Some(t) =
            wd.inspect_sse_line(&sse_reasoning_chunk(&unique_tok), Some((i + 1) as i64))
        {
            tripped = Some(t);
            break;
        }
    }
    let trip = tripped.expect("expected reasoning starvation trip at 85% budget");
    assert_eq!(trip.kind, LoopTripKind::ReasoningStarvation);
    assert_eq!(trip.reasoning_tokens, 1700);
    assert_eq!(trip.content_tokens, 0);

    // Once answer content has started, crossing 85% must NOT trip reasoning starvation.
    let mut wd_ans = StreamLoopWatchdog::new(
        LoopGuardConfig::default(),
        &HeaderMap::new(),
        Some(2000),
        true,
    );
    for i in 0..1000u64 {
        assert!(wd_ans
            .inspect_sse_line(&sse_reasoning_chunk(&format!("r_{i} ")), None)
            .is_none());
    }
    assert!(wd_ans
        .inspect_sse_line(&sse_content_chunk("Answer: "), None)
        .is_none());
    for i in 0..950u64 {
        assert!(wd_ans
            .inspect_sse_line(&sse_content_chunk(&format!("val_{i} ")), None)
            .is_none());
    }

    // Small max_tokens (< 1024) must skip starvation checks to protect short probes.
    let mut wd_small = StreamLoopWatchdog::new(
        LoopGuardConfig::default(),
        &HeaderMap::new(),
        Some(512),
        true,
    );
    for i in 0..500u64 {
        assert!(wd_small
            .inspect_sse_line(
                &sse_reasoning_chunk(&format!("s_{i} ")),
                Some((i + 1) as i64)
            )
            .is_none());
    }
}

#[test]
fn legitimate_markdown_tables_json_arrays_and_rust_match_arms_do_not_false_positive() {
    let mut wd = StreamLoopWatchdog::new(
        LoopGuardConfig::default(),
        &HeaderMap::new(),
        Some(8192),
        false,
    );

    // 1. 80-row Markdown table with repeated structure and separators.
    let _ = wd.inspect_sse_line(
        &sse_content_chunk("| ID | Module | Status | Latency (ms) |\n| --- | --- | --- | --- |\n"),
        None,
    );
    for row in 1..=80 {
        let line = format!(
            "| {row} | gateway::proxy_stream | healthy | {} |\n",
            10 + row
        );
        assert!(
            wd.inspect_sse_line(&sse_content_chunk(&line), None)
                .is_none(),
            "false positive on markdown table row {row}"
        );
    }

    // 2. 60-element JSON array with identical closing brace lines.
    for idx in 1..=60 {
        let item = format!(
            "  {{\n    \"id\": \"item-{idx}\",\n    \"kind\": \"benchmark_case\",\n    \"passed\": true\n  }},\n"
        );
        assert!(
            wd.inspect_sse_line(&sse_content_chunk(&item), None)
                .is_none(),
            "false positive on JSON array item {idx}"
        );
    }

    // 3. 50-arm Rust match block.
    for code in 100..150 {
        let arm = format!("        StatusCode::CODE_{code} => Ok(Outcome::Handled({code})),\n");
        assert!(
            wd.inspect_sse_line(&sse_content_chunk(&arm), None)
                .is_none(),
            "false positive on Rust match arm {code}"
        );
    }
}

#[test]
fn header_bypass_disables_watchdog_for_request() {
    let mut headers = HeaderMap::new();
    headers.insert("X-LOCAILITY-Loop-Guard", HeaderValue::from_static("off"));
    assert!(loop_guard_bypassed(&headers));

    let mut wd = StreamLoopWatchdog::new(LoopGuardConfig::default(), &headers, Some(2048), true);
    let phrase = "Repeating this exact diagnostic sentence intentionally for stress testing. ";
    for _ in 0..30 {
        assert!(wd
            .inspect_sse_line(&sse_reasoning_chunk(phrase), None)
            .is_none());
    }
}

#[test]
fn watchdog_aborts_repeated_tool_call_json_arguments_and_detects_post_ttft_stall() {
    let mut cfg = LoopGuardConfig {
        min_tokens_before_check: 30,
        content_repeat_threshold: 5,
        post_ttft_stall_timeout_s: 0.05,
        ..LoopGuardConfig::default()
    };
    let mut wd = StreamLoopWatchdog::new(cfg.clone(), &HeaderMap::new(), Some(4096), false);

    let open_chunk = json!({
        "choices": [{
            "index": 0,
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": "read_file", "arguments": "{" }
                }]
            }
        }]
    });
    assert!(wd
        .inspect_sse_line(format!("data: {open_chunk}\n").as_bytes(), None)
        .is_none());

    let repeated_arg = "\"path\": \"gateway/src/main.rs\", ";
    let mut tripped = None;
    for _ in 0..25 {
        let arg_chunk = json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "function": { "arguments": repeated_arg }
                    }]
                }
            }]
        });
        if let Some(t) = wd.inspect_sse_line(format!("data: {arg_chunk}\n").as_bytes(), None) {
            tripped = Some(t);
            break;
        }
    }
    let trip = tripped.expect("expected tool_arguments JSON repetition to trip watchdog");
    assert_eq!(trip.kind, LoopTripKind::RepetitionLoop);
    assert!(
        trip.summary.contains("tool_arguments"),
        "unexpected summary: {}",
        trip.summary
    );

    cfg.post_ttft_stall_timeout_s = 0.02;
    let mut wd_stall = StreamLoopWatchdog::new(cfg, &HeaderMap::new(), Some(1024), false);
    assert!(wd_stall.next_stall_deadline().is_none());
    assert!(
        wd_stall
            .check_stall(std::time::Instant::now() + std::time::Duration::from_secs(60))
            .is_none(),
        "must not trip stall before TTFT (protects long prefill)"
    );

    assert!(wd_stall
        .inspect_sse_line(&sse_content_chunk("First"), None)
        .is_none());
    assert!(wd_stall.next_stall_deadline().is_some());
    let future_now = std::time::Instant::now() + std::time::Duration::from_millis(50);
    let stall_trip = wd_stall
        .check_stall(future_now)
        .expect("expected post-TTFT stall trip");
    assert_eq!(stall_trip.kind, LoopTripKind::PostTtftStall);
}
