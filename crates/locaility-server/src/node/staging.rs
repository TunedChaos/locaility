// crates/locaility-server/src/node/staging.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Coordinator-side authenticated LAN model staging between cluster nodes
//! (issue #48).
//!
//! Copies a model file already installed on the coordinator or a trusted peer
//! worker to a target worker over authenticated HTTP/HTTPS with SHA-256
//! verification. Never initiates internet downloads.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use crate::admin;
use crate::config::NodeConfig;
use crate::error::{json_response, unauthorized_response};
use crate::events::{EventFields, MODEL_STAGED};
use crate::finder::actions::{load_state_config, normalized_models_map};
use crate::http_client::{self, url_encode_component};
use crate::node_auth::verify_worker_identity;
use crate::node_staging::{
    resolve_configured_model_file, sha256_file, HEADER_STAGE_FILENAME, HEADER_STAGE_LICENSE_B64,
    HEADER_STAGE_SHA256,
};
use crate::node_transport::{
    coordinator_headers, coordinator_headers_with_hash, sha256_hex, validate_node_transport_url,
};
use crate::state::AppState;

fn lookup_node(state: &AppState, name: &str) -> Result<NodeConfig, Response> {
    let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
    cfg.nodes.get(name).cloned().ok_or_else(|| {
        json_response(
            StatusCode::NOT_FOUND,
            &json!({"error": {"message": format!("unknown remote node '{name}'"), "code": "node_not_found"}}),
        )
    })
}

type SourceModelExport = (
    Vec<u8>,
    String,
    String,
    Option<f64>,
    Option<usize>,
    Option<crate::licensing::WeightLicenseSidecar>,
);

async fn load_source_model_bytes(
    state: &AppState,
    model_name: &str,
    source_node: &str,
) -> Result<SourceModelExport, Response> {
    let (mem_gib, ctx) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        cfg.models
            .get(model_name)
            .map(|m| ((m.memory_gib > 0.0).then_some(m.memory_gib), m.context))
            .unwrap_or((None, None))
    };

    if source_node == "local" {
        let state_dir = state
            .config_path
            .as_deref()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(crate::resources::state_dir);
        let raw_cfg = load_state_config(&state_dir);
        let models = normalized_models_map(&raw_cfg);
        let file_path = models
            .iter()
            .find(|(k, _)| k == model_name)
            .and_then(|(_, v)| resolve_configured_model_file(v))
            .or_else(|| {
                let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
                let spec = cfg.models.get(model_name)?;
                spec.source
                    .as_deref()
                    .map(|s| crate::runtime::expand_home(s.trim()))
                    .filter(|p| p.is_file())
            });
        let Some(file_path) = file_path else {
            return Err(json_response(
                StatusCode::NOT_FOUND,
                &json!({"error": {"message": format!("model '{model_name}' has no local file to stage; explicit download approval required"), "code": "source_model_not_found"}}),
            ));
        };
        let filename = file_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("model.gguf")
            .to_string();
        let (digest, _size) = sha256_file(&file_path).map_err(|e| {
            json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"error": {"message": e, "code": "source_hash_failed"}}),
            )
        })?;
        let local_sidecar = crate::licensing::read_weight_sidecar(&file_path);
        let data = tokio::task::spawn_blocking(move || std::fs::read(&file_path))
            .await
            .map_err(|e| {
                json_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({"error": {"message": format!("read task failed: {e}"), "code": "source_read_failed"}}),
                )
            })?
            .map_err(|e| {
                json_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({"error": {"message": format!("cannot read local model file: {e}"), "code": "source_read_failed"}}),
                )
            })?;
        return Ok((data, filename, digest, mem_gib, ctx, local_sidecar));
    }

    // Export from a remote peer worker over authenticated LAN.
    let src_cfg = lookup_node(state, source_node)?;
    if let Err(msg) = validate_node_transport_url(&src_cfg.url, src_cfg.allow_plaintext) {
        return Err(json_response(
            StatusCode::BAD_GATEWAY,
            &json!({"error": {"message": msg, "code": "invalid_node_transport"}}),
        ));
    }
    let export_url = format!(
        "{}/models/export/{}",
        src_cfg.url.trim_end_matches('/'),
        url_encode_component(model_name)
    );
    let hdrs = coordinator_headers(
        &src_cfg.token_env,
        src_cfg.signing_key_env.as_deref(),
        "GET",
        &export_url,
        &[],
    );
    let timeout = src_cfg.timeout_s.max(300.0);
    let (status, bytes, resp_hdrs) = http_client::http_raw_ca(
        "GET",
        &export_url,
        &hdrs,
        Vec::new(),
        None,
        timeout,
        src_cfg.ca_cert.as_deref(),
    )
    .await
    .map_err(|e| {
        json_response(
            StatusCode::BAD_GATEWAY,
            &json!({"error": {"message": format!("export from '{source_node}' failed: {e}"), "code": "export_unreachable"}}),
        )
    })?;
    if status != 200 {
        return Err(json_response(
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            &json!({"error": {"message": format!("source worker '{source_node}' returned HTTP {status} for export of '{model_name}'"), "code": "export_failed"}}),
        ));
    }
    if let Err(e) = verify_worker_identity(
        src_cfg.node_id.as_deref(),
        resp_hdrs
            .get("x-locaility-node-id")
            .and_then(|v| v.to_str().ok()),
        None,
        source_node,
    ) {
        return Err(json_response(
            StatusCode::BAD_GATEWAY,
            &json!({"error": {"message": e, "code": "worker_identity_mismatch"}}),
        ));
    }
    let digest = sha256_hex(&bytes);
    if let Some(declared) = resp_hdrs
        .get(HEADER_STAGE_SHA256)
        .and_then(|v| v.to_str().ok())
    {
        if !declared.eq_ignore_ascii_case(&digest) {
            return Err(json_response(
                StatusCode::BAD_GATEWAY,
                &json!({"error": {"message": "exported model checksum mismatch during transfer", "code": "export_checksum_mismatch"}}),
            ));
        }
    }
    let filename = resp_hdrs
        .get(HEADER_STAGE_FILENAME)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{model_name}.gguf"));
    let peer_sidecar = resp_hdrs
        .get(HEADER_STAGE_LICENSE_B64)
        .and_then(|v| v.to_str().ok())
        .and_then(|b64| crate::licensing::decode_sidecar_header_b64(b64).ok());
    Ok((bytes, filename, digest, mem_gib, ctx, peer_sidecar))
}

