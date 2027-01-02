// crates/locaility-domain/src/profiles/sanitize_licensing.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fail-closed anti-poisoning validation for `licensing` and `harness_hints`
//! blocks on remote `locaility-profiles` bundles and community submissions.
//! Mirrors `checkLicensing` and `checkHarnessHints` in `validate-profiles.mjs`.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::licensing::{
    CommercialUsePosture, ModelHarnessHints, ModelLicensing, RedistributionPosture,
    ALLOWED_LICENSE_IDS,
};

use super::sanitize::{check_allowed_keys, validate_family_slug};

const EVIDENCE_KEYS: &[&str] = &[
    "suite_version",
    "routine_passed",
    "routine_total",
    "hard_passed",
    "hard_total",
    "truncated_at_4k",
    "measured_date",
];

fn parse_u32_range(v: &Value, lo: u32, hi: u32, field: &str) -> Result<u32, String> {
    v.as_u64()
        .and_then(|x| u32::try_from(x).ok())
        .filter(|x| (lo..=hi).contains(x))
        .ok_or_else(|| format!("{field}: integer in {lo}..={hi} required"))
}

pub fn validate_evidence(val: &Value, where_path: &str) -> Result<(), String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{where_path}: expected object"))?;
    check_allowed_keys(obj, EVIDENCE_KEYS, where_path)?;
    let suite = obj
        .get("suite_version")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{where_path}.suite_version: string required"))?;
    validate_family_slug(suite).map_err(|_| format!("{where_path}.suite_version: invalid slug"))?;
    let date = obj
        .get("measured_date")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{where_path}.measured_date: YYYY-MM-DD required"))?;
    let b = date.as_bytes();
    let date_ok = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !date_ok {
        return Err(format!("{where_path}.measured_date: YYYY-MM-DD required"));
    }
    let mut vals = [None; 4];
    for (idx, k) in [
        "routine_passed",
        "routine_total",
        "hard_passed",
        "hard_total",
    ]
    .iter()
    .enumerate()
    {
        if let Some(v) = obj.get(*k) {
            vals[idx] = Some(parse_u32_range(v, 0, 500, &format!("{where_path}.{k}"))?);
        }
    }
    if let (Some(p), Some(t)) = (vals[0], vals[1]) {
        if p > t {
            return Err(format!("{where_path}: routine_passed > routine_total"));
        }
    }
    if let (Some(p), Some(t)) = (vals[2], vals[3]) {
        if p > t {
            return Err(format!("{where_path}: hard_passed > hard_total"));
        }
    }
    if let Some(v) = obj.get("truncated_at_4k") {
        if !v.is_boolean() {
            return Err(format!("{where_path}.truncated_at_4k: boolean required"));
        }
    }
    Ok(())
}

const LICENSING_KEYS: &[&str] = &[
    "license_id",
    "commercial_use",
    "redistribution",
    "attribution_required",
];

const NON_COMMERCIAL_LICENSES: &[&str] = &[
    "cc-by-nc-4.0",
    "cc-by-nc-sa-4.0",
    "mistral-research",
    "rail-nc",
    "msr",
];

const ATTRIBUTION_REQUIRED_LICENSES: &[&str] = &[
    "llama3",
    "llama3.1",
    "llama3.2",
    "llama3.3",
    "llama4",
    "gemma",
    "tongyi-qianwen",
    "deepseek",
    "nvidia-open-model",
    "cc-by-4.0",
    "cc-by-sa-4.0",
    "cc-by-nc-4.0",
    "cc-by-nc-sa-4.0",
];

const NON_PERMISSIVE_REDIST_LICENSES: &[&str] = &[
    "llama3",
    "llama3.1",
    "llama3.2",
    "llama3.3",
    "llama4",
    "gemma",
    "tongyi-qianwen",
    "deepseek",
    "nvidia-open-model",
    "cc-by-nc-4.0",
    "cc-by-nc-sa-4.0",
    "mistral-research",
    "rail-nc",
    "msr",
    "proprietary-api",
    "custom-review",
];

const HARNESS_HINT_KEYS: &[&str] = &[
    "preferred_edit_format",
    "recommended_harnesses",
    "avoid_harnesses",
    "open_source_harnesses_only",
];

