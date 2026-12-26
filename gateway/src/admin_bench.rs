// gateway/src/admin_bench.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `GET /admin/bench/speed`: latest stored throughput benchmarks per `(model, mode)`
//! from `speed_benchmarks` (issue #85). Same admin auth as `/admin/slots`.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use crate::bench::speed_store::{latest_by_model, open as open_speed_store, SpeedBenchRow};
use crate::error::{json_response, unauthorized_response};
use crate::state::AppState;

/// `GET /admin/bench/speed`: returns `{"source": "measured" | "empty", "results": [...]}`.
pub async fn speed(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let state_dir = crate::resources::state_dir();
    let payload = tokio::task::spawn_blocking(move || build_speed_payload(&state_dir))
        .await
        .unwrap_or_else(|_| json!({ "source": "empty", "results": [] }));
    json_response(StatusCode::OK, &payload)
}

pub fn build_speed_payload(state_dir: &std::path::Path) -> Value {
    if !state_dir.join("locaility.db").is_file() {
        return json!({ "source": "empty", "results": [] });
    }
    let Ok(conn) = open_speed_store(state_dir) else {
        return json!({ "source": "empty", "results": [] });
    };
    let rows = latest_by_model(&conn, None).unwrap_or_default();
    if rows.is_empty() {
        return json!({ "source": "empty", "results": [] });
    }
    let results: Vec<Value> = rows.iter().map(SpeedBenchRow::to_json).collect();
    json!({
        "source": "measured",
        "results": results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_speed_payload_reports_empty_then_measured() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-admin-bench");
        assert_eq!(build_speed_payload(&dir)["source"], "empty");
        let conn = open_speed_store(&dir).unwrap();
        let row = SpeedBenchRow {
            id: None,
            measured_at: "2026-12-26T08:00:00Z".to_string(),
            mode: "served".to_string(),
            model: "qwen4".to_string(),
            hf_repo: Some("org/qwen4".to_string()),
            quant: Some("IQ4_XS".to_string()),
            file_bytes: None,
            arch: Some("moe".to_string()),
            active_params_b: None,
            ctx: Some(131072),
            backend: Some("Vulkan".to_string()),
            device: Some("Vulkan0".to_string()),
            backend_build: Some("13146".to_string()),
            profile: Some("llamacpp-single".to_string()),
            gpu_class: Some("RDNA3".to_string()),
            gpu_memory_gib: Some(24.0),
            pp_tok_s: Some(2400.0),
            tg_tok_s: Some(152.3),
            tg_stddev: Some(0.4),
            ttft_ms: Some(18.2),
            repeats: 5,
            details: json!({"settings": {"flash-attn": "on"}}),
        };
        crate::bench::speed_store::insert_speed_run(&conn, &row).unwrap();
        drop(conn);
        let p = build_speed_payload(&dir);
        assert_eq!(p["source"], "measured");
        assert_eq!(p["results"][0]["model"], "qwen4");
        assert_eq!(p["results"][0]["tg_tok_s"], 152.3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
