// crates/locaility-cli/tests/http_security.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Black-box tests for localhost hardening: strict Host allowlist
//! (DNS-rebinding defense), CSRF/Origin/Sec-Fetch-Site checks on mutations
//! and WebSocket upgrades, JSON Content-Type enforcement, admin-token gating
//! on /admin/live, webhook SSRF lockdown, callback-URL validation, and the
//! node agent guard. Non-loopback targets use TEST-NET addresses that are
//! never routable.

mod common;

use common::{http_req, post_json, raw_http, FakeBackend, GatewayProc, HttpResponse, NodeProc};
use serde_json::{json, Value};

const ADMIN_TOKEN_ENV: &str = "LOCAILITY_HTTPSEC_ADMIN";
const ADMIN_TOKEN: &str = "httpsec-blackbox-token-0123456789";

const TRUSTED_HOST: &str = "trusted.example";
const HOOK_EXACT_HOST: &str = "hooks.example.com";
const HOOK_WILDCARD_ENTRY: &str = "*.sub.example.com";

// TEST-NET-2 addresses: never routable, safe as webhook/callback targets.
const NON_LOOPBACK_HOOK: &str = "http://198.51.100.10/hook";
const CALLBACK_URL_REJECT: &str = "http://198.51.100.30/notify";

fn base_cfg(fake_url: &str) -> Value {
    json!({
        "runtime": "static",
        "gateway": {"queue_timeout_s": 2, "max_queue": 3},
        "slots": [{
            "name": "slot1", "role": "general", "memory_gib": 10,
            "max_concurrency": 1, "tensor_parallel_size": 1,
        }],
        "models": {
            "alpha": {"memory_gib": 8, "url": fake_url, "load_delay_ms": 100},
        },
    })
}

async fn start_gateway_a(tag: &str, fake_url: &str) -> GatewayProc {
    let mut cfg = base_cfg(fake_url);
    cfg["gateway"]["allowed_hosts"] = json!([TRUSTED_HOST]);
    cfg["gateway"]["webhook_allowed_hosts"] = json!([HOOK_EXACT_HOST, HOOK_WILDCARD_ENTRY]);
    GatewayProc::start(tag, cfg, &[]).await
}

async fn start_gateway_b(tag: &str, fake_url: &str) -> GatewayProc {
    let mut cfg = base_cfg(fake_url);
    cfg["gateway"]["admin_token_env"] = json!(ADMIN_TOKEN_ENV);
    GatewayProc::start(tag, cfg, &[(ADMIN_TOKEN_ENV, ADMIN_TOKEN)]).await
}

/// Send a hand-built HTTP/1.1 request with full control over headers.
async fn raw_lines(port: u16, lines: &[String], body: &[u8]) -> HttpResponse {
    let mut raw = lines.join("\r\n");
    raw.push_str("\r\n\r\n");
    let mut buf = raw.into_bytes();
    buf.extend_from_slice(body);
    raw_http(port, &buf).await
}

async fn raw_health(port: u16, host: Option<&str>, extra: &[&str]) -> HttpResponse {
    let mut lines: Vec<String> = vec![
        "GET /health HTTP/1.1".to_string(),
        "Connection: close".to_string(),
    ];
    if let Some(h) = host {
        lines.push(format!("Host: {h}"));
    }
    for e in extra {
        lines.push((*e).to_string());
    }
    raw_lines(port, &lines, &[]).await
}

fn assert_err(resp: &HttpResponse, status: u16, code: &str) {
    assert_eq!(resp.status, status, "body: {}", resp.text());
    assert_eq!(
        resp.json()["error"]["code"].as_str(),
        Some(code),
        "body: {}",
        resp.text()
    );
}

/// POST /admin/reload with the given extra headers (same-origin by default).
async fn post_reload(port: u16, headers: &[(&str, &str)]) -> HttpResponse {
    http_req(port, "POST", "/admin/reload", headers, b"").await
}

async fn add_hook(port: u16, body: Value) -> HttpResponse {
    post_json(port, "/admin/webhooks", &body, &[]).await
}

