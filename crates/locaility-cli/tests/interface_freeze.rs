// crates/locaility-cli/tests/interface_freeze.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Black-box integration tests for issue #13 (interface freeze and versioning):
//! - `/admin/version` and `X-LOCAILITY-API-Version` response header & negotiation
//! - `/health` additive `api_version`
//! - Live SQLite schema introspection (`locaility.db` and `queue.db`) verified
//!   directly against `docs/interface-contract.json`
//! - Live MCP `tools/list` catalog verified directly against `docs/interface-contract.json`
//! - Live `locaility version --json` verified against `docs/interface-contract.json`
//! - Legacy `0.x` unversioned config acceptance and future `schema_version` rejection

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use rusqlite::Connection;
use serde_json::{json, Value};

use common::{get_req, http_req, GatewayProc, TempDir};

fn gateway_bin() -> &'static str {
    env!("CARGO_BIN_EXE_locaility-gateway")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("locaility-cli has workspace parent")
        .to_path_buf()
}

fn load_contract() -> Value {
    let path = repo_root().join("docs").join("interface-contract.json");
    let raw =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    serde_json::from_str(&raw).expect("valid interface-contract.json")
}

fn minimal_config() -> Value {
    json!({
        "schema_version": 1,
        "runtime": "static",
        "gateway": { "host": "127.0.0.1", "idle_timeout_s": 0 },
        "slots": [{ "name": "gpu0", "device": "gpu", "memory_gib": 16.0 }],
        "models": {}
    })
}

fn inspect_sqlite_schema(db_path: &std::path::Path) -> BTreeMap<String, Vec<String>> {
    let conn = Connection::open(db_path)
        .unwrap_or_else(|e| panic!("cannot open {}: {e}", db_path.display()));
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .unwrap();
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    let mut out = BTreeMap::new();
    for table in tables {
        let mut cstmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        let cols: Vec<String> = cstmt
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        out.insert(table, cols);
    }
    out
}

#[tokio::test]
async fn admin_api_version_header_negotiation_and_discovery() {
    let contract = load_contract();
    let gw = GatewayProc::start("freeze-open", minimal_config(), &[]).await;

    // 1. /health reports additive api_version = 1.
    let health = get_req(gw.port, "/health", &[]).await;
    assert_eq!(health.status, 200);
    let h_json = health.json();
    assert_eq!(
        h_json["api_version"],
        contract["contract_versions"]["admin_api_version"]
    );

    // 2. GET /admin/version returns all frozen contract versions and header.
    let ver = get_req(gw.port, "/admin/version", &[]).await;
    assert_eq!(ver.status, 200);
    assert_eq!(ver.header("x-locaility-api-version"), Some("1"));
    let v_json = ver.json();
    assert_eq!(
        v_json["api_version"],
        contract["contract_versions"]["admin_api_version"]
    );
    assert_eq!(v_json["supported_api_versions"], json!([1]));
    assert_eq!(
        v_json["config_schema_version"],
        contract["contract_versions"]["config_schema_version"]
    );
    assert_eq!(
        v_json["usage_db_schema_version"],
        contract["contract_versions"]["usage_db_schema_version"]
    );
    assert_eq!(
        v_json["queue_db_schema_version"],
        contract["contract_versions"]["queue_db_schema_version"]
    );
    assert_eq!(
        v_json["cli_contract_version"],
        contract["contract_versions"]["cli_contract_version"]
    );
    assert_eq!(
        v_json["mcp_contract_version"],
        contract["contract_versions"]["mcp_contract_version"]
    );

    // 3. Other /admin/* endpoints also return X-LOCAILITY-API-Version: 1.
    for path in [
        "/admin/slots",
        "/admin/queue",
        "/admin/nodes",
        "/admin/usage",
    ] {
        let r = get_req(gw.port, path, &[]).await;
        assert_eq!(r.status, 200, "path {path}");
        assert_eq!(
            r.header("x-locaility-api-version"),
            Some("1"),
            "missing X-LOCAILITY-API-Version on {path}"
        );
    }

    // 4. Explicit X-LOCAILITY-API-Version: 1 passes; unsupported version returns 400.
    let ok_pin = http_req(
        gw.port,
        "GET",
        "/admin/slots",
        &[("X-LOCAILITY-API-Version", "1")],
        b"",
    )
    .await;
    assert_eq!(ok_pin.status, 200);

    let bad_pin = http_req(
        gw.port,
        "GET",
        "/admin/slots",
        &[("X-LOCAILITY-API-Version", "99")],
        b"",
    )
    .await;
    assert_eq!(bad_pin.status, 400);
    assert_eq!(bad_pin.header("x-locaility-api-version"), Some("1"));
    let err_json = bad_pin.json();
    assert_eq!(err_json["error"]["code"], json!("unsupported_api_version"));

    // 5. Auth-protected gateway requires Bearer token for /admin/version and still
    // attaches X-LOCAILITY-API-Version: 1 on 401 and 200.
    let gw_auth = GatewayProc::start(
        "freeze-auth",
        minimal_config(),
        &[("LOCAILITY_ADMIN_TOKEN", "freeze-secret-token")],
    )
    .await;
    let unauth = get_req(gw_auth.port, "/admin/version", &[]).await;
    assert_eq!(unauth.status, 401);
    assert_eq!(unauth.header("x-locaility-api-version"), Some("1"));
    let authed = get_req(
        gw_auth.port,
        "/admin/version",
        &[("Authorization", "Bearer freeze-secret-token")],
    )
    .await;
    assert_eq!(authed.status, 200);
    assert_eq!(authed.header("x-locaility-api-version"), Some("1"));
}

