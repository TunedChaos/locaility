# Layout: hybrid GPU + CPU (issue #27)

This is not a detected profile. It is an opt-in slot layout for the `llamacpp-single` profile on a machine with one discrete GPU: one large GPU slot keeps the full VRAM budget, and a small dedicated CPU slot is carved out of the spare system RAM headroom. Small, triage-style tasks run on the CPU slot while the GPU slot stays warm, so quick work never evicts the big model.

The capacity planner offers this layout as option `1-hybrid` whenever the profile's runtime is `llamacpp`, the profile is not `cpu`, and at least 3 GiB of system RAM remains spare after the RAM reserve. CPU-only machines and the vLLM, SGLang, and MLX profiles keep their existing layouts.

## When to use it

- You run one large model for coding, reasoning, and drafting and want small models (triage, classification, short summaries) to run at the same time without evicting it.
- Your spare system RAM is large enough that a 7B to 14B class model at a small quant fits comfortably next to your daily work.
- You are fine with a few tokens per second on the small model; CPU inference is slower than GPU by a wide margin, but it is free of VRAM pressure.

## Install

```
locaility plan --profile llamacpp-single
locaility install --profile llamacpp-single --layout 1-hybrid
```

The planner prints both layouts; pick `1-hybrid` by id or name. The install writes two slots:

- `slot1`: the general GPU slot, sized from the GPU memory budget, unchanged from the plain layout.
- `slot2`: the CPU slot, `device: "cpu"` and `keep_warm: true`, sized from the spare RAM beyond the RAM reserve with one extra GiB of OS headroom.

## How the CPU slot works

- The slot's explicit `device: "cpu"` field is what triggers the isolation. The gateway spawns a dedicated llama-server for the slot (process key `server-<slot>`, port `backend_port + slot index`) with `--n-gpu-layers 0`, `--models-max 1`, a capped `--threads` count, and the CUDA, HIP, ROCR, and Vulkan device visibility variables emptied, so the process cannot touch any GPU.
- The main router's `--models-max` counts only the non-CPU slots, so the GPU router never tries to serve the CPU model.
- The CPU slot enforces only the RAM reserve before a load; it never waits on VRAM headroom, and its reserve queue lane is independent of the GPU lane. A busy GPU reserve never blocks a CPU load.
- The slot is kept warm by default (`keep_warm: true`), so the idle reaper never unloads it. Set `keep_warm: false` and an `idle_timeout_s` if you would rather free the RAM when the small model goes unused.
- The auto selector routes small and triage tasks to the CPU slot when it is empty or already holds a small model, and leaves the GPU slot alone for large tasks.

## Sample config

The slots below are what `locaility install --layout 1-hybrid` writes (sizes depend on your hardware); the model entries are placeholders. See docs/gateway-spec.md, section 4, for the full config format.

```json
{
  "runtime": "llamacpp",
  "backend_port": 18766,
  "slots": [
    {
      "name": "slot1",
      "role": "general",
      "memory_gib": 13.6,
      "max_concurrency": 1,
      "tensor_parallel_size": 1
    },
    {
      "name": "slot2",
      "role": "small",
      "memory_gib": 7.0,
      "max_concurrency": 1,
      "tensor_parallel_size": 1,
      "device": "cpu",
      "keep_warm": true
    }
  ],
  "models": {
    "general-model": {
      "source": "your-org/your-general-model-GGUF:Q4_K_M",
      "memory_gib": 12.5,
      "context": 32768
    },
    "small-cpu-model": {
      "source": "your-org/your-small-model-GGUF:Q4_K_M",
      "memory_gib": 5.5,
      "context": 8192,
      "device": "cpu",
      "roles": ["small"]
    }
  }
}
```

Set a model's `device` to `"cpu"` or `"gpu"` to force it onto one device class, or pin it with `"pin": "device:cpu"` or `"pin": "device:gpu"`. The default `"any"` fits either slot.

## Tuning

- `slots[].idle_timeout_s`: per-slot idle unload timeout; overrides the gateway default (`gateway.idle_timeout_s`, default 900 seconds). `0` disables reaping for the slot. `keep_warm: true` wins over both.
- `resources.reserved_ram` (see docs/resources.md): the CPU slot is sized from what is left after this reserve, so raising the reserve shrinks the CPU slot.
- If the CPU slot feels slow, lower its model size or context, or raise `resources.reserved_cpu_threads` to cap how many cores llama-server uses and keep the machine responsive.