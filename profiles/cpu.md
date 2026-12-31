# Profile: cpu (no supported GPU)

For machines without a usable GPU. Models run on the CPU through llama.cpp, using system RAM. Expect a few tokens per second on 7B to 8B models; anything above about 14B will be very slow. CPU inference still pays off for first drafts, triage, and summaries that would otherwise go to a cloud model.

## Install the runtime

- Build llama.cpp with its default CPU backend, or install a release binary: https://github.com/ggml-org/llama.cpp
- Optional specialized CPU engines: set `"runtime": "ik_llamacpp"` (SIMD-tuned GGUF fork for `IQ4_NL` / `Q4_0` CPU kernels) or `"runtime": "bitnet"` (`bitnet.cpp` 1.58-bit ternary CPU inference for ultra-low-RAM laptops and edge machines), with optional `"server_bin"` pointing at the compiled server binary.
- `locaility detect` and `llm-find fit` automatically inspect CPU SIMD extensions (`AVX-512 VNNI/BF16`, `AMX`, `AVX2`, `ARM NEON/dotprod/i8mm`), NUMA topology, and estimated DDR bandwidth to predict cold-start `tok/s` priors.
- The installer sets `threads` to your thread count minus two so the machine stays usable; lower it if needed.

## Sizing

Run `locaility plan --profile cpu` to see the layouts that fit. The planner uses:

- weights: parameters x bits per weight / 8, plus 5 percent and 1 GiB for runtime buffers,
- KV cache: a rough per-token cost that grows with model size, times the context length,
- headroom: with the default `shared` reserve, 15 percent of the memory (at least 2 GiB) is never planned, so the machine stays responsive. The `resources` config section changes this (see docs/resources.md).

Each model's `memory_gib` in the config is its total estimate (weights plus KV cache at its context). A model only loads into a slot whose `memory_gib` is at least that large. If you raise a model's context, raise its estimate too.

Prefer small models (1B to 8B) at Q4_K_M or Q5_K_M, and keep context modest (8K to 16K) to save RAM and time.

## Sample config

```json
{
  "runtime": "llamacpp",
  "backend_port": 18766,
  "threads": 14,
  "slots": [
    {
      "name": "slot1",
      "role": "general",
      "memory_gib": 27.2,
      "max_concurrency": 1,
      "tensor_parallel_size": 1
    }
  ],
  "models": {
    "small-general": {
      "source": "your-org/your-small-model-GGUF:Q4_K_M",
      "memory_gib": 6.5,
      "size_gib": 4.9,
      "context": 16384,
      "roles": [
        "general"
      ]
    }
  }
}
```
