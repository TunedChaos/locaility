// crates/locaility-server/src/node/node_staging.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Authenticated worker-side LAN model export and staging endpoints for
//! `locaility-node` (issue #48).
//!
//! Security invariants:
//! - Bearer token + HMAC signature verification always runs FIRST (`401`),
//!   before touching disk or acquiring `download_gate`.
//! - `GET /models/export/{name}` only serves files explicitly registered under
//!   `models[name]` in the worker's `config.json` (no arbitrary filesystem reads).
//! - `POST /models/stage` streams directly to a `.part` file with streaming
//!   SHA-256 verification, deletes `.part` on any checksum mismatch (`422`),
//!   and atomically renames only after exact digest match.

use std::io::Write;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use http_body_util::BodyExt;
use serde_json::json;

use crate::events::{EventFields, MODEL_STAGED};
use crate::finder::actions::{load_state_config, machine_state};
use crate::hardware::GIB;
use crate::node::{reply, signature_guard_with_hash, unauthorized, NodeState};
use crate::node_transport::{sha256_hex, Sha256Hasher};

pub const HEADER_STAGE_SHA256: &str = "x-locaility-sha256";
pub const HEADER_STAGE_FILENAME: &str = "x-locaility-filename";
pub const HEADER_STAGE_SIZE: &str = "x-locaility-size-bytes";
pub const HEADER_STAGE_LICENSE_B64: &str = "x-locaility-license-b64";

#[path = "node_staging_export.rs"]
mod export;
pub use export::{export_model, resolve_configured_model_file, sha256_file};
use export::{
    is_safe_basename, is_safe_model_name, is_valid_sha256_hex, parse_query_params,
    register_staged_model_config, StagedModelConfigArgs,
};

