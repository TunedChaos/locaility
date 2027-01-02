// crates/locaility-cli/src/bench/charts.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Publication-grade SVG -> 2x retina PNG benchmark comparison chart generator
//! (`locaility bench charts [--in PATH] [--out-dir DIR] [--svg-only]`).

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::bench::charts_pareto::build_pareto_chart;
use crate::bench::charts_svg::{
    esc, fmt_ms, fmt_tok, fmt_usd, provider_color, render_svg_to_png, short_model_name, svg_open,
    Palette,
};
use crate::cli_kit::take_opt_val;

const USAGE: &str = "Usage: locaility bench charts [--in PATH] [--out-dir DIR] [--svg-only]

Options:
  --in <path>        Input cloud-comparison JSON (default: docs/benchmarks/cloud-comparison-v0.11.json)
  --out-dir <dir>    Output image directory (default: docs/images)
  --svg-only         Write .svg files without invoking rsvg-convert
  -h, --help         Show this help";

pub(crate) fn num_at(v: &Value, ptr: &str) -> Option<f64> {
    v.pointer(ptr).and_then(Value::as_f64)
}

pub(crate) fn str_at<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn pass_pct(entry: &Value, first_pass: bool) -> f64 {
    let total = num_at(entry, "/summary/combined/total").unwrap_or(0.0);
    if total <= 0.0 {
        return 0.0;
    }
    let num = if first_pass {
        num_at(entry, "/summary/combined/first_pass_passed").unwrap_or(0.0)
    } else {
        num_at(entry, "/summary/combined/passed").unwrap_or(0.0)
    };
    (num / total) * 100.0
}

