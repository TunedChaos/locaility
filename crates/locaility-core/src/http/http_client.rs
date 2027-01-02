// crates/locaility-core/src/http/http_client.rs
//! Shared lightweight HTTP/1.1 JSON client built on hyper-util (zero new crates).

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderName, HeaderValue, Method, Request};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::Value;

pub type LanHttpFuture =
    Pin<Box<dyn Future<Output = Result<(u16, Vec<u8>, axum::http::HeaderMap), String>> + Send>>;

pub type LanHttpHandlerFn = fn(
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    payload: Vec<u8>,
    content_type: Option<String>,
    timeout_s: f64,
    expected_fingerprint: String,
) -> LanHttpFuture;

static LAN_HTTP_HANDLER: OnceLock<LanHttpHandlerFn> = OnceLock::new();
static LAN_PINS: OnceLock<RwLock<BTreeMap<String, String>>> = OnceLock::new();

fn lan_pin_map() -> &'static RwLock<BTreeMap<String, String>> {
    LAN_PINS.get_or_init(|| RwLock::new(BTreeMap::new()))
}

fn normalize_lan_authority(url_or_authority: &str) -> String {
    let trimmed = url_or_authority.trim().to_ascii_lowercase();
    let rest = trimmed.strip_prefix("lan://").unwrap_or(&trimmed);
    rest.split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .to_string()
}

pub fn register_lan_http_handler(handler: LanHttpHandlerFn) {
    let _ = LAN_HTTP_HANDLER.set(handler);
}

pub fn register_lan_endpoint_fingerprint(url_or_authority: &str, fingerprint: &str) {
    let key = normalize_lan_authority(url_or_authority);
    if key.is_empty() || fingerprint.trim().is_empty() {
        return;
    }
    let mut map = lan_pin_map().write().unwrap_or_else(|e| e.into_inner());
    map.insert(key, fingerprint.trim().to_string());
}

pub fn unregister_lan_endpoint_fingerprint(url_or_authority: &str) {
    let key = normalize_lan_authority(url_or_authority);
    if key.is_empty() {
        return;
    }
    let mut map = lan_pin_map().write().unwrap_or_else(|e| e.into_inner());
    map.remove(&key);
}

pub fn lookup_lan_endpoint_fingerprint(url: &str) -> String {
    let key = normalize_lan_authority(url);
    let map = lan_pin_map().read().unwrap_or_else(|e| e.into_inner());
    map.get(&key).cloned().unwrap_or_default()
}

async fn call_lan_transport(
    method: &str,
    url: &str,
    headers: Vec<(String, String)>,
    payload: Vec<u8>,
    content_type: Option<&str>,
    timeout_s: f64,
) -> Result<(u16, Vec<u8>, axum::http::HeaderMap), String> {
    let Some(handler) = LAN_HTTP_HANDLER.get().copied() else {
        return Err("lan:// encrypted transport handler is not registered".to_string());
    };
    let expected_fp = lookup_lan_endpoint_fingerprint(url);
    handler(
        method.to_string(),
        url.to_string(),
        headers,
        payload,
        content_type.map(str::to_string),
        timeout_s,
        expected_fp,
    )
    .await
}

/// The type of the shared backend HTTP client.
pub type BackendClient = Client<HttpConnector, Full<Bytes>>;

/// Build the reusable backend HTTP client (spec 3.4).
pub fn build_backend_client() -> BackendClient {
    Client::builder(TokioExecutor::new()).build_http()
}

