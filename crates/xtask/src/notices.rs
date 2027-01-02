// crates/xtask/src/notices.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic pure-Rust generator and drift checker for `THIRD_PARTY_NOTICES.md`,
//! the `ATTRIBUTIONS.md` cataloged-harnesses table, and catalog licensing fields.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

const ALLOWED_MODEL_LICENSES: &[&str] = &[
    "apache-2.0",
    "mit",
    "bsd-2-clause",
    "bsd-3-clause",
    "cc0-1.0",
    "unlicense",
    "zlib",
    "cc-by-4.0",
    "cc-by-sa-4.0",
    "cc-by-nc-4.0",
    "cc-by-nc-sa-4.0",
    "llama3",
    "llama3.1",
    "llama3.2",
    "llama3.3",
    "llama4",
    "gemma",
    "tongyi-qianwen",
    "deepseek",
    "mistral-research",
    "nvidia-open-model",
    "msr",
    "falcon-tii",
    "rail-m",
    "rail-nc",
    "proprietary-api",
    "custom-review",
];
const ALLOWED_COMMERCIAL: &[&str] = &[
    "allowed",
    "threshold_or_conditions",
    "non_commercial",
    "proprietary_api",
    "custom_review",
];
const ALLOWED_REDIST: &[&str] = &["permissive", "with_notice", "restricted", "prohibited"];
const RUNTIME_FRONTEND_PKGS: &[&str] = &["svelte", "@sveltejs/kit", "tailwindcss", "daisyui"];

const OFFLINE_TEMPLATES: &[(&str, &str)] = &[
    ("MIT", include_str!("../templates/MIT.txt")),
    (
        "BSD-2-Clause",
        include_str!("../templates/BSD-2-Clause.txt"),
    ),
    (
        "BSD-3-Clause",
        include_str!("../templates/BSD-3-Clause.txt"),
    ),
    ("ISC", include_str!("../templates/ISC.txt")),
    ("Zlib", include_str!("../templates/Zlib.txt")),
    ("Unicode-3.0", include_str!("../templates/Unicode-3.0.txt")),
    ("BSL-1.0", include_str!("../templates/BSL-1.0.txt")),
    ("Unlicense", include_str!("../templates/Unlicense.txt")),
];

fn sanitize_cell(raw: &str) -> Result<String, String> {
    let mut buf = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() {
            buf.push(' ');
        } else if matches!(ch, '\u{2013}' | '\u{2014}') {
            buf.push('-');
        } else if matches!(ch, '<' | '>') {
            continue;
        } else if ch == '\\' {
            buf.push_str("\\\\");
        } else if ch == '|' {
            buf.push_str("\\|");
        } else {
            buf.push(ch);
        }
    }
    let collapsed = buf.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = collapsed.to_ascii_lowercase();
    for pref in ["/home/", "/users/"] {
        if let Some(pos) = lower.find(pref) {
            if lower[pos + pref.len()..]
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic())
            {
                return Err(format!("scrub violation in metadata cell: {collapsed}"));
            }
        }
    }
    Ok(if collapsed.is_empty() {
        "-".to_string()
    } else {
        collapsed
    })
}

fn strip_author_emails(authors: Option<&Vec<Value>>) -> Result<String, String> {
    let Some(arr) = authors.filter(|a| !a.is_empty()) else {
        return Ok("-".to_string());
    };
    let mut cleaned = Vec::new();
    for item in arr {
        let s = item.as_str().unwrap_or("");
        let head = s.split('<').next().unwrap_or(s).replace(['<', '>'], "");
        let trimmed = head.trim();
        if !trimmed.is_empty() && cleaned.len() < 3 {
            cleaned.push(trimmed.to_string());
        }
    }
    if cleaned.is_empty() {
        return Ok("-".to_string());
    }
    let suffix = if arr.len() > 3 { " et al." } else { "" };
    sanitize_cell(&format!("{}{suffix}", cleaned.join(", ")))
}

