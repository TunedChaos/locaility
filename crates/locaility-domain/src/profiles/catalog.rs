// crates/locaility-domain/src/profiles/catalog.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Built-in and file-backed model profile catalog with specificity-ordered
//! lookup: exact name > api_model / repo basename > longest glob prefix > "*".

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

use crate::kit;

use super::ModelProfileSpec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    Exact,
    ApiModel,
    Glob,
    Wildcard,
}

impl MatchKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::ApiModel => "api_model",
            Self::Glob => "glob",
            Self::Wildcard => "wildcard",
        }
    }
}

#[derive(Debug, Deserialize)]
struct CatalogFile {
    #[serde(default)]
    profiles: BTreeMap<String, ModelProfileSpec>,
}

/// Parsed profile catalog ready for pure lookup.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    entries: BTreeMap<String, ModelProfileSpec>,
}

impl Catalog {
    /// Load Layer 0 from `<kit>/rules/model_profiles.json` (falling back to
    /// compiled-in `EMBEDDED_MODEL_PROFILES_JSON`) and overlay Layer 1 from the
    /// verified remote cache `<state_dir>/model_profiles.cache.json` when present.
    pub fn load(state_dir: Option<&Path>) -> Self {
        let raw = match state_dir {
            Some(dir) => kit::read_kit_text(
                dir,
                "rules/model_profiles.json",
                kit::EMBEDDED_MODEL_PROFILES_JSON,
            ),
            None => kit::EMBEDDED_MODEL_PROFILES_JSON.to_string(),
        };
        let builtin = Self::from_json_str(kit::EMBEDDED_MODEL_PROFILES_JSON);
        let mut catalog = Self::from_json_str(&raw);
        for (pat, bspec) in &builtin.entries {
            if let Some(cspec) = catalog.entries.get_mut(pat) {
                if cspec.licensing.is_none() {
                    cspec.licensing = bspec.licensing.clone();
                }
                if cspec.harness_hints.is_none() {
                    cspec.harness_hints = bspec.harness_hints.clone();
                }
            }
        }
        if let Some(dir) = state_dir {
            let remote = super::sync::load_verified_cache(dir);
            for (pat, mut spec) in remote {
                if let Some(base) = catalog
                    .entries
                    .get(&pat)
                    .or_else(|| builtin.entries.get(&pat))
                {
                    if spec.licensing.is_none() {
                        spec.licensing = base.licensing.clone();
                    }
                    if spec.harness_hints.is_none() {
                        spec.harness_hints = base.harness_hints.clone();
                    }
                }
                catalog.entries.insert(pat, spec);
            }
        }
        catalog
    }

    /// Return the matched family name (or pattern) when `(model, api_model, source)`
    /// matches a real non-wildcard profile entry in Layer 0 or Layer 1.
    pub fn has_non_wildcard_family(
        &self,
        model: &str,
        api_model: Option<&str>,
        source: Option<&str>,
    ) -> Option<String> {
        let (pat, spec, kind) = self.lookup(model, api_model, source)?;
        if kind == MatchKind::Wildcard {
            return None;
        }
        Some(spec.family.clone().unwrap_or_else(|| pat.to_string()))
    }

    /// Parse directly from a JSON string. Invalid JSON yields an empty catalog
    /// rather than crashing the gateway.
    pub fn from_json_str(raw: &str) -> Self {
        match serde_json::from_str::<CatalogFile>(raw) {
            Ok(parsed) => Self {
                entries: parsed.profiles,
            },
            Err(_) => Self::default(),
        }
    }

    #[cfg(test)]
    pub fn from_map(entries: BTreeMap<String, ModelProfileSpec>) -> Self {
        Self { entries }
    }

    pub fn entries(&self) -> &BTreeMap<String, ModelProfileSpec> {
        &self.entries
    }

    /// Look up the best-matching entry in `self` for `(model, api_model, source)`.
    pub fn lookup(
        &self,
        model: &str,
        api_model: Option<&str>,
        source: Option<&str>,
    ) -> Option<(&str, &ModelProfileSpec, MatchKind)> {
        lookup_in_map(&self.entries, model, api_model, source)
    }
}

/// Normalize a candidate identifier for case-insensitive matching.
fn norm(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Extract a trailing basename from a HuggingFace repo or file path
/// (e.g. `Qwen/Qwen3.5-35B-A3B-GGUF:Q4_K_M` -> `qwen3.5-35b-a3b-gguf`).
fn source_basename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_quant = trimmed.split(':').next().unwrap_or(trimmed);
    let base = without_quant
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(without_quant)
        .trim_end_matches(".gguf")
        .trim_end_matches(".GGUF");
    (!base.is_empty()).then(|| base.to_ascii_lowercase())
}

