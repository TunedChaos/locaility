// gateway/src/bench/cloud_selftest.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic 12-group self-test suite for `locaility bench cloud --self-test`,
//! covering profiles, pricing, SSE parsing, budget guards, energy windows, and label layout.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::json;

use crate::bench::charts::build_energy_efficiency_chart;
use crate::bench::charts_svg::{place_labels, Bounds, LabelItem, Obstacle};
use crate::bench::cloud::{assert_expected_slot, parse_args};
use crate::bench::cloud_energy::{
    integrate_energy_samples, probe_idle_energy_tare, resolve_bench_cost_per_kwh,
    summarize_run_energy, EnergySample, EnergyTare, TaskEnergyWindow, DEFAULT_BENCH_COST_PER_KWH,
};
use crate::bench::cloud_profiles::{
    map_task_kind, resolve_model_profile, resolve_rates, resolve_task_params, step_down_max_tokens,
    would_exceed_budget, Rates, TaskParamDefaults,
};
use crate::bench::cloud_providers::{
    build_openai_responses_candidates, call_provider, ProviderCallOpts,
};
use crate::bench::task_verify::scrub_verifier_output;

fn req_eq<T: PartialEq + std::fmt::Debug>(actual: T, expected: T, msg: &str) -> Result<(), String> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{msg}: actual={actual:?}, expected={expected:?}"))
    }
}

const ALL_33: &[(&str, &str, f64)] = &[
    ("openrouter", "deepseek/deepseek-v4.1-flash-1214", 0.10),
    ("openrouter", "deepseek/deepseek-v4-flash", 0.18),
    ("openrouter", "deepseek/deepseek-v4.1-flash", 0.24),
    ("openrouter", "deepseek/deepseek-v4.1-flash-1017", 0.30),
    ("openrouter", "deepseek/deepseek-r1-0528", 2.15),
    ("openrouter", "deepseek/deepseek-v4-pro", 1.5217),
    ("gemini", "gemini-3.1-flash-lite", 1.50),
    ("gemini", "gemini-3.5-flash-lite", 2.50),
    ("gemini", "gemini-3.6-flash", 3.75),
    ("gemini", "gemini-3.7-flash", 3.75),
    ("gemini", "gemini-3.8-flash", 4.125),
    ("gemini", "gemini-4-helium", 7.50),
    ("gemini", "gemini-4-hydrogen", 7.50),
    ("gemini", "gemini-3.1-pro-preview", 12.00),
    ("gemini", "gemini-4-neon", 15.00),
    ("gemini", "gemini-4-carbon", 20.00),
    ("gemini", "gemini-4-argon", 20.00),
    ("anthropic", "claude-haiku-5-5", 0.50),
    ("anthropic", "claude-haiku-4-5-20251001", 5.00),
    ("anthropic", "claude-sonnet-5-5", 10.00),
    ("anthropic", "claude-sonnet-5-6", 10.00),
    ("anthropic", "claude-sonnet-4-6", 15.00),
    ("anthropic", "claude-opus-5-5", 20.00),
    ("anthropic", "claude-opus-5-6", 20.00),
    ("anthropic", "claude-opus-4-8", 25.00),
    ("openai", "gpt-5.4-nano", 1.25),
    ("openai", "gpt-5.6-luna", 1.20),
    ("openai", "gpt-5.4-mini", 4.50),
    ("openai", "gpt-5.3-codex", 14.00),
    ("openai", "gpt-5.6-terra", 12.00),
    ("openai", "gpt-5.4", 15.00),
    ("openai", "gpt-5.5", 30.00),
    ("openai", "gpt-5.6-sol", 33.00),
];

