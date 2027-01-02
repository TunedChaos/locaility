// crates/locaility-server/src/admin/openapi_llms.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unified single-file `llms.txt` / `LLM.txt` Markdown generator rendered
//! directly from the live OpenAPI 3.1.0 document so endpoint coverage, headers,
//! and schemas never drift from `docs/interface-contract.json`.

use std::fmt::Write as _;

use serde_json::{Map, Value};

const METHODS: &[&str] = &["get", "post", "put", "patch", "delete"];

/// Render the complete unified `llms.txt` Markdown specification for the active
/// gateway instance.
pub(super) fn render_llms_txt(
    doc: &Value,
    server_url: &str,
    admin_auth_configured: bool,
) -> String {
    let version = doc["info"]["version"]
        .as_str()
        .unwrap_or(crate::kit::VERSION);
    let mut out = String::with_capacity(48 * 1024);

    let _ = writeln!(out, "# LocAIlity Gateway HTTP API (v{version})\n");
    let _ = writeln!(
        out,
        "> Unified single-file LLM and developer HTTP API reference for LocAIlity Gateway: OpenAI Chat/Completions/Embeddings, Anthropic Messages, OpenAI Responses, SSE/WebSocket Event Bus, adaptive bandit routing, slot and worker UUID scheduling, and Fleet Control Plane.\n"
    );

    let _ = writeln!(out, "## Base URL & Machine Discovery\n");
    let _ = writeln!(out, "- Active Gateway Origin: `{server_url}`");
    let _ = writeln!(
        out,
        "- Admin API Contract Version: `1` (send/expect `X-LOCAILITY-API-Version: 1`)"
    );
    let _ = writeln!(
        out,
        "- Interactive API Reference (persistent Gateway UI): `{server_url}/dashboard/api` (redirects: `{server_url}/docs`, `{server_url}/api-docs`)"
    );
    let _ = writeln!(
        out,
        "- OpenAPI 3.1.0 JSON Specification: `{server_url}/openapi.json`"
    );
    let _ = writeln!(
        out,
        "- Unified LLM Markdown Specification: `{server_url}/llms.txt` (aliases: `{server_url}/LLM.txt`, `{server_url}/llm.txt`, `{server_url}/llms-full.txt`)\n"
    );

    write_auth_and_routing_sections(&mut out, doc, admin_auth_configured);
    write_quickstart_section(&mut out, server_url);
    write_operations_by_tag(&mut out, doc);

    out
}

