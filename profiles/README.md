# Profiles

`locaility detect` picks one of these from your hardware; `locaility install --profile NAME` overrides it.

| Profile | Hardware | Runtime | Slot concurrency | Verification status |
|---|---|---|---|---|
| [llamacpp-single](llamacpp-single.md) | one NVIDIA or AMD GPU, 4 GiB or more | llama.cpp (router mode) | 1 per slot | Verified on real hardware (Linux `x86_64` AMD/NVIDIA) |
| [multi-gpu](multi-gpu.md) | two or more NVIDIA or AMD GPUs | vLLM or SGLang | 8 per slot | Experimental / community-verified ([#8](https://github.com/flyingmongoose/locaility/issues/8)) |
| [distributed](distributed.md) | networked multi-node / mixed GPUs | Coordinator + `locaility-node` | per-slot | Verified on real hardware |
| [mlx-apple](mlx-apple.md) | Apple Silicon | MLX | 1 per slot | Experimental / community-verified ([#7](https://github.com/flyingmongoose/locaility/issues/7)) |
| [cpu](cpu.md) | no usable GPU | llama.cpp on CPU | 1 per slot | Verified on real hardware |

Every profile uses the same config format (see docs/gateway-spec.md, section 4): a `slots` list from the capacity planner and a `models` map. Model names in these files are placeholders, not recommendations.

The planner also offers opt-in layouts that are not profiles of their own. The [hybrid GPU + CPU layout](hybrid-gpu-cpu.md) (planner option `1-hybrid`, verified on real hardware) pairs one large GPU slot with one small dedicated CPU slot on `llamacpp-single` machines with enough spare RAM; small tasks run on the CPU slot without evicting the warm GPU model. Prebuilt signed binaries and installers are built and tested in CI for Linux (`x86_64`, `aarch64`), macOS (`arm64`), and Windows (`x86_64`).
