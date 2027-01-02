Pick the slot layout that matches your hardware, then keep enough headroom for the rest of the machine.

## Detect and plan

```sh
locaility detect        # VRAM, GPU count, RAM, disk, and which profile fits
locaility plan          # slot layouts that fit, with example model sizes
locaility plan --json   # machine-readable output for agents
```

The planner offers layouts with headroom: one large model, two medium models, three or four small ones, or (on multi-GPU servers) splits of the GPUs. Each option shows the largest model size and quantization a slot can hold. Your choice becomes the `slots` list in the config. `locaility install --layout ID` picks one without prompting.

## Profiles

| Profile | Hardware | Runtime | Slots | Verification |
|---|---|---|---|---|
| [llamacpp-single](https://github.com/TunedChaos/locaility/blob/main/docs/profiles/llamacpp-single.md) | one NVIDIA or AMD GPU, 4 GiB or more | llama.cpp (router mode) | 1 per slot | Verified on real hardware |
| [multi-gpu](https://github.com/TunedChaos/locaility/blob/main/docs/profiles/multi-gpu.md) | two or more NVIDIA or AMD GPUs | vLLM or SGLang | 8 per slot | Experimental / community-verified ([#8](https://github.com/TunedChaos/locaility/issues/8)) |
| [distributed](https://github.com/TunedChaos/locaility/blob/main/docs/profiles/distributed.md) | networked multi-node / mixed GPUs | coordinator + `locaility-node` | per-slot | Verified on real hardware |
| [mlx-apple](https://github.com/TunedChaos/locaility/blob/main/docs/profiles/mlx-apple.md) | Apple Silicon | MLX | 1 per slot | Experimental / community-verified ([#7](https://github.com/TunedChaos/locaility/issues/7)) |
| [cpu](https://github.com/TunedChaos/locaility/blob/main/docs/profiles/cpu.md) | no usable GPU | llama.cpp on CPU | 1 per slot | Verified on real hardware |

The planner also offers opt-in layouts that are not profiles of their own, such as the [hybrid GPU + CPU layout](https://github.com/TunedChaos/locaility/blob/main/docs/profiles/hybrid-gpu-cpu.md) (planner option `1-hybrid`, verified on real hardware): one large GPU slot paired with one small dedicated CPU slot on `llamacpp-single` machines with enough spare RAM, so small tasks run on the CPU slot without evicting the warm GPU model. Beyond `1-hybrid`, LocAIlity supports simultaneous 4-tier execution (`gpu`, `hybrid` GPU+RAM MoE expert offload with `llamacpp`/`ik_llamacpp`/`ktransformers`, `cpu` RAM-resident with `llamacpp`/`ik_llamacpp`/`bitnet`, and `nvme` fast-SSD streaming with `llamacpp` `mmap` or `airllm` guarded by `storage_pools`, per-drive I/O serialization, rotational-HDD refusal, and Linux cgroups v2 + swap-spike thrash protection). Run `llm-find fit` to evaluate all 4 tiers across your fleet. Prebuilt release binaries and installers for Linux (`x86_64`, `aarch64`), macOS (`arm64`), and Windows (`x86_64`), plus `energy.ups` NUT/`upower` telemetry (live USB HID UPS check tracked in [#75](https://github.com/TunedChaos/locaility/issues/75)), are verified in CI. See [`docs/profiles/README.md`](https://github.com/TunedChaos/locaility/blob/main/docs/profiles/README.md).

## Slot behavior

- Each slot holds one model. Requests for a model that is not loaded queue per model in arrival order; the gateway caps concurrency per slot.
- Swap means unload the old model, then load the new one. Only one load runs per slot at a time. With the llama.cpp runtime, slots share one router process; with vLLM, SGLang, and MLX, each slot runs its own server process on its own port (`backend_port` plus slot index, default backend port 18766).
- Idle auto-unload: a ready slot with no traffic for `gateway.idle_timeout_s` (default 900 seconds, `0` disables) is unloaded. In-flight work and queued requests are protected.
- Task holds: `llm-use run` claims a slot for the whole heavy job; idle unload never releases a hold.

## Resource reserves

The `resources` config section keeps RAM, VRAM, CPU threads, and disk free for the rest of the machine. A model load that would break the reserve queues behind a FIFO ticket list instead of failing, and the planner, finder budgets, and llama.cpp thread count all read it. Presets (see [`docs/resources.md`](https://github.com/TunedChaos/locaility/blob/main/docs/resources.md)):

| Preset | RAM and VRAM reserve | Disk reserve | CPU threads kept free |
|---|---|---|---|
| `dedicated` | 5%, at least 0.5 GiB | 2%, at least 5 GiB | 0 |
| `shared` (default) | 15%, at least 2 GiB | 10%, at least 20 GiB | 0 |
| `light` | 30%, at least 4 GiB | 20%, at least 40 GiB | 2 |

Each reserve can be overridden in GiB, as a percentage, or as an object with `fraction` and `min_gib`; `reserved_cpu_threads` takes a thread count. Set a preset with `locaility install --resources PRESET` (`locaility update --resources PRESET --yes` to change it later). An invalid preset exits 2.

Hardware capability is checked live across Linux (`/proc/meminfo` + GPU VRAM), macOS (`sysctl`/`vm_stat` + Apple Silicon unified memory), and Windows (`GlobalMemoryStatusEx` + GPU VRAM) using `model.memory_gib` (falling back to `size_gib`). Loads that exceed physical capacity minus reserve fail fast with HTTP `413 hardware_capacity_exceeded` instead of stalling for `queue_timeout_s`, while transient contention keeps FIFO reserve queueing. `locaility install`, `locaility update`, and `locaility doctor` probe live hardware across all configured nodes and surface upgrade, downgrade, or profile drift warnings without silently rewriting `config.json`.

## Disk and download limits

- Disk margin: the finder keeps the larger of `finder.disk_margin_gib` (default 30 GiB) and the disk reserve clear.
- `large_download_gib` (default 5): downloads at or above this size wait for quiet hours unless explicitly approved with `--now`.
- Quiet hours default to 02:00-08:00 local time; see [[Model Finder and Benchmarks|Model-Finder-and-Benchmarks]] for the download scheduling rules.

## App-aware reservations (app-guard)

When `resources.app_aware` is enabled (the default), LocAIlity checks running processes against built-in creative and game-dev profiles (blender, godot, unity, unreal, krita, gimp, davinci-resolve, houdini, obs, kdenlive, inkscape, darktable) plus any overrides in `resources.app_profiles`. When a tracked app is active, the kit defers heavy jobs (the dashboard and energy pages show an "app guard: defer heavy jobs" hint) so model work does not compete with your creative session. Matching is token-boundary based with an OS identity cache, so names like `systemd-resolve` do not false-positive against `davinci-resolve`.

The short operational rule: respect the reserves, run heavy jobs niced with capped threads, and never flood the local models with parallel jobs beyond the slot concurrency caps; let the queue do its job.

## Choosing a layout

1. Run `locaility detect` and note VRAM per GPU, RAM, and free disk.
2. Run `locaility plan` and compare the largest model each slot can hold at your preferred quantization.
3. If the machine also does heavy desktop work, prefer `light` or `shared` reserves, or the `1-hybrid` layout.
4. Install with `locaility install --layout ID --resources PRESET`, then add models (or use `llm-find need`).

## Canonical references

- [`docs/profiles/`](https://github.com/TunedChaos/locaility/tree/main/docs/profiles): one page per profile with example config entries.
- [`docs/resources.md`](https://github.com/TunedChaos/locaility/blob/main/docs/resources.md): reserve presets and app-guard behavior.
- [`docs/gateway-spec.md`](https://github.com/TunedChaos/locaility/blob/main/docs/gateway-spec.md): queue, swap, and idle-unload rules.