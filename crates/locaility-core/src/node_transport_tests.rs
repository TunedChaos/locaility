// crates/locaility-core/src/node_transport_tests.rs
//! Unit tests for transport security (issue #5): SHA-256/HMAC vectors, canonical request, signing, replay cache, URL validation.

use super::*;
use axum::http::HeaderMap;

fn headers_for(method: &str, url: &str, body: &[u8], key: &str) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in signed_request_headers(method, url, body, key) {
        map.insert(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            axum::http::HeaderValue::from_str(&value).unwrap(),
        );
    }
    map
}

#[test]
fn sha256_matches_nist_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    // 1,000,000 x 'a' (FIPS 180-4 example).
    let big = vec![b'a'; 1_000_000];
    assert_eq!(
        sha256_hex(&big),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}

#[test]
fn hmac_sha256_matches_rfc4231_cases() {
    // Case 1: key = 0x0b x 20, data = "Hi There".
    let key1 = vec![0x0bu8; 20];
    assert_eq!(
        hex_encode(&hmac_sha256(&key1, b"Hi There")),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    // Case 2: key = "Jefe", data = "what do ya want for nothing?".
    assert_eq!(
        hex_encode(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    // Case 3: key = 0xaa x 20, data = 0xdd x 50.
    let key3 = vec![0xaau8; 20];
    let data3 = vec![0xddu8; 50];
    assert_eq!(
        hex_encode(&hmac_sha256(&key3, &data3)),
        "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
    );
    // Case 4: long key (> block size) is hashed first.
    let long_key = vec![0xaau8; 131];
    assert_eq!(
        hex_encode(&hmac_sha256(
            &long_key,
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        )),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
}

#[test]
fn canonical_request_format() {
    let body = b"{\"model\":\"m\"}";
    let nonce = generate_nonce();
    let canonical = canonical_request("post", "/load?x=1", "1700000000", &nonce, body);
    let expected = format!("POST\n/load?x=1\n1700000000\n{nonce}\n{}", sha256_hex(body));
    assert_eq!(canonical, expected);
}

#[test]
fn url_path_and_query_extraction() {
    assert_eq!(url_path_and_query("https://gpu-a:18770/load"), "/load");
    assert_eq!(
        url_path_and_query("http://127.0.0.1:1/slots?model=x"),
        "/slots?model=x"
    );
    assert_eq!(url_path_and_query("https://host"), "/");
    assert_eq!(url_path_and_query("https://host/#frag"), "/");
}

#[test]
fn nonce_is_32_hex_chars_and_unique() {
    let a = generate_nonce();
    let b = generate_nonce();
    assert_eq!(a.len(), 32);
    assert!(a
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase()));
    assert_ne!(a, b);
}

#[test]
fn sign_verify_roundtrip() {
    let body = b"{\"model\":\"m\",\"slot\":\"slot1\"}";
    let url = "https://gpu-a:18770/load";
    let headers = headers_for("POST", url, body, "signing-key-1");
    let keys = vec!["signing-key-1".to_string()];
    let now = now_unix_s();
    let mut cache = ReplayCache::new();
    assert!(verify_request_signature(
        "POST",
        "/load",
        body,
        &headers,
        &keys,
        DEFAULT_MAX_SKEW_S,
        now,
        &mut cache
    )
    .is_ok());
}

#[test]
fn verification_failures() {
    let body = b"{}";
    let url = "https://gpu-a:18770/load";
    let keys = vec!["key-1".to_string()];
    let now = now_unix_s();

    // Missing headers entirely.
    let mut cache = ReplayCache::new();
    let empty = HeaderMap::new();
    assert_eq!(
        verify_request_signature(
            "POST",
            "/load",
            body,
            &empty,
            &keys,
            DEFAULT_MAX_SKEW_S,
            now,
            &mut cache
        ),
        Err("missing signature headers")
    );

    // Partial headers (only timestamp) also count as missing.
    let mut partial = HeaderMap::new();
    partial.insert(HEADER_TIMESTAMP, "123".parse().unwrap());
    assert_eq!(
        verify_request_signature(
            "POST",
            "/load",
            body,
            &partial,
            &keys,
            DEFAULT_MAX_SKEW_S,
            now,
            &mut cache
        ),
        Err("missing signature headers")
    );

    // Wrong key.
    let headers = headers_for("POST", url, body, "key-wrong");
    assert_eq!(
        verify_request_signature(
            "POST",
            "/load",
            body,
            &headers,
            &keys,
            DEFAULT_MAX_SKEW_S,
            now,
            &mut cache
        ),
        Err("invalid signature")
    );

    // Tampered body.
    let headers = headers_for("POST", url, body, "key-1");
    assert_eq!(
        verify_request_signature(
            "POST",
            "/load",
            b"{\"tampered\":true}",
            &headers,
            &keys,
            DEFAULT_MAX_SKEW_S,
            now,
            &mut cache
        ),
        Err("invalid signature")
    );

    // Stale timestamp (beyond skew window).
    let mut stale = headers.clone();
    let old_ts = (now - DEFAULT_MAX_SKEW_S - 1).to_string();
    stale.insert(HEADER_TIMESTAMP, old_ts.parse().unwrap());
    assert_eq!(
        verify_request_signature(
            "POST",
            "/load",
            body,
            &stale,
            &keys,
            DEFAULT_MAX_SKEW_S,
            now,
            &mut cache
        ),
        Err("stale or future timestamp")
    );

    // Future timestamp beyond skew window.
    let mut future = headers.clone();
    future.insert(
        HEADER_TIMESTAMP,
        (now + DEFAULT_MAX_SKEW_S + 1).to_string().parse().unwrap(),
    );
    assert_eq!(
        verify_request_signature(
            "POST",
            "/load",
            body,
            &future,
            &keys,
            DEFAULT_MAX_SKEW_S,
            now,
            &mut cache
        ),
        Err("stale or future timestamp")
    );

    // Non-parseable timestamp.
    let mut bad_ts = headers.clone();
    bad_ts.insert(HEADER_TIMESTAMP, "not-a-number".parse().unwrap());
    assert_eq!(
        verify_request_signature(
            "POST",
            "/load",
            body,
            &bad_ts,
            &keys,
            DEFAULT_MAX_SKEW_S,
            now,
            &mut cache
        ),
        Err("stale or future timestamp")
    );

    // Empty nonce.
    let mut empty_nonce = headers.clone();
    empty_nonce.insert(HEADER_NONCE, "".parse().unwrap());
    assert_eq!(
        verify_request_signature(
            "POST",
            "/load",
            body,
            &empty_nonce,
            &keys,
            DEFAULT_MAX_SKEW_S,
            now,
            &mut cache
        ),
        Err("invalid nonce")
    );

    // Overlong nonce.
    let mut long_nonce = headers.clone();
    long_nonce.insert(HEADER_NONCE, "x".repeat(129).parse().unwrap());
    assert_eq!(
        verify_request_signature(
            "POST",
            "/load",
            body,
            &long_nonce,
            &keys,
            DEFAULT_MAX_SKEW_S,
            now,
            &mut cache
        ),
        Err("invalid nonce")
    );

    // Signature without the v1= prefix.
    let mut no_prefix = headers.clone();
    let sig = no_prefix
        .remove(HEADER_SIGNATURE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    no_prefix.insert(
        HEADER_SIGNATURE,
        sig.trim_start_matches("v1=").parse().unwrap(),
    );
    assert_eq!(
        verify_request_signature(
            "POST",
            "/load",
            body,
            &no_prefix,
            &keys,
            DEFAULT_MAX_SKEW_S,
            now,
            &mut cache
        ),
        Err("invalid signature")
    );
}

#[test]
fn replay_detection_and_rotation_keys() {
    let body = b"{}";
    let url = "https://gpu-a:18770/load";
    let now = now_unix_s();
    let mut cache = ReplayCache::new();

    // Rotation: request signed with the OLD key still verifies while the
    // worker holds "old,new".
    let keys = vec!["old".to_string(), "new".to_string()];
    let headers_old = headers_for("POST", url, body, "old");
    assert!(verify_request_signature(
        "POST",
        "/load",
        body,
        &headers_old,
        &keys,
        DEFAULT_MAX_SKEW_S,
        now,
        &mut cache
    )
    .is_ok());
    // Replaying the exact same request fails.
    assert_eq!(
        verify_request_signature(
            "POST",
            "/load",
            body,
            &headers_old,
            &keys,
            DEFAULT_MAX_SKEW_S,
            now,
            &mut cache
        ),
        Err("replayed nonce")
    );
    // A fresh request signed with the NEW key verifies (different nonce).
    let headers_new = headers_for("POST", url, body, "new");
    assert!(verify_request_signature(
        "POST",
        "/load",
        body,
        &headers_new,
        &keys,
        DEFAULT_MAX_SKEW_S,
        now,
        &mut cache
    )
    .is_ok());
}

#[test]
fn replay_cache_prunes_and_bounds() {
    let now = 1_000_000;
    let mut cache = ReplayCache::new();
    let expired_nonce = generate_nonce();
    // Entry outside the skew window is pruned on the next check.
    cache
        .entries
        .push_back((expired_nonce.clone(), now - DEFAULT_MAX_SKEW_S - 1));
    assert!(cache
        .check_and_record(&expired_nonce, now, now, DEFAULT_MAX_SKEW_S)
        .is_ok());
    assert_eq!(cache.len(), 1);
    // Bound: filling past MAX_REPLAY_ENTRIES evicts the oldest.
    let mut cache = ReplayCache::new();
    for i in 0..MAX_REPLAY_ENTRIES {
        cache.entries.push_back((format!("n{i}"), now));
    }
    let fresh_nonce = generate_nonce();
    assert!(cache
        .check_and_record(&fresh_nonce, now, now, DEFAULT_MAX_SKEW_S)
        .is_ok());
    assert_eq!(cache.len(), MAX_REPLAY_ENTRIES);
    // The evicted slot freed space for the fresh nonce.
    assert!(!cache.entries.iter().any(|(n, _)| n == "n0"));
}

#[test]
fn coordinator_headers_signs_with_fallback_key_env() {
    use crate::kit::test_env::{lock_env, EnvGuard};
    let _lock = lock_env();
    {
        let _tok = EnvGuard::set("LOCAILITY_TEST_TOK_ENV", "tok-first,tok-second");
        let _key = EnvGuard::remove("LOCAILITY_TEST_SIGN_ENV");
        let hdrs = coordinator_headers(
            "LOCAILITY_TEST_TOK_ENV",
            None,
            "POST",
            "https://gpu-a:18770/load",
            b"{}",
        );
        let names: Vec<&str> = hdrs.iter().map(|(k, _)| k.as_str()).collect();
        assert!(names.contains(&"Authorization"));
        assert!(names.contains(&HEADER_TIMESTAMP));
        assert!(names.contains(&HEADER_NONCE));
        assert!(names.contains(&HEADER_SIGNATURE));
        assert_eq!(
            hdrs[0],
            ("Authorization".to_string(), "Bearer tok-first".to_string())
        );
    }
    {
        // signing_key_env wins over token_env when set and non-empty.
        let _key = EnvGuard::set("LOCAILITY_TEST_SIGN_ENV", "sign-key");
        let hdrs = coordinator_headers(
            "LOCAILITY_TEST_TOK_ENV",
            Some("LOCAILITY_TEST_SIGN_ENV"),
            "POST",
            "https://gpu-a:18770/load",
            b"{}",
        );
        let sig_hdr = hdrs
            .iter()
            .find(|(k, _)| k == HEADER_SIGNATURE)
            .map(|(_, v)| v.clone())
            .unwrap();
        assert!(sig_hdr.starts_with("v1="));
    }
    {
        // No keys anywhere: bearer only, no signature headers.
        let _tok = EnvGuard::remove("LOCAILITY_TEST_TOK_ENV");
        let hdrs = coordinator_headers(
            "LOCAILITY_TEST_TOK_ENV",
            None,
            "POST",
            "https://gpu-a:18770/load",
            b"{}",
        );
        assert!(hdrs.is_empty());
    }
}

#[test]
fn validate_node_transport_url_rules() {
    // https and authenticated lan:// AEAD anywhere.
    assert!(validate_node_transport_url("https://gpu-a:18770", false).is_ok());
    assert!(validate_node_transport_url("lan://192.0.2.10:18770", false).is_ok());
    // http on loopback (all forms).
    assert!(validate_node_transport_url("http://127.0.0.1:18770", false).is_ok());
    assert!(validate_node_transport_url("http://localhost:18770", false).is_ok());
    assert!(validate_node_transport_url("http://[::1]:18770", false).is_ok());
    // http on non-loopback refused without opt-in.
    let err = validate_node_transport_url("http://192.0.2.10:18770", false).unwrap_err();
    assert!(err.contains("192.0.2.10"));
    assert!(err.contains("allow_plaintext"));
    // ... allowed with opt-in.
    assert!(validate_node_transport_url("http://192.0.2.10:18770", true).is_ok());
    // Other schemes rejected.
    assert!(validate_node_transport_url("ftp://gpu-a:21", false).is_err());
    assert!(validate_node_transport_url("gpu-a:18770", false).is_err());
}

#[test]
fn default_require_signed_logic() {
    // Non-loopback with keys, no opt-outs: signed required.
    assert!(default_require_signed("198.51.100.10", false, false, true));
    // Loopback: never required by default.
    assert!(!default_require_signed("127.0.0.1", false, false, true));
    // Insecure LAN opt-out.
    assert!(!default_require_signed("198.51.100.10", true, false, true));
    // Explicit unsigned opt-out.
    assert!(!default_require_signed("198.51.100.10", false, true, true));
    // No keys: nothing to verify.
    assert!(!default_require_signed(
        "198.51.100.10",
        false,
        false,
        false
    ));
}
