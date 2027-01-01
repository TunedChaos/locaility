// gateway/src/bench/cloud_http.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Streaming SSE and JSON HTTP helpers backed by `curl -sS -N -K -` with
//! request headers fed strictly over `stdin` so cloud API keys never appear in
//! process `argv` or `/proc/<pid>/cmdline`.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

static REQ_SEQ: AtomicU64 = AtomicU64::new(1);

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

struct TempReqFiles {
    dir: std::path::PathBuf,
}

impl TempReqFiles {
    fn new() -> Result<Self, String> {
        let seq = REQ_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("locaility-curl-req-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create temp req dir: {e}"))?;
        Ok(Self { dir })
    }
}

impl Drop for TempReqFiles {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub struct SseResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub raw_error_body: String,
    pub wall_ms: f64,
}

/// Execute a streaming SSE POST/GET via `curl -K -` with 3-attempt retry on
/// transient `429`, `503`, and `529` responses. Invokes `on_event(event_name, data, elapsed_ms)`
/// incrementally as SSE lines arrive.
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
    let tmp = TempReqFiles::new()?;
    let body_path = body_bytes.map(|b| {
        let p = tmp.dir.join("body.json");
        let _ = fs::write(&p, b);
        p
    });
    let hdr_path = tmp.dir.join("headers.txt");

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
                            on_event(&event_name, d, elapsed_ms);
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
                    last_err = format!("read error: {e}");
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

        if status == 0 && !out.status.success() {
            last_err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if attempt < max_attempts {
                thread::sleep(Duration::from_millis((attempt as u64) * 200));
                continue;
            }
            return Err(if last_err.is_empty() {
                "HTTP request failed".into()
            } else {
                last_err
            });
        }

        if matches!(status, 429 | 503 | 529) && attempt < max_attempts {
            thread::sleep(Duration::from_millis((attempt as u64) * 300));
            continue;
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
    let tmp = TempReqFiles::new()?;
    let body_path = body.map(|b| {
        let p = tmp.dir.join("body.json");
        let _ = fs::write(&p, serde_json::to_vec(b).unwrap_or_default());
        p
    });
    let hdr_path = tmp.dir.join("headers.txt");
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
    if status == 0 && !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok((status, String::from_utf8_lossy(&out.stdout).into_owned()))
}
