// crates/locaility-domain/src/harness/mcp_advisor.rs
//! Optional installer/checker (`locaility harness mcp <check|install|remove> --advisor`)
//! for the external MIT `io.github.RyanAlberts/agent-harnesses` MCP server
//! (`uvx agent-harnesses-mcp`) across all 7 supported MCP client platforms.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::cli_kit::take_opt_val;
use crate::runtime;

use super::cli::confirm;
use super::mcp_clients::{
    commit_text, is_toml, read_json_doc, read_toml_doc, target_path, McpClientPlatform,
};
use super::prereqs;

pub const ADVISOR_MCP_KEY: &str = "agent-harnesses";
pub const ADVISOR_REGISTRY_ID: &str = "io.github.RyanAlberts/agent-harnesses";

fn desired_advisor_entry(platform: McpClientPlatform, root_key: &str) -> Value {
    match platform {
        McpClientPlatform::OpenCode => json!({
            "type": "local",
            "command": ["uvx", "agent-harnesses-mcp"],
            "enabled": true
        }),
        McpClientPlatform::Claude => json!({
            "type": "stdio",
            "command": "uvx",
            "args": ["agent-harnesses-mcp"]
        }),
        McpClientPlatform::Copilot if root_key != "servers" => json!({
            "type": "local",
            "command": "uvx",
            "args": ["agent-harnesses-mcp"],
            "tools": ["*"]
        }),
        McpClientPlatform::Copilot => json!({
            "type": "stdio",
            "command": "uvx",
            "args": ["agent-harnesses-mcp"]
        }),
        _ => json!({
            "command": "uvx",
            "args": ["agent-harnesses-mcp"]
        }),
    }
}

pub fn run_advisor_mcp_client_action(
    platform: McpClientPlatform,
    home: &Path,
    project: Option<&Path>,
    action: &str,
    dry_run: bool,
) -> Result<Value, String> {
    let (path, root_key) = target_path(platform, home, project);
    if action == "check" {
        if !path.is_file() {
            return Ok(json!({
                "platform": platform.id(),
                "path": path.display().to_string(),
                "root_key": root_key,
                "server": ADVISOR_MCP_KEY,
                "status": "missing",
            }));
        }
        let found = if is_toml(&path) {
            read_toml_doc(&path)?
                .get(root_key)
                .and_then(toml::Value::as_table)
                .and_then(|t| t.get(ADVISOR_MCP_KEY))
                .and_then(|v| serde_json::to_value(v).ok())
        } else {
            read_json_doc(&path)?
                .get(root_key)
                .and_then(Value::as_object)
                .and_then(|m| m.get(ADVISOR_MCP_KEY))
                .cloned()
        };
        let status = match found {
            None => "missing",
            Some(entry) => {
                let txt = entry.to_string();
                if txt.contains("agent-harnesses-mcp") {
                    "ok"
                } else {
                    "stale"
                }
            }
        };
        return Ok(json!({
            "platform": platform.id(),
            "path": path.display().to_string(),
            "root_key": root_key,
            "server": ADVISOR_MCP_KEY,
            "status": status,
        }));
    }

    let existed = path.is_file();
    if is_toml(&path) {
        let mut doc = read_toml_doc(&path)?;
        let mut desired_tbl = toml::map::Map::new();
        desired_tbl.insert("command".into(), toml::Value::String("uvx".into()));
        desired_tbl.insert(
            "args".into(),
            toml::Value::Array(vec![toml::Value::String("agent-harnesses-mcp".into())]),
        );
        let desired_val = toml::Value::Table(desired_tbl);
        match action {
            "install" => {
                let servers = doc
                    .entry(root_key.to_string())
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
                if !servers.is_table() {
                    *servers = toml::Value::Table(toml::map::Map::new());
                }
                let tbl = servers
                    .as_table_mut()
                    .ok_or_else(|| "invalid TOML table".to_string())?;
                if tbl.get(ADVISOR_MCP_KEY) == Some(&desired_val) {
                    return Ok(json!({
                        "platform": platform.id(),
                        "path": path.display().to_string(),
                        "root_key": root_key,
                        "action": "unchanged",
                        "dry_run": dry_run,
                    }));
                }
                tbl.insert(ADVISOR_MCP_KEY.to_string(), desired_val);
                let rendered = toml::to_string_pretty(&toml::Value::Table(doc))
                    .map_err(|e| format!("cannot encode TOML: {e}"))?;
                let verb = if existed { "update" } else { "create" };
                let mut res = commit_text(&path, &rendered, existed, dry_run, verb)?;
                res["platform"] = json!(platform.id());
                res["path"] = json!(path.display().to_string());
                res["root_key"] = json!(root_key);
                Ok(res)
            }
            "remove" => {
                let removed = doc
                    .get_mut(root_key)
                    .and_then(toml::Value::as_table_mut)
                    .and_then(|t| t.remove(ADVISOR_MCP_KEY));
                if removed.is_none() {
                    return Ok(json!({
                        "platform": platform.id(),
                        "path": path.display().to_string(),
                        "root_key": root_key,
                        "action": "unchanged",
                        "dry_run": dry_run,
                    }));
                }
                let rendered = toml::to_string_pretty(&toml::Value::Table(doc))
                    .map_err(|e| format!("cannot encode TOML: {e}"))?;
                let mut res = commit_text(&path, &rendered, existed, dry_run, "remove")?;
                res["platform"] = json!(platform.id());
                res["path"] = json!(path.display().to_string());
                res["root_key"] = json!(root_key);
                Ok(res)
            }
            other => Err(format!("unknown MCP action '{other}'")),
        }
    } else {
        let mut doc = read_json_doc(&path)?;
        let desired = desired_advisor_entry(platform, root_key);
        match action {
            "install" => {
                let servers = doc
                    .entry(root_key.to_string())
                    .or_insert_with(|| Value::Object(Map::new()));
                if !servers.is_object() {
                    *servers = Value::Object(Map::new());
                }
                let map = servers
                    .as_object_mut()
                    .ok_or_else(|| "invalid JSON server map".to_string())?;
                if map.get(ADVISOR_MCP_KEY) == Some(&desired) {
                    return Ok(json!({
                        "platform": platform.id(),
                        "path": path.display().to_string(),
                        "root_key": root_key,
                        "action": "unchanged",
                        "dry_run": dry_run,
                    }));
                }
                map.insert(ADVISOR_MCP_KEY.to_string(), desired);
                let rendered = format!(
                    "{}\n",
                    serde_json::to_string_pretty(&Value::Object(doc)).unwrap_or_default()
                );
                let verb = if existed { "update" } else { "create" };
                let mut res = commit_text(&path, &rendered, existed, dry_run, verb)?;
                res["platform"] = json!(platform.id());
                res["path"] = json!(path.display().to_string());
                res["root_key"] = json!(root_key);
                Ok(res)
            }
            "remove" => {
                let removed = doc
                    .get_mut(root_key)
                    .and_then(Value::as_object_mut)
                    .and_then(|m| m.remove(ADVISOR_MCP_KEY));
                if removed.is_none() {
                    return Ok(json!({
                        "platform": platform.id(),
                        "path": path.display().to_string(),
                        "root_key": root_key,
                        "action": "unchanged",
                        "dry_run": dry_run,
                    }));
                }
                let rendered = format!(
                    "{}\n",
                    serde_json::to_string_pretty(&Value::Object(doc)).unwrap_or_default()
                );
                let mut res = commit_text(&path, &rendered, existed, dry_run, "remove")?;
                res["platform"] = json!(platform.id());
                res["path"] = json!(path.display().to_string());
                res["root_key"] = json!(root_key);
                Ok(res)
            }
            other => Err(format!("unknown MCP action '{other}'")),
        }
    }
}

