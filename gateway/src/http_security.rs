// gateway/src/http_security.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Localhost hardening (issue #53): a strict Host header allowlist, CSRF
//! checks for mutating requests and dashboard WebSocket upgrades, JSON
//! Content-Type enforcement, and webhook target/environment validation.
//!
//! Threat model: the gateway is a localhost service, but a browser on the
//! same machine can still reach it through DNS rebinding (a hostname the
//! victim visits resolves to 127.0.0.1) or a cross-site page. The Host
//! allowlist rejects rebound hostnames; the Origin/Sec-Fetch-Site checks
//! reject cross-site requests; the JSON Content-Type rule blocks simple
//! form-encoded CSRF. Non-browser clients (curl, hyper, Node) send Host and
//! no Origin, so they are unaffected.

use std::net::IpAddr;

use axum::extract::Request;
use axum::extract::State;
use axum::http::header::{
    HeaderMap, CONTENT_LENGTH, CONTENT_TYPE, HOST, ORIGIN, TRANSFER_ENCODING, UPGRADE,
};
use axum::http::uri::Authority;
use axum::http::{HeaderName, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::config;
use crate::error::GatewayError;
use crate::node_transport;
use crate::state::AppState;

/// Sec-Fetch-Site is not a constant in the http crate yet.
const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// Runtime webhook env vars must be namespaced under this prefix so a
/// runtime webhook registration cannot point the gateway at an arbitrary
/// environment variable (issue #53).
const RUNTIME_WEBHOOK_ENV_PREFIX: &str = "LOCAILITY_WEBHOOK_";

// ---------------------------------------------------------------------------
// Host allowlist
// ---------------------------------------------------------------------------

/// Strip outer IPv6 brackets (`[::1]` -> `::1`) so host comparisons,
/// loopback checks, and `IpAddr` parsing see one canonical form.
fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

/// Normalize an allowlist or bind-host entry into a bare lowercase hostname
/// or IP literal (brackets and optional `:port` stripped).
fn normalize_host_entry(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(authority) = Authority::try_from(trimmed) {
        if !trimmed.contains('@') {
            return strip_ipv6_brackets(authority.host()).to_ascii_lowercase();
        }
    }
    strip_ipv6_brackets(trimmed).to_ascii_lowercase()
}

/// Parse the request Host header into a normalized (host, explicit port)
/// pair. Missing, duplicated, or malformed Host headers are rejected with
/// 403 `host_forbidden`.
fn parse_host_header(headers: &HeaderMap) -> Result<(String, Option<u16>), GatewayError> {
    let raw = headers
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| host_forbidden("missing Host header"))?;
    if headers.get_all(HOST).into_iter().count() != 1 {
        return Err(host_forbidden("multiple Host headers"));
    }
    if raw.contains('@') || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(host_forbidden("malformed Host header"));
    }
    let authority =
        Authority::try_from(raw).map_err(|_| host_forbidden("malformed Host header"))?;
    let host = strip_ipv6_brackets(authority.host()).to_ascii_lowercase();
    if host.is_empty() {
        return Err(host_forbidden("empty Host header"));
    }
    let port = authority.port_u16();
    Ok((host, port))
}

fn host_forbidden(msg: impl Into<String>) -> GatewayError {
    GatewayError {
        status: StatusCode::FORBIDDEN,
        code: "host_forbidden",
        err_type: "gateway",
        retry_after: None,
        message: msg.into(),
        capacity: None,
        cancel_reason: None,
    }
}

fn csrf_forbidden(msg: impl Into<String>) -> GatewayError {
    GatewayError {
        status: StatusCode::FORBIDDEN,
        code: "csrf_forbidden",
        err_type: "gateway",
        retry_after: None,
        message: msg.into(),
        capacity: None,
        cancel_reason: None,
    }
}

fn unsupported_media_type(msg: impl Into<String>) -> GatewayError {
    GatewayError {
        status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
        code: "unsupported_media_type",
        err_type: "gateway",
        retry_after: None,
        message: msg.into(),
        capacity: None,
        cancel_reason: None,
    }
}

/// True when the bind address listens on every interface ("0.0.0.0", "::",
/// "*"). A wildcard bind without an explicit allowlist only accepts loopback
/// names and IP literals, never arbitrary hostnames (DNS-rebinding defense).
fn is_wildcard_bind(bind_host: &str) -> bool {
    matches!(bind_host.trim(), "0.0.0.0" | "::" | "*")
}

