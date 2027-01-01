// gateway/src/runtime/piper_tts.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Zero-Python OpenAI-compatible `POST /v1/audio/speech` HTTP bridge (`__tts-serve`)
//! and HF snapshot `.onnx` resolver for the standalone C++/ONNX `piper` runtime.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::process::Command;

use super::builders::{expand_home, resolve_hf_snapshot_dir};
use crate::config::{Config, ModelSpec};

pub const RT_PIPER: &str = "piper";
const MAX_TTS_JSON_BYTES: usize = 64 * 1024;
const MAX_TTS_INPUT_BYTES: usize = 16 * 1024;
const PIPER_SYNTH_TIMEOUT_S: u64 = 60;

#[derive(Debug, Clone, PartialEq)]
pub struct TtsServeArgs {
    pub host: String,
    pub port: u16,
    pub model_id: String,
    pub model_path: String,
    pub piper_bin: String,
    pub speaker: Option<i64>,
    pub noise_scale: Option<f64>,
    pub noise_w: Option<f64>,
}

/// Convert OpenAI `speed` (`0.25..=4.0`, default `1.0`) to Piper `--length_scale`.
pub fn speed_to_length_scale(speed: Option<f64>) -> Result<f64, String> {
    let Some(s) = speed else {
        return Ok(1.0);
    };
    if !s.is_finite() || !(0.25..=4.0).contains(&s) {
        return Err("speed must be a finite number between 0.25 and 4.0".to_string());
    }
    Ok(1.0 / s)
}

fn collect_snapshot_onnx_files(dir: &Path, out: &mut Vec<(String, PathBuf, u64)>, prefix: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if ft.is_dir() {
            collect_snapshot_onnx_files(&path, out, &rel);
            continue;
        }
        if let Ok(meta) = fs::metadata(&path) {
            if meta.is_file() && name.to_ascii_lowercase().ends_with(".onnx") {
                out.push((rel, path, meta.len()));
            }
        }
    }
}

/// Locate a cached `.onnx` voice weight file inside an HF snapshot directory
/// (including nested paths such as `en/en_US/lessac/medium/en_US-lessac-medium.onnx`).
pub fn probe_cached_piper_onnx_path(spec: &ModelSpec) -> Option<PathBuf> {
    let src = spec.source.as_deref()?.trim();
    if src.is_empty() {
        return None;
    }
    let direct = expand_home(src);
    if direct.is_file() && src.to_ascii_lowercase().ends_with(".onnx") {
        let cfg_json = PathBuf::from(format!("{}.json", direct.display()));
        return cfg_json.is_file().then_some(direct);
    }
    let (snap_dir, quant_opt) = resolve_hf_snapshot_dir(spec)?;
    let mut files = Vec::new();
    collect_snapshot_onnx_files(&snap_dir, &mut files, "");
    files.retain(|(_, p, _)| PathBuf::from(format!("{}.json", p.display())).is_file());
    if files.is_empty() {
        return None;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some(q) = quant_opt {
        let q_low = q.to_ascii_lowercase();
        return files
            .into_iter()
            .find(|(rel, _, _)| rel.to_ascii_lowercase().contains(&q_low))
            .map(|(_, p, _)| p);
    }
    files.into_iter().next().map(|(_, p, _)| p)
}

/// Probe on-disk `.onnx` voice size in GiB for reserve-gate accounting.
pub fn probe_cached_piper_onnx_size_gib(spec: &ModelSpec) -> Option<f64> {
    let path = probe_cached_piper_onnx_path(spec)?;
    let len = fs::metadata(path).ok()?.len();
    (len > 0).then(|| len as f64 / 1024.0_f64.powi(3))
}

fn resolve_piper_model_path(spec: &ModelSpec, storage_dir: Option<&Path>) -> String {
    let raw = spec.source.as_deref().unwrap_or("").trim();
    if let Some(dir) = storage_dir {
        let cand = dir.join(raw);
        if cand.is_file() {
            return cand.to_string_lossy().to_string();
        }
    }
    let expanded = expand_home(raw);
    if expanded.is_file() {
        return expanded.to_string_lossy().to_string();
    }
    if let Some(cached) = probe_cached_piper_onnx_path(spec) {
        return cached.to_string_lossy().to_string();
    }
    raw.to_string()
}

/// Build `argv` launching `locaility-gateway __tts-serve` as an isolated slot process.
pub fn piper_bridge_argv(
    gateway_exe: &Path,
    piper_bin: &str,
    cfg: &Config,
    model_name: &str,
    m: &ModelSpec,
    port: u16,
    storage_dir: Option<&Path>,
) -> Vec<String> {
    let model_path = resolve_piper_model_path(m, storage_dir);
    let mut argv = vec![
        gateway_exe.to_string_lossy().to_string(),
        "__tts-serve".to_string(),
        "--host".to_string(),
        cfg.host.clone(),
        "--port".to_string(),
        port.to_string(),
        "--model-id".to_string(),
        model_name.to_string(),
        "--model-path".to_string(),
        model_path,
        "--piper-bin".to_string(),
        piper_bin.to_string(),
    ];
    if let Some(spk) = m.preset.get("speaker").and_then(Value::as_i64) {
        argv.push("--speaker".to_string());
        argv.push(spk.to_string());
    }
    if let Some(ns) = m
        .preset
        .get("noise_scale")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        argv.push("--noise-scale".to_string());
        argv.push(format!("{ns:.4}"));
    }
    if let Some(nw) = m
        .preset
        .get("noise_w")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        argv.push("--noise-w".to_string());
        argv.push(format!("{nw:.4}"));
    }
    argv
}

