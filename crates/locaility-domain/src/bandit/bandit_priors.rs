// crates/locaility-domain/src/bandit/bandit_priors.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic PRNG, Beta/Gamma Thompson samplers, 4-tier physics-based
//! cold-start throughput/load priors, and per-request urgency SLA guards.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::{ExecutionMode, ModelSpec, RequestUrgency};
use crate::hardware::HardwareInfo;

const GAMMA_MAX_ROUNDS: u32 = 512;
const DISCRETE_VRAM_BW_GB_S: f64 = 450.0;
const UNIFIED_VRAM_BW_GB_S: f64 = 150.0;
const DEFAULT_RAM_BW_GB_S: f64 = 42.0;
const DEFAULT_NVME_MB_S: f64 = 3000.0;
const NVME_STREAM_EFFICIENCY: f64 = 0.42;

static ENTROPY_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Injectable pseudorandom bit source so CI and unit tests run with fixed seeds.
pub trait RngSource {
    fn next_u64(&mut self) -> u64;

    /// Strictly open interval `(0.0, 1.0)`: never `0.0`, never `1.0`.
    fn next_f64_open01(&mut self) -> f64 {
        const INV_2_POW_53: f64 = 1.0 / 9_007_199_254_740_992.0;
        let bits = (self.next_u64() >> 11) as f64;
        (bits + 0.5) * INV_2_POW_53
    }
}

impl<T: RngSource + ?Sized> RngSource for &mut T {
    fn next_u64(&mut self) -> u64 {
        (*self).next_u64()
    }
}

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// Deterministic `Xoshiro256**` PRNG initialized via `SplitMix64`.
#[derive(Clone, Copy, Debug)]
pub struct SeededRng {
    state: [u64; 4],
}

impl SeededRng {
    pub fn new(seed: u64) -> Self {
        let mut mixer = SplitMix64 { state: seed };
        let mut state = [0u64; 4];
        for word in &mut state {
            *word = mixer.next();
        }
        if state.iter().all(|&w| w == 0) {
            state[0] = 0xa076_1d64_78bd_642f;
        }
        Self { state }
    }

    pub fn from_system_entropy() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x517c_c1b7_2722_0a95);
        let seq = ENTROPY_COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
        let addr_mix = (&nanos as *const u64 as usize) as u64;
        Self::new(nanos ^ seq ^ addr_mix.rotate_left(19))
    }
}

impl RngSource for SeededRng {
    fn next_u64(&mut self) -> u64 {
        let s = &mut self.state;
        let result = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }
}

