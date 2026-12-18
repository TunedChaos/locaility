// gateway/src/planner.rs
//! Install-time capacity planner matching src/locaility/planner.py.

use serde::Serialize;

use crate::config::SlotConfig;
use crate::hardware::{budgets, choose_profile, HardwareInfo};

pub const DEFAULT_CONTEXT: usize = 32768;
pub const OVERHEAD_GIB: f64 = 1.0;
pub const OVERHEAD_FRACTION: f64 = 0.05;
const KV_BASE_MIB_PER_TOKEN: f64 = 0.0625;
const KV_MIB_PER_TOKEN_PER_B: f64 = 0.0035;

const SIZE_STEPS: &[f64] = &[
    0.5, 1.0, 1.5, 3.0, 4.0, 7.0, 8.0, 12.0, 14.0, 24.0, 27.0, 32.0, 35.0, 49.0, 70.0, 72.0, 110.0,
    123.0, 235.0, 405.0, 480.0, 671.0,
];

#[derive(Debug, Clone, Serialize)]
pub struct QuantExample {
    pub quant: String,
    pub bits_per_weight: f64,
    pub max_params_b: f64,
    pub example_size_b: serde_json::Value,
    pub est_memory_gib: f64,
    #[serde(skip)]
    pub raw_size_b: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LayoutOption {
    pub id: String,
    pub name: String,
    pub slots: usize,
    pub slot_memory_gib: f64,
    pub tensor_parallel_size: usize,
    pub max_concurrency: usize,
    pub context: usize,
    pub runtime: String,
    pub profile: String,
    pub examples: Vec<QuantExample>,
    pub summary: String,
    pub notes: Vec<String>,
    pub recommended: bool,
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn size_value(v: f64) -> serde_json::Value {
    if (v.fract()).abs() < 1e-9 {
        serde_json::json!(v as u64)
    } else {
        serde_json::json!(v)
    }
}

fn size_str(v: f64) -> String {
    if (v.fract()).abs() < 1e-9 {
        format!("{}", v as u64)
    } else {
        format!("{v}")
    }
}

pub fn profile_runtime(profile: &str) -> &'static str {
    match profile {
        "multi-gpu" => "vllm",
        "mlx-apple" => "mlx",
        _ => "llamacpp",
    }
}

fn quants(runtime: &str) -> &'static [(&'static str, f64)] {
    match runtime {
        "vllm" | "sglang" => &[("BF16", 16.0), ("FP8", 8.0), ("INT4 (AWQ or GPTQ)", 4.25)],
        "mlx" => &[("8bit", 8.5), ("6bit", 6.5), ("4bit", 4.5)],
        _ => &[
            ("Q8_0", 8.5),
            ("Q6_K", 6.6),
            ("Q5_K_M", 5.7),
            ("Q4_K_M", 4.85),
            ("IQ3_XS", 3.3),
        ],
    }
}

fn kv_factor(runtime: &str) -> f64 {
    if runtime == "llamacpp" {
        0.5
    } else {
        1.0
    }
}

fn concurrency(runtime: &str) -> usize {
    match runtime {
        "vllm" | "sglang" => 8,
        _ => 1,
    }
}

pub fn weight_gib(params_b: f64, bpw: f64) -> f64 {
    params_b * 1e9 * bpw / 8.0 / (1u64 << 30) as f64
}

pub fn kv_gib(params_b: f64, context: usize, kvf: f64) -> f64 {
    let mib = (context as f64) * (KV_BASE_MIB_PER_TOKEN + KV_MIB_PER_TOKEN_PER_B * params_b);
    mib * kvf / 1024.0
}

pub fn model_memory_gib(params_b: f64, bpw: f64, context: usize, kvf: f64) -> f64 {
    let weights = weight_gib(params_b, bpw);
    weights * (1.0 + OVERHEAD_FRACTION) + OVERHEAD_GIB + kv_gib(params_b, context, kvf)
}

pub fn max_params_b(budget_gib: f64, bpw: f64, context: usize, kvf: f64) -> f64 {
    let per_b = 1e9 * bpw / 8.0 / (1u64 << 30) as f64 * (1.0 + OVERHEAD_FRACTION)
        + (context as f64) * KV_MIB_PER_TOKEN_PER_B * kvf / 1024.0;
    let fixed = OVERHEAD_GIB + (context as f64) * KV_BASE_MIB_PER_TOKEN * kvf / 1024.0;
    ((budget_gib - fixed) / per_b).max(0.0)
}