/// Perform an HTTP JSON request with timeout and return `(status_code, json_value)`.
pub async fn http_json(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&Value>,
    timeout_s: f64,
) -> Result<(u16, Value), String> {
    let payload = match body {
        Some(v) => serde_json::to_vec(v).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    http_json_bytes(method, url, headers, payload, timeout_s).await
}

/// Same as `http_json` but with an already-serialized payload, so request
/// signing (issue #5) can sign the exact bytes that go on the wire.
pub async fn http_json_bytes(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    payload: Vec<u8>,
    timeout_s: f64,
) -> Result<(u16, Value), String> {
    let (status, parsed, _) =
        http_json_bytes_with_headers(method, url, headers, payload, timeout_s).await?;
    Ok((status, parsed))
}

/// Like `http_json_bytes`, also returning the HTTP response headers (used to
/// inspect `X-LOCAILITY-Cancelled` / `X-LOCAILITY-Do-Not-Retry`, issue #46).
pub async fn http_json_bytes_with_headers(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    payload: Vec<u8>,
    timeout_s: f64,
) -> Result<(u16, Value, axum::http::HeaderMap), String> {
    if url.to_ascii_lowercase().starts_with("lan://") {
        let owned: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect();
        let (status, raw, resp_headers) = call_lan_transport(
            method,
            url,
            owned,
            payload,
            Some("application/json"),
            timeout_s,
        )
        .await?;
        let text = String::from_utf8_lossy(&raw);
        let parsed = if text.trim().is_empty() {
            Value::Object(serde_json::Map::new())
        } else {
            serde_json::from_str(&text)
                .map_err(|e| format!("invalid JSON from {url} (HTTP {status}): {e}"))?
        };
        return Ok((status, parsed, resp_headers));
    }
    let parsed_method = Method::from_bytes(method.as_bytes())
        .map_err(|e| format!("invalid method {method}: {e}"))?;
    let payload = Bytes::from(payload);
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
    let resp_headers = resp.headers().clone();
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
    Ok((status, parsed, resp_headers))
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

/// Detect whether a gateway response represents a user-cancelled queued prompt
/// (issue #46). Returns `Some(cancel_reason)` when non-retryable cancellation
/// is signaled via status 410, `X-LOCAILITY-Cancelled`, or JSON error fields.
pub fn cancelled_prompt_reason(
    status: u16,
    headers: &axum::http::HeaderMap,
    body: &Value,
) -> Option<String> {
    let hdr_cancelled = headers
        .get("x-locaility-cancelled")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.eq_ignore_ascii_case("true"));
    let body_cancelled = body.pointer("/error/code").and_then(Value::as_str)
        == Some("prompt_cancelled_by_user")
        || body
            .pointer("/error/do_not_resubmit")
            .and_then(Value::as_bool)
            == Some(true);
    if !(status == 410 || hdr_cancelled || body_cancelled) {
        return None;
    }
    let reason = headers
        .get("x-locaility-cancel-reason")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            body.pointer("/error/cancel_reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("user_cancelled");
    Some(reason.to_string())
}

/// POST JSON to a webhook URL (returns HTTP status code; response body need not be JSON).
/// Uses hyper-util for `http://` and falls back to `curl` for `https://`.
pub async fn post_webhook(
    url: &str,
    headers: &[(&str, String)],
    body: &Value,
    timeout_s: f64,
) -> Result<u16, String> {
    if url.to_ascii_lowercase().starts_with("lan://") {
        let payload = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        let owned: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect();
        let (status, _, _) = call_lan_transport(
            "POST",
            url,
            owned,
            payload,
            Some("application/json"),
            timeout_s,
        )
        .await?;
        return Ok(status);
    }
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

/// Temporary curl config file (0600 on Unix) so sensitive headers never
/// appear in the process command line. Removed on drop.
struct CurlConfigFile {
    path: std::path::PathBuf,
}

impl CurlConfigFile {
    fn new(lines: &[String]) -> Result<Self, String> {
        let path = std::env::temp_dir().join(format!(
            "locaility-curl-{}-{}.conf",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::write(&path, lines.join("\n").into_bytes())
            .map_err(|e| format!("writing curl config failed: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(Self { path })
    }
}

impl Drop for CurlConfigFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// JSON request with a pre-serialized payload and optional CA bundle for
/// private-CA https nodes (issue #5). `http://` goes through hyper as usual;
/// `https://` falls back to curl (zero TLS crates, matching post_webhook)
/// with all headers passed through a 0600 temporary curl config file so
/// tokens never leak into the process command line. The payload bytes are
/// sent exactly as given, matching what request signing covered. When
/// `ca_cert` is None, curl uses the system trust store.
pub async fn http_json_ca(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    payload: Vec<u8>,
    timeout_s: f64,
    ca_cert: Option<&str>,
) -> Result<(u16, Value), String> {
    if url.starts_with("https://") {
        return http_json_curl(method, url, headers, payload, timeout_s, ca_cert).await;
    }
    let refs: Vec<(&str, String)> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    http_json_bytes(method, url, &refs, payload, timeout_s).await
}

/// curl-based JSON request using a 0600 config file for headers (issue #5).
async fn http_json_curl(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    payload: Vec<u8>,
    timeout_s: f64,
    ca_cert: Option<&str>,
) -> Result<(u16, Value), String> {
    let mut cfg_lines = vec![
        format!(
            "url = \"{}\"",
            url.replace('\\', "\\\\").replace('"', "\\\"")
        ),
        format!("request = \"{}\"", method.to_ascii_uppercase()),
        "header = \"Content-Type: application/json\"".to_string(),
    ];
    for (k, v) in headers {
        let safe_v = v.replace('\\', "\\\\").replace('"', "\\\"");
        cfg_lines.push(format!("header = \"{}: {}\"", k, safe_v));
    }
    if let Some(ca) = ca_cert.map(str::trim).filter(|s| !s.is_empty()) {
        cfg_lines.push(format!(
            "cacert = \"{}\"",
            ca.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    cfg_lines.push(format!("max-time = {:.0}", timeout_s.max(1.0)));
    if method.eq_ignore_ascii_case("POST") {
        cfg_lines.push("data-binary = \"@-\"".to_string());
    }
    let cfg = CurlConfigFile::new(&cfg_lines)?;
    let cfg_path = cfg.path.clone();
    let url_s = url.to_string();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut cmd = std::process::Command::new("curl");
        cmd.arg("-sS")
            .arg("-K")
            .arg(&cfg_path)
            .arg("-w")
            .arg("\n%{http_code}");
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("curl failed for {url_s}: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&payload);
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("curl error for {url_s}: {e}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let (body_text, code_str) = match stdout.rsplit_once('\n') {
            Some((b, c)) => (b, c.trim().to_string()),
            None => (stdout.as_str(), String::new()),
        };
        let status = code_str.parse::<u16>().unwrap_or(0);
        if !out.status.success() && status == 0 {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("curl failed for {url_s}: {}", err.trim()));
        }
        let parsed = if body_text.trim().is_empty() {
            Value::Object(serde_json::Map::new())
        } else {
            serde_json::from_str(body_text)
                .map_err(|e| format!("invalid JSON from {url_s} (HTTP {status}): {e}"))?
        };
        Ok((status, parsed))
    })
    .await
    .map_err(|e| format!("curl task failed: {e}"))?
}

/// Binary-safe HTTP/HTTPS request with optional CA bundle and custom
/// `Content-Type` (used for LAN model export/stage in issue #48).
/// Returns `(status_code, response_bytes, response_headers)`.
pub async fn http_raw_ca(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    payload: Vec<u8>,
    content_type: Option<&str>,
    timeout_s: f64,
    ca_cert: Option<&str>,
) -> Result<(u16, Vec<u8>, axum::http::HeaderMap), String> {
    if url.to_ascii_lowercase().starts_with("lan://") {
        return call_lan_transport(
            method,
            url,
            headers.to_vec(),
            payload,
            content_type,
            timeout_s,
        )
        .await;
    }
    if url.starts_with("https://") {
        let mut cfg_lines = vec![
            format!(
                "url = \"{}\"",
                url.replace('\\', "\\\\").replace('"', "\\\"")
            ),
            format!("request = \"{}\"", method.to_ascii_uppercase()),
        ];
        if let Some(ct) = content_type {
            cfg_lines.push(format!("header = \"Content-Type: {ct}\""));
        }
        for (k, v) in headers {
            let safe_v = v.replace('\\', "\\\\").replace('"', "\\\"");
            cfg_lines.push(format!("header = \"{k}: {safe_v}\""));
        }
        if let Some(ca) = ca_cert.map(str::trim).filter(|s| !s.is_empty()) {
            cfg_lines.push(format!(
                "cacert = \"{}\"",
                ca.replace('\\', "\\\\").replace('"', "\\\"")
            ));
        }
        cfg_lines.push(format!("max-time = {:.0}", timeout_s.max(1.0)));
        if matches!(
            method.to_ascii_uppercase().as_str(),
            "POST" | "PUT" | "PATCH"
        ) {
            cfg_lines.push("data-binary = \"@-\"".to_string());
        }
        let cfg = CurlConfigFile::new(&cfg_lines)?;
        let cfg_path = cfg.path.clone();
        let hdr_dump_path = std::env::temp_dir().join(format!(
            "locaility-curl-hdr-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let url_s = url.to_string();
        return tokio::task::spawn_blocking(move || {
            use std::io::Write;
            let mut cmd = std::process::Command::new("curl");
            cmd.arg("-sS")
                .arg("-K")
                .arg(&cfg_path)
                .arg("-D")
                .arg(&hdr_dump_path);
            cmd.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("curl failed for {url_s}: {e}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(&payload);
            }
            let out = child
                .wait_with_output()
                .map_err(|e| format!("curl error for {url_s}: {e}"))?;
            let raw_hdrs = std::fs::read_to_string(&hdr_dump_path).unwrap_or_default();
            let _ = std::fs::remove_file(&hdr_dump_path);
            let mut status = 0u16;
            let mut resp_headers = axum::http::HeaderMap::new();
            for line in raw_hdrs.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("HTTP/") {
                    resp_headers.clear();
                    status = rest
                        .split_whitespace()
                        .nth(1)
                        .and_then(|s| s.parse::<u16>().ok())
                        .unwrap_or(0);
                } else if let Some((k, v)) = trimmed.split_once(':') {
                    if let (Ok(name), Ok(val)) = (
                        HeaderName::from_bytes(k.trim().as_bytes()),
                        HeaderValue::from_str(v.trim()),
                    ) {
                        resp_headers.append(name, val);
                    }
                }
            }
            if !out.status.success() && status == 0 {
                let err = String::from_utf8_lossy(&out.stderr);
                return Err(format!("curl failed for {url_s}: {}", err.trim()));
            }
            Ok((status, out.stdout, resp_headers))
        })
        .await
        .map_err(|e| format!("curl task failed: {e}"))?;
    }

    let parsed_method = Method::from_bytes(method.as_bytes())
        .map_err(|e| format!("invalid method {method}: {e}"))?;
    let mut builder = Request::builder().method(parsed_method).uri(url);
    if let Some(ct) = content_type {
        builder = builder.header(CONTENT_TYPE, ct);
    }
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
    let raw = tokio::time::timeout(dur, resp.into_body().collect())
        .await
        .map_err(|_| format!("reading body from {url} timed out"))?
        .map_err(|e| format!("reading body from {url} failed: {e}"))?
        .to_bytes()
        .to_vec();
    Ok((status, raw, resp_headers))
}

/// Percent-encode a string for use in a URL query component (RFC 3986):
/// unreserved characters pass through, everything else becomes %XX.
pub fn url_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Build standard bearer headers if an env var is non-empty. When the env var
/// holds a comma-separated token list (rotation), only the FIRST non-empty
/// token is sent as the outgoing bearer; the worker accepts any of them.
pub fn bearer_headers(token_env: &str) -> Vec<(&'static str, String)> {
    let tok = std::env::var(token_env).unwrap_or_default();
    match crate::node_auth::parse_tokens(&tok).into_iter().next() {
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
