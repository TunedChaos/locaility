// crates/xtask/src/docs_sync.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust documentation link, punctuation, retired-reference, and
//! `docs/interface-contract.json` parity validator.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::git::{git_scrub_files, is_probably_binary};

const ROOT_LINK_DOCS: &[&str] = &[
    "README.md",
    "INSTALL.md",
    "CONTRIBUTING.md",
    "COMMERCIAL-LICENSE.md",
    "TRADEMARK.md",
    "ATTRIBUTIONS.md",
    "DISCLAIMER.md",
    "THIRD_PARTY_NOTICES.md",
    "STABILITY.md",
    "gateway/README.md",
];

fn collect_md_in_dir(dir: &Path, root: &Path, recursive: bool, out: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() && recursive {
            collect_md_in_dir(&p, root, true, out);
        } else if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("md") {
            if let Ok(rel) = p.strip_prefix(root) {
                out.insert(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

fn extract_markdown_link_targets(markdown: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut in_fence = false;
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut rest = line;
        while let Some(pos) = rest.find("](") {
            let after = &rest[pos + 2..];
            if let Some(close) = after.find(')') {
                targets.push(after[..close].to_string());
                rest = &after[close + 1..];
            } else {
                break;
            }
        }
    }
    targets
}

fn check_markdown_links(root: &Path, rel_doc: &str, fail: &mut bool) {
    let full = root.join(rel_doc);
    let Ok(text) = fs::read_to_string(&full) else {
        return;
    };
    let doc_dir = full.parent().unwrap_or(root);
    for raw in extract_markdown_link_targets(&text) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let first_tok = trimmed.split_whitespace().next().unwrap_or("");
        let target = first_tok.trim_start_matches('<').trim_end_matches('>');
        if target.is_empty()
            || target.starts_with('#')
            || target.starts_with("http://")
            || target.starts_with("https://")
            || target.starts_with("mailto:")
            || target.starts_with("file://")
            || target.contains('<')
            || target.contains('>')
        {
            continue;
        }
        let clean = target
            .split('#')
            .next()
            .unwrap_or("")
            .split('?')
            .next()
            .unwrap_or("");
        if clean.is_empty() {
            continue;
        }
        let resolved: PathBuf = if let Some(stripped) = clean.strip_prefix('/') {
            root.join(stripped)
        } else {
            doc_dir.join(clean)
        };
        if !resolved.exists() {
            eprintln!(
                "check-docs-sync: ERROR: broken relative link in {rel_doc}: {target} (resolved: {})",
                resolved.display()
            );
            *fail = true;
        }
    }
}

fn is_dash_checked_path(rel: &str) -> bool {
    if matches!(
        rel,
        "scripts/scrub-check.sh"
            | "scripts/check-docs-sync.sh"
            | "scripts/gen-third-party-notices.mjs"
            | "crates/xtask/src/repo_hygiene.rs"
            | "crates/xtask/src/docs_sync.rs"
            | "crates/xtask/src/notices.rs"
            | "crates/xtask/src/wiki.rs"
            | "crates/xtask/tests/batch_a.rs"
    ) {
        return false;
    }
    matches!(
        rel,
        "README.md"
            | "INSTALL.md"
            | "CONTRIBUTING.md"
            | "COMMERCIAL-LICENSE.md"
            | "TRADEMARK.md"
            | "ATTRIBUTIONS.md"
            | "DISCLAIMER.md"
            | "THIRD_PARTY_NOTICES.md"
            | "NOTICE"
            | "STABILITY.md"
            | "gateway/README.md"
    ) || [
        "docs/",
        "profiles/",
        "rules/",
        "scripts/",
        "dashboard/src/",
        "dashboard/tests/",
        "dashboard/e2e/",
        "dashboard/scripts/",
        "gateway/src/",
        "gateway/tests/",
        "crates/",
        "tests/",
    ]
    .iter()
    .any(|pref| rel.starts_with(pref))
}

fn contains_word_boundary(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(word) {
        let abs = start + pos;
        let end = abs + word.len();
        let prev_ok =
            abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let next_ok =
            end >= bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
        if prev_ok && next_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

pub fn run_check_docs_sync(root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    if let Some(first) = args.first() {
        if matches!(first.as_str(), "-h" | "--help") {
            println!("usage: cargo xtask check-docs-sync");
            return Ok(());
        }
        return Err((2, format!("check-docs-sync: unexpected argument: {first}")));
    }

    let contract_path = root.join("docs/interface-contract.json");
    let raw_contract = fs::read_to_string(&contract_path).map_err(|_| {
        (
            1,
            "check-docs-sync: missing docs/interface-contract.json".to_string(),
        )
    })?;
    let contract: Value = serde_json::from_str(&raw_contract).map_err(|e| {
        (
            1,
            format!("check-docs-sync: bad docs/interface-contract.json: {e}"),
        )
    })?;

    let mut fail = false;

    // 1. Relative Markdown links.
    let mut link_docs = BTreeSet::new();
    for &doc in ROOT_LINK_DOCS {
        if root.join(doc).is_file() {
            link_docs.insert(doc.to_string());
        }
    }
    collect_md_in_dir(&root.join("profiles"), root, false, &mut link_docs);
    collect_md_in_dir(&root.join("docs"), root, false, &mut link_docs);
    collect_md_in_dir(&root.join("docs/profiles"), root, false, &mut link_docs);
    collect_md_in_dir(&root.join("docs/benchmarks"), root, false, &mut link_docs);

    for doc in &link_docs {
        check_markdown_links(root, doc, &mut fail);
    }

    // 2. Zero em-dashes (U+2014) or en-dashes (U+2013).
    let scrub_files = git_scrub_files(root).map_err(|e| (2, format!("check-docs-sync: {e}")))?;
    let mut dash_hits = Vec::new();
    for rel in &scrub_files {
        if !is_dash_checked_path(rel) {
            continue;
        }
        let full = root.join(rel);
        let Ok(bytes) = fs::read(&full) else {
            continue;
        };
        if bytes.is_empty() || is_probably_binary(&bytes) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            if line.contains('\u{2014}') || line.contains('\u{2013}') {
                dash_hits.push(format!("{rel}:{}:{line}", idx + 1));
            }
        }
    }
    if !dash_hits.is_empty() {
        eprintln!("check-docs-sync: ERROR: em-dash or en-dash found:");
        for h in &dash_hits {
            eprintln!("{h}");
        }
        fail = true;
    }

    // 3. Removed-era blocklist across all Markdown docs.
    let mut md_files = BTreeSet::new();
    for &doc in ROOT_LINK_DOCS {
        if root.join(doc).is_file() {
            md_files.insert(doc.to_string());
        }
    }
    collect_md_in_dir(&root.join("docs"), root, true, &mut md_files);
    collect_md_in_dir(&root.join("profiles"), root, true, &mut md_files);

    for pat in [
        "src/locaility/",
        "python3 -m unittest",
        "never ships compiled",
    ] {
        for rel in &md_files {
            if let Ok(text) = fs::read_to_string(root.join(rel)) {
                for (idx, line) in text.lines().enumerate() {
                    if line.contains(pat) {
                        eprintln!(
                            "check-docs-sync: ERROR: removed-era string '{pat}' found in {rel}:{}: {line}",
                            idx + 1
                        );
                        fail = true;
                    }
                }
            }
        }
    }

    // 4. Exact contract parity against docs/interface-contract.json.
    let mut require_literal = |rel: &str, needle: &str, label: &str| {
        let p = root.join(rel);
        let Ok(text) = fs::read_to_string(&p) else {
            eprintln!("check-docs-sync: ERROR: missing {rel} for {label}");
            fail = true;
            return;
        };
        if !text.contains(needle) {
            eprintln!("check-docs-sync: ERROR: {label} missing '{needle}' in {rel}");
            fail = true;
        }
    };

    if let Some(eps) = contract
        .pointer("/admin_api/endpoints")
        .and_then(Value::as_array)
    {
        for ep in eps
            .iter()
            .filter_map(|e| e.get("path").and_then(Value::as_str))
        {
            require_literal("docs/gateway-spec.md", ep, "admin endpoint");
            require_literal("docs/wiki/CLI-and-MCP-Reference.md", ep, "admin endpoint");
        }
    }

    let has_gw_readme = root.join("gateway/README.md").is_file();
    if let Some(tools) = contract.pointer("/mcp/tools").and_then(Value::as_array) {
        for tool in tools.iter().filter_map(Value::as_str) {
            require_literal("INSTALL.md", tool, "MCP tool");
            if has_gw_readme {
                require_literal("gateway/README.md", tool, "MCP tool");
            }
            require_literal("docs/rules-guide.md", tool, "MCP tool");
            require_literal("docs/wiki/CLI-and-MCP-Reference.md", tool, "MCP tool");
        }
    }

    if let Some(bins) = contract.pointer("/cli/binaries").and_then(Value::as_array) {
        for bin in bins.iter().filter_map(Value::as_str) {
            require_literal("README.md", bin, "CLI binary");
            require_literal("INSTALL.md", bin, "CLI binary");
            require_literal("docs/wiki/CLI-and-MCP-Reference.md", bin, "CLI binary");
        }
    }

    for (ptr, prefix, label) in [
        (
            "/cli/locaility_commands",
            "locaility ",
            "locaility subcommand",
        ),
        ("/cli/llm_use_commands", "llm-use ", "llm-use subcommand"),
        ("/cli/llm_ask_commands", "llm-ask ", "llm-ask subcommand"),
        ("/cli/llm_find_commands", "llm-find ", "llm-find subcommand"),
    ] {
        if let Some(cmds) = contract.pointer(ptr).and_then(Value::as_array) {
            for cmd in cmds.iter().filter_map(Value::as_str) {
                require_literal(
                    "docs/wiki/CLI-and-MCP-Reference.md",
                    &format!("{prefix}{cmd}"),
                    label,
                );
            }
        }
    }

    for (db_name, label) in [
        ("locaility.db", "locaility.db table"),
        ("queue.db", "queue.db table"),
    ] {
        if let Some(tbls) = contract
            .pointer(&format!("/databases/{db_name}/tables"))
            .and_then(Value::as_object)
        {
            for tbl in tbls.keys() {
                require_literal("docs/gateway-spec.md", tbl, label);
            }
        }
    }

    for phantom in [
        "queued_prompts",
        "queue_schema_version",
        "queue_schema_migrations",
        "model_capabilities",
        "energy_config",
    ] {
        for doc in [
            "docs/gateway-spec.md",
            "docs/wiki/Troubleshooting-and-FAQ.md",
        ] {
            if let Ok(text) = fs::read_to_string(root.join(doc)) {
                if contains_word_boundary(&text, phantom) {
                    eprintln!(
                        "check-docs-sync: ERROR: phantom SQLite table '{phantom}' found in {doc}"
                    );
                    fail = true;
                }
            }
        }
    }

    if fail {
        return Err((1, "check-docs-sync: FAILED".to_string()));
    }
    println!(
        "docs-sync: ok ({} link-checked docs, {} markdown docs, contract parity clean)",
        link_docs.len(),
        md_files.len()
    );
    Ok(())
}
