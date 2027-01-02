// crates/locaility-domain/src/bench/stream.rs
//! One streamed bench case against the gateway: POST /v1/chat/completions
//! with "stream": true and temperature 0.0, measure time to first content
//! token and total elapsed time, collect the answer text and completion
//! tokens (from the final SSE usage chunk, else estimated), and run the
//! case verifier on the answer.

use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full};
use serde_json::{json, Value};

use crate::bench::suites::BenchCase;
use crate::bench::verify;
use crate::state::BackendClient;

/// Per-case wall-clock budget. A case that exceeds it fails with a timeout
/// error instead of hanging the whole bench.
pub const CASE_TIMEOUT_S: f64 = 300.0;

/// Result of one case for one model.
#[derive(Debug, Clone)]
pub struct CaseResult {
    pub case_id: String,
    pub model: String,
    pub passed: bool,
    pub detail: String,
    pub ttft_ms: f64,
    pub elapsed_ms: f64,
    pub completion_tokens: u64,
    pub tok_s: f64,
    pub error: Option<String>,
}

impl CaseResult {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.case_id,
            "model": self.model,
            "passed": self.passed,
            "detail": self.detail,
            "ttft_ms": round1(self.ttft_ms),
            "elapsed_ms": round1(self.elapsed_ms),
            "completion_tokens": self.completion_tokens,
            "tok_s": round2(self.tok_s),
            "error": self.error,
        })
    }
}

pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Fallback completion-token estimate when the backend sends no usage:
/// roughly one token per four characters of answer text.
pub fn estimate_tokens(text: &str) -> u64 {
    let chars = text.chars().count();
    if chars == 0 {
        0
    } else {
        ((chars as f64) / 4.0).ceil() as u64
    }
}

/// Build the streaming chat-completions request body for one text prompt.
pub fn build_request_body(model: &str, prompt: &str) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "stream": true,
        "temperature": 0.0,
        "stream_options": {"include_usage": true},
    })
}

/// Build the streaming chat-completions request body for one [`BenchCase`],
/// emitting an OpenAI multimodal `content` array when `case.image_data_url` is set.
pub fn build_case_request_body(model: &str, case: &BenchCase) -> Value {
    let Some(img_url) = case
        .image_data_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return build_request_body(model, &case.prompt);
    };
    json!({
        "model": model,
        "messages": [{
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": img_url}},
                {"type": "text", "text": case.prompt},
            ],
        }],
        "stream": true,
        "temperature": 0.0,
        "stream_options": {"include_usage": true},
    })
}

/// Raw streaming probe metrics shared with served throughput benchmarks.
#[derive(Debug, Clone)]
pub struct StreamSample {
    pub output: String,
    pub reasoning_chars: usize,
    pub ttft_ms: f64,
    pub elapsed_ms: f64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub timings: Option<Value>,
    pub slot: Option<String>,
    pub stream_error: Option<(String, String)>,
}

/// Send one streaming POST `/v1/chat/completions` probe with optional headers
/// and collect TTFT (first non-empty content or reasoning delta), total elapsed
/// time, token counts, and optional backend `timings` block.
pub async fn run_raw_stream_probe(
    client: &BackendClient,
    gateway_url: &str,
    headers: &[(String, String)],
    body: &Value,
    timeout_s: f64,
) -> Result<StreamSample, String> {
    let start = Instant::now();
    let url = format!("{}/v1/chat/completions", gateway_url.trim_end_matches('/'));
    let payload = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let mut builder = hyper::http::Request::builder()
        .method(hyper::http::Method::POST)
        .uri(&url)
        .header("content-type", "application/json");
    for (k, v) in headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    let req = builder
        .body(Full::new(Bytes::from(payload)))
        .map_err(|e| format!("bad request: {e}"))?;

    let resp =
        match tokio::time::timeout(Duration::from_secs_f64(timeout_s), client.request(req)).await {
            Err(_) => return Err("request timed out".to_string()),
            Ok(Err(e)) => return Err(format!("gateway request failed: {e}")),
            Ok(Ok(r)) => r,
        };
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("gateway returned HTTP {status}"));
    }
    let served_slot = resp
        .headers()
        .get("x-locaility-slot")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut sample =
        match tokio::time::timeout(Duration::from_secs_f64(timeout_s), read_stream(resp, start))
            .await
        {
            Err(_) => return Err("stream timed out".to_string()),
            Ok(Err(e)) => return Err(e),
            Ok(Ok(s)) => s,
        };
    sample.slot = served_slot;
    sample.elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    if sample.ttft_ms <= 0.0 {
        sample.ttft_ms = sample
            .timings
            .as_ref()
            .and_then(|t| t.get("prompt_ms"))
            .and_then(Value::as_f64)
            .filter(|v| *v > 0.0)
            .unwrap_or(sample.elapsed_ms);
    }
    if sample.completion_tokens == 0 {
        let total_chars = sample
            .output
            .chars()
            .count()
            .saturating_add(sample.reasoning_chars);
        if total_chars > 0 {
            sample.completion_tokens = ((total_chars as f64) / 4.0).ceil() as u64;
        }
    }
    Ok(sample)
}

