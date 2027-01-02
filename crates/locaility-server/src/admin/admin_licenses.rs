// crates/locaility-server/src/admin/admin_licenses.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Embedded project dual-license notices, active model required attributions
//! (such as Meta Llama "Built with Llama"), installed harness terms, upstream
//! dataset/feed credits (`RyanAlberts/best-of-Agent-Harnesses`), third-party
//! supply-chain summary, and Tuned Chaos LLC disclaimers for `locaility credits`,
//! `locaility version --licenses`, and `GET /admin/licenses`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::admin;
use crate::error::{json_response, unauthorized_response};
use crate::finder::actions::{load_state_config, normalized_models_map};
use crate::finder::hf::is_model_downloaded;
use crate::harness::{detect_all, load_catalog, wire};
use crate::kit;
use crate::licensing::{
    has_consent, intersect_model_licenses, load_consents, read_weight_sidecar, ConsentSubjectKind,
    ModelHarnessHints, ResolvedModelLicense, INFORMATIONAL_DISCLAIMER,
};
use crate::node_staging::resolve_configured_model_file;
use crate::profiles::Catalog;
use crate::state::AppState;
use crate::version;

const CREDITS_USAGE: &str =
    "usage: locaility credits [--json] [--active] [--disclaimer] [--third-party]

Display LocAIlity dual-license terms, active model required attributions (for
example 'Built with Llama'), installed harness licenses, upstream dataset and
intelligence feed attributions, liability disclaimers, and compiled third-party
software notices.

Options:
  --json         Emit structured JSON matching GET /admin/licenses
  --active       Show only currently configured models and installed harnesses
  --disclaimer   Print full DISCLAIMER.md warranty and liability boundaries
  --third-party  Print full THIRD_PARTY_NOTICES.md compiled dependency inventory
  -h, --help     Show this help";

#[derive(Debug, Default, Deserialize)]
pub struct LicensesQuery {
    pub full: Option<bool>,
}

/// Resolve effective `ResolvedModelLicense`, sidecar presence, and `ModelHarnessHints`
/// for one configured model entry in `config.json`.
pub fn resolve_configured_model_licensing(
    catalog: &Catalog,
    name: &str,
    entry: &Value,
) -> (ResolvedModelLicense, bool, Option<ModelHarnessHints>) {
    let source = entry.get("source").and_then(Value::as_str);
    let api_model = entry.get("api_model").and_then(Value::as_str);
    let cfg_lic = entry.get("license_id").and_then(Value::as_str);
    let prof_spec = catalog.lookup(name, api_model, source).map(|(_, s, _)| s);
    let hints = prof_spec.and_then(|s| s.harness_hints.clone());

    if let Some(weight_path) = resolve_configured_model_file(entry) {
        if let Some(sc) = read_weight_sidecar(&weight_path) {
            return (sc.license, true, hints);
        }
    }

    let hint_text = match source {
        Some(s) if !s.trim().is_empty() => format!("{name} {s}"),
        _ => name.to_string(),
    };
    let resolved = intersect_model_licenses(
        &hint_text,
        prof_spec.and_then(|s| s.licensing.as_ref()),
        cfg_lic,
        &[],
        false,
    );
    (resolved, false, hints)
}

