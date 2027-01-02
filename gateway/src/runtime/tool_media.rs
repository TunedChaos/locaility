// gateway/src/runtime/tool_media.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Managed OpenAI-compatible `POST /v1/3d/generations` and `POST /v1/videos/generations`
//! slot bridge (`__tool-media-serve`) for isolated Python tool virtualenvs (`runtime = "tool_venv"`),
//! keeping a persistent warm JSONL worker alive until slot eviction or `idle_timeout_s`.

#[path = "tool_media_worker.rs"]
mod worker;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::Mutex;

use super::builders::{expand_home, hf_hub_dir, resolve_hf_snapshot_dir};
use crate::config::{Config, ModelSpec};
pub(crate) use worker::create_atomic_0700_scratch_dir;
use worker::{
    detect_safe_image_ext, parse_multipart_media_input, tokenize_run_template, ParsedMediaInput,
    ScratchMediaDir, WarmMediaWorker,
};

pub const RT_TOOL_VENV: &str = "tool_venv";
const MAX_TOOL_MEDIA_BODY_BYTES: usize = 32 * 1024 * 1024;
const TOOL_MEDIA_TIMEOUT_S: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolMediaServeArgs {
    pub host: String,
    pub port: u16,
    pub model_id: String,
    pub capability: String,
    pub venv_dir: PathBuf,
    pub model_dir: PathBuf,
    pub run_template: String,
}

struct ToolMediaState {
    args: ToolMediaServeArgs,
    warm_worker: Mutex<Option<WarmMediaWorker>>,
}

pub fn is_tool_venv_downloaded(model: &ModelSpec) -> bool {
    if let Some(venv_raw) = model.preset.get("venv").and_then(Value::as_str) {
        let trimmed = venv_raw.trim();
        if !trimmed.is_empty() && !expand_home(trimmed).is_dir() {
            return false;
        }
    }
    let Some(src) = model
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return true;
    };
    if expand_home(src).exists() {
        return true;
    }
    let repo = src.split(':').next().unwrap_or("");
    repo.contains('/')
        && hf_hub_dir()
            .join(format!("models--{}", repo.replace('/', "--")))
            .is_dir()
}

fn resolve_tool_model_dir(spec: &ModelSpec, storage_dir: Option<&Path>) -> PathBuf {
    let raw = spec.source.as_deref().unwrap_or("").trim();
    if !raw.is_empty() {
        if let Some(dir) = storage_dir {
            let cand = dir.join(raw);
            if cand.exists() {
                return cand;
            }
        }
        let expanded = expand_home(raw);
        if expanded.exists() {
            return expanded;
        }
        if let Some((snap, _)) = resolve_hf_snapshot_dir(spec) {
            return snap;
        }
    }
    PathBuf::from(raw)
}

/// Build `argv` launching `locaility-gateway __tool-media-serve` as an isolated slot process.
pub fn tool_media_bridge_argv(
    gateway_exe: &Path,
    cfg: &Config,
    state_dir: &Path,
    model_name: &str,
    m: &ModelSpec,
    port: u16,
    storage_dir: Option<&Path>,
) -> Vec<String> {
    let venv_dir = m
        .preset
        .get("venv")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(expand_home)
        .unwrap_or_else(|| crate::finder::tool_recipe::tool_venv_dir(state_dir, model_name));
    let capability = m
        .preset
        .get("tool_capability")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if m.modalities.iter().any(|x| x == "video_out") {
                "video-generation"
            } else {
                "3d"
            }
        });
    let model_dir = resolve_tool_model_dir(m, storage_dir);
    let run_tpl = m
        .preset
        .get("run")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    vec![
        gateway_exe.to_string_lossy().to_string(),
        "__tool-media-serve".to_string(),
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        port.to_string(),
        "--model-id".to_string(),
        model_name.to_string(),
        "--capability".to_string(),
        capability.to_string(),
        "--venv-dir".to_string(),
        venv_dir.to_string_lossy().to_string(),
        "--model-dir".to_string(),
        model_dir.to_string_lossy().to_string(),
        "--run-template".to_string(),
        run_tpl,
    ]
}

