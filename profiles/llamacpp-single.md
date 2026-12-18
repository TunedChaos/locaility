# Profile: llamacpp-single (one GPU, llama.cpp)

For a machine with one discrete NVIDIA or AMD GPU with at least 4 GiB of VRAM. Models are GGUF files served by one `llama-server` in router mode; the kit sets `--models-max` to your slot count, and the gateway decides what loads where.

## Install the runtime

- Build or download a recent llama.cpp release that has router mode (`--models-preset`, `--models-max`): https://github.com/ggml-org/llama.cpp
- NVIDIA: build with CUDA (`-DGGML_CUDA=ON`). AMD: build with HIP (`-DGGML_HIP=ON`) or Vulkan (`-DGGML_VULKAN=ON`).
- Make sure `llama-server` is on PATH, or set `server_bin` in the config.

## Sizing

Run `locaility plan --profile llamacpp-single` to see the layouts that fit. The planner uses:

- weights: parameters x bits per weight / 8, plus 5 percent and 1 GiB for runtime buffers,
- KV cache: a rough per-token cost that grows with model size, times the context length,
- headroom: with the default `shared` reserve, 15 percent of the memory (at least 2 GiB) is never planned, so the machine stays responsive. The `resources` config section changes this (see docs/resources.md).

Each model's `memory_gib` in the config is its total estimate (weights plus KV cache at its context). A model only loads into a slot whose `memory_gib` is at least that large. If you raise a model's context, raise its estimate too.

Rules of thumb at 32K context: 12 GiB fits about 8B at Q6_K to Q8_0; 16 GiB about 14B at Q4_K_M; 24 GiB about 27B to 32B at Q4_K_M; split the same card into two slots to run a general model next to a small coding or embeddings model.

## Sample config

Model names and sources below are placeholders. Pick real models that fit your slots.

```json
{
  "runtime": "llamacpp",
  "backend_port": 18766,
  "defaults": {
    "flash-attn": "on",
    "cache-type-k": "q8_0",
    "cache-type-v": "q8_0"
  },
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
      "role": "code",
      "memory_gib": 6.8,
      "max_concurrency": 1,
      "tensor_parallel_size": 1
    }
  ],
  "models": {
    "general-model": {
      "source": "your-org/your-general-model-GGUF:Q4_K_M",
      "memory_gib": 12.5,
      "size_gib": 8.4,
      "context": 32768,
      "roles": [
        "general"
      ],
      "pick": "drafting, summaries, analysis"
    },
    "small-coder": {
      "source": "/path/to/small-coder-Q6_K.gguf",
      "memory_gib": 6.2,
      "size_gib": 5.5,
      "context": 16384,
      "roles": [
        "code"
      ],
      "pin": "slot2"
    }
  }
}
```