/// Whether a Host header value is allowed:
/// - loopback names/addresses always pass;
/// - the configured bind host passes when it is not a wildcard;
/// - entries in `allowed_hosts` pass on exact case-insensitive match
///   (no wildcards; wildcards would reintroduce rebinding via subdomains);
/// - when bound to a wildcard address with an empty allowlist, only loopback
///   and IP-literal Hosts pass.
fn host_allowed(host: &str, bind_host: &str, allowed_hosts: &[String]) -> bool {
    let host = strip_ipv6_brackets(host.trim()).to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    if config::is_loopback_host(&host) {
        return true;
    }
    let bind = normalize_host_entry(bind_host);
    if !is_wildcard_bind(&bind) && host == bind {
        return true;
    }
    if allowed_hosts
        .iter()
        .map(|h| normalize_host_entry(h))
        .any(|h| !h.is_empty() && h == host)
    {
        return true;
    }
    // Wildcard bind with no explicit allowlist: refuse arbitrary hostnames.
    if is_wildcard_bind(&bind) && allowed_hosts.is_empty() {
        return host.parse::<IpAddr>().is_ok();
    }
    false
}

// ---------------------------------------------------------------------------
// CSRF: Sec-Fetch-Site, Origin, Content-Type
// ---------------------------------------------------------------------------

/// Default TCP port for an Origin scheme (RFC 6454).
fn default_scheme_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

/// Parse an Origin header value into (scheme, host, explicit port). Only
/// http/https origins are accepted; anything else (path, query, fragment,
/// userinfo, whitespace, unknown scheme) is rejected as malformed.
fn parse_origin(raw: &str) -> Option<(String, String, Option<u16>)> {
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    if rest.is_empty() || rest.contains(['/', '?', '#', '@']) {
        return None;
    }
    let (host, port) = if let Some(stripped) = rest.strip_prefix('[') {
        let end = stripped.find(']')?;
        let inner = &stripped[..end];
        if inner.is_empty() || inner.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        let after = &stripped[end + 1..];
        let port = if after.is_empty() {
            None
        } else {
            let p = after.strip_prefix(':')?;
            if p.is_empty() {
                return None;
            }
            Some(p.parse::<u16>().ok()?)
        };
        (inner.to_string(), port)
    } else if let Some((h, p)) = rest.split_once(':') {
        if h.is_empty() || p.is_empty() || p.contains(':') {
            return None;
        }
        (h.to_string(), Some(p.parse::<u16>().ok()?))
    } else {
        (rest.to_string(), None)
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme.to_ascii_lowercase(), host.to_ascii_lowercase(), port))
}

/// CSRF defense for mutating requests and WebSocket upgrades:
/// - `Sec-Fetch-Site: cross-site` (on any occurrence) is always rejected;
/// - duplicate Origin headers are rejected;
/// - a present Origin must be http/https, its host must pass the Host
///   allowlist, and it must match the request Host and effective port;
/// - an absent Origin is allowed (non-browser clients send none; browsers
///   always send Origin on these requests, which is what catches CSRF).
fn check_csrf(
    headers: &HeaderMap,
    host: &str,
    host_port: Option<u16>,
    allowed_hosts: &[String],
    bind_host: &str,
) -> Result<(), GatewayError> {
    if headers.get_all(SEC_FETCH_SITE).iter().any(|v| {
        v.to_str()
            .is_ok_and(|s| s.trim().eq_ignore_ascii_case("cross-site"))
    }) {
        return Err(csrf_forbidden("cross-site request rejected"));
    }
    let origin_count = headers.get_all(ORIGIN).into_iter().count();
    if origin_count > 1 {
        return Err(csrf_forbidden("multiple Origin headers"));
    }
    let Some(origin_raw) = headers.get(ORIGIN) else {
        return Ok(());
    };
    let origin_raw = origin_raw
        .to_str()
        .map(str::trim)
        .map_err(|_| csrf_forbidden("malformed Origin header"))?;
    if origin_raw.is_empty() {
        return Err(csrf_forbidden("empty Origin header"));
    }
    let (scheme, origin_host, origin_port) =
        parse_origin(origin_raw).ok_or_else(|| csrf_forbidden("malformed Origin header"))?;
    if !host_allowed(&origin_host, bind_host, allowed_hosts) {
        return Err(csrf_forbidden("Origin host is not allowed"));
    }
    if origin_host != host {
        return Err(csrf_forbidden("Origin does not match Host"));
    }
    let default_port = default_scheme_port(&scheme);
    let ports_match = match (host_port, origin_port) {
        (Some(hp), Some(op)) => hp == op,
        (None, None) => true,
        (None, Some(op)) => Some(op) == default_port,
        (Some(hp), None) => Some(hp) == default_port,
    };
    if !ports_match {
        return Err(csrf_forbidden("Origin port does not match Host"));
    }
    Ok(())
}

