// crates/xtask/src/interface_freeze.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust frozen interface contract validator (`docs/interface-contract.json`).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::git::{git_output, git_stdout};

fn collect_rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name == "target" || name == "xtask" {
            continue;
        }
        if p.is_dir() {
            collect_rust_sources(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(p);
        }
    }
}

fn workspace_rust_sources(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let gw_src = root.join("gateway/src");
    if gw_src.is_dir() {
        collect_rust_sources(&gw_src, &mut files);
    }
    let crates_dir = root.join("crates");
    if crates_dir.is_dir() {
        collect_rust_sources(&crates_dir, &mut files);
    }
    files
}

fn find_pub_const_u64(sources: &[PathBuf], const_name: &str) -> Option<u64> {
    let needle = format!("pub const {const_name}:");
    for path in sources {
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        for line in text.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with(&needle) {
                if let Some((_, rhs)) = trimmed.split_once('=') {
                    let digits: String = rhs
                        .trim()
                        .trim_end_matches(';')
                        .trim()
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if let Ok(v) = digits.parse::<u64>() {
                        return Some(v);
                    }
                }
            }
        }
    }
    None
}

fn extract_quoted_literals(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let start = i + 1;
            let mut cur = start;
            while cur < bytes.len() {
                if bytes[cur] == b'\\' {
                    cur += 2;
                    continue;
                }
                if bytes[cur] == b'"' {
                    out.push(s[start..cur].to_string());
                    cur += 1;
                    break;
                }
                cur += 1;
            }
            i = cur;
        } else {
            i += 1;
        }
    }
    out
}

fn extract_admin_routes(sources: &[PathBuf]) -> BTreeSet<String> {
    let mut routes = BTreeSet::new();
    for path in sources {
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if fname.ends_with("_tests.rs") || fname.starts_with("tests") {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let mut rest = text.as_str();
        while let Some(pos) = rest.find(".route(") {
            let after = rest[pos + ".route(".len()..].trim_start();
            if after.starts_with("\"/admin/") {
                if let Some(lit) = extract_quoted_literals(after).into_iter().next() {
                    if lit.starts_with("/admin/") {
                        routes.insert(lit);
                    }
                }
            }
            rest = &rest[pos + ".route(".len()..];
        }
    }
    routes
}

fn extract_raw_config_fields(sources: &[PathBuf]) -> BTreeSet<String> {
    let mut fields = BTreeSet::new();
    for path in sources {
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let mut in_struct = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("struct RawConfig {")
                || trimmed.starts_with("pub struct RawConfig {")
            {
                in_struct = true;
                continue;
            }
            if in_struct {
                if line.starts_with('}') {
                    break;
                }
                if trimmed.starts_with('#') || trimmed.starts_with("//") || trimmed.is_empty() {
                    continue;
                }
                if let Some((lhs, _)) = trimmed.split_once(':') {
                    let field = lhs.split_whitespace().last().unwrap_or("").trim();
                    if !field.is_empty()
                        && field
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                    {
                        fields.insert(field.to_string());
                    }
                }
            }
        }
        if !fields.is_empty() {
            break;
        }
    }
    fields
}

