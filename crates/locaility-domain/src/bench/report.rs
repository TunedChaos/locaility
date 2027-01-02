// crates/locaility-domain/src/bench/report.rs
//! Aggregation of per-case results into model stats, plus the human table
//! and JSON payload renderers for `locaility bench`.

use serde_json::{json, Value};

use crate::bench::stream::{round1, round2, CaseResult};

/// Aggregate numbers for one model across all cases of a run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelStats {
    pub passed: usize,
    pub total: usize,
    pub pass_rate: f64,
    pub tok_s: f64,
    pub avg_ttft_ms: f64,
    pub total_tokens: u64,
    pub total_elapsed_ms: f64,
}

/// Roll per-case results into stats: pass rate is passed/total, tok/s is
/// total tokens over total elapsed seconds, avg_ttft_ms is the mean time to
/// first content token.
pub fn aggregate(results: &[CaseResult]) -> ModelStats {
    let total = results.len();
    if total == 0 {
        return ModelStats::default();
    }
    let passed = results.iter().filter(|r| r.passed).count();
    let total_tokens: u64 = results.iter().map(|r| r.completion_tokens).sum();
    let total_elapsed_ms: f64 = results.iter().map(|r| r.elapsed_ms).sum();
    let avg_ttft_ms = results.iter().map(|r| r.ttft_ms).sum::<f64>() / total as f64;
    let tok_s = if total_elapsed_ms > 0.0 {
        total_tokens as f64 / (total_elapsed_ms / 1000.0)
    } else {
        0.0
    };
    ModelStats {
        passed,
        total,
        pass_rate: passed as f64 / total as f64,
        tok_s,
        avg_ttft_ms,
        total_tokens,
        total_elapsed_ms,
    }
}

/// Stats block shared by the JSON payload and the stored details.
pub fn stats_json(s: &ModelStats) -> Value {
    json!({
        "passed": s.passed,
        "total": s.total,
        "pass_rate": round2(s.pass_rate),
        "tok_s": round1(s.tok_s),
        "avg_ttft_ms": round1(s.avg_ttft_ms),
        "total_tokens": s.total_tokens,
        "total_elapsed_ms": round1(s.total_elapsed_ms),
    })
}

fn cases_json(results: &[CaseResult]) -> Value {
    Value::Array(results.iter().map(CaseResult::to_json).collect())
}

/// Everything both renderers need for one completed bench run.
pub struct Report<'a> {
    pub role: &'a str,
    pub incumbent: &'a str,
    pub challenger: &'a str,
    pub winner: &'a str,
    pub promoted: bool,
    pub inc_stats: ModelStats,
    pub ch_stats: ModelStats,
    pub inc_results: &'a [CaseResult],
    pub ch_results: &'a [CaseResult],
    pub inc_energy: Option<Value>,
    pub ch_energy: Option<Value>,
}

/// The `--json` payload: one object with role, models, winner, promotion
/// state, both stat blocks, optional measured energy blocks, and every per-case result.
pub fn render_json(r: &Report) -> Value {
    let mut out = json!({
        "role": r.role,
        "incumbent": r.incumbent,
        "challenger": r.challenger,
        "winner": r.winner,
        "promoted": r.promoted,
        "incumbent_stats": stats_json(&r.inc_stats),
        "challenger_stats": stats_json(&r.ch_stats),
        "cases": {
            "incumbent": cases_json(r.inc_results),
            "challenger": cases_json(r.ch_results),
        },
    });
    if let Some(ref ie) = r.inc_energy {
        out["incumbent_energy"] = ie.clone();
    }
    if let Some(ref ce) = r.ch_energy {
        out["challenger_energy"] = ce.clone();
    }
    out
}

/// One model's cell in the human table: status plus speed, or the failure
/// reason trimmed to keep rows on one line.
fn cell(res: &CaseResult) -> String {
    if res.passed {
        format!("pass {:>6.1} tok/s", res.tok_s)
    } else if let Some(err) = &res.error {
        format!("FAIL {}", truncate(err, 24))
    } else {
        format!("FAIL {}", truncate(&res.detail, 24))
    }
}

fn truncate(s: &str, max: usize) -> String {
    let flat = s.replace('\n', " ");
    if flat.chars().count() <= max {
        return flat;
    }
    let cut: String = flat.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}.")
}

/// The human table: one row per case with both models side by side, then a
/// summary line per model and the winner.
pub fn render_human(r: &Report) -> String {
    let width = 20usize;
    let mut out = String::new();
    out.push_str(&format!(
        "locaility bench role={}  incumbent={}  challenger={}\n\n",
        r.role, r.incumbent, r.challenger
    ));
    out.push_str(&format!(
        "{:width$}  {:<32}  {}\n",
        "case",
        r.incumbent,
        r.challenger,
        width = width
    ));
    for (i, case) in r.inc_results.iter().enumerate() {
        let ch = r.ch_results.get(i);
        let ch_cell = ch.map(cell).unwrap_or_else(|| "-".to_string());
        out.push_str(&format!(
            "{:width$}  {:<32}  {}\n",
            case.case_id,
            cell(case),
            ch_cell,
            width = width
        ));
    }
    out.push('\n');
    out.push_str(&format!(
        "{}: pass {}/{} ({:.0}%)  {:.1} tok/s  avg ttft {:.0} ms\n",
        r.incumbent,
        r.inc_stats.passed,
        r.inc_stats.total,
        r.inc_stats.pass_rate * 100.0,
        r.inc_stats.tok_s,
        r.inc_stats.avg_ttft_ms
    ));
    if let Some(line) = format_energy_line(r.incumbent, r.inc_energy.as_ref()) {
        out.push_str(&line);
    }
    out.push_str(&format!(
        "{}: pass {}/{} ({:.0}%)  {:.1} tok/s  avg ttft {:.0} ms\n",
        r.challenger,
        r.ch_stats.passed,
        r.ch_stats.total,
        r.ch_stats.pass_rate * 100.0,
        r.ch_stats.tok_s,
        r.ch_stats.avg_ttft_ms
    ));
    if let Some(line) = format_energy_line(r.challenger, r.ch_energy.as_ref()) {
        out.push_str(&line);
    }
    let winner_model = if r.winner == "challenger" {
        r.challenger
    } else {
        r.incumbent
    };
    out.push_str(&format!("winner: {} ({})", r.winner, winner_model));
    if r.promoted {
        out.push_str(" [promoted]");
    }
    out
}

