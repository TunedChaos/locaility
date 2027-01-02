// crates/locaility-core/src/licensing/sidecar.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Atomic `<weight_file>.license.json` sidecar persistence and RFC 4648 base64
//! header encoding/decoding so required upstream notices (such as Apache-2.0,
//! MIT, Gemma Terms, and Meta Llama "Built with Llama") travel alongside local
//! downloads and LAN-staged worker weights.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::clock;
use crate::kit;

use super::registry::{ResolvedModelLicense, INFORMATIONAL_DISCLAIMER};

/// Hard ceiling (16 KiB) on HTTP header transport of base64 sidecar payloads.
pub const MAX_SIDECAR_HEADER_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeightLicenseSidecar {
    pub schema_version: u32,
    pub model_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight_sha256: Option<String>,
    pub license: ResolvedModelLicense,
    pub recorded_at: String,
    pub informational_disclaimer: String,
}

impl WeightLicenseSidecar {
    pub fn new(
        model_name: &str,
        source_repo: Option<String>,
        pinned_revision: Option<String>,
        weight_sha256: Option<String>,
        license: ResolvedModelLicense,
    ) -> Self {
        Self {
            schema_version: 1,
            model_name: model_name.to_string(),
            source_repo,
            pinned_revision,
            weight_sha256,
            license,
            recorded_at: clock::utc_now_iso(),
            informational_disclaimer: INFORMATIONAL_DISCLAIMER.to_string(),
        }
    }
}

pub fn sidecar_path_for_weight(weight_path: &Path) -> PathBuf {
    let fname = weight_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("model.gguf");
    weight_path.with_file_name(format!("{fname}.license.json"))
}

pub fn write_weight_sidecar(
    weight_path: &Path,
    sidecar: &WeightLicenseSidecar,
) -> Result<PathBuf, String> {
    let dest = sidecar_path_for_weight(weight_path);
    let body = serde_json::to_string_pretty(sidecar)
        .map_err(|e| format!("serialize license sidecar: {e}"))?;
    kit::atomic_write(&dest, format!("{body}\n").as_bytes(), None)?;
    Ok(dest)
}

pub fn read_weight_sidecar(weight_path: &Path) -> Option<WeightLicenseSidecar> {
    let p = sidecar_path_for_weight(weight_path);
    let raw = fs::read_to_string(&p).ok()?;
    serde_json::from_str::<WeightLicenseSidecar>(&raw).ok()
}