fn hook(id: &str, url: &str, extra: Value) -> Value {
    let mut body = json!({"id": id, "url": url, "events": ["slot.open"]});
    if let Some(map) = extra.as_object() {
        body.as_object_mut()
            .expect("hook body is an object")
            .extend(map.clone());
    }
    body
}

// ---------------------------------------------------------------------------
// Host allowlist
// ---------------------------------------------------------------------------

#[tokio::test]
async fn host_allowlist_is_strict() {
    let fake = FakeBackend::start().await;
    let gw = start_gateway_a("httpsec-host", &fake.url).await;
    let port = gw.port;

    // Loopback and allowlisted hosts pass, case-insensitively.
    for host in [
        format!("127.0.0.1:{port}"),
        "localhost".to_string(),
        format!("[::1]:{port}"),
        TRUSTED_HOST.to_string(),
        TRUSTED_HOST.to_uppercase(),
    ] {
        let resp = raw_health(port, Some(&host), &[]).await;
        assert_eq!(resp.status, 200, "Host {host:?} rejected: {}", resp.text());
    }

    // Unlisted host.
    assert_err(
        &raw_health(port, Some("evil.example"), &[]).await,
        403,
        "host_forbidden",
    );

    // Subdomain of an allowlisted name must not pass: wildcards would
    // reintroduce DNS rebinding through attacker-controlled subdomains.
    assert_err(
        &raw_health(port, Some(&format!("sub.{TRUSTED_HOST}")), &[]).await,
        403,
        "host_forbidden",
    );

    // Missing Host header.
    assert_err(&raw_health(port, None, &[]).await, 403, "host_forbidden");

    // Duplicate Host headers.
    assert_err(
        &raw_health(
            port,
            Some(&format!("127.0.0.1:{port}")),
            &["Host: 127.0.0.1"],
        )
        .await,
        403,
        "host_forbidden",
    );

    // Malformed Host headers.
    let user_host = format!("user@127.0.0.1:{port}");
    for bad in ["host:port:x", "bad host", "user@evil.example", &user_host] {
        let resp = raw_health(port, Some(bad), &[]).await;
        assert_err(&resp, 403, "host_forbidden");
    }
}

// ---------------------------------------------------------------------------
// CSRF / Origin / Sec-Fetch-Site gauntlet
// ---------------------------------------------------------------------------

#[tokio::test]
async fn csrf_origin_and_fetch_metadata_gauntlet() {
    let fake = FakeBackend::start().await;
    let gw = start_gateway_a("httpsec-csrf", &fake.url).await;
    let port = gw.port;

    // Cross-site fetch metadata.
    assert_err(
        &post_reload(port, &[("Sec-Fetch-Site", "cross-site")]).await,
        403,
        "csrf_forbidden",
    );

    // Cross-site and malformed Origin values.
    for origin in [
        "http://evil.example".to_string(),
        "https://evil.example/path".to_string(),
        format!("http://127.0.0.1:{port}/path"),
        "http://127.0.0.1:".to_string(),
        "null".to_string(),
        "file:///etc/passwd".to_string(),
    ] {
        let resp = post_reload(port, &[("Origin", &origin)]).await;
        assert_err(&resp, 403, "csrf_forbidden");
    }

    // Duplicate CSRF headers are rejected (raw requests).
    let dup_origin = [
        "POST /admin/reload HTTP/1.1".to_string(),
        format!("Host: 127.0.0.1:{port}"),
        format!("Origin: http://127.0.0.1:{port}"),
        format!("Origin: http://evil.example:{port}"),
        "Content-Length: 0".to_string(),
        "Connection: close".to_string(),
    ];
    assert_err(
        &raw_lines(port, &dup_origin, &[]).await,
        403,
        "csrf_forbidden",
    );
    let dup_fetch = [
        "POST /admin/reload HTTP/1.1".to_string(),
        format!("Host: 127.0.0.1:{port}"),
        "Sec-Fetch-Site: same-origin".to_string(),
        "Sec-Fetch-Site: cross-site".to_string(),
        "Content-Length: 0".to_string(),
        "Connection: close".to_string(),
    ];
    assert_err(
        &raw_lines(port, &dup_fetch, &[]).await,
        403,
        "csrf_forbidden",
    );

    // IPv6 same-origin passes.
    let v6 = [
        "POST /admin/reload HTTP/1.1".to_string(),
        format!("Host: [::1]:{port}"),
        format!("Origin: http://[::1]:{port}"),
        "Sec-Fetch-Site: same-origin".to_string(),
        "Content-Length: 0".to_string(),
        "Connection: close".to_string(),
    ];
    assert_eq!(raw_lines(port, &v6, &[]).await.status, 200);

    // Foreign but allowlisted Origin: passes the host allowlist but does not
    // match the request Host, so it is still cross-site.
    assert_err(
        &post_reload(port, &[("Origin", &format!("http://{TRUSTED_HOST}"))]).await,
        403,
        "csrf_forbidden",
    );

    // Origin port must match.
    assert_err(
        &post_reload(
            port,
            &[("Origin", &format!("http://127.0.0.1:{}", port + 1))],
        )
        .await,
        403,
        "csrf_forbidden",
    );

    // Same-origin and originless requests pass.
    assert_eq!(
        post_reload(
            port,
            &[
                ("Origin", &format!("http://127.0.0.1:{port}")),
                ("Sec-Fetch-Site", "same-origin"),
            ],
        )
        .await
        .status,
        200
    );
    // Non-browser clients send no Origin at all and still pass.
    assert_eq!(post_reload(port, &[]).await.status, 200);
}