pub fn parse_tool_media_serve_args(args: &[String]) -> Result<ToolMediaServeArgs, String> {
    let mut host = "127.0.0.1".to_string();
    let mut port: Option<u16> = None;
    let mut model_id = String::new();
    let mut capability = "3d".to_string();
    let mut venv_dir = PathBuf::new();
    let mut model_dir = PathBuf::new();
    let mut run_template = String::new();

    let mut i = 0;
    while i < args.len() {
        let next_val = |flag: &str, idx: &mut usize| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match args[i].as_str() {
            "--host" => host = next_val("--host", &mut i)?,
            "--port" => {
                let v = next_val("--port", &mut i)?;
                port = Some(
                    v.parse::<u16>()
                        .map_err(|_| format!("invalid --port '{v}'"))?,
                );
            }
            "--model-id" => model_id = next_val("--model-id", &mut i)?,
            "--capability" => capability = next_val("--capability", &mut i)?,
            "--venv-dir" => venv_dir = PathBuf::from(next_val("--venv-dir", &mut i)?),
            "--model-dir" => model_dir = PathBuf::from(next_val("--model-dir", &mut i)?),
            "--run-template" => run_template = next_val("--run-template", &mut i)?,
            other => return Err(format!("unknown __tool-media-serve flag '{other}'")),
        }
        i += 1;
    }
    let port = port.ok_or_else(|| "missing --port".to_string())?;
    if model_id.trim().is_empty() || venv_dir.as_os_str().is_empty() {
        return Err("--model-id and --venv-dir are required".to_string());
    }
    Ok(ToolMediaServeArgs {
        host,
        port,
        model_id,
        capability,
        venv_dir,
        model_dir,
        run_template,
    })
}

fn should_use_warm_worker(args: &ToolMediaServeArgs) -> bool {
    let tpl = args.run_template.trim();
    if tpl.is_empty() || tpl.starts_with("see https://") {
        return true;
    }
    if tpl.contains("{model_dir}/run.py") && !args.model_dir.join("run.py").is_file() {
        return true;
    }
    if tpl.contains("from diffusers import LTXPipeline") {
        return true;
    }
    false
}

fn media_err(status: StatusCode, msg: impl Into<String>) -> Response {
    (
        status,
        Json(json!({
            "error": {
                "message": msg.into(),
                "type": "invalid_request_error"
            }
        })),
    )
        .into_response()
}

fn parse_incoming_media_request(
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<ParsedMediaInput, Response> {
    if body.len() > MAX_TOOL_MEDIA_BODY_BYTES {
        return Err(media_err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "media request payload exceeds 32 MiB limit",
        ));
    }
    let ct = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if ct.to_ascii_lowercase().starts_with("multipart/form-data") {
        let Some(bnd) = crate::protocols::media::extract_multipart_boundary(ct) else {
            return Err(media_err(
                StatusCode::BAD_REQUEST,
                "multipart/form-data missing boundary",
            ));
        };
        return Ok(parse_multipart_media_input(body, &bnd));
    }
    let val = crate::safe_json::parse_bounded_json_object(body, MAX_TOOL_MEDIA_BODY_BYTES)
        .map_err(|e| media_err(StatusCode::BAD_REQUEST, e))?;
    Ok(ParsedMediaInput {
        prompt: val
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        format: val
            .get("format")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase()),
        response_format: val
            .get("response_format")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase()),
        frames: val.get("frames").and_then(Value::as_u64).map(|v| v as u32),
        fps: val.get("fps").and_then(Value::as_u64).map(|v| v as u32),
        image_bytes: None,
    })
}

fn find_emitted_output(path_or_dir: &Path, allowed_exts: &[&str]) -> Option<PathBuf> {
    if path_or_dir.is_file() {
        return Some(path_or_dir.to_path_buf());
    }
    let entries = fs::read_dir(path_or_dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if allowed_exts.iter().any(|w| *w == ext) {
                return Some(p);
            }
        } else if p.is_dir() {
            if let Some(sub) = find_emitted_output(&p, allowed_exts) {
                return Some(sub);
            }
        }
    }
    None
}