pub fn nice_size(params_b: f64) -> f64 {
    let mut size = 0.0;
    for &step in SIZE_STEPS {
        if step <= params_b {
            size = step;
        }
    }
    size
}

fn option_name(profile: &str, slots: usize) -> String {
    if profile == "multi-gpu" {
        return String::new();
    }
    match slots {
        1 => "1 large model".to_string(),
        2 => "2 medium models".to_string(),
        n => format!("{n} small models"),
    }
}

fn first_max_example(examples: &[QuantExample]) -> &QuantExample {
    let mut best = &examples[0];
    for ex in &examples[1..] {
        if ex.raw_size_b > best.raw_size_b {
            best = ex;
        }
    }
    best
}

fn summary(slots: usize, slot_memory: f64, context: usize, examples: &[QuantExample]) -> String {
    let biggest = first_max_example(examples);
    let best_quality = &examples[0];
    let slot_word = if slots == 1 { "slot" } else { "slots" };
    let mut text = format!(
        "{slots} {slot_word} x {slot_memory:.1} GiB: up to about {}B at {}",
        size_str(biggest.raw_size_b),
        biggest.quant
    );
    if !std::ptr::eq(best_quality, biggest) {
        text.push_str(&format!(
            " or {}B at {}",
            size_str(best_quality.raw_size_b),
            best_quality.quant
        ));
    }
    format!("{text}, {}K context", context / 1024)
}

fn slot_counts(profile: &str, gpu_count: usize) -> Vec<usize> {
    if profile == "multi-gpu" {
        [1usize, 2, 4, 8, 16]
            .into_iter()
            .filter(|&n| n <= gpu_count && gpu_count.is_multiple_of(n))
            .collect()
    } else {
        vec![1, 2, 3, 4]
    }
}

pub fn plan_layouts(
    info: &HardwareInfo,
    profile_opt: Option<&str>,
    context: usize,
) -> Vec<LayoutOption> {
    let chosen;
    let profile = match profile_opt {
        Some(p) => p,
        None => {
            chosen = choose_profile(info).0;
            &chosen
        }
    };
    let bud = budgets(info, profile);
    let runtime = profile_runtime(profile);
    let kvf = kv_factor(runtime);
    let conc = concurrency(runtime);

    let mut options = Vec::new();
    for n in slot_counts(profile, bud.gpu_count) {
        let (tp, slot_memory) = if profile == "multi-gpu" {
            let tp = bud.gpu_count / n;
            (
                tp,
                bud.memory_budget_gib * (tp as f64) / (bud.gpu_count as f64),
            )
        } else {
            (1, bud.memory_budget_gib / (n as f64))
        };

        let mut examples = Vec::new();
        for &(quant, bpw) in quants(runtime) {
            let params = max_params_b(slot_memory, bpw, context, kvf);
            let size = nice_size(params);
            if size <= 0.0 {
                continue;
            }
            examples.push(QuantExample {
                quant: quant.to_string(),
                bits_per_weight: bpw,
                max_params_b: round1(params),
                example_size_b: size_value(size),
                est_memory_gib: round1(model_memory_gib(size, bpw, context, kvf)),
                raw_size_b: size,
            });
        }
        if examples.is_empty() {
            continue;
        }
        let name = if profile == "multi-gpu" {
            format!("{n} model(s) x {tp} GPU(s) each")
        } else {
            option_name(profile, n)
        };
        let mut notes = Vec::new();
        if profile == "cpu" {
            notes.push(
                "CPU inference is slow; models above about 14B will be very slow.".to_string(),
            );
        }
        let biggest = first_max_example(&examples);
        let needed = (n as f64) * weight_gib(biggest.raw_size_b, biggest.bits_per_weight);
        if needed > bud.disk_budget_gib {
            notes.push(format!(
                "Storing the largest example ({}B at {}) in all {n} slots needs about {needed:.0} GiB of disk, above the {:.0} GiB disk budget.",
                size_str(biggest.raw_size_b),
                biggest.quant,
                bud.disk_budget_gib
            ));
        }

        let sum = summary(n, slot_memory, context, &examples);
        options.push(LayoutOption {
            id: n.to_string(),
            name,
            slots: n,
            slot_memory_gib: round1(slot_memory),
            tensor_parallel_size: tp,
            max_concurrency: conc,
            context,
            runtime: runtime.to_string(),
            profile: profile.to_string(),
            examples,
            summary: sum,
            notes,
            recommended: n == 1,
        });
    }
    options
}