pub fn cmd_harness_mcp_advisor(argv: &[String]) -> i32 {
    let Some(action) = argv.first().map(String::as_str) else {
        eprintln!("usage: locaility harness mcp <check|install|remove> --advisor [--platform ID] [--all] [--project DIR] [--install-prereqs] [--yes] [--dry-run] [--json]");
        return 2;
    };
    if !matches!(action, "check" | "install" | "remove") {
        eprintln!("locaility harness mcp --advisor: expected check | install | remove");
        return 2;
    }
    let mut plats = Vec::new();
    let mut all = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut yes = false;
    let mut install_prereqs = false;
    let mut project: Option<PathBuf> = None;
    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--advisor" | "--acp" => {}
            "--platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => match McpClientPlatform::parse(&v) {
                    Some(p) => plats.push(p),
                    None => {
                        eprintln!("locaility harness mcp: unknown platform '{v}'");
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility harness mcp: {e}");
                    return 2;
                }
            },
            "--project" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => project = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility harness mcp: {e}");
                    return 2;
                }
            },
            "--all" => all = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            "--yes" => yes = true,
            "--install-prereqs" => install_prereqs = true,
            other => {
                eprintln!("locaility harness mcp: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }

    if action == "install" {
        if let Err(e) = prereqs::ensure_prereqs_cli(
            Some(ADVISOR_MCP_KEY),
            &["uv".to_string()],
            install_prereqs,
            dry_run,
        ) {
            eprintln!("locaility harness mcp --advisor: {e}");
            return 2;
        }
        if !dry_run && !yes && !confirm(&format!("Configure {ADVISOR_REGISTRY_ID} (uvx agent-harnesses-mcp) across selected MCP clients?")) {
            eprintln!("skipped; pass --yes to approve non-interactively");
            return 1;
        }
    }

    let home = runtime::expand_home("~");
    let selected: Vec<McpClientPlatform> = if !plats.is_empty() {
        plats
    } else if all || project.is_some() {
        McpClientPlatform::all().to_vec()
    } else {
        McpClientPlatform::all()
            .iter()
            .copied()
            .filter(|p| p.is_detected(&home))
            .collect()
    };

    let mut results = Vec::new();
    let mut all_ok = true;
    for p in selected {
        match run_advisor_mcp_client_action(p, &home, project.as_deref(), action, dry_run) {
            Ok(res) => {
                if action == "check" && res["status"].as_str() != Some("ok") {
                    all_ok = false;
                }
                if !as_json {
                    let verb = res
                        .get("status")
                        .or_else(|| res.get("action"))
                        .and_then(Value::as_str)
                        .unwrap_or("ok");
                    println!(
                        "  {verb:<20} {:<12} {} [{}]",
                        p.id(),
                        res["path"].as_str().unwrap_or(""),
                        ADVISOR_MCP_KEY
                    );
                }
                results.push(res);
            }
            Err(e) => {
                all_ok = false;
                if !as_json {
                    eprintln!("  ERROR                {:<12} {e}", p.id());
                }
                results.push(json!({"platform": p.id(), "status": "error", "error": e}));
            }
        }
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": all_ok,
                "server": ADVISOR_MCP_KEY,
                "registry_id": ADVISOR_REGISTRY_ID,
                "action": action,
                "dry_run": dry_run,
                "results": results,
            }))
            .unwrap_or_default()
        );
    }
    if action == "check" && !all_ok {
        1
    } else {
        0
    }
}
