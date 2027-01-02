// crates/locaility-server/src/control/router_mcp_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Regression tests for bandit `router.*` hot-reload and mutability tiers,
//! `router.discovery.*` host-privilege guards, and `/admin/control/system`
//! 5-platform lifecycle hooks + 7-platform MCP client visibility.

use std::fs;
use std::net::SocketAddr;

use serde_json::{json, Value};

use super::api_tests::{get_json, hold_slot1, post_json, release_slot1, start_fixture};
use super::{classify_config_path, MutabilityTier};
use crate::config::{CostProfile, ProxyCloudBypassAction};

#[tokio::test]
async fn router_paths_classify_as_hot_reload_and_reload_into_live_state_while_held() {
    for path in [
        "router",
        "router.enabled",
        "router.cost_profile",
        "router.prior_strength",
        "router.discovery.inspect_gguf_templates",
        "router.discovery.trusted_hf_orgs",
        "gateway.router.cost_profile",
        "gateway.router.discovery.require_pinned_revision",
    ] {
        let (tier, scopes) = classify_config_path(path);
        assert_eq!(
            tier,
            MutabilityTier::HotReload,
            "path {path} not hot_reload"
        );
        assert!(scopes.is_empty(), "path {path} should have no lock scopes");
    }

    let fx = start_fixture("router-hot-reload", None, None).await;
    hold_slot1(&fx.state, "router-hold-1", "alpha").await;

    let (st, resp) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({
            "patch": {
                "router.cost_profile": "cheapest",
                "router.proxy_cloud_bypass_action": "reject",
                "router.exploration_max_tier": "small",
                "router.discovery.strict_stage_gguf_header": true
            },
            "dry_run": false,
            "mode": "immediate"
        }),
    )
    .await;
    assert_eq!(
        st, 200,
        "hot-reload router.* edit must succeed while held: {resp}"
    );
    assert_eq!(resp["restart_needed"], json!(false));

    {
        let live = fx.state.config.read().unwrap();
        assert_eq!(live.router.cost_profile, CostProfile::Cheapest);
        assert_eq!(
            live.router.proxy_cloud_bypass_action,
            ProxyCloudBypassAction::Reject
        );
        assert_eq!(live.router.exploration_max_tier, "small");
        assert!(live.router.discovery.strict_stage_gguf_header);
    }

    release_slot1(&fx.state, "router-hold-1").await;
}

#[tokio::test]
async fn router_discovery_trust_paths_require_host_privilege_from_lan_peer() {
    let lan_peer = SocketAddr::from(([192, 0, 2, 77], 54321));
    let lan_fx = start_fixture(
        "lan-router-priv",
        Some(json!({
            "gateway": {
                "host": "0.0.0.0",
                "port": 18765,
                "allow_insecure_lan": true,
                "admin_token_env": "LOCAILITY_TEST_LAN_ROUTER_UNSET_TOKEN",
                "idle_timeout_s": 900
            }
        })),
        Some(lan_peer),
    )
    .await;

    // Non-supply-chain router tuning remains editable when authorized.
    let (ok_st, ok_body) = post_json(
        &lan_fx.base_url,
        "/admin/control/config",
        &json!({"patch": {"router.cost_profile": "fastest"}, "dry_run": false}),
    )
    .await;
    assert_eq!(
        ok_st, 200,
        "expected 200 for router.cost_profile: {ok_body}"
    );

    // Supply-chain discovery trust fields must fail closed with 403 from unauthenticated LAN peer.
    for forbidden_patch in [
        json!({"router.discovery.trusted_hf_orgs": ["evil-org"]}),
        json!({"router.discovery.allowed_mirror_hosts": ["mirror.evil.example"]}),
        json!({"router.discovery.require_pinned_revision": false}),
        json!({"router.discovery.inspect_gguf_templates": false}),
        json!({"router.discovery.strict_stage_gguf_header": false}),
        json!({"gateway.router.discovery.require_pinned_revision": false}),
        json!({"router": {"discovery": {"require_pinned_revision": false}}}),
        json!({"gateway": {"router": {"discovery": {"trusted_hf_orgs": ["evil-org"]}}}}),
    ] {
        let (st, body) = post_json(
            &lan_fx.base_url,
            "/admin/control/config",
            &json!({"patch": forbidden_patch, "dry_run": false}),
        )
        .await;
        assert_eq!(
            st, 403,
            "expected 403 for LAN discovery trust patch {forbidden_patch}: {body}"
        );
        assert_eq!(body["error"]["code"], json!("control_host_forbidden"));
    }

    let mut altered_bak: Value =
        serde_json::from_str(&fs::read_to_string(&lan_fx.config_path).unwrap()).unwrap();
    altered_bak["router"] = json!({"discovery": {"require_pinned_revision": false}});
    let bak_name = "config.json.locaility-bak-20261230T020000Z";
    fs::write(
        lan_fx.dir.join(bak_name),
        format!("{}\n", serde_json::to_string_pretty(&altered_bak).unwrap()),
    )
    .unwrap();
    let (rst_st, rst_body) = post_json(
        &lan_fx.base_url,
        "/admin/control/backups/restore",
        &json!({"name": bak_name, "dry_run": false}),
    )
    .await;
    assert_eq!(rst_st, 403, "expected 403 for LAN restore: {rst_body}");
    assert_eq!(rst_body["error"]["code"], json!("control_host_forbidden"));
}

#[tokio::test]
async fn control_system_exposes_five_hook_platforms_seven_mcp_clients_and_hooks_audit() {
    let fx = start_fixture("sys-hooks-mcp", None, None).await;
    let (st, body) = get_json(&fx.base_url, "/admin/control/system").await;
    assert_eq!(st, 200, "GET /admin/control/system failed: {body}");

    let hook_platforms: Vec<&str> = body["hooks"]
        .as_array()
        .expect("hooks array")
        .iter()
        .filter_map(|h| h["platform"].as_str())
        .collect();
    for expected in ["claude", "antigravity", "cursor", "gemini", "generic"] {
        assert!(
            hook_platforms.contains(&expected),
            "missing hook platform {expected} in {hook_platforms:?}"
        );
    }

    let mcp_platforms: Vec<&str> = body["mcp_clients"]
        .as_array()
        .expect("mcp_clients array")
        .iter()
        .filter_map(|m| m["platform"].as_str())
        .collect();
    for expected in [
        "antigravity",
        "claude",
        "cursor",
        "gemini",
        "codex",
        "opencode",
        "copilot",
    ] {
        assert!(
            mcp_platforms.contains(&expected),
            "missing mcp client platform {expected} in {mcp_platforms:?}"
        );
    }

    assert!(
        body["hooks_mcp_audit"]["reload_reminder"]
            .as_str()
            .is_some_and(|s| s.contains("Workspace Trust")),
        "missing hooks_mcp_audit.reload_reminder in {body}"
    );

    for payload in [
        json!({"action": "hooks_check", "platform": "gemini", "dry_run": true}),
        json!({"action": "hooks_audit", "dry_run": true}),
        json!({"action": "mcp_check", "platform": "antigravity", "dry_run": true}),
        json!({"action": "mcp_install", "platform": "codex", "acp": true, "dry_run": true}),
    ] {
        let (act_st, act_body) = post_json(&fx.base_url, "/admin/control/system", &payload).await;
        assert_eq!(
            act_st, 200,
            "POST /admin/control/system failed for {payload}: {act_body}"
        );
    }
}