/// Build benchmark request headers combining gateway admin auth, an optional
/// local task hold (`X-LOCAILITY-Task*`), and an optional target node pin.
pub fn build_bench_case_headers(
    admin_hdrs: &[(&str, String)],
    hold_id: Option<&str>,
    total_steps: Option<u32>,
    target_node: Option<&str>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = admin_hdrs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect();
    if let Some(tid) = hold_id.filter(|s| !s.trim().is_empty()) {
        out.push(("X-LOCAILITY-Task".to_string(), tid.to_string()));
        out.push((
            "X-LOCAILITY-Task-Pid".to_string(),
            std::process::id().to_string(),
        ));
        if let Some(steps) = total_steps {
            out.push(("X-LOCAILITY-Task-Steps".to_string(), steps.to_string()));
        }
    }
    if let Some(n) = target_node.filter(|s| !s.trim().is_empty()) {
        out.push(("X-LOCAILITY-Node".to_string(), n.to_string()));
    }
    out
}

/// Run one case against the gateway and verify the answer. Never panics;
/// transport failures come back as a failed CaseResult with an error string.
pub async fn run_case(
    client: &BackendClient,
    gateway_url: &str,
    model: &str,
    case: &BenchCase,
) -> CaseResult {
    run_case_with_headers(client, gateway_url, &[], model, case).await
}

/// Run one case against the gateway forwarding custom request headers (such as
/// `Authorization`, `X-LOCAILITY-Task`, and `X-LOCAILITY-Node`).
pub async fn run_case_with_headers(
    client: &BackendClient,
    gateway_url: &str,
    headers: &[(String, String)],
    model: &str,
    case: &BenchCase,
) -> CaseResult {
    if case
        .endpoint
        .as_deref()
        .map(str::trim)
        .is_some_and(|ep| !ep.is_empty() && ep != "/v1/chat/completions")
    {
        return crate::bench::media_probe::run_media_case_with_headers(
            client,
            gateway_url,
            headers,
            model,
            case,
        )
        .await;
    }
    let start = Instant::now();
    let body = build_case_request_body(model, case);
    match run_raw_stream_probe(client, gateway_url, headers, &body, CASE_TIMEOUT_S).await {
        Err(err) => failed(case, model, start, err),
        Ok(sample) => {
            let elapsed_s = sample.elapsed_ms / 1000.0;
            if let Some((code, msg)) = sample.stream_error {
                let detail = format!("{code}: {msg}");
                if code == "loop_aborted" {
                    let tokens = sample.completion_tokens.max(1);
                    let tok_s = if elapsed_s > 0.0 {
                        tokens as f64 / elapsed_s
                    } else {
                        0.0
                    };
                    return CaseResult {
                        case_id: case.id.clone(),
                        model: model.to_string(),
                        passed: false,
                        detail,
                        ttft_ms: sample.ttft_ms,
                        elapsed_ms: sample.elapsed_ms,
                        completion_tokens: tokens,
                        tok_s,
                        error: None,
                    };
                }
                return failed(case, model, start, detail);
            }
            let tok_s = if elapsed_s > 0.0 {
                sample.completion_tokens as f64 / elapsed_s
            } else {
                0.0
            };
            let (passed, detail) = verify::check(&case.verifier, &sample.output);
            CaseResult {
                case_id: case.id.clone(),
                model: model.to_string(),
                passed,
                detail,
                ttft_ms: sample.ttft_ms,
                elapsed_ms: sample.elapsed_ms,
                completion_tokens: sample.completion_tokens,
                tok_s,
                error: None,
            }
        }
    }
}

