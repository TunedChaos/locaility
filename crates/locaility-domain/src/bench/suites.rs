// crates/locaility-domain/src/bench/suites.rs
//! Suite loading and validation for locaility bench. Suites come from
//! rules/bench_suites.json (embedded, overridable by a checkout file or a
//! --suite path). Roles map to the case lists; every case has a prompt and
//! one verifier.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::bench::verify::Verifier;
use crate::kit;

/// One deterministic bench case: a compact prompt and its pass rule.
#[derive(Debug, Clone, Deserialize)]
pub struct BenchCase {
    pub id: String,
    pub prompt: String,
    pub verifier: Verifier,
    #[serde(default)]
    pub tier: Option<crate::selector::Tier>,
    #[serde(default)]
    pub image_data_url: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub audio_wav_base64: Option<String>,
    #[serde(default)]
    pub image_size: Option<String>,
}

/// The suite file: role name -> case list.
#[derive(Debug, Clone, Deserialize)]
pub struct SuiteFile {
    #[serde(default)]
    pub roles: BTreeMap<String, Vec<BenchCase>>,
}

impl SuiteFile {
    /// Sorted role names, for help text and error messages.
    pub fn role_names(&self) -> Vec<String> {
        self.roles.keys().cloned().collect()
    }

    /// The cases for one role. Unknown or empty roles are errors.
    pub fn cases_for(&self, role: &str) -> Result<&Vec<BenchCase>, String> {
        self.roles
            .get(role)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                format!(
                    "unknown role '{role}' (known roles: {})",
                    self.role_names().join(", ")
                )
            })
    }

    /// Reject an empty file, empty roles, empty ids or prompts, and duplicate
    /// case ids. Runs after parsing so every failure is a plain message.
    pub fn validate(&self) -> Result<(), String> {
        if self.roles.is_empty() {
            return Err("bench suites have no roles".to_string());
        }
        let mut seen_ids: Vec<&str> = Vec::new();
        for (role, cases) in &self.roles {
            if cases.is_empty() {
                return Err(format!("role '{role}' has no cases"));
            }
            for case in cases {
                if case.id.trim().is_empty() {
                    return Err(format!("role '{role}' has a case with an empty id"));
                }
                if case.prompt.trim().is_empty() {
                    return Err(format!("case '{}' has an empty prompt", case.id));
                }
                if seen_ids.contains(&case.id.as_str()) {
                    return Err(format!("duplicate case id '{}'", case.id));
                }
                seen_ids.push(&case.id);
            }
        }
        Ok(())
    }
}

/// Load and validate suites: from `suite_path` when given, else from the
/// checkout's rules/bench_suites.json, else the embedded copy.
pub fn load_suites(state_dir: &Path, suite_path: Option<&Path>) -> Result<SuiteFile, String> {
    let raw = match suite_path {
        Some(p) => fs::read_to_string(p)
            .map_err(|e| format!("cannot read suite file {}: {}", p.display(), e))?,
        None => kit::read_kit_text(
            state_dir,
            "rules/bench_suites.json",
            kit::EMBEDDED_BENCH_SUITES_JSON,
        ),
    };
    let file: SuiteFile =
        serde_json::from_str(&raw).map_err(|e| format!("bad bench suites JSON: {e}"))?;
    file.validate()?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_suites_parse_and_cover_all_roles() {
        let file: SuiteFile =
            serde_json::from_str(kit::EMBEDDED_BENCH_SUITES_JSON).expect("embedded suites parse");
        file.validate().expect("embedded suites valid");
        let roles = file.role_names();
        assert_eq!(
            roles,
            vec![
                "3d-gen",
                "accounting",
                "analytics",
                "audio-speech",
                "audio-stt",
                "audio-tts",
                "cad-eda",
                "code",
                "code-rust",
                "code-typescript",
                "dcc-3d",
                "game-engines",
                "gui-control",
                "image-gen",
                "office-data",
                "openusd-3d",
                "reasoning",
                "research-synthesis",
                "science-gis-quantum",
                "shaders-render",
                "systems-security-re",
                "triage",
                "vector-2d",
                "video-gen",
                "vision-vqa",
                "writing",
            ]
        );
        for role in &roles {
            let cases = file.cases_for(role).unwrap();
            assert!(cases.len() >= 3 && cases.len() <= 8, "role {role} size");
            assert!(
                cases
                    .iter()
                    .any(|c| c.tier == Some(crate::selector::Tier::Small))
                    && cases
                        .iter()
                        .any(|c| c.tier == Some(crate::selector::Tier::Large)),
                "role {role} stratified tiers"
            );
        }
    }

    #[test]
    fn embedded_case_ids_are_unique_across_roles() {
        let file: SuiteFile =
            serde_json::from_str(kit::EMBEDDED_BENCH_SUITES_JSON).expect("embedded suites parse");
        let mut ids: Vec<&str> = Vec::new();
        for cases in file.roles.values() {
            for case in cases {
                assert!(!ids.contains(&case.id.as_str()), "duplicate {}", case.id);
                ids.push(&case.id);
            }
        }
    }

    #[test]
    fn unknown_role_lists_known_roles() {
        let file: SuiteFile =
            serde_json::from_str(kit::EMBEDDED_BENCH_SUITES_JSON).expect("embedded suites parse");
        let err = file.cases_for("nope").unwrap_err();
        assert!(err.contains("unknown role 'nope'"));
        assert!(err.contains("triage"));
    }

    #[test]
    fn load_from_custom_suite_path() {
        let dir = std::env::temp_dir().join("locaility-bench-suites-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("custom.json");
        fs::write(
            &path,
            r#"{"roles": {"triage": [{"id": "t1", "prompt": "p", "verifier": {"type": "exact", "expected": "x"}}]}}"#,
        )
        .unwrap();
        let file = load_suites(&dir, Some(&path)).expect("custom suite loads");
        assert_eq!(file.cases_for("triage").unwrap().len(), 1);
        assert!(file.cases_for("code").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_rejects_bad_json_and_bad_shapes() {
        let dir = std::env::temp_dir().join("locaility-bench-suites-bad-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.json");
        fs::write(&bad, "{not json").unwrap();
        assert!(load_suites(&dir, Some(&bad)).is_err());
        let empty = dir.join("empty.json");
        fs::write(&empty, r#"{"roles": {}}"#).unwrap();
        assert!(load_suites(&dir, Some(&empty)).is_err());
        let noverifier = dir.join("noverifier.json");
        fs::write(
            &noverifier,
            r#"{"roles": {"triage": [{"id": "t1", "prompt": "p"}]}}"#,
        )
        .unwrap();
        assert!(load_suites(&dir, Some(&noverifier)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_rejects_duplicate_ids_and_empty_prompts() {
        let dir = std::env::temp_dir().join("locaility-bench-suites-dup-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dup = dir.join("dup.json");
        fs::write(
            &dup,
            r#"{"roles": {
              "triage": [{"id": "x", "prompt": "a", "verifier": {"type": "exact", "expected": "1"}}],
              "code": [{"id": "x", "prompt": "b", "verifier": {"type": "exact", "expected": "2"}}]
            }}"#,
        )
        .unwrap();
        assert!(load_suites(&dir, Some(&dup))
            .unwrap_err()
            .contains("duplicate"));
        let empty_prompt = dir.join("ep.json");
        fs::write(
            &empty_prompt,
            r#"{"roles": {"triage": [{"id": "x", "prompt": "  ", "verifier": {"type": "exact", "expected": "1"}}]}}"#,
        )
        .unwrap();
        assert!(load_suites(&dir, Some(&empty_prompt)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