pub fn default_roles(n: usize) -> Vec<String> {
    let base = ["general", "code", "small", "embeddings"];
    let mut roles: Vec<String> = base
        .iter()
        .take(n.min(4))
        .map(|s| (*s).to_string())
        .collect();
    while roles.len() < n {
        roles.push(format!("extra{}", roles.len() + 1));
    }
    roles
}

pub fn build_slots(option: &LayoutOption) -> Vec<SlotConfig> {
    default_roles(option.slots)
        .into_iter()
        .enumerate()
        .map(|(i, role)| SlotConfig {
            name: format!("slot{}", i + 1),
            role,
            memory_gib: option.slot_memory_gib,
            max_concurrency: option.max_concurrency,
            tensor_parallel_size: option.tensor_parallel_size,
            ..SlotConfig::default()
        })
        .collect()
}

pub fn choose_layout<'a>(
    options: &'a [LayoutOption],
    answer: &str,
) -> Result<&'a LayoutOption, String> {
    let trimmed = answer.trim();
    if let Some(o) = options.iter().find(|o| o.id == trimmed) {
        return Ok(o);
    }
    let lowered = trimmed.to_ascii_lowercase();
    if let Some(o) = options
        .iter()
        .find(|o| o.name.to_ascii_lowercase() == lowered)
    {
        return Ok(o);
    }
    let valid: Vec<&str> = options.iter().map(|o| o.id.as_str()).collect();
    Err(format!(
        "unknown layout {answer:?}; valid ids: {}",
        valid.join(", ")
    ))
}

pub fn format_options(options: &[LayoutOption]) -> String {
    let mut blocks = Vec::new();
    for option in options {
        let mut lines = vec![
            format!(
                "Option {}: {}{}",
                option.id,
                option.name,
                if option.recommended { " (recommended)" } else { "" }
            ),
            option.summary.clone(),
            format!(
                "Runtime: {} | slots: {} | slot memory: {:.1} GiB | tensor parallel: {} | max concurrency per slot: {}",
                option.runtime,
                option.slots,
                option.slot_memory_gib,
                option.tensor_parallel_size,
                option.max_concurrency
            ),
            "Examples:".to_string(),
        ];
        for ex in &option.examples {
            lines.push(format!(
                "  - {} at {} bits per weight: about {}B params, est. {:.1} GiB",
                ex.quant,
                ex.bits_per_weight,
                size_str(ex.raw_size_b),
                ex.est_memory_gib
            ));
        }
        if !option.notes.is_empty() {
            lines.push("Notes:".to_string());
            for note in &option.notes {
                lines.push(format!("  - {note}"));
            }
        }
        blocks.push(lines.join("\n"));
    }
    format!("{}\n", blocks.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{GpuInfo, GIB};

    #[test]
    fn plans_single_gpu_layouts_and_slots() {
        let info = HardwareInfo {
            os: "linux".into(),
            arch: "x86_64".into(),
            cpu: "Ryzen".into(),
            cpu_count: 16,
            ram_total_bytes: 64 * GIB,
            ram_available_bytes: 48 * GIB,
            gpus: vec![GpuInfo {
                vendor: "amd".into(),
                index: 0,
                name: "RX 7900 XTX".into(),
                vram_total_mib: 24560,
                vram_free_mib: 24560,
                unified: None,
            }],
            gpu_count: 1,
            disk_free_bytes: 500 * GIB,
            models_dir: None,
            profile: "llamacpp-single".into(),
            reasons: Vec::new(),
        };
        let opts = plan_layouts(&info, None, DEFAULT_CONTEXT);
        assert_eq!(opts.len(), 4);
        assert_eq!(opts[0].id, "1");
        assert!(opts[0].recommended);
        let slots = build_slots(&opts[1]);
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].role, "general");
        assert_eq!(slots[1].role, "code");
    }
}
