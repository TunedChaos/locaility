// gateway/src/http_client.rs
//! Shared lightweight HTTP/1.1 JSON client built on hyper-util (zero new crates).

use std::time::Duration;

use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderName, HeaderValue, Method, Request};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use serde_json::Value;

use crate::state::build_backend_client;

/// Perform an HTTP JSON request with timeout and return `(status_code, json_value)`.
pub async fn http_json(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&Value>,
    timeout_s: f64,
) -> Result<(u16, Value), String> {
    let parsed_method = Method::from_bytes(method.as_bytes())
        .map_err(|e| format!("invalid method {method}: {e}"))?;
    let payload = match body {
        Some(v) => Bytes::from(serde_json::to_vec(v).map_err(|e| e.to_string())?),
        None => Bytes::new(),
    };
    let mut builder = Request::builder().method(parsed_method).uri(url);
    builder = builder.header(CONTENT_TYPE, "application/json");
    for (k, v) in headers {
        let name =
            HeaderName::from_bytes(k.as_bytes()).map_err(|e| format!("invalid header {k}: {e}"))?;
        let val = HeaderValue::from_str(v).map_err(|e| format!("invalid header value: {e}"))?;
        builder = builder.header(name, val);
    }
    let req = builder
        .body(Full::new(payload))
        .map_err(|e| format!("failed to build request for {url}: {e}"))?;

    let client = build_backend_client();
    let dur = Duration::from_secs_f64(timeout_s.max(0.1));
    let resp = tokio::time::timeout(dur, client.request(req))
        .await
        .map_err(|_| format!("request to {url} timed out after {timeout_s:.1}s"))?
        .map_err(|e| format!("request to {url} failed: {e}"))?;

    let status = resp.status().as_u16();
    let raw = tokio::time::timeout(dur, resp.into_body().collect())
        .await
        .map_err(|_| format!("reading body from {url} timed out"))?
        .map_err(|e| format!("reading body from {url} failed: {e}"))?
        .to_bytes();

    let text = String::from_utf8_lossy(&raw);
    let parsed = if text.trim().is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        serde_json::from_str(&text)
            .map_err(|e| format!("invalid JSON from {url} (HTTP {status}): {e}"))?
    };
    Ok((status, parsed))
}

pub async fn get_json(
    url: &str,
    headers: &[(&str, String)],
    timeout_s: f64,
) -> Result<(u16, Value), String> {
    http_json("GET", url, headers, None, timeout_s).await
}

pub async fn post_json(
    url: &str,
    headers: &[(&str, String)],
    body: &Value,
    timeout_s: f64,
) -> Result<(u16, Value), String> {
    http_json("POST", url, headers, Some(body), timeout_s).await
}

