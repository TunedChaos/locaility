// crates/locaility-server/src/scheduler/controller_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `Controller` static, native, external-URL, and hook load behavior.

use super::*;

#[test]
fn static_controller_uses_config_url() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let model = ModelSpec {
        url: Some("http://backend:1234".to_string()),
        memory_gib: 8.0,
        ..Default::default()
    };
    let outcome = rt
        .block_on(Controller::Static.load("alpha", &model, "slot1"))
        .unwrap();
    assert_eq!(outcome.base_url, "http://backend:1234");
    assert_eq!(outcome.api_model, None);
}

#[test]
fn static_controller_fail_load() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let model = ModelSpec {
        url: Some("http://backend:1234".to_string()),
        memory_gib: 8.0,
        fail_load: true,
        ..Default::default()
    };
    let err = rt
        .block_on(Controller::Static.load("broken", &model, "slot1"))
        .unwrap_err();
    assert!(err.to_string().contains("simulated load failure"));
}

#[test]
fn hardware_capacity_from_node_error_parses_full_and_partial() {
    let body = json!({
        "error": {
            "message": "needs 40 GiB, only 16 GiB usable",
            "type": "gateway",
            "code": "hardware_capacity_exceeded",
            "capacity": {
                "need_gib": 40.0,
                "live_total_gib": 32.0,
                "reserve_gib": 16.0,
                "device": "cuda0",
                "message": "needs 40 GiB, only 16 GiB usable",
            },
        }
    });
    let cap = hardware_capacity_from_node_error(&body).expect("capacity payload");
    assert_eq!(cap.need_gib, 40.0);
    assert_eq!(cap.live_total_gib, 32.0);
    assert_eq!(cap.reserve_gib, 16.0);
    assert_eq!(cap.device, "cuda0");
    assert_eq!(cap.message, "needs 40 GiB, only 16 GiB usable");

    let partial = json!({
        "error": {
            "message": "node refused: cannot fit",
            "type": "gateway",
            "code": "hardware_capacity_exceeded",
        }
    });
    let cap = hardware_capacity_from_node_error(&partial).expect("fallback payload");
    assert_eq!(cap.need_gib, 0.0);
    assert_eq!(cap.live_total_gib, 0.0);
    assert_eq!(cap.reserve_gib, 0.0);
    assert_eq!(cap.device, "");
    assert_eq!(cap.message, "node refused: cannot fit");

    let other = json!({
        "error": { "message": "boom", "type": "gateway", "code": "backend_error" }
    });
    assert!(hardware_capacity_from_node_error(&other).is_none());
}

#[test]
fn parses_hook_output_line() {
    let outcome = parse_load_line("{\"url\": \"http://x:1\", \"api_model\": \"real\"}\n").unwrap();
    assert_eq!(outcome.base_url, "http://x:1");
    assert_eq!(outcome.api_model.as_deref(), Some("real"));
    let outcome = parse_load_line("noise\n{\"url\": \"http://y:2\"}\n").unwrap();
    assert_eq!(outcome.base_url, "http://y:2");
    assert_eq!(outcome.api_model, None);
    assert!(parse_load_line("no json here").is_err());
}

#[test]
fn from_config_picks_native_by_default_and_hook_when_env_set() {
    let _lock = crate::kit::test_env::lock_env();
    let cfg = Arc::new(RwLock::new(Config {
        runtime: "llamacpp".into(),
        ..Default::default()
    }));
    {
        let _no_hook = crate::kit::test_env::EnvGuard::remove("LOCAILITY_RUNTIME_HOOK");
        assert!(matches!(
            Controller::from_config(cfg.clone(), None, PathBuf::from("/tmp")),
            Controller::Native { .. }
        ));
    }
    {
        let _hook = crate::kit::test_env::EnvGuard::set("LOCAILITY_RUNTIME_HOOK", "echo hook");
        assert!(matches!(
            Controller::from_config(cfg, None, PathBuf::from("/tmp")),
            Controller::Hook { .. }
        ));
    }
}

#[test]
fn native_controller_routes_external_url_and_validates_transport() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let mut cfg = Config {
        runtime: "llamacpp".into(),
        ..Default::default()
    };
    let ext_loopback = ModelSpec {
        url: Some("http://127.0.0.1:11434/".to_string()),
        api_model: Some("qwen2.5-coder:32b".to_string()),
        ..Default::default()
    };
    cfg.models
        .insert("ollama-coder".into(), ext_loopback.clone());
    let shared = Arc::new(RwLock::new(cfg));
    let ctrl = Controller::Native {
        cfg: Arc::clone(&shared),
        state_dir: PathBuf::from("/nonexistent-state-dir"),
    };

    let outcome = rt
        .block_on(ctrl.load("ollama-coder", &ext_loopback, "primary"))
        .expect("loopback external url should load");
    assert_eq!(outcome.base_url, "http://127.0.0.1:11434");
    assert_eq!(outcome.api_model.as_deref(), Some("qwen2.5-coder:32b"));

    let ext_https = ModelSpec {
        url: Some("https://inference.example.test:8443/".to_string()),
        api_model: Some("deepseek-r1".to_string()),
        ..Default::default()
    };
    let https_outcome = rt
        .block_on(ctrl.load("remote-https", &ext_https, "primary"))
        .expect("https external url should load");
    assert_eq!(
        https_outcome.base_url,
        "https://inference.example.test:8443"
    );
    assert_eq!(https_outcome.api_model.as_deref(), Some("deepseek-r1"));

    let ext_plain = ModelSpec {
        url: Some("http://198.51.100.20:8000".to_string()),
        ..Default::default()
    };
    let err = rt
        .block_on(ctrl.load("lan-plain", &ext_plain, "primary"))
        .expect_err("off-host plaintext http should fail by default");
    assert!(err.to_string().contains("allow_plaintext"));

    let ext_plain_opt = ModelSpec {
        allow_plaintext: true,
        ..ext_plain
    };
    let opt_outcome = rt
        .block_on(ctrl.load("lan-plain", &ext_plain_opt, "primary"))
        .expect("allow_plaintext=true should allow off-host http");
    assert_eq!(opt_outcome.base_url, "http://198.51.100.20:8000");

    rt.block_on(ctrl.unload("ollama-coder", "primary"));
}
