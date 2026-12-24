# Profile: mlx-apple (Apple Silicon, MLX)

> **Status: Experimental / community-verified.** Apple Silicon detection, unified-memory sizing, macOS `arm64` prebuilt binaries, and `mlx_lm.server` process orchestration are verified by automated unit and mock tests in CI, while live Apple Silicon hardware testing is community-verified. Please share real-hardware test reports or fixes on [issue #7](https://github.com/flyingmongoose/locaility/issues/7).

For Macs with Apple Silicon. Memory is unified, so the GPU budget is a share of system RAM. Each slot runs its own `mlx_lm.server` process.

## Install the runtime

- `pip install mlx-lm` (Python 3.9 or newer, in a virtual environment). Make sure `mlx_lm.server` is on PATH or set `server_bin`.
- MLX models are usually published as ready-made 4-bit or 8-bit conversions; `source` is a Hugging Face repo id or a local folder.

## Sizing

Run `locaility plan --profile mlx-apple` to see the layouts that fit. The planner uses:

- weights: parameters x bits per weight / 8, plus 5 percent and 1 GiB for runtime buffers,
- KV cache: a rough per-token cost that grows with model size, times the context length,
- headroom: with the default `shared` reserve, 15 percent of the memory (at least 2 GiB) is never planned, so the machine stays responsive. The `resources` config section changes this (see docs/resources.md).

Each model's `memory_gib` in the config is its total estimate (weights plus KV cache at its context). A model only loads into a slot whose `memory_gib` is at least that large. If you raise a model's context, raise its estimate too.

macOS keeps part of unified memory for the system; the planner's headroom covers that, but close large apps before loading big models. Rules of thumb at 32K context: 32 GB Macs fit about 14B at 8-bit or 27B at 4-bit in one slot; 64 GB fits about 32B at 8-bit; 128 GB fits about 70B at 8-bit.

## Sample config

```json
{
  "runtime": "mlx",
  "backend_port": 18766,
  "slots": [
    {
      "name": "slot1",
      "role": "general",
      "memory_gib": 40.8,
      "max_concurrency": 1,
      "tensor_parallel_size": 1
    }
  ],
  "models": {
    "general-model": {
      "source": "your-org/your-model-4bit",
      "memory_gib": 24,
      "size_gib": 18,
      "context": 32768,
      "roles": [
        "general"
      ]
    }
  }
}
```