pub fn build_routine_vs_hard_chart(entries: &[Value]) -> String {
    let mut sorted: Vec<&Value> = entries.iter().collect();
    sorted.sort_by(|a, b| {
        let dp = pass_pct(b, false) - pass_pct(a, false);
        if dp.abs() > 0.01 {
            return dp.partial_cmp(&0.0).unwrap_or(Ordering::Equal);
        }
        num_at(a, "/summary/total_cost_usd")
            .unwrap_or(0.0)
            .partial_cmp(&num_at(b, "/summary/total_cost_usd").unwrap_or(0.0))
            .unwrap_or(Ordering::Equal)
    });
    let (row_h, pad_top, pad_right, pad_bottom, pad_left, w) =
        (38usize, 112usize, 245.0, 56usize, 250.0, 1280usize);
    let h = pad_top + sorted.len() * row_h + pad_bottom;
    let bar_w = w as f64 - pad_left - pad_right;
    let mut out = vec![svg_open(
        w,
        h,
        "Routine (12 Tasks) vs. Tier 2 Hard (8 Tasks) Pass Rate Breakdown",
        "Local models match frontier cloud on routine tasks; Tier 2 Hard tasks expose where local iterate and cloud escalation separate",
    )];
    for pct in [0, 25, 50, 75, 100] {
        let x = pad_left + (pct as f64 / 100.0) * bar_w;
        out.push(format!(
            "<line x1=\"{x:.1}\" y1=\"{}\" x2=\"{x:.1}\" y2=\"{}\" stroke=\"{}\" stroke-dasharray=\"2,3\" />",
            pad_top - 8,
            h - pad_bottom,
            Palette::GRID
        ));
        out.push(format!(
            "<text x=\"{x:.1}\" y=\"{}\" text-anchor=\"middle\" class=\"tick\">{pct}%</text>",
            h - pad_bottom + 18
        ));
    }
    for (i, e) in sorted.iter().enumerate() {
        let y = (pad_top + i * row_h) as f64;
        let prov = str_at(e, "provider");
        let arm = str_at(e, "arm");
        let color = provider_color(prov, arm);
        let r_tot = num_at(e, "/summary/routine/total").unwrap_or(0.0);
        let r_pas = num_at(e, "/summary/routine/passed").unwrap_or(0.0);
        let h_tot = num_at(e, "/summary/hard/total").unwrap_or(0.0);
        let h_fp = num_at(e, "/summary/hard/first_pass_passed").unwrap_or(0.0);
        let h_pas = num_at(e, "/summary/hard/passed").unwrap_or(0.0);
        let c_tot = num_at(e, "/summary/combined/total").unwrap_or(0.0) as i64;
        let c_pas = num_at(e, "/summary/combined/passed").unwrap_or(0.0) as i64;
        let r_pct = if r_tot > 0.0 { r_pas / r_tot } else { 0.0 };
        let h_fp_pct = if h_tot > 0.0 { h_fp / h_tot } else { 0.0 };
        let h_fin_pct = if h_tot > 0.0 { h_pas / h_tot } else { 0.0 };
        if i % 2 == 0 {
            out.push(format!(
                "<rect x=\"20\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#f8fafc\" rx=\"4\" />",
                y - 2.0,
                w - 40,
                row_h - 2
            ));
        }
        out.push(format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"label\">{}</text>",
            pad_left - 12.0,
            y + 18.0,
            esc(&short_model_name(e))
        ));
        out.push(format!(
            "<rect x=\"{pad_left}\" y=\"{}\" width=\"{bar_w}\" height=\"11\" rx=\"3\" fill=\"#e2e8f0\" />",
            y + 4.0
        ));
        out.push(format!(
            "<rect x=\"{pad_left}\" y=\"{}\" width=\"{:.1}\" height=\"11\" rx=\"3\" fill=\"{}\" />",
            y + 4.0,
            r_pct * bar_w,
            Palette::ROUTINE
        ));
        out.push(format!(
            "<rect x=\"{pad_left}\" y=\"{}\" width=\"{bar_w}\" height=\"12\" rx=\"3\" fill=\"#e2e8f0\" />",
            y + 19.0
        ));
        if prov == "local" || arm == "hybrid" {
            if h_fin_pct > h_fp_pct {
                out.push(format!(
                    "<rect x=\"{pad_left}\" y=\"{}\" width=\"{:.1}\" height=\"12\" rx=\"3\" fill=\"{}\" />",
                    y + 19.0,
                    h_fin_pct * bar_w,
                    if arm == "hybrid" { "#fcd34d" } else { Palette::LOCAL_LIGHT }
                ));
            }
            out.push(format!(
                "<rect x=\"{pad_left}\" y=\"{}\" width=\"{:.1}\" height=\"12\" rx=\"3\" fill=\"{color}\" />",
                y + 19.0,
                h_fp_pct * bar_w
            ));
        } else {
            out.push(format!(
                "<rect x=\"{pad_left}\" y=\"{}\" width=\"{:.1}\" height=\"12\" rx=\"3\" fill=\"{color}\" />",
                y + 19.0,
                h_fin_pct * bar_w
            ));
        }
        let cost = num_at(e, "/summary/total_cost_usd").unwrap_or(0.0);
        let summary_txt = format!(
            "{c_pas}/{c_tot}  (R:{}/{}, H:{}/{})  {}",
            r_pas as i64,
            r_tot as i64,
            h_pas as i64,
            h_tot as i64,
            fmt_usd(cost)
        );
        out.push(format!(
            "<text x=\"{}\" y=\"{}\" class=\"label-sm\">{}</text>",
            pad_left + bar_w + 10.0,
            y + 22.0,
            esc(&summary_txt)
        ));
    }
    out.push("</svg>".into());
    out.join("\n")
}

