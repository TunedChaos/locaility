// crates/locaility-server/src/node/node_tests.rs
//! Unit tests for the locaility-node worker agent (CLI flags, auth guards, advertise URL rewrite).

use super::*;

#[test]
fn validate_auth_config_guards_non_loopback() {
    assert!(validate_auth_config("127.0.0.1", None, false).is_ok());
    assert!(validate_auth_config("0.0.0.0", None, false).is_err());
    assert!(validate_auth_config("0.0.0.0", Some("sec"), false).is_ok());
    assert!(validate_auth_config("0.0.0.0", None, true).is_ok());
}

#[test]
fn parses_node_id_flag_and_env_default() {
    let _lock = crate::kit::test_env::lock_env();
    {
        let _none = crate::kit::test_env::EnvGuard::remove("LOCAILITY_NODE_ID");
        let a = parse_args(["--node-id", "gpu7"].into_iter().map(str::to_string)).unwrap();
        assert_eq!(a.node_id.as_deref(), Some("gpu7"));
        let b = parse_args(std::iter::empty::<String>()).unwrap();
        assert_eq!(b.node_id, None);
    }
    {
        let _env = crate::kit::test_env::EnvGuard::set("LOCAILITY_NODE_ID", "gpu-env");
        let b = parse_args(std::iter::empty::<String>()).unwrap();
        assert_eq!(b.node_id.as_deref(), Some("gpu-env"));
        // Explicit flag wins over the env var.
        let c = parse_args(["--node-id=gpu-flag"].into_iter().map(str::to_string)).unwrap();
        assert_eq!(c.node_id.as_deref(), Some("gpu-flag"));
    }
}

#[test]
fn rewrites_loopback_advertise_url() {
    assert_eq!(
        rewrite_advertise_url("http://127.0.0.1:18766", Some("198.51.100.20")),
        "http://198.51.100.20:18766"
    );
    assert_eq!(
        rewrite_advertise_url("http://198.51.100.99:18766", Some("198.51.100.20")),
        "http://198.51.100.99:18766"
    );
}

#[test]
fn parses_node_flags() {
    let a = parse_args(
        [
            "--host",
            "0.0.0.0",
            "--port",
            "18771",
            "--allow-insecure-lan",
            "--allow-coordinator",
            "81ca569b-272b-4cbf-862c-c2802f4416c4",
        ]
        .into_iter()
        .map(str::to_string),
    )
    .unwrap();
    assert_eq!(a.host, "0.0.0.0");
    assert_eq!(a.port, 18771);
    assert!(a.allow_insecure_lan);
    assert_eq!(
        a.allowed_coordinators,
        vec!["81ca569b-272b-4cbf-862c-c2802f4416c4".to_string()]
    );
}

#[test]
fn parses_transport_security_flags() {
    let _lock = crate::kit::test_env::lock_env();
    {
        let a = parse_args(std::iter::empty::<String>()).unwrap();
        assert!(!a.require_signed);
        assert!(!a.allow_unsigned);
        assert_eq!(a.signing_key_env, None);
        assert_eq!(a.max_skew_s, node_transport::DEFAULT_MAX_SKEW_S);
    }
    {
        let a = parse_args(
            [
                "--require-signed",
                "--signing-key-env",
                "MY_SIGN_KEYS",
                "--max-skew-s",
                "60",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .unwrap();
        assert!(a.require_signed);
        assert_eq!(a.signing_key_env.as_deref(), Some("MY_SIGN_KEYS"));
        assert_eq!(a.max_skew_s, 60);
    }
    // --require-signed and --allow-unsigned conflict.
    let err = parse_args(
        ["--require-signed", "--allow-unsigned"]
            .into_iter()
            .map(str::to_string),
    )
    .unwrap_err();
    assert!(err.contains("cannot be combined"));
    // Negative skew is rejected; inline form works too.
    assert!(parse_args(["--max-skew-s=-1"].into_iter().map(str::to_string)).is_err());
    let a = parse_args(["--max-skew-s=45"].into_iter().map(str::to_string)).unwrap();
    assert_eq!(a.max_skew_s, 45);
}

#[tokio::test]
async fn health_handler_reports_version_and_node_id() {
    let state = test_state(Arc::new(EventBus::new()), None, Some("worker-1"));
    let resp = health(axum::extract::State(state)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 16)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["status"], json!("ok"));
    assert_eq!(body["version"], json!(crate::kit::VERSION));
    assert_eq!(body["node_id"], json!("worker-1"));
    assert_eq!(body["loaded_slots"], json!(0));
    assert_eq!(body["busy_slots"], json!(0));
}
