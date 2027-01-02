// crates/locaility-server/src/http/http_security_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `http_security` (Host allowlist, CSRF, Content-Type, and
//! webhook URL/env-var validation).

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
    let rpc = headers(&[("upgrade", "locaility-rpc-v1"), ("connection", "Upgrade")]);
    assert!(is_mutating_or_upgrade(&Method::GET, &rpc));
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
    assert!(validate_runtime_webhook_fields(Some("LOCAILITY_WEBHOOK_lower"), None, None).is_err());
    let err = validate_runtime_webhook_fields(None, None, Some("/tmp/ca.pem")).unwrap_err();
    assert!(err.contains("ca_cert"), "{err}");
    assert!(validate_runtime_webhook_fields(None, None, Some("  ")).is_ok());
}
