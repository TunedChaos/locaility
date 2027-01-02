// crates/locaility-cli/src/bench/charts_svg.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared SVG primitives, color palette, collision-aware 2D scatter label
//! placement, and `rsvg-convert` PNG rendering helpers for `locaility bench charts`.

use std::f64::consts::PI;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

pub struct Palette;

impl Palette {
    pub const BG: &'static str = "#ffffff";
    pub const PANEL: &'static str = "#f8fafc";
    pub const LOCAL_BAND: &'static str = "#ecfdf5";
    pub const GRID: &'static str = "#e2e8f0";
    pub const AXIS: &'static str = "#64748b";
    pub const MUTED: &'static str = "#475569";
    pub const LOCAL: &'static str = "#059669";
    pub const LOCAL_LIGHT: &'static str = "#6ee7b7";
    pub const GEMINI: &'static str = "#2563eb";
    pub const OPENAI: &'static str = "#7c3aed";
    pub const ANTHROPIC: &'static str = "#ea580c";
    pub const OPENROUTER: &'static str = "#0891b2";
    pub const HYBRID: &'static str = "#d97706";
    pub const ROUTINE: &'static str = "#0284c7";
    pub const VISIBLE: &'static str = "#334155";
    pub const THINKING: &'static str = "#f59e0b";
}

pub fn provider_color(provider: &str, arm: &str) -> &'static str {
    if arm == "hybrid" {
        return Palette::HYBRID;
    }
    match provider {
        "local" => Palette::LOCAL,
        "gemini" => Palette::GEMINI,
        "openai" => Palette::OPENAI,
        "anthropic" => Palette::ANTHROPIC,
        "openrouter" => Palette::OPENROUTER,
        _ => Palette::MUTED,
    }
}

pub fn provider_shape(provider: &str, arm: &str) -> &'static str {
    if arm == "hybrid" {
        return "star";
    }
    match provider {
        "local" => "circle",
        "gemini" => "diamond",
        "openai" => "square",
        "anthropic" => "triangle",
        "openrouter" => "hexagon",
        _ => "circle",
    }
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn fmt_usd(v: f64) -> String {
    if v <= 0.0 {
        return "$0.00".into();
    }
    if v < 0.01 {
        return format!("${v:.4}");
    }
    if v < 0.1 {
        return format!("${v:.3}");
    }
    format!("${v:.2}")
}

pub fn fmt_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.1}s", ms / 1000.0)
    } else {
        format!("{}ms", ms.round() as i64)
    }
}

pub fn fmt_tok(n: f64) -> String {
    if n >= 1000.0 {
        format!("{:.1}K", n / 1000.0)
    } else {
        format!("{}", n.round() as i64)
    }
}

