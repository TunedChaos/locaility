// crates/locaility-server/src/admin/live_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

#[test]
fn bounded_truncation_keeps_tail_and_utf8() {
    // Multibyte characters around the cut must not be split.
    let s = "x".repeat(20 * 1024) + &"é".repeat(1000);
    let kept = truncate_bounded(&s, 1024, Keep::Tail);
    assert!(kept.len() <= 1024);
    assert!(s.ends_with(&kept));
    assert!(kept.chars().all(|c| c == 'x' || c == 'é'));
    let head = truncate_bounded(&s, 1024, Keep::Head);
    assert_eq!(head.len(), 1024);
    assert_eq!(head, &s[..1024]);
    // A cut inside a multibyte char backs off to the boundary.
    let s2 = "é".repeat(600); // 1200 bytes
    let kept2 = truncate_bounded(&s2, 1001, Keep::Tail);
    assert!(kept2.len() <= 1001 && kept2.len().is_multiple_of(2));
    // Short strings pass through unchanged.
    assert_eq!(truncate_bounded("abc", 16, Keep::Head), "abc");
}

#[test]
fn preview_trim_shows_start_and_end() {
    let short = "hello".to_string();
    assert_eq!(preview_trim(&short), short);
    let long: String = (0..500).map(|i| (b'a' + (i % 26) as u8) as char).collect();
    let preview = preview_trim(&long);
    assert!(preview.starts_with(&long[..PREVIEW_HEAD_CHARS]));
    assert!(preview.ends_with(&long[500 - PREVIEW_TAIL_CHARS..]));
    assert!(preview.contains("trimmed"));
    assert!(preview.chars().count() < long.chars().count());
}

