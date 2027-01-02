// crates/locaility-domain/src/config/planner.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Install-time capacity planner matching src/locaility/planner.py.

use serde::Serialize;

use crate::config::SlotConfig;
use crate::hardware::{budgets_with, choose_profile, Budgets, HardwareInfo};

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
    /// Issue #27 hybrid layouts only: the memory budget of the second,
    /// dedicated CPU slot. `None` for every single-device layout, so the
    /// serialized shape of those options is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_slot_memory_gib: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shard_nodes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shard_splits: Vec<crate::planner_sharded::ShardedNodeSplit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_warning: Option<String>,
}

/// Issue #27: the hybrid layout needs at least this much spare system RAM
/// (RAM beyond the RAM reserve) to be worth offering a dedicated CPU slot.
pub const HYBRID_MIN_SPARE_GIB: f64 = 3.0;

/// Spare system RAM in GiB beyond the configured RAM reserve: what a CPU
/// slot can use without touching the reserve the desktop keeps free.
pub fn spare_ram_gib(info: &HardwareInfo, reserves: &crate::resources::Reserves) -> f64 {
    let ram_total_gib = info.ram_total_bytes as f64 / (1u64 << 30) as f64;
    let reserve = reserves.ram.gib(ram_total_gib);
    (ram_total_gib - reserve).max(0.0)
}

pub fn quant_examples_for_sharded(
    slot_memory: f64,
    context: usize,
) -> (Vec<QuantExample>, String) {
    let runtime = "llamacpp";
    let examples = quant_examples(slot_memory, runtime, context, kv_factor(runtime));
    if examples.is_empty() {
        return (Vec::new(), String::new());
    }
    let sum = summary(1, slot_memory, context, &examples);
    (examples, sum)
}

fn quant_examples(slot_memory: f64, runtime: &str, context: usize, kvf: f64) -> Vec<QuantExample> {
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
    examples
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

/// Apply an optional `--resources <preset>` override to `cfg_val` and return
/// the resolved [`crate::resources::Reserves`] for layout planning.
pub fn apply_resources_preset(
    cfg_val: &mut serde_json::Value,
    preset_arg: Option<&str>,
) -> crate::resources::Reserves {
    if let Some(preset) = preset_arg {
        if !cfg_val.is_object() {
            *cfg_val = serde_json::json!({});
        }
        let resources = cfg_val
            .as_object_mut()
            .expect("cfg_val normalized to an object")
            .entry("resources".to_string())
            .or_insert_with(|| serde_json::json!({}));
        if !resources.is_object() {
            *resources = serde_json::json!({});
        }
        resources["preset"] = serde_json::json!(preset);
    }
    crate::resources::from_config(cfg_val)
}

#[cfg(test)]
pub fn plan_layouts(
    info: &HardwareInfo,
    profile_opt: Option<&str>,
    context: usize,
) -> Vec<LayoutOption> {
    let reserves = crate::resources::load(&crate::resources::state_dir());
    plan_layouts_with_reserves(info, profile_opt, context, &reserves)
}

/// Plan slot layouts against caller-supplied [`crate::resources::Reserves`] so
/// `locaility install --resources <preset>` and explicit `--state-dir` runs
/// size slots using the active reserve preset before writing `config.json`.
pub fn plan_layouts_with_reserves(
    info: &HardwareInfo,
    profile_opt: Option<&str>,
    context: usize,
    reserves: &crate::resources::Reserves,
) -> Vec<LayoutOption> {
    let chosen;
    let profile = match profile_opt {
        Some(p) => p,
        None => {
            chosen = choose_profile(info).0;
            &chosen
        }
    };
    let bud = budgets_with(info, profile, reserves);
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

        let examples = quant_examples(slot_memory, runtime, context, kvf);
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
            cpu_slot_memory_gib: None,
            shard_nodes: Vec::new(),
            shard_splits: Vec::new(),
            link_warning: None,
        });
    }
    if let Some(hybrid) = hybrid_option(info, profile, context, &bud, reserves) {
        options.push(hybrid);
    }
    options
}

