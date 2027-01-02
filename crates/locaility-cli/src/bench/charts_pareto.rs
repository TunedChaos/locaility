// crates/locaility-cli/src/bench/charts_pareto.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Quality vs. API Cost Pareto Frontier scatter SVG builder for `locaility bench charts`.

use std::cmp::Ordering;

use serde_json::Value;

use crate::bench::charts::{num_at, pass_pct, str_at};
use crate::bench::charts_svg::{
    esc, fmt_usd, marker_svg, place_labels, provider_color, provider_shape, short_model_name,
    svg_open, Bounds, LabelItem, Obstacle, Palette,
};

pub fn build_pareto_chart(entries: &[Value]) -> String {
    let dense = entries.len() >= 32;
    let (w, h) = if dense {
        (1440usize, 1040usize)
    } else {
        (1280, 790)
    };
    let (pad_top, pad_right, pad_bottom, pad_left) = (132.0, 48.0, 86.0, 78.0);
    let plot_w = w as f64 - pad_left - pad_right;
    let plot_h = h as f64 - pad_top - pad_bottom;
    let local_band_w = if dense { 245.0 } else { 205.0 };
    let gap_w = 28.0;
    let log_left = pad_left + local_band_w + gap_w;
    let log_w = plot_w - local_band_w - gap_w;

    let mut min_paid = 0.0025f64;
    let mut max_paid = 1.0f64;
    for e in entries {
        let c = num_at(e, "/summary/total_cost_usd").unwrap_or(0.0);
        if c > 0.0 {
            min_paid = min_paid.min(c);
            max_paid = max_paid.max(c);
        }
    }
    let min_log = (min_paid * 0.72).log10();
    let max_log = (max_paid * 1.65).log10();
    let local_count = entries
        .iter()
        .filter(|e| str_at(e, "provider") == "local" && str_at(e, "arm") != "hybrid")
        .count()
        .max(1);

    let map_x = |cost: f64, local_idx: usize| -> f64 {
        if cost <= 0.0 {
            if local_count == 1 {
                return pad_left + local_band_w / 2.0;
            }
            let frac = local_idx as f64 / (local_count - 1) as f64;
            return pad_left + 30.0 + frac * (local_band_w - 60.0);
        }
        let t = ((cost.log10() - min_log) / (max_log - min_log)).clamp(0.0, 1.0);
        log_left + t * log_w
    };
    let top_headroom = if dense { 132.0 } else { 46.0 };
    let inner_top = pad_top + top_headroom;
    let inner_h = plot_h - top_headroom;
    let map_y = |pct: f64| -> f64 {
        let p = pct.clamp(0.0, 100.0);
        if !dense {
            return inner_top + inner_h - (p / 100.0) * inner_h;
        }
        if p >= 65.0 {
            let f = (p - 65.0) / 35.0;
            inner_top + (1.0 - f) * (inner_h * 0.80)
        } else {
            let f = p / 65.0;
            inner_top + inner_h * 0.80 + (1.0 - f) * (inner_h * 0.20)
        }
    };

    let mut out = vec![svg_open(
        w,
        h,
        "Quality vs. API Cost Pareto Frontier (20 Deterministic Tasks, v0.11 Profiles)",
        "12 Routine + 8 Tier 2 Hard tasks | Local & LAN Worker GPU Runs ($0 API) vs. Profile-Tuned Cloud Variants vs. LocAIlity Hybrid Arms",
    )];
    out.push(format!(
        "<rect x=\"{pad_left}\" y=\"{pad_top}\" width=\"{local_band_w}\" height=\"{plot_h}\" fill=\"{}\" rx=\"6\" />",
        Palette::LOCAL_BAND
    ));
    out.push(format!(
        "<rect x=\"{log_left}\" y=\"{pad_top}\" width=\"{log_w}\" height=\"{plot_h}\" fill=\"{}\" rx=\"6\" />",
        Palette::PANEL
    ));
    out.push(format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" class=\"axis-title\" fill=\"{}\">Local GPU ($0 API)</text>",
        pad_left + local_band_w / 2.0,
        pad_top - 9.0,
        Palette::LOCAL
    ));
    out.push(format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" class=\"axis-title\">Cloud API &amp; Hybrid Spend (Log Scale)</text>",
        log_left + log_w / 2.0,
        pad_top - 9.0
    ));

    let y_ticks: &[i32] = if dense {
        &[0, 10, 65, 75, 85, 90, 95, 100]
    } else {
        &[0, 20, 40, 60, 80, 100]
    };
    for &pct in y_ticks {
        let y = map_y(pct as f64);
        let dash = if pct == 100 { "4,4" } else { "2,3" };
        out.push(format!(
            "<line x1=\"{pad_left}\" y1=\"{y:.1}\" x2=\"{}\" y2=\"{y:.1}\" stroke=\"{}\" stroke-dasharray=\"{dash}\" />",
            w as f64 - pad_right,
            Palette::GRID
        ));
        out.push(format!(
            "<text x=\"{}\" y=\"{:.1}\" text-anchor=\"end\" class=\"tick\">{pct}%</text>",
            pad_left - 10.0,
            y + 4.0
        ));
    }
    if dense {
        let brk_y = (map_y(65.0) + map_y(10.0)) / 2.0;
        for (dy1, dy2) in [(-3.0, -9.0), (4.0, -2.0)] {
            out.push(format!(
                "<line x1=\"{}\" y1=\"{:.1}\" x2=\"{}\" y2=\"{:.1}\" stroke=\"{}\" stroke-width=\"1.6\" />",
                pad_left - 7.0,
                brk_y + dy1,
                pad_left + 7.0,
                brk_y + dy2,
                Palette::AXIS
            ));
        }
    }

    for tick in [
        0.001_f64, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0,
    ] {
        let lg = tick.log10();
        if lg < min_log || lg > max_log {
            continue;
        }
        let x = map_x(tick, 0);
        out.push(format!(
            "<line x1=\"{x:.1}\" y1=\"{inner_top}\" x2=\"{x:.1}\" y2=\"{}\" stroke=\"{}\" stroke-dasharray=\"2,3\" />",
            pad_top + plot_h,
            Palette::GRID
        ));
        out.push(format!(
            "<text x=\"{x:.1}\" y=\"{}\" text-anchor=\"middle\" class=\"tick\">{}</text>",
            pad_top + plot_h + 22.0,
            fmt_usd(tick)
        ));
    }
    out.push(format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" class=\"tick\">$0.00</text>",
        pad_left + local_band_w / 2.0,
        pad_top + plot_h + 22.0
    ));

    let mut cands: Vec<(usize, f64, f64)> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            (
                i,
                num_at(e, "/summary/total_cost_usd").unwrap_or(0.0),
                pass_pct(e, false),
            )
        })
        .collect();
    cands.sort_by(|a, b| {
        a.1.partial_cmp(&b.1)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.2.partial_cmp(&a.2).unwrap_or(Ordering::Equal))
    });
    let mut frontier = Vec::new();
    let mut best_pct = -1.0;
    for (idx, _, pct) in cands {
        if pct > best_pct + 0.01 {
            frontier.push(idx);
            best_pct = pct;
        }
    }

    let mut items = Vec::with_capacity(entries.len());
    let mut markers = Vec::with_capacity(entries.len());
    let mut obstacles = Vec::new();
    let mut local_counter = 0usize;

    for e in entries {
        let prov = str_at(e, "provider");
        let arm = str_at(e, "arm");
        let model = str_at(e, "model");
        let is_local = prov == "local" && arm != "hybrid";
        let cost = num_at(e, "/summary/total_cost_usd").unwrap_or(0.0);
        let x = map_x(
            cost,
            if is_local {
                let c = local_counter;
                local_counter += 1;
                c
            } else {
                0
            },
        );
        let y_final = map_y(pass_pct(e, false));
        let color = provider_color(prov, arm);
        let shape = provider_shape(prov, arm);

        if is_local {
            let y_fp = map_y(pass_pct(e, true));
            if (y_fp - y_final).abs() > 2.0 {
                out.push(format!(
                    "<line x1=\"{x:.1}\" y1=\"{y_fp:.1}\" x2=\"{x:.1}\" y2=\"{:.1}\" stroke=\"{}\" stroke-width=\"1.8\" stroke-dasharray=\"3,2\" />",
                    y_final + 6.0,
                    Palette::LOCAL
                ));
                out.push(marker_svg(
                    "hollow-circle",
                    x,
                    y_fp,
                    5.5,
                    color,
                    "#ffffff",
                    1.6,
                ));
                obstacles.push(Obstacle { x, y: y_fp, r: 7.0 });
            }
        }

        let r = if arm == "hybrid" { 9.0 } else { 7.0 };
        obstacles.push(Obstacle {
            x,
            y: y_final,
            r: r + 2.0,
        });
        let bold = arm == "hybrid" || matches!(model, "swift-qwen4" | "qwen4");
        let passed = num_at(e, "/summary/combined/passed").unwrap_or(0.0) as i64;
        let total = num_at(e, "/summary/combined/total").unwrap_or(0.0) as i64;
        let label = format!("{} ({passed}/{total})", short_model_name(e));
        let est_w = (label.len() as f64 * if bold { 7.7 } else { 7.0 } + 14.0).max(52.0);
        let right_crowded = x > w as f64 - pad_right - 275.0;
        let dx = if is_local {
            14.0
        } else if right_crowded {
            -(est_w + 12.0)
        } else {
            12.0
        };
        let dy = if is_local { -20.0 } else { -10.0 };
        items.push(LabelItem {
            x,
            y: y_final,
            text: label,
            bold,
            dx,
            dy,
        });
        markers.push((x, y_final, r, shape, color, arm == "hybrid"));
    }

    if frontier.len() >= 2 {
        let f_pts: Vec<String> = frontier
            .iter()
            .filter_map(|&fi| items.get(fi).map(|p| format!("{:.1},{:.1}", p.x, p.y)))
            .collect();
        out.push(format!(
            "<polyline points=\"{}\" fill=\"none\" stroke=\"#0f172a\" stroke-width=\"2\" stroke-dasharray=\"6,4\" opacity=\"0.55\" />",
            f_pts.join(" ")
        ));
    }

    let placed = place_labels(
        &items,
        Bounds {
            min_x: pad_left + 4.0,
            max_x: w as f64 - pad_right - 4.0,
            min_y: pad_top + 4.0,
            max_y: pad_top + plot_h - 18.0,
        },
        &obstacles,
    );

    for p in &placed {
        let (anchor_x, anchor_y) = if p.x >= p.lx && p.x <= p.lx + p.w {
            (
                p.x.clamp(p.lx + 6.0, p.lx + p.w - 6.0),
                if p.ly > p.y {
                    p.ly - 1.0
                } else {
                    p.ly + p.h + 1.0
                },
            )
        } else {
            (
                if p.lx > p.x {
                    p.lx - 2.0
                } else {
                    p.lx + p.w + 2.0
                },
                p.ly + 9.0,
            )
        };
        if (anchor_x - p.x).hypot(anchor_y - p.y) > 12.0 {
            out.push(format!(
                "<line x1=\"{:.1}\" y1=\"{:.1}\" x2=\"{anchor_x:.1}\" y2=\"{anchor_y:.1}\" stroke=\"#94a3b8\" stroke-width=\"1\" />",
                p.x, p.y
            ));
        }
    }
    for p in &placed {
        let cls = if p.bold { "label" } else { "label-sm" };
        out.push(format!(
            "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{}\" rx=\"3\" fill=\"#ffffff\" fill-opacity=\"0.92\" />",
            p.lx - 2.0,
            p.ly - 1.0,
            p.w + 4.0,
            p.h
        ));
        out.push(format!(
            "<text x=\"{:.1}\" y=\"{:.1}\" class=\"{cls}\">{}</text>",
            p.lx,
            p.ly + 11.5,
            esc(&p.text)
        ));
    }
    for (x, y, r, shape, color, is_hyb) in markers {
        out.push(marker_svg(
            shape,
            x,
            y,
            r,
            color,
            if is_hyb { "#0f172a" } else { "#ffffff" },
            1.8,
        ));
    }
    out.push(format!(
        "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" class=\"axis-title\">Total 20-Task API Spend (USD)</text>",
        pad_left + plot_w / 2.0,
        h - 36
    ));
    out.push(format!(
        "<text x=\"24\" y=\"{}\" text-anchor=\"middle\" transform=\"rotate(-90 24 {})\" class=\"axis-title\">20-Task Pass Rate (%)</text>",
        pad_top + plot_h / 2.0,
        pad_top + plot_h / 2.0
    ));
    let mut lx = 34.0;
    for (label, shape, color) in [
        (
            "Local pass@5 (filled) / pass@1 (hollow)",
            "circle",
            Palette::LOCAL,
        ),
        ("Gemini", "diamond", Palette::GEMINI),
        ("OpenAI", "square", Palette::OPENAI),
        ("Anthropic", "triangle", Palette::ANTHROPIC),
        ("OpenRouter (DeepSeek)", "hexagon", Palette::OPENROUTER),
        ("LocAIlity Hybrid", "star", Palette::HYBRID),
    ] {
        out.push(marker_svg(
            shape,
            lx + 8.0,
            86.0,
            6.0,
            color,
            if shape == "star" {
                "#0f172a"
            } else {
                "#ffffff"
            },
            1.4,
        ));
        out.push(format!(
            "<text x=\"{:.1}\" y=\"90\" class=\"legend\">{}</text>",
            lx + 21.0,
            esc(label)
        ));
        lx += label.len() as f64 * 6.8 + 34.0;
    }
    out.push(format!(
        "<text x=\"32\" y=\"{}\" class=\"footnote\">Dashed line traces the non-dominated Pareto frontier. Local models pay $0 API fees (wall electricity priced at $0.16/kWh USD reference when UPS telemetry is present).</text>",
        h - 12
    ));
    out.push("</svg>".into());
    out.join("\n")
}
