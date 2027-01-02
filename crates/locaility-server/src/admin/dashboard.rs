// crates/locaility-server/src/admin/dashboard.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Static SPA asset server for `GET /dashboard` and `GET /dashboard/{*path}`.
//!
//! Serves the embedded SvelteKit + Tailwind v4 + DaisyUI v5 bundle compiled by
//! `crates/locaility-dashboard/build.rs` (zero CDN). Immutable hashed assets under
//! `_app/immutable/*` receive long-lived `immutable` cache headers, missing
//! `_app/*` or dotted asset paths return `404 Not Found` (never HTML), and
//! extensionless client routes fall back to `200.html` with `no-store`.

use axum::body::Body;
use axum::extract::Path;
use axum::http::{header, StatusCode};
use axum::response::Response;

#[cfg(test)]
pub use locaility_dashboard::ASSETS;
pub use locaility_dashboard::{lookup_asset, FALLBACK_HTML};

const CACHE_IMMUTABLE: &str = "public, max-age=31536000, immutable";
const CACHE_NO_STORE: &str = "no-store";

fn asset_response(
    content_type: &'static str,
    cache_control: &'static str,
    bytes: &'static [u8],
) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, cache_control)
        .header("referrer-policy", "no-referrer")
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// GET / handler. Redirects visitors to the live dashboard.
pub async fn redirect_root() -> axum::response::Redirect {
    axum::response::Redirect::temporary("/dashboard")
}

/// GET /dashboard handler. Serves the SvelteKit SPA fallback shell (`200.html`).
pub async fn handle() -> Response {
    asset_response("text/html; charset=utf-8", CACHE_NO_STORE, FALLBACK_HTML)
}

/// GET /dashboard/{*path} handler. Serves embedded static assets or the SPA fallback.
pub async fn handle_subpath(Path(path): Path<String>) -> Response {
    let clean = path.trim_start_matches('/');
    if clean.is_empty() {
        return handle().await;
    }

    if clean.contains('\\') || clean.contains('\0') || clean.split('/').any(|seg| seg == "..") {
        return crate::error::not_found_response(&format!("/dashboard/{clean}"));
    }

    if clean == "200.html" {
        return handle().await;
    }

    if let Some((content_type, is_immutable, bytes)) = lookup_asset(clean) {
        let cache = if is_immutable {
            CACHE_IMMUTABLE
        } else {
            CACHE_NO_STORE
        };
        return asset_response(content_type, cache, bytes);
    }

    let last_segment = clean.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if clean.starts_with("_app/") || last_segment.contains('.') {
        return crate::error::not_found_response(&format!("/dashboard/{clean}"));
    }

    handle().await
}

#[cfg(test)]
#[path = "dashboard_tests.rs"]
mod tests;
