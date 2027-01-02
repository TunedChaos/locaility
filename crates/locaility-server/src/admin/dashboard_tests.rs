// crates/locaility-server/src/admin/dashboard_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use axum::extract::Path;
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use http_body_util::BodyExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::config::Config;
use crate::controller::Controller;
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_state_dir(tag: &str) -> std::path::PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "locaility-dash-test-{tag}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn body_string(resp: Response) -> String {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn header_str(resp: &Response, name: impl axum::http::header::AsHeaderName) -> &str {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

async fn raw_http_request(addr: SocketAddr, req_text: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(req_text.as_bytes()).await.unwrap();
    let _ = stream.flush().await;
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        stream.read_to_end(&mut buf),
    )
    .await;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (status, text)
}

#[tokio::test]
async fn root_redirects_temporarily_to_dashboard() {
    let resp = redirect_root().await.into_response();
    assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(header_str(&resp, header::LOCATION), "/dashboard");
}

#[tokio::test]
async fn dashboard_handle_serves_sveltekit_fallback_html_with_security_headers() {
    let resp = handle().await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        header_str(&resp, header::CONTENT_TYPE),
        "text/html; charset=utf-8"
    );
    assert_eq!(header_str(&resp, header::CACHE_CONTROL), "no-store");
    assert_eq!(header_str(&resp, "referrer-policy"), "no-referrer");

    let html = body_string(resp).await;
    assert!(html.to_ascii_lowercase().contains("<!doctype html>"));
    assert!(html.contains("locaility gateway"));
    assert!(html.contains("data-theme=\"locaility-dark\""));
    assert!(html.contains("/dashboard/_app/immutable/"));
}

#[tokio::test]
async fn immutable_js_and_css_assets_are_served_with_long_lived_cache_headers() {
    assert!(!ASSETS.is_empty(), "ASSETS bundle must be non-empty");

    let (js_path, _, js_imm, _) = ASSETS
        .iter()
        .copied()
        .find(|(p, _, _, _)| p.starts_with("_app/immutable/") && p.ends_with(".js"))
        .expect("expected at least one _app/immutable/*.js asset");
    assert!(js_imm);

    let (css_path, _, css_imm, _) = ASSETS
        .iter()
        .copied()
        .find(|(p, _, _, _)| p.starts_with("_app/immutable/") && p.ends_with(".css"))
        .expect("expected at least one _app/immutable/*.css asset");
    assert!(css_imm);

    let js_resp = handle_subpath(Path(js_path.to_string())).await;
    assert_eq!(js_resp.status(), StatusCode::OK);
    assert!(
        header_str(&js_resp, header::CONTENT_TYPE).starts_with("application/javascript"),
        "unexpected JS content-type: {}",
        header_str(&js_resp, header::CONTENT_TYPE)
    );
    assert_eq!(
        header_str(&js_resp, header::CACHE_CONTROL),
        "public, max-age=31536000, immutable"
    );
    assert_eq!(header_str(&js_resp, "referrer-policy"), "no-referrer");

    let css_resp = handle_subpath(Path(css_path.to_string())).await;
    assert_eq!(css_resp.status(), StatusCode::OK);
    assert!(
        header_str(&css_resp, header::CONTENT_TYPE).starts_with("text/css"),
        "unexpected CSS content-type: {}",
        header_str(&css_resp, header::CONTENT_TYPE)
    );
    assert_eq!(
        header_str(&css_resp, header::CACHE_CONTROL),
        "public, max-age=31536000, immutable"
    );
    assert_eq!(header_str(&css_resp, "referrer-policy"), "no-referrer");
}

#[tokio::test]
async fn spa_deep_links_return_fallback_html_with_no_store() {
    let expected = String::from_utf8_lossy(FALLBACK_HTML);
    for route in [
        "live",
        "nodes",
        "models",
        "energy",
        "control",
        "control/nodes",
    ] {
        let resp = handle_subpath(Path(route.to_string())).await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "route `{route}` should return 200"
        );
        assert_eq!(
            header_str(&resp, header::CONTENT_TYPE),
            "text/html; charset=utf-8"
        );
        assert_eq!(header_str(&resp, header::CACHE_CONTROL), "no-store");
        assert_eq!(header_str(&resp, "referrer-policy"), "no-referrer");
        let html = body_string(resp).await;
        assert_eq!(html, expected);
    }
}

