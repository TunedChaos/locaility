// crates/locaility-cli/src/bench/cloud_http.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Streaming SSE and JSON HTTP helpers backed by `curl -sS -N -K -` with
//! request headers fed strictly over `stdin` so cloud API keys never appear in
//! process `argv` or `/proc/<pid>/cmdline`.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::kit::SecureTempDir;

fn escape_curl_quoted(raw: &str) -> Result<String, String> {
    if raw.contains('\r') || raw.contains('\n') {
        return Err("CR/LF forbidden in curl config field".into());
    }
    Ok(raw.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Format a `curl -K -` stdin configuration document.
pub fn format_curl_config(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body_path: Option<&Path>,
    dump_headers_path: Option<&Path>,
) -> Result<String, String> {
    let mut cfg = String::new();
    cfg.push_str(&format!("url = \"{}\"\n", escape_curl_quoted(url)?));
    cfg.push_str(&format!("request = \"{}\"\n", escape_curl_quoted(method)?));
    for (k, v) in headers {
        let line = format!("{k}: {v}");
        cfg.push_str(&format!("header = \"{}\"\n", escape_curl_quoted(&line)?));
    }
    if let Some(bp) = body_path {
        let p = bp.to_string_lossy();
        cfg.push_str(&format!("data-binary = \"@{}\"\n", escape_curl_quoted(&p)?));
    }
    if let Some(hp) = dump_headers_path {
        let p = hp.to_string_lossy();
        cfg.push_str(&format!("dump-header = \"{}\"\n", escape_curl_quoted(&p)?));
    }
    Ok(cfg)
}

fn parse_dumped_headers(raw: &str) -> (u16, HashMap<String, String>) {
    let mut status = 0u16;
    let mut map = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.starts_with("HTTP/") {
            if let Some(code_str) = trimmed.split_whitespace().nth(1) {
                if let Ok(code) = code_str.parse::<u16>() {
                    status = code;
                    map.clear();
                }
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    (status, map)
}

pub struct SseResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub raw_error_body: String,
    pub wall_ms: f64,
}

/// Execute a streaming SSE POST/GET via `curl -K -` with 3-attempt retry on
/// transient `429`, `503`, `529`, and mid-stream transport drops. Buffers events
/// per attempt so retried partial streams never pollute `on_event`.
pub fn stream_sse_with_retry<F>(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body_bytes: Option<&[u8]>,
    timeout_s: u32,
    mut on_event: F,
) -> Result<SseResponse, String>
where
    F: FnMut(&str, &str, f64),
{
    let tmp = SecureTempDir::new("locaility-curl-req")?;
    let body_path = match body_bytes {
        Some(b) => {
            let p = tmp.path.join("body.json");
            fs::write(&p, b).map_err(|e| format!("cannot write temp request body: {e}"))?;
            Some(p)
        }
        None => None,
    };
    let hdr_path = tmp.path.join("headers.txt");

    let max_attempts = 3usize;
    let mut last_err = String::new();
    for attempt in 1..=max_attempts {
        let _ = fs::remove_file(&hdr_path);
        let cfg_doc =
            format_curl_config(url, method, headers, body_path.as_deref(), Some(&hdr_path))?;

        let mut cmd = Command::new("curl");
        cmd.args(["-sS", "-N", "--max-time", &timeout_s.to_string()]);
        if url.starts_with("https://") {
            cmd.args(["--proto", "=https", "--tlsv1.2"]);
        }
        cmd.args(["-K", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let t_start = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                last_err = format!("failed to spawn curl: {e}");
                if attempt < max_attempts {
                    thread::sleep(Duration::from_millis((attempt as u64) * 200));
                    continue;
                }
                return Err(last_err);
            }
        };

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(cfg_doc.as_bytes());
        }

        let stdout = child.stdout.take().ok_or("missing curl stdout")?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut event_name = String::new();
        let mut non_sse_buf = String::new();
        let mut events: Vec<(String, String, f64)> = Vec::new();
        let mut read_err: Option<String> = None;

        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let elapsed_ms = t_start.elapsed().as_secs_f64() * 1000.0;
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        event_name.clear();
                        continue;
                    }
                    if let Some(ev) = trimmed.strip_prefix("event:") {
                        event_name = ev.trim().to_string();
                        continue;
                    }
                    if let Some(data) = trimmed.strip_prefix("data:") {
                        let d = data.trim();
                        if !d.is_empty() && d != "[DONE]" {
                            events.push((event_name.clone(), d.to_string(), elapsed_ms));
                        }
                        continue;
                    }
                    if non_sse_buf.len() < 4096 {
                        if !non_sse_buf.is_empty() {
                            non_sse_buf.push('\n');
                        }
                        non_sse_buf.push_str(trimmed);
                    }
                }
                Err(e) => {
                    read_err = Some(format!("read error: {e}"));
                    break;
                }
            }
        }

        let out = child
            .wait_with_output()
            .map_err(|e| format!("curl wait failed: {e}"))?;
        let wall_ms = t_start.elapsed().as_secs_f64() * 1000.0;
        let hdr_raw = fs::read_to_string(&hdr_path).unwrap_or_default();
        let (status, resp_headers) = parse_dumped_headers(&hdr_raw);

        let transport_failed = read_err.is_some()
            || (!out.status.success() && (status == 0 || (200..300).contains(&status)));
        if transport_failed {
            let stderr_msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
            last_err = read_err.unwrap_or_else(|| {
                if !stderr_msg.is_empty() {
                    stderr_msg
                } else {
                    format!("curl exited with {} (HTTP {status})", out.status)
                }
            });
            if attempt < max_attempts {
                thread::sleep(Duration::from_millis((attempt as u64) * 200));
                continue;
            }
            return Err(last_err);
        }

        if matches!(status, 429 | 503 | 529) && attempt < max_attempts {
            thread::sleep(Duration::from_millis((attempt as u64) * 300));
            continue;
        }

        for (ev, d, ms) in events {
            on_event(&ev, &d, ms);
        }
        return Ok(SseResponse {
            status,
            headers: resp_headers,
            raw_error_body: non_sse_buf,
            wall_ms,
        });
    }
    Err(last_err)
}

