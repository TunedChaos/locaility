// crates/locaility-server/src/admin/openapi.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Built-in OpenAPI 3.1.0 specification endpoint (`GET /openapi.json`),
//! unified single-file LLM Markdown reference (`GET /llms.txt`, `/LLM.txt`,
//! `/llm.txt`, `/llms-full.txt`), and documentation redirect (`GET /docs`,
//! `GET /api-docs` -> `/dashboard/api`).

#[path = "openapi_llms.rs"]
mod llms;
#[path = "openapi_paths_admin.rs"]
mod paths_admin;
#[path = "openapi_paths_core.rs"]
mod paths_core;

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{CONTENT_TYPE, HOST, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Redirect, Response};
use serde_json::{json, Map, Value};

use crate::error::json_response;
use crate::state::AppState;

/// Redirect `GET /docs` and `GET /api-docs` to `/dashboard/api` inside the
/// persistent Gateway navigation shell.
pub async fn redirect_docs() -> Redirect {
    Redirect::temporary("/dashboard/api")
}

fn resolve_server_url(state: &AppState, headers: &HeaderMap) -> String {
    if let Some(host_hdr) = headers
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(['/', '?', '#', '@']))
    {
        return format!("http://{host_hdr}");
    }
    let (host, port) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        (cfg.gateway.host.clone(), cfg.gateway.port)
    };
    let host_fmt = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host
    };
    format!("http://{host_fmt}:{port}")
}

/// Build the complete OpenAPI 3.1.0 JSON specification for `locaility-gateway`.
pub fn build_openapi_document(server_url: &str, admin_auth_configured: bool) -> Value {
    let mut paths = Map::new();
    paths_core::insert_core_paths(&mut paths);
    paths_admin::insert_admin_paths(&mut paths);

    let auth_note = if admin_auth_configured {
        "Admin endpoints currently require `Authorization: Bearer <token>` on this gateway."
    } else {
        "Loopback gateway currently accepts unauthenticated admin calls unless `gateway.admin_token_env` is set."
    };

    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "LocAIlity Gateway HTTP API",
            "version": crate::kit::VERSION,
            "summary": "Unified OpenAI, Anthropic, Responses, Event Bus, and Fleet Control Plane API for LocAIlity.",
            "description": format!(
                "Local-first multi-node inference coordinator, adaptive bandit router, slot/queue scheduler, and telemetry control plane. {auth_note}"
            ),
            "license": {
                "name": "AGPL-3.0-or-later"
            }
        },
        "servers": [
            {
                "url": server_url,
                "description": "Active LocAIlity Gateway instance"
            }
        ],
        "tags": [
            { "name": "Inference & Protocols", "description": "OpenAI (/v1/chat/completions, /v1/completions, /v1/embeddings, /v1/models), Anthropic (/v1/messages), and OpenAI Responses (/v1/responses) endpoints." },
            { "name": "Health & Event Bus", "description": "Liveness probe, OpenAPI discovery, SSE/WebSocket event streams, and blocking event waits." },
            { "name": "Slots & Nodes", "description": "Local and remote worker slot inspection, model load/unload, node discovery, and LAN model staging." },
            { "name": "Queue, Tasks & Placement", "description": "Live streams, FIFO model queues, prompt cancellation, persistent task holds, and multi-subtask placement leases." },
            { "name": "Router, Models & Benchmarks", "description": "Bandit right-sizing decisions, challenger radar, 4-tier hardware fit matrix, parameter profiles, and speed/calibration benchmarks." },
            { "name": "Telemetry & Energy", "description": "Local vs cloud usage ROI, multi-range history analytics, process forensics monitor, and GPU/CPU/UPS energy telemetry." },
            { "name": "Control Plane & Webhooks", "description": "Typed config inspection/patching, staged idle mutations, backups, remote worker control, and outbound event webhooks." }
        ],
        "components": {
            "securitySchemes": {
                "AdminBearerAuth": {
                    "type": "http",
                    "scheme": "bearer",
                    "description": "Bearer token from the environment variable named by `gateway.admin_token_env` (default `LOCAILITY_ADMIN_TOKEN`). Required for non-loopback binds and whenever the token env var is set."
                }
            },
            "parameters": paths_core::common_header_parameters(),
            "schemas": {
                "GatewayError": {
                    "type": "object",
                    "required": ["error"],
                    "properties": {
                        "error": {
                            "type": "object",
                            "required": ["message", "code", "type"],
                            "properties": {
                                "message": { "type": "string" },
                                "code": { "type": "string" },
                                "type": { "type": "string" }
                            }
                        }
                    }
                }
            }
        },
        "paths": Value::Object(paths)
    })
}