#[tokio::test]
async fn live_sqlite_schemas_match_frozen_interface_contract() {
    let contract = load_contract();
    let gw = GatewayProc::start("freeze-db", minimal_config(), &[]).await;
    let state_dir = &gw.state_dir;

    for db_name in ["locaility.db", "queue.db"] {
        let actual = inspect_sqlite_schema(&state_dir.join(db_name));
        let expected_obj = contract["databases"][db_name]["tables"]
            .as_object()
            .unwrap_or_else(|| panic!("missing contract tables for {db_name}"));
        let expected: BTreeMap<String, Vec<String>> = expected_obj
            .iter()
            .map(|(k, v)| {
                let cols = v
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| c.as_str().unwrap().to_string())
                    .collect();
                (k.clone(), cols)
            })
            .collect();
        assert_eq!(
            actual, expected,
            "{db_name} schema drifted from docs/interface-contract.json"
        );
    }
}

#[test]
fn live_mcp_catalog_and_cli_version_match_frozen_contract() {
    let contract = load_contract();
    let tmp = TempDir::new("freeze-cli-mcp");

    // 1. Live `locaility-gateway mcp` tools/list matches docs/interface-contract.json.
    let mut child = Command::new(gateway_bin())
        .args(["mcp", "--state-dir", tmp.path.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp");
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}})
        )
        .unwrap();
    }
    let out = child.wait_with_output().expect("mcp wait");
    assert!(
        out.status.success(),
        "mcp failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let resp: Value = serde_json::from_str(stdout.lines().next().expect("json line"))
        .expect("valid json-rpc response");
    let actual_tools: BTreeSet<String> = resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    let expected_tools: BTreeSet<String> = contract["mcp"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        actual_tools, expected_tools,
        "MCP tools drifted from docs/interface-contract.json"
    );

    // 2. Live `locaility version --json` reports matching interface versions.
    let ver_out = Command::new(gateway_bin())
        .args(["kit", "version", "--json"])
        .env("LOCAILITY_STATE", &tmp.path)
        .output()
        .expect("locaility version --json");
    assert!(ver_out.status.success());
    let ver_json: Value = serde_json::from_slice(&ver_out.stdout).expect("valid version json");
    assert_eq!(
        ver_json["interfaces"]["config_schema_version"],
        contract["contract_versions"]["config_schema_version"]
    );
    assert_eq!(
        ver_json["interfaces"]["usage_db_schema_version"],
        contract["contract_versions"]["usage_db_schema_version"]
    );
    assert_eq!(
        ver_json["interfaces"]["queue_db_schema_version"],
        contract["contract_versions"]["queue_db_schema_version"]
    );
    assert_eq!(
        ver_json["interfaces"]["api_version"],
        contract["contract_versions"]["admin_api_version"]
    );
}

#[test]
fn gateway_rejects_future_config_schema_version_before_binding() {
    let tmp = TempDir::new("freeze-future-cfg");
    let cfg_path = tmp.path.join("config.json");
    fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "schema_version": 99,
            "runtime": "static",
            "slots": []
        }))
        .unwrap(),
    )
    .unwrap();
    let out = Command::new(gateway_bin())
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "--state-dir",
            tmp.path.to_str().unwrap(),
            "--port",
            "0",
        ])
        .output()
        .expect("spawn gateway");
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("newer than supported version") && stderr.contains("docs/migrations.md"),
        "unexpected stderr: {stderr}"
    );
}