fn write_auth_and_routing_sections(out: &mut String, doc: &Value, admin_auth_configured: bool) {
    let _ = writeln!(out, "## Authentication, Security & Error Envelope\n");
    if admin_auth_configured {
        let _ = writeln!(
            out,
            "- Active Instance Posture: Admin Bearer authentication is **REQUIRED** on `/admin/*` and `/events*` (`Authorization: Bearer <token>`, configured via `gateway.admin_token_env`, default `LOCAILITY_ADMIN_TOKEN`)."
        );
    } else {
        let _ = writeln!(
            out,
            "- Active Instance Posture: Loopback bind currently accepts unauthenticated `/admin/*` calls unless `gateway.admin_token_env` (default `LOCAILITY_ADMIN_TOKEN`) is set in the gateway environment. Non-loopback binds always require Bearer auth."
        );
    }
    let _ = writeln!(
        out,
        "- Public / Inference Endpoints: `/health`, `/openapi.json`, `/llms.txt` (`/LLM.txt`), and `/v1/*` inference endpoints do not require the admin bearer token on loopback."
    );
    let _ = writeln!(
        out,
        "- Mutating Request Guards: Every `POST` and `DELETE` call requires `Content-Type: application/json` and is checked against the gateway `Host` allowlist and browser `Origin` CSRF guard."
    );
    let _ = writeln!(
        out,
        "- Error Envelope: All non-2xx JSON errors return `{{\"error\": {{\"message\": \"...\", \"code\": \"...\", \"type\": \"...\"}}}}`.\n"
    );

    let _ = writeln!(
        out,
        "## Slot & Worker Naming, Priority Ordering & UUID Targeting\n"
    );
    let _ = writeln!(
        out,
        "- Descriptive Slot Names: Default hardware layouts generate `local-gpu`, `local-cpu`, `local-hybrid`, `local-nvme` (numbered `local-gpu-1`, `local-gpu-2` when multiple slots share a device), and `worker-gpu` or `worker-<node>-gpu` (`<node>-gpu` if `<node>` already begins with `worker-`)."
    );
    let _ = writeln!(
        out,
        "- Priority Ordering: Snapshots (`/admin/slots`, `/admin/nodes`), UI views, and equal-score routing tie-breakers sort `local` / `local-*` first (group 0), `worker` / `worker-*` second (group 1), and custom names third (group 2); within each group, device tier `gpu < hybrid < cpu < nvme`, then case-insensitive natural numeric sort."
    );
    let _ = writeln!(
        out,
        "- Stable RFC 4122 UUIDs: Host (`gateway.uuid`), remote workers (`nodes.<name>.uuid`), and slots (`slots[].uuid`) carry stable UUIDs while slot names remain globally unique. Every target parameter (`X-LOCAILITY-Slot`, `X-LOCAILITY-Node`, `POST /admin/load`, `POST /admin/unload`, `models.*.pin`) accepts the human name, full 36-char UUID, or an unambiguous 8+ hex prefix.\n"
    );

    let _ = writeln!(out, "## Request & Response `X-LOCAILITY-*` Headers\n");
    let _ = writeln!(out, "### Request Headers\n");
    if let Some(params) = doc["components"]["parameters"].as_object() {
        for (_key, p) in params {
            let name = p["name"].as_str().unwrap_or("");
            let desc = p["description"].as_str().unwrap_or("");
            let typ = format_schema_type(&p["schema"]);
            let _ = writeln!(out, "- `{name}` ({typ}): {desc}");
        }
    }
    let _ = writeln!(out, "\n### Inference Response Headers\n");
    let _ = writeln!(
        out,
        "- `X-LOCAILITY-Model`: Resolved model alias that served the request."
    );
    let _ = writeln!(
        out,
        "- `X-LOCAILITY-Slot`: Human name of the slot that executed the request."
    );
    let _ = writeln!(
        out,
        "- `X-LOCAILITY-Slot-UUID`: Stable 36-char RFC 4122 UUID of the serving slot."
    );
    let _ = writeln!(
        out,
        "- `X-LOCAILITY-Node`: Node name (`local` or worker name) that executed the request."
    );
    let _ = writeln!(
        out,
        "- `X-LOCAILITY-Node-UUID`: Stable 36-char RFC 4122 UUID of the serving node."
    );
    let _ = writeln!(
        out,
        "- `X-LOCAILITY-Queue-Ms`: Milliseconds spent waiting in queue/placement before dispatch.\n"
    );
}