/// `POST /admin/nodes/{name}/stage`: copy a locally or peer-installed model
/// file to target worker `{name}` over authenticated LAN with SHA-256 verification.
pub async fn stage_model_to_node(
    State(state): State<AppState>,
    Path(target_name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let target_cfg = match lookup_node(&state, &target_name) {
        Ok(n) => n,
        Err(resp) => return resp,
    };
    let Ok(payload) = crate::safe_json::parse_bounded_json_object(&body, 1024 * 1024) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {"message": "invalid JSON", "code": "invalid_request"}}),
        );
    };
    let model_name = payload
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if model_name.is_empty() {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {"message": "request requires non-empty 'model'", "code": "invalid_request"}}),
        );
    }
    let source_node = payload
        .get("source_node")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local");
    if source_node == target_name {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {"message": "source_node and target node cannot be the same", "code": "invalid_request"}}),
        );
    }
    if let Err(msg) = validate_node_transport_url(&target_cfg.url, target_cfg.allow_plaintext) {
        return json_response(
            StatusCode::BAD_GATEWAY,
            &json!({"error": {"message": msg, "code": "invalid_node_transport"}}),
        );
    }

    let (bytes, filename, digest, mem_gib, ctx, existing_sidecar) =
        match load_source_model_bytes(&state, model_name, source_node).await {
            Ok(v) => v,
            Err(resp) => return resp,
        };

    let state_dir = state
        .config_path
        .as_deref()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(crate::resources::state_dir);
    let sidecar = existing_sidecar.unwrap_or_else(|| {
        let (src_hint, cfg_lic) = {
            let raw_cfg = load_state_config(&state_dir);
            let models = normalized_models_map(&raw_cfg);
            let m = models.iter().find(|(k, _)| k == model_name);
            let src = m
                .and_then(|(_, v)| v.get("source").and_then(Value::as_str))
                .map(str::to_string);
            let lid = m
                .and_then(|(_, v)| v.get("license_id").and_then(Value::as_str))
                .map(str::to_string);
            (src, lid)
        };
        let cat = crate::profiles::Catalog::load(Some(&state_dir));
        let prof_lic = cat
            .lookup(model_name, None, src_hint.as_deref())
            .and_then(|(_, s, _)| s.licensing.as_ref());
        let resolved = crate::licensing::intersect_model_licenses(
            src_hint.as_deref().unwrap_or(model_name),
            prof_lic,
            cfg_lic.as_deref(),
            &[],
            false,
        );
        crate::licensing::WeightLicenseSidecar::new(
            model_name,
            src_hint,
            None,
            Some(digest.clone()),
            resolved,
        )
    });

    let same_entity_cluster = payload
        .get("same_entity_cluster")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Err(err) = crate::licensing::ensure_lan_staging_consent(
        &state_dir,
        model_name,
        &sidecar.license,
        same_entity_cluster,
        crate::licensing::ConsentMethod::ApiConfirmation,
    ) {
        let status = if err.code == "redistribution_prohibited" {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::PRECONDITION_REQUIRED
        };
        return json_response(
            status,
            &json!({
                "error": {
                    "code": err.code,
                    "message": err.message,
                    "license": sidecar.license,
                }
            }),
        );
    }

    let encoded_sidecar = match crate::licensing::encode_sidecar_header_b64(&sidecar) {
        Ok(b64) => b64,
        Err(e) => {
            return json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &json!({"error": {"message": e, "code": "sidecar_encode_failed"}}),
            );
        }
    };
    let license_sha256 = crate::node_transport::sha256_hex(encoded_sidecar.as_bytes());

    let mut stage_url = format!(
        "{}/models/stage?model={}&filename={}&sha256={}&license_sha256={}",
        target_cfg.url.trim_end_matches('/'),
        url_encode_component(model_name),
        url_encode_component(&filename),
        url_encode_component(&digest),
        url_encode_component(&license_sha256),
    );
    if same_entity_cluster {
        stage_url.push_str("&same_entity_cluster=1");
    }
    if let Some(m) = mem_gib {
        stage_url.push_str(&format!("&memory_gib={m:.2}"));
    }
    if let Some(c) = ctx {
        stage_url.push_str(&format!("&context={c}"));
    }
    let mut hdrs = coordinator_headers_with_hash(
        &target_cfg.token_env,
        target_cfg.signing_key_env.as_deref(),
        "POST",
        &stage_url,
        &digest,
    );
    hdrs.push((HEADER_STAGE_SHA256.to_string(), digest.clone()));
    hdrs.push((HEADER_STAGE_LICENSE_B64.to_string(), encoded_sidecar));
    let timeout = target_cfg.timeout_s.max(300.0);
    let size_bytes = bytes.len() as u64;
    let (status, resp_bytes, _resp_hdrs) = match http_client::http_raw_ca(
        "POST",
        &stage_url,
        &hdrs,
        bytes,
        Some("application/octet-stream"),
        timeout,
        target_cfg.ca_cert.as_deref(),
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                StatusCode::BAD_GATEWAY,
                &json!({"error": {"message": format!("staging to '{target_name}' failed: {e}"), "code": "stage_unreachable"}}),
            );
        }
    };

    let mut parsed: Value = serde_json::from_slice(&resp_bytes)
        .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&resp_bytes).to_string()}));
    if (200..300).contains(&status) {
        if let Err(e) = verify_worker_identity(
            target_cfg.node_id.as_deref(),
            None,
            parsed.get("node_id").and_then(Value::as_str),
            &target_name,
        ) {
            return json_response(
                StatusCode::BAD_GATEWAY,
                &json!({"error": {"message": e, "code": "worker_identity_mismatch"}}),
            );
        }
        state.events.emit_fields(
            MODEL_STAGED,
            EventFields::new()
                .node(Some(target_name.as_str()))
                .model(Some(model_name)),
            json!({
                "source_node": source_node,
                "target_node": target_name,
                "filename": filename,
                "size_bytes": size_bytes,
                "sha256": digest,
            }),
        );
    }
    if let Some(obj) = parsed.as_object_mut() {
        obj.insert("node".to_string(), json!(target_name));
        obj.insert("source_node".to_string(), json!(source_node));
    }
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    json_response(code, &parsed)
}