pub fn build_latency_throughput_chart(entries: &[Value]) -> String {
    let mut list: Vec<&Value> = entries
        .iter()
        .filter(|e| str_at(e, "arm") != "hybrid")
        .collect();
    let rank = |p: &str| match p {
        "local" => 0,
        "openrouter" => 1,
        "gemini" => 2,
        "openai" => 3,
        "anthropic" => 4,
        _ => 9,
    };
    list.sort_by(|a, b| {
        rank(str_at(a, "provider"))
            .cmp(&rank(str_at(b, "provider")))
            .then_with(|| {
                num_at(a, "/summary/median_ttft_visible_ms")
                    .unwrap_or(0.0)
                    .partial_cmp(&num_at(b, "/summary/median_ttft_visible_ms").unwrap_or(0.0))
                    .unwrap_or(Ordering::Equal)
            })
    });
    let (row_h, pad_top, pad_bottom, pad_left, pad_right, w) =
        (34usize, 112usize, 56usize, 255.0, 40.0, 1280usize);
    let h = pad_top + list.len() * row_h + pad_bottom;
    let mid_gap = 86.0;
    let panel_w = (w as f64 - pad_left - pad_right - mid_gap) / 2.0;
    let (left_x, right_x) = (pad_left, pad_left + panel_w + mid_gap);
    let max_ttft = list
        .iter()
        .map(|e| {
            num_at(e, "/summary/median_ttft_ms")
                .unwrap_or(0.0)
                .max(num_at(e, "/summary/median_ttft_visible_ms").unwrap_or(0.0))
        })
        .fold(1000.0f64, f64::max);
    let max_tps = list
        .iter()
        .map(|e| num_at(e, "/summary/median_overall_tok_per_sec").unwrap_or(0.0))
        .fold(50.0f64, f64::max);

    let mut out = vec![svg_open(
        w,
        h,
        "Responsiveness & Throughput: Median TTFT vs. End-to-End Output Speed",
        "Left: Median TTFT to first token (solid) and first visible answer token (tinted) | Right: Overall output tok/s",
    )];
    for (i, e) in list.iter().enumerate() {
        let y = (pad_top + i * row_h) as f64;
        let color = provider_color(str_at(e, "provider"), str_at(e, "arm"));
        let ttft = num_at(e, "/summary/median_ttft_ms").unwrap_or(0.0);
        let vis_ttft = num_at(e, "/summary/median_ttft_visible_ms").unwrap_or(0.0);
        let tps = num_at(e, "/summary/median_overall_tok_per_sec").unwrap_or(0.0);
        let wall_s = (num_at(e, "/summary/total_wall_ms").unwrap_or(0.0) / 1000.0).round() as i64;
        let ttft_w = (ttft / max_ttft) * (panel_w - 108.0);
        let vis_w = (vis_ttft / max_ttft) * (panel_w - 108.0);
        let tps_w = (tps / max_tps) * (panel_w - 118.0);
        out.push(format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"label\">{}</text>",
            left_x - 12.0,
            y + 20.0,
            esc(&short_model_name(e))
        ));
        out.push(format!(
            "<rect x=\"{left_x}\" y=\"{}\" width=\"{:.1}\" height=\"16\" rx=\"3\" fill=\"{color}\" fill-opacity=\"0.32\" />",
            y + 7.0,
            vis_w.max(2.0)
        ));
        out.push(format!(
            "<rect x=\"{left_x}\" y=\"{}\" width=\"{:.1}\" height=\"16\" rx=\"3\" fill=\"{color}\" />",
            y + 7.0,
            ttft_w.max(2.0)
        ));
        out.push(format!(
            "<text x=\"{:.1}\" y=\"{}\" class=\"label-sm\">{}</text>",
            left_x + vis_w.max(ttft_w) + 6.0,
            y + 19.0,
            esc(&fmt_ms(vis_ttft))
        ));
        out.push(format!(
            "<rect x=\"{right_x}\" y=\"{}\" width=\"{:.1}\" height=\"16\" rx=\"3\" fill=\"{color}\" />",
            y + 7.0,
            tps_w.max(2.0)
        ));
        out.push(format!(
            "<text x=\"{:.1}\" y=\"{}\" class=\"label-sm\">{tps:.1} tok/s ({wall_s}s)</text>",
            right_x + tps_w + 6.0,
            y + 19.0
        ));
    }
    out.push("</svg>".into());
    out.join("\n")
}