pub fn parse_tts_serve_args(args: &[String]) -> Result<TtsServeArgs, String> {
    let mut host = "127.0.0.1".to_string();
    let mut port: Option<u16> = None;
    let mut model_id = String::new();
    let mut model_path = String::new();
    let mut piper_bin = "piper".to_string();
    let mut speaker: Option<i64> = None;
    let mut noise_scale: Option<f64> = None;
    let mut noise_w: Option<f64> = None;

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
            "--model-path" => model_path = next_val("--model-path", &mut i)?,
            "--piper-bin" => piper_bin = next_val("--piper-bin", &mut i)?,
            "--speaker" => {
                let v = next_val("--speaker", &mut i)?;
                speaker = Some(
                    v.parse::<i64>()
                        .map_err(|_| format!("invalid --speaker '{v}'"))?,
                );
            }
            "--noise-scale" => {
                let v = next_val("--noise-scale", &mut i)?;
                noise_scale = Some(
                    v.parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite() && *n >= 0.0)
                        .ok_or_else(|| format!("invalid --noise-scale '{v}'"))?,
                );
            }
            "--noise-w" => {
                let v = next_val("--noise-w", &mut i)?;
                noise_w = Some(
                    v.parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite() && *n >= 0.0)
                        .ok_or_else(|| format!("invalid --noise-w '{v}'"))?,
                );
            }
            other => return Err(format!("unknown __tts-serve flag '{other}'")),
        }
        i += 1;
    }
    let port = port.ok_or_else(|| "missing --port".to_string())?;
    if model_id.trim().is_empty() || model_path.trim().is_empty() {
        return Err("--model-id and --model-path are required".to_string());
    }
    Ok(TtsServeArgs {
        host,
        port,
        model_id,
        model_path,
        piper_bin,
        speaker,
        noise_scale,
        noise_w,
    })
}

fn json_err(status: StatusCode, msg: impl Into<String>) -> Response {
    (
        status,
        Json(json!({
            "error": {
                "message": msg.into(),
                "type": "invalid_request_error",
            }
        })),
    )
        .into_response()
}

async fn handle_health(State(cfg): State<Arc<TtsServeArgs>>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "runtime": RT_PIPER,
        "model": cfg.model_id,
    }))
}

