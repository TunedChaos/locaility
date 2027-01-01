// gateway/src/node/node_staging_export.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Streaming SHA-256 file digesting, safe query/filename validation, atomic
//! staged `config.json` registration, and `GET /models/export/{name}` for
//! `node_staging`.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::header::{HeaderValue, CONTENT_TYPE};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use super::{
    HEADER_STAGE_FILENAME, HEADER_STAGE_LICENSE_B64, HEADER_STAGE_SHA256, HEADER_STAGE_SIZE,
};
use crate::finder::actions::{load_state_config, normalized_models_map};
use crate::hardware::GIB;
use crate::node::{reply, signature_guard, unauthorized, NodeState};
use crate::node_transport::{sha256_hex, Sha256Hasher};
use crate::runtime;

/// Resolve a configured model entry to an existing local file on disk.
/// Never accepts caller-supplied paths; only inspects the worker's own config
/// and local Hugging Face Hub snapshot cache (`models--<org>--<repo>/snapshots/<rev>/`).
pub(crate) fn resolve_configured_model_file(entry: &Value) -> Option<PathBuf> {
    for key in ["path", "gguf", "file", "source"] {
        if let Some(raw) = entry.get(key).and_then(Value::as_str) {
            let p = runtime::expand_home(raw.trim());
            if p.is_file() {
                return Some(p);
            }
        }
    }
    crate::licensing::sidecar::resolve_hf_cached_weight_file(entry)
}

/// Compute streaming SHA-256 digest of a file on disk with O(1) memory.
pub(crate) fn sha256_file(path: &Path) -> Result<(String, u64), String> {
    let mut f =
        std::fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hasher.finalize_hex(), total))
}

pub(super) fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn is_safe_model_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

pub(super) fn is_safe_basename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.contains("..")
}

pub(super) fn parse_query_params(query: Option<&str>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(q) = query else {
        return out;
    };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(percent_decode(k), percent_decode(v));
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) struct StagedModelConfigArgs<'a> {
    pub(super) state_dir: &'a Path,
    pub(super) model_name: &'a str,
    pub(super) staged_path: &'a Path,
    pub(super) size_bytes: u64,
    pub(super) sha256: &'a str,
    pub(super) memory_gib: Option<f64>,
    pub(super) context: Option<usize>,
    pub(super) license_id: Option<&'a str>,
}

pub(super) fn register_staged_model_config(args: &StagedModelConfigArgs<'_>) -> Result<(), String> {
    let cfg_path = args.state_dir.join("config.json");
    let mut root: Value = if cfg_path.is_file() {
        let raw = std::fs::read_to_string(&cfg_path)
            .map_err(|e| format!("reading config.json failed: {e}"))?;
        serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };
    let Some(obj) = root.as_object_mut() else {
        return Err("config.json root is not a JSON object".to_string());
    };
    let models = obj.entry("models".to_string()).or_insert_with(|| json!({}));
    if !models.is_object() {
        *models = json!({});
    }
    let size_gib = ((args.size_bytes as f64 / GIB as f64) * 100.0).round() / 100.0;
    let entry = models
        .as_object_mut()
        .unwrap()
        .entry(args.model_name.to_string())
        .or_insert_with(|| json!({}));
    if !entry.is_object() {
        *entry = json!({});
    }
    let m = entry.as_object_mut().unwrap();
    m.insert(
        "path".to_string(),
        json!(args.staged_path.display().to_string()),
    );
    m.insert(
        "source".to_string(),
        json!(args.staged_path.display().to_string()),
    );
    m.insert("staged_sha256".to_string(), json!(args.sha256));
    m.insert("size_gib".to_string(), json!(size_gib.max(0.01)));
    if let Some(mem) = args.memory_gib.filter(|&v| v > 0.0) {
        m.insert("memory_gib".to_string(), json!(mem));
    } else {
        m.entry("memory_gib".to_string())
            .or_insert_with(|| json!(size_gib.max(0.5)));
    }
    if let Some(ctx) = args.context.filter(|&c| c > 0) {
        m.insert("context".to_string(), json!(ctx));
    }
    if let Some(lid) = args.license_id.filter(|s| !s.is_empty()) {
        m.insert("license_id".to_string(), json!(lid));
    }
    let tmp = args.state_dir.join("config.json.stage.tmp");
    let serialized = serde_json::to_string_pretty(&root)
        .map_err(|e| format!("serializing config.json failed: {e}"))?;
    std::fs::write(&tmp, serialized).map_err(|e| format!("writing staged config failed: {e}"))?;
    std::fs::rename(&tmp, &cfg_path)
        .map_err(|e| format!("committing staged config failed: {e}"))?;
    Ok(())
}