fn validate_catalogs(root: &Path) -> Result<(Vec<String>, Vec<Value>), String> {
    let mut errs = Vec::new();
    let h_raw = fs::read_to_string(root.join("rules/harnesses.json"))
        .map_err(|e| format!("cannot read rules/harnesses.json: {e}"))?;
    let h_val: Value =
        serde_json::from_str(&h_raw).map_err(|e| format!("invalid rules/harnesses.json: {e}"))?;
    let harnesses = h_val
        .get("harnesses")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if harnesses.is_empty() {
        errs.push("rules/harnesses.json: empty harnesses list".to_string());
    }
    for h in &harnesses {
        let id = h.get("id").and_then(Value::as_str).unwrap_or("?");
        let Some(lic) = h.get("licensing").and_then(Value::as_object) else {
            errs.push(format!(
                "rules/harnesses.json ({id}): missing licensing block"
            ));
            continue;
        };
        let spdx = lic
            .get("spdx_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if spdx.is_empty() {
            errs.push(format!(
                "rules/harnesses.json ({id}): licensing.spdx_id required"
            ));
        }
        if lic
            .get("copyright_owner")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .is_empty()
        {
            errs.push(format!(
                "rules/harnesses.json ({id}): licensing.copyright_owner required"
            ));
        }
        if lic.get("redistribution_policy").and_then(Value::as_str) != Some("user_fetched_only") {
            errs.push(format!(
                "rules/harnesses.json ({id}): licensing.redistribution_policy must be \"user_fetched_only\""
            ));
        }
        let cls = h.pointer("/rubric/license_class").and_then(Value::as_str);
        let is_copyleft_or_special =
            cls != Some("open_source") || spdx.starts_with("AGPL") || spdx.starts_with("GPL");
        if is_copyleft_or_special
            && lic
                .get("tos_notice")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .is_empty()
        {
            errs.push(format!(
                "rules/harnesses.json ({id}): non-permissive harness requires licensing.tos_notice"
            ));
        }
    }

    let p_raw = fs::read_to_string(root.join("rules/model_profiles.json"))
        .map_err(|e| format!("cannot read rules/model_profiles.json: {e}"))?;
    let p_val: Value = serde_json::from_str(&p_raw)
        .map_err(|e| format!("invalid rules/model_profiles.json: {e}"))?;
    if let Some(profiles) = p_val.get("profiles").and_then(Value::as_object) {
        for (pat, entry) in profiles {
            let Some(lic) = entry.get("licensing").and_then(Value::as_object) else {
                errs.push(format!(
                    "rules/model_profiles.json ({pat}): missing licensing block"
                ));
                continue;
            };
            let lid = lic.get("license_id").and_then(Value::as_str).unwrap_or("");
            if !ALLOWED_MODEL_LICENSES.contains(&lid) {
                errs.push(format!(
                    "rules/model_profiles.json ({pat}): invalid license_id \"{lid}\""
                ));
            }
            let cu = lic
                .get("commercial_use")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !ALLOWED_COMMERCIAL.contains(&cu) {
                errs.push(format!(
                    "rules/model_profiles.json ({pat}): invalid commercial_use \"{cu}\""
                ));
            }
            let rd = lic
                .get("redistribution")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !ALLOWED_REDIST.contains(&rd) {
                errs.push(format!(
                    "rules/model_profiles.json ({pat}): invalid redistribution \"{rd}\""
                ));
            }
            if !lic
                .get("attribution_required")
                .is_some_and(Value::is_boolean)
            {
                errs.push(format!(
                    "rules/model_profiles.json ({pat}): attribution_required boolean required"
                ));
            }
        }
    }
    Ok((errs, harnesses))
}