/// Match `pattern` (supporting `*` wildcards) against `target` (both lowercase).
pub fn glob_matches(pattern: &str, target: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if !pattern.contains('*') {
        return pattern == target;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let starts_wild = pattern.starts_with('*');
    let ends_wild = pattern.ends_with('*');
    let mut pos = 0usize;
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == 0 && !starts_wild {
            if !target.starts_with(part) {
                return false;
            }
            pos = part.len();
            continue;
        }
        let Some(found) = target[pos..].find(part) else {
            return false;
        };
        pos += found + part.len();
    }
    if !ends_wild {
        if let Some(last) = parts.last().filter(|s| !s.is_empty()) {
            return target.ends_with(last);
        }
    }
    true
}

/// Specificity score for a matching glob pattern: longer literal stem wins.
fn glob_specificity(pattern: &str) -> usize {
    pattern.chars().filter(|&c| c != '*').count()
}

/// Lookup in any `BTreeMap<String, ModelProfileSpec>` using strict precedence:
/// exact model name > exact api_model / source basename > longest glob > "*".
pub fn lookup_in_map<'a>(
    map: &'a BTreeMap<String, ModelProfileSpec>,
    model: &str,
    api_model: Option<&str>,
    source: Option<&str>,
) -> Option<(&'a str, &'a ModelProfileSpec, MatchKind)> {
    if map.is_empty() {
        return None;
    }
    let model_lc = norm(model);
    let api_lc = api_model.map(norm).filter(|s| !s.is_empty());
    let src_lc = source.and_then(source_basename);

    // 1. Exact match on configured model name.
    for (pat, spec) in map {
        if !pat.contains('*') && norm(pat) == model_lc {
            return Some((pat.as_str(), spec, MatchKind::Exact));
        }
    }

    // 2. Exact match on api_model (or stripped provider prefix) or source basename.
    let api_short = api_lc
        .as_deref()
        .and_then(|s| s.rsplit('/').next())
        .map(str::to_string);
    let model_short = model_lc.rsplit('/').next().map(str::to_string);
    for (pat, spec) in map {
        if pat.contains('*') {
            continue;
        }
        let pat_lc = norm(pat);
        if api_lc.as_deref() == Some(pat_lc.as_str())
            || api_short.as_deref() == Some(pat_lc.as_str())
            || model_short.as_deref() == Some(pat_lc.as_str())
            || src_lc.as_deref() == Some(pat_lc.as_str())
        {
            return Some((pat.as_str(), spec, MatchKind::ApiModel));
        }
    }

    // 3. Longest-specificity glob match across model, api_model, and source basename.
    let mut candidates: Vec<String> = vec![model_lc.clone()];
    if let Some(short) = model_short.filter(|s| s != &model_lc) {
        candidates.push(short);
    }
    if let Some(api) = api_lc {
        if !candidates.contains(&api) {
            candidates.push(api);
        }
    }
    if let Some(short) = api_short {
        if !candidates.contains(&short) {
            candidates.push(short);
        }
    }
    if let Some(src) = src_lc {
        if !candidates.contains(&src) {
            candidates.push(src);
        }
    }

    let mut best_glob: Option<(usize, &str, &ModelProfileSpec)> = None;
    let mut wildcard: Option<(&str, &ModelProfileSpec)> = None;

    for (pat, spec) in map {
        let pat_lc = norm(pat);
        if pat_lc == "*" {
            wildcard = Some((pat.as_str(), spec));
            continue;
        }
        if !pat_lc.contains('*') {
            continue;
        }
        if candidates.iter().any(|c| glob_matches(&pat_lc, c)) {
            let score = glob_specificity(&pat_lc);
            let replace = match best_glob {
                None => true,
                Some((best_score, best_pat, _)) => {
                    score > best_score || (score == best_score && pat.as_str() < best_pat)
                }
            };
            if replace {
                best_glob = Some((score, pat.as_str(), spec));
            }
        }
    }

    if let Some((_, pat, spec)) = best_glob {
        return Some((pat, spec, MatchKind::Glob));
    }
    wildcard.map(|(pat, spec)| (pat, spec, MatchKind::Wildcard))
}
