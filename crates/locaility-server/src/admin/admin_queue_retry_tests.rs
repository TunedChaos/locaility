// crates/locaility-server/src/admin/admin_queue_retry_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for admin forced-retry payload reconstruction, model overrides,
//! bounded body parsing, and assistant text / tool-call output extraction.

use super::*;

#[test]
fn parse_batch_retry_validates_all_incomplete_and_id_lists() {
    assert_eq!(
        parse_batch_retry_body(&Bytes::from_static(br#"{"all_incomplete":true}"#)).unwrap(),
        BatchRetryTarget::AllIncomplete
    );
    assert_eq!(
        parse_batch_retry_body(&Bytes::from_static(br#"{"request_ids":["r1"," r2 "]}"#)).unwrap(),
        BatchRetryTarget::Ids(vec!["r1".into(), "r2".into()])
    );
    assert!(parse_batch_retry_body(&Bytes::from_static(b"{}")).is_err());
    assert!(parse_batch_retry_body(&Bytes::from_static(br#"{"request_ids":[]}"#)).is_err());
    assert!(parse_batch_retry_body(&Bytes::from_static(
        br#"{"all_incomplete":true,"request_ids":["r1"]}"#
    ))
    .is_err());
}

#[test]
fn build_replay_payload_uses_stored_json_overwrites_overridden_model_or_reconstructs_legacy_chat() {
    let mut stored = QueuedPromptRecord::new(
        "r1".into(),
        "auto".into(),
        "/v1/responses".into(),
        "coder".into(),
        Some("task-9".into()),
        Some(1),
        Some(2),
        "hello".into(),
        "user: hello".into(),
    );
    stored.replay_body = Some(
        json!({
            "model": "removed-old-model",
            "messages": [{"role": "user", "content": "hello"}],
            "stream": true
        })
        .to_string(),
    );
    let (ep, body) = build_replay_payload(&stored).unwrap();
    assert_eq!(ep, "/v1/chat/completions");
    assert_eq!(body["model"], json!("auto"));
    assert_eq!(body["stream"], json!(false));
    assert_eq!(body["messages"][0]["content"], json!("hello"));

    let legacy = QueuedPromptRecord::new(
        "r-leg".into(),
        "qwen3-coder".into(),
        "/v1/chat/completions".into(),
        "unknown".into(),
        None,
        None,
        None,
        "Classify ticket".into(),
        "system: Be concise.\nuser: Classify ticket".into(),
    );
    let (leg_ep, leg_body) = build_replay_payload(&legacy).unwrap();
    assert_eq!(leg_ep, "/v1/chat/completions");
    assert_eq!(leg_body["model"], json!("qwen3-coder"));
    assert_eq!(leg_body["stream"], json!(false));
    assert_eq!(leg_body["messages"].as_array().unwrap().len(), 2);
    assert_eq!(leg_body["messages"][0]["role"], json!("system"));
    assert_eq!(leg_body["messages"][1]["content"], json!("Classify ticket"));
}

#[test]
fn extract_reply_text_reads_chat_completions_tool_calls_and_fallbacks() {
    let chat = serde_json::to_vec(&json!({
        "choices": [{"message": {"role": "assistant", "content": "  {\"category\":\"bug\"}  "}}]
    }))
    .unwrap();
    assert_eq!(
        extract_reply_text("/v1/chat/completions", &chat).as_deref(),
        Some("{\"category\":\"bug\"}")
    );

    let tool_only = serde_json::to_vec(&json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "lookup_ticket",
                        "arguments": "{\"id\":42}"
                    }
                }]
            }
        }]
    }))
    .unwrap();
    assert_eq!(
        extract_reply_text("/v1/chat/completions", &tool_only).as_deref(),
        Some("tool_call: lookup_ticket({\"id\":42})")
    );

    let comp = serde_json::to_vec(&json!({
        "choices": [{"text": "plain completion reply"}]
    }))
    .unwrap();
    assert_eq!(
        extract_reply_text("/v1/completions", &comp).as_deref(),
        Some("plain completion reply")
    );
}

#[test]
fn json_audio_transcription_preserves_endpoint_extracts_text_and_finalizers_drop_cleanly() {
    let mut audio_json = QueuedPromptRecord::new(
        "r-aud".into(),
        "whisper".into(),
        "/v1/audio/transcriptions".into(),
        "tester".into(),
        None,
        None,
        None,
        "audio".into(),
        "audio".into(),
    );
    audio_json.replay_body = Some(json!({"model": "whisper", "audio_base64": "AAAA"}).to_string());
    let (ep, body) = build_replay_payload(&audio_json).unwrap();
    assert_eq!(ep, "/v1/audio/transcriptions");
    assert!(body.get("stream").is_none());

    let asr_reply = serde_json::to_vec(&json!({"text": "  transcribed speech  "})).unwrap();
    assert_eq!(
        extract_reply_text("/v1/audio/transcriptions", &asr_reply).as_deref(),
        Some("transcribed speech")
    );
}

#[test]
fn parse_batch_retry_enforces_bounded_json_limits() {
    let oversized = format!(
        r#"{{"all_incomplete":true,"pad":"{}"}}"#,
        "x".repeat(300 * 1024)
    );
    assert!(parse_batch_retry_body(&Bytes::from(oversized)).is_err());

    assert_eq!(parse_single_retry_body(&Bytes::new()).unwrap(), None);
    assert_eq!(
        parse_single_retry_body(&Bytes::from_static(b"{}")).unwrap(),
        None
    );
    assert_eq!(
        parse_single_retry_body(&Bytes::from_static(br#"{"model":" auto "}"#)).unwrap(),
        Some("auto".into())
    );
    assert!(parse_single_retry_body(&Bytes::from_static(br#"{"model":123}"#)).is_err());
    let (target, model) = parse_batch_retry_request(&Bytes::from_static(
        br#"{"request_ids":["r1"],"model":"qwen3-8b"}"#,
    ))
    .unwrap();
    assert_eq!(target, BatchRetryTarget::Ids(vec!["r1".into()]));
    assert_eq!(model.as_deref(), Some("qwen3-8b"));
}