fn render_harness_attributions_block(harnesses: &[Value]) -> Result<String, String> {
    let mut lines = vec![
        "<!-- BEGIN HARNESS_ATTRIBUTIONS -->".to_string(),
        "| Harness ID | Name | Tier | Upstream Repository | Publisher / Copyright | License | Boundary |".to_string(),
        "|---|---|---|---|---|---|---|".to_string(),
    ];
    for h in harnesses {
        let id = h.get("id").and_then(Value::as_str).unwrap_or("");
        let name = sanitize_cell(h.get("name").and_then(Value::as_str).unwrap_or(id))?;
        let tier = sanitize_cell(h.get("tier").and_then(Value::as_str).unwrap_or("verified"))?;
        let source_repo = h.get("source_repo").and_then(Value::as_str).unwrap_or("");
        let repo = if !source_repo.is_empty() {
            let sr = sanitize_cell(source_repo)?;
            format!("[{sr}](https://github.com/{sr})")
        } else {
            "-".to_string()
        };
        let owner_raw = h
            .pointer("/licensing/copyright_owner")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(if source_repo.is_empty() {
                "-"
            } else {
                source_repo
            });
        let owner = sanitize_cell(owner_raw)?;
        let spdx = sanitize_cell(
            h.pointer("/licensing/spdx_id")
                .and_then(Value::as_str)
                .unwrap_or("Unknown"),
        )?;
        let has_tos = h
            .pointer("/licensing/tos_notice")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        let boundary = if has_tos {
            "User-fetched subprocess (subject to upstream license/ToS)"
        } else {
            "User-fetched subprocess (not bundled)"
        };
        lines.push(format!(
            "| `{}` | {name} | `{tier}` | {repo} | {owner} | `{spdx}` | {boundary} |",
            sanitize_cell(id)?
        ));
    }
    lines.push("<!-- END HARNESS_ATTRIBUTIONS -->".to_string());
    Ok(lines.join("\n"))
}

struct CrateNotice {
    name: String,
    version: String,
    license: String,
    repository: String,
    authors: String,
}