#[test]
fn extracts_prompts_per_protocol() {
    // OpenAI chat-completions.
    let openai = br#"{"model":"m","messages":[{"role":"user","content":"hi there"},{"role":"user","content":[{"type":"text","text":"second block"}]}]}"#;
    assert_eq!(extract_prompt_text(openai), "hi there\n\nsecond block");
    // Anthropic messages with a system prompt.
    let anthropic = br#"{"model":"m","system":"be nice","messages":[{"role":"user","content":[{"type":"text","text":"question"}]}]}"#;
    let text = extract_prompt_text(anthropic);
    assert!(text.contains("system: be nice"));
    assert!(text.contains("question"));
    // Ollama.
    assert_eq!(
        extract_prompt_text(br#"{"prompt":"count to three"}"#),
        "count to three"
    );
    // Garbage and empty bodies never fail.
    assert_eq!(extract_prompt_text(b"not json"), "");
    assert_eq!(extract_prompt_text(b"[]"), "");
    assert_eq!(extract_prompt_text(br#"{"messages":[]}"#), "");
}

#[test]
fn extracts_deltas_per_protocol() {
    // OpenAI SSE: content plus reasoning_content.
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"ans\"}}]}\n\n",
        "data: [DONE]\n\n"
    );
    assert_eq!(extract_delta_text(sse.as_bytes()), "think ans");
    // Anthropic content_block_delta.
    let anth = br#"{"type":"content_block_delta","index":0,"delta":{"text":"hello"}}"#;
    assert_eq!(extract_delta_text(anth), "hello");
    let anth_think = br#"{"type":"content_block_delta","delta":{"thinking":"hmm"}}"#;
    assert_eq!(extract_delta_text(anth_think), "hmm");
    // Ollama generate and chat shapes.
    assert_eq!(extract_delta_text(br#"{"response":"tok"}"#), "tok");
    assert_eq!(
        extract_delta_text(br#"{"message":{"content":"tok"}}"#),
        "tok"
    );
    // JSONL with several lines, and unparseable input.
    let jsonl = "{\"response\":\"a\"}\n{\"response\":\"b\"}\n";
    assert_eq!(extract_delta_text(jsonl.as_bytes()), "ab");
    assert_eq!(extract_delta_text(b"garbage\n\xfe\xff"), "");
    // Chunks without text carry nothing.
    assert_eq!(extract_delta_text(br#"{"choices":[{"delta":{}}]}"#), "");
}

#[test]
fn slot_lifecycle_start_stream_finish_remove() {
    let tracker = LiveTracker::new();
    assert!(tracker.snapshot().is_empty());
    tracker.start_request(
        "qwen4",
        StartMeta {
            model: "qwen4-35b",
            task: Some("task-1".into()),
            step: Some(2),
            steps_declared: Some(5),
            round: 1,
            node: "local",
            device: "gpu",
            execution_mode: "hybrid",
            runtime: "ktransformers",
            urgency: "interactive",
            prompt: "the prompt",
        },
    );
    let snap = tracker.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0]["slot"], "qwen4");
    assert_eq!(snap[0]["task"], "task-1");
    assert_eq!(snap[0]["step"], 2);
    assert_eq!(snap[0]["steps_declared"], 5);
    assert_eq!(snap[0]["round"], 1);
    assert_eq!(snap[0]["node"], "local");
    assert_eq!(snap[0]["device"], "gpu");
    assert_eq!(snap[0]["execution_mode"], "hybrid");
    assert_eq!(snap[0]["runtime"], "ktransformers");
    assert_eq!(snap[0]["urgency"], "interactive");
    assert_eq!(snap[0]["prompt_preview"], "the prompt");
    assert_eq!(snap[0]["prompt"], "the prompt");
    assert_eq!(snap[0]["active"], true);

    tracker.append_output("qwen4", "hello ", 2);
    tracker.append_output("qwen4", "world", 1);
    let snap = tracker.snapshot();
    assert_eq!(snap[0]["output"], "hello world");
    assert_eq!(snap[0]["tokens"], 3);

    // Finish with a final output replaces the streamed text and idles.
    tracker.finish_request("qwen4", Some("final answer".into()));
    let snap = tracker.snapshot();
    // A finished non-streamed request stays visible (marked done) briefly.
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0]["done"], true);
    assert_eq!(snap[0]["output"], "final answer");
    tracker.remove_slot("qwen4");
    assert!(
        tracker.snapshot().is_empty(),
        "removed slots leave the snapshot"
    );

    // A finished streamed request also stays visible (marked done) with
    // frozen elapsed/rate so back-to-back turns do not flash.
    let req1 = tracker.start_request(
        "qwen4",
        StartMeta {
            model: "qwen4-35b",
            ..meta("again")
        },
    );
    tracker.append_output("qwen4", "partial", 2);
    tracker.finish_request_if("qwen4", Some(req1), None);
    let snap = tracker.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0]["done"], true);
    assert_eq!(snap[0]["active"], false);
    assert_eq!(snap[0]["phase"], "done");
    assert_eq!(snap[0]["output"], "partial");
    let frozen_elapsed = snap[0]["elapsed_ms"].as_u64().unwrap();
    let frozen_rate = snap[0]["tok_per_s"].as_f64().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(15));
    let snap2 = tracker.snapshot();
    assert_eq!(snap2[0]["elapsed_ms"].as_u64().unwrap(), frozen_elapsed);
    assert_eq!(snap2[0]["tok_per_s"].as_f64().unwrap(), frozen_rate);
    tracker.remove_slot("qwen4");
    assert!(tracker.snapshot().is_empty());

    // Stale request ids never finish or remove a newer request.
    let old_id = tracker.start_request("qwen4", meta("first"));
    let new_id = tracker.start_request("qwen4", meta("second"));
    assert_ne!(old_id, new_id);
    tracker.finish_request_if("qwen4", Some(old_id), None);
    tracker.remove_slot_if("qwen4", Some(old_id));
    let snap = tracker.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0]["active"], true);
    assert_eq!(snap[0]["prompt"], "second");
    tracker.finish_request_if("qwen4", Some(new_id), None);
    assert_eq!(tracker.snapshot()[0]["done"], true);

    // clear_done removes only inactive entries and leaves active ones.
    tracker.start_request("active-slot", meta("still running"));
    tracker.clear_done();
    let snap = tracker.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0]["slot"], "active-slot");
    assert_eq!(snap[0]["active"], true);
    tracker.remove_slot("active-slot");

    // Unknown slots are ignored by every mutation.
    tracker.append_output("nope", "x", 1);
    tracker.finish_request("nope", None);
    tracker.remove_slot("nope");
}