/// Simple non-streaming JSON HTTP call with stdin-passed headers.
pub fn request_json(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: Option<&Value>,
    timeout_s: u32,
) -> Result<(u16, String), String> {
    let tmp = SecureTempDir::new("locaility-curl-req")?;
    let body_path = match body {
        Some(b) => {
            let p = tmp.path.join("body.json");
            fs::write(&p, serde_json::to_vec(b).unwrap_or_default())
                .map_err(|e| format!("cannot write temp request body: {e}"))?;
            Some(p)
        }
        None => None,
    };
    let hdr_path = tmp.path.join("headers.txt");
    let cfg_doc = format_curl_config(url, method, headers, body_path.as_deref(), Some(&hdr_path))?;
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "--max-time", &timeout_s.to_string()]);
    if url.starts_with("https://") {
        cmd.args(["--proto", "=https", "--tlsv1.2"]);
    }
    let mut child = cmd
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(cfg_doc.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("curl wait failed: {e}"))?;
    let hdr_raw = fs::read_to_string(&hdr_path).unwrap_or_default();
    let (status, _) = parse_dumped_headers(&hdr_raw);
    if !out.status.success() && (status == 0 || (200..300).contains(&status)) {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("curl exited with {} (HTTP {status})", out.status)
        } else {
            err
        });
    }
    Ok((status, String::from_utf8_lossy(&out.stdout).into_owned()))
}

pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn truncate_utf8_and_sse_retry_isolation_and_midstream_abort() {
        let multi = format!("err: {}", "\u{00e9}".repeat(220));
        let cut300 = truncate_utf8(&multi, 300);
        assert!(cut300.len() <= 300);
        let cut301 = truncate_utf8(&multi, 301);
        assert!(cut301.len() <= 301);

        // Retry isolation: attempt 1 emits a frame before 503; attempt 2 succeeds with 200.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let srv = thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut req = [0u8; 2048];
                let _ = s.read(&mut req);
                let n = hits_bg.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    let body = "data: {\"stale\":true}\n\n";
                    let resp = format!(
                        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                } else {
                    let body = "data: {\"ok\":true}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                }
            }
        });
        let mut seen = Vec::new();
        let resp = stream_sse_with_retry(
            &format!("http://127.0.0.1:{port}/v1/chat/completions"),
            "POST",
            &[],
            Some(b"{}"),
            10,
            |_ev, data, _ms| seen.push(data.to_string()),
        )
        .expect("retry should succeed");
        srv.join().unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(
            seen,
            vec!["{\"ok\":true}".to_string()],
            "retried 503 attempt leaked stale SSE frame into caller accumulator"
        );

        // Mid-stream abort after HTTP 200 headers (Content-Length mismatch -> curl exit 18) must return Err!
        let l2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let p2 = l2.local_addr().unwrap().port();
        let srv2 = thread::spawn(move || {
            for _ in 0..3 {
                if let Ok((mut s, _)) = l2.accept() {
                    let mut req = [0u8; 2048];
                    let _ = s.read(&mut req);
                    let _ = s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 9999\r\nConnection: close\r\n\r\ndata: {\"partial\":1}\n\n",
                    );
                }
            }
        });
        let bad = stream_sse_with_retry(
            &format!("http://127.0.0.1:{p2}/v1/chat/completions"),
            "POST",
            &[],
            Some(b"{}"),
            5,
            |_ev, _data, _ms| {},
        );
        let _ = srv2.join();
        assert!(
            bad.is_err(),
            "mid-stream truncated HTTP 200 response must fail closed instead of scoring partial output"
        );
    }
}