async fn handle_models(State(cfg): State<Arc<TtsServeArgs>>) -> Json<Value> {
    Json(json!({
        "object": "list",
        "data": [{
            "id": cfg.model_id,
            "object": "model",
            "owned_by": RT_PIPER,
            "status": { "value": "loaded" },
        }],
    }))
}

async fn handle_speech(State(cfg): State<Arc<TtsServeArgs>>, body: Bytes) -> Response {
    let payload = match crate::safe_json::parse_bounded_json_object(&body, MAX_TTS_JSON_BYTES) {
        Ok(v) => v,
        Err(msg) => return json_err(StatusCode::BAD_REQUEST, msg),
    };
    let input = payload
        .get("input")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if input.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "'input' text must not be empty");
    }
    if input.len() > MAX_TTS_INPUT_BYTES {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!("'input' exceeds {MAX_TTS_INPUT_BYTES} byte limit"),
        );
    }
    let fmt = payload
        .get("response_format")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("wav")
        .to_ascii_lowercase();
    let (is_raw, content_type) = match fmt.as_str() {
        "wav" => (false, "audio/wav"),
        "pcm" => (true, "audio/pcm"),
        other => {
            return json_err(
                StatusCode::BAD_REQUEST,
                format!("unsupported response_format '{other}' (supported: wav, pcm)"),
            )
        }
    };
    let speed = match payload.get("speed") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_f64() {
            Some(n) => Some(n),
            None => return json_err(StatusCode::BAD_REQUEST, "'speed' must be a number"),
        },
    };
    let length_scale = match speed_to_length_scale(speed) {
        Ok(ls) => ls,
        Err(msg) => return json_err(StatusCode::BAD_REQUEST, msg),
    };
    let speaker_override = payload
        .get("voice")
        .and_then(Value::as_str)
        .and_then(|v| v.trim().parse::<i64>().ok())
        .or(cfg.speaker);

    // Upstream `piper --output_file -` emits a separate RIFF/WAVE stream per newline;
    // collapse multi-line input into one line so sentence splitting emits one WAV file.
    let single_line: String = input
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if single_line.is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "'input' text must not be empty");
    }

    let resolved_bin =
        fs::canonicalize(&cfg.piper_bin).unwrap_or_else(|_| PathBuf::from(&cfg.piper_bin));
    let mut cmd = Command::new(&cfg.piper_bin);
    if let Some(bin_dir) = resolved_bin.parent().filter(|d| d.is_dir()) {
        let lib_var = if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else if cfg!(windows) {
            "PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        let mut paths = vec![bin_dir.to_path_buf()];
        if let Some(existing) = std::env::var_os(lib_var) {
            for p in std::env::split_paths(&existing) {
                if p != bin_dir {
                    paths.push(p);
                }
            }
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env(lib_var, joined);
        }
    }
    cmd.arg("--model").arg(&cfg.model_path);
    if is_raw {
        cmd.arg("--output_raw");
    } else {
        cmd.arg("--output_file").arg("-");
    }
    cmd.arg("--length_scale").arg(format!("{length_scale:.4}"));
    if let Some(spk) = speaker_override {
        cmd.arg("--speaker").arg(spk.to_string());
    }
    if let Some(ns) = cfg.noise_scale {
        cmd.arg("--noise_scale").arg(format!("{ns:.4}"));
    }
    if let Some(nw) = cfg.noise_w {
        cmd.arg("--noise_w").arg(format!("{nw:.4}"));
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return json_err(
                StatusCode::BAD_GATEWAY,
                format!("failed to spawn piper binary '{}': {e}", cfg.piper_bin),
            )
        }
    };
    let mut stdin = child.stdin.take();
    let input_bytes = single_line.into_bytes();
    let io_fut = async move {
        let write_fut = async move {
            if let Some(mut sin) = stdin.take() {
                sin.write_all(&input_bytes).await?;
            }
            Ok::<(), std::io::Error>(())
        };
        let (w_res, out_res) = tokio::join!(write_fut, child.wait_with_output());
        w_res?;
        out_res
    };
    let output = match tokio::time::timeout(Duration::from_secs(PIPER_SYNTH_TIMEOUT_S), io_fut)
        .await
    {
        Err(_) => return json_err(StatusCode::GATEWAY_TIMEOUT, "piper synthesis timed out"),
        Ok(Err(e)) => return json_err(StatusCode::BAD_GATEWAY, format!("piper I/O failed: {e}")),
        Ok(Ok(out)) => out,
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return json_err(
            StatusCode::BAD_GATEWAY,
            format!("piper exited {}: {}", output.status, stderr.trim()),
        );
    }
    if output.stdout.is_empty() {
        return json_err(StatusCode::BAD_GATEWAY, "piper produced empty audio output");
    }
    if !is_raw
        && (output.stdout.len() < 44
            || !output.stdout.starts_with(b"RIFF")
            || &output.stdout[8..12] != b"WAVE")
    {
        return json_err(
            StatusCode::BAD_GATEWAY,
            "piper output is missing valid RIFF/WAVE header",
        );
    }
    let mut resp = Response::new(Body::from(output.stdout));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp
}