// ---------------------------------------------------------------------------
// WebSocket upgrade origin
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ws_upgrade_origin_enforced() {
    let fake = FakeBackend::start().await;
    let gw = start_gateway_a("httpsec-ws", &fake.url).await;
    let port = gw.port;

    // Cross-site upgrade is rejected by the security layer.
    let cross_site = [
        "GET /dashboard/ws HTTP/1.1".to_string(),
        format!("Host: 127.0.0.1:{port}"),
        "Upgrade: websocket".to_string(),
        "Connection: Upgrade".to_string(),
        "Sec-Fetch-Site: cross-site".to_string(),
    ];
    assert_err(
        &raw_lines(port, &cross_site, &[]).await,
        403,
        "csrf_forbidden",
    );

    // Same-origin upgrade passes the gauntlet and is rejected by the WS
    // handshake itself (no Sec-WebSocket-Key), not by the security layer.
    let same_origin = [
        "GET /dashboard/ws HTTP/1.1".to_string(),
        format!("Host: 127.0.0.1:{port}"),
        "Upgrade: websocket".to_string(),
        "Connection: Upgrade".to_string(),
        format!("Origin: http://127.0.0.1:{port}"),
    ];
    assert_eq!(raw_lines(port, &same_origin, &[]).await.status, 400);
}

// ---------------------------------------------------------------------------
// Content-Type enforcement
// ---------------------------------------------------------------------------

#[tokio::test]
async fn content_type_enforcement() {
    let fake = FakeBackend::start().await;
    let gw = start_gateway_a("httpsec-ct", &fake.url).await;
    let port = gw.port;

    // Non-JSON Content-Type is rejected.
    assert_err(
        &post_reload(port, &[("Content-Type", "text/plain")]).await,
        415,
        "unsupported_media_type",
    );

    // JSON and vendor JSON Content-Types pass.
    assert_eq!(
        post_reload(port, &[("Content-Type", "application/json")])
            .await
            .status,
        200
    );
    assert_eq!(
        post_reload(port, &[("Content-Type", "application/vnd.api+json")])
            .await
            .status,
        200
    );

    // Missing Content-Type with a body is rejected.
    let with_body = [
        "POST /admin/reload HTTP/1.1".to_string(),
        format!("Host: 127.0.0.1:{port}"),
        "Content-Length: 2".to_string(),
        "Connection: close".to_string(),
    ];
    assert_err(
        &raw_lines(port, &with_body, b"{}").await,
        415,
        "unsupported_media_type",
    );

    // Missing Content-Type with an empty body passes.
    let empty = [
        "POST /admin/reload HTTP/1.1".to_string(),
        format!("Host: 127.0.0.1:{port}"),
        "Connection: close".to_string(),
    ];
    assert_eq!(raw_lines(port, &empty, &[]).await.status, 200);
}

// ---------------------------------------------------------------------------
// /admin/live token gating
// ---------------------------------------------------------------------------