/// Box-Muller standard normal draw (`mean = 0.0, std = 1.0`).
pub fn sample_standard_normal<R: RngSource + ?Sized>(rng: &mut R) -> f64 {
    let u1 = rng.next_f64_open01();
    let u2 = rng.next_f64_open01();
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

fn sample_gamma_ge_1<R: RngSource + ?Sized>(rng: &mut R, shape: f64) -> f64 {
    let d = shape - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    for _ in 0..GAMMA_MAX_ROUNDS {
        let x = sample_standard_normal(rng);
        let w = 1.0 + c * x;
        if w <= 0.0 {
            continue;
        }
        let v = w * w * w;
        let u = rng.next_f64_open01();
        if u < 1.0 - 0.0331 * x * x * x * x {
            return (d * v).max(0.0);
        }
        if u.ln() < 0.5 * x * x + d * (1.0 - v + v.ln()) {
            return (d * v).max(0.0);
        }
    }
    shape
}

/// Marsaglia-Tsang Gamma(`shape`, `scale = 1.0`) with Ahrens-Dieter boost for `0 < shape < 1`.
pub fn sample_gamma<R: RngSource + ?Sized>(rng: &mut R, shape: f64) -> Option<f64> {
    if !shape.is_finite() || shape <= 0.0 {
        return None;
    }
    if shape < 1.0 {
        let boosted = sample_gamma_ge_1(rng, shape + 1.0);
        if !boosted.is_finite() {
            return None;
        }
        let val = boosted * rng.next_f64_open01().powf(1.0 / shape);
        return val.is_finite().then_some(val.max(0.0));
    }
    let val = sample_gamma_ge_1(rng, shape);
    val.is_finite().then_some(val.max(0.0))
}

/// Sample `p ~ Beta(alpha, beta)` in `[0.0, 1.0]`. Returns `None` on invalid parameters.
pub fn sample_beta<R: RngSource + ?Sized>(rng: &mut R, alpha: f64, beta: f64) -> Option<f64> {
    if !alpha.is_finite() || !beta.is_finite() || alpha <= 0.0 || beta <= 0.0 {
        return None;
    }
    let x = sample_gamma(rng, alpha)?;
    let y = sample_gamma(rng, beta)?;
    let sum = x + y;
    if !sum.is_finite() || sum <= 0.0 {
        return Some((alpha / (alpha + beta)).clamp(0.0, 1.0));
    }
    let p = x / sum;
    p.is_finite().then_some(p.clamp(0.0, 1.0))
}

fn active_weight_gib(spec: &ModelSpec) -> (f64, f64) {
    let total_gib = spec
        .size_gib
        .filter(|&s| s > 0.0)
        .unwrap_or(if spec.memory_gib > 0.0 {
            spec.memory_gib * 0.85
        } else {
            8.0
        })
        .max(0.25);
    let active_ratio = match (spec.active_params_b, spec.params_b) {
        (Some(a), Some(t)) if a > 0.0 && t > 0.0 && a <= t => (a / t).clamp(0.04, 1.0),
        _ => 1.0,
    };
    ((total_gib * active_ratio).max(0.20), total_gib)
}

fn engine_multiplier(mode: ExecutionMode, runtime: &str, spec: &ModelSpec) -> f64 {
    let is_ternary = runtime == "bitnet"
        || spec.source.as_deref().is_some_and(|s| {
            let l = s.to_ascii_lowercase();
            l.contains("bitnet") || l.contains("1.58") || l.contains("tq1_0")
        });
    match (mode, runtime) {
        (ExecutionMode::Cpu, _) if is_ternary => 2.35,
        (ExecutionMode::Cpu | ExecutionMode::Hybrid, "ik_llamacpp") => 1.18,
        (ExecutionMode::Hybrid, "ktransformers") => 1.35,
        (ExecutionMode::Nvme, "airllm") => 0.85,
        _ => 1.0,
    }
}

/// Physics-based cold-start `(tok_s, ttft_s)` prior for uncalibrated arms.
pub fn estimate_physics_prior_tok_s(
    mode: ExecutionMode,
    spec: &ModelSpec,
    hw: Option<&HardwareInfo>,
    runtime: &str,
) -> (f64, f64) {
    let (active_gib, total_gib) = active_weight_gib(spec);
    let unified = hw
        .map(|h| h.gpus.iter().any(|g| g.unified == Some(true)))
        .unwrap_or(false);
    let vram_bw = if unified {
        UNIFIED_VRAM_BW_GB_S
    } else {
        DISCRETE_VRAM_BW_GB_S
    };
    let ram_bw = hw
        .map(|h| {
            let base = if h.cpu_caps.est_ram_bw_gb_s > 0.0 {
                h.cpu_caps.est_ram_bw_gb_s
            } else {
                DEFAULT_RAM_BW_GB_S
            };
            base * h.cpu_caps.simd_efficiency()
        })
        .unwrap_or(DEFAULT_RAM_BW_GB_S * 0.80);
    let read_gb_s = hw
        .and_then(|h| h.storage.first())
        .map(|s| (s.est_read_mb_s.max(80.0) / 1024.0) * NVME_STREAM_EFFICIENCY)
        .unwrap_or((DEFAULT_NVME_MB_S / 1024.0) * NVME_STREAM_EFFICIENCY);

    let mult = engine_multiplier(mode, runtime, spec);
    let (tok_s, ttft_s) = match mode {
        ExecutionMode::Auto | ExecutionMode::Gpu => {
            let t = ((vram_bw * 0.62 * mult) / active_gib).clamp(4.0, 260.0);
            (t, (0.35 + active_gib / vram_bw).clamp(0.25, 6.0))
        }
        ExecutionMode::Hybrid => {
            let vram_share = spec
                .vram_need_gib
                .map(|v| (v / total_gib).clamp(0.15, 0.85))
                .unwrap_or(0.50);
            let vram_act = active_gib * vram_share;
            let ram_act = active_gib * (1.0 - vram_share);
            let sec_per_tok = (vram_act / (vram_bw * 0.65)) + (ram_act / (ram_bw * mult).max(4.0));
            let t = (1.0 / sec_per_tok.max(1e-4)).clamp(1.2, 120.0);
            (t, (0.80 + active_gib / ram_bw.max(8.0)).clamp(0.50, 15.0))
        }
        ExecutionMode::Cpu => {
            let t = (((ram_bw * mult) / active_gib) * 0.82).clamp(0.8, 95.0);
            (t, (0.70 + active_gib / ram_bw.max(8.0)).clamp(0.40, 20.0))
        }
        ExecutionMode::Nvme => {
            let t = ((read_gb_s * mult) / active_gib).clamp(0.15, 18.0);
            let ttft = (1.5 + active_gib / read_gb_s.max(0.1)).clamp(1.5, 45.0);
            (t, ttft)
        }
    };
    (tok_s, ttft_s)
}

/// Cold-load or slot-swap penalty in seconds tailored to each 4-tier execution mode.
pub fn estimate_tier_load_s(
    mode: ExecutionMode,
    is_swap: bool,
    mem_gib: f64,
    vram_need_gib: Option<f64>,
    ram_need_gib: Option<f64>,
    read_mb_s: f64,
) -> f64 {
    let mem = mem_gib.clamp(0.5, 256.0);
    let swap_mult = if is_swap { 1.35 } else { 1.0 };
    match mode {
        ExecutionMode::Nvme => {
            // mmap faults metadata + initial working set rather than copying 200 GiB upfront.
            let working_gib = ram_need_gib.unwrap_or((mem * 0.06).clamp(1.0, 8.0));
            let read_gb_s = (read_mb_s.max(100.0) / 1024.0).max(0.1);
            ((0.6 + working_gib / read_gb_s) * swap_mult).clamp(0.5, 40.0)
        }
        ExecutionMode::Hybrid => {
            let v = vram_need_gib.unwrap_or(mem * 0.35).max(0.5);
            let r = ram_need_gib.unwrap_or((mem - v).max(0.5));
            ((v * 0.55 + r * 0.35) * swap_mult).clamp(0.5, 120.0)
        }
        ExecutionMode::Cpu => ((mem * 0.40) * swap_mult).clamp(0.3, 90.0),
        ExecutionMode::Auto | ExecutionMode::Gpu => mem * if is_swap { 0.85 } else { 0.60 },
    }
}

/// Estimate per-hop LAN tensor round-trip latency in milliseconds from link speed.
pub fn hop_ms_from_link_mbps(link_mbps: u64) -> f64 {
    if link_mbps >= 25_000 {
        0.25
    } else if link_mbps >= 10_000 {
        0.65
    } else if link_mbps >= 2_500 {
        2.10
    } else if link_mbps >= 1_000 {
        4.80
    } else {
        9.50
    }
}

/// Physics-based cold-start `(tok_s, ttft_s, t_swap_s)` prior for cross-node sharded arms.
#[allow(clippy::too_many_arguments)]
pub fn estimate_sharded_prior_tok_s_and_swap(
    spec: &ModelSpec,
    hw: Option<&HardwareInfo>,
    runtime: &str,
    shard_count: usize,
    link_mbps: u64,
    warm_cache: bool,
    evict_first: bool,
) -> (f64, f64, f64) {
    let (_, total_gib) = active_weight_gib(spec);
    let (gpu_tok_s, gpu_ttft_s) =
        estimate_physics_prior_tok_s(ExecutionMode::Gpu, spec, hw, runtime);
    let count = shard_count.max(1);
    let hops = count.saturating_sub(1) as f64;
    let hop_s = hop_ms_from_link_mbps(link_mbps) / 1000.0;
    let sec_per_tok = (1.0 / gpu_tok_s.max(0.5)) + hops * hop_s;
    let tok_s = (1.0 / sec_per_tok.max(1e-4)).clamp(0.5, 240.0);
    let ttft_s = (gpu_ttft_s + hops * hop_s * 6.0).clamp(0.30, 30.0);

    let remote_share = if count <= 1 {
        0.0
    } else {
        hops / (count as f64)
    };
    let remote_gib = total_gib * remote_share;
    let net_gib_s = ((link_mbps.max(100) as f64) / 8000.0) * 0.75;
    let upload_s = if warm_cache {
        remote_gib * 0.45
    } else {
        remote_gib / net_gib_s.max(0.01)
    };
    let local_load_s = (total_gib - remote_gib) * 0.55;
    let evict_s = if evict_first { total_gib * 0.40 } else { 0.0 };
    let t_swap_s = (upload_s + local_load_s + evict_s).clamp(0.5, 600.0);
    (tok_s, ttft_s, t_swap_s)
}

/// True when an arm's estimated `t_swap_s + t_run_s` breaches the active SLA cap.
pub fn exceeds_urgency_sla(
    urgency: RequestUrgency,
    interactive_max_s: f64,
    explicit_max_s: Option<f64>,
    t_swap_s: f64,
    t_run_s: f64,
) -> bool {
    let cap = if let Some(exp) = explicit_max_s.filter(|v| v.is_finite() && *v > 0.0) {
        exp
    } else if urgency == RequestUrgency::Interactive
        && interactive_max_s.is_finite()
        && interactive_max_s > 0.0
    {
        interactive_max_s
    } else {
        return false;
    };
    (t_swap_s.max(0.0) + t_run_s.max(0.0)) > cap
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{GpuInfo, GIB};
    use crate::hardware_storage::{CpuCaps, StorageTier, StorageVolumeInfo};

    fn sample_hw() -> HardwareInfo {
        HardwareInfo {
            os: "linux".into(),
            arch: "x86_64".into(),
            cpu_count: 16,
            ram_total_bytes: 64 * GIB,
            ram_available_bytes: 48 * GIB,
            gpus: vec![GpuInfo {
                vendor: "amd".into(),
                index: 0,
                name: "RX 7900 XTX".into(),
                vram_total_mib: 24576,
                vram_free_mib: 24576,
                unified: Some(false),
            }],
            cpu_caps: CpuCaps {
                avx2: true,
                avx512f: true,
                physical_cores: 8,
                numa_nodes: 1,
                est_ram_bw_gb_s: 64.0,
                ..CpuCaps::default()
            },
            storage: vec![StorageVolumeInfo {
                path: "/models".into(),
                device: "nvme0n1".into(),
                tier: StorageTier::Nvme,
                rotational: false,
                free_bytes: 500 * GIB,
                est_read_mb_s: 3500.0,
            }],
            ..HardwareInfo::default()
        }
    }

    #[test]
    fn physics_priors_rank_gpu_faster_than_hybrid_cpu_and_nvme() {
        let hw = sample_hw();
        let dense70 = ModelSpec {
            params_b: Some(70.0),
            memory_gib: 42.0,
            size_gib: Some(39.0),
            ..ModelSpec::default()
        };
        let (gpu_tok, _) =
            estimate_physics_prior_tok_s(ExecutionMode::Gpu, &dense70, Some(&hw), "llamacpp");
        let (hyb_tok, _) =
            estimate_physics_prior_tok_s(ExecutionMode::Hybrid, &dense70, Some(&hw), "llamacpp");
        let (cpu_tok, _) =
            estimate_physics_prior_tok_s(ExecutionMode::Cpu, &dense70, Some(&hw), "llamacpp");
        let (nvme_tok, nvme_ttft) =
            estimate_physics_prior_tok_s(ExecutionMode::Nvme, &dense70, Some(&hw), "llamacpp");

        assert!(gpu_tok > hyb_tok && hyb_tok > cpu_tok && cpu_tok > nvme_tok);
        assert!(
            nvme_tok < 2.0,
            "dense 70B nvme prior should be < 2 tok/s, got {nvme_tok}"
        );
        assert!(nvme_ttft > 5.0);
    }

    #[test]
    fn sparse_moe_hybrid_and_bitnet_cpu_receive_physics_speedups() {
        let hw = sample_hw();
        let moe = ModelSpec {
            params_b: Some(30.0),
            active_params_b: Some(3.0),
            memory_gib: 18.0,
            size_gib: Some(16.0),
            vram_need_gib: Some(6.0),
            ..ModelSpec::default()
        };
        let (moe_hyb, _) =
            estimate_physics_prior_tok_s(ExecutionMode::Hybrid, &moe, Some(&hw), "ktransformers");
        assert!(
            moe_hyb > 20.0,
            "30B-A3B MoE hybrid should exceed 20 tok/s, got {moe_hyb}"
        );

        let bitnet = ModelSpec {
            source: Some("microsoft/bitnet-b1.58-2B-4T-gguf".into()),
            params_b: Some(2.4),
            size_gib: Some(0.6),
            ..ModelSpec::default()
        };
        let (bn_cpu, _) =
            estimate_physics_prior_tok_s(ExecutionMode::Cpu, &bitnet, Some(&hw), "bitnet");
        assert!(
            bn_cpu > 40.0,
            "BitNet 2B CPU should exceed 40 tok/s, got {bn_cpu}"
        );
    }

    #[test]
    fn urgency_sla_blocks_slow_nvme_on_interactive_and_allows_background() {
        let hw = sample_hw();
        let dense70 = ModelSpec {
            params_b: Some(70.0),
            memory_gib: 42.0,
            size_gib: Some(39.0),
            ..ModelSpec::default()
        };
        let (nvme_tok, ttft) =
            estimate_physics_prior_tok_s(ExecutionMode::Nvme, &dense70, Some(&hw), "llamacpp");
        let t_swap = estimate_tier_load_s(ExecutionMode::Nvme, false, 42.0, None, None, 3500.0);
        let t_run = 256.0 / nvme_tok + ttft;
        assert!(exceeds_urgency_sla(
            RequestUrgency::Interactive,
            45.0,
            None,
            t_swap,
            t_run
        ));
        assert!(!exceeds_urgency_sla(
            RequestUrgency::Background,
            45.0,
            None,
            t_swap,
            t_run
        ));
    }

    #[test]
    fn bandit_routes_interactive_to_gpu_and_background_to_high_accuracy_nvme() {
        use serde_json::json;

        use crate::config::Config;
        use crate::kit::test_env::unique_temp_dir;
        use crate::scorecard::fingerprint::{compute_arm_fingerprint, local_hardware_fingerprint};
        use crate::scorecard::store::{apply_task_outcome, open_readwrite};
        use crate::scorecard::{ScorecardKey, TaskOutcome};
        use crate::selector::{
            select_model_with_bandit, BanditContext, PickRequest, SlotSnapshot, Tier,
        };

        let _env = crate::kit::test_env::lock_env();
        let dir = unique_temp_dir("locaility-bandit-4tier");
        let slots = vec![
            SlotSnapshot {
                name: "gpu0".into(),
                device: "gpu".into(),
                memory_gib: 16.0,
                ready: true,
                model: Some("gpu-14b".into()),
                max_concurrency: 1,
                node_healthy: true,
                ..SlotSnapshot::default()
            },
            SlotSnapshot {
                name: "nvme0".into(),
                device: "nvme".into(),
                memory_gib: 8.0,
                ready: true,
                model: None,
                max_concurrency: 1,
                node_healthy: true,
                ..SlotSnapshot::default()
            },
        ];
        let mut cfg = Config::from_value(&json!({
            "runtime": "static",
            "router": {
                "enabled": true,
                "cost_profile": "balanced",
                "interactive_max_latency_s": 45.0
            },
            "gateway": {"cloud_input_usd_per_1m": 5.0, "cloud_output_usd_per_1m": 25.0},
            "slots": [
                {"name": "gpu0", "device": "gpu", "memory_gib": 16.0},
                {"name": "nvme0", "device": "nvme", "execution_mode": "nvme", "memory_gib": 8.0}
            ],
            "models": {
                "gpu-14b": {
                    "source": "org/Coder-14B-GGUF:Q4_K_M",
                    "memory_gib": 10.0,
                    "params_b": 14.0,
                    "roles": ["code"],
                    "tier": "large"
                },
                "nvme-120b": {
                    "source": "org/Flagship-120B-GGUF:Q4_K_M",
                    "memory_gib": 72.0,
                    "size_gib": 68.0,
                    "params_b": 120.0,
                    "execution_mode": "nvme",
                    "allow_disk_offload": true,
                    "roles": ["code"],
                    "tier": "large"
                }
            }
        }))
        .unwrap();
        cfg.source_path = Some(dir.join("config.json"));
        let base_fp = local_hardware_fingerprint(&cfg, &slots);
        let nvme_fp = compute_arm_fingerprint(&base_fp, ExecutionMode::Nvme, "static", "static");
        let conn = open_readwrite(&dir).unwrap();

        // gpu-14b is fast (60 tok/s) with moderate 45% hard-task pass rate.
        for passed in [
            true, false, true, false, false, true, false, false, true, false,
        ] {
            apply_task_outcome(
                &conn,
                &TaskOutcome {
                    key: ScorecardKey::new("local", &base_fp, "gpu-14b", Tier::Large),
                    local_passed: passed,
                    cloud_reviews: u32::from(!passed),
                    escalated_to_cloud: !passed,
                    latency_ms: Some(1200.0),
                    tok_s: Some(60.0),
                    measured_wh: Some(0.15),
                    is_bootstrap_seed: true,
                    prior_source: None,
                },
                &cfg.router,
            )
            .unwrap();
        }
        // nvme-120b is slow (2.0 tok/s -> >750s on 1536 tokens) with 95% pass rate.
        for _ in 0..10 {
            apply_task_outcome(
                &conn,
                &TaskOutcome {
                    key: ScorecardKey::new("local", &nvme_fp, "nvme-120b", Tier::Large),
                    local_passed: true,
                    cloud_reviews: 0,
                    escalated_to_cloud: false,
                    latency_ms: Some(80_000.0),
                    tok_s: Some(2.0),
                    measured_wh: Some(1.2),
                    is_bootstrap_seed: true,
                    prior_source: None,
                },
                &cfg.router,
            )
            .unwrap();
        }

        let bctx = BanditContext {
            state_dir: Some(dir.clone()),
            input_tokens: Some(8_000),
            rng_seed: Some(77),
            remote_fingerprints: None,
        };
        let interactive_pick = select_model_with_bandit(
            &cfg,
            &slots,
            &|_| true,
            &PickRequest {
                task: Some("code".into()),
                tier: Some(Tier::Large),
                urgency: Some(RequestUrgency::Interactive),
                ..PickRequest::default()
            },
            &bctx,
        )
        .unwrap();
        assert_eq!(interactive_pick.model, "gpu-14b");
        assert_eq!(interactive_pick.execution_mode.as_deref(), Some("gpu"));

        let background_pick = select_model_with_bandit(
            &cfg,
            &slots,
            &|_| true,
            &PickRequest {
                task: Some("code".into()),
                tier: Some(Tier::Large),
                urgency: Some(RequestUrgency::Background),
                ..PickRequest::default()
            },
            &bctx,
        )
        .unwrap();
        assert_eq!(background_pick.model, "nvme-120b");
        assert_eq!(background_pick.execution_mode.as_deref(), Some("nvme"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