fn failed(case: &BenchCase, model: &str, start: Instant, error: String) -> CaseResult {
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    CaseResult {
        case_id: case.id.clone(),
        model: model.to_string(),
        passed: false,
        detail: error.clone(),
        ttft_ms: 0.0,
        elapsed_ms,
        completion_tokens: 0,
        tok_s: 0.0,
        error: Some(error),
    }
}

/// Consume the SSE body into a `StreamSample`. Chunks are processed as they
/// arrive so TTFT is stamped on the first chunk carrying content or reasoning.
async fn read_stream(
    resp: hyper::Response<hyper::body::Incoming>,
    start: Instant,
) -> Result<StreamSample, String> {
    let mut stream = resp.into_body().into_data_stream();
    let mut buf = String::new();
    let mut output = String::new();
    let mut reasoning_chars = 0usize;
    let mut ttft_ms: Option<f64> = None;
    let mut prompt_tokens = 0u64;
    let mut completion_tokens = 0u64;
    let mut timings: Option<Value> = None;
    let mut stream_error: Option<(String, String)> = None;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("stream error: {e}"))?;
        buf.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(pos) = buf.find('\n') {
            let line: String = buf.drain(..=pos).collect();
            if let Some(payload) = sse_data_line(line.trim_end_matches('\r')) {
                if payload == "[DONE]" {
                    return Ok(StreamSample {
                        output,
                        reasoning_chars,
                        ttft_ms: ttft_ms.unwrap_or(0.0),
                        elapsed_ms: 0.0,
                        prompt_tokens,
                        completion_tokens,
                        timings,
                        slot: None,
                        stream_error,
                    });
                }
                if let Ok(val) = serde_json::from_str::<Value>(payload) {
                    fold_payload(
                        &val,
                        &mut output,
                        &mut reasoning_chars,
                        &mut ttft_ms,
                        &mut prompt_tokens,
                        &mut completion_tokens,
                        &mut timings,
                        &mut stream_error,
                        start,
                    );
                }
            }
        }
    }
    if let Some(payload) = sse_data_line(buf.trim()) {
        if payload != "[DONE]" {
            if let Ok(val) = serde_json::from_str::<Value>(payload) {
                fold_payload(
                    &val,
                    &mut output,
                    &mut reasoning_chars,
                    &mut ttft_ms,
                    &mut prompt_tokens,
                    &mut completion_tokens,
                    &mut timings,
                    &mut stream_error,
                    start,
                );
            }
        }
    }
    Ok(StreamSample {
        output,
        reasoning_chars,
        ttft_ms: ttft_ms.unwrap_or(0.0),
        elapsed_ms: 0.0,
        prompt_tokens,
        completion_tokens,
        timings,
        slot: None,
        stream_error,
    })
}

/// Fold one SSE payload into the running sample: content deltas append, the
/// first non-empty content or reasoning delta stamps TTFT, usage chunks record
/// prompt/completion counts, and llama.cpp `timings` objects are preserved.
#[allow(clippy::too_many_arguments)]
fn fold_payload(
    val: &Value,
    output: &mut String,
    reasoning_chars: &mut usize,
    ttft_ms: &mut Option<f64>,
    prompt_tokens: &mut u64,
    completion_tokens: &mut u64,
    timings: &mut Option<Value>,
    stream_error: &mut Option<(String, String)>,
    start: Instant,
) {
    if let Some(err_obj) = val.get("error").and_then(Value::as_object) {
        let code = err_obj
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("stream_error")
            .to_string();
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("stream aborted")
            .to_string();
        *stream_error = Some((code, msg));
    }
    if let Some(r_str) = delta_reasoning(val).filter(|s| !s.is_empty()) {
        *reasoning_chars = reasoning_chars.saturating_add(r_str.chars().count());
        if ttft_ms.is_none() {
            *ttft_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
        }
    }
    if let Some(content) = delta_content(val) {
        if !content.is_empty() && ttft_ms.is_none() {
            *ttft_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
        }
        output.push_str(content);
    }
    if let Some(u) = val.get("usage") {
        if let Some(t) = u.get("prompt_tokens").and_then(Value::as_u64) {
            *prompt_tokens = t;
        }
        if let Some(t) = u.get("completion_tokens").and_then(Value::as_u64) {
            *completion_tokens = t;
        }
    }
    if let Some(t) = val.get("timings") {
        if t.is_object() {
            *timings = Some(t.clone());
        }
    }
}

