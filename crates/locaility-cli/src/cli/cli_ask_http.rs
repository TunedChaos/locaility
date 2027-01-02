// crates/locaility-cli/src/cli/cli_ask_http.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Streaming SSE + JSON-fallback chat-completions client and completion hook
//! helper for `cli_ask` (`llm-ask`, `locaility_ask`, `llm-ask batch/chain`).
//!
//! Streaming first-party asks (`"stream": true`) lets the gateway tap live
//! reasoning/content tokens and `tok/s` into `/admin/live` and `/dashboard/ws`
//! in real time while reconstructing the standard `chat.completion` JSON
//! object expected by `cli_ask` and DAG/batch callers. Mock servers or error
//! responses returning `application/json` continue to parse directly.

use std::time::Duration;

use axum::http::header::{ACCEPT, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request};
use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full};
use serde_json::{json, Value};

use crate::state::build_backend_client;

#[derive(Default)]
struct SseAccumulator {
    content: String,
    reasoning: String,
    finish_reason: Option<String>,
    usage: Option<Value>,
    error: Option<Value>,
}

impl SseAccumulator {
    fn feed_line(&mut self, raw_line: &str) -> bool {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with(':') {
            return false;
        }
        let Some(payload) = trimmed.strip_prefix("data:") else {
            return false;
        };
        let payload = payload.trim();
        if payload.is_empty() {
            return false;
        }
        if payload == "[DONE]" {
            return true;
        }
        let Ok(obj) = serde_json::from_str::<Value>(payload) else {
            return false;
        };
        if let Some(err) = obj.get("error").filter(|v| !v.is_null()) {
            self.error = Some(err.clone());
            return true;
        }
        if let Some(u) = obj.get("usage").filter(|v| v.is_object()) {
            self.usage = Some(u.clone());
        }
        if let Some(choice) = obj
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        {
            if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
                if !fr.is_empty() {
                    self.finish_reason = Some(fr.to_string());
                }
            }
            if let Some(delta) = choice.get("delta") {
                if let Some(c) = delta
                    .get("content")
                    .or_else(|| delta.get("text"))
                    .and_then(Value::as_str)
                {
                    self.content.push_str(c);
                }
                if let Some(r) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                {
                    self.reasoning.push_str(r);
                }
            } else if let Some(t) = choice.get("text").and_then(Value::as_str) {
                self.content.push_str(t);
            }
        }
        false
    }

    fn into_value(self) -> Value {
        if let Some(err) = self.error {
            return json!({ "error": err });
        }
        let mut msg = json!({
            "role": "assistant",
            "content": self.content,
        });
        if !self.reasoning.is_empty() {
            msg["reasoning_content"] = json!(self.reasoning);
        }
        let mut out = json!({
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "message": msg,
                "finish_reason": self.finish_reason,
            }],
        });
        if let Some(u) = self.usage {
            out["usage"] = u;
        }
        out
    }
}

/// POST a chat-completions JSON request and collect either an SSE token stream
/// or a buffered JSON response into `(status_code, completion_json, headers)`.
pub async fn post_chat_stream_or_json(
    url: &str,
    headers: &[(&str, String)],
    body: &Value,
    timeout_s: f64,
) -> Result<(u16, Value, HeaderMap), String> {
    let payload = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(url)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "text/event-stream, application/json");
    for (k, v) in headers {
        let name =
            HeaderName::from_bytes(k.as_bytes()).map_err(|e| format!("invalid header {k}: {e}"))?;
        let val = HeaderValue::from_str(v).map_err(|e| format!("invalid header value: {e}"))?;
        builder = builder.header(name, val);
    }
    let req = builder
        .body(Full::new(Bytes::from(payload)))
        .map_err(|e| format!("failed to build request for {url}: {e}"))?;

    let client = build_backend_client();
    let dur = Duration::from_secs_f64(timeout_s.max(0.1));
    let resp = tokio::time::timeout(dur, client.request(req))
        .await
        .map_err(|_| format!("request to {url} timed out after {timeout_s:.1}s"))?
        .map_err(|e| format!("request to {url} failed: {e}"))?;

    let status = resp.status().as_u16();
    let resp_headers = resp.headers().clone();
    let is_sse = status < 400
        && resp_headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));

    if is_sse {
        let mut stream = resp.into_body().into_data_stream();
        let mut buf = BytesMut::new();
        let mut acc = SseAccumulator::default();
        loop {
            let next = tokio::time::timeout(dur, stream.next())
                .await
                .map_err(|_| format!("reading stream from {url} timed out"))?;
            match next {
                Some(Ok(chunk)) => {
                    buf.extend_from_slice(&chunk);
                    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                        let line_bytes = buf.split_to(pos + 1);
                        let line = String::from_utf8_lossy(&line_bytes);
                        if acc.feed_line(&line) {
                            return Ok((status, acc.into_value(), resp_headers));
                        }
                    }
                }
                Some(Err(e)) => return Err(format!("reading stream from {url} failed: {e}")),
                None => {
                    if !buf.is_empty() {
                        let tail = String::from_utf8_lossy(&buf);
                        let _ = acc.feed_line(&tail);
                    }
                    return Ok((status, acc.into_value(), resp_headers));
                }
            }
        }
    }

    let raw = tokio::time::timeout(dur, resp.into_body().collect())
        .await
        .map_err(|_| format!("reading body from {url} timed out"))?
        .map_err(|e| format!("reading body from {url} failed: {e}"))?
        .to_bytes();
    let text = String::from_utf8_lossy(&raw);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok((status, Value::Object(serde_json::Map::new()), resp_headers));
    }
    if status < 400 && trimmed.starts_with("data:") {
        let mut acc = SseAccumulator::default();
        for line in trimmed.lines() {
            if acc.feed_line(line) {
                break;
            }
        }
        return Ok((status, acc.into_value(), resp_headers));
    }
    let parsed = serde_json::from_str(trimmed)
        .map_err(|e| format!("invalid JSON from {url} (HTTP {status}): {e}"))?;
    Ok((status, parsed, resp_headers))
}