async fn run_custom_template(
    args: &ToolMediaServeArgs,
    input_arg: &str,
    prompt_str: &str,
    prompt_file: &Path,
    out_target: &Path,
) -> Result<(String, Option<u32>), String> {
    let raw_tokens = tokenize_run_template(&args.run_template)?;
    let venv_s = args.venv_dir.to_string_lossy().to_string();
    let model_s = args.model_dir.to_string_lossy().to_string();
    let out_s = out_target.to_string_lossy().to_string();
    let pfile_s = prompt_file.to_string_lossy().to_string();

    let mut resolved = Vec::with_capacity(raw_tokens.len());
    let mut prev_is_inline_code = false;
    for tok in raw_tokens {
        if prev_is_inline_code && (tok.contains("{prompt}") || tok.contains("{input}")) {
            return Err(
                "refusing unsafe {prompt}/{input} interpolation inside inline -c script token; pass {prompt}, {prompt_file}, or {input} as a discrete argv token"
                    .to_string(),
            );
        }
        prev_is_inline_code = matches!(tok.as_str(), "-c" | "--command" | "/c" | "-Command");
        let sub = tok
            .replace("{venv}", &venv_s)
            .replace("{model_dir}", &model_s)
            .replace("{output}", &out_s)
            .replace("{prompt_file}", &pfile_s)
            .replace("{input}", input_arg)
            .replace("{prompt}", prompt_str);
        resolved.push(sub);
    }
    let (prog, rest) = resolved
        .split_first()
        .ok_or_else(|| "empty custom tool argv".to_string())?;
    let mut cmd = Command::new(prog);
    cmd.args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch '{prog}': {e}"))?;
    let pid = child.id();
    let output = tokio::time::timeout(
        Duration::from_secs(TOOL_MEDIA_TIMEOUT_S),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| format!("tool command timed out after {TOOL_MEDIA_TIMEOUT_S}s"))?
    .map_err(|e| format!("tool command execution error: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "tool command exited {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(("run_template".to_string(), pid))
}

async fn handle_generation(
    st: Arc<ToolMediaState>,
    expected_cap: &'static str,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if st.args.capability != expected_cap {
        return media_err(
            StatusCode::BAD_REQUEST,
            format!(
                "slot model '{}' serves capability '{}', not '{expected_cap}'",
                st.args.model_id, st.args.capability
            ),
        );
    }
    let parsed = match parse_incoming_media_request(&headers, &body) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let scratch = match ScratchMediaDir::new("tool-media") {
        Ok(s) => s,
        Err(e) => return media_err(StatusCode::INTERNAL_SERVER_ERROR, e),
    };

    let (ext, content_type, allowed_exts): (&str, &str, &[&str]) = if expected_cap == "3d" {
        match parsed.format.as_deref() {
            Some("obj") => ("obj", "model/obj", &["obj", "glb", "ply"]),
            Some("ply") => ("ply", "application/octet-stream", &["ply", "glb", "obj"]),
            _ => ("glb", "model/gltf-binary", &["glb", "obj", "ply"]),
        }
    } else {
        ("mp4", "video/mp4", &["mp4", "webm"])
    };

    let input_image_path = if let Some(ref img) = parsed.image_bytes {
        let img_ext = detect_safe_image_ext(img);
        let p = scratch.path().join(format!("input.{img_ext}"));
        if let Err(e) = fs::write(&p, img) {
            return media_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("write input image: {e}"),
            );
        }
        Some(p)
    } else {
        None
    };

    let out_file = scratch.path().join(format!("output.{ext}"));
    let (engine_label, worker_pid) = if should_use_warm_worker(&st.args) {
        let req_json = json!({
            "capability": expected_cap,
            "prompt": parsed.prompt,
            "input_image": input_image_path.as_ref().map(|p| p.to_string_lossy().to_string()),
            "output_path": out_file.to_string_lossy().to_string(),
            "format": ext,
            "frames": parsed.frames,
            "fps": parsed.fps,
        });
        let mut guard = st.warm_worker.lock().await;
        if guard.as_mut().is_none_or(|w| !w.is_alive()) {
            match WarmMediaWorker::spawn(&st.args.venv_dir, expected_cap, &st.args.model_dir) {
                Ok(w) => *guard = Some(w),
                Err(e) => return media_err(StatusCode::BAD_GATEWAY, e),
            }
        }
        let worker = guard.as_mut().unwrap();
        match worker
            .execute(&req_json, Duration::from_secs(TOOL_MEDIA_TIMEOUT_S))
            .await
        {
            Ok(reply) => {
                let eng = reply
                    .get("engine")
                    .and_then(Value::as_str)
                    .unwrap_or("warm_worker")
                    .to_string();
                let pid = reply.get("pid").and_then(Value::as_u64).map(|n| n as u32);
                (eng, pid)
            }
            Err(e) => {
                *guard = None;
                return media_err(StatusCode::BAD_GATEWAY, e);
            }
        }
    } else {
        let uses_out_dir = st.args.run_template.contains("--output-dir");
        let out_target = if uses_out_dir {
            let d = scratch.path().join("out_dir");
            let _ = fs::create_dir_all(&d);
            d
        } else {
            out_file.clone()
        };
        let prompt_file = scratch.path().join("prompt.txt");
        if let Err(e) = fs::write(&prompt_file, parsed.prompt.as_bytes()) {
            return media_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("write prompt.txt: {e}"),
            );
        }
        let input_arg = input_image_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| parsed.prompt.clone());
        match run_custom_template(
            &st.args,
            &input_arg,
            &parsed.prompt,
            &prompt_file,
            &out_target,
        )
        .await
        {
            Ok(pair) => pair,
            Err(e) => return media_err(StatusCode::BAD_GATEWAY, e),
        }
    };

    let emitted = find_emitted_output(&out_file, allowed_exts)
        .or_else(|| find_emitted_output(scratch.path(), allowed_exts));
    let Some(final_path) = emitted else {
        return media_err(
            StatusCode::BAD_GATEWAY,
            format!("tool completed without emitting .{ext} output"),
        );
    };
    let out_bytes = match fs::read(&final_path) {
        Ok(b) if !b.is_empty() => b,
        _ => return media_err(StatusCode::BAD_GATEWAY, "tool emitted empty media artifact"),
    };

    let mut resp = if parsed.response_format.as_deref() == Some("b64_json") {
        let created = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let b64 = crate::licensing::sidecar::b64_encode(&out_bytes);
        Json(json!({
            "created": created,
            "model": st.args.model_id,
            "data": [{
                "b64_json": b64,
                "format": ext,
            }]
        }))
        .into_response()
    } else {
        Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, content_type)
            .body(Body::from(out_bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
    };
    if let Ok(hv) = HeaderValue::from_str(&engine_label) {
        let _ = resp.headers_mut().insert("X-LOCAILITY-Media-Engine", hv);
    }
    if let Some(pid) = worker_pid {
        if let Ok(hv) = HeaderValue::from_str(&pid.to_string()) {
            let _ = resp.headers_mut().insert("X-LOCAILITY-Worker-Pid", hv);
        }
    }
    resp
}