pub fn short_model_name(entry: &Value) -> String {
    let arm = entry.get("arm").and_then(Value::as_str).unwrap_or("");
    let model = entry.get("model").and_then(Value::as_str).unwrap_or("");
    if arm == "hybrid" {
        let esc_m = entry
            .get("escalate_model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("cloud")
            .replace("-preview", "");
        let target = esc_m.strip_prefix("claude-").unwrap_or(&esc_m);
        return format!("Hybrid ({model} + {target})");
    }
    let no_prev = model.replace("-preview", "");
    let base = no_prev.strip_prefix("deepseek/").unwrap_or(&no_prev);
    if let Some(tag) = entry
        .get("label_tag")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return format!("{base} ({tag})");
    }
    let provider = entry.get("provider").and_then(Value::as_str).unwrap_or("");
    let eff = entry
        .get("effort_effective")
        .or_else(|| entry.get("effort_requested"))
        .or_else(|| entry.get("reasoning_effort"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if matches!(provider, "gemini" | "openrouter") && !eff.is_empty() && eff != "default" {
        let tag = if eff == "medium" { "med" } else { eff };
        return format!("{base} ({tag})");
    }
    base.to_string()
}

pub fn svg_open(width: usize, height: usize, title: &str, subtitle: &str) -> String {
    [
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">"
        ),
        "<style>".into(),
        "  text { font-family: \"DejaVu Sans\", \"Liberation Sans\", Arial, sans-serif; }".into(),
        "  .title { font-size: 21px; font-weight: 700; fill: #0f172a; }".into(),
        "  .subtitle { font-size: 13px; fill: #475569; }".into(),
        "  .axis-title { font-size: 13px; font-weight: 600; fill: #334155; }".into(),
        "  .tick { font-size: 11.5px; fill: #475569; }".into(),
        "  .label { font-size: 11.5px; font-weight: 600; fill: #0f172a; }".into(),
        "  .label-sm { font-size: 11px; fill: #334155; }".into(),
        "  .legend { font-size: 12px; fill: #1e293b; }".into(),
        "  .footnote { font-size: 11px; fill: #64748b; }".into(),
        "</style>".into(),
        format!(
            "<rect x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\" fill=\"{}\" rx=\"10\" />",
            Palette::BG
        ),
        format!("<text x=\"32\" y=\"38\" class=\"title\">{}</text>", esc(title)),
        format!(
            "<text x=\"32\" y=\"60\" class=\"subtitle\">{}</text>",
            esc(subtitle)
        ),
    ]
    .join("\n")
}

pub fn marker_svg(
    shape: &str,
    cx: f64,
    cy: f64,
    r: f64,
    fill: &str,
    stroke: &str,
    sw: f64,
) -> String {
    match shape {
        "diamond" => {
            let d = r * 1.15;
            format!(
                "<polygon points=\"{cx:.1},{:.1} {:.1},{cy:.1} {cx:.1},{:.1} {:.1},{cy:.1}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{sw}\" />",
                cy - d,
                cx + d,
                cy + d,
                cx - d
            )
        }
        "square" => {
            let s = r * 1.7;
            format!(
                "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{s:.1}\" height=\"{s:.1}\" rx=\"2\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{sw}\" />",
                cx - s / 2.0,
                cy - s / 2.0
            )
        }
        "triangle" => {
            let h = r * 1.25;
            format!(
                "<polygon points=\"{cx:.1},{:.1} {:.1},{:.1} {:.1},{:.1}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{sw}\" />",
                cy - h,
                cx + h,
                cy + h * 0.85,
                cx - h,
                cy + h * 0.85
            )
        }
        "hexagon" => {
            let mut pts = Vec::with_capacity(6);
            for i in 0..6 {
                let ang = (i as f64 * PI) / 3.0 - PI / 6.0;
                let rad = r * 1.15;
                pts.push(format!("{:.1},{:.1}", cx + ang.cos() * rad, cy + ang.sin() * rad));
            }
            format!(
                "<polygon points=\"{}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{sw}\" />",
                pts.join(" ")
            )
        }
        "star" => {
            let mut pts = Vec::with_capacity(10);
            for i in 0..10 {
                let ang = -PI / 2.0 + (i as f64 * PI) / 5.0;
                let rad = if i % 2 == 0 { r * 1.45 } else { r * 0.65 };
                pts.push(format!("{:.1},{:.1}", cx + ang.cos() * rad, cy + ang.sin() * rad));
            }
            format!(
                "<polygon points=\"{}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{sw}\" />",
                pts.join(" ")
            )
        }
        "hollow-circle" => format!(
            "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"{r}\" fill=\"#ffffff\" stroke=\"{fill}\" stroke-width=\"2.4\" />"
        ),
        _ => format!(
            "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"{r}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{sw}\" />"
        ),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Bounds {
    pub min_x: f64,
    pub max_x: f64,
    pub min_y: f64,
    pub max_y: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct Obstacle {
    pub x: f64,
    pub y: f64,
    pub r: f64,
}

#[derive(Debug, Clone)]
pub struct LabelItem {
    pub x: f64,
    pub y: f64,
    pub text: String,
    pub bold: bool,
    pub dx: f64,
    pub dy: f64,
}

#[derive(Debug, Clone)]
pub struct PlacedLabel {
    pub x: f64,
    pub y: f64,
    pub text: String,
    pub bold: bool,
    pub w: f64,
    pub h: f64,
    pub lx: f64,
    pub ly: f64,
}

/// Iterative 2D label relaxation preventing overlapping scatter labels and markers.
pub fn place_labels(
    items: &[LabelItem],
    bounds: Bounds,
    obstacles: &[Obstacle],
) -> Vec<PlacedLabel> {
    let mut placed: Vec<PlacedLabel> = items
        .iter()
        .map(|it| {
            let char_w = if it.bold { 7.7 } else { 7.05 };
            let w = (it.text.len() as f64 * char_w + 14.0).max(52.0);
            let h = 18.0;
            let lx = (it.x + it.dx).clamp(bounds.min_x, bounds.max_x - w);
            let ly = (it.y + it.dy).clamp(bounds.min_y, bounds.max_y - h);
            PlacedLabel {
                x: it.x,
                y: it.y,
                text: it.text.clone(),
                bold: it.bold,
                w,
                h,
                lx,
                ly,
            }
        })
        .collect();

    for _ in 0..720 {
        let mut moved = false;
        let len = placed.len();
        for i in 0..len {
            for j in (i + 1)..len {
                let (left, right) = placed.split_at_mut(j);
                let a = &mut left[i];
                let b = &mut right[0];
                let ox = (a.lx + a.w).min(b.lx + b.w) - a.lx.max(b.lx);
                let oy = (a.ly + a.h).min(b.ly + b.h) - a.ly.max(b.ly);
                if ox > -6.0 && oy > -4.0 {
                    let (acx, bcx) = (a.lx + a.w / 2.0, b.lx + b.w / 2.0);
                    let (acy, bcy) = (a.ly + a.h / 2.0, b.ly + b.h / 2.0);
                    if ox + 4.0 < oy {
                        let push_x = (ox + 7.0) / 2.0;
                        let a_left = acx < bcx || ((acx - bcx).abs() < 0.5 && i < j);
                        if a_left && a.lx <= bounds.min_x + 2.0 {
                            b.lx += ox + 7.0;
                        } else if !a_left && b.lx <= bounds.min_x + 2.0 {
                            a.lx += ox + 7.0;
                        } else if !a_left && a.lx + a.w >= bounds.max_x - 2.0 {
                            b.lx -= ox + 7.0;
                        } else if a_left && b.lx + b.w >= bounds.max_x - 2.0 {
                            a.lx -= ox + 7.0;
                        } else if a_left {
                            a.lx -= push_x;
                            b.lx += push_x;
                        } else {
                            a.lx += push_x;
                            b.lx -= push_x;
                        }
                    } else {
                        let push_y = (oy + 6.0) / 2.0;
                        let a_top = acy < bcy || ((acy - bcy).abs() < 0.5 && i < j);
                        if a_top && a.ly <= bounds.min_y + 2.0 {
                            b.ly += oy + 6.0;
                        } else if !a_top && b.ly <= bounds.min_y + 2.0 {
                            a.ly += oy + 6.0;
                        } else if !a_top && a.ly + a.h >= bounds.max_y - 2.0 {
                            b.ly -= oy + 6.0;
                        } else if a_top && b.ly + b.h >= bounds.max_y - 2.0 {
                            a.ly -= oy + 6.0;
                        } else if a_top {
                            a.ly -= push_y;
                            b.ly += push_y;
                        } else {
                            a.ly += push_y;
                            b.ly -= push_y;
                        }
                        let nudge_x = ((ox + 6.0) / 4.0).min(12.0);
                        if acx <= bcx {
                            a.lx -= nudge_x;
                            b.lx += nudge_x;
                        } else {
                            a.lx += nudge_x;
                            b.lx -= nudge_x;
                        }
                    }
                    moved = true;
                }
            }
        }
        for p in &mut placed {
            for ob in obstacles {
                let ox = (p.lx + p.w).min(ob.x + ob.r + 4.0) - p.lx.max(ob.x - ob.r - 4.0);
                let oy = (p.ly + p.h).min(ob.y + ob.r + 4.0) - p.ly.max(ob.y - ob.r - 4.0);
                if ox > 0.0 && oy > 0.0 {
                    if oy <= ox {
                        if p.ly + p.h / 2.0 >= ob.y {
                            p.ly += oy + 3.0;
                        } else {
                            p.ly -= oy + 3.0;
                        }
                    } else {
                        let shift = (ox + 3.0).min(16.0);
                        if p.lx + p.w / 2.0 >= ob.x {
                            p.lx += shift;
                        } else {
                            p.lx -= shift;
                        }
                    }
                    moved = true;
                }
            }
            p.lx = p.lx.clamp(bounds.min_x, bounds.max_x - p.w);
            p.ly = p.ly.clamp(bounds.min_y, bounds.max_y - p.h);
        }
        if !moved {
            break;
        }
    }
    placed
}

pub fn render_svg_to_png(
    svg_content: &str,
    png_path: &Path,
    scale: u32,
    svg_only: bool,
) -> Result<(), String> {
    if let Some(parent) = png_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    if svg_only {
        let svg_dest = png_path.with_extension("svg");
        return fs::write(&svg_dest, svg_content)
            .map_err(|e| format!("cannot write {}: {e}", svg_dest.display()));
    }
    let tmp_svg = png_path.with_extension("png.tmp.svg");
    fs::write(&tmp_svg, svg_content)
        .map_err(|e| format!("cannot write {}: {e}", tmp_svg.display()))?;
    let res = Command::new("rsvg-convert")
        .args(["-z", &scale.to_string(), "-o"])
        .arg(png_path)
        .arg(&tmp_svg)
        .output();
    let _ = fs::remove_file(&tmp_svg);
    match res {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => Err(format!(
            "rsvg-convert failed for {}: {}",
            png_path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(e) => Err(format!(
            "rsvg-convert not available ({e}); install librsvg or pass --svg-only"
        )),
    }
}
