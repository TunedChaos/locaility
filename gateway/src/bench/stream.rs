// gateway/src/bench/stream.rs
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

/// Build the streaming chat-completions request body for one case.
pub fn build_request_body(model: &str, prompt: &str) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "stream": true,
        "temperature": 0.0,
        "stream_options": {"include_usage": true},
    })
}

/// Run one case against the gateway and verify the answer. Never panics;
/// transport failures come back as a failed CaseResult with an error string.
pub async fn run_case(
    client: &BackendClient,
    gateway_url: &str,
    model: &str,
    case: &BenchCase,
) -> CaseResult {
    let start = Instant::now();
    let url = format!("{}/v1/chat/completions", gateway_url.trim_end_matches('/'));
    let payload = serde_json::to_vec(&build_request_body(model, &case.prompt))
        .unwrap_or_else(|_| b"{}".to_vec());
    let body = Full::new(Bytes::from(payload));
    let req = match hyper::http::Request::builder()
        .method(hyper::http::Method::POST)
        .uri(&url)
        .header("content-type", "application/json")
        .body(body)
    {
        Ok(r) => r,
        Err(e) => return failed(case, model, start, format!("bad request: {e}")),
    };

    let resp =
        match tokio::time::timeout(Duration::from_secs_f64(CASE_TIMEOUT_S), client.request(req))
            .await
        {
            Err(_) => return failed(case, model, start, "request timed out".to_string()),
            Ok(Err(e)) => {
                return failed(case, model, start, format!("gateway request failed: {e}"))
            }
            Ok(Ok(r)) => r,
        };

    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return failed(
            case,
            model,
            start,
            format!("gateway returned HTTP {status}"),
        );
    }

    match tokio::time::timeout(
        Duration::from_secs_f64(CASE_TIMEOUT_S),
        read_stream(resp, start),
    )
    .await
    {
        Err(_) => failed(case, model, start, "stream timed out".to_string()),
        Ok(Err(e)) => failed(case, model, start, e),
        Ok(Ok((output, ttft_ms, tokens))) => {
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            let tokens = if tokens > 0 {
                tokens
            } else {
                estimate_tokens(&output)
            };
            let elapsed_s = elapsed_ms / 1000.0;
            let tok_s = if elapsed_s > 0.0 {
                tokens as f64 / elapsed_s
            } else {
                0.0
            };
            let (passed, detail) = verify::check(&case.verifier, &output);
            CaseResult {
                case_id: case.id.clone(),
                model: model.to_string(),
                passed,
                detail,
                ttft_ms,
                elapsed_ms,
                completion_tokens: tokens,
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

/// Consume the SSE body, returning (answer text, ttft ms, usage completion
/// tokens or 0). Chunks are processed as they arrive so ttft is measured on
/// the first chunk that carries content, not after the whole stream.
async fn read_stream(
    resp: hyper::Response<hyper::body::Incoming>,
    start: Instant,
) -> Result<(String, f64, u64), String> {
    // into_data_stream yields raw byte chunks; SSE line handling below works
    // on the accumulated buffer, so chunk boundaries do not matter.
    let mut stream = resp.into_body().into_data_stream();
    let mut buf = String::new();
    let mut output = String::new();
    let mut ttft_ms: Option<f64> = None;
    let mut tokens = 0u64;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("stream error: {e}"))?;
        buf.push_str(&String::from_utf8_lossy(&chunk));
        // Process every complete line; keep the partial tail for the next chunk.
        while let Some(pos) = buf.find('\n') {
            let line: String = buf.drain(..=pos).collect();
            if let Some(payload) = sse_data_line(line.trim_end_matches('\r')) {
                if payload == "[DONE]" {
                    return Ok((output, ttft_ms.unwrap_or(0.0), tokens));
                }
                if let Ok(val) = serde_json::from_str::<Value>(payload) {
                    fold_payload(&val, &mut output, &mut ttft_ms, &mut tokens, start);
                }
            }
        }
    }
    // Flush any trailing line without a final newline.
    if let Some(payload) = sse_data_line(buf.trim()) {
        if payload != "[DONE]" {
            if let Ok(val) = serde_json::from_str::<Value>(payload) {
                fold_payload(&val, &mut output, &mut ttft_ms, &mut tokens, start);
            }
        }
    }
    Ok((output, ttft_ms.unwrap_or(0.0), tokens))
}

/// Fold one SSE payload into the running answer: content deltas append, the
/// first non-empty delta stamps ttft, and a usage chunk records the token
/// count. Unparseable or empty payloads are ignored.
fn fold_payload(
    val: &Value,
    output: &mut String,
    ttft_ms: &mut Option<f64>,
    tokens: &mut u64,
    start: Instant,
) {
    if let Some(content) = delta_content(val) {
        if !content.is_empty() && ttft_ms.is_none() {
            *ttft_ms = Some(start.elapsed().as_secs_f64() * 1000.0);
        }
        output.push_str(content);
    }
    if let Some(t) = val
        .get("usage")
        .and_then(|u| u.get("completion_tokens"))
        .and_then(Value::as_u64)
    {
        *tokens = t;
    }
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
        };
        let res = run_case(&client, "http://127.0.0.1:1", "m", &case).await;
        assert!(!res.passed);
        assert!(res.error.is_some());
        assert_eq!(res.completion_tokens, 0);
    }
}