pub fn datasets_and_feeds_json() -> Value {
    json!([
        {
            "id": "best-of-agent-harnesses-data",
            "title": "RyanAlberts/best-of-Agent-Harnesses (Dataset & Curation Metadata)",
            "author": "RyanAlberts",
            "source_url": "https://github.com/RyanAlberts/best-of-Agent-Harnesses",
            "license": "CC-BY-SA-4.0",
            "license_url": "https://creativecommons.org/licenses/by-sa/4.0/",
            "boundary": "Opt-in / weekly metadata synced into user-space <state_dir>/harness_intel.json only (unvetted queue isolated; never bundled in binary or rules/harnesses.json; zero ShareAlike propagation into gateway code or Apache-2.0 rules)."
        },
        {
            "id": "best-of-agent-harnesses-skills-mcp",
            "title": "RyanAlberts/best-of-Agent-Harnesses Skills & agent-harnesses MCP",
            "author": "RyanAlberts",
            "source_url": "https://github.com/RyanAlberts/best-of-Agent-Harnesses",
            "license": "MIT",
            "license_url": "https://spdx.org/licenses/MIT.html",
            "boundary": "Optional user-space skills (~/.agents/skills/) and uvx agent-harnesses-mcp installed strictly on explicit user command with LICENSE.txt preserved."
        },
        {
            "id": "locaility-profiles",
            "title": "TunedChaos/locaility-profiles",
            "author": "Tuned Chaos LLC and community contributors",
            "source_url": "https://github.com/TunedChaos/locaility-profiles",
            "license": "CC0-1.0 (data) / MIT (scripts)",
            "license_url": "https://creativecommons.org/publicdomain/zero/1.0/",
            "boundary": "SLSA-attested per-family parameter, licensing, and pricing profiles."
        },
        {
            "id": "locaility-benchmarks",
            "title": "TunedChaos/locaility-benchmarks",
            "author": "Tuned Chaos LLC and community contributors",
            "source_url": "https://github.com/TunedChaos/locaility-benchmarks",
            "license": "CC0-1.0 (data) / MIT (scripts)",
            "license_url": "https://creativecommons.org/publicdomain/zero/1.0/",
            "boundary": "Numbers-only community benchmark runs and median-aggregated leaderboard."
        },
        {
            "id": "llm-value-rankings",
            "title": "yyh-001/llm-value-rankings",
            "author": "yyh-001",
            "source_url": "https://github.com/yyh-001/llm-value-rankings",
            "license": "MIT",
            "license_url": "https://spdx.org/licenses/MIT.html",
            "boundary": "Cold-start coding, reasoning, and intelligence index priors cached in <state_dir>/model_intel.json."
        },
        {
            "id": "openrouter-models-api",
            "title": "OpenRouter Public Models Catalog API",
            "author": "OpenRouter, Inc.",
            "source_url": "https://openrouter.ai/api/v1/models",
            "license": "Public API Metadata",
            "license_url": "https://openrouter.ai/terms",
            "boundary": "Context window, tool capability metadata, and paid cloud ROI baselines (never used as a weight download source)."
        },
        {
            "id": "huggingface-hub-api",
            "title": "Hugging Face Hub Model Metadata API",
            "author": "Hugging Face, Inc.",
            "source_url": "https://huggingface.co",
            "license": "Public Hub Metadata",
            "license_url": "https://huggingface.co/terms-of-service",
            "boundary": "Open-weight GGUF/SafeTensors file sizes, SHA-256 digests, and upstream repo license tags."
        },
        {
            "id": "optional-model-directories",
            "title": "The-Best-Codes/ai-model-directory & ClawLabsAI/free-ai-models",
            "author": "The-Best-Codes, ClawLabsAI",
            "source_url": "https://github.com/The-Best-Codes/ai-model-directory",
            "license": "MIT",
            "license_url": "https://spdx.org/licenses/MIT.html",
            "boundary": "Opt-in secondary model directory metadata feeds."
        }
    ])
}