pub fn build_token_thinking_chart(entries: &[Value]) -> String {
    let mut list: Vec<&Value> = entries
        .iter()
        .filter(|e| str_at(e, "arm") != "hybrid")
        .collect();
    list.sort_by(|a, b| {
        num_at(b, "/summary/tokens_out_total")
            .unwrap_or(0.0)
            .partial_cmp(&num_at(a, "/summary/tokens_out_total").unwrap_or(0.0))
            .unwrap_or(Ordering::Equal)
    });
    let (row_h, pad_top, pad_right, pad_bottom, pad_left, w) =
        (34usize, 112usize, 235.0, 56usize, 255.0, 1280usize);
    let h = pad_top + list.len() * row_h + pad_bottom;
    let bar_w = w as f64 - pad_left - pad_right;
    let max_tok = list
        .iter()
        .map(|e| num_at(e, "/summary/tokens_out_total").unwrap_or(0.0))
        .fold(1000.0f64, f64::max);

    let mut out = vec![svg_open(
        w,
        h,
        "Output vs. Hidden Thinking Token Overhead (20 Tasks Combined)",
        "Total output tokens generated across all 20 tasks (split into visible answer tokens vs. hidden thinking tokens)",
    )];
    for (i, e) in list.iter().enumerate() {
        let y = (pad_top + i * row_h) as f64;
        let vis = num_at(e, "/summary/tokens_visible").unwrap_or(0.0);
        let thk = num_at(e, "/summary/tokens_thinking").unwrap_or(0.0);
        let tot = num_at(e, "/summary/tokens_out_total").unwrap_or(0.0);
        let cost = num_at(e, "/summary/total_cost_usd").unwrap_or(0.0);
        let vis_w = (vis / max_tok) * bar_w;
        let thk_w = (thk / max_tok) * bar_w;
        let thk_pct = if tot > 0.0 {
            ((thk / tot) * 100.0).round() as i64
        } else {
            0
        };
        out.push(format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"label\">{}</text>",
            pad_left - 12.0,
            y + 20.0,
            esc(&short_model_name(e))
        ));
        out.push(format!(
            "<rect x=\"{pad_left}\" y=\"{}\" width=\"{:.1}\" height=\"16\" rx=\"2\" fill=\"{}\" />",
            y + 7.0,
            vis_w.max(1.0),
            Palette::VISIBLE
        ));
        if thk_w > 0.5 {
            out.push(format!(
                "<rect x=\"{:.1}\" y=\"{}\" width=\"{thk_w:.1}\" height=\"16\" rx=\"2\" fill=\"{}\" />",
                pad_left + vis_w,
                y + 7.0,
                Palette::THINKING
            ));
        }
        let note = format!(
            "{} tok ({thk_pct}% think) | {}",
            fmt_tok(tot),
            fmt_usd(cost)
        );
        out.push(format!(
            "<text x=\"{:.1}\" y=\"{}\" class=\"label-sm\">{}</text>",
            pad_left + vis_w + thk_w + 8.0,
            y + 19.0,
            esc(&note)
        ));
    }
    out.push("</svg>".into());
    out.join("\n")
}

pub fn build_energy_efficiency_chart(entries: &[Value]) -> Option<String> {
    let mut list: Vec<&Value> = entries
        .iter()
        .filter(|e| {
            num_at(e, "/summary/wall_wh").is_some()
                || num_at(e, "/summary/joules_per_token").is_some()
        })
        .collect();
    if list.is_empty() {
        return None;
    }
    list.sort_by(|a, b| {
        num_at(a, "/summary/joules_per_token")
            .unwrap_or(1e9)
            .partial_cmp(&num_at(b, "/summary/joules_per_token").unwrap_or(1e9))
            .unwrap_or(Ordering::Equal)
    });
    let (row_h, pad_top, pad_bottom, pad_left, pad_right, w) =
        (40usize, 112usize, 56usize, 255.0, 44.0, 1280usize);
    let h = pad_top + list.len() * row_h + pad_bottom;
    let mid_gap = 86.0;
    let panel_w = (w as f64 - pad_left - pad_right - mid_gap) / 2.0;
    let (left_x, right_x) = (pad_left, pad_left + panel_w + mid_gap);
    let max_wh = list
        .iter()
        .map(|e| num_at(e, "/summary/wall_wh").unwrap_or(0.0))
        .fold(0.5f64, f64::max);
    let max_jpt = list
        .iter()
        .map(|e| num_at(e, "/summary/joules_per_token").unwrap_or(0.0))
        .fold(1.0f64, f64::max);

    let mut out = vec![svg_open(
        w,
        h,
        "Measured Wall Energy & Efficiency (CyberPower UPS 1 Hz Auto-Tared)",
        "Left: Total wall Wh (idle baseline vs. active inference delta) | Right: Active energy per output token (J/tok, lower is better)",
    )];
    for (i, e) in list.iter().enumerate() {
        let y = (pad_top + i * row_h) as f64;
        let color = provider_color(str_at(e, "provider"), str_at(e, "arm"));
        let wall_wh = num_at(e, "/summary/wall_wh").unwrap_or(0.0);
        let act_wh = num_at(e, "/summary/active_wall_wh").unwrap_or(wall_wh);
        let jpt = num_at(e, "/summary/joules_per_token").unwrap_or(0.0);
        let rate = num_at(e, "/summary/cost_per_kwh")
            .filter(|&r| r >= 0.0)
            .unwrap_or(0.16);
        let pwr_usd =
            num_at(e, "/summary/electricity_cost_usd").unwrap_or((act_wh / 1000.0) * rate);
        let tot_w = (wall_wh / max_wh) * (panel_w - 170.0);
        let act_w = (act_wh / max_wh) * (panel_w - 170.0);
        let jpt_w = (jpt / max_jpt) * (panel_w - 135.0);
        out.push(format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"end\" class=\"label\">{}</text>",
            left_x - 12.0,
            y + 23.0,
            esc(&short_model_name(e))
        ));
        out.push(format!(
            "<rect x=\"{left_x}\" y=\"{}\" width=\"{:.1}\" height=\"18\" rx=\"3\" fill=\"{color}\" fill-opacity=\"0.28\" />",
            y + 9.0,
            tot_w.max(2.0)
        ));
        out.push(format!(
            "<rect x=\"{left_x}\" y=\"{}\" width=\"{:.1}\" height=\"18\" rx=\"3\" fill=\"{color}\" />",
            y + 9.0,
            act_w.max(2.0)
        ));
        out.push(format!(
            "<text x=\"{:.1}\" y=\"{}\" class=\"label-sm\">{act_wh:.2} / {wall_wh:.2} Wh (${pwr_usd:.4})</text>",
            left_x + tot_w.max(act_w) + 6.0,
            y + 22.0
        ));
        out.push(format!(
            "<rect x=\"{right_x}\" y=\"{}\" width=\"{:.1}\" height=\"18\" rx=\"3\" fill=\"{color}\" />",
            y + 9.0,
            jpt_w.max(2.0)
        ));
        out.push(format!(
            "<text x=\"{:.1}\" y=\"{}\" class=\"label-sm\">{jpt:.2} J/tok</text>",
            right_x + jpt_w + 6.0,
            y + 22.0
        ));
    }
    out.push("</svg>".into());
    Some(out.join("\n"))
}

