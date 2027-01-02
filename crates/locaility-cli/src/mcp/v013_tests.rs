// crates/locaility-cli/src/mcp/v013_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `v0.13.x` MCP additions: `locaility_find_get` provenance
//! properties, `locaility_config` `router_show` / `router_set`,
//! `locaility_telemetry` `scorecards`, and `locaility_rules` `hooks_audit` / `acp`.

use serde_json::{json, Value};

use super::handle_request;

#[test]
fn mcp_exposes_find_get_provenance_router_config_scorecards_and_hooks_audit() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-mcp-v013-audit");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        "{\"schema_version\":1,\"runtime\":\"static\"}\n",
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1. locaility_find_get inputSchema exposes revision & allow_unverified_org.
    let tools = rt
        .block_on(handle_request(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            &dir,
            None,
        ))
        .unwrap();
    let arr = tools["result"]["tools"].as_array().unwrap();
    let find_get = arr
        .iter()
        .find(|t| t["name"] == "locaility_find_get")
        .expect("locaility_find_get");
    let props = find_get["inputSchema"]["properties"]
        .as_object()
        .expect("properties");
    assert!(props.contains_key("revision"), "missing revision in schema");
    assert!(
        props.contains_key("allow_unverified_org"),
        "missing allow_unverified_org in schema"
    );

    // 2. locaility_config router_show and router_set (dry-run + apply + validation).
    let show = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": "locaility_config", "arguments": {"action": "router_show"}}
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(
        show["result"]["isError"], false,
        "router_show failed: {show}"
    );
    let show_json: Value =
        serde_json::from_str(show["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(show_json["router"]["cost_profile"], json!("balanced"));

    let dry_set = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "locaility_config",
                    "arguments": {"action": "router_set", "key": "cost_profile", "value": "cheapest"}
                }
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(
        dry_set["result"]["isError"], false,
        "router_set dry failed: {dry_set}"
    );
    let disk_before: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert!(disk_before.get("router").is_none());

    let apply_set = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": {
                    "name": "locaility_config",
                    "arguments": {
                        "action": "router_set",
                        "key": "cost_profile",
                        "value": "cheapest",
                        "apply": true
                    }
                }
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(
        apply_set["result"]["isError"], false,
        "router_set apply failed: {apply_set}"
    );
    let disk_after: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(disk_after["router"]["cost_profile"], json!("cheapest"));

    let bad_set = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "locaility_config",
                    "arguments": {"action": "router_set", "key": "cost_profile", "value": "bogus"}
                }
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(
        bad_set["result"]["isError"], true,
        "expected bad router_set error"
    );

    // 3. locaility_telemetry scorecards queries empirical model_scorecards rows.
    {
        let conn = crate::scorecard::store::open_readwrite(&dir).expect("open scorecard db");
        let key = crate::scorecard::ScorecardKey {
            node_id: "local".to_string(),
            hardware_fingerprint: "fp-test-1".to_string(),
            model_id: "qwen4".to_string(),
            task_tier: crate::selector::Tier::Large,
        };
        let card = crate::scorecard::ModelScorecard::ephemeral_neutral_prior(
            key,
            5.0,
            "2026-12-30T00:00:00Z",
        );
        crate::scorecard::store::seed_prior_if_absent(&conn, &card).expect("seed prior");
    }
    let sc = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": {"name": "locaility_telemetry", "arguments": {"action": "scorecards"}}
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(sc["result"]["isError"], false, "scorecards failed: {sc}");
    let sc_json: Value =
        serde_json::from_str(sc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(sc_json["scorecards"][0]["model_id"], json!("qwen4"));

    // 4. locaility_rules hooks_audit and acp flag on mcp_install.
    for (id, args) in [
        (7, json!({"action": "hooks_audit"})),
        (
            8,
            json!({"action": "mcp_install", "platform": "codex", "acp": true, "apply": false}),
        ),
    ] {
        let r = rt
            .block_on(handle_request(
                &json!({
                    "jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": {"name": "locaility_rules", "arguments": args}
                }),
                &dir,
                None,
            ))
            .unwrap();
        assert_eq!(
            r["result"]["isError"], false,
            "locaility_rules {args} failed: {r}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
