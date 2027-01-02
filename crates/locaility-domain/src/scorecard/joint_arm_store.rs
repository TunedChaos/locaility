// crates/locaility-domain/src/scorecard/joint_arm_store.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! SQLite v4 persistence and 4-level Empirical-Bayes hierarchical shrinkage for
//! `joint_arm_scorecards`: empirical `(node_id, hardware_fingerprint, model_id,
//! harness_id, bridge_id, facet, task_tier)` Beta posteriors and EWMA telemetry.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::cache::CachedScorecards;
use super::MIN_POSTERIOR_PARAM;
use crate::clock;
use crate::facets::FacetPath;
use crate::kit;
use crate::selector::Tier;

pub const JOINT_ARM_SCORECARDS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS joint_arm_scorecards (
  node_id              TEXT    NOT NULL,
  hardware_fingerprint TEXT    NOT NULL,
  model_id             TEXT    NOT NULL,
  harness_id           TEXT    NOT NULL,
  bridge_id            TEXT    NOT NULL DEFAULT '',
  facet                TEXT    NOT NULL,
  task_tier            TEXT    NOT NULL CHECK (task_tier IN ('small', 'medium', 'large')),
  alpha                REAL    NOT NULL DEFAULT 2.0,
  beta                 REAL    NOT NULL DEFAULT 2.0,
  ewma_latency_ms      REAL    NOT NULL DEFAULT 0.0,
  ewma_tok_s           REAL    NOT NULL DEFAULT 0.0,
  ewma_wh              REAL    NOT NULL DEFAULT 0.0,
  total_runs           INTEGER NOT NULL DEFAULT 0,
  escalations          INTEGER NOT NULL DEFAULT 0,
  last_used_at         TEXT,
  updated_at           TEXT    NOT NULL,
  PRIMARY KEY (node_id, hardware_fingerprint, model_id, harness_id, bridge_id, facet, task_tier)
);
CREATE INDEX IF NOT EXISTS idx_joint_arm_scorecards_lookup
  ON joint_arm_scorecards (facet, task_tier, model_id, harness_id, bridge_id);
";

const K_ANCESTOR_PSEUDO: f64 = 4.0;
const K_LEAF_PSEUDO: f64 = 4.0;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct JointArmScorecardKey {
    pub node_id: String,
    pub hardware_fingerprint: String,
    pub model_id: String,
    pub harness_id: String,
    pub bridge_id: String,
    pub facet: String,
    pub task_tier: Tier,
}