fn load_cargo_packages(root: &Path) -> Result<Vec<CrateNotice>, String> {
    let manifest = if root.join("Cargo.toml").is_file() {
        root.join("Cargo.toml")
    } else {
        root.join("gateway/Cargo.toml")
    };
    let out = Command::new("cargo")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--manifest-path",
        ])
        .arg(&manifest)
        .output()
        .map_err(|e| format!("failed to run cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let meta: Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("bad cargo metadata: {e}"))?;
    let ws_members: BTreeSet<String> = meta
        .get("workspace_members")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();

    let pkgs = meta
        .get("packages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let pkg_by_id: BTreeMap<String, Value> = pkgs
        .iter()
        .filter_map(|p| {
            p.get("id")
                .and_then(Value::as_str)
                .map(|id| (id.to_string(), p.clone()))
        })
        .collect();

    // Walk dependency closure starting from shipped (non-xtask) workspace members.
    let mut reachable = BTreeSet::new();
    if let Some(nodes) = meta.pointer("/resolve/nodes").and_then(Value::as_array) {
        let adj: BTreeMap<String, Vec<String>> = nodes
            .iter()
            .filter_map(|n| {
                let id = n.get("id").and_then(Value::as_str)?.to_string();
                let deps = n
                    .get("dependencies")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                Some((id, deps))
            })
            .collect();
        let mut stack: Vec<String> = ws_members
            .iter()
            .filter(|id| {
                pkg_by_id
                    .get(*id)
                    .and_then(|p| p.get("name").and_then(Value::as_str))
                    != Some("xtask")
            })
            .cloned()
            .collect();
        while let Some(cur) = stack.pop() {
            if !reachable.insert(cur.clone()) {
                continue;
            }
            if let Some(deps) = adj.get(&cur) {
                for d in deps {
                    if !reachable.contains(d) {
                        stack.push(d.clone());
                    }
                }
            }
        }
    }

    let mut seen: BTreeMap<(String, String), CrateNotice> = BTreeMap::new();
    for p in &pkgs {
        let id = p.get("id").and_then(Value::as_str).unwrap_or("");
        if ws_members.contains(id) || (!reachable.is_empty() && !reachable.contains(id)) {
            continue;
        }
        let name = p
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let version = p
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let key = (name.clone(), version.clone());
        if let std::collections::btree_map::Entry::Vacant(vac) = seen.entry(key) {
            vac.insert(CrateNotice {
                name,
                version,
                license: p
                    .get("license")
                    .and_then(Value::as_str)
                    .unwrap_or("UNKNOWN")
                    .to_string(),
                repository: p
                    .get("repository")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                authors: strip_author_emails(p.get("authors").and_then(Value::as_array))?,
            });
        }
    }
    Ok(seen.into_values().collect())
}

struct JsPkg {
    name: String,
    version: String,
    license: String,
}

fn load_dashboard_packages(root: &Path) -> Result<(Vec<JsPkg>, Vec<JsPkg>), String> {
    let raw = fs::read_to_string(root.join("dashboard/package-lock.json"))
        .map_err(|e| format!("cannot read dashboard/package-lock.json: {e}"))?;
    let lock: Value =
        serde_json::from_str(&raw).map_err(|e| format!("bad dashboard/package-lock.json: {e}"))?;
    let mut runtime = BTreeMap::new();
    let mut tooling = BTreeMap::new();

    if let Some(pkgs) = lock.get("packages").and_then(Value::as_object) {
        for (pkg_path, info) in pkgs {
            if pkg_path.is_empty() {
                continue;
            }
            let name = pkg_path
                .rsplit_once("node_modules/")
                .map_or(pkg_path.as_str(), |(_, n)| n)
                .to_string();
            let version = info
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("-")
                .to_string();
            let license = info
                .get("license")
                .and_then(Value::as_str)
                .unwrap_or("UNKNOWN")
                .to_string();
            let item = JsPkg {
                name: name.clone(),
                version: version.clone(),
                license,
            };
            if RUNTIME_FRONTEND_PKGS.contains(&name.as_str()) {
                runtime.insert((name, version), item);
            } else {
                tooling.insert((name, version), item);
            }
        }
    }
    Ok((
        runtime.into_values().collect(),
        tooling.into_values().collect(),
    ))
}

fn render_third_party_notices(root: &Path) -> Result<String, String> {
    let crates = load_cargo_packages(root)?;
    let (js_runtime, js_tooling) = load_dashboard_packages(root)?;

    let mut lines: Vec<String> = vec![
        "# Third-Party Software Notices".into(),
        String::new(),
        "`SPDX-License-Identifier: Apache-2.0`".into(),
        String::new(),
        "This file lists third-party open-source software libraries compiled or bundled into prebuilt **LocAIlity** binaries (`locaility-gateway` and its embedded static Dashboard frontend). It is generated deterministically by `cargo xtask notices` and verified in CI.".into(),
        String::new(),
        "- For external datasets, intelligence feeds, user-space coding harnesses, inference runtimes, and open-weight model family notices, see [ATTRIBUTIONS.md](ATTRIBUTIONS.md).".into(),
        "- For LocAIlity dual-licensing terms and warranty disclaimers, see [NOTICE](NOTICE), [LICENSE](LICENSE), [LICENSE-APACHE](LICENSE-APACHE), and [DISCLAIMER.md](DISCLAIMER.md).".into(),
        String::new(),
        "## Multi-Licensing Election & Permissive Supply-Chain Policy".into(),
        String::new(),
        "Every third-party dependency compiled into `locaility-gateway` is verified in CI by `cargo-deny check licenses` against a strict permissive-only allowlist (`deny.toml`). Where a dependency offers a disjunctive dual or triple license (for example `MIT OR Apache-2.0`, `Apache-2.0 OR BSL-1.0`, or `MIT OR Apache-2.0 OR LGPL-2.1-or-later`), Tuned Chaos LLC elects the permissive **MIT** or **Apache-2.0** license option.".into(),
        String::new(),
        "## 1. Bundled C Libraries".into(),
        String::new(),
        "| Component | Source | License | Notes |".into(),
        "|---|---|---|---|".into(),
        "| SQLite (amalgamation via `libsqlite3-sys` / `rusqlite` `bundled`) | [https://sqlite.org](https://sqlite.org) | Public Domain ([https://sqlite.org/copyright.html](https://sqlite.org/copyright.html)) | Dedicated to the public domain by D. Richard Hipp and contributors |".into(),
        String::new(),
        format!("## 2. Rust Gateway Dependencies ({} Resolved Crates)", crates.len()),
        String::new(),
        "| Crate | Version | SPDX License Expression | Authors / Maintainers | Upstream Repository |".into(),
        "|---|---|---|---|---|".into(),
    ];

    for c in &crates {
        let repo = if !c.repository.is_empty() {
            let short = c
                .repository
                .trim_start_matches("https://")
                .trim_start_matches("http://");
            format!(
                "[{}]({})",
                sanitize_cell(short)?,
                sanitize_cell(&c.repository)?
            )
        } else {
            "-".to_string()
        };
        lines.push(format!(
            "| `{}` | `{}` | `{}` | {} | {repo} |",
            sanitize_cell(&c.name)?,
            sanitize_cell(&c.version)?,
            sanitize_cell(&c.license)?,
            c.authors
        ));
    }

    lines.extend([
        String::new(),
        format!(
            "## 3. Embedded Dashboard Frontend Runtime Libraries ({} Direct Runtime Packages)",
            js_runtime.len()
        ),
        String::new(),
        "The SvelteKit static bundle embedded at build time includes runtime client code and CSS styles from the following permissive packages:".into(),
        String::new(),
        "| Package | Version | SPDX License | Registry |".into(),
        "|---|---|---|---|".into(),
    ]);
    for p in &js_runtime {
        let sn = sanitize_cell(&p.name)?;
        lines.push(format!(
            "| `{sn}` | `{}` | `{}` | [npmjs.com/package/{sn}](https://www.npmjs.com/package/{sn}) |",
            sanitize_cell(&p.version)?,
            sanitize_cell(&p.license)?
        ));
    }

    lines.extend([
        String::new(),
        format!(
            "## 4. Dashboard Build-Time Toolchain Inventory ({} Lockfile Dev Packages)",
            js_tooling.len()
        ),
        String::new(),
        "The packages below are development-time compiler, minifier, and type-checking tools from `dashboard/package-lock.json` (`devDependencies`). Build-time tools (including `MPL-2.0` CSS minifier binaries such as `lightningcss`) are invoked only during static asset compilation and are not linked into or distributed inside `locaility-gateway` binaries.".into(),
        String::new(),
        "| Package | Version | SPDX License |".into(),
        "|---|---|---|".into(),
    ]);
    for p in &js_tooling {
        lines.push(format!(
            "| `{}` | `{}` | `{}` |",
            sanitize_cell(&p.name)?,
            sanitize_cell(&p.version)?,
            sanitize_cell(&p.license)?
        ));
    }

    lines.extend([
        String::new(),
        "## 5. Offline Permissive License Texts & References".into(),
        String::new(),
        "- **Apache-2.0 / Apache-2.0 WITH LLVM-exception:** Full text is bundled offline in [LICENSE-APACHE](LICENSE-APACHE) ([LLVM-exception](https://spdx.org/licenses/LLVM-exception.html)).".into(),
        "- **0BSD (Zero-Clause BSD, build-time lockfile only):** Public-equivalent permissive grant requiring zero notice reproduction ([https://spdx.org/licenses/0BSD.html](https://spdx.org/licenses/0BSD.html)).".into(),
        String::new(),
    ]);

    for &(label, tpl_body) in OFFLINE_TEMPLATES {
        lines.extend([
            format!("### {label}"),
            String::new(),
            "```text".into(),
            tpl_body.replace("\r\n", "\n").trim().to_string(),
            "```".into(),
            String::new(),
        ]);
    }
    Ok(lines.join("\n"))
}

fn sync_attributions_text(attr_text: &str, harnesses: &[Value]) -> Result<String, String> {
    let start_m = "<!-- BEGIN HARNESS_ATTRIBUTIONS -->";
    let end_m = "<!-- END HARNESS_ATTRIBUTIONS -->";
    let Some(s_idx) = attr_text.find(start_m) else {
        return Err("ATTRIBUTIONS.md is missing BEGIN HARNESS_ATTRIBUTIONS marker".into());
    };
    let Some(e_idx) = attr_text.find(end_m) else {
        return Err("ATTRIBUTIONS.md is missing END HARNESS_ATTRIBUTIONS marker".into());
    };
    if e_idx < s_idx {
        return Err("ATTRIBUTIONS.md HARNESS_ATTRIBUTIONS markers out of order".into());
    }
    let block = render_harness_attributions_block(harnesses)?;
    Ok(format!(
        "{}{block}{}",
        &attr_text[..s_idx],
        &attr_text[e_idx + end_m.len()..]
    ))
}

pub fn run_notices(root: &Path, args: &[String]) -> Result<(), (i32, String)> {
    let mut check_only = false;
    for arg in args {
        match arg.as_str() {
            "--check" => check_only = true,
            "--write" => check_only = false,
            "-h" | "--help" => {
                println!("usage: cargo xtask notices [--check|--write]");
                return Ok(());
            }
            other => {
                return Err((2, format!("notices: unknown option: {other}")));
            }
        }
    }

    let (errs, harnesses) = validate_catalogs(root).map_err(|e| (1, format!("notices: {e}")))?;
    if !errs.is_empty() {
        for e in errs {
            eprintln!("notices: ERROR: {e}");
        }
        return Err((1, String::new()));
    }

    let attr_path = root.join("ATTRIBUTIONS.md");
    let cur_attr = fs::read_to_string(&attr_path)
        .map_err(|e| (1, format!("notices: cannot read ATTRIBUTIONS.md: {e}")))?
        .replace("\r\n", "\n");
    let next_attr =
        sync_attributions_text(&cur_attr, &harnesses).map_err(|e| (1, format!("notices: {e}")))?;

    let tpn_path = root.join("THIRD_PARTY_NOTICES.md");
    let next_tpn = render_third_party_notices(root).map_err(|e| (1, format!("notices: {e}")))?;

    if check_only {
        let mut drift = false;
        if cur_attr != next_attr {
            eprintln!("notices: DRIFT in ATTRIBUTIONS.md harness table (run: cargo xtask notices --write)");
            drift = true;
        }
        let cur_tpn = fs::read_to_string(&tpn_path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        if cur_tpn != next_tpn {
            eprintln!(
                "notices: DRIFT in THIRD_PARTY_NOTICES.md (run: cargo xtask notices --write)"
            );
            drift = true;
        }
        if drift {
            return Err((1, String::new()));
        }
        println!(
            "third-party-notices: ok ({} harnesses, catalog licensing valid, notices in sync)",
            harnesses.len()
        );
        return Ok(());
    }

    fs::write(&attr_path, next_attr)
        .map_err(|e| (1, format!("notices: cannot write ATTRIBUTIONS.md: {e}")))?;
    fs::write(&tpn_path, next_tpn).map_err(|e| {
        (
            1,
            format!("notices: cannot write THIRD_PARTY_NOTICES.md: {e}"),
        )
    })?;
    println!(
        "third-party-notices: wrote THIRD_PARTY_NOTICES.md and updated ATTRIBUTIONS.md ({} harnesses)",
        harnesses.len()
    );
    Ok(())
}