/// `POST /models/stage`: receive an authenticated binary model file over LAN,
/// verify its streaming SHA-256 against the declared digest, atomically commit
/// it under `<state_dir>/models/staged/<filename>`, and register it in config.
pub async fn stage_model(State(state): State<NodeState>, req: Request<Body>) -> Response {
    let method = req.method().as_str().to_string();
    let uri = req.uri().clone();
    let headers = req.headers().clone();

    let params = parse_query_params(uri.query());
    let expected_sha = headers
        .get(HEADER_STAGE_SHA256)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .or_else(|| {
            params
                .get("sha256")
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
        });

    // Security ordering invariant: auth + HMAC signature FIRST before touching
    // disk, parsing optional fields, or acquiring download_gate.
    if let Some(resp) = unauthorized(&state, &headers, "/models/stage") {
        return resp;
    }
    let sig_hash = expected_sha.as_deref().unwrap_or("");
    if let Some(resp) =
        signature_guard_with_hash(&state, &method, &uri, &headers, sig_hash, "/models/stage").await
    {
        return resp;
    }

    let Some(expected_sha) = expected_sha.filter(|s| is_valid_sha256_hex(s)) else {
        return reply(
            &state,
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "valid 64-hex sha256 is required via X-Locaility-Sha256 or ?sha256=", "code": "invalid_sha256"}}),
        );
    };
    let model_name = params
        .get("model")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if !is_safe_model_name(&model_name) {
        return reply(
            &state,
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "valid query parameter 'model' is required", "code": "invalid_model"}}),
        );
    }
    let filename = params
        .get("filename")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{model_name}.gguf"));
    if !is_safe_basename(&filename) {
        return reply(
            &state,
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "invalid staging filename", "code": "invalid_filename"}}),
        );
    }
    if let Err(reason) = crate::finder::trust::validate_weight_filename(&filename) {
        return reply(
            &state,
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": reason, "code": "disallowed_artifact_format"}}),
        );
    }
    let memory_gib = params.get("memory_gib").and_then(|s| s.parse::<f64>().ok());
    let context = params.get("context").and_then(|s| s.parse::<usize>().ok());
    let same_entity_cluster = params
        .get("same_entity_cluster")
        .is_some_and(|v| matches!(v.trim(), "1" | "true"));
    let signed_license_sha = params
        .get("license_sha256")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if let Some(ref lsha) = signed_license_sha {
        if !is_valid_sha256_hex(lsha) {
            return reply(
                &state,
                StatusCode::BAD_REQUEST,
                json!({"error": {"message": "invalid license_sha256 query digest", "code": "invalid_license_sidecar"}}),
            );
        }
    }

    let raw_lic_hdr = headers
        .get(HEADER_STAGE_LICENSE_B64)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if headers.contains_key(crate::node_transport::HEADER_SIGNATURE)
        && raw_lic_hdr.is_some()
        && signed_license_sha.is_none()
    {
        return reply(
            &state,
            StatusCode::UNAUTHORIZED,
            json!({"error": {"message": "x-locaility-license-b64 requires HMAC-signed license_sha256 query parameter", "code": "unsigned_license_sidecar"}}),
        );
    }
    if let Some(ref want_lsha) = signed_license_sha {
        let Some(raw_b64) = raw_lic_hdr else {
            return reply(
                &state,
                StatusCode::BAD_REQUEST,
                json!({"error": {"message": "missing x-locaility-license-b64 header matching signed license_sha256", "code": "invalid_license_sidecar"}}),
            );
        };
        if sha256_hex(raw_b64.as_bytes()) != *want_lsha {
            return reply(
                &state,
                StatusCode::BAD_REQUEST,
                json!({"error": {"message": "x-locaility-license-b64 digest mismatch against signed license_sha256", "code": "invalid_license_sidecar"}}),
            );
        }
    }

    let parsed_sidecar = match raw_lic_hdr {
        Some(raw_b64) => match crate::licensing::decode_sidecar_header_b64(raw_b64) {
            Ok(sc) => {
                if sc
                    .weight_sha256
                    .as_deref()
                    .is_some_and(|w| !w.eq_ignore_ascii_case(&expected_sha))
                {
                    return reply(
                        &state,
                        StatusCode::BAD_REQUEST,
                        json!({"error": {"message": "license sidecar weight_sha256 does not match staged payload sha256", "code": "invalid_license_sidecar"}}),
                    );
                }
                if let Err(err) = crate::licensing::ensure_lan_staging_consent(
                    &state.state_dir,
                    &model_name,
                    &sc.license,
                    same_entity_cluster,
                    crate::licensing::ConsentMethod::ApiConfirmation,
                ) {
                    let st = if err.code == "redistribution_prohibited" {
                        StatusCode::FORBIDDEN
                    } else {
                        StatusCode::PRECONDITION_REQUIRED
                    };
                    return reply(
                        &state,
                        st,
                        json!({"error": {"message": err.message, "code": err.code}}),
                    );
                }
                Some(sc)
            }
            Err(reason) => {
                return reply(
                    &state,
                    StatusCode::BAD_REQUEST,
                    json!({"error": {"message": reason, "code": "invalid_license_sidecar"}}),
                );
            }
        },
        None => None,
    };

    let Ok(_gate) = state.download_gate.try_lock() else {
        return reply(
            &state,
            StatusCode::CONFLICT,
            json!({"error": {"message": "another download or staging transfer is already running on this worker", "code": "worker_busy"}}),
        );
    };

    if let Some(declared_len) = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        let cfg_val = load_state_config(&state.state_dir);
        let ms = machine_state(&cfg_val, &state.state_dir, None);
        let needed_gib = declared_len as f64 / GIB as f64;
        if ms.disk_free_gib > 0.0 && needed_gib > ms.usable_disk_gib {
            return reply(
                &state,
                StatusCode::INSUFFICIENT_STORAGE,
                json!({
                    "error": {
                        "message": format!(
                            "insufficient disk space for staging: need {:.2} GiB, usable {:.2} GiB (free {:.2} GiB)",
                            needed_gib, ms.usable_disk_gib, ms.disk_free_gib
                        ),
                        "code": "insufficient_disk"
                    }
                }),
            );
        }
    }

    let staged_dir = state.state_dir.join("models").join("staged");
    if let Err(e) = std::fs::create_dir_all(&staged_dir) {
        return reply(
            &state,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": {"message": format!("cannot create staging directory: {e}"), "code": "stage_io_error"}}),
        );
    }
    let final_path = staged_dir.join(&filename);
    let part_path = staged_dir.join(format!("{filename}.part"));
    let mut part_file = match std::fs::File::create(&part_path) {
        Ok(f) => f,
        Err(e) => {
            return reply(
                &state,
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": {"message": format!("cannot create temp staging file: {e}"), "code": "stage_io_error"}}),
            );
        }
    };

    let mut body = req.into_body();
    let mut hasher = Sha256Hasher::new();
    let mut written: u64 = 0;
    while let Some(frame_res) = body.frame().await {
        match frame_res {
            Ok(frame) => {
                if let Some(chunk) = frame.data_ref() {
                    if !chunk.is_empty() {
                        if let Err(e) = part_file.write_all(chunk) {
                            drop(part_file);
                            let _ = std::fs::remove_file(&part_path);
                            return reply(
                                &state,
                                StatusCode::INTERNAL_SERVER_ERROR,
                                json!({"error": {"message": format!("failed writing staged bytes: {e}"), "code": "stage_write_failed"}}),
                            );
                        }
                        hasher.update(chunk);
                        written += chunk.len() as u64;
                    }
                }
            }
            Err(e) => {
                drop(part_file);
                let _ = std::fs::remove_file(&part_path);
                return reply(
                    &state,
                    StatusCode::BAD_REQUEST,
                    json!({"error": {"message": format!("body stream error: {e}"), "code": "stream_error"}}),
                );
            }
        }
    }
    let _ = part_file.flush();
    drop(part_file);

    let actual_sha = hasher.finalize_hex();
    if actual_sha != expected_sha {
        let _ = std::fs::remove_file(&part_path);
        return reply(
            &state,
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "error": {
                    "message": format!("SHA-256 mismatch: expected {expected_sha}, got {actual_sha}"),
                    "code": "checksum_mismatch",
                }
            }),
        );
    }

    let mut gguf_header_unverified = false;
    if filename.to_ascii_lowercase().ends_with(".gguf") {
        let cfg_val = load_state_config(&state.state_dir);
        let parsed_cfg = crate::config::Config::from_value(&cfg_val).unwrap_or_default();
        let trust_cfg = &parsed_cfg.router.discovery;
        match crate::finder::gguf_header::scan_gguf_file(
            &part_path,
            trust_cfg.inspect_gguf_templates,
        ) {
            Ok(crate::finder::gguf_header::GgufScanOutcome::Clean { .. }) => {}
            Ok(crate::finder::gguf_header::GgufScanOutcome::NonGgufMagic) => {
                if trust_cfg.strict_stage_gguf_header {
                    let _ = std::fs::remove_file(&part_path);
                    return reply(
                        &state,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        json!({
                            "error": {
                                "message": "staged .gguf file is missing GGUF magic header",
                                "code": "malformed_gguf_header",
                            }
                        }),
                    );
                }
                gguf_header_unverified = true;
            }
            Ok(crate::finder::gguf_header::GgufScanOutcome::MalformedGgufHeader(reason)) => {
                let _ = std::fs::remove_file(&part_path);
                return reply(
                    &state,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "error": {
                            "message": format!("malformed GGUF header: {reason}"),
                            "code": "malformed_gguf_header",
                        }
                    }),
                );
            }
            Ok(crate::finder::gguf_header::GgufScanOutcome::SuspiciousChatTemplate {
                findings,
            }) => {
                let _ = std::fs::remove_file(&part_path);
                return reply(
                    &state,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "error": {
                            "message": format!("suspicious GGUF chat_template rejected: {}", findings.join("; ")),
                            "code": "suspicious_chat_template",
                        }
                    }),
                );
            }
            Err(reason) => {
                let _ = std::fs::remove_file(&part_path);
                return reply(
                    &state,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "error": {
                            "message": reason,
                            "code": "malformed_gguf_header",
                        }
                    }),
                );
            }
        }
    }

    if let Err(e) = std::fs::rename(&part_path, &final_path) {
        let _ = std::fs::remove_file(&part_path);
        return reply(
            &state,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": {"message": format!("failed to finalize staged model: {e}"), "code": "stage_rename_failed"}}),
        );
    }

    let staged_license_id = if let Some(ref sc) = parsed_sidecar {
        if let Err(e) = crate::licensing::write_weight_sidecar(&final_path, sc) {
            return reply(
                &state,
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": {"message": format!("failed to persist license sidecar: {e}"), "code": "sidecar_write_failed"}}),
            );
        }
        Some(sc.license.license_id.clone())
    } else {
        None
    };

    if let Err(e) = register_staged_model_config(&StagedModelConfigArgs {
        state_dir: &state.state_dir,
        model_name: &model_name,
        staged_path: &final_path,
        size_bytes: written,
        sha256: &actual_sha,
        memory_gib,
        context,
        license_id: staged_license_id.as_deref(),
    }) {
        return reply(
            &state,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": {"message": e, "code": "config_update_failed"}}),
        );
    }

    if let Ok(mut disk_cfg) = crate::config::Config::load(&state.state_dir.join("config.json")) {
        if let Some(staged_spec) = disk_cfg.models.remove(&model_name) {
            let mut guard = state.rt.lock().await;
            guard.cfg.models.insert(model_name.clone(), staged_spec);
        }
    }

    state.events.emit_fields(
        MODEL_STAGED,
        EventFields::new()
            .node(state.node_id_opt())
            .model(Some(model_name.as_str())),
        json!({
            "filename": filename,
            "size_bytes": written,
            "sha256": actual_sha,
        }),
    );

    let mut resp_body = json!({
        "ok": true,
        "model": model_name,
        "filename": filename,
        "path": final_path.display().to_string(),
        "size_bytes": written,
        "sha256": actual_sha,
    });
    if gguf_header_unverified {
        resp_body["gguf_header_unverified"] = json!(true);
    }
    reply(&state, StatusCode::OK, resp_body)
}