pub fn build_licenses_report(state_dir: &Path, include_markdown: bool) -> Value {
    let cfg = load_state_config(state_dir);
    let prof_cat = Catalog::load(Some(state_dir));
    let mut active_badges = BTreeSet::new();
    let mut configured_models = Vec::new();

    for (name, entry) in normalized_models_map(&cfg) {
        let (lic, sidecar_present, hints) =
            resolve_configured_model_licensing(&prof_cat, &name, &entry);
        if let Some(ref b) = lic.required_ui_badge {
            if lic.license_id != "unlisted" {
                active_badges.insert(b.clone());
            }
        }
        let repo_key = entry
            .get("source")
            .and_then(Value::as_str)
            .and_then(|s| s.rsplit_once(':').map(|(r, _)| r).or(Some(s)))
            .unwrap_or(name.as_str());
        let consent_ok = !lic.requires_explicit_consent
            || has_consent(
                state_dir,
                ConsentSubjectKind::Model,
                repo_key,
                &lic.license_id,
            )
            || has_consent(state_dir, ConsentSubjectKind::Model, &name, &lic.license_id);
        configured_models.push(json!({
            "name": name,
            "downloaded": is_model_downloaded(&entry),
            "sidecar_present": sidecar_present,
            "consent_recorded": consent_ok,
            "licensing": lic,
            "harness_hints": hints,
        }));
    }

    let gw_base = wire::gateway_base_url(&cfg);
    let detected = detect_all(state_dir);
    let h_cat = load_catalog(state_dir).unwrap_or_default();
    let mut installed_harnesses = Vec::new();
    for e in &h_cat.harnesses {
        let is_inst = detected.iter().any(|d| d.id == e.id && d.installed);
        let is_wired = wire::is_wired(e, &gw_base);
        if !is_inst && !is_wired {
            continue;
        }
        let req_consent = crate::harness::licensing::harness_requires_explicit_consent(e);
        let consent_ok = !req_consent
            || e.licensing.as_ref().is_some_and(|l| {
                has_consent(state_dir, ConsentSubjectKind::Harness, &e.id, &l.spdx_id)
            });
        installed_harnesses.push(json!({
            "id": e.id,
            "name": e.display_name(),
            "tier": e.tier,
            "installed": is_inst,
            "wired": is_wired,
            "licensing": e.licensing,
            "requires_explicit_consent": req_consent,
            "consent_recorded": consent_ok,
        }));
    }

    let mut harness_license_counts: BTreeMap<String, usize> = BTreeMap::new();
    for e in &h_cat.harnesses {
        let spdx = e
            .licensing
            .as_ref()
            .map(|l| l.spdx_id.clone())
            .unwrap_or_else(|| "Unknown".to_string());
        *harness_license_counts.entry(spdx).or_insert(0) += 1;
    }

    let consents: Vec<Value> = load_consents(state_dir)
        .into_iter()
        .map(|c| {
            json!({
                "subject_kind": c.subject_kind,
                "subject_id": c.subject_id,
                "license_id": c.license_id,
                "accepted_at": c.accepted_at,
                "same_entity_cluster": c.same_entity_cluster,
            })
        })
        .collect();

    let mut out = json!({
        "version": version::kit_version(state_dir),
        "project": {
            "name": "LocAIlity",
            "copyright": "Copyright 2026 Tuned Chaos LLC",
            "code_license": "AGPL-3.0-or-later",
            "docs_and_rules_license": "Apache-2.0",
            "commercial_contact": "support@tunedchaos.com",
            "commercial_license_scope": "Covers Tuned Chaos LLC copyright and patent rights in LocAIlity software, rules, and documentation only. Does not grant, sublicense, waive, or indemnify third-party model weight licenses or external user-space coding harness terms.",
            "non_distributor_notice": "LocAIlity is local orchestration software only. Tuned Chaos LLC never hosts, mirrors, bundles, or redistributes third-party model weights, inference runtimes (llama.cpp, ik_llama.cpp, mlx-lm, ollama), or external coding harnesses, skills, or MCP servers.",
            "informational_disclaimer": INFORMATIONAL_DISCLAIMER,
        },
        "active_required_notices": active_badges.into_iter().collect::<Vec<_>>(),
        "configured_models": configured_models,
        "installed_harnesses": installed_harnesses,
        "catalog_harness_count": h_cat.harnesses.len(),
        "catalog_harness_licenses": harness_license_counts,
        "datasets_and_feeds": datasets_and_feeds_json(),
        "supported_external_runtimes": [
            {"name": "llama.cpp", "repo": "https://github.com/ggml-org/llama.cpp", "license": "MIT", "bundled": false},
            {"name": "ik_llama.cpp", "repo": "https://github.com/ikawrakow/ik_llama.cpp", "license": "MIT", "bundled": false},
            {"name": "mlx-lm", "repo": "https://github.com/ml-explore/mlx-lm", "license": "MIT", "bundled": false},
            {"name": "ollama", "repo": "https://github.com/ollama/ollama", "license": "MIT", "bundled": false},
        ],
        "third_party_summary": {
            "permissive_only_verified_by_cargo_deny": true,
            "multi_license_election": "MIT or Apache-2.0 permissive option elected on disjunctive dual/triple-licensed crates",
            "bundled_c_libraries": ["SQLite C amalgamation via rusqlite bundled (Public Domain)"],
            "embedded_dashboard_runtime_packages": [
                "svelte (MIT)",
                "@sveltejs/kit (MIT)",
                "tailwindcss (MIT)",
                "daisyui (MIT)"
            ],
        },
        "recorded_consents": consents,
    });

    if include_markdown {
        out["documents"] = json!({
            "notice": kit::read_kit_text(state_dir, "NOTICE", kit::EMBEDDED_NOTICE),
            "attributions_markdown": kit::read_kit_text(state_dir, "ATTRIBUTIONS.md", kit::EMBEDDED_ATTRIBUTIONS_MD),
            "disclaimer_markdown": kit::read_kit_text(state_dir, "DISCLAIMER.md", kit::EMBEDDED_DISCLAIMER_MD),
            "third_party_notices_markdown": kit::read_kit_text(state_dir, "THIRD_PARTY_NOTICES.md", kit::EMBEDDED_THIRD_PARTY_NOTICES_MD),
        });
    }
    out
}