pub fn cmd_bench_charts(argv: &[String], _state_dir: PathBuf) -> i32 {
    let mut input = PathBuf::from("docs/benchmarks/cloud-comparison-v0.11.json");
    let mut out_dir = PathBuf::from("docs/images");
    let mut svg_only = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--in" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => input = PathBuf::from(v),
                Err(e) => {
                    eprintln!("locaility bench charts: {e}\n\n{USAGE}");
                    return 2;
                }
            },
            "--out-dir" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => out_dir = PathBuf::from(v),
                Err(e) => {
                    eprintln!("locaility bench charts: {e}\n\n{USAGE}");
                    return 2;
                }
            },
            "--svg-only" => svg_only = true,
            "-h" | "--help" | "help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("locaility bench charts: unknown option '{other}'\n\n{USAGE}");
                return 2;
            }
        }
        i += 1;
    }

    let raw = match fs::read_to_string(&input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "locaility bench charts: cannot read {}: {e}",
                input.display()
            );
            return 1;
        }
    };
    let data: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "locaility bench charts: invalid JSON in {}: {e}",
                input.display()
            );
            return 1;
        }
    };
    let entries = data
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if entries.is_empty() {
        eprintln!(
            "locaility bench charts: no models found in {}",
            input.display()
        );
        return 1;
    }

    let mut charts = vec![
        (
            "bench-pareto-cost-quality.png",
            build_pareto_chart(&entries),
        ),
        (
            "bench-routine-vs-hard.png",
            build_routine_vs_hard_chart(&entries),
        ),
        (
            "bench-latency-throughput.png",
            build_latency_throughput_chart(&entries),
        ),
        (
            "bench-token-thinking.png",
            build_token_thinking_chart(&entries),
        ),
    ];
    if let Some(energy_svg) = build_energy_efficiency_chart(&entries) {
        charts.push(("bench-energy-efficiency.png", energy_svg));
    }

    for (name, svg) in charts {
        let dest = Path::new(&out_dir).join(name);
        if let Err(e) = render_svg_to_png(&svg, &dest, 2, svg_only) {
            eprintln!("locaility bench charts: {e}");
            return 1;
        }
        let printed = if svg_only {
            dest.with_extension("svg")
        } else {
            dest
        };
        println!("rendered {}", printed.display());
    }
    0
}