/// Content-Type gate for POST/PUT/PATCH bodies: JSON only by default, or
/// `application/octet-stream` when `allow_binary` is true (worker LAN model
/// staging `/models/stage`). An absent Content-Type is allowed only when the
/// body is provably empty (no Content-Length or "0", no Transfer-Encoding).
fn check_content_type_with_binary(
    headers: &HeaderMap,
    allow_binary: bool,
) -> Result<(), GatewayError> {
    let ct_count = headers.get_all(CONTENT_TYPE).into_iter().count();
    if ct_count > 1 {
        return Err(unsupported_media_type("multiple Content-Type headers"));
    }
    let Some(ct) = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    else {
        // No Content-Type: only acceptable for an empty body.
        let len_empty = headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .is_none_or(|v| v.trim() == "0");
        let no_chunked = headers.get(TRANSFER_ENCODING).is_none();
        if len_empty && no_chunked {
            return Ok(());
        }
        return Err(unsupported_media_type(
            "Content-Type is required when a request body is present",
        ));
    };
    let mime = ct
        .split(';')
        .next()
        .unwrap_or(ct)
        .trim()
        .to_ascii_lowercase();
    let json_ok =
        mime == "application/json" || (mime.starts_with("application/") && mime.ends_with("+json"));
    let binary_ok = allow_binary && mime == "application/octet-stream";
    if !json_ok && !binary_ok {
        return Err(unsupported_media_type(
            "request bodies must be JSON (Content-Type application/json)",
        ));
    }
    Ok(())
}

#[cfg(test)]
fn check_content_type(headers: &HeaderMap) -> Result<(), GatewayError> {
    check_content_type_with_binary(headers, false)
}

/// True when this request must run the full CSRF + Content-Type gauntlet:
/// mutating methods, and WebSocket upgrades (detected by the Upgrade header).
fn is_mutating_or_upgrade(method: &Method, headers: &HeaderMap) -> bool {
    // WebSocket upgrades always use GET, so check the Upgrade header first.
    if headers
        .get(UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
    {
        return true;
    }
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}
// ---------------------------------------------------------------------------
// Middleware guards
// ---------------------------------------------------------------------------

/// Shared enforcement: Host allowlist for every request, then CSRF and
/// (for POST/PUT/PATCH) JSON Content-Type checks on mutating requests and
/// WebSocket upgrades.
fn enforce_security(
    method: &Method,
    headers: &HeaderMap,
    bind_host: &str,
    allowed_hosts: &[String],
    allow_binary: bool,
) -> Result<(), GatewayError> {
    let (host, host_port) = parse_host_header(headers)?;
    if !host_allowed(&host, bind_host, allowed_hosts) {
        return Err(host_forbidden(format!("Host '{host}' is not allowed")));
    }
    if !is_mutating_or_upgrade(method, headers) {
        return Ok(());
    }
    check_csrf(headers, &host, host_port, allowed_hosts, bind_host)?;
    if matches!(*method, Method::POST | Method::PUT | Method::PATCH) {
        check_content_type_with_binary(headers, allow_binary)?;
    }
    Ok(())
}

/// Gateway guard (attached to the main router via `from_fn_with_state`).
/// Reads the bind host and Host allowlist from the live config at request
/// time so /admin/reload changes take effect immediately.
pub async fn gateway_guard(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let (bind_host, allowed) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        (cfg.gateway.host.clone(), cfg.gateway.allowed_hosts.clone())
    };
    let is_admin = crate::schema::is_admin_path(request.uri().path());
    match enforce_security(
        request.method(),
        request.headers(),
        &bind_host,
        &allowed,
        false,
    ) {
        Ok(()) => {
            if let Some(resp) =
                crate::schema::check_admin_api_request(request.uri().path(), request.headers())
            {
                return resp;
            }
            let mut resp = next.run(request).await;
            if is_admin {
                crate::schema::apply_admin_api_version_header(&mut resp);
            }
            resp
        }
        Err(err) => err.into_response(),
    }
}

