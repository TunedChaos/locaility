// gateway/src/dashboard.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! GET /dashboard: a self-contained live view (zero CDN) of gateway health,
//! slots, queue, usage ROI, and the live prompt/output grid (issue #17).
//! The page prefers live updates over /dashboard/ws (snapshot plus per-slot
//! {"type": "live"} pushes) and falls back to polling /health, /admin/slots,
//! /admin/queue, /admin/usage, and /admin/live every 2 seconds. An optional
//! admin token (stored in localStorage) is attached so the admin endpoints
//! work when gateway.admin_token_env is configured. Every card and section
//! has a collapse toggle whose state persists per browser in localStorage.

use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::Response;

const HTML_TEMPLATE: &str = include_str!("dashboard_assets/index.html");
const STYLE_CSS: &str = include_str!("dashboard_assets/style.css");
const CARDS_JS: &str = include_str!("dashboard_assets/cards.js");
const LIVE_WS_JS: &str = include_str!("dashboard_assets/live_ws.js");
const LIVE_UPCOMING_JS: &str = include_str!("dashboard_assets/live_upcoming.js");
const CHARTS_JS: &str = include_str!("dashboard_assets/charts.js");
const SPEED_JS: &str = include_str!("dashboard_assets/speed.js");
const PROFILES_JS: &str = include_str!("dashboard_assets/profiles.js");
const LAYOUT_JS: &str = include_str!("dashboard_assets/layout.js");

fn rendered_page() -> &'static str {
    static PAGE: OnceLock<String> = OnceLock::new();
    PAGE.get_or_init(|| {
        let mut script = String::with_capacity(
            CARDS_JS.len()
                + LIVE_WS_JS.len()
                + LIVE_UPCOMING_JS.len()
                + CHARTS_JS.len()
                + SPEED_JS.len()
                + PROFILES_JS.len()
                + LAYOUT_JS.len()
                + 14,
        );
        script.push_str(CARDS_JS);
        script.push('\n');
        script.push_str(LIVE_WS_JS);
        script.push('\n');
        script.push_str(LIVE_UPCOMING_JS);
        script.push('\n');
        script.push_str(CHARTS_JS);
        script.push('\n');
        script.push_str(SPEED_JS);
        script.push('\n');
        script.push_str(PROFILES_JS);
        script.push('\n');
        script.push_str(LAYOUT_JS);
        HTML_TEMPLATE
            .replace("/*__DASHBOARD_STYLE__*/", STYLE_CSS)
            .replace("/*__DASHBOARD_SCRIPT__*/", &script)
    })
}

/// GET / handler. Redirects visitors to the live dashboard.
pub async fn redirect_root() -> axum::response::Redirect {
    axum::response::Redirect::temporary("/dashboard")
}

/// GET /dashboard handler. Serves the self-contained HTML page.
pub async fn handle() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header("referrer-policy", "no-referrer")
        .body(Body::from(rendered_page()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

#[cfg(test)]
#[path = "dashboard_tests.rs"]
mod tests;