#[tokio::test]
async fn admin_live_requires_token_when_configured() {
    let fake = FakeBackend::start().await;
    let gw_a = start_gateway_a("httpsec-live-a", &fake.url).await;
    let gw_b = start_gateway_b("httpsec-live-b", &fake.url).await;

    // Open gateway serves /admin/live without a token.
    let resp = http_req(gw_a.port, "GET", "/admin/live", &[], b"").await;
    assert_eq!(resp.status, 200);
    assert!(resp.json().is_object());

    // Token gateway requires the token even from loopback.
    let resp = http_req(gw_b.port, "GET", "/admin/live", &[], b"").await;
    assert_eq!(resp.status, 401);
    let resp = http_req(
        gw_b.port,
        "GET",
        "/admin/live",
        &[("Authorization", "Bearer wrong-token")],
        b"",
    )
    .await;
    assert_eq!(resp.status, 401);

    // Valid token gets the live view; non-admin endpoints stay open.
    let auth = format!("Bearer {ADMIN_TOKEN}");
    let resp = http_req(
        gw_b.port,
        "GET",
        "/admin/live",
        &[("Authorization", &auth)],
        b"",
    )
    .await;
    assert_eq!(resp.status, 200);
    assert!(resp.json().is_object());
    let resp = http_req(gw_b.port, "GET", "/health", &[], b"").await;
    assert_eq!(resp.status, 200);
}

// ---------------------------------------------------------------------------
// Webhook registration lockdown
// ---------------------------------------------------------------------------