pub fn build_tool_media_router(args: ToolMediaServeArgs) -> Router {
    let st = Arc::new(ToolMediaState {
        args,
        warm_worker: Mutex::new(None),
    });
    Router::new()
        .route(
            "/health",
            get(|State(st): State<Arc<ToolMediaState>>| async move {
                Json(json!({
                    "status": "ok",
                    "model": st.args.model_id,
                    "capability": st.args.capability,
                    "runtime": RT_TOOL_VENV,
                }))
            }),
        )
        .route(
            "/v1/3d/generations",
            post(
                |State(st): State<Arc<ToolMediaState>>, headers: HeaderMap, body: Bytes| async move {
                    handle_generation(st, "3d", headers, body).await
                },
            ),
        )
        .route(
            "/v1/videos/generations",
            post(
                |State(st): State<Arc<ToolMediaState>>, headers: HeaderMap, body: Bytes| async move {
                    handle_generation(st, "video-generation", headers, body).await
                },
            ),
        )
        .with_state(st)
}

pub async fn run_tool_media_server(raw_args: Vec<String>) -> i32 {
    let args = match parse_tool_media_serve_args(&raw_args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("locaility-gateway __tool-media-serve: {e}");
            return 2;
        }
    };
    let bind_addr = format!("{}:{}", args.host, args.port);
    let listener = match TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("locaility-gateway __tool-media-serve: cannot bind {bind_addr}: {e}");
            return 1;
        }
    };
    let app = build_tool_media_router(args);
    if let Err(e) = axum::serve(listener, app)
        .with_graceful_shutdown(crate::gateway_boot::shutdown_signal())
        .await
    {
        eprintln!("locaility-gateway __tool-media-serve: server error: {e}");
        return 1;
    }
    0
}

#[cfg(test)]
#[path = "tool_media_tests.rs"]
mod tests;