fn is_lower_cli_token(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn extract_kit_commands(sources: &[PathBuf]) -> BTreeSet<String> {
    let mut cmds = BTreeSet::new();
    for path in sources {
        if path.file_name().and_then(|s| s.to_str()) != Some("cli_kit.rs") {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let mut in_match = false;
        for line in text.lines() {
            if line.contains("match argv[0].as_str()") {
                in_match = true;
            }
            if in_match {
                for lit in extract_quoted_literals(line) {
                    if is_lower_cli_token(&lit)
                        && !matches!(
                            lit.as_str(),
                            "kit" | "installed" | "interfaces" | "message" | "version"
                        )
                    {
                        cmds.insert(lit);
                    }
                }
                if line.contains("other =>") {
                    break;
                }
            }
        }
        if !cmds.is_empty() {
            cmds.insert("version".to_string());
            break;
        }
    }
    cmds
}

fn extract_use_commands(sources: &[PathBuf]) -> BTreeSet<String> {
    let mut cmds = BTreeSet::new();
    for path in sources {
        if path.file_name().and_then(|s| s.to_str()) != Some("cli_use.rs") {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let mut in_arr = false;
        for line in text.lines() {
            if line.starts_with("const COMMANDS:") || line.starts_with("pub const COMMANDS:") {
                in_arr = true;
            }
            if in_arr {
                for lit in extract_quoted_literals(line) {
                    if is_lower_cli_token(&lit) && lit != "help" {
                        cmds.insert(lit);
                    }
                }
                if line.contains("];") {
                    break;
                }
            }
        }
        if !cmds.is_empty() {
            break;
        }
    }
    cmds
}

fn extract_mcp_tools(sources: &[PathBuf]) -> BTreeSet<String> {
    let mut tools = BTreeSet::new();
    for path in sources {
        let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let in_mcp = path.components().any(|c| c.as_os_str() == "mcp");
        if !in_mcp || !(fname.starts_with("tools") || fname == "finder_tools.rs") {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        for line in text.lines() {
            if !line.contains("\"name\"") {
                continue;
            }
            for lit in extract_quoted_literals(line) {
                if lit.starts_with("locaility_")
                    && lit[10..]
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b == b'_')
                {
                    tools.insert(lit);
                }
            }
        }
    }
    tools
}

fn json_str_set(arr: Option<&Value>) -> BTreeSet<String> {
    arr.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn db_table_col_set(contract: &Value, db_name: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(tables) = contract
        .pointer(&format!("/databases/{db_name}/tables"))
        .and_then(Value::as_object)
    {
        for (tbl, cols) in tables {
            if let Some(arr) = cols.as_array() {
                for col in arr.iter().filter_map(Value::as_str) {
                    out.insert(format!("{tbl}.{col}"));
                }
            }
        }
    }
    out
}

fn compare_sets(
    label: &str,
    expected: &BTreeSet<String>,
    actual: &BTreeSet<String>,
    fail: &mut bool,
) {
    if expected == actual {
        return;
    }
    *fail = true;
    eprintln!("check-interface-freeze: DRIFT in {label} (expected in docs/interface-contract.json vs actual in source):");
    for missing in expected.difference(actual) {
        eprintln!("  - {missing}");
    }
    for added in actual.difference(expected) {
        eprintln!("  + {added}");
    }
}

pub fn run_check_interface_freeze(root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    let mut base_ref: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base" => {
                base_ref = Some(crate::git::take_flag_val(
                    "check-interface-freeze",
                    args,
                    i,
                    "--base",
                )?);
                i += 2;
            }
            "-h" | "--help" => {
                println!("usage: cargo xtask check-interface-freeze [--base GIT_REF]");
                return Ok(());
            }
            other => {
                return Err((
                    2,
                    format!("check-interface-freeze: unknown option: {other}"),
                ));
            }
        }
    }

    let contract_rel = "docs/interface-contract.json";
    let contract_path = root.join(contract_rel);
    let raw = fs::read_to_string(&contract_path)
        .map_err(|_| (1, format!("check-interface-freeze: missing {contract_rel}")))?;
    let contract: Value = serde_json::from_str(&raw).map_err(|e| {
        (
            1,
            format!("check-interface-freeze: invalid JSON in {contract_rel}: {e}"),
        )
    })?;

    let sources = workspace_rust_sources(root);
    let mut fail = false;

    for (const_name, ptr) in [
        (
            "CONFIG_SCHEMA_VERSION",
            "/contract_versions/config_schema_version",
        ),
        (
            "USAGE_DB_SCHEMA_VERSION",
            "/contract_versions/usage_db_schema_version",
        ),
        (
            "QUEUE_DB_SCHEMA_VERSION",
            "/contract_versions/queue_db_schema_version",
        ),
        ("ADMIN_API_VERSION", "/contract_versions/admin_api_version"),
        (
            "CLI_CONTRACT_VERSION",
            "/contract_versions/cli_contract_version",
        ),
        (
            "MCP_CONTRACT_VERSION",
            "/contract_versions/mcp_contract_version",
        ),
    ] {
        let actual = find_pub_const_u64(&sources, const_name);
        let expected = contract.pointer(ptr).and_then(Value::as_u64);
        if actual.is_none() || actual != expected {
            eprintln!(
                "check-interface-freeze: ERROR: {const_name} in Rust source ({actual:?}) does not match {contract_rel} {ptr} ({expected:?})"
            );
            fail = true;
        }
    }

    let expected_admin: BTreeSet<String> = contract
        .pointer("/admin_api/endpoints")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|e| e.get("path").and_then(Value::as_str))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    compare_sets(
        "/admin/* routes",
        &expected_admin,
        &extract_admin_routes(&sources),
        &mut fail,
    );
    compare_sets(
        "RawConfig fields",
        &json_str_set(contract.pointer("/config/raw_config_fields")),
        &extract_raw_config_fields(&sources),
        &mut fail,
    );
    compare_sets(
        "locaility CLI subcommands",
        &json_str_set(contract.pointer("/cli/locaility_commands")),
        &extract_kit_commands(&sources),
        &mut fail,
    );
    compare_sets(
        "llm-use CLI subcommands",
        &json_str_set(contract.pointer("/cli/llm_use_commands")),
        &extract_use_commands(&sources),
        &mut fail,
    );
    compare_sets(
        "MCP tool catalog",
        &json_str_set(contract.pointer("/mcp/tools")),
        &extract_mcp_tools(&sources),
        &mut fail,
    );

    if let Some(base) = base_ref.as_deref().filter(|s| !s.is_empty()) {
        let base_spec = format!("{base}:{contract_rel}");
        if let Ok(base_raw) = git_stdout(root, &["show", &base_spec]) {
            if let Ok(base_c) = serde_json::from_str::<Value>(&base_raw) {
                let mig_changed =
                    git_output(root, &["diff", "--quiet", base, "--", "docs/migrations.md"])
                        .is_ok_and(|o| !o.status.success());

                let checks: Vec<(&str, BTreeSet<String>, BTreeSet<String>, &str)> = vec![
                    (
                        "admin_api.endpoints",
                        base_c
                            .pointer("/admin_api/endpoints")
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(|e| e.get("path").and_then(Value::as_str))
                                    .map(String::from)
                                    .collect()
                            })
                            .unwrap_or_default(),
                        expected_admin.clone(),
                        "/contract_versions/admin_api_version",
                    ),
                    (
                        "config.raw_config_fields",
                        json_str_set(base_c.pointer("/config/raw_config_fields")),
                        json_str_set(contract.pointer("/config/raw_config_fields")),
                        "/contract_versions/config_schema_version",
                    ),
                    (
                        "locaility.db tables/columns",
                        db_table_col_set(&base_c, "locaility.db"),
                        db_table_col_set(&contract, "locaility.db"),
                        "/contract_versions/usage_db_schema_version",
                    ),
                    (
                        "queue.db tables/columns",
                        db_table_col_set(&base_c, "queue.db"),
                        db_table_col_set(&contract, "queue.db"),
                        "/contract_versions/queue_db_schema_version",
                    ),
                    (
                        "cli.binaries",
                        json_str_set(base_c.pointer("/cli/binaries")),
                        json_str_set(contract.pointer("/cli/binaries")),
                        "/contract_versions/cli_contract_version",
                    ),
                    (
                        "cli.locaility_commands",
                        json_str_set(base_c.pointer("/cli/locaility_commands")),
                        json_str_set(contract.pointer("/cli/locaility_commands")),
                        "/contract_versions/cli_contract_version",
                    ),
                    (
                        "cli.llm_use_commands",
                        json_str_set(base_c.pointer("/cli/llm_use_commands")),
                        json_str_set(contract.pointer("/cli/llm_use_commands")),
                        "/contract_versions/cli_contract_version",
                    ),
                    (
                        "mcp.tools",
                        json_str_set(base_c.pointer("/mcp/tools")),
                        json_str_set(contract.pointer("/mcp/tools")),
                        "/contract_versions/mcp_contract_version",
                    ),
                ];

                for (label, base_set, head_set, ver_ptr) in checks {
                    let removed: Vec<&String> = base_set.difference(&head_set).collect();
                    if !removed.is_empty() {
                        let old_v = base_c.pointer(ver_ptr).and_then(Value::as_u64).unwrap_or(0);
                        let new_v = contract
                            .pointer(ver_ptr)
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        if new_v <= old_v {
                            let names = removed
                                .iter()
                                .map(|s| s.as_str())
                                .collect::<Vec<_>>()
                                .join(" ");
                            eprintln!(
                                "check-interface-freeze: ERROR: breaking removal in {label} without bumping {ver_ptr} ({old_v} -> {new_v}): {names}"
                            );
                            fail = true;
                        }
                        if !mig_changed {
                            eprintln!(
                                "check-interface-freeze: ERROR: breaking removal in {label} requires updating docs/migrations.md"
                            );
                            fail = true;
                        }
                    }
                }
            }
        }
    }

    if fail {
        return Err((
            1,
            "check-interface-freeze: FAILED (update docs/interface-contract.json, bump version constants in schema.rs, and document breaking changes in docs/migrations.md)".to_string(),
        ));
    }

    let cv = &contract["contract_versions"];
    println!(
        "interface-freeze: ok (config v{}, usage_db v{}, queue_db v{}, admin_api v{}, cli v{}, mcp v{})",
        cv["config_schema_version"],
        cv["usage_db_schema_version"],
        cv["queue_db_schema_version"],
        cv["admin_api_version"],
        cv["cli_contract_version"],
        cv["mcp_contract_version"]
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_admin_routes_handles_arbitrary_indentation() {
        let dir =
            std::env::temp_dir().join(format!("locaility-xtask-ifreeze-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("router_sub.rs");
        fs::write(
            &src,
            "pub fn sub() -> Router {\n    Router::new()\n        .route(\n                \"/admin/custom\",\n                get(h),\n        )\n        .route( \"/admin/inline\", post(h2))\n}\n",
        )
        .unwrap();
        let found = extract_admin_routes(&[src]);
        let _ = fs::remove_dir_all(&dir);
        assert!(
            found.contains("/admin/custom"),
            "missing /admin/custom: {found:?}"
        );
        assert!(
            found.contains("/admin/inline"),
            "missing /admin/inline: {found:?}"
        );
    }
}