/// Run the `--on-done` shell command after `llm-ask` finishes (issue #34).
pub(crate) fn run_on_done(hook: &str, status_label: &str, model: &str, task_id: &str) {
    #[cfg(unix)]
    let mut c = {
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg(hook);
        cmd
    };
    #[cfg(windows)]
    let mut c = {
        let mut cmd = std::process::Command::new("cmd");
        use std::os::windows::process::CommandExt;
        cmd.arg("/C").raw_arg(format!("\"{hook}\""));
        cmd
    };
    c.env("LOCAILITY_TASK_STATUS", status_label)
        .env("LOCAILITY_MODEL", model)
        .env("LOCAILITY_TASK_ID", task_id);
    match c.spawn() {
        Ok(mut child) => {
            if let Ok(st) = child.wait() {
                if !st.success() {
                    eprintln!("llm-ask: --on-done hook exited {st}");
                }
            }
        }
        Err(e) => eprintln!("llm-ask: --on-done hook failed to start: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use axum::{Json, Router};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn collects_sse_content_reasoning_usage_and_json_fallback() {
        let app = Router::new()
            .route(
                "/sse",
                post(|| async {
                    let body = concat!(
                        ": keepalive\n\n",
                        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"plan \"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"reasoning\":\"more\"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"hello \"}}]}\n\n",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":4}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    ([(CONTENT_TYPE, "text/event-stream")], body)
                }),
            )
            .route(
                "/sse-err",
                post(|| async {
                    let body = "data: {\"error\":{\"message\":\"node dropped\",\"code\":\"node_unavailable\"}}\n\n";
                    ([(CONTENT_TYPE, "text/event-stream")], body)
                }),
            )
            .route(
                "/json",
                post(|| async {
                    Json(json!({
                        "choices": [{"message": {"content": "plain json"}}],
                        "usage": {"prompt_tokens": 2, "completion_tokens": 2}
                    }))
                    .into_response()
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (st, val, _) = post_chat_stream_or_json(&format!("{base}/sse"), &[], &json!({}), 5.0)
            .await
            .unwrap();
        assert_eq!(st, 200);
        assert_eq!(
            val["choices"][0]["message"]["content"],
            json!("hello world")
        );
        assert_eq!(
            val["choices"][0]["message"]["reasoning_content"],
            json!("plan more")
        );
        assert_eq!(val["choices"][0]["finish_reason"], json!("stop"));
        assert_eq!(val["usage"]["completion_tokens"], json!(4));

        let (st_err, err_val, _) =
            post_chat_stream_or_json(&format!("{base}/sse-err"), &[], &json!({}), 5.0)
                .await
                .unwrap();
        assert_eq!(st_err, 200);
        assert_eq!(err_val["error"]["code"], json!("node_unavailable"));

        let (st_json, j_val, _) =
            post_chat_stream_or_json(&format!("{base}/json"), &[], &json!({}), 5.0)
                .await
                .unwrap();
        assert_eq!(st_json, 200);
        assert_eq!(
            j_val["choices"][0]["message"]["content"],
            json!("plain json")
        );

        handle.abort();
    }
}