/// Reasoning text delta emitted by thinking models before `delta.content`.
pub fn delta_reasoning(val: &Value) -> Option<&str> {
    val.get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|choice| {
            choice
                .get("delta")
                .and_then(|d| d.get("reasoning_content").or_else(|| d.get("reasoning")))
        })
        .and_then(Value::as_str)
}

/// The payload of one SSE "data:" line, or None for comments, events, and
/// blank lines.
pub fn sse_data_line(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("data:")?;
    Some(rest.trim_start())
}

/// The answer text of one SSE chunk: choices[0].delta.content, falling back
/// to choices[0].message.content for non-streaming style chunks.
fn delta_content(val: &Value) -> Option<&str> {
    val.get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|choice| {
            choice
                .get("delta")
                .and_then(|d| d.get("content"))
                .or_else(|| choice.get("message").and_then(|m| m.get("content")))
        })
        .and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::build_backend_client;

    #[test]
    fn sse_data_line_extracts_payloads() {
        assert_eq!(sse_data_line("data: {\"a\":1}"), Some("{\"a\":1}"));
        assert_eq!(sse_data_line("data:[DONE]"), Some("[DONE]"));
        assert_eq!(
            sse_data_line("data:   spaced payload"),
            Some("spaced payload")
        );
        assert_eq!(sse_data_line("event: message"), None);
        assert_eq!(sse_data_line(": keep-alive"), None);
        assert_eq!(sse_data_line(""), None);
    }

    #[test]
    fn delta_content_reads_delta_then_message() {
        let chunk = json!({"choices": [{"delta": {"content": "hi"}}]});
        assert_eq!(delta_content(&chunk), Some("hi"));
        let chunk = json!({"choices": [{"message": {"content": "yo"}}]});
        assert_eq!(delta_content(&chunk), Some("yo"));
        let empty = json!({"choices": [{"delta": {}}]});
        assert_eq!(delta_content(&empty), None);
        let none = json!({"choices": []});
        assert_eq!(delta_content(&none), None);
    }

    #[test]
    fn estimate_tokens_is_character_based() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens("hello world"), 3);
    }

    #[test]
    fn request_body_is_streaming_temp_zero() {
        let body = build_request_body("qwen4", "say hi");
        assert_eq!(body["model"], "qwen4");
        assert_eq!(body["stream"], true);
        assert_eq!(body["temperature"], 0.0);
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "say hi");
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[tokio::test]
    async fn run_case_reports_transport_failure_as_failed_result() {
        // Port 1 is reserved and nothing listens there, so the request fails.
        let client = build_backend_client();
        let case = BenchCase {
            id: "t1".to_string(),
            prompt: "ping".to_string(),
            verifier: serde_json::from_value(json!({"type": "exact", "expected": "x"})).unwrap(),
            tier: None,
            image_data_url: None,
            endpoint: None,
            audio_wav_base64: None,
            image_size: None,
        };
        let res = run_case(&client, "http://127.0.0.1:1", "m", &case).await;
        assert!(!res.passed);
        assert!(res.error.is_some());
        assert_eq!(res.completion_tokens, 0);

        let vqa_case = BenchCase {
            id: "vqa1".to_string(),
            prompt: "What color?".to_string(),
            verifier: serde_json::from_value(json!({"type": "exact", "expected": "red"})).unwrap(),
            tier: None,
            image_data_url: Some("data:image/png;base64,AAAA".to_string()),
            endpoint: None,
            audio_wav_base64: None,
            image_size: None,
        };
        let vqa_body = build_case_request_body("qwen", &vqa_case);
        assert_eq!(vqa_body["messages"][0]["content"][0]["type"], "image_url");
        assert_eq!(
            vqa_body["messages"][0]["content"][0]["image_url"]["url"],
            "data:image/png;base64,AAAA"
        );
        assert_eq!(vqa_body["messages"][0]["content"][1]["text"], "What color?");
    }
}