pub fn build_tts_router(cfg: Arc<TtsServeArgs>) -> Router {
    Router::new()
        .route("/health", get(handle_health))
        .route("/v1/models", get(handle_models))
        .route("/models", get(handle_models))
        .route("/v1/audio/speech", post(handle_speech))
        .with_state(cfg)
}

pub async fn run_tts_server(args: Vec<String>) -> i32 {
    let cfg = match parse_tts_serve_args(&args) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("locaility-gateway __tts-serve: {e}");
            return 2;
        }
    };
    let bind_host = cfg.host.trim().trim_matches(['[', ']']);
    let listener = match TcpListener::bind((bind_host, cfg.port)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "locaility-gateway __tts-serve: bind '{}:{}' failed: {e}",
                cfg.host, cfg.port
            );
            return 1;
        }
    };
    let app = build_tts_router(cfg);
    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("locaility-gateway __tts-serve: server error: {e}");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::sync::Arc;

    use axum::http::StatusCode;
    use bytes::Bytes;
    use http_body_util::{BodyExt, Full};
    use serde_json::{json, Value};
    use tokio::net::TcpListener;

    use super::*;

    async fn call_http(
        base: &str,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> (StatusCode, String, Vec<u8>) {
        let client = crate::state::build_backend_client();
        let req = hyper::http::Request::builder()
            .method(method)
            .uri(format!("{base}{path}"))
            .header("content-type", "application/json")
            .body(Full::new(Bytes::copy_from_slice(body)))
            .expect("build request");
        let resp = client.request(req).await.expect("send request");
        let status = resp.status();
        let ct = resp
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let out = resp
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes()
            .to_vec();
        (status, ct, out)
    }

    #[test]
    fn maps_openai_speed_to_piper_length_scale_and_rejects_invalid_bounds() {
        assert!((speed_to_length_scale(None).unwrap() - 1.0).abs() < 1e-6);
        assert!((speed_to_length_scale(Some(2.0)).unwrap() - 0.5).abs() < 1e-6);
        assert!((speed_to_length_scale(Some(0.5)).unwrap() - 2.0).abs() < 1e-6);
        assert!(speed_to_length_scale(Some(0.1)).is_err());
        assert!(speed_to_length_scale(Some(5.0)).is_err());
        assert!(speed_to_length_scale(Some(f64::NAN)).is_err());
    }

    #[test]
    fn probes_nested_hf_piper_onnx_snapshot_and_builds_bridge_argv() {
        let _env = crate::kit::test_env::lock_env();
        let hub = crate::kit::test_env::unique_temp_dir("piper-cached-onnx-hub");
        let nested = hub
            .join("models--rhasspy--piper-voices")
            .join("snapshots")
            .join("rev1")
            .join("en")
            .join("en_US")
            .join("lessac")
            .join("medium");
        fs::create_dir_all(&nested).unwrap();
        let onnx = nested.join("en_US-lessac-medium.onnx");
        let onnx_json = nested.join("en_US-lessac-medium.onnx.json");
        fs::write(&onnx, b"\x08\x07\x12\x04onnx").unwrap();
        fs::write(&onnx_json, b"{\"audio\":{\"sample_rate\":22050}}").unwrap();
        let _hub_guard = crate::kit::test_env::EnvGuard::set("HF_HUB_CACHE", &hub);

        let spec = ModelSpec {
            source: Some("rhasspy/piper-voices:en_US-lessac-medium".into()),
            runtime: Some("piper".into()),
            preset: BTreeMap::from([
                ("speaker".into(), json!(2)),
                ("noise_scale".into(), json!(0.667)),
            ]),
            ..ModelSpec::default()
        };
        let resolved = probe_cached_piper_onnx_path(&spec).expect("resolves nested .onnx");
        assert_eq!(resolved, onnx);
        assert!(probe_cached_piper_onnx_size_gib(&spec).unwrap() > 0.0);

        let cfg = Config::default();
        let argv = piper_bridge_argv(
            Path::new("/usr/local/bin/locaility-gateway"),
            "/opt/locaility/bin/piper",
            &cfg,
            "piper-lessac",
            &spec,
            18816,
            None,
        );
        assert_eq!(argv[0], "/usr/local/bin/locaility-gateway");
        assert_eq!(argv[1], "__tts-serve");
        let parsed = parse_tts_serve_args(&argv[2..]).expect("parse bridge args");
        assert_eq!(parsed.port, 18816);
        assert_eq!(parsed.model_id, "piper-lessac");
        assert_eq!(parsed.model_path, onnx.to_string_lossy());
        assert_eq!(parsed.piper_bin, "/opt/locaility/bin/piper");
        assert_eq!(parsed.speaker, Some(2));

        // Multi-voice HF repo must not match an uncached voice or report is_downloaded = true.
        let uncached_voice = ModelSpec {
            source: Some("rhasspy/piper-voices:de_DE-thorsten-medium".into()),
            runtime: Some("piper".into()),
            ..ModelSpec::default()
        };
        assert!(probe_cached_piper_onnx_path(&uncached_voice).is_none());
        assert!(!crate::runtime::is_downloaded(&uncached_voice));

        // Non-llamacpp media models must never pollute llama-server's shared models.ini.
        let mut ini_cfg = Config::default();
        ini_cfg.models.insert("piper-lessac".into(), spec);
        let rendered_ini = crate::runtime::render_models_ini(&ini_cfg);
        assert!(!rendered_ini.contains("[piper-lessac]"), "{rendered_ini}");
        assert!(!rendered_ini.contains("noise_scale"), "{rendered_ini}");

        // Multi-call worker/CLI aliases (`locaility-node`, `llm-use.exe`) must still route `__tts-serve`.
        assert_eq!(
            crate::cli_entry::dispatch_mode("locaility-node", Some("__tts-serve")),
            ("tts_serve", true)
        );
        assert_eq!(
            crate::cli_entry::dispatch_mode("llm-use.exe", Some("__tts-serve")),
            ("tts_serve", true)
        );
        let _ = fs::remove_dir_all(&hub);
    }

    #[tokio::test]
    async fn piper_tts_router_serves_health_models_and_400_guards_cross_platform() {
        let cfg = Arc::new(TtsServeArgs {
            host: "127.0.0.1".into(),
            port: 0,
            model_id: "piper-lessac".into(),
            model_path: "voice.onnx".into(),
            piper_bin: "piper".into(),
            speaker: None,
            noise_scale: None,
            noise_w: None,
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, build_tts_router(cfg)).await;
        });
        let base = format!("http://{addr}");

        let (st, _, hb) = call_http(&base, "GET", "/health", &[]).await;
        assert_eq!(st, StatusCode::OK);
        let hjson: Value = serde_json::from_slice(&hb).unwrap();
        assert_eq!(hjson["status"], "ok");

        let (mst, _, mb) = call_http(&base, "GET", "/v1/models", &[]).await;
        assert_eq!(mst, StatusCode::OK);
        let mjson: Value = serde_json::from_slice(&mb).unwrap();
        assert_eq!(mjson["data"][0]["id"], "piper-lessac");

        let (est, _, _) = call_http(&base, "POST", "/v1/audio/speech", br#"{"input":"   "}"#).await;
        assert_eq!(est, StatusCode::BAD_REQUEST);

        let (fst, _, _) = call_http(
            &base,
            "POST",
            "/v1/audio/speech",
            br#"{"input":"Hello","response_format":"mp3"}"#,
        )
        .await;
        assert_eq!(fst, StatusCode::BAD_REQUEST);
        srv.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn piper_tts_router_synthesizes_multiline_wav_via_canonicalized_symlink() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::kit::test_env::unique_temp_dir("piper-fake-bin-test");
        fs::create_dir_all(&dir).unwrap();
        let rt_dir = dir.join("rt");
        let bin_dir = dir.join("bin");
        fs::create_dir_all(&rt_dir).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();
        let real_piper = rt_dir.join("piper-real.sh");
        let script = format!(
            "#!/usr/bin/env sh\n\
if [ \"$(uname -s)\" = \"Linux\" ]; then\n\
  case \":${{LD_LIBRARY_PATH:-}}:\" in\n\
    *\":{}:\"* ) ;;\n\
    * ) echo 'missing canonicalized rt_dir in LD_LIBRARY_PATH' >&2; exit 3 ;;\n\
  esac\n\
fi\n\
while IFS= read -r line || [ -n \"$line\" ]; do\n\
  printf 'RIFF(\\000\\000\\000WAVEfmt \\020\\000\\000\\000\\001\\000\\001\\000\"V\\000\\000D\\254\\000\\000\\002\\000\\020\\000data\\004\\000\\000\\000\\000@\\000\\300'\n\
done\n",
            rt_dir.display()
        );
        fs::write(&real_piper, script).unwrap();
        let mut perms = fs::metadata(&real_piper).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&real_piper, perms).unwrap();
        let fake_piper = bin_dir.join("piper");
        std::os::unix::fs::symlink(&real_piper, &fake_piper).unwrap();

        let model_onnx = dir.join("voice.onnx");
        fs::write(&model_onnx, b"\x08\x07\x12\x04onnx").unwrap();

        let cfg = Arc::new(TtsServeArgs {
            host: "127.0.0.1".into(),
            port: 0,
            model_id: "piper-lessac".into(),
            model_path: model_onnx.to_string_lossy().to_string(),
            piper_bin: fake_piper.to_string_lossy().to_string(),
            speaker: None,
            noise_scale: None,
            noise_w: None,
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, build_tts_router(cfg)).await;
        });
        let base = format!("http://{addr}");

        let (wst, wct, wav) = call_http(
            &base,
            "POST",
            "/v1/audio/speech",
            br#"{"model":"piper-lessac","input":"System ready.\nSecond sentence.","speed":1.2,"response_format":"wav"}"#,
        )
        .await;
        assert_eq!(wst, StatusCode::OK);
        assert_eq!(wct, "audio/wav");
        assert!(wav.starts_with(b"RIFF") && &wav[8..12] == b"WAVE");
        let riff_count = wav.windows(4).filter(|w| *w == b"RIFF").count();
        assert_eq!(
            riff_count, 1,
            "multi-line speech input must synthesize one unified WAV stream, got {riff_count} RIFF headers"
        );

        srv.abort();
        let _ = fs::remove_dir_all(&dir);
    }
}
