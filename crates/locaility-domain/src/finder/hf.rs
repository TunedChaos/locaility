// crates/locaility-domain/src/finder/hf.rs
//! Capability matching, Hugging Face API/fixture access, and quant selection.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::config::ModelSpec;
use crate::finder::estimate::{bpw_for, estimate, fit, FitResult, MemEstimate, SlotBudget};
use crate::finder::{
    FindError, HTTP_TIMEOUT, MIN_WEIGHT_BYTES, QUANT_PREF, USER_AGENT, WEIGHT_EXT,
};
use crate::http_client;
use crate::kit;
use crate::runtime;

use std::fmt;

use serde::de::{Deserializer, MapAccess, Visitor};

pub type CatalogCaps = Vec<(String, Value)>;
pub type CatalogPair = (CatalogCaps, BTreeMap<String, Value>);

struct OrderedEntries(Vec<(String, Value)>);

impl<'de> serde::Deserialize<'de> for OrderedEntries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EntriesVisitor;
        impl<'de> Visitor<'de> for EntriesVisitor {
            type Value = OrderedEntries;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object of capabilities")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some((k, v)) = map.next_entry()? {
                    items.push((k, v));
                }
                Ok(OrderedEntries(items))
            }
        }
        deserializer.deserialize_map(EntriesVisitor)
    }
}

#[derive(serde::Deserialize)]
struct CatalogFile {
    #[serde(default)]
    capabilities: Option<OrderedEntries>,
    #[serde(default)]
    recipes: Option<BTreeMap<String, Value>>,
}

pub fn load_catalog(state_dir: &Path) -> Result<CatalogPair, FindError> {
    let raw = kit::read_kit_text(
        state_dir,
        "rules/capabilities.json",
        kit::EMBEDDED_CAPABILITIES_JSON,
    );
    let parsed: CatalogFile = serde_json::from_str(&raw)
        .map_err(|e| FindError::new(format!("bad capabilities.json: {e}"), 2))?;
    Ok((
        parsed.capabilities.map(|c| c.0).unwrap_or_default(),
        parsed.recipes.unwrap_or_default(),
    ))
}

pub fn model_caps(m: &Value) -> BTreeSet<String> {
    let mut caps = BTreeSet::new();
    for key in ["capabilities", "roles"] {
        if let Some(arr) = m.get(key).and_then(Value::as_array) {
            for v in arr.iter().filter_map(Value::as_str) {
                caps.insert(v.to_string());
            }
        }
    }
    if caps.contains("general") {
        for g in ["writing", "reasoning", "triage"] {
            caps.insert(g.to_string());
        }
    }
    caps
}

pub fn tool_installed(t: &Value) -> bool {
    t.get("venv")
        .and_then(Value::as_str)
        .is_some_and(|v| !v.is_empty() && Path::new(v).is_dir())
}

pub fn is_model_downloaded(m: &Value) -> bool {
    let spec: ModelSpec = serde_json::from_value(m.clone()).unwrap_or_default();
    runtime::is_downloaded(&spec)
}

pub fn providers(cap: &str, cfg: &Value) -> Vec<String> {
    let mut out = Vec::new();
    match cfg.get("models") {
        Some(Value::Object(map)) => {
            for (name, m) in map {
                if model_caps(m).contains(cap) && is_model_downloaded(m) {
                    out.push(name.clone());
                }
            }
        }
        Some(Value::Array(arr)) => {
            for m in arr {
                if let Some(name) = m.get("name").and_then(Value::as_str) {
                    if model_caps(m).contains(cap) && is_model_downloaded(m) {
                        out.push(name.to_string());
                    }
                }
            }
        }
        _ => {}
    }
    if let Some(tools) = cfg.get("tools").and_then(Value::as_object) {
        for (name, t) in tools {
            let has = t
                .get("capabilities")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().filter_map(Value::as_str).any(|c| c == cap));
            if has && tool_installed(t) {
                out.push(name.clone());
            }
        }
    }
    out
}

