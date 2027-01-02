// crates/locaility-cli/src/tui/render.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Width-bounded terminal frame renderer for `locaility tui` across
//! `Slots & Queue`, `Models & ROI`, and `Harnesses & Secrets` tabs.

use serde_json::Value;

use super::{TuiData, TuiState, TuiTab};

fn clip_line(raw: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let count = raw.chars().count();
    if count <= max_cols {
        return raw.to_string();
    }
    if max_cols <= 3 {
        return raw.chars().take(max_cols).collect();
    }
    let mut s: String = raw.chars().take(max_cols - 3).collect();
    s.push_str("...");
    s
}

fn push_clipped(out: &mut String, line: &str, max_cols: usize) {
    out.push_str(&clip_line(line, max_cols));
    out.push('\n');
}

pub fn render_frame(state: &TuiState, data: &TuiData, max_cols: usize) -> String {
    let cols = max_cols.max(40);
    let mut out = String::new();

    let gw_badge = match data.top.health.as_ref() {
        Some(h) => {
            let ver = h.get("version").and_then(Value::as_str).unwrap_or("?");
            let q = h.get("queued").and_then(Value::as_i64).unwrap_or(0);
            format!("UP v{ver} (queued: {q})")
        }
        None => "DOWN (local config view)".to_string(),
    };
    push_clipped(
        &mut out,
        &format!("LocAIlity TUI | Gateway: {gw_badge}"),
        cols,
    );

    let t1 = if state.tab == TuiTab::Slots {
        "*[1:Slots & Queue]"
    } else {
        " [1:Slots & Queue]"
    };
    let t2 = if state.tab == TuiTab::Models {
        "*[2:Models & ROI]"
    } else {
        " [2:Models & ROI]"
    };
    let t3 = if state.tab == TuiTab::Harnesses {
        "*[3:Harnesses & Secrets]"
    } else {
        " [3:Harnesses & Secrets]"
    };
    push_clipped(&mut out, &format!("{t1} {t2} {t3}"), cols);
    push_clipped(&mut out, &"-".repeat(cols.min(78)), cols);

    match state.tab {
        TuiTab::Slots => render_slots_tab(&mut out, state, data, cols),
        TuiTab::Models => render_models_tab(&mut out, state, data, cols),
        TuiTab::Harnesses => render_harnesses_tab(&mut out, state, data, cols),
    }

    push_clipped(&mut out, &"-".repeat(cols.min(78)), cols);
    if let Some(ref msg) = state.status_msg {
        push_clipped(&mut out, &format!("Status: {msg}"), cols);
    }
    push_clipped(
        &mut out,
        "Keys: [1-3/Tab] tab  [j/k] move  [x] abort  [a] Auto  [h] harvest  [w] wire  [i] install  [d] down  [q] quit",
        cols,
    );
    out
}

fn render_slots_tab(out: &mut String, state: &TuiState, data: &TuiData, cols: usize) {
    push_clipped(out, "ACTIVE SLOTS", cols);
    if let Some(arr) = data
        .top
        .slots
        .as_ref()
        .and_then(|v| v.get("slots"))
        .and_then(Value::as_array)
    {
        if arr.is_empty() {
            push_clipped(out, "  (no slots configured)", cols);
        } else {
            for (idx, s) in arr.iter().enumerate() {
                let mark = if idx == state.cursor { ">" } else { " " };
                let name = s.get("name").and_then(Value::as_str).unwrap_or("?");
                let short_id = s
                    .get("uuid")
                    .and_then(Value::as_str)
                    .map(crate::slot_identity::short_uuid)
                    .filter(|u| !u.is_empty())
                    .unwrap_or("-");
                let model = s.get("model").and_then(Value::as_str).unwrap_or("-");
                let st = s.get("state").and_then(Value::as_str).unwrap_or("?");
                let inf = s.get("in_flight").and_then(Value::as_i64).unwrap_or(0);
                let idle = s.get("idle_for_s").and_then(Value::as_i64).unwrap_or(0);
                let (shard_badge, shard_line) =
                    crate::sharding::view::format_tui_shard_badge_and_line(s);
                let badge_suffix = shard_badge.map(|b| format!(" {b}")).unwrap_or_default();
                push_clipped(
                    out,
                    &format!(
                        "{mark} {name:<12} [{short_id}] model={model:<20} state={st:<8} run={inf} idle={idle}s{badge_suffix}"
                    ),
                    cols,
                );
                if let Some(sline) = shard_line {
                    push_clipped(out, &sline, cols);
                }
            }
        }
    } else {
        push_clipped(
            out,
            "  (gateway slots unreachable; start with: llm-use up)",
            cols,
        );
    }

    push_clipped(out, "", cols);
    push_clipped(out, "QUEUE & ROI SUMMARY", cols);
    let busy_q = data
        .top
        .queue
        .as_ref()
        .and_then(|v| v.get("models"))
        .and_then(Value::as_object)
        .map(|m| {
            m.values()
                .filter(|v| {
                    v.get("waiting").and_then(Value::as_i64).unwrap_or(0) > 0
                        || v.get("in_flight").and_then(Value::as_i64).unwrap_or(0) > 0
                })
                .count()
        })
        .unwrap_or(0);
    push_clipped(out, &format!("  active model queues: {busy_q}"), cols);

    if let Some(u) = data.top.usage.as_ref() {
        let local = u.get("local_requests").and_then(Value::as_i64).unwrap_or(0);
        let skipped = u.get("skipped").and_then(Value::as_i64).unwrap_or(0);
        let ratio = u.get("local_ratio").and_then(Value::as_f64).unwrap_or(0.0) * 100.0;
        let tps = u.get("avg_tok_s").and_then(Value::as_f64).unwrap_or(0.0);
        let saved = u
            .get("est_cloud_saved_usd")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        push_clipped(
            out,
            &format!("  local={local} skipped={skipped} share={ratio:.1}% avg={tps:.1} tok/s saved=${saved:.4}"),
            cols,
        );
    }
}