/// `GET /admin/licenses`
pub async fn get_licenses(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<LicensesQuery>,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let state_dir = state
        .config_path
        .as_deref()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::resources::state_dir);
    let include_md = q.full.unwrap_or(true);
    let report = tokio::task::spawn_blocking(move || build_licenses_report(&state_dir, include_md))
        .await
        .unwrap_or_else(|e| json!({"error": format!("licenses report failed: {e}")}));
    json_response(StatusCode::OK, &report)
}

pub fn cmd_credits(argv: &[String], state_dir: &Path) -> i32 {
    let mut as_json = false;
    let mut active_only = false;
    let mut show_disclaimer = false;
    let mut show_third_party = false;

    for arg in argv {
        match arg.as_str() {
            "--json" => as_json = true,
            "--active" => active_only = true,
            "--disclaimer" => show_disclaimer = true,
            "--third-party" => show_third_party = true,
            "-h" | "--help" | "help" => {
                println!("{CREDITS_USAGE}");
                return 0;
            }
            other => {
                eprintln!("locaility credits: unknown option '{other}'\n{CREDITS_USAGE}");
                return 2;
            }
        }
    }

    let rep = build_licenses_report(state_dir, as_json || show_disclaimer || show_third_party);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
        return 0;
    }
    if show_disclaimer {
        print!(
            "{}",
            kit::read_kit_text(state_dir, "DISCLAIMER.md", kit::EMBEDDED_DISCLAIMER_MD)
        );
        return 0;
    }
    if show_third_party {
        print!(
            "{}",
            kit::read_kit_text(
                state_dir,
                "THIRD_PARTY_NOTICES.md",
                kit::EMBEDDED_THIRD_PARTY_NOTICES_MD
            )
        );
        return 0;
    }

    println!(
        "LocAIlity {} - Copyright 2026 Tuned Chaos LLC",
        rep["version"].as_str().unwrap_or("0.0.0")
    );
    println!(
        "  Code license:       AGPL-3.0-or-later (commercial license: support@tunedchaos.com)"
    );
    println!("  Rules & docs:       Apache-2.0");
    println!(
        "  Boundary:           {}",
        rep["project"]["non_distributor_notice"]
            .as_str()
            .unwrap_or("")
    );

    if let Some(notices) = rep["active_required_notices"].as_array() {
        if !notices.is_empty() {
            let joined: Vec<&str> = notices.iter().filter_map(Value::as_str).collect();
            println!("\nActive Required Model Attributions:");
            for n in joined {
                println!("  * {n}");
            }
        }
    }

    if let Some(models) = rep["configured_models"].as_array() {
        println!("\nConfigured Models ({}):", models.len());
        if models.is_empty() {
            println!("  (none configured)");
        }
        for m in models {
            let name = m["name"].as_str().unwrap_or("-");
            let disp = m["licensing"]["display_name"].as_str().unwrap_or("-");
            let comm = m["licensing"]["commercial_use"].as_str().unwrap_or("-");
            let sc = if m["sidecar_present"].as_bool() == Some(true) {
                " [sidecar]"
            } else {
                ""
            };
            println!("  - {name:<22} {disp} (commercial: {comm}){sc}");
        }
    }

    if let Some(harnesses) = rep["installed_harnesses"].as_array() {
        println!(
            "\nDetected / Wired User-Space Harnesses ({}):",
            harnesses.len()
        );
        if harnesses.is_empty() {
            println!("  (none detected)");
        }
        for h in harnesses {
            let id = h["id"].as_str().unwrap_or("-");
            let spdx = h["licensing"]["spdx_id"].as_str().unwrap_or("-");
            let owner = h["licensing"]["copyright_owner"].as_str().unwrap_or("-");
            println!("  - {id:<22} {spdx} ({owner})");
        }
    }

    if !active_only {
        println!("\nUpstream Datasets, Registries & Intelligence Feeds:");
        if let Some(feeds) = rep["datasets_and_feeds"].as_array() {
            for f in feeds {
                println!(
                    "  - {} [{}] ({})",
                    f["title"].as_str().unwrap_or("-"),
                    f["license"].as_str().unwrap_or("-"),
                    f["source_url"].as_str().unwrap_or("-")
                );
            }
        }
        println!("\nLiability & Third-Party Notice Commands:");
        println!("  locaility credits --disclaimer   full warranty disclaimer and risk allocation");
        println!("  locaility credits --third-party  compiled Rust, SQLite, and frontend notices");
        println!("  locaility credits --json         structured machine-readable report");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn licenses_report_surfaces_built_with_llama_and_ryan_alberts_attribution() {
        let dir =
            std::env::temp_dir().join(format!("locaility-credits-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            json!({
                "models": {
                    "llama3-8b": {"source": "bartowski/Meta-Llama-3.1-8B-Instruct-GGUF:Q4_K_M"},
                    "qwen3-coder": {"source": "Qwen/Qwen3-Coder-30B-A3B-GGUF:Q4_K_M"}
                }
            })
            .to_string(),
        )
        .unwrap();

        let rep = build_licenses_report(&dir, true);
        let notices: Vec<&str> = rep["active_required_notices"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            notices.contains(&"Built with Llama"),
            "expected Built with Llama in active_required_notices, got {notices:?}"
        );
        let feeds_str = rep["datasets_and_feeds"].to_string();
        assert!(feeds_str.contains("RyanAlberts/best-of-Agent-Harnesses"));
        assert!(feeds_str.contains("CC-BY-SA-4.0"));
        assert!(rep["documents"]["disclaimer_markdown"]
            .as_str()
            .unwrap()
            .contains("Tuned Chaos LLC"));
        assert!(rep["documents"]["third_party_notices_markdown"]
            .as_str()
            .unwrap()
            .contains("SQLite"));

        assert_eq!(cmd_credits(&["--active".into()], &dir), 0);
        assert_eq!(cmd_credits(&["--bogus".into()], &dir), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