fn contains_word_phrase(needle: &str, haystack: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let nb = needle.as_bytes();
    let hb = haystack.as_bytes();
    if nb.len() > hb.len() {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let pos = start + rel;
        let end = pos + nb.len();
        let left_ok = pos == 0 || !hb[pos - 1].is_ascii_alphanumeric() && hb[pos - 1] != b'_';
        let right_ok = end == hb.len() || !hb[end].is_ascii_alphanumeric() && hb[end] != b'_';
        if left_ok && right_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

pub fn term_matches(term: &str, text: &str) -> bool {
    if term.is_empty() {
        return false;
    }
    term == text || contains_word_phrase(term, text) || contains_word_phrase(text, term)
}

pub fn resolve(words: &[String], caps: &CatalogCaps) -> Result<Vec<String>, FindError> {
    let text = words.join(" ").to_ascii_lowercase().trim().to_string();
    if caps.iter().any(|(k, _)| k == &text) {
        return Ok(vec![text]);
    }
    let mut matched = Vec::new();
    for (name, spec) in caps {
        let mut terms = vec![name.to_ascii_lowercase()];
        if let Some(arr) = spec.get("keywords").and_then(Value::as_array) {
            for kw in arr.iter().filter_map(Value::as_str) {
                terms.push(kw.to_ascii_lowercase());
            }
        }
        if terms.iter().any(|t| term_matches(t, &text)) {
            matched.push(name.clone());
        }
    }
    if term_matches("music", &text) && !matched.iter().any(|m| m == "stem-separation") {
        matched.push("stem-separation".to_string());
    }
    if !matched.is_empty() {
        return Ok(matched);
    }
    let mut by_pipe: Vec<String> = caps
        .iter()
        .filter(|(_, spec)| spec.get("pipeline").and_then(Value::as_str) == Some(text.as_str()))
        .map(|(n, _)| n.clone())
        .collect();
    if !by_pipe.is_empty() {
        by_pipe.sort();
        return Ok(by_pipe);
    }
    let known: Vec<&str> = caps.iter().map(|(k, _)| k.as_str()).collect();
    Err(FindError::new(
        format!(
            "no capability matches '{text}'. Known capabilities: {}",
            known.join(", ")
        ),
        2,
    ))
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn encode_repo_id(mid: &str) -> String {
    let mut out = String::new();
    for b in mid.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn fx_name(s: &str) -> String {
    let mut out = String::new();
    let mut prev_us = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
            prev_us = false;
        } else if !prev_us {
            out.push('_');
            prev_us = true;
        }
    }
    out
}

fn fixture_search(
    fx_dir: &str,
    pipeline: &str,
    sort: &str,
    search: Option<&str>,
) -> Result<Value, FindError> {
    let p_part = if pipeline.is_empty() {
        "none"
    } else {
        pipeline
    };
    let s_part = search.filter(|s| !s.is_empty()).unwrap_or("none");
    let fname = format!(
        "search_{}__{}__{}.json",
        fx_name(p_part),
        fx_name(sort),
        fx_name(s_part)
    );
    let path = Path::new(fx_dir).join(fname);
    let txt = fs::read_to_string(&path)
        .map_err(|_| FindError::new(format!("no HF fixture for search ({})", path.display()), 3))?;
    serde_json::from_str(&txt).map_err(|e| FindError::new(e.to_string(), 3))
}

fn fixture_model(fx_dir: &str, mid: &str) -> Result<Value, FindError> {
    let fname = format!("model_{}.json", fx_name(mid));
    let path = Path::new(fx_dir).join(fname);
    let txt = fs::read_to_string(&path).map_err(|_| {
        FindError::new(
            format!(
                "no HF fixture for model {mid} (looked for {})",
                path.display()
            ),
            3,
        )
    })?;
    serde_json::from_str(&txt).map_err(|e| FindError::new(e.to_string(), 3))
}

pub fn search_models(
    pipeline: &str,
    search: Option<&str>,
    gguf: bool,
    gated: bool,
    sort: &str,
    limit: usize,
) -> Result<Vec<(usize, String)>, FindError> {
    let data = if let Some(fx) = std::env::var("LOCAILITY_HF_FIXTURES")
        .ok()
        .filter(|s| !s.is_empty())
    {
        fixture_search(&fx, pipeline, sort, search)?
    } else {
        let mut params = vec![
            format!("pipeline_tag={}", url_encode_component(pipeline)),
            format!("sort={}", url_encode_component(sort)),
            "direction=-1".to_string(),
            format!("limit={limit}"),
        ];
        for e in [
            "downloads",
            "likes",
            "lastModified",
            "createdAt",
            "tags",
            "library_name",
            "gated",
            "pipeline_tag",
            "safetensors",
            "gguf",
        ] {
            params.push(format!("expand%5B%5D={}", url_encode_component(e)));
        }
        if gguf {
            params.push("filter=gguf".to_string());
        }
        if let Some(q) = search.filter(|s| !s.is_empty()) {
            params.push(format!("search={}", url_encode_component(q)));
        }
        let url = format!("https://huggingface.co/api/models?{}", params.join("&"));
        http_client::get_https_json(&url, USER_AGENT, HTTP_TIMEOUT)
            .map_err(|e| FindError::new(e, 3))?
    };

    let mut out = Vec::new();
    if let Some(rows) = data.as_array() {
        for (i, m) in rows.iter().enumerate() {
            if m.get("private").and_then(Value::as_bool).unwrap_or(false)
                || m.get("disabled").and_then(Value::as_bool).unwrap_or(false)
            {
                continue;
            }
            if m.get("gated").and_then(Value::as_bool).unwrap_or(false) && !gated {
                continue;
            }
            if let Some(id) = m.get("id").and_then(Value::as_str) {
                out.push((i, id.to_string()));
            }
        }
    }
    Ok(out)
}

pub fn fetch_details(mid: &str) -> Result<Value, FindError> {
    if let Some(fx) = std::env::var("LOCAILITY_HF_FIXTURES")
        .ok()
        .filter(|s| !s.is_empty())
    {
        return fixture_model(&fx, mid);
    }
    let url = format!(
        "https://huggingface.co/api/models/{}?blobs=true",
        encode_repo_id(mid)
    );
    http_client::get_https_json(&url, USER_AGENT, HTTP_TIMEOUT).map_err(|e| FindError::new(e, 3))
}

fn is_quant_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub fn find_quant_label(path: &str) -> Option<String> {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let upper = base.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let matched = if upper[i..].starts_with("UD-") {
            let after = &upper[i + 3..];
            if after.starts_with("IQ") || after.starts_with('Q') {
                let d_off = if after.starts_with("IQ") { 2 } else { 1 };
                if after.as_bytes().get(d_off).is_some_and(u8::is_ascii_digit)
                    && after.as_bytes().get(d_off + 1) == Some(&b'_')
                {
                    let mut end = i + 3 + d_off + 2;
                    while end < bytes.len() && is_quant_char(bytes[end]) {
                        end += 1;
                    }
                    Some(upper[i..end].to_string())
                } else {
                    None
                }
            } else {
                None
            }
        } else if upper[i..].starts_with("IQ") || upper[i..].starts_with('Q') {
            let d_off = if upper[i..].starts_with("IQ") { 2 } else { 1 };
            if bytes.get(i + d_off).is_some_and(u8::is_ascii_digit)
                && bytes.get(i + d_off + 1) == Some(&b'_')
            {
                let mut end = i + d_off + 2;
                while end < bytes.len() && is_quant_char(bytes[end]) {
                    end += 1;
                }
                Some(upper[i..end].to_string())
            } else {
                None
            }
        } else {
            ["BF16", "F16", "F32"]
                .iter()
                .find(|&&lit| upper[i..].starts_with(lit))
                .map(|&lit| lit.to_string())
        };
        if let Some(tok) = matched {
            return Some(tok);
        }
        i += 1;
    }
    None
}

fn is_aux(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.contains("mmproj")
        || low.contains("mtp/")
        || low.starts_with("mtp-")
        || low.starts_with("dflash-")
}

pub fn quant_groups(siblings: &[Value]) -> (BTreeMap<String, u64>, bool) {
    let mut groups: BTreeMap<String, u64> = BTreeMap::new();
    let mut has_mmproj = false;
    for s in siblings {
        let name = s.get("rfilename").and_then(Value::as_str).unwrap_or("");
        if !name.ends_with(".gguf") {
            continue;
        }
        if is_aux(name) {
            if name.to_ascii_lowercase().contains("mmproj") {
                has_mmproj = true;
            }
            continue;
        }
        let label = find_quant_label(name).unwrap_or_else(|| "UNKNOWN".to_string());
        let sz = s.get("size").and_then(Value::as_u64).unwrap_or(0);
        *groups.entry(label).or_insert(0) += sz;
    }
    (groups, has_mmproj)
}

pub fn pick_quant(
    groups: &BTreeMap<String, u64>,
    budget_bytes: u64,
) -> Option<(String, u64, bool)> {
    let real: BTreeMap<String, u64> = groups
        .iter()
        .filter(|(k, &v)| k.as_str() != "UNKNOWN" && v >= MIN_WEIGHT_BYTES)
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    let pool = if real.is_empty() { groups } else { &real };
    for &label in QUANT_PREF {
        if let Some(&sz) = pool.get(label) {
            if sz <= budget_bytes {
                return Some((label.to_string(), sz, false));
            }
        }
    }
    if pool.is_empty() {
        return None;
    }
    if let Some((k, &v)) = pool
        .iter()
        .filter(|(_, &v)| v <= budget_bytes)
        .max_by_key(|(_, &v)| v)
    {
        return Some((k.clone(), v, false));
    }
    let (k, &v) = pool.iter().min_by_key(|(_, &v)| v).unwrap();
    Some((k.clone(), v, true))
}

pub fn pick_quant_by_estimate(
    groups: &BTreeMap<String, u64>,
    params: &crate::finder::estimate::ParamsInfo,
    slots: &[SlotBudget],
    kv_factor: f64,
    ram_free_gib: f64,
    context: usize,
) -> Option<(String, u64, bool, MemEstimate, FitResult)> {
    let real: BTreeMap<String, u64> = groups
        .iter()
        .filter(|(k, &v)| k.as_str() != "UNKNOWN" && v >= MIN_WEIGHT_BYTES)
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    let pool = if real.is_empty() { groups } else { &real };

    let mut rows = Vec::new();
    for (label, &sz) in pool {
        let bpw = bpw_for(label);
        let total_b = if bpw.is_some() { params.total_b } else { None };
        let Ok(est) = estimate(
            total_b,
            bpw.unwrap_or(8.0),
            context,
            params.active_b,
            kv_factor,
            Some(sz),
        ) else {
            continue;
        };
        let fr = fit(&est, slots, ram_free_gib);
        rows.push((label.clone(), sz, est, fr));
    }
    if rows.is_empty() {
        return None;
    }
    let pref_rank = |q: &str| QUANT_PREF.iter().position(|&p| p == q).unwrap_or(99);
    let mut in_slot: Vec<_> = rows.iter().filter(|r| r.3.fits == "slot").collect();
    in_slot.sort_by_key(|r| pref_rank(&r.0));
    if let Some(best) = in_slot.iter().find(|r| pref_rank(&r.0) < 99) {
        return Some((
            best.0.clone(),
            best.1,
            false,
            best.2.clone(),
            best.3.clone(),
        ));
    }
    if let Some(best) = in_slot.into_iter().max_by_key(|r| r.1) {
        return Some((
            best.0.clone(),
            best.1,
            false,
            best.2.clone(),
            best.3.clone(),
        ));
    }
    let mut sharded: Vec<_> = rows.iter().filter(|r| r.3.fits == "sharded").collect();
    sharded.sort_by_key(|r| pref_rank(&r.0));
    if let Some(best) = sharded.iter().find(|r| pref_rank(&r.0) < 99) {
        return Some((
            best.0.clone(),
            best.1,
            false,
            best.2.clone(),
            best.3.clone(),
        ));
    }
    if let Some(best) = sharded.into_iter().max_by_key(|r| r.1) {
        return Some((
            best.0.clone(),
            best.1,
            false,
            best.2.clone(),
            best.3.clone(),
        ));
    }
    let mut offload: Vec<_> = rows.iter().filter(|r| r.3.fits == "offload").collect();
    offload.sort_by_key(|r| (pref_rank(&r.0), r.1));
    if let Some(best) = offload.first() {
        return Some((
            best.0.clone(),
            best.1,
            false,
            best.2.clone(),
            best.3.clone(),
        ));
    }
    let smallest = rows.into_iter().min_by_key(|r| r.1).unwrap();
    Some((smallest.0, smallest.1, true, smallest.2, smallest.3))
}

pub fn tool_size(siblings: &[Value]) -> u64 {
    let weights: Vec<&Value> = siblings
        .iter()
        .filter(|s| {
            let r = s
                .get("rfilename")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            WEIGHT_EXT.iter().any(|ext| r.ends_with(ext))
        })
        .collect();
    let st: Vec<&Value> = weights
        .iter()
        .copied()
        .filter(|s| {
            s.get("rfilename")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase()
                .ends_with(".safetensors")
        })
        .collect();
    let chosen = if st.is_empty() { weights } else { st };
    chosen
        .into_iter()
        .map(|s| s.get("size").and_then(Value::as_u64).unwrap_or(0))
        .sum()
}