fn render_models_tab(out: &mut String, state: &TuiState, data: &TuiData, cols: usize) {
    let def_label = if data.default_model.eq_ignore_ascii_case("auto") {
        "Auto (finds the ideal model for each task at hand)"
    } else if data.default_model.is_empty() {
        "(none)"
    } else {
        data.default_model.as_str()
    };
    push_clipped(
        out,
        &format!("Default Model: {def_label}  (press [a] for Auto)"),
        cols,
    );
    if let Some(ref ch) = data.top_model_challenger {
        push_clipped(out, &format!("Radar Challenger: {ch}"), cols);
    }
    push_clipped(out, "", cols);
    push_clipped(out, "CONFIGURED LOCAL MODELS", cols);
    if data.configured_models.is_empty() {
        push_clipped(
            out,
            "  (no local models configured; try: llm-find need code)",
            cols,
        );
    } else {
        for (idx, (name, tier, mem)) in data.configured_models.iter().enumerate() {
            let mark = if idx == state.cursor { ">" } else { " " };
            let fsum = data
                .model_facets
                .get(name)
                .map(String::as_str)
                .unwrap_or("text");
            push_clipped(
                out,
                &format!("{mark} {name:<22} tier={tier:<7} mem={mem:>4.1}G facets=[{fsum}]"),
                cols,
            );
        }
    }
    if !data.facet_leaders.is_empty() {
        push_clipped(out, "", cols);
        push_clipped(
            out,
            "SPECIALTY FACET LEADERS ([h] to backfill local GGUF headers)",
            cols,
        );
        for fl in &data.facet_leaders {
            let tps = if fl.tok_s > 0.0 {
                format!("{:.1}t/s", fl.tok_s)
            } else {
                "-".to_string()
            };
            push_clipped(
                out,
                &format!(
                    "  [{:<12}] {:<28} -> {:<16} {:>5.1}% [{:<9}] ({}, runs={})",
                    fl.domain_pill, fl.facet, fl.leader_model, fl.mean_pct, fl.source, tps, fl.runs
                ),
                cols,
            );
        }
    }
}

fn render_harnesses_tab(out: &mut String, state: &TuiState, data: &TuiData, cols: usize) {
    let def_h = if data.default_harness.eq_ignore_ascii_case("auto")
        || data
            .default_harness
            .to_ascii_lowercase()
            .starts_with("auto:")
    {
        format!(
            "{} (finds ideal harness per task; pool={})",
            data.default_harness,
            data.auto_pool.len()
        )
    } else {
        data.default_harness.clone()
    };
    push_clipped(out, &format!("Default Harness: {def_h}"), cols);
    if let Some(ref rec) = data.recommended_harness {
        push_clipped(out, &format!("Recommended Download: {rec}"), cols);
    }
    push_clipped(out, "", cols);
    push_clipped(
        out,
        "HARNESSES ([w] wire installed, [i] interactive install, [a] set Auto)",
        cols,
    );
    let total = data.harnesses.len();
    let window = 10usize;
    let start = state.cursor.saturating_sub(window / 2);
    let end = (start + window).min(total);
    for (offset, row) in data.harnesses[start..end].iter().enumerate() {
        let idx = start + offset;
        let mark = if idx == state.cursor { ">" } else { " " };
        let st = if row.installed && row.wired {
            "installed+wired"
        } else if row.installed {
            "installed"
        } else if row.installable {
            "available"
        } else {
            "manual"
        };
        push_clipped(
            out,
            &format!(
                "{mark} {:<14} {:<18} {:<16} tier={}",
                row.id, row.name, st, row.tier
            ),
            cols,
        );
    }

    push_clipped(out, "", cols);
    let sec_summary = if data.secret_names.is_empty() {
        "none (add with: locaility secret set <NAME>)".to_string()
    } else {
        data.secret_names
            .iter()
            .map(|(n, b)| format!("{n}[{b}]"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    push_clipped(
        out,
        &format!("Blind Secrets (names only): {sec_summary}"),
        cols,
    );
}