/// Node-agent guard (attached to the node router). The node agent has no
/// allowlist config, so only loopback names, the bind host itself, and IP
/// literals (when wildcard-bound) are accepted.
pub async fn node_guard(State(bind_host): State<String>, request: Request, next: Next) -> Response {
    let allow_binary = *request.method() == Method::POST && request.uri().path() == "/models/stage";
    match enforce_security(
        request.method(),
        request.headers(),
        &bind_host,
        &[],
        allow_binary,
    ) {
        Ok(()) => next.run(request).await,
        Err(err) => err.into_response(),
    }
}

// ---------------------------------------------------------------------------
// Webhook target and field validation (issue #53)
// ---------------------------------------------------------------------------

/// Extract the bare lowercase host from a URL authority (userinfo, port,
/// and brackets stripped), mirroring node_transport's parsing.
pub(crate) fn url_host(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    let host = if hostport.starts_with('[') {
        hostport
            .split_once(']')
            .map(|(h, _)| &h[1..])
            .unwrap_or(hostport)
    } else {
        hostport.split_once(':').map(|(h, _)| h).unwrap_or(hostport)
    };
    Some(host.to_ascii_lowercase())
}

/// True when `host` matches a `*.example.com` style entry: the entry must
/// have a leading label wildcard and a non-empty domain part; it matches
/// subdomains only, never the domain itself or a bare `*`.
fn host_matches_entry(host: &str, entry: &str) -> bool {
    let entry = entry.trim().to_ascii_lowercase();
    if let Some(suffix) = entry.strip_prefix("*.") {
        if suffix.is_empty() {
            return false;
        }
        return host.ends_with(&format!(".{suffix}"));
    }
    host == entry
}

/// Validate a runtime webhook target URL: transport rules first (existing
/// node URL messages, verbatim), then loopback hosts pass, otherwise the
/// host must exactly match (case-insensitive) or wildcard-match an entry in
/// `allowed_hosts` (gateway.webhook_allowed_hosts).
pub fn validate_webhook_target_url(
    url: &str,
    allow_plaintext: bool,
    allowed_hosts: &[String],
) -> Result<(), String> {
    node_transport::validate_node_transport_url(url, allow_plaintext)?;
    let Some(host) = url_host(url) else {
        return Err(format!("webhook url '{url}' has no parseable host"));
    };
    if config::is_loopback_host(&host) {
        return Ok(());
    }
    if allowed_hosts
        .iter()
        .any(|entry| host_matches_entry(&host, entry))
    {
        return Ok(());
    }
    Err(format!(
        "webhook host '{host}' is not allowed; add it to gateway.webhook_allowed_hosts"
    ))
}