impl JointArmScorecardKey {
    pub fn new(
        node_id: impl Into<String>,
        hardware_fingerprint: impl Into<String>,
        model_id: impl Into<String>,
        harness_id: impl Into<String>,
        bridge_id: impl Into<String>,
        facet: impl Into<String>,
        task_tier: Tier,
    ) -> Self {
        let raw_node = node_id.into();
        let norm_node = if raw_node.trim().is_empty() {
            "local".to_string()
        } else {
            raw_node.trim().to_string()
        };
        let raw_facet = facet.into();
        let norm_facet = FacetPath::parse(&raw_facet)
            .map(|fp| fp.as_str().to_string())
            .unwrap_or_else(|| "general".to_string());
        Self {
            node_id: norm_node,
            hardware_fingerprint: hardware_fingerprint.into(),
            model_id: model_id.into(),
            harness_id: harness_id.into().trim().to_string(),
            bridge_id: bridge_id.into().trim().to_string(),
            facet: norm_facet,
            task_tier,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JointArmScorecard {
    pub key: JointArmScorecardKey,
    pub alpha: f64,
    pub beta: f64,
    pub ewma_latency_ms: f64,
    pub ewma_tok_s: f64,
    pub ewma_wh: f64,
    pub total_runs: u64,
    pub escalations: u64,
    pub last_used_at: Option<String>,
    pub updated_at: String,
}

pub fn migrate(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(JOINT_ARM_SCORECARDS_SCHEMA)
        .map_err(|e| format!("joint_arm_scorecards migration failed: {e}"))
}

fn row_to_card(row: &rusqlite::Row<'_>) -> rusqlite::Result<JointArmScorecard> {
    let tier_raw: String = row.get(6)?;
    Ok(JointArmScorecard {
        key: JointArmScorecardKey {
            node_id: row.get(0)?,
            hardware_fingerprint: row.get(1)?,
            model_id: row.get(2)?,
            harness_id: row.get(3)?,
            bridge_id: row.get(4)?,
            facet: row.get(5)?,
            task_tier: Tier::parse(&tier_raw).unwrap_or(Tier::Medium),
        },
        alpha: row.get::<_, f64>(7)?.max(MIN_POSTERIOR_PARAM),
        beta: row.get::<_, f64>(8)?.max(MIN_POSTERIOR_PARAM),
        ewma_latency_ms: row.get::<_, f64>(9)?.max(0.0),
        ewma_tok_s: row.get::<_, f64>(10)?.max(0.0),
        ewma_wh: row.get::<_, f64>(11)?.max(0.0),
        total_runs: row.get::<_, i64>(12)?.max(0) as u64,
        escalations: row.get::<_, i64>(13)?.max(0) as u64,
        last_used_at: row.get(14)?,
        updated_at: row.get(15)?,
    })
}

pub(super) fn load_all_joint_arm_scorecards(
    conn: &Connection,
) -> Result<BTreeMap<JointArmScorecardKey, JointArmScorecard>, String> {
    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'joint_arm_scorecards'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_table == 0 {
        return Ok(BTreeMap::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT node_id, hardware_fingerprint, model_id, harness_id, bridge_id, facet, task_tier,
                    alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
                    total_runs, escalations, last_used_at, updated_at
             FROM joint_arm_scorecards",
        )
        .map_err(|e| format!("prepare joint_arm_scorecards failed: {e}"))?;
    let rows = stmt
        .query_map([], row_to_card)
        .map_err(|e| format!("query joint_arm_scorecards failed: {e}"))?;
    let mut out = BTreeMap::new();
    for item in rows {
        let card = item.map_err(|e| format!("decode joint_arm_scorecards failed: {e}"))?;
        out.insert(card.key.clone(), card);
    }
    Ok(out)
}

pub fn get_joint_arm_scorecard(
    conn: &Connection,
    key: &JointArmScorecardKey,
) -> Result<Option<JointArmScorecard>, String> {
    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'joint_arm_scorecards'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_table == 0 {
        return Ok(None);
    }
    conn.query_row(
        "SELECT node_id, hardware_fingerprint, model_id, harness_id, bridge_id, facet, task_tier,
                alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
                total_runs, escalations, last_used_at, updated_at
         FROM joint_arm_scorecards
         WHERE node_id = ?1 AND hardware_fingerprint = ?2 AND model_id = ?3
           AND harness_id = ?4 AND bridge_id = ?5 AND facet = ?6 AND task_tier = ?7",
        params![
            key.node_id,
            key.hardware_fingerprint,
            key.model_id,
            key.harness_id,
            key.bridge_id,
            key.facet,
            key.task_tier.as_str()
        ],
        row_to_card,
    )
    .optional()
    .map_err(|e| format!("get_joint_arm_scorecard failed: {e}"))
}

fn blend_ewma(prev: f64, sample: Option<f64>, w: f64) -> f64 {
    let Some(v) = sample.filter(|x| x.is_finite() && *x >= 0.0) else {
        return prev.max(0.0);
    };
    if prev <= 0.0 || !prev.is_finite() {
        v
    } else {
        let a = w.clamp(0.05, 0.90);
        prev * (1.0 - a) + v * a
    }
}

#[allow(clippy::too_many_arguments)]
fn upsert_single_joint_level(
    conn: &Connection,
    key: &JointArmScorecardKey,
    weight: f64,
    passed: bool,
    escalated: bool,
    latency_ms: Option<f64>,
    tok_s: Option<f64>,
    wh: Option<f64>,
    ewma_alpha: f64,
) -> Result<(), String> {
    let now = clock::utc_now_iso();
    let prev = get_joint_arm_scorecard(conn, key)?;
    let (base_a, base_b, prev_lat, prev_tok, prev_wh, prev_runs, prev_esc) = match prev {
        Some(c) => (
            c.alpha,
            c.beta,
            c.ewma_latency_ms,
            c.ewma_tok_s,
            c.ewma_wh,
            c.total_runs,
            c.escalations,
        ),
        None => (2.0, 2.0, 0.0, 0.0, 0.0, 0, 0),
    };
    let delta_a = if passed && !escalated { weight } else { 0.0 };
    let delta_b = if !passed || escalated { weight } else { 0.0 };
    let alpha = (base_a + delta_a).max(MIN_POSTERIOR_PARAM);
    let beta = (base_b + delta_b).max(MIN_POSTERIOR_PARAM);
    let lat = blend_ewma(prev_lat, latency_ms, ewma_alpha);
    let tok = blend_ewma(prev_tok, tok_s, ewma_alpha);
    let e_wh = blend_ewma(prev_wh, wh, ewma_alpha);
    let runs = prev_runs.saturating_add(1);
    let esc = prev_esc.saturating_add(u64::from(escalated));

    conn.execute(
        "INSERT INTO joint_arm_scorecards
           (node_id, hardware_fingerprint, model_id, harness_id, bridge_id, facet, task_tier,
            alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
            total_runs, escalations, last_used_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT (node_id, hardware_fingerprint, model_id, harness_id, bridge_id, facet, task_tier)
         DO UPDATE SET
           alpha = excluded.alpha,
           beta = excluded.beta,
           ewma_latency_ms = excluded.ewma_latency_ms,
           ewma_tok_s = excluded.ewma_tok_s,
           ewma_wh = excluded.ewma_wh,
           total_runs = excluded.total_runs,
           escalations = excluded.escalations,
           last_used_at = excluded.last_used_at,
           updated_at = excluded.updated_at",
        params![
            key.node_id,
            key.hardware_fingerprint,
            key.model_id,
            key.harness_id,
            key.bridge_id,
            key.facet,
            key.task_tier.as_str(),
            alpha,
            beta,
            lat,
            tok,
            e_wh,
            runs as i64,
            esc as i64,
            now,
            now,
        ],
    )
    .map_err(|e| format!("upsert joint_arm_scorecards failed: {e}"))?;
    Ok(())
}

/// Record an empirical `(node, fp, model, harness, bridge, facet, tier)` outcome
/// across the facet hierarchy (`leaf` weight 1.0 -> `subdomain` weight 0.5 -> `domain` weight 0.25).
#[allow(clippy::too_many_arguments)]
pub fn record_joint_arm_lineage_outcome(
    conn: &Connection,
    node_id: &str,
    hardware_fingerprint: &str,
    model_id: &str,
    harness_id: &str,
    bridge_id: &str,
    facet_opt: Option<&str>,
    task_tier: Tier,
    passed: bool,
    escalated: bool,
    latency_ms: Option<f64>,
    tok_s: Option<f64>,
    wh: Option<f64>,
    ewma_alpha: f64,
) -> Result<(), String> {
    let Some(raw_facet) = facet_opt.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let Some(fp) = crate::facets::resolve_freeform_facet(raw_facet)
        .map(|(p, _)| p)
        .or_else(|| FacetPath::parse(raw_facet))
    else {
        return Ok(());
    };
    if fp.as_str() == "general" || harness_id.trim().is_empty() {
        return Ok(());
    }
    migrate(conn)?;
    for (depth_idx, anc) in fp.ancestors_leaf_to_root().into_iter().enumerate() {
        let weight = match depth_idx {
            0 => 1.0,
            1 => 0.5,
            _ => 0.25,
        };
        let key = JointArmScorecardKey::new(
            node_id,
            hardware_fingerprint,
            model_id,
            harness_id,
            bridge_id,
            anc.as_str(),
            task_tier,
        );
        upsert_single_joint_level(
            conn, &key, weight, passed, escalated, latency_ms, tok_s, wh, ewma_alpha,
        )?;
    }
    Ok(())
}

/// Apply 4-level Empirical-Bayes hierarchical shrinkage over `(alpha_l3, beta_l3)`:
/// Level 3/4 (`marginal harness + facet + base + decayed external`)
/// -> Level 2 (`ancestor (model, harness, bridge, parent_facet)`)
/// -> Level 1 (`exact (model, harness, bridge, leaf_facet)`).
/// Returns unchanged `(alpha_l3, beta_l3)` when no `joint_arm_scorecards` observations exist.
#[allow(clippy::too_many_arguments)]
pub fn fuse_joint_arm_posterior(
    snap: Option<&CachedScorecards>,
    node_id: &str,
    hw_fp: &str,
    model_id: &str,
    harness_id: &str,
    bridge_id: Option<&str>,
    target_facet: Option<&FacetPath>,
    tier: Tier,
    alpha_l3: f64,
    beta_l3: f64,
) -> (f64, f64, Option<f64>, Option<f64>) {
    let (Some(sc), Some(fp)) = (snap, target_facet) else {
        return (alpha_l3, beta_l3, None, None);
    };
    if fp.as_str() == "general" {
        return (alpha_l3, beta_l3, None, None);
    }
    let b_id = bridge_id.unwrap_or("").trim();
    let lineage = fp.ancestors_leaf_to_root();
    let lookup_obs = |f_str: &str| -> (f64, f64, Option<&JointArmScorecard>) {
        let exact = sc.get_joint_arm(&JointArmScorecardKey::new(
            node_id, hw_fp, model_id, harness_id, b_id, f_str, tier,
        ));
        if let Some(c) = exact {
            return ((c.alpha - 2.0).max(0.0), (c.beta - 2.0).max(0.0), Some(c));
        }
        if !b_id.is_empty() {
            if let Some(c_nobridge) = sc.get_joint_arm(&JointArmScorecardKey::new(
                node_id, hw_fp, model_id, harness_id, "", f_str, tier,
            )) {
                return (
                    0.5 * (c_nobridge.alpha - 2.0).max(0.0),
                    0.5 * (c_nobridge.beta - 2.0).max(0.0),
                    Some(c_nobridge),
                );
            }
        }
        (0.0, 0.0, None)
    };

    let (leaf_a, leaf_b, leaf_card) = lookup_obs(fp.as_str());
    let mut anc_a = 0.0f64;
    let mut anc_b = 0.0f64;
    for anc in lineage.iter().skip(1) {
        let (aa, ab, _) = lookup_obs(anc.as_str());
        anc_a += aa;
        anc_b += ab;
    }

    if leaf_a + leaf_b <= 1e-6 && anc_a + anc_b <= 1e-6 {
        return (alpha_l3, beta_l3, None, None);
    }

    let p_l3 = (alpha_l3 / (alpha_l3 + beta_l3).max(MIN_POSTERIOR_PARAM)).clamp(0.05, 0.98);
    let p_l2 = ((anc_a + K_ANCESTOR_PSEUDO * p_l3) / (anc_a + anc_b + K_ANCESTOR_PSEUDO))
        .clamp(0.05, 0.98);
    let alpha_final = (leaf_a + K_LEAF_PSEUDO * p_l2).max(MIN_POSTERIOR_PARAM);
    let beta_final = (leaf_b + K_LEAF_PSEUDO * (1.0 - p_l2)).max(MIN_POSTERIOR_PARAM);
    let ewma_wh = leaf_card.map(|c| c.ewma_wh).filter(|w| *w > 0.0);
    let ewma_lat = leaf_card.map(|c| c.ewma_latency_ms).filter(|l| *l > 0.0);
    (alpha_final, beta_final, ewma_wh, ewma_lat)
}

/// Resolve an incoming `X-LOCAILITY-Agent` value to a canonical `rules/harnesses.json` ID
/// (either directly or via `rules/platforms.json` `"harness_id"`). Returns `None` for
/// `"unknown"`, `"locaility-bench"`, `"locaility-render-critic"`, or unrecognized agents.
pub fn resolve_canonical_harness_id(state_dir: &Path, agent: &str) -> Option<String> {
    let norm = agent.trim().to_ascii_lowercase();
    if norm.is_empty()
        || matches!(
            norm.as_str(),
            "unknown" | "locaility-bench" | "locaility-render-critic" | "dashboard-control"
        )
    {
        return None;
    }
    if let Ok(harnesses) = crate::harness::load_harnesses(state_dir) {
        if let Some(h) = harnesses.iter().find(|h| h.id.eq_ignore_ascii_case(&norm)) {
            return Some(h.id.clone());
        }
    }
    let raw_plat = kit::read_kit_text(
        state_dir,
        "rules/platforms.json",
        kit::EMBEDDED_PLATFORMS_JSON,
    );
    let val: Value = serde_json::from_str(&raw_plat).ok()?;
    let platforms = val.get("platforms")?.as_array()?;
    for p in platforms {
        let pid = p.get("id").and_then(Value::as_str).unwrap_or("");
        if pid.eq_ignore_ascii_case(&norm) {
            if let Some(hid) = p
                .get("harness_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(hid.to_string());
            }
        }
    }
    None
}

fn match_tool_name_to_bridge_and_facet(tool_name: &str) -> Option<(&'static str, &'static str)> {
    let low = tool_name.trim().to_ascii_lowercase();
    if low.starts_with("blender_") || low.contains("execute_blender") {
        Some(("blender-mcp", "spatial-3d/dcc/blender"))
    } else if low.starts_with("maya_") {
        Some(("maya-mcp", "spatial-3d/dcc/maya"))
    } else if low.starts_with("3dsmax_") || low.starts_with("maxscript_") {
        Some(("3dsmax-bridge", "spatial-3d/dcc/3dsmax"))
    } else if low.starts_with("houdini_") {
        Some(("houdini-mcp", "spatial-3d/dcc/houdini"))
    } else if low.starts_with("freecad_") {
        Some(("freecad-mcp", "spatial-3d/cad/parametric"))
    } else if low.starts_with("openscad_") {
        Some(("openscad-cli", "spatial-3d/cad/parametric"))
    } else if low.starts_with("kicad_") {
        Some(("kicad-mcp", "engineering/eda/pcb"))
    } else if low.starts_with("godot_") {
        Some(("godot-mcp", "code/game/gdscript"))
    } else if low.starts_with("unity_") {
        Some(("unity-mcp", "code/game/unity"))
    } else if low.starts_with("unreal_") {
        Some(("unreal-mcp", "code/game/unreal"))
    } else if low.starts_with("ghidra_") {
        Some(("ghidra-mcp", "code/security/reverse-engineering"))
    } else if low.starts_with("qgis_") {
        Some(("qgis-mcp", "research/science/gis-earth"))
    } else if low.starts_with("kwin_") {
        Some(("kwin-mcp", "control/gui/desktop"))
    } else if low.starts_with("playwright_") || low.starts_with("browser_") {
        Some(("playwright-mcp", "control/gui/browser"))
    } else {
        None
    }
}

fn default_facet_for_bridge_id(bridge_id: &str) -> &'static str {
    match bridge_id {
        "blender-mcp" => "spatial-3d/dcc/blender",
        "maya-mcp" => "spatial-3d/dcc/maya",
        "3dsmax-bridge" => "spatial-3d/dcc/3dsmax",
        "houdini-mcp" => "spatial-3d/dcc/houdini",
        "freecad-mcp" | "openscad-cli" => "spatial-3d/cad/parametric",
        "kicad-mcp" => "engineering/eda/pcb",
        "godot-mcp" => "code/game/gdscript",
        "unity-mcp" => "code/game/unity",
        "unreal-mcp" => "code/game/unreal",
        "ghidra-mcp" => "code/security/reverse-engineering",
        "qgis-mcp" => "research/science/gis-earth",
        "kwin-mcp" => "control/gui/desktop",
        "playwright-mcp" => "control/gui/browser",
        _ => "general",
    }
}

/// Detect `(bridge_id, facet)` from an explicit `X-LOCAILITY-Bridge` header or
/// companion-bridge MCP tool definitions/calls inside `body_json`.
pub fn detect_bridge_and_facet_from_payload(
    explicit_bridge_hdr: Option<&str>,
    explicit_tag: Option<&str>,
    body_json: &Value,
) -> Option<(String, String)> {
    let tag_facet = explicit_tag
        .and_then(crate::facets::resolve_freeform_facet)
        .map(|(fp, _)| fp.as_str().to_string())
        .filter(|s| s != "general");

    if let Some(bhdr) = explicit_bridge_hdr
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64)
    {
        let low = bhdr.to_ascii_lowercase();
        let default_f = default_facet_for_bridge_id(&low);
        if default_f != "general" {
            let facet = tag_facet.clone().unwrap_or_else(|| default_f.to_string());
            return Some((low, facet));
        }
    }

    if let Some(tools) = body_json.get("tools").and_then(Value::as_array) {
        for tool in tools {
            let name_opt = tool
                .pointer("/function/name")
                .and_then(Value::as_str)
                .or_else(|| tool.get("name").and_then(Value::as_str));
            if let Some(tname) = name_opt {
                if let Some((bid, bfacet)) = match_tool_name_to_bridge_and_facet(tname) {
                    let facet = tag_facet.clone().unwrap_or_else(|| bfacet.to_string());
                    return Some((bid.to_string(), facet));
                }
            }
        }
    }
    if let Some(msgs) = body_json.get("messages").and_then(Value::as_array) {
        for m in msgs {
            if let Some(tcs) = m.get("tool_calls").and_then(Value::as_array) {
                for tc in tcs {
                    if let Some(tname) = tc.pointer("/function/name").and_then(Value::as_str) {
                        if let Some((bid, bfacet)) = match_tool_name_to_bridge_and_facet(tname) {
                            let facet = tag_facet.clone().unwrap_or_else(|| bfacet.to_string());
                            return Some((bid.to_string(), facet));
                        }
                    }
                }
            }
        }
    }
    None
}

/// Apply retroactive cloud escalation feedback to existing `(node, fp, model, harness, *, facet, tier)`
/// rows in `joint_arm_scorecards` when a local task subsequently escalates to cloud.
#[allow(clippy::too_many_arguments)]
pub fn record_retroactive_joint_escalation(
    conn: &Connection,
    state_dir: &Path,
    node_id: &str,
    hardware_fingerprint: &str,
    model_id: &str,
    raw_agent: Option<&str>,
    effective_tag: Option<&str>,
    tier: Tier,
    is_escalation: bool,
    ewma_alpha: f64,
) -> Result<usize, String> {
    let Some(agent) = raw_agent.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(0);
    };
    let Some(harness_id) = resolve_canonical_harness_id(state_dir, agent) else {
        return Ok(0);
    };
    migrate(conn)?;

    let mut matched_bridges: Vec<(String, String)> = Vec::new();
    if let Some(tag_raw) = effective_tag.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(fp) = crate::facets::resolve_freeform_facet(tag_raw)
            .map(|(p, _)| p)
            .or_else(|| FacetPath::parse(tag_raw))
        {
            if fp.as_str() != "general" {
                let mut stmt = conn
                    .prepare(
                        "SELECT DISTINCT bridge_id FROM joint_arm_scorecards
                         WHERE node_id = ?1 AND hardware_fingerprint = ?2
                           AND model_id = ?3 AND harness_id = ?4 AND facet = ?5",
                    )
                    .map_err(|e| e.to_string())?;
                let bridges: Vec<String> = stmt
                    .query_map(
                        params![
                            node_id,
                            hardware_fingerprint,
                            model_id,
                            harness_id,
                            fp.as_str()
                        ],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string())?
                    .filter_map(Result::ok)
                    .collect();
                for bid in bridges {
                    matched_bridges.push((bid, fp.as_str().to_string()));
                }
            }
        }
    }
    if matched_bridges.is_empty() {
        let mut stmt = conn
            .prepare(
                "SELECT bridge_id, facet FROM joint_arm_scorecards
                 WHERE node_id = ?1 AND hardware_fingerprint = ?2
                   AND model_id = ?3 AND harness_id = ?4
                 ORDER BY updated_at DESC LIMIT 1",
            )
            .map_err(|e| e.to_string())?;
        if let Ok(pair) = stmt.query_row(
            params![node_id, hardware_fingerprint, model_id, harness_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        ) {
            matched_bridges.push(pair);
        }
    }

    let mut updated = 0usize;
    for (bid, facet_str) in matched_bridges {
        record_joint_arm_lineage_outcome(
            conn,
            node_id,
            hardware_fingerprint,
            model_id,
            &harness_id,
            &bid,
            Some(&facet_str),
            tier,
            false,
            is_escalation,
            None,
            None,
            None,
            ewma_alpha,
        )?;
        updated += 1;
    }
    Ok(updated)
}