fn spawn_one_shot_http(
    status_line: &'static str,
    extra_hdrs: &'static str,
    body: String,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req = [0u8; 4096];
            let _ = stream.read(&mut req);
            let resp = format!(
                "HTTP/1.1 {status_line}\r\n{extra_hdrs}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    format!("http://127.0.0.1:{port}")
}

pub fn run_self_test(repo_root: Option<&Path>, state_dir: &Path) -> Result<(), String> {
    // 1. Merged Layer 0 + Layer 1 profile resolution & specificity
    let helium = resolve_model_profile("gemini-4-helium", "balanced", repo_root, state_dir)
        .ok_or("Expected gemini-4-helium profile")?;
    req_eq(
        helium.reasoning_effort.as_deref(),
        Some("low"),
        "helium effort",
    )?;
    req_eq(helium.max_tokens, Some(8192), "helium max_tokens")?;
    req_eq(
        helium
            .pricing
            .as_ref()
            .and_then(|p| p.get("output_usd_per_1m").and_then(|v| v.as_f64())),
        Some(7.5),
        "helium output price",
    )?;
    let nano = resolve_model_profile("gpt-5.4-nano", "balanced", repo_root, state_dir)
        .ok_or("Expected gpt-5.4-nano profile")?;
    let full54 = resolve_model_profile("gpt-5.4", "balanced", repo_root, state_dir)
        .ok_or("Expected gpt-5.4 profile")?;
    req_eq(
        nano.pricing
            .as_ref()
            .and_then(|p| p.get("output_usd_per_1m").and_then(|v| v.as_f64())),
        Some(1.25),
        "gpt-5.4-nano* must beat gpt-5.4*",
    )?;
    req_eq(
        full54
            .pricing
            .as_ref()
            .and_then(|p| p.get("output_usd_per_1m").and_then(|v| v.as_f64())),
        Some(15.0),
        "gpt-5.4 price",
    )?;

    // 2. Category -> profile task kind mapping & Haiku hard-task override
    req_eq(
        map_task_kind("hard", "coding", "hard-code-glob"),
        "hard",
        "map hard",
    )?;
    req_eq(
        map_task_kind("routine", "coding", "code-semver"),
        "code",
        "map code",
    )?;
    req_eq(
        map_task_kind("routine", "debugging", "debug-offbyone"),
        "code",
        "map debug",
    )?;
    req_eq(
        map_task_kind("routine", "refactoring", "refactor-dedup-linear"),
        "code",
        "map refactor",
    )?;
    req_eq(
        map_task_kind("routine", "review", "review-sql-injection"),
        "security_audit",
        "map sec",
    )?;
    req_eq(
        map_task_kind("routine", "docs", "docs-changelog"),
        "prose",
        "map prose",
    )?;
    let haiku5 = resolve_model_profile("claude-haiku-5-5", "balanced", repo_root, state_dir);
    let haiku_hard = resolve_task_params(
        &TaskParamDefaults {
            max_tokens: 4096,
            max_tokens_explicit: false,
            effort: "none",
            effort_explicit: false,
        },
        haiku5.as_ref(),
        "hard",
        "coding",
        "hard-code-lru-ttl",
    );
    req_eq(
        haiku_hard.max_tokens,
        8192,
        "Haiku 5.5 hard tasks step up to 8192",
    )?;

    // 3. Verified pricing for all 33 target cloud variants
    for &(prov, model, exp_out) in ALL_33 {
        let prof = resolve_model_profile(model, "balanced", repo_root, state_dir);
        let r = resolve_rates(
            prov,
            model,
            None,
            None,
            prof.as_ref().and_then(|p| p.pricing.as_ref()),
            prof.as_ref().map(|p| p.pattern.as_str()).unwrap_or(""),
        );
        if (r.out_rate - exp_out).abs() > 1e-6 {
            return Err(format!(
                "Rate mismatch for {model}: got {}, expected {exp_out}",
                r.out_rate
            ));
        }
    }

    // 4. OpenRouter 402 max_tokens step-down sequence
    req_eq(
        step_down_max_tokens(16384),
        vec![16384, 8192, 4096],
        "stepDown 16384",
    )?;
    req_eq(
        step_down_max_tokens(8192),
        vec![8192, 4096],
        "stepDown 8192",
    )?;
    req_eq(step_down_max_tokens(4096), vec![4096], "stepDown 4096")?;

    // 5. Pre-call worst-case $10.00 budget reservation guard
    let hi_rates = Rates {
        in_rate: 5.5,
        out_rate: 33.0,
        cached_in: 0.55,
    };
    req_eq(
        would_exceed_budget(9.85, 10.0, 1800, 12288, hi_rates).0,
        true,
        "budget halt",
    )?;
    req_eq(
        would_exceed_budget(9.50, 10.0, 1800, 12288, hi_rates).0,
        false,
        "budget allow",
    )?;

    // 6. 2D scatter label relaxation on dense 100%-band cluster
    let bounds = Bounds {
        min_x: 320.0,
        max_x: 1310.0,
        min_y: 136.0,
        max_y: 880.0,
    };
    let dense: Vec<LabelItem> = (0..14)
        .map(|idx| LabelItem {
            x: 420.0 + idx as f64 * 44.0,
            y: 182.0 + (idx % 2) as f64 * 18.0,
            text: format!("model-variant-{} (20/20)", idx + 1),
            bold: false,
            dx: 10.0,
            dy: -8.0,
        })
        .collect();
    let obs: Vec<Obstacle> = dense
        .iter()
        .map(|d| Obstacle {
            x: d.x,
            y: d.y,
            r: 9.0,
        })
        .collect();
    let placed = place_labels(&dense, bounds, &obs);
    for i in 0..placed.len() {
        for j in (i + 1)..placed.len() {
            let (a, b) = (&placed[i], &placed[j]);
            let ox = (a.lx + a.w).min(b.lx + b.w) - a.lx.max(b.lx);
            let oy = (a.ly + a.h).min(b.ly + b.h) - a.ly.max(b.ly);
            if ox > 1.0 && oy > 1.0 {
                return Err(format!("Labels {i} and {j} overlap (ox={ox}, oy={oy})"));
            }
        }
    }

    // 7. OpenAI /v1/responses candidate builder
    let rc = build_openai_responses_candidates(
        "gpt-5.3-codex",
        &[json!({"role": "user", "content": "hi"})],
        8192,
        "medium",
    );
    req_eq(
        rc[0].1["max_output_tokens"].as_u64(),
        Some(8192),
        "responses max_output_tokens",
    )?;
    req_eq(
        rc[0].1["reasoning"]["effort"].as_str(),
        Some("medium"),
        "responses effort",
    )?;
    req_eq(rc[0].1["stream"].as_bool(), Some(true), "responses stream")?;

    // 8. Error-path regression: non-200 on Gemini surfaces HTTP status cleanly
    let gem_url = spawn_one_shot_http(
        "404 Not Found",
        "Content-Type: text/plain\r\n",
        "model not found".into(),
    );
    let prev_gem = std::env::var("GEMINI_API_KEY").ok();
    std::env::set_var("GEMINI_API_KEY", "test-dummy");
    let gem_err = call_provider(&ProviderCallOpts {
        provider: "gemini",
        gateway_url: "",
        gemini_base_url: Some(&gem_url),
        model: "gemini-nonexistent",
        messages: &[json!({"role": "user", "content": "x"})],
        max_tokens: 64,
        effort: "low",
        task_id: "err-check",
        profile_header: "off",
        task_kind: "",
    });
    match prev_gem {
        Some(v) => std::env::set_var("GEMINI_API_KEY", v),
        None => std::env::remove_var("GEMINI_API_KEY"),
    }
    let err_msg = gem_err.expect_err("expected Gemini 404 error");
    if !err_msg.contains("HTTP 404: model not found") {
        return Err(format!("unexpected Gemini error string: {err_msg}"));
    }

    // 9. Standalone Layer-0-only fallback (no Layer 1 dist/ or synced cache)
    let empty_state =
        std::env::temp_dir().join(format!("locaility-l0-test-{}", std::process::id()));
    let prev_bundle = std::env::var("LOCAILITY_PROFILES_BUNDLE").ok();
    std::env::set_var("LOCAILITY_PROFILES_BUNDLE", "/nonexistent-bundle.json");
    let l0_res = (|| -> Result<(), String> {
        let l0_helium = resolve_model_profile("gemini-4-helium", "balanced", None, &empty_state)
            .ok_or("Layer 0 embedded profiles must resolve gemini-4-helium standalone")?;
        req_eq(l0_helium.max_tokens, Some(8192), "l0 helium max_tokens")?;
        for &(prov, model, exp_out) in ALL_33 {
            let prof = resolve_model_profile(model, "balanced", None, &empty_state);
            let r = resolve_rates(
                prov,
                model,
                None,
                None,
                prof.as_ref().and_then(|p| p.pricing.as_ref()),
                prof.as_ref().map(|p| p.pattern.as_str()).unwrap_or(""),
            );
            if (r.out_rate - exp_out).abs() > 1e-6 {
                return Err(format!(
                    "Layer-0 rate mismatch for {model}: got {}",
                    r.out_rate
                ));
            }
        }
        let l0_qwen4b = resolve_model_profile("qwen3-4b", "balanced", None, &empty_state)
            .ok_or("Layer-0 qwen3-4b missing")?;
        req_eq(
            l0_qwen4b.thinking_model,
            Some(true),
            "qwen3-4b thinking_model",
        )?;
        req_eq(l0_qwen4b.max_tokens, Some(4096), "qwen3-4b max_tokens")?;
        let q4_code = resolve_task_params(
            &TaskParamDefaults {
                max_tokens: 4096,
                max_tokens_explicit: false,
                effort: "none",
                effort_explicit: false,
            },
            Some(&l0_qwen4b),
            "routine",
            "coding",
            "code-semver",
        );
        req_eq(q4_code.max_tokens, 6144, "qwen3-4b code max_tokens")?;
        let l0_qwen14b = resolve_model_profile("qwen3-14b", "balanced", None, &empty_state)
            .ok_or("Layer-0 qwen3-14b missing")?;
        req_eq(
            l0_qwen14b.thinking_model,
            Some(true),
            "qwen3-14b thinking_model",
        )?;
        req_eq(l0_qwen14b.max_tokens, Some(6144), "qwen3-14b max_tokens")?;
        Ok(())
    })();
    match prev_bundle {
        Some(v) => std::env::set_var("LOCAILITY_PROFILES_BUNDLE", v),
        None => std::env::remove_var("LOCAILITY_PROFILES_BUNDLE"),
    }
    l0_res?;

    // 10. Report Section 4 Hard Matrix TRUNC/FAIL parity when checkout file exists
    if let Some(root) = repo_root {
        let md_path = root.join("docs/benchmarks/cloud-comparison-v0.11.md");
        if let Ok(md) = fs::read_to_string(md_path) {
            for needle in [
                "| `gemini-4-carbon` | FAIL | FAIL |",
                "| `gemini-3.5-flash-lite` | FAIL | FAIL |",
                "| `claude-haiku-4-5-20251001` | FAIL | FAIL |",
                "| `qwen3-0.6b` (local `slot1`) | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | FAIL |",
                "| `qwen3-0.6b` (LAN `worker-gpu`) | TRUNC | TRUNC | TRUNC | TRUNC | TRUNC | FAIL | FAIL | FAIL |",
            ] {
                if !md.contains(needle) {
                    return Err(format!("cloud-comparison-v0.11.md missing '{needle}'"));
                }
            }
        }
    }

    // 11. Local X-LOCAILITY-Slot capture, --expect-slot enforcement, --label-tag, and path scrub
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":2}}\n\n",
        "data: [DONE]\n\n"
    )
    .to_string();
    let local_url = spawn_one_shot_http(
        "200 OK",
        "Content-Type: text/event-stream\r\nX-LOCAILITY-Slot: worker-gpu\r\nX-LOCAILITY-Queue-Ms: 4\r\n",
        sse_body,
    );
    let local_res = call_provider(&ProviderCallOpts {
        provider: "local",
        gateway_url: &local_url,
        gemini_base_url: None,
        model: "qwen3-0.6b",
        messages: &[json!({"role": "user", "content": "hi"})],
        max_tokens: 16,
        effort: "none",
        task_id: "slot-check",
        profile_header: "off",
        task_kind: "",
    })?;
    req_eq(
        local_res.served_slot.as_deref(),
        Some("worker-gpu"),
        "served_slot capture",
    )?;
    req_eq(local_res.queue_ms, 4, "queue_ms capture")?;

    let args: Vec<String> = [
        "--arm",
        "local",
        "--model",
        "qwen3-0.6b",
        "--expect-slot",
        "worker-gpu",
        "--label-tag",
        "LAN worker",
        "--cost-per-kwh",
        "0.16",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let parsed = parse_args(&args, repo_root, state_dir)?.ok_or("expected parsed cfg")?;
    req_eq(parsed.expect_slot.as_str(), "worker-gpu", "expect_slot arg")?;
    req_eq(parsed.label_tag.as_str(), "LAN worker", "label_tag arg")?;
    req_eq(parsed.cost_per_kwh, Some(0.16), "cost_per_kwh arg")?;
    assert_expected_slot("worker-gpu", Some("worker-gpu"))?;
    assert_expected_slot("", Some("slot1"))?;
    if assert_expected_slot("worker-gpu", Some("slot1")).is_ok() {
        return Err("assert_expected_slot must reject mismatched slot".into());
    }
    let sample_path = format!(
        "{}/alice/.rustup/lib.rs /tmp/locaility-bench-cloud-q194yJ/s.rs",
        "/home"
    );
    req_eq(
        scrub_verifier_output(&sample_path),
        "<home>/.rustup/lib.rs <bench-tmp>/s.rs".to_string(),
        "scrubVerifierOutput",
    )?;

    // 12. 1 Hz auto-tared UPS benchmark energy window & chart rendering
    req_eq(DEFAULT_BENCH_COST_PER_KWH, 0.16, "default $/kWh")?;
    req_eq(
        resolve_bench_cost_per_kwh(None, None),
        (0.16, "default_reference_usd"),
        "default kwh",
    )?;
    req_eq(
        resolve_bench_cost_per_kwh(None, Some(0.22)),
        (0.22, "gateway_config"),
        "gw kwh",
    )?;
    req_eq(
        resolve_bench_cost_per_kwh(Some(0.0), Some(0.22)),
        (0.0, "cli_override"),
        "zero kwh",
    )?;

    let integ = integrate_energy_samples(
        EnergyTare {
            wall_w: Some(150.0),
        },
        &[
            EnergySample {
                ts_ms: 1000.0,
                wall_w: Some(450.0),
                gpu_w: Some(250.0),
                cpu_w: Some(55.0),
                cost_per_kwh: None,
            },
            EnergySample {
                ts_ms: 2000.0,
                wall_w: Some(450.0),
                gpu_w: Some(250.0),
                cpu_w: Some(55.0),
                cost_per_kwh: None,
            },
            EnergySample {
                ts_ms: 4000.0,
                wall_w: Some(450.0),
                gpu_w: Some(250.0),
                cpu_w: Some(55.0),
                cost_per_kwh: None,
            },
        ],
        180,
        None,
    )
    .ok_or("expected integrated energy")?;
    req_eq(integ.mean_wall_w, 450.0, "mean_wall_w")?;
    req_eq(integ.active_wall_w, 300.0, "active_wall_w")?;
    req_eq(integ.wall_joules, 1350.0, "wall_joules")?;
    req_eq(integ.active_wall_joules, 900.0, "active_wall_joules")?;
    if integ.wall_wh < integ.active_wall_wh {
        return Err("expected wall_wh >= active_wall_wh".into());
    }
    req_eq(integ.joules_per_token, Some(5.0), "joules_per_token")?;
    req_eq(
        integ.electricity_cost_usd,
        Some(0.00004),
        "default $0.16/kWh elec usd",
    )?;

    let energy_listener = TcpListener::bind("127.0.0.1:0").expect("bind energy mock");
    let energy_port = energy_listener.local_addr().unwrap().port();
    let tick = Arc::new(AtomicUsize::new(0));
    let tick_bg = Arc::clone(&tick);
    thread::spawn(move || {
        for _ in 0..8 {
            let Ok((mut stream, _)) = energy_listener.accept() else {
                break;
            };
            let mut req = [0u8; 2048];
            let _ = stream.read(&mut req);
            let t = tick_bg.fetch_add(1, Ordering::SeqCst) + 1;
            let wall = if t <= 2 { 140.0 } else { 420.0 };
            let body = json!({
                "node": "local",
                "ts_ms": (t as u64) * 1000,
                "wall_w": wall,
                "gpu_w": wall - 100.0,
                "cpu_w": 40.0,
                "cost_per_kwh": 0.16,
                "currency": "USD",
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    let energy_gw = format!("http://127.0.0.1:{energy_port}");
    let tare_info = probe_idle_energy_tare(&energy_gw, "local", 2, 1);
    req_eq(tare_info.tare.wall_w, Some(140.0), "probed idle tare")?;
    let win = TaskEnergyWindow::start(&energy_gw, "local", tare_info.tare, Some(0.16), 5, true);
    thread::sleep(Duration::from_millis(15));
    let task_en = win.finish(140).ok_or("expected window task energy")?;
    req_eq(task_en.active_wall_w, 280.0, "window active_wall_w")?;
    let rollup = summarize_run_energy(&[task_en], tare_info.tare, 140, None, None);
    req_eq(
        rollup.get("idle_wall_w").and_then(|v| v.as_f64()),
        Some(140.0),
        "rollup idle_wall_w",
    )?;

    let svg = build_energy_efficiency_chart(&[json!({
        "arm": "local",
        "provider": "local",
        "model": "qwen4",
        "summary": {
            "combined": {"passed": 19, "total": 20, "first_pass_passed": 18},
            "wall_wh": 1.85,
            "active_wall_wh": 1.12,
            "joules_per_token": 2.35,
        }
    })])
    .ok_or("expected energy SVG")?;
    if !svg.contains("Measured Wall Energy") || !svg.contains("J/tok") {
        return Err("energy SVG missing expected labels".into());
    }

    println!("bench-cloud --self-test: ALL 12 TEST GROUPS PASSED");
    Ok(())
}