/// Issue #27: the opt-in hybrid layout for llamacpp GPU profiles: one large
/// GPU slot keeps the full GPU budget while a small dedicated CPU slot
/// (sized from the spare RAM headroom beyond the RAM reserve) takes small,
/// triage-style tasks without ever evicting the warm GPU model. Only offered
/// when at least `HYBRID_MIN_SPARE_GIB` of spare RAM remains; CPU-only and
/// vllm/mlx profiles keep their existing layouts.
fn hybrid_option(
    info: &HardwareInfo,
    profile: &str,
    context: usize,
    bud: &Budgets,
    reserves: &crate::resources::Reserves,
) -> Option<LayoutOption> {
    let runtime = profile_runtime(profile);
    if runtime != "llamacpp" || profile == "cpu" {
        return None;
    }
    let spare = spare_ram_gib(info, reserves);
    if spare < HYBRID_MIN_SPARE_GIB {
        return None;
    }
    let kvf = kv_factor(runtime);
    let conc = concurrency(runtime);
    // Leave one GiB of OS headroom on top of the reserve for the CPU slot.
    let cpu_mem = round1((spare - OVERHEAD_GIB).max(0.5));
    let examples = quant_examples(bud.memory_budget_gib, runtime, context, kvf);
    if examples.is_empty() {
        return None;
    }
    let biggest = first_max_example(&examples);
    let mut notes = vec![
        "The CPU slot (device: cpu) runs small models on their own CPU-only llama-server; it never evicts the GPU model.".to_string(),
    ];
    // Disk check covers both sides: the largest GPU example plus the largest
    // typical CPU-slot example (Q4_K_M, the common small-model quant).
    let (cpu_quant, cpu_bpw) = ("Q4_K_M", 4.85);
    let cpu_size = nice_size(max_params_b(cpu_mem, cpu_bpw, context, kvf));
    if cpu_size > 0.0 {
        notes.push(format!(
            "CPU slot example: about {}B at {} (~{:.1} GiB of RAM).",
            size_str(cpu_size),
            cpu_quant,
            model_memory_gib(cpu_size, cpu_bpw, context, kvf)
        ));
    }
    let mut needed = weight_gib(biggest.raw_size_b, biggest.bits_per_weight);
    if cpu_size > 0.0 {
        needed += weight_gib(cpu_size, cpu_bpw);
    }
    if needed > bud.disk_budget_gib {
        notes.push(format!(
            "Storing the largest GPU and CPU examples together needs about {needed:.0} GiB of disk, above the {:.0} GiB disk budget.",
            bud.disk_budget_gib
        ));
    }
    let mut sum = summary(1, bud.memory_budget_gib, context, &examples);
    sum.push_str(&format!(", plus a {cpu_mem:.1} GiB dedicated CPU slot"));
    Some(LayoutOption {
        id: "1-hybrid".to_string(),
        name: "1 large GPU model + 1 small CPU model".to_string(),
        slots: 2,
        slot_memory_gib: round1(bud.memory_budget_gib),
        tensor_parallel_size: 1,
        max_concurrency: conc,
        context,
        runtime: runtime.to_string(),
        profile: profile.to_string(),
        examples,
        summary: sum,
        notes,
        recommended: false,
        cpu_slot_memory_gib: Some(cpu_mem),
        shard_nodes: Vec::new(),
        shard_splits: Vec::new(),
        link_warning: None,
    })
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

#[doc(hidden)]
pub fn build_slots(option: &LayoutOption) -> Vec<SlotConfig> {
    build_slots_for_scope(option, "local")
}

pub fn build_slots_for_scope(option: &LayoutOption, scope_prefix: &str) -> Vec<SlotConfig> {
    if !option.shard_nodes.is_empty() {
        let mut out: Vec<SlotConfig> = option
            .shard_splits
            .iter()
            .map(|sp| SlotConfig {
                name: format!("{}-gpu", sp.node),
                role: "general".to_string(),
                node: (sp.node != "local").then(|| sp.node.clone()),
                memory_gib: sp.usable_vram_gib,
                max_concurrency: 1,
                tensor_parallel_size: 1,
                ..SlotConfig::default()
            })
            .collect();
        out.push(SlotConfig {
            name: "cluster-sharded".to_string(),
            role: "general".to_string(),
            memory_gib: option.slot_memory_gib,
            max_concurrency: option.max_concurrency,
            tensor_parallel_size: 1,
            shard_nodes: option.shard_nodes.clone(),
            ..SlotConfig::default()
        });
        return out;
    }
    // Issue #27: the hybrid layout pairs the general GPU slot with a small
    // dedicated CPU slot that is kept warm and never reaped.
    let hybrid = option.cpu_slot_memory_gib.is_some();
    let roles: Vec<String> = if hybrid {
        vec!["general".to_string(), "small".to_string()]
    } else {
        default_roles(option.slots)
    };
    let primary_dev = if option.profile.eq_ignore_ascii_case("cpu") {
        "cpu"
    } else {
        "gpu"
    };
    let dev_slugs: Vec<&str> = (0..roles.len())
        .map(|i| if hybrid && i == 1 { "cpu" } else { primary_dev })
        .collect();
    let names = crate::slot_identity::descriptive_slot_names(scope_prefix, &dev_slugs);
    roles
        .into_iter()
        .zip(names)
        .enumerate()
        .map(|(i, (role, name))| {
            let cpu = hybrid && i == 1;
            let explicit_dev = if cpu || option.profile.eq_ignore_ascii_case("cpu") {
                Some("cpu".to_string())
            } else {
                None
            };
            SlotConfig {
                name,
                role,
                memory_gib: if cpu {
                    option.cpu_slot_memory_gib.unwrap_or(option.slot_memory_gib)
                } else {
                    option.slot_memory_gib
                },
                max_concurrency: option.max_concurrency,
                tensor_parallel_size: if cpu { 1 } else { option.tensor_parallel_size },
                device: explicit_dev,
                keep_warm: cpu,
                ..SlotConfig::default()
            }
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
    use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

    fn test_info(ram_total_gib: u64) -> HardwareInfo {
        HardwareInfo {
            os: "linux".into(),
            arch: "x86_64".into(),
            cpu: "Ryzen".into(),
            cpu_count: 16,
            ram_total_bytes: ram_total_gib * GIB,
            ram_available_bytes: (ram_total_gib.saturating_sub(16)) * GIB,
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
            probed_at_ms: 0,
            ..Default::default()
        }
    }

    /// Pin the state dir so planner tests see the default reserves regardless
    /// of the host's real config.
    fn state_guard() -> (std::sync::MutexGuard<'static, ()>, EnvGuard) {
        let lock = lock_env();
        let dir = unique_temp_dir("locaility-planner-test");
        let guard = EnvGuard::set("LOCAILITY_STATE", &dir);
        (lock, guard)
    }

    #[test]
    fn plans_single_gpu_layouts_and_slots() {
        let (_l, _s) = state_guard();
        let info = test_info(64);
        let opts = plan_layouts(&info, None, DEFAULT_CONTEXT);
        // 1..4 slot layouts plus the opt-in hybrid layout (issue #27).
        assert_eq!(opts.len(), 5);
        assert_eq!(opts[0].id, "1");
        assert!(opts[0].recommended);
        let slots = build_slots(&opts[1]);
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].name, "local-gpu-1");
        assert_eq!(slots[1].name, "local-gpu-2");
        assert_eq!(slots[0].role, "general");
        assert_eq!(slots[1].role, "code");
        let single_slots = build_slots(&opts[0]);
        assert_eq!(single_slots[0].name, "local-gpu");
        // Non-hybrid layouts keep single-device slots.
        assert!(opts.iter().take(4).all(|o| o.cpu_slot_memory_gib.is_none()));
    }

    #[test]
    fn hybrid_layout_adds_dedicated_cpu_slot() {
        let (_l, _s) = state_guard();
        let info = test_info(64);
        let opts = plan_layouts(&info, Some("llamacpp-single"), DEFAULT_CONTEXT);
        let hybrid = opts
            .iter()
            .find(|o| o.id == "1-hybrid")
            .expect("hybrid option");
        assert!(!hybrid.recommended);
        assert_eq!(hybrid.slots, 2);
        let slots = build_slots(hybrid);
        assert_eq!(slots.len(), 2);
        // Slot 1 stays the general GPU slot; slot 2 is the small CPU slot.
        assert_eq!(slots[0].name, "local-gpu");
        assert_eq!(slots[0].role, "general");
        assert_eq!(slots[0].device, None);
        assert!(!slots[0].keep_warm);
        assert_eq!(slots[1].name, "local-cpu");
        assert_eq!(slots[1].role, "small");
        assert_eq!(slots[1].device.as_deref(), Some("cpu"));
        assert!(slots[1].keep_warm);
        // Spare RAM is 64 - max(15% * 64, 2) = 54.4 GiB; the CPU slot keeps
        // 1 GiB of OS headroom on top of the reserve.
        assert!((slots[1].memory_gib - 53.4).abs() < 0.05);
        assert!(hybrid.summary.contains("dedicated CPU slot"));
    }

    #[test]
    fn hybrid_layout_needs_spare_ram_and_gpu_profile() {
        let (_l, _s) = state_guard();
        // 4 GiB RAM: spare is max(0, 4 - 2) = 2 GiB, below the 3 GiB floor.
        let opts = plan_layouts(&test_info(4), Some("llamacpp-single"), DEFAULT_CONTEXT);
        assert!(opts.iter().all(|o| o.id != "1-hybrid"));
        // CPU-only profiles never get the hybrid layout.
        let opts = plan_layouts(&test_info(64), Some("cpu"), DEFAULT_CONTEXT);
        assert!(opts.iter().all(|o| o.id != "1-hybrid"));
    }
}