fn format_energy_line(model: &str, energy: Option<&Value>) -> Option<String> {
    let en = energy?.as_object()?;
    let med_w = en.get("median_wall_w").and_then(Value::as_f64)?;
    let act_w = en
        .get("active_wall_w")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let wh = en.get("wall_wh").and_then(Value::as_f64).unwrap_or(0.0);
    let jpt = en
        .get("joules_per_token")
        .and_then(Value::as_f64)
        .map(|v| format!(", {v:.2} J/tok"))
        .unwrap_or_default();
    let elec = crate::bench::energy_window::format_electricity_cost_note(en);
    Some(format!(
        "  {model} wall power: {med_w:.1} W (active +{act_w:.1} W, {wh:.4} Wh{jpt}{elec})\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(id: &str, passed: bool, tokens: u64, elapsed_ms: f64, ttft_ms: f64) -> CaseResult {
        CaseResult {
            case_id: id.to_string(),
            model: "m".to_string(),
            passed,
            detail: if passed { "ok".into() } else { "bad".into() },
            ttft_ms,
            elapsed_ms,
            completion_tokens: tokens,
            tok_s: if elapsed_ms > 0.0 {
                tokens as f64 / (elapsed_ms / 1000.0)
            } else {
                0.0
            },
            error: None,
        }
    }

    #[test]
    fn aggregate_rolls_up_rates_and_speeds() {
        let results = vec![
            res("a", true, 100, 1000.0, 100.0),
            res("b", false, 50, 1000.0, 200.0),
        ];
        let s = aggregate(&results);
        assert_eq!((s.passed, s.total), (1, 2));
        assert!((s.pass_rate - 0.5).abs() < 1e-9);
        // 150 tokens over 2.0 s total.
        assert!((s.tok_s - 75.0).abs() < 1e-9);
        assert!((s.avg_ttft_ms - 150.0).abs() < 1e-9);
        assert_eq!(s.total_tokens, 150);
    }

    #[test]
    fn aggregate_handles_empty_and_zero_time() {
        let s = aggregate(&[]);
        assert_eq!(s, ModelStats::default());
        let s = aggregate(&[res("a", true, 10, 0.0, 0.0)]);
        assert_eq!(s.tok_s, 0.0);
        assert!((s.pass_rate - 1.0).abs() < 1e-9);
    }

    #[test]
    fn truncate_shortens_long_text() {
        assert_eq!(truncate("short", 10), "short");
        let t = truncate("abcdefghij", 5);
        assert_eq!(t, "abcd.");
        assert_eq!(truncate("line1\nline2", 20), "line1 line2");
    }

    #[test]
    fn json_payload_has_all_sections() {
        let inc = vec![res("a", true, 100, 1000.0, 100.0)];
        let ch = vec![res("a", false, 100, 1000.0, 100.0)];
        let report = Report {
            role: "code",
            incumbent: "old",
            challenger: "new",
            winner: "incumbent",
            promoted: false,
            inc_stats: aggregate(&inc),
            ch_stats: aggregate(&ch),
            inc_results: &inc,
            ch_results: &ch,
            inc_energy: None,
            ch_energy: None,
        };
        let v = render_json(&report);
        assert_eq!(v["role"], "code");
        assert_eq!(v["winner"], "incumbent");
        assert_eq!(v["promoted"], false);
        assert_eq!(v["incumbent_stats"]["passed"], 1);
        assert_eq!(v["challenger_stats"]["passed"], 0);
        assert_eq!(v["cases"]["incumbent"][0]["id"], "a");
        assert_eq!(v["cases"]["challenger"][0]["passed"], false);
    }

    #[test]
    fn human_table_mentions_models_and_winner() {
        let inc = vec![res("a", true, 100, 1000.0, 100.0)];
        let ch = vec![res("a", true, 200, 1000.0, 50.0)];
        let report = Report {
            role: "code",
            incumbent: "old",
            challenger: "new",
            winner: "challenger",
            promoted: true,
            inc_stats: aggregate(&inc),
            ch_stats: aggregate(&ch),
            inc_results: &inc,
            ch_results: &ch,
            inc_energy: None,
            ch_energy: None,
        };
        let text = render_human(&report);
        assert!(text.contains("old"));
        assert!(text.contains("new"));
        assert!(text.contains("winner: challenger (new) [promoted]"));
        assert!(text.contains("pass 1/1 (100%)"));
    }
}