/// `GET /models/export/{name}`: export a locally registered model file over
/// authenticated LAN with SHA-256 digest headers.
pub(crate) async fn export_model(
    State(state): State<NodeState>,
    AxumPath(name): AxumPath<String>,
    req: Request<Body>,
) -> Response {
    let headers = req.headers();
    if let Some(resp) = unauthorized(&state, headers, "/models/export") {
        return resp;
    }
    if let Some(resp) = signature_guard(
        &state,
        req.method().as_str(),
        req.uri(),
        headers,
        &[],
        "/models/export",
    )
    .await
    {
        return resp;
    }

    let cfg = load_state_config(&state.state_dir);
    let models = normalized_models_map(&cfg);
    let Some((_, entry)) = models.iter().find(|(k, _)| k == &name) else {
        return reply(
            &state,
            StatusCode::NOT_FOUND,
            json!({"error": {"message": format!("model '{name}' is not configured on this worker"), "code": "model_not_found"}}),
        );
    };
    let Some(file_path) = resolve_configured_model_file(entry) else {
        return reply(
            &state,
            StatusCode::NOT_FOUND,
            json!({"error": {"message": format!("model '{name}' has no exportable local file on this worker"), "code": "model_file_missing"}}),
        );
    };
    let filename = file_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("model.gguf")
        .to_string();
    let exported_sidecar_b64 = crate::licensing::read_weight_sidecar(&file_path)
        .and_then(|sc| crate::licensing::encode_sidecar_header_b64(&sc).ok());
    let (digest, size_bytes, bytes) = match tokio::task::spawn_blocking(
        move || -> Result<(String, u64, Vec<u8>), String> {
            let data =
                std::fs::read(&file_path).map_err(|e| format!("cannot read model file: {e}"))?;
            let digest = sha256_hex(&data);
            let size = data.len() as u64;
            Ok((digest, size, data))
        },
    )
    .await
    {
        Ok(Ok(triple)) => triple,
        Ok(Err(msg)) => {
            return reply(
                &state,
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": {"message": msg, "code": "export_read_failed"}}),
            );
        }
        Err(e) => {
            return reply(
                &state,
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": {"message": format!("export task failed: {e}"), "code": "export_failed"}}),
            );
        }
    };

    let mut resp = (StatusCode::OK, bytes).into_response();
    let h = resp.headers_mut();
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(v) = HeaderValue::from_str(&digest) {
        h.insert(HEADER_STAGE_SHA256, v);
    }
    if let Ok(v) = HeaderValue::from_str(&filename) {
        h.insert(HEADER_STAGE_FILENAME, v);
    }
    if let Ok(v) = HeaderValue::from_str(&size_bytes.to_string()) {
        h.insert(HEADER_STAGE_SIZE, v);
    }
    if let Some(ref b64) = exported_sidecar_b64 {
        if let Ok(v) = HeaderValue::from_str(b64) {
            h.insert(HEADER_STAGE_LICENSE_B64, v);
        }
    }
    if let Some(id) = state.node_id_opt() {
        if let Ok(v) = HeaderValue::from_str(&id) {
            h.insert("x-locaility-node-id", v);
        }
    }
    resp
}