/// Locate a cached `.gguf` or `.safetensors` file inside the local Hugging Face Hub
/// snapshot cache (`models--<org>--<repo>/snapshots/<rev>/`) for a config entry
/// whose `source` uses `"org/repo"` or `"org/repo:quant"` notation.
pub fn resolve_hf_cached_weight_file(entry: &serde_json::Value) -> Option<PathBuf> {
    let trimmed = entry
        .get("source")
        .and_then(serde_json::Value::as_str)?
        .trim();
    let (repo_part, quant_opt) = match trimmed.split_once(':') {
        Some((r, q)) => (r.trim(), Some(q.trim().to_ascii_lowercase())),
        None => (trimmed, None),
    };
    if !repo_part.contains('/') || repo_part.contains("..") {
        return None;
    }
    let slug = format!("models--{}", repo_part.replace('/', "--"));
    let snaps_dir = crate::fs_paths::hf_hub_dir().join(slug).join("snapshots");
    let mut snap_dirs: Vec<PathBuf> = Vec::new();
    if let Some(rev) = entry
        .get("pinned_revision")
        .and_then(serde_json::Value::as_str)
    {
        let pinned = snaps_dir.join(rev.trim());
        if pinned.is_dir() {
            snap_dirs.push(pinned);
        }
    }
    if let Ok(rd) = fs::read_dir(&snaps_dir) {
        for d in rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            if !snap_dirs.contains(&d) {
                snap_dirs.push(d);
            }
        }
    }
    if let Some(digests) = entry
        .get("sha256_digests")
        .and_then(serde_json::Value::as_object)
    {
        for rel in digests.keys() {
            for snap in &snap_dirs {
                let cand = snap.join(rel);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    for snap in &snap_dirs {
        if let Ok(rd) = fs::read_dir(snap) {
            let mut files: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|f| {
                    f.is_file()
                        && f.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                            let low = n.to_ascii_lowercase();
                            low.ends_with(".gguf") || low.ends_with(".safetensors")
                        })
                })
                .collect();
            files.sort();
            if let Some(ref q) = quant_opt {
                if let Some(hit) = files.iter().find(|f| {
                    f.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.to_ascii_lowercase().contains(q))
                }) {
                    return Some(hit.clone());
                }
            }
            if let Some(first) = files.into_iter().next() {
                return Some(first);
            }
        }
    }
    None
}

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = (u32::from(data[i]) << 16) | (u32::from(data[i + 1]) << 8) | u32::from(data[i + 2]);
        out.push(B64_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 6) & 63) as usize] as char);
        out.push(B64_ALPHABET[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = data.len() - i;
    if rem == 1 {
        let n = u32::from(data[i]) << 16;
        out.push(B64_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = (u32::from(data[i]) << 16) | (u32::from(data[i + 1]) << 8);
        out.push(B64_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(B64_ALPHABET[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

pub fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    let clean = s.trim();
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return Err("invalid base64 sidecar length".to_string());
    }
    let bytes = clean.as_bytes();
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let mut i = 0;
    while i < bytes.len() {
        let c0 = b64_val(bytes[i]).ok_or("invalid base64 character")?;
        let c1 = b64_val(bytes[i + 1]).ok_or("invalid base64 character")?;
        let pad2 = bytes[i + 2] == b'=';
        let pad3 = bytes[i + 3] == b'=';
        if pad2 && (!pad3 || i + 4 != bytes.len()) {
            return Err("malformed base64 padding".to_string());
        }
        if pad3 && i + 4 != bytes.len() {
            return Err("malformed base64 padding".to_string());
        }
        let c2 = if pad2 {
            0
        } else {
            b64_val(bytes[i + 2]).ok_or("invalid base64 character")?
        };
        let c3 = if pad3 {
            0
        } else {
            b64_val(bytes[i + 3]).ok_or("invalid base64 character")?
        };
        let n =
            (u32::from(c0) << 18) | (u32::from(c1) << 12) | (u32::from(c2) << 6) | u32::from(c3);
        out.push(((n >> 16) & 0xff) as u8);
        if !pad2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if !pad3 {
            out.push((n & 0xff) as u8);
        }
        i += 4;
    }
    Ok(out)
}

#[doc(hidden)]
pub fn encode_raw_b64_for_test(bytes: &[u8]) -> String {
    b64_encode(bytes)
}

pub fn encode_sidecar_header_b64(sidecar: &WeightLicenseSidecar) -> Result<String, String> {
    let json_bytes = serde_json::to_vec(sidecar).map_err(|e| format!("encode sidecar: {e}"))?;
    let encoded = b64_encode(&json_bytes);
    if encoded.len() > MAX_SIDECAR_HEADER_BYTES {
        return Err("encoded license sidecar exceeds 16 KiB header limit".to_string());
    }
    Ok(encoded)
}

pub fn decode_sidecar_header_b64(header_val: &str) -> Result<WeightLicenseSidecar, String> {
    if header_val.len() > MAX_SIDECAR_HEADER_BYTES {
        return Err("license sidecar header exceeds 16 KiB limit".to_string());
    }
    let decoded = b64_decode(header_val)?;
    let parsed: WeightLicenseSidecar = serde_json::from_slice(&decoded)
        .map_err(|e| format!("invalid license sidecar JSON: {e}"))?;
    if parsed.schema_version != 1
        || parsed.model_name.trim().is_empty()
        || parsed.model_name.len() > 128
    {
        return Err("unsupported or empty license sidecar payload".to_string());
    }
    if parsed
        .source_repo
        .as_deref()
        .is_some_and(|s| s.len() > 160 || s.chars().any(char::is_control))
    {
        return Err("invalid source_repo in license sidecar".to_string());
    }
    if parsed
        .weight_sha256
        .as_deref()
        .is_some_and(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("invalid weight_sha256 in license sidecar".to_string());
    }
    if !super::registry::is_valid_resolved_license(&parsed.license) {
        return Err("unrecognized or non-canonical license metadata in sidecar".to_string());
    }
    Ok(parsed)
}
