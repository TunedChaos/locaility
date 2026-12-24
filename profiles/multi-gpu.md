# Profile: multi-gpu (vLLM or SGLang)

> **Status: Experimental / community-verified.** Multi-GPU detection, power-of-2 / odd / heterogeneous slot planning, GPU pinning (`CUDA_VISIBLE_DEVICES`, `HIP_VISIBLE_DEVICES`, `ROCR_VISIBLE_DEVICES`), and vLLM/SGLang orchestration are verified by automated unit and mock tests in CI, while live single-host multi-GPU hardware testing is community-verified. Please share real-hardware test reports or fixes on [issue #8](https://github.com/flyingmongoose/locaility/issues/8).

For servers with two or more NVIDIA or AMD data center or workstation GPUs. Each slot runs its own vLLM or SGLang server on its own GPUs (tensor parallel across the GPUs in that slot). Both engines batch many requests at once, so the slot concurrency cap is high (8 by default) and the gateway mostly governs swaps and caps.

## Install the runtime

- vLLM: `pip install vllm` in a virtual environment (see https://docs.vllm.ai for ROCm builds). The kit runs `vllm serve`.
- SGLang: `pip install sglang[all]` (see https://docs.sglang.ai). The kit runs `python3 -m sglang.launch_server`; set `python` in the config to your virtual environment's interpreter.
- Choose with `locaility install --runtime vllm` or `--runtime sglang`.

## Sizing

Run `locaility plan --profile multi-gpu` to see the layouts that fit. The planner uses:

- weights: parameters x bits per weight / 8, plus 5 percent and 1 GiB for runtime buffers,
- KV cache: a rough per-token cost that grows with model size, times the context length,
- headroom: with the default `shared` reserve, 15 percent of the memory (at least 2 GiB) is never planned, so the machine stays responsive. The `resources` config section changes this (see docs/resources.md).

Each model's `memory_gib` in the config is its total estimate (weights plus KV cache at its context). A model only loads into a slot whose `memory_gib` is at least that large. If you raise a model's context, raise its estimate too.

The planner handles power-of-2, odd, and heterogeneous GPU rigs:

- Power-of-2 GPU counts (2, 4, 8, 16) offer layouts that divide evenly with `tensor_parallel_size` (for example, 8 GPUs of 80 GB can be 1 model across 8 GPUs, 2 across 4, 4 across 2, or 8 single-GPU models).
- Odd / non-power-of-2 GPU counts (such as 3x H100) avoid invalid TP=3 by using `pipeline_parallel_size` for the 1-slot layout, offering `2-mixed` (`[0, 1]` TP=2 plus `[2]` TP=1) for 3 GPUs, and offering 1-GPU-per-slot layouts (`3` slots).
- Heterogeneous GPUs (differing VRAM) offer per-GPU isolated slots with explicit `gpus: [index]` and per-card VRAM budgets.

GPUs are pinned to slots via `CUDA_VISIBLE_DEVICES`, `HIP_VISIBLE_DEVICES`, and `ROCR_VISIBLE_DEVICES` using `slots[].gpus` (or sequential order when omitted); set `no_gpu_pinning: true` to turn that off. Use `models.*.max_replicas` (> 1) to distribute concurrent load across multiple slots with least-in-flight dispatch, and `models.*.pin` to restrict a model to specific slots or `node:<name>`. For networked multi-machine pools, see [distributed.md](distributed.md) and [docs/distributed.md](../docs/distributed.md).

## Sample config

```json
{
  "runtime": "vllm",
  "backend_port": 18766,
  "slots": [
    {
      "name": "slot1",
      "role": "general",
      "memory_gib": 272,
      "max_concurrency": 8,
      "tensor_parallel_size": 4
    },
    {
      "name": "slot2",
      "role": "code",
      "memory_gib": 272,
      "max_concurrency": 8,
      "tensor_parallel_size": 4
    }
  ],
  "models": {
    "large-general": {
      "source": "your-org/your-large-model-FP8",
      "memory_gib": 250,
      "size_gib": 180,
      "context": 65536,
      "roles": [
        "general"
      ]
    },
    "large-coder": {
      "source": "your-org/your-coder-model",
      "memory_gib": 200,
      "size_gib": 140,
      "context": 65536,
      "roles": [
        "code"
      ]
    }
  }
}
```
