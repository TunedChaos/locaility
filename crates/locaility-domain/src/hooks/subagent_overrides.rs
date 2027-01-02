// crates/locaility-domain/src/hooks/subagent_overrides.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Per-subagent granular policy, placement, tier, and token-budget overrides
//! (`hooks.subagent_overrides` and `preferences.subagent_overrides` in `config.json`).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::setup::enforce::{HooksPolicyConfig, SubagentPolicy};

use super::subagent::is_allowlisted_subagent;

/// Optional per-subagent rule, placement, and budget overrides keyed by lowercase
/// subagent name (for example `"self"`, `"locaility-worker"`, `"browser"`, or `"*"`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubagentOverride {
    /// Explicit host-UI allowlist override (`true` exempts like `allowlist_subagents`;
    /// `false` removes a default-allowlisted subagent from exemption).
    pub allow: Option<bool>,
    /// Per-subagent `SubagentPolicy` override (`deny-incapable`, `rewrite`, `strict-ask`, `off`).
    pub policy: Option<SubagentPolicy>,
    /// Pinned local model alias for this subagent's injected placement directive.
    pub model: Option<String>,
    /// Pinned worker/host node name for this subagent's injected placement directive.
    pub node: Option<String>,
    /// Pinned slot name for this subagent's injected placement directive.
    pub slot: Option<String>,
    /// Optional routing tier hint (`small`, `medium`, or `large`).
    pub tier: Option<String>,
    /// Optional completion token ceiling (`max_tokens` / `llm-ask -t`).
    pub max_tokens: Option<u32>,
}

fn clean_opt_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_tier(v: Option<&Value>) -> Option<String> {
    let raw = v.and_then(Value::as_str)?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "small" | "medium" | "large" => Some(raw),
        _ => None,
    }
}

fn is_allow_keyword(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "allow" | "allowlist" | "allowlisted" | "exempt"
    )
}

pub fn parse_one_subagent_override(val: &Value) -> Option<SubagentOverride> {
    if let Some(s) = val.as_str() {
        if is_allow_keyword(s) {
            return Some(SubagentOverride {
                allow: Some(true),
                ..Default::default()
            });
        }
        let pol = SubagentPolicy::parse(s)?;
        return Some(SubagentOverride {
            policy: Some(pol),
            ..Default::default()
        });
    }
    let obj = val.as_object()?;
    let mut allow = obj.get("allow").and_then(Value::as_bool);
    let mut policy = None;
    if let Some(pol_raw) = obj.get("policy").and_then(Value::as_str) {
        if is_allow_keyword(pol_raw) {
            if allow.is_none() {
                allow = Some(true);
            }
        } else {
            policy = SubagentPolicy::parse(pol_raw);
        }
    }
    let model = clean_opt_str(obj.get("model"));
    let node = clean_opt_str(obj.get("node"));
    let slot = clean_opt_str(obj.get("slot"));
    let tier = parse_tier(obj.get("tier"));
    let max_tokens = obj
        .get("max_tokens")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0 && n <= u32::MAX as u64)
        .map(|n| n as u32);

    let ov = SubagentOverride {
        allow,
        policy,
        model,
        node,
        slot,
        tier,
        max_tokens,
    };
    if ov == SubagentOverride::default() {
        None
    } else {
        Some(ov)
    }
}

fn merge_override(dst: &mut SubagentOverride, src: SubagentOverride) {
    if src.allow.is_some() {
        dst.allow = src.allow;
    }
    if src.policy.is_some() {
        dst.policy = src.policy;
    }
    if src.model.is_some() {
        dst.model = src.model;
    }
    if src.node.is_some() {
        dst.node = src.node;
    }
    if src.slot.is_some() {
        dst.slot = src.slot;
    }
    if src.tier.is_some() {
        dst.tier = src.tier;
    }
    if src.max_tokens.is_some() {
        dst.max_tokens = src.max_tokens;
    }
}

/// Parse per-subagent overrides from `/preferences/subagent_overrides` and
/// `/hooks/subagent_overrides` (with `/hooks/subagent_overrides` taking precedence).
pub fn parse_subagent_overrides(raw_cfg: &Value) -> BTreeMap<String, SubagentOverride> {
    let mut out = BTreeMap::new();
    for ptr in [
        "/preferences/subagent_overrides",
        "/hooks/subagent_overrides",
    ] {
        let Some(map) = raw_cfg.pointer(ptr).and_then(Value::as_object) else {
            continue;
        };
        for (k, v) in map {
            let key = k.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            if let Some(parsed) = parse_one_subagent_override(v) {
                out.entry(key)
                    .and_modify(|existing| merge_override(existing, parsed.clone()))
                    .or_insert(parsed);
            }
        }
    }
    out
}

/// Resolve an override by merging any `"*"` wildcard defaults underneath an exact
/// lowercase subagent-name entry.
pub fn lookup_subagent_override(
    map: &BTreeMap<String, SubagentOverride>,
    target: &str,
) -> Option<SubagentOverride> {
    if map.is_empty() {
        return None;
    }
    let key = target.trim().to_ascii_lowercase();
    let wildcard = map.get("*").cloned();
    let exact = if !key.is_empty() && key != "*" {
        map.get(&key).cloned()
    } else {
        None
    };
    match (wildcard, exact) {
        (Some(mut base), Some(top)) => {
            merge_override(&mut base, top);
            Some(base)
        }
        (None, Some(top)) => Some(top),
        (Some(base), None) => Some(base),
        (None, None) => None,
    }
}

/// Compute effective `(SubagentPolicy, is_allowlisted, Option<SubagentOverride>)` for `target`.
pub fn resolve_subagent_target(
    policy: &HooksPolicyConfig,
    target: &str,
) -> (SubagentPolicy, bool, Option<SubagentOverride>) {
    let ov = lookup_subagent_override(&policy.subagent_overrides, target);
    let eff_policy = ov
        .as_ref()
        .and_then(|o| o.policy)
        .unwrap_or(policy.subagent_policy);
    let base_allow = is_allowlisted_subagent(target, &policy.allowlist_subagents);
    let eff_allow = ov.as_ref().and_then(|o| o.allow).unwrap_or(base_allow);
    (eff_policy, eff_allow, ov)
}