#[tokio::test]
async fn webhook_registration_lockdown() {
    let fake = FakeBackend::start().await;
    let gw = start_gateway_a("httpsec-hooks", &fake.url).await;
    let port = gw.port;
    let loopback = "http://127.0.0.1:9/hook"; // discard port, never dispatched

    // Loopback hook registers and deletes.
    let resp = add_hook(port, hook("sec-hook-ok", loopback, json!({}))).await;
    assert_eq!(resp.status, 201, "body: {}", resp.text());
    assert_eq!(resp.json()["webhook"]["id"], json!("sec-hook-ok"));
    let resp = http_req(port, "DELETE", "/admin/webhooks/sec-hook-ok", &[], b"").await;
    assert_eq!(resp.status, 200);

    // Namespaced env vars pass.
    let resp = add_hook(
        port,
        hook(
            "sec-hook-env",
            loopback,
            json!({
                "token_env": "LOCAILITY_WEBHOOK_TOKEN",
                "signing_key_env": "LOCAILITY_WEBHOOK_SIG",
            }),
        ),
    )
    .await;
    assert_eq!(resp.status, 201, "body: {}", resp.text());
    let _ = http_req(port, "DELETE", "/admin/webhooks/sec-hook-env", &[], b"").await;

    // Unnamespaced env vars are rejected.
    for extra in [
        json!({"token_env": "MY_TOKEN"}),
        json!({"token_env": "LOCAILITY_ADMIN_TOKEN"}),
        json!({"signing_key_env": "hook-sig"}),
    ] {
        let resp = add_hook(port, hook("sec-hook-bad-env", loopback, extra)).await;
        assert_eq!(resp.status, 400, "body: {}", resp.text());
        assert!(resp.json()["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("LOCAILITY_WEBHOOK_"));
    }

    // ca_cert is rejected outright.
    let resp = add_hook(
        port,
        hook(
            "sec-hook-ca",
            loopback,
            json!({"ca_cert": "/tmp/attacker-ca.pem"}),
        ),
    )
    .await;
    assert_eq!(resp.status, 400, "body: {}", resp.text());
    assert!(resp.json()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("ca_cert"));

    // Plaintext non-loopback message preserved (node transport rule runs first).
    let resp = add_hook(port, hook("sec-hook-plain", NON_LOOPBACK_HOOK, json!({}))).await;
    assert_eq!(resp.status, 400, "body: {}", resp.text());
    assert!(resp.json()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("plaintext"));

    // Non-allowlisted hosts are rejected even with allow_plaintext.
    for url in [
        NON_LOOPBACK_HOOK,
        "http://example.com/hook",
        "http://other.example.com/hook",
    ] {
        let resp = add_hook(
            port,
            hook("sec-hook-host", url, json!({"allow_plaintext": true})),
        )
        .await;
        assert_eq!(resp.status, 400, "url {url} accepted: {}", resp.text());
        assert!(resp.json()["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("webhook_allowed_hosts"));
    }

    // Allowlisted hosts pass (exact and wildcard subdomain).
    let exact_url = format!("http://{HOOK_EXACT_HOST}/hook");
    for url in [exact_url.as_str(), "http://deep.sub.example.com/hook"] {
        let resp = add_hook(
            port,
            hook("sec-hook-allow", url, json!({"allow_plaintext": true})),
        )
        .await;
        assert_eq!(resp.status, 201, "url {url}: {}", resp.text());
        let _ = http_req(port, "DELETE", "/admin/webhooks/sec-hook-allow", &[], b"").await;
    }

    // Rejected hooks were never registered.
    let resp = http_req(port, "GET", "/admin/webhooks", &[], b"").await;
    assert_eq!(resp.status, 200);
    let body = resp.json();
    let ids: Vec<&str> = body["webhooks"]
        .as_array()
        .expect("webhooks array")
        .iter()
        .filter_map(|w| w["id"].as_str())
        .collect();
    for hook_id in [
        "sec-hook-ssrf",
        "sec-hook-bad-env",
        "sec-hook-ca",
        "sec-hook-plain",
        "sec-hook-host",
    ] {
        assert!(
            !ids.contains(&hook_id),
            "rejected hook {hook_id} was registered"
        );
    }
}

// ---------------------------------------------------------------------------
// Callback URL guard
// ---------------------------------------------------------------------------

#[tokio::test]
async fn callback_url_guard() {
    let fake = FakeBackend::start().await;
    let gw = start_gateway_a("httpsec-cb", &fake.url).await;
    let port = gw.port;
    let body = json!({
        "model": "alpha",
        "messages": [{"role": "user", "content": "hi"}],
    });

    // Rejected callback does not break the request; gateway stays healthy.
    let resp = post_json(
        port,
        "/v1/chat/completions",
        &body,
        &[("X-LOCAILITY-Callback-Url", CALLBACK_URL_REJECT)],
    )
    .await;
    assert_eq!(resp.status, 200, "body: {}", resp.text());
    assert!(resp.json().get("choices").is_some());
    let resp = http_req(port, "GET", "/health", &[], b"").await;
    assert_eq!(resp.status, 200);

    // Loopback callback does not break the request.
    let resp = post_json(
        port,
        "/v1/chat/completions",
        &body,
        &[("X-LOCAILITY-Callback-Url", "http://127.0.0.1:1/notify")],
    )
    .await;
    assert_eq!(resp.status, 200, "body: {}", resp.text());
    assert!(resp.json().get("choices").is_some());

    // No callback header still works.
    let resp = post_json(port, "/v1/chat/completions", &body, &[]).await;
    assert_eq!(resp.status, 200, "body: {}", resp.text());
    assert!(resp.json().get("choices").is_some());
}

// ---------------------------------------------------------------------------
// Node agent host / CSRF checks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn node_agent_host_and_csrf_checks() {
    let node_cfg = json!({
        "runtime": "static",
        "slots": [{"name": "slot1", "role": "general", "memory_gib": 10}],
        "models": {},
    });
    let node = NodeProc::start("httpsec-node", node_cfg, &[], &[]).await;
    let port = node.port;

    // Loopback health passes.
    let resp = http_req(port, "GET", "/health", &[], b"").await;
    assert_eq!(resp.status, 200);

    // Foreign Host is rejected with host_forbidden.
    let lines = [
        "GET /health HTTP/1.1".to_string(),
        "Host: evil.example".to_string(),
        "Connection: close".to_string(),
    ];
    assert_err(&raw_lines(port, &lines, &[]).await, 403, "host_forbidden");

    // Cross-site mutation is rejected with csrf_forbidden.
    let body = json!({"model": "alpha", "messages": []});
    let resp = post_json(
        port,
        "/v1/chat/completions",
        &body,
        &[("Sec-Fetch-Site", "cross-site")],
    )
    .await;
    assert_err(&resp, 403, "csrf_forbidden");
}