fn write_quickstart_section(out: &mut String, server_url: &str) {
    let _ = writeln!(out, "## Quick-Start Examples (`cURL`)\n");
    let _ = writeln!(
        out,
        "```bash
# 1. Liveness probe and slot UUID inspection
curl -sS \"{server_url}/health\"
curl -sS \"{server_url}/admin/slots\" \\
  -H \"Authorization: Bearer ${{LOCAILITY_ADMIN_TOKEN:-}}\"

# 2. OpenAI Chat Completions with bandit task routing + slot name or UUID targeting
curl -sS \"{server_url}/v1/chat/completions\" \\
  -H \"Content-Type: application/json\" \\
  -H \"X-LOCAILITY-Agent: my-agent\" \\
  -H \"X-LOCAILITY-Slot: local-gpu\" \\
  -d '{{\"model\":\"auto:code\",\"messages\":[{{\"role\":\"user\",\"content\":\"Write a binary search in Rust.\"}}]}}'

# 3. Anthropic Messages v1 and OpenAI Responses v1 protocols
curl -sS \"{server_url}/v1/messages\" \\
  -H \"Content-Type: application/json\" \\
  -d '{{\"model\":\"auto:code\",\"max_tokens\":512,\"messages\":[{{\"role\":\"user\",\"content\":\"Summarize slot fairness.\"}}]}}'

curl -sS \"{server_url}/v1/responses\" \\
  -H \"Content-Type: application/json\" \\
  -d '{{\"model\":\"auto\",\"input\":\"List three local-first routing invariants.\"}}'

# 4. Load or unload a model by slot name or 8+ char UUID prefix
curl -sS -X POST \"{server_url}/admin/load\" \\
  -H \"Content-Type: application/json\" \\
  -H \"Authorization: Bearer ${{LOCAILITY_ADMIN_TOKEN:-}}\" \\
  -d '{{\"model\":\"qwen4\",\"slot\":\"local-gpu\"}}'

curl -sS -X POST \"{server_url}/admin/unload\" \\
  -H \"Content-Type: application/json\" \\
  -H \"Authorization: Bearer ${{LOCAILITY_ADMIN_TOKEN:-}}\" \\
  -d '{{\"cooperative\":true,\"all\":true}}'

# 5. Blocking event wait (zero polling)
curl -sS \"{server_url}/events/wait?types=slot.ready,task.completed&timeout_ms=15000\" \\
  -H \"Authorization: Bearer ${{LOCAILITY_ADMIN_TOKEN:-}}\"
```\n"
    );
}

fn write_operations_by_tag(out: &mut String, doc: &Value) {
    let _ = writeln!(out, "## Complete Endpoint Reference\n");
    let Some(paths) = doc["paths"].as_object() else {
        return;
    };
    let comp_params = doc["components"]["parameters"].as_object();

    let mut tag_list: Vec<(String, String)> = Vec::new();
    if let Some(tags) = doc["tags"].as_array() {
        for t in tags {
            if let Some(name) = t["name"].as_str() {
                let desc = t["description"].as_str().unwrap_or("").to_string();
                tag_list.push((name.to_string(), desc));
            }
        }
    }

    for (tag_name, tag_desc) in &tag_list {
        let mut ops: Vec<(&str, &str, &Value)> = Vec::new();
        for (path, item) in paths {
            for &m in METHODS {
                if let Some(op) = item.get(m) {
                    let matches_tag = op["tags"]
                        .as_array()
                        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(tag_name)));
                    if matches_tag {
                        ops.push((m, path.as_str(), op));
                    }
                }
            }
        }
        if ops.is_empty() {
            continue;
        }

        let _ = writeln!(out, "### Category: {tag_name}\n");
        if !tag_desc.is_empty() {
            let _ = writeln!(out, "{tag_desc}\n");
        }

        for (method, path, op) in ops {
            write_single_operation(out, method, path, op, comp_params);
        }
    }
}

fn write_single_operation(
    out: &mut String,
    method: &str,
    path: &str,
    op: &Value,
    comp_params: Option<&Map<String, Value>>,
) {
    let upper = method.to_ascii_uppercase();
    let summary = op["summary"].as_str().unwrap_or("");
    let desc = op["description"].as_str().unwrap_or("");
    let needs_admin = op["security"].as_array().is_some_and(|arr| !arr.is_empty());
    let auth_label = if needs_admin {
        "Admin Bearer Token (`Authorization: Bearer <token>`)"
    } else {
        "Public / Loopback"
    };

    let _ = writeln!(out, "#### `{upper} {path}`\n");
    if !summary.is_empty() {
        let _ = writeln!(out, "- Summary: {summary}");
    }
    let _ = writeln!(out, "- Auth: {auth_label}");
    if !desc.is_empty() && desc != summary {
        let _ = writeln!(out, "- Details: {desc}");
    }

    if let Some(params) = op["parameters"].as_array() {
        write_operation_params(out, params, comp_params);
    }

    if let Some(req_body) = op.get("requestBody") {
        write_request_body(out, req_body);
    }

    if let Some(resps) = op["responses"].as_object() {
        let mut codes: Vec<String> = Vec::new();
        for (code, r) in resps {
            let rdesc = r["description"].as_str().unwrap_or("");
            codes.push(format!("`{code}` {rdesc}"));
        }
        if !codes.is_empty() {
            let _ = writeln!(out, "- Responses: {}", codes.join("; "));
        }
    }
    let _ = writeln!(out);
}

fn write_operation_params(
    out: &mut String,
    params: &[Value],
    comp_params: Option<&Map<String, Value>>,
) {
    let mut inline_items: Vec<String> = Vec::new();
    let mut ref_headers: Vec<String> = Vec::new();

    for p in params {
        if let Some(r) = p["$ref"].as_str() {
            let key = r.rsplit('/').next().unwrap_or(r);
            if let Some(resolved) = comp_params.and_then(|m| m.get(key)) {
                if let Some(hname) = resolved["name"].as_str() {
                    ref_headers.push(format!("`{hname}`"));
                }
            }
            continue;
        }
        let name = p["name"].as_str().unwrap_or("");
        let loc = p["in"].as_str().unwrap_or("query");
        let req = if p["required"].as_bool().unwrap_or(false) {
            ", required"
        } else {
            ""
        };
        let typ = format_schema_type(&p["schema"]);
        let pdesc = p["description"].as_str().unwrap_or("");
        if pdesc.is_empty() {
            inline_items.push(format!("`{name}` ({loc}, {typ}{req})"));
        } else {
            inline_items.push(format!("`{name}` ({loc}, {typ}{req}): {pdesc}"));
        }
    }

    if !inline_items.is_empty() {
        let _ = writeln!(out, "- Parameters: {}", inline_items.join("; "));
    }
    if !ref_headers.is_empty() {
        let _ = writeln!(out, "- Optional Headers: {}", ref_headers.join(", "));
    }
}

fn write_request_body(out: &mut String, req_body: &Value) {
    let schema = &req_body["content"]["application/json"]["schema"];
    if schema.is_null() {
        return;
    }
    let req_set: Vec<&str> = schema["required"]
        .as_array()
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    if let Some(props) = schema["properties"].as_object() {
        let mut fields: Vec<String> = Vec::new();
        for (fname, fschema) in props {
            let ftype = format_schema_type(fschema);
            let req_tag = if req_set.contains(&fname.as_str()) {
                ", required"
            } else {
                ""
            };
            let fdesc = fschema["description"].as_str().unwrap_or("");
            if fdesc.is_empty() {
                fields.push(format!("`{fname}` ({ftype}{req_tag})"));
            } else {
                fields.push(format!("`{fname}` ({ftype}{req_tag}): {fdesc}"));
            }
        }
        if !fields.is_empty() {
            let _ = writeln!(
                out,
                "- JSON Body (`application/json`): {}",
                fields.join("; ")
            );
            return;
        }
    }
    let _ = writeln!(
        out,
        "- JSON Body (`application/json`): object payload (see `/dashboard/api` or `/openapi.json`)"
    );
}

fn format_schema_type(schema: &Value) -> String {
    if let Some(enums) = schema["enum"].as_array() {
        let vals: Vec<String> = enums
            .iter()
            .filter_map(Value::as_str)
            .map(|s| format!("\"{s}\""))
            .collect();
        if !vals.is_empty() {
            return format!("enum [{}]", vals.join(" | "));
        }
    }
    if let Some(t) = schema["type"].as_str() {
        return t.to_string();
    }
    if let Some(arr) = schema["type"].as_array() {
        let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
        if !parts.is_empty() {
            return parts.join(" | ");
        }
    }
    "any".to_string()
}