#[test]
fn node_field_reports_owner_and_defaults_to_local() {
    let tracker = LiveTracker::new();
    // An empty node name falls back to "local".
    tracker.start_request(
        "s1",
        StartMeta {
            node: "",
            ..meta("p")
        },
    );
    tracker.start_request("s2", meta_node("p", "worker-b"));
    tracker.start_request("s3", meta_node("p", "worker-a"));
    let snap = tracker.snapshot();
    assert_eq!(snap[0]["node"], "local");
    assert_eq!(snap[1]["node"], "worker-b");
    assert_eq!(snap[2]["node"], "worker-a");
    // The sort stays slot-name order regardless of node.
    let names: Vec<&str> = snap.iter().map(|v| v["slot"].as_str().unwrap()).collect();
    assert_eq!(names, ["s1", "s2", "s3"]);
}

#[test]
fn output_buffer_stays_bounded() {
    let tracker = LiveTracker::new();
    tracker.start_request("s", meta("p"));
    let chunk = "y".repeat(4096);
    for _ in 0..8 {
        tracker.append_output("s", &chunk, 1000);
    }
    // Backdate the tracked start instead of sleeping: elapsed_ms becomes
    // nonzero and the rate is defined without timing-dependent flakiness.
    if let Some(entry) = tracker.inner.lock().unwrap().get_mut("s") {
        entry.started -= std::time::Duration::from_secs(1);
    }
    let snap = tracker.snapshot();
    let output = snap[0]["output"].as_str().unwrap();
    assert!(output.len() <= HARD_MAX_BYTES);
    assert_eq!(snap[0]["tokens"], 8000);
    assert!(snap[0]["tok_per_s"].as_f64().unwrap() > 0.0);
}