#[tokio::test]
async fn missing_assets_and_traversal_paths_return_404_not_html() {
    for bad in [
        "_app/immutable/missing.js",
        "_app/version-missing",
        "missing.css",
        "missing.png",
        "../secret",
        "control/../secret",
        "bad\\path",
        "bad\0path",
    ] {
        let resp = handle_subpath(Path(bad.to_string())).await;
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "path `{bad}` must return 404 Not Found"
        );
        assert!(
            !header_str(&resp, header::CONTENT_TYPE).contains("text/html"),
            "missing asset `{bad}` must never masquerade as HTML"
        );
    }
}

#[test]
fn bundle_contains_zero_external_cdn_references() {
    let fallback_text = String::from_utf8_lossy(FALLBACK_HTML);
    assert!(!fallback_text.contains("https://cdn."));
    assert!(!fallback_text.contains("http://cdn."));

    for (rel_path, mime, _, bytes) in ASSETS.iter().copied() {
        if mime.starts_with("text/")
            || mime.starts_with("application/javascript")
            || mime == "application/json"
        {
            let text = String::from_utf8_lossy(bytes);
            assert!(
                !text.contains("https://cdn.") && !text.contains("http://cdn."),
                "external CDN string found in {rel_path}"
            );
        }
    }
}

#[tokio::test]
async fn router_serves_dashboard_routes_trailing_slash_and_preserves_ws() {
    let dir = temp_state_dir("router");
    let usage = Arc::new(UsageDb::new(&dir).unwrap());
    let holds = TaskHolds::new(&dir.join("locaility.db"), 3600, 60, 60, 60, 5).unwrap();
    let cfg = Arc::new(RwLock::new(Config::default()));
    let sched = Scheduler::new(Arc::clone(&cfg), Controller::Static);
    let state = AppState::new(
        cfg,
        sched,
        Controller::Static,
        usage,
        holds,
        Some(dir.join("config.json")),
    );

    // Building crate::router must not panic on Axum 0.8 matchit route registration.
    let app = crate::router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    for path in ["/dashboard", "/dashboard/", "/dashboard/control"] {
        let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let (status, raw) = raw_http_request(addr, &req).await;
        assert_eq!(status, 200, "expected 200 for {path}, got:\n{raw}");
        assert!(
            raw.contains("locaility gateway"),
            "expected dashboard HTML for {path}"
        );
    }

    let missing_req = "GET /dashboard/_app/immutable/missing.js HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    let (missing_status, _) = raw_http_request(addr, missing_req).await;
    assert_eq!(missing_status, 404);

    // Verify /dashboard/{*path} does NOT shadow /dashboard/ws:
    // a WebSocket upgrade handshake hits dashboard_ws::handle (101 Switching Protocols).
    let ws_req = concat!(
        "GET /dashboard/ws HTTP/1.1\r\n",
        "Host: 127.0.0.1\r\n",
        "Connection: Upgrade\r\n",
        "Upgrade: websocket\r\n",
        "Sec-WebSocket-Version: 13\r\n",
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    let (ws_status, ws_raw) = raw_http_request(addr, ws_req).await;
    assert_eq!(
        ws_status, 101,
        "/dashboard/ws should upgrade via dashboard_ws::handle, got:\n{ws_raw}"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn locaility_dashboard_crate_isolates_build_rs_and_lookup_asset() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(
        !manifest_dir.join("build.rs").exists(),
        "SvelteKit build.rs must be isolated in crates/locaility-dashboard/build.rs"
    );
    let (js_path, _, _, _) = locaility_dashboard::ASSETS
        .iter()
        .copied()
        .find(|(p, _, _, _)| p.starts_with("_app/immutable/") && p.ends_with(".js"))
        .expect("expected immutable js asset");
    let (mime, imm, bytes) = locaility_dashboard::lookup_asset(js_path).expect("lookup_asset hit");
    assert!(mime.starts_with("application/javascript"));
    assert!(imm);
    assert!(!bytes.is_empty());
    assert!(locaility_dashboard::lookup_asset("_app/immutable/missing.js").is_none());
}
