// crates/locaility-cli/src/mcp/tools_coordinator.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only MCP tool `locaility_coordinator`: inspects discovered coordinators
//! and current client selection without allowing agents to self-approve trust
//! pins or switch coordinators without explicit user confirmation.

use std::path::Path;

use serde_json::{json, Value};

use super::tools::{tool_err, tool_ok};
use crate::config::Config;
use crate::lan::cli_client::candidate_to_json;
use crate::lan::client_store::ClientCoordinatorStore;
use crate::lan::resolver::{
    active_local_lan_ips, discover_all_candidates, pick_nearest_healthy, resolve_effective_target,
    ResolveInputs,
};

pub fn definitions() -> Value {
    json!([
        {
            "name": "locaility_coordinator",
            "description": "Read-only inspection of discovered LAN/DNS/IT coordinators and current client coordinator selection (`action`: `status` or `list`). Changing the selected coordinator or trusting a fingerprint requires explicit user confirmation via `locaility coordinator select` or `/dashboard/nodes`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["status", "list"],
                        "description": "Read-only action (`status` or `list`)."
                    },
                    "domain": {
                        "type": "string",
                        "description": "Optional explicit unicast DNS SRV domain (`_locaility._tcp.<domain>`)."
                    }
                }
            }
        }
    ])
}

pub async fn call(name: &str, args: &Value, state_dir: &Path) -> Option<Value> {
    if name != "locaility_coordinator" {
        return None;
    }
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("status")
        .trim()
        .to_ascii_lowercase();

    match action.as_str() {
        "status" => {
            let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
            let store = ClientCoordinatorStore::load_or_default(state_dir);
            let local_url = format!("http://{}:{}", cfg.gateway.host, cfg.gateway.port);
            let env_url = std::env::var("LOCAILITY_GATEWAY_URL").ok();
            let resolved = resolve_effective_target(&ResolveInputs {
                cli_coordinator: None,
                cli_fingerprint: None,
                env_gateway_url: env_url.as_deref(),
                store: &store,
                local_gateway_url: &local_url,
            });
            let (resolved_url, resolved_src, resolve_err) = match resolved {
                Ok(r) => (Some(r.url), Some(r.source), None),
                Err(e) => (None, None, Some(e)),
            };
            let trusted_summary: Vec<Value> = store
                .trusted
                .iter()
                .map(|p| {
                    json!({
                        "id": p.id,
                        "name": p.name,
                        "url": p.url,
                        "fingerprint": p.fingerprint,
                        "trust_status": p.trust_mode.badge(p.allow_plaintext),
                        "source": p.source,
                    })
                })
                .collect();
            let payload = json!({
                "mode": store.mode.as_str(),
                "selected_id": store.selected_id,
                "selected_url": store.selected_url,
                "effective_url": resolved_url,
                "effective_source": resolved_src,
                "error": resolve_err,
                "fallback_order": store.fallback_order,
                "failback_cooldown_s": store.failback_cooldown_s,
                "trusted": trusted_summary,
                "lan_advertising": cfg.gateway.lan.enabled && cfg.gateway.lan.advertise,
            });
            Some(tool_ok(
                serde_json::to_string_pretty(&payload).unwrap_or_default(),
            ))
        }
        "list" => {
            let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
            let store = ClientCoordinatorStore::load_or_default(state_dir);
            let domain = args.get("domain").and_then(Value::as_str);
            let candidates =
                discover_all_candidates(state_dir, &cfg, domain, None, None).await;
            let local_ips = active_local_lan_ips();
            let nearest_id = pick_nearest_healthy(&candidates, &local_ips).map(|c| c.id.clone());
            let rows: Vec<Value> = candidates
                .iter()
                .map(|c| candidate_to_json(c, &store, nearest_id.as_deref()))
                .collect();
            let payload = json!({
                "mode": store.mode.as_str(),
                "selected_id": store.selected_id,
                "nearest_healthy_id": nearest_id,
                "coordinators": rows,
            });
            Some(tool_ok(
                serde_json::to_string_pretty(&payload).unwrap_or_default(),
            ))
        }
        other => Some(tool_err(format!(
            "locaility_coordinator action '{other}' is read-only-restricted: agents cannot change coordinator selection or trust pins over MCP. Ask the user to run `locaility coordinator select` or confirm in `/dashboard/nodes`."
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mcp_locaility_coordinator_is_strictly_read_only() {
        let dir = crate::kit::test_env::unique_temp_dir("mcp-coord-ro");
        let status_res = call("locaility_coordinator", &json!({"action": "status"}), &dir)
            .await
            .expect("handled by tools_coordinator");
        assert_ne!(status_res.get("isError"), Some(&json!(true)));

        for forbidden in ["select", "trust", "forget", "advertise"] {
            let mut_res = call(
                "locaility_coordinator",
                &json!({"action": forbidden, "target": "auto"}),
                &dir,
            )
            .await
            .expect("handled by tools_coordinator");
            assert_eq!(
                mut_res.get("isError"),
                Some(&json!(true)),
                "MCP action '{forbidden}' must fail closed so agents cannot approve trust changes"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