#[test]
fn extracts_final_text_per_protocol() {
    // OpenAI chat-completions.
    let chat = br#"{"choices":[{"message":{"role":"assistant","content":"the answer"}}]}"#;
    assert_eq!(extract_final_text(chat), "the answer");
    // OpenAI completions.
    let comp = br#"{"choices":[{"text":"plain text"}]}"#;
    assert_eq!(extract_final_text(comp), "plain text");
    // Anthropic messages.
    let anth = br#"{"content":[{"type":"text","text":"hello "},{"type":"text","text":"world"}]}"#;
    assert_eq!(extract_final_text(anth), "hello world");
    // Error and empty bodies carry no text.
    assert_eq!(extract_final_text(br#"{"error":{"message":"x"}}"#), "");
    assert_eq!(extract_final_text(b"garbage"), "");
}

#[test]
fn preview_is_latest_user_or_tool_message() {
    let body = r#"{"messages":[{"role":"system","content":"You are an AI agent running in OpenCode"},{"role":"user","content":"first question"},{"role":"assistant","content":"answer"},{"role":"user","content":"second question"},{"role":"tool","content":"tool result text"}]}"#;
    let (latest, full) = prompt_parts(body);
    assert_eq!(latest, "tool result text");
    assert!(full.starts_with("system: You are an AI agent"));
    assert!(full.contains("user: second question"));
    let tracker = LiveTracker::new();
    tracker.start_request("s", meta(body));
    let snap = tracker.snapshot();
    assert_eq!(snap[0]["prompt_preview"], "tool result text");
    assert_eq!(snap[0]["phase"], "processing");
}

fn meta(prompt: &'static str) -> StartMeta<'static> {
    StartMeta {
        model: "m",
        task: None,
        step: None,
        steps_declared: None,
        round: 0,
        node: "local",
        device: "gpu",
        execution_mode: "",
        runtime: "",
        urgency: "",
        prompt,
    }
}

fn meta_node(prompt: &'static str, node: &'static str) -> StartMeta<'static> {
    StartMeta {
        node,
        ..meta(prompt)
    }
}

#[test]
fn line_cap_trims_oldest_lines() {
    let text = (0..10)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(trim_lines_tail(&text, 4), "line 6\nline 7\nline 8\nline 9");
    assert_eq!(trim_lines_tail(&text, 50), text);

    let tracker = LiveTracker::new();
    tracker.set_max_lines(20);
    assert_eq!(tracker.max_lines(), 20);
    tracker.start_request("s", meta("p"));
    for i in 0..60 {
        tracker.append_output("s", &format!("out {i}\n"), 1);
    }
    let snap = tracker.snapshot();
    let out = snap[0]["output"].as_str().unwrap();
    assert_eq!(out.lines().count(), 20);
    assert!(out.starts_with("out 40\n"));
    assert!(out.ends_with("out 59\n"));

    let prompt = (0..100)
        .map(|i| format!("p {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let leaked: &'static str = Box::leak(prompt.into_boxed_str());
    tracker.start_request("t", meta(leaked));
    let snap = tracker.snapshot();
    let t = snap.iter().find(|v| v["slot"] == "t").unwrap();
    let prompt_kept = t["prompt"].as_str().unwrap();
    assert_eq!(prompt_kept.lines().count(), 20);
    assert!(prompt_kept.ends_with("p 99"));
}

#[test]
fn pieces_count_until_usage_total_arrives() {
    let tracker = LiveTracker::new();
    tracker.start_request("s", meta("p"));
    let mut folded = 0u64;
    tracker.fold_chunk(
        "s",
        br#"data: {"choices":[{"delta":{"content":"hi"}}]}"#,
        None,
        &mut folded,
    );
    std::thread::sleep(std::time::Duration::from_millis(5));
    let snap = tracker.snapshot();
    assert_eq!(snap[0]["tokens"], 1);
    assert_eq!(snap[0]["phase"], "generating");
    assert!(snap[0]["tok_per_s"].as_f64().unwrap() > 0.0);
    tracker.fold_chunk(
        "s",
        br#"data: {"choices":[],"usage":{"completion_tokens":7}}"#,
        Some(7),
        &mut folded,
    );
    assert_eq!(tracker.snapshot()[0]["tokens"], 7);
}

#[test]
fn live_allowed_matrix() {
    assert!(is_live_allowed(true, true, false, false));
    assert!(is_live_allowed(true, true, true, true));
    assert!(is_live_allowed(true, false, true, true));
    // A configured admin token must be presented even from loopback.
    assert!(!is_live_allowed(true, true, true, false));
    // Without a token configured, non-loopback peers never get content.
    assert!(!is_live_allowed(true, false, false, false));
    assert!(!is_live_allowed(true, false, true, false));
    assert!(!is_live_allowed(false, true, true, true));
    assert!(!is_live_allowed(false, false, false, false));
}

#[test]
fn extracts_input_prompts_completions_deltas_and_top_level_text() {
    // /v1/audio/speech and /v1/embeddings carry top-level `input` string or string array.
    let (latest_tts, full_tts) =
        prompt_parts(r#"{"model":"piper-lessac","input":"Synthesize this sentence."}"#);
    assert_eq!(latest_tts, "Synthesize this sentence.");
    assert_eq!(full_tts, "Synthesize this sentence.");

    let (latest_emb, full_emb) =
        prompt_parts(r#"{"model":"bge","input":["first chunk","second chunk"]}"#);
    assert_eq!(latest_emb, "second chunk");
    assert_eq!(full_emb, "first chunk\n\nsecond chunk");

    // SSE deltas with `delta.reasoning`, `delta.text`, and completions `choices[].text`.
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning\":\"step1 \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"text\":\"step2 \"}}]}\n\n",
        "data: {\"choices\":[{\"text\":\"step3\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    assert_eq!(extract_delta_text(sse.as_bytes()), "step1 step2 step3");

    // Top-level `text` (Whisper /v1/audio/transcriptions) and reasoning-only final message.
    assert_eq!(
        extract_final_text(br#"{"text":"transcribed audio transcript"}"#),
        "transcribed audio transcript"
    );
    assert_eq!(
        extract_final_text(
            br#"{"choices":[{"message":{"content":"","reasoning_content":"thought only"}}]}"#
        ),
        "thought only"
    );
}