/// POST JSON to a webhook URL (returns HTTP status code; response body need not be JSON).
/// Uses hyper-util for `http://` and falls back to `curl` for `https://`.
pub async fn post_webhook(
    url: &str,
    headers: &[(&str, String)],
    body: &Value,
    timeout_s: f64,
) -> Result<u16, String> {
    if url.starts_with("https://") {
        let payload = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        let url_s = url.to_string();
        let hdrs: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect();
        let timeout_arg = format!("{:.0}", timeout_s.max(1.0));
        return tokio::task::spawn_blocking(move || {
            use std::io::Write;
            let mut cmd = std::process::Command::new("curl");
            cmd.arg("-sS")
                .arg("-o")
                .arg(if cfg!(windows) { "NUL" } else { "/dev/null" })
                .arg("-w")
                .arg("%{http_code}")
                .arg("-X")
                .arg("POST")
                .arg("-H")
                .arg("Content-Type: application/json")
                .arg("--max-time")
                .arg(&timeout_arg);
            for (k, v) in &hdrs {
                cmd.arg("-H").arg(format!("{k}: {v}"));
            }
            cmd.arg("--data-binary").arg("@-").arg(&url_s);
            cmd.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("curl failed for https webhook {url_s}: {e}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(&payload);
            }
            let out = child
                .wait_with_output()
                .map_err(|e| format!("webhook curl error for {url_s}: {e}"))?;
            let code_str = String::from_utf8_lossy(&out.stdout);
            let code = code_str.trim().parse::<u16>().unwrap_or(0);
            if !out.status.success() && code == 0 {
                let err = String::from_utf8_lossy(&out.stderr);
                return Err(format!("webhook curl failed: {}", err.trim()));
            }
            Ok(code)
        })
        .await
        .map_err(|e| format!("webhook task failed: {e}"))?;
    }

    let payload = Bytes::from(serde_json::to_vec(body).map_err(|e| e.to_string())?);
    let mut builder = Request::builder().method(Method::POST).uri(url);
    builder = builder.header(CONTENT_TYPE, "application/json");
    for (k, v) in headers {
        let name =
            HeaderName::from_bytes(k.as_bytes()).map_err(|e| format!("invalid header {k}: {e}"))?;
        let val = HeaderValue::from_str(v).map_err(|e| format!("invalid header value: {e}"))?;
        builder = builder.header(name, val);
    }
    let req = builder
        .body(Full::new(payload))
        .map_err(|e| format!("failed to build webhook request for {url}: {e}"))?;
    let client = build_backend_client();
    let dur = Duration::from_secs_f64(timeout_s.max(0.1));
    let resp = tokio::time::timeout(dur, client.request(req))
        .await
        .map_err(|_| format!("webhook {url} timed out after {timeout_s:.1}s"))?
        .map_err(|e| format!("webhook {url} failed: {e}"))?;
    Ok(resp.status().as_u16())
}

/// Blocking HTTPS GET JSON via `curl` (retries once on transient/5xx error, zero TLS crates).
pub fn get_https_json(url: &str, user_agent: &str, timeout_s: f64) -> Result<Value, String> {
    let timeout_arg = format!("{:.0}", timeout_s.max(1.0));
    let mut last_err = String::new();
    for _ in 0..2 {
        let out = std::process::Command::new("curl")
            .args([
                "-sS",
                "-L",
                "-H",
                &format!("User-Agent: {user_agent}"),
                "--max-time",
                &timeout_arg,
                "-w",
                "\n%{http_code}",
                url,
            ])
            .output();
        let Ok(out) = out else {
            last_err = "failed to run curl".to_string();
            continue;
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        let (body, code_str) = match stdout.rsplit_once('\n') {
            Some((b, c)) => (b, c.trim()),
            None => (stdout.as_ref(), ""),
        };
        let status = code_str.parse::<u16>().unwrap_or(0);
        if !out.status.success() && status == 0 {
            let err = String::from_utf8_lossy(&out.stderr);
            last_err = err.trim().to_string();
            continue;
        }
        if status >= 400 {
            last_err = format!("HTTP {status}");
            if (400..500).contains(&status) {
                break;
            }
            continue;
        }
        match serde_json::from_str::<Value>(body) {
            Ok(v) => return Ok(v),
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("HF API request failed: {last_err}"))
}

/// Build standard bearer headers if an env var is non-empty. When the env var
/// holds a comma-separated token list (rotation), only the FIRST non-empty
/// token is sent as the outgoing bearer; the worker accepts any of them.
pub fn bearer_headers(token_env: &str) -> Vec<(&'static str, String)> {
    let tok = std::env::var(token_env).unwrap_or_default();
    match crate::node::parse_tokens(&tok).into_iter().next() {
        Some(first) => vec![("Authorization", format!("Bearer {first}"))],
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_headers_reads_env() {
        let _lock = crate::kit::test_env::lock_env();
        let var = "LOCAILITY_TEST_HTTP_BEARER";
        {
            let _none = crate::kit::test_env::EnvGuard::remove(var);
            assert!(bearer_headers(var).is_empty());
        }
        {
            let _tok = crate::kit::test_env::EnvGuard::set(var, "tok123");
            assert_eq!(
                bearer_headers(var),
                vec![("Authorization", "Bearer tok123".to_string())]
            );
        }
    }
}