/// Validate runtime webhook secret fields: env var names must be namespaced
/// under LOCAILITY_WEBHOOK_ and contain only [A-Z0-9_], and runtime hooks
/// cannot set ca_cert (custom CA bundles belong in config.json). Static
/// (config-file) webhooks are not affected; this guards the runtime
/// registration surface only.
pub fn validate_runtime_webhook_fields(
    token_env: Option<&str>,
    signing_key_env: Option<&str>,
    ca_cert: Option<&str>,
) -> Result<(), String> {
    for env in [token_env, signing_key_env].into_iter().flatten() {
        let env = env.trim();
        if env.is_empty() {
            continue;
        }
        let valid = env
            .strip_prefix(RUNTIME_WEBHOOK_ENV_PREFIX)
            .filter(|suffix| {
                !suffix.is_empty()
                    && suffix
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            })
            .is_some();
        if !valid {
            return Err(format!(
                "runtime webhook env var names must start with {RUNTIME_WEBHOOK_ENV_PREFIX}"
            ));
        }
    }
    if ca_cert.map(|c| !c.trim().is_empty()).unwrap_or(false) {
        return Err(
            "runtime webhooks cannot set ca_cert; configure custom CA bundles in config.json instead"
                .to_string(),
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (k, v) in pairs {
            map.insert(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        map
    }

    #[test]
    fn parse_host_variants() {
        let h = headers(&[("host", "Example.COM:18765")]);
        let (host, port) = parse_host_header(&h).unwrap();
        assert_eq!(host, "example.com");
        assert_eq!(port, Some(18765));

        let h = headers(&[("host", "localhost")]);
        let (host, port) = parse_host_header(&h).unwrap();
        assert_eq!(host, "localhost");
        assert_eq!(port, None);

        let h = headers(&[("host", "[::1]:18765")]);
        let (host, port) = parse_host_header(&h).unwrap();
        assert_eq!(host, "::1");
        assert_eq!(port, Some(18765));

        assert!(parse_host_header(&HeaderMap::new()).is_err());

        let mut dup = headers(&[("host", "a.example")]);
        dup.append(HOST, HeaderValue::from_static("b.example"));
        assert!(parse_host_header(&dup).is_err());

        let h = headers(&[("host", "not a host")]);
        assert!(parse_host_header(&h).is_err());

        let h = headers(&[("host", "user@127.0.0.1:18765")]);
        assert!(parse_host_header(&h).is_err());
    }

    #[test]
    fn host_allowlist_rules() {
        // Loopback always passes (including IPv6 ::1).
        assert!(host_allowed("localhost", "127.0.0.1", &[]));
        assert!(host_allowed("127.0.0.1", "0.0.0.0", &[]));
        assert!(host_allowed("::1", "127.0.0.1", &[]));
        assert!(host_allowed("[::1]", "127.0.0.1", &[]));
        // The bind host itself passes.
        assert!(host_allowed("gateway.lan", "gateway.lan", &[]));
        // Explicit allowlist entries pass, case-insensitively (optional :port stripped).
        let allowed = vec!["dash.example".to_string(), "proxy.example:8443".to_string()];
        assert!(host_allowed("DASH.EXAMPLE", "127.0.0.1", &allowed));
        assert!(host_allowed("proxy.example", "127.0.0.1", &allowed));
        // Wildcard bind + empty allowlist: IP literals only (RFC 5737 test IP).
        assert!(host_allowed("198.51.100.10", "0.0.0.0", &[]));
        assert!(!host_allowed("rebind.attacker.test", "0.0.0.0", &[]));
        // Rebound hostname never passes, even loopback-bound.
        assert!(!host_allowed("evil.example", "127.0.0.1", &[]));
    }

    #[test]
    fn origin_parsing() {
        let (scheme, host, port) = parse_origin("http://localhost:18765").unwrap();
        assert_eq!(scheme, "http");
        assert_eq!(host, "localhost");
        assert_eq!(port, Some(18765));

        let (_, host, port) = parse_origin("https://example.com").unwrap();
        assert_eq!(host, "example.com");
        assert_eq!(port, None);

        let (_, host, port) = parse_origin("http://[::1]:18765").unwrap();
        assert_eq!(host, "::1");
        assert_eq!(port, Some(18765));

        assert!(parse_origin("file://localhost/x").is_none());
        assert!(parse_origin("http://user@localhost").is_none());
        assert!(parse_origin("http://localhost:18765/path").is_none());
        assert!(parse_origin("http://localhost:18765?q=1").is_none());
        assert!(parse_origin("http://localhost:").is_none());
        assert!(parse_origin("http://localhost:80:90").is_none());
        assert!(parse_origin("null").is_none());
        assert!(parse_origin("not a url").is_none());
    }

    #[test]
    fn csrf_cross_site_and_origin_checks() {
        let h = headers(&[
            ("sec-fetch-site", "cross-site"),
            ("origin", "http://localhost:18765"),
        ]);
        assert!(check_csrf(&h, "localhost", Some(18765), &[], "127.0.0.1").is_err());

        // Second Sec-Fetch-Site header carrying cross-site is still caught.
        let mut h = headers(&[("sec-fetch-site", "same-origin")]);
        h.append(SEC_FETCH_SITE, HeaderValue::from_static("cross-site"));
        assert!(check_csrf(&h, "localhost", Some(18765), &[], "127.0.0.1").is_err());

        // Absent Origin: allowed (non-browser clients).
        let h = headers(&[]);
        assert!(check_csrf(&h, "localhost", Some(18765), &[], "127.0.0.1").is_ok());

        // Duplicate Origin: rejected.
        let mut dup = headers(&[("origin", "http://localhost:18765")]);
        dup.append(
            ORIGIN,
            HeaderValue::from_static("http://evil.example:18765"),
        );
        assert!(check_csrf(&dup, "localhost", Some(18765), &[], "127.0.0.1").is_err());

        // Matching Origin + Host (including IPv6 ::1): allowed.
        let h = headers(&[("origin", "http://localhost:18765")]);
        assert!(check_csrf(&h, "localhost", Some(18765), &[], "127.0.0.1").is_ok());
        let h = headers(&[("origin", "http://[::1]:18765")]);
        assert!(check_csrf(&h, "::1", Some(18765), &[], "127.0.0.1").is_ok());

        // Origin host mismatch: rejected.
        let h = headers(&[("origin", "http://evil.example:18765")]);
        assert!(check_csrf(&h, "localhost", Some(18765), &[], "127.0.0.1").is_err());

        // Port mismatch: rejected.
        let h = headers(&[("origin", "http://localhost:9999")]);
        assert!(check_csrf(&h, "localhost", Some(18765), &[], "127.0.0.1").is_err());

        // Origin without port vs Host with non-default port: rejected.
        let h = headers(&[("origin", "http://localhost")]);
        assert!(check_csrf(&h, "localhost", Some(18765), &[], "127.0.0.1").is_err());
    }

    #[test]
    fn content_type_rules() {
        let h = headers(&[("content-type", "application/json")]);
        assert!(check_content_type(&h).is_ok());
        let h = headers(&[("content-type", "application/vnd.api+json; charset=utf-8")]);
        assert!(check_content_type(&h).is_ok());
        let h = headers(&[("content-type", "application/x-www-form-urlencoded")]);
        assert!(check_content_type(&h).is_err());

        // Missing Content-Type with empty body: allowed.
        let h = headers(&[]);
        assert!(check_content_type(&h).is_ok());
        // Missing Content-Type with a body: rejected.
        let h = headers(&[("content-length", "5")]);
        assert!(check_content_type(&h).is_err());
        // Missing Content-Type with chunked encoding: rejected.
        let h = headers(&[("transfer-encoding", "chunked")]);
        assert!(check_content_type(&h).is_err());
    }

    #[test]
    fn mutating_detection() {
        let get = headers(&[]);
        assert!(!is_mutating_or_upgrade(&Method::GET, &get));
        let post = headers(&[("content-type", "application/json")]);
        assert!(is_mutating_or_upgrade(&Method::POST, &post));
        let ws = headers(&[("upgrade", "websocket"), ("connection", "Upgrade")]);
        assert!(is_mutating_or_upgrade(&Method::GET, &ws));
    }

    #[test]
    fn wildcard_entry_matching() {
        assert!(host_matches_entry("a.example.com", "*.example.com"));
        assert!(!host_matches_entry("example.com", "*.example.com"));
        assert!(!host_matches_entry("a.example.org", "*.example.com"));
        assert!(!host_matches_entry("anything", "*"));
        assert!(host_matches_entry("exact.example", "exact.example"));
    }

    #[test]
    fn webhook_url_validation() {
        let allowed = vec!["hooks.example".to_string(), "*.trusted.test".to_string()];
        // Loopback passes regardless of allowlist.
        assert!(validate_webhook_target_url("http://127.0.0.1:9/hook", false, &[]).is_ok());
        // Exact and wildcard matches pass over https.
        assert!(validate_webhook_target_url("https://hooks.example/x", false, &allowed).is_ok());
        assert!(validate_webhook_target_url("https://a.trusted.test/x", false, &allowed).is_ok());
        // Non-matching hosts are rejected with the config hint.
        let err = validate_webhook_target_url("https://evil.test/x", false, &allowed).unwrap_err();
        assert!(err.contains("gateway.webhook_allowed_hosts"), "{err}");
        // Plaintext rules come first, with the original message.
        let err = validate_webhook_target_url("http://evil.test/x", false, &allowed).unwrap_err();
        assert!(err.contains("plaintext http on non-loopback host"), "{err}");
    }

    #[test]
    fn runtime_webhook_field_validation() {
        assert!(validate_runtime_webhook_fields(
            Some("LOCAILITY_WEBHOOK_SLACK"),
            Some("LOCAILITY_WEBHOOK_SIGNING"),
            None
        )
        .is_ok());
        assert!(validate_runtime_webhook_fields(None, None, None).is_ok());
        let err = validate_runtime_webhook_fields(Some("OTHER_VAR"), None, None).unwrap_err();
        assert!(err.contains("LOCAILITY_WEBHOOK_"), "{err}");
        assert!(validate_runtime_webhook_fields(Some("LOCAILITY_WEBHOOK_"), None, None).is_err());
        assert!(
            validate_runtime_webhook_fields(Some("LOCAILITY_WEBHOOK_lower"), None, None).is_err()
        );
        let err = validate_runtime_webhook_fields(None, None, Some("/tmp/ca.pem")).unwrap_err();
        assert!(err.contains("ca_cert"), "{err}");
        assert!(validate_runtime_webhook_fields(None, None, Some("  ")).is_ok());
    }
}