/// `GET /openapi.json` handler.
pub async fn handle_openapi_json(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let server_url = resolve_server_url(&state, &headers);
    let auth_req = crate::admin::token_required(&state);
    let doc = build_openapi_document(&server_url, auth_req);
    json_response(StatusCode::OK, &doc)
}

/// Build the unified single-file `llms.txt` Markdown document for `locaility-gateway`.
pub fn build_llms_txt(server_url: &str, admin_auth_configured: bool) -> String {
    let doc = build_openapi_document(server_url, admin_auth_configured);
    llms::render_llms_txt(&doc, server_url, admin_auth_configured)
}

/// `GET /llms.txt` (and `/LLM.txt`, `/llm.txt`, `/llms-full.txt`) handler.
pub async fn handle_llms_txt(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let server_url = resolve_server_url(&state, &headers);
    let auth_req = crate::admin::token_required(&state);
    let markdown = build_llms_txt(&server_url, auth_req);
    let mut resp = Response::new(Body::from(markdown));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    #[test]
    fn openapi_spec_covers_all_frozen_admin_endpoints_and_core_routes() {
        let doc = build_openapi_document("http://127.0.0.1:18765", false);
        assert_eq!(doc["openapi"], json!("3.1.0"));
        assert_eq!(doc["info"]["version"], json!(crate::kit::VERSION));

        let paths = doc["paths"].as_object().expect("paths object");
        for core in [
            "/health",
            "/openapi.json",
            "/v1/models",
            "/v1/chat/completions",
            "/v1/completions",
            "/v1/embeddings",
            "/v1/images/generations",
            "/v1/3d/generations",
            "/v1/videos/generations",
            "/v1/audio/transcriptions",
            "/v1/audio/translations",
            "/v1/audio/speech",
            "/v1/messages",
            "/v1/responses",
            "/events",
            "/events/ws",
            "/events/wait",
        ] {
            assert!(paths.contains_key(core), "missing core path {core}");
        }

        let contract_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("docs")
            .join("interface-contract.json");
        let raw = std::fs::read_to_string(&contract_path).expect("read interface-contract.json");
        let contract: Value = serde_json::from_str(&raw).expect("parse interface-contract.json");
        let endpoints = contract["admin_api"]["endpoints"]
            .as_array()
            .expect("admin_api.endpoints");

        let mut contract_paths = BTreeSet::new();
        for ep in endpoints {
            let p = ep["path"].as_str().expect("endpoint path");
            contract_paths.insert(p.to_string());
            let item = paths
                .get(p)
                .unwrap_or_else(|| panic!("OpenAPI spec missing frozen admin path {p}"));
            let methods = ep["methods"].as_array().expect("endpoint methods");
            for m in methods {
                let m_low = m.as_str().unwrap().to_ascii_lowercase();
                assert!(
                    item.get(&m_low).is_some(),
                    "OpenAPI spec path {p} missing method {m_low}"
                );
            }
        }

        let spec_admin_paths: BTreeSet<String> = paths
            .keys()
            .filter(|k| k.starts_with("/admin"))
            .cloned()
            .collect();
        assert_eq!(
            spec_admin_paths, contract_paths,
            "OpenAPI /admin/* paths drifted from docs/interface-contract.json"
        );
    }

    #[test]
    fn llms_txt_covers_every_openapi_operation_without_dashes() {
        let doc = build_openapi_document("http://127.0.0.1:18765", true);
        let md = build_llms_txt("http://127.0.0.1:18765", true);

        assert!(md.starts_with("# LocAIlity Gateway HTTP API (v"));
        assert!(md.contains("http://127.0.0.1:18765/openapi.json"));
        assert!(md.contains("http://127.0.0.1:18765/llms.txt"));
        assert!(md.contains("http://127.0.0.1:18765/LLM.txt"));
        assert!(md.contains("X-LOCAILITY-Slot-UUID"));
        assert!(
            !md.contains('\u{2014}') && !md.contains('\u{2013}'),
            "llms.txt must not contain em-dashes or en-dashes"
        );

        let paths = doc["paths"].as_object().expect("paths object");
        for (path, item) in paths {
            for method in ["get", "post", "put", "patch", "delete"] {
                if item.get(method).is_some() {
                    let heading = format!("#### `{} {path}`", method.to_ascii_uppercase());
                    assert!(
                        md.contains(&heading),
                        "llms.txt missing operation heading: {heading}"
                    );
                }
            }
        }
    }
}