pub fn parse_model_licensing(
    val: &Value,
    is_cloud: bool,
    where_path: &str,
) -> Result<ModelLicensing, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{where_path}: expected object"))?;
    check_allowed_keys(obj, LICENSING_KEYS, where_path)?;

    let lid = obj
        .get("license_id")
        .and_then(Value::as_str)
        .filter(|s| ALLOWED_LICENSE_IDS.contains(s))
        .ok_or_else(|| format!("{where_path}.license_id: invalid allowlisted license_id"))?;

    let cu_raw = obj
        .get("commercial_use")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{where_path}.commercial_use: required"))?;
    let commercial_use = CommercialUsePosture::parse(cu_raw)
        .ok_or_else(|| format!("{where_path}.commercial_use: invalid commercial_use"))?;

    let rd_raw = obj
        .get("redistribution")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{where_path}.redistribution: required"))?;
    let redistribution = RedistributionPosture::parse(rd_raw)
        .ok_or_else(|| format!("{where_path}.redistribution: invalid redistribution"))?;

    let attribution_required = obj
        .get("attribution_required")
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{where_path}.attribution_required: boolean required"))?;

    if !is_cloud
        && (lid == "proprietary-api" || commercial_use == CommercialUsePosture::ProprietaryApi)
    {
        return Err(format!(
            "{where_path}: proprietary-api is only valid on cloud profiles"
        ));
    }
    if NON_COMMERCIAL_LICENSES.contains(&lid)
        && commercial_use != CommercialUsePosture::NonCommercial
    {
        return Err(format!(
            "{where_path}.commercial_use: non-commercial license '{lid}' must set commercial_use='non_commercial'"
        ));
    }
    if ATTRIBUTION_REQUIRED_LICENSES.contains(&lid) && !attribution_required {
        return Err(format!(
            "{where_path}.attribution_required: license '{lid}' requires attribution_required=true"
        ));
    }
    if NON_PERMISSIVE_REDIST_LICENSES.contains(&lid)
        && redistribution == RedistributionPosture::Permissive
    {
        return Err(format!(
            "{where_path}.redistribution: license '{lid}' cannot set redistribution='permissive'"
        ));
    }

    Ok(ModelLicensing {
        license_id: lid.to_string(),
        commercial_use,
        redistribution,
        attribution_required,
    })
}

fn parse_harness_slug_list(val: &Value, where_path: &str) -> Result<Vec<String>, String> {
    let arr = val
        .as_array()
        .ok_or_else(|| format!("{where_path}: expected array"))?;
    if arr.is_empty() || arr.len() > 8 {
        return Err(format!("{where_path}: non-empty array (1..=8) required"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("{where_path}: entries must be strings"))?;
        let ok = (2..=32).contains(&s.len())
            && !s.contains("..")
            && (s.as_bytes()[0].is_ascii_lowercase() || s.as_bytes()[0].is_ascii_digit())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
        if !ok {
            return Err(format!("{where_path}: invalid harness slug '{s}'"));
        }
        if !seen.insert(s) {
            return Err(format!("{where_path}: duplicate harness slug '{s}'"));
        }
        out.push(s.to_string());
    }
    Ok(out)
}

pub fn parse_harness_hints(val: &Value, where_path: &str) -> Result<ModelHarnessHints, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{where_path}: expected object"))?;
    check_allowed_keys(obj, HARNESS_HINT_KEYS, where_path)?;

    let mut out = ModelHarnessHints::default();
    if let Some(v) = obj.get("preferred_edit_format") {
        let fmt = v
            .as_str()
            .filter(|s| matches!(*s, "native_tools" | "edit_diff" | "whole_file"))
            .ok_or_else(|| {
                format!(
                    "{where_path}.preferred_edit_format: expected native_tools, edit_diff, or whole_file"
                )
            })?;
        out.preferred_edit_format = Some(fmt.to_string());
    }
    if let Some(v) = obj.get("recommended_harnesses") {
        out.recommended_harnesses =
            parse_harness_slug_list(v, &format!("{where_path}.recommended_harnesses"))?;
    }
    if let Some(v) = obj.get("avoid_harnesses") {
        out.avoid_harnesses = parse_harness_slug_list(v, &format!("{where_path}.avoid_harnesses"))?;
    }
    for h in &out.recommended_harnesses {
        if out.avoid_harnesses.contains(h) {
            return Err(format!(
                "{where_path}: recommended_harnesses and avoid_harnesses overlap on '{h}'"
            ));
        }
    }
    if let Some(v) = obj.get("open_source_harnesses_only") {
        let b = v
            .as_bool()
            .ok_or_else(|| format!("{where_path}.open_source_harnesses_only: boolean required"))?;
        out.open_source_harnesses_only = Some(b);
    }
    Ok(out)
}
