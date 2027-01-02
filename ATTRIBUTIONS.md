# Third-Party Attributions, Datasets, Harnesses & Model Families

`SPDX-License-Identifier: Apache-2.0`

This document provides required and courtesy attributions for third-party datasets, intelligence feeds, external user-space coding harnesses, inference runtimes, and open-weight model families integrated with or cataloged by **LocAIlity** (Copyright 2026 Tuned Chaos LLC).

- For LocAIlity's own dual-license split (AGPL-3.0-or-later code; Apache-2.0 rules and documentation), see [NOTICE](NOTICE), [LICENSE](LICENSE), [LICENSE-APACHE](LICENSE-APACHE), and [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md).
- For compiled binary dependencies (Rust crates, bundled SQLite C library, and embedded Dashboard JavaScript/CSS packages), see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
- For warranty disclaimers, non-redistribution boundaries, and user compliance responsibilities, see [DISCLAIMER.md](DISCLAIMER.md).

---

## 1. Agent Harness Intelligence & Optional User-Space Skills/MCP

### `RyanAlberts/best-of-Agent-Harnesses` (Dataset Metadata: `CC-BY-SA-4.0`)

When weekly or manual harness intelligence sync (`locaility harness intel sync`) is enabled, LocAIlity fetches upstream dataset JSON metadata into the local user-space cache `<state_dir>/harness_intel.json`. Pursuant to Section 3(a) of the Creative Commons Attribution-ShareAlike 4.0 International Public License:

- **Title:** best-of-Agent-Harnesses (`harnesses.json`, `changes.json`, `curation-queue.json`)
- **Author / Creator:** RyanAlberts ([https://github.com/RyanAlberts](https://github.com/RyanAlberts))
- **Source:** [https://github.com/RyanAlberts/best-of-Agent-Harnesses](https://github.com/RyanAlberts/best-of-Agent-Harnesses)
- **License:** Creative Commons Attribution-ShareAlike 4.0 International ([CC-BY-SA-4.0](https://creativecommons.org/licenses/by-sa/4.0/))
- **Modifications / Adaptation Notice:** LocAIlity parses, validates, and compacts numerical quality priors, recent change summaries, and graveyard integrity flags into `<state_dir>/harness_intel.json` while isolating `curation-queue.json` entries as `unvetted: true`.
- **ShareAlike Boundary Isolation:** No `CC-BY-SA-4.0` dataset material is bundled inside the `locaility` repository or compiled binary. The static operational catalog in [rules/harnesses.json](rules/harnesses.json) (CLI templates, config wiring paths, and clean-room capability rubrics) is independently authored for LocAIlity under `Apache-2.0`, and the Rust workspace source under `crates/` is licensed independently under `AGPL-3.0-or-later` (and Tuned Chaos LLC commercial licenses). Any redistributed copy or derivative of `<state_dir>/harness_intel.json` itself remains under `CC-BY-SA-4.0`.
- **Non-Endorsement:** Nothing in LocAIlity implies endorsement of LocAIlity or Tuned Chaos LLC by RyanAlberts.

### Optional External Skills & Advisor MCP (`MIT`)

- **Source:** `RyanAlberts/best-of-Agent-Harnesses` skills catalog and `io.github.RyanAlberts/agent-harnesses` (`uvx agent-harnesses-mcp`)
- **Author:** RyanAlberts
- **License:** MIT License
- **Boundary:** Never bundled in LocAIlity releases. Installed strictly on explicit user command (`locaility harness skills install` or `locaility harness mcp install --advisor`) directly into user space (`~/.agents/skills/<name>/`) with upstream `LICENSE.txt` preserved verbatim.

---

## 2. External Model Intelligence Feeds & Community Registries

When `locaility profile sync` or weekly background metadata refresh runs, LocAIlity caches normalized capability and pricing priors locally in `<state_dir>/model_intel.json` and `<state_dir>/model_profiles.cache.json` (metadata only; never model weights):

| Source | Publisher / Author | License / Terms | Purpose in LocAIlity |
|---|---|---|---|
| [TunedChaos/locaility-profiles](https://github.com/TunedChaos/locaility-profiles) | Tuned Chaos LLC & contributors | `CC0-1.0` (data) / `MIT` (scripts) | SLSA-attested per-family inference parameters, licensing tags, and cloud pricing |
| [TunedChaos/locaility-benchmarks](https://github.com/TunedChaos/locaility-benchmarks) | Tuned Chaos LLC & contributors | `CC0-1.0` (data) / `MIT` (scripts) | Deterministic median-aggregated local, LAN, and cloud benchmark leaderboard |
| [OpenRouter Models API](https://openrouter.ai/api/v1/models) | OpenRouter, Inc. | Public API metadata | Context window, tool-support signals, and non-zero paid cloud ROI baselines |
| [yyh-001/llm-value-rankings](https://github.com/yyh-001/llm-value-rankings) | `yyh-001` | `MIT` | Zero-key cold-start coding, reasoning, and intelligence index priors |
| [Hugging Face Hub API](https://huggingface.co) | Hugging Face, Inc. | Public Hub API metadata | Open-weight GGUF/SafeTensors file sizes, SHA-256 digests, and repo license tags |
| [Artificial Analysis API](https://artificialanalysis.ai) | Artificial Analysis | Optional BYOK API terms | Opt-in benchmark indices when `ARTIFICIAL_ANALYSIS_API_KEY` is set in user env |
| [The-Best-Codes/ai-model-directory](https://github.com/The-Best-Codes/ai-model-directory) | `The-Best-Codes` | `MIT` | Optional secondary open-model metadata directory (opt-in) |
| [ClawLabsAI/free-ai-models](https://github.com/ClawLabsAI/free-ai-models) | `ClawLabsAI` | `MIT` | Optional free-tier availability reference feed (opt-in) |

---

## 3. External Local Inference Runtimes (User-Installed, Not Bundled)

LocAIlity coordinates local inference servers installed separately on your host or LAN worker nodes. Tuned Chaos LLC does not bundle or redistribute these runtime binaries:

- **llama.cpp (`llama-server`):** Georgi Gerganov and `ggml-org/llama.cpp` contributors ([https://github.com/ggml-org/llama.cpp](https://github.com/ggml-org/llama.cpp)), licensed under the **MIT License**.
- **ik_llama.cpp:** Iwan Kawrakow and `ikawrakow/ik_llama.cpp` contributors ([https://github.com/ikawrakow/ik_llama.cpp](https://github.com/ikawrakow/ik_llama.cpp)), licensed under the **MIT License**.
- **MLX LM (`mlx_lm.server`):** Apple Inc. and `ml-explore/mlx-lm` contributors ([https://github.com/ml-explore/mlx-lm](https://github.com/ml-explore/mlx-lm)), licensed under the **MIT License**.
- **Ollama:** Ollama Inc. and `ollama/ollama` contributors ([https://github.com/ollama/ollama](https://github.com/ollama/ollama)), licensed under the **MIT License**.

---

## 4. Cataloged User-Space Coding Harnesses

The table below lists all external coding CLIs cataloged in [rules/harnesses.json](rules/harnesses.json). LocAIlity never bundles, links against, or redistributes any of these tools; each runs strictly as an external OS subprocess installed by the user from its upstream publisher under that publisher's license and Terms of Service.

<!-- BEGIN HARNESS_ATTRIBUTIONS -->
| Harness ID | Name | Tier | Upstream Repository | Publisher / Copyright | License | Boundary |
|---|---|---|---|---|---|---|
| `opencode` | opencode | `recommended` | [anomalyco/opencode](https://github.com/anomalyco/opencode) | Anomaly Innovations (anomalyco/opencode) | `MIT` | User-fetched subprocess (not bundled) |
| `cecli` | cecli | `recommended` | [dwash96/cecli](https://github.com/dwash96/cecli) | dwash96 and Aider contributors | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `aider` | Aider | `verified` | [Aider-AI/aider](https://github.com/Aider-AI/aider) | Paul Gauthier / Aider-AI | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `goose` | Goose | `verified` | [aaif-goose/goose](https://github.com/aaif-goose/goose) | Block, Inc. and AAIF Goose contributors | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `crush` | Crush | `verified` | [charmbracelet/crush](https://github.com/charmbracelet/crush) | Charmbracelet, Inc. | `FSL-1.1-MIT` | User-fetched subprocess (subject to upstream license/ToS) |
| `codex` | Codex CLI | `verified` | [openai/codex](https://github.com/openai/codex) | OpenAI | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `claude-code` | Claude Code | `verified` | [anthropics/claude-code](https://github.com/anthropics/claude-code) | Anthropic, PBC | `Proprietary` | User-fetched subprocess (subject to upstream license/ToS) |
| `qwen-code` | Qwen Code | `verified` | [QwenLM/qwen-code](https://github.com/QwenLM/qwen-code) | Alibaba Cloud / Qwen Team | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `kimi-code` | Kimi Code | `verified` | [MoonshotAI/kimi-code](https://github.com/MoonshotAI/kimi-code) | Moonshot AI | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `mistral-vibe` | Mistral Vibe | `verified` | [mistralai/mistral-vibe](https://github.com/mistralai/mistral-vibe) | Mistral AI | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `codewhale` | Codewhale | `verified` | [codewhale-ai/codewhale](https://github.com/codewhale-ai/codewhale) | codewhale-ai contributors | `MIT` | User-fetched subprocess (not bundled) |
| `oh-my-pi` | Oh My Pi | `verified` | [can1357/oh-my-pi](https://github.com/can1357/oh-my-pi) | can1357 and contributors | `MIT` | User-fetched subprocess (not bundled) |
| `pi` | Pi Coding Agent | `verified` | [badlogic/pi-mono](https://github.com/badlogic/pi-mono) | Mario Zechner (badlogic) | `MIT` | User-fetched subprocess (not bundled) |
| `cline` | Cline CLI | `verified` | [cline/cline](https://github.com/cline/cline) | Cline Bot Inc. | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `kilocode` | Kilo Code CLI | `verified` | [Kilo-Org/kilocode](https://github.com/Kilo-Org/kilocode) | Kilo-Org | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `continue` | Continue CLI | `verified` | [continuedev/continue](https://github.com/continuedev/continue) | Continue Dev, Inc. | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `gptme` | gptme | `verified` | [gptme/gptme](https://github.com/gptme/gptme) | Erik Bjareholt and gptme contributors | `MIT` | User-fetched subprocess (not bundled) |
| `hermes` | Hermes Agent | `verified` | [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent) | Nous Research | `MIT` | User-fetched subprocess (not bundled) |
| `forgecode` | ForgeCode | `verified` | [antinomyhq/forge](https://github.com/antinomyhq/forge) | Antinomy HQ | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `nanocoder` | Nanocoder | `verified` | [Nano-Collective/nanocoder](https://github.com/Nano-Collective/nanocoder) | Nano Collective | `MIT` | User-fetched subprocess (not bundled) |
| `letta-code` | Letta Code | `verified` | [letta-ai/letta-code](https://github.com/letta-ai/letta-code) | Letta AI | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `open-interpreter` | Open Interpreter | `verified` | [OpenInterpreter/open-interpreter](https://github.com/OpenInterpreter/open-interpreter) | Open Interpreter, Inc. | `MIT` | User-fetched subprocess (not bundled) |
| `jcode` | jcode | `community` | [jcode-sh/jcode](https://github.com/jcode-sh/jcode) | jcode-sh contributors | `MIT` | User-fetched subprocess (not bundled) |
| `octofriend` | Octofriend | `community` | [synthetic-lab/octofriend](https://github.com/synthetic-lab/octofriend) | Synthetic Lab | `MIT` | User-fetched subprocess (not bundled) |
| `code-puppy` | Code Puppy | `community` | [mpfaffenberger/code_puppy](https://github.com/mpfaffenberger/code_puppy) | Michael Pfaffenberger | `MIT` | User-fetched subprocess (not bundled) |
| `openhands` | OpenHands CLI | `community` | [All-Hands-AI/OpenHands](https://github.com/All-Hands-AI/OpenHands) | All Hands AI, Inc. | `MIT` | User-fetched subprocess (not bundled) |
| `mini-swe-agent` | mini-swe-agent | `community` | [SWE-agent/mini-swe-agent](https://github.com/SWE-agent/mini-swe-agent) | Princeton NLP / SWE-agent Team | `MIT` | User-fetched subprocess (not bundled) |
| `swe-agent` | SWE-agent | `community` | [SWE-agent/SWE-agent](https://github.com/SWE-agent/SWE-agent) | Princeton NLP / SWE-agent Team | `MIT` | User-fetched subprocess (not bundled) |
| `zero` | Zero | `community` | [gitlawb/zero](https://github.com/gitlawb/zero) | gitlawb contributors | `MIT` | User-fetched subprocess (not bundled) |
| `ante` | Ante | `community` | [ante-ai/ante](https://github.com/ante-ai/ante) | ante-ai contributors | `MIT` | User-fetched subprocess (not bundled) |
| `autohand` | Autohand | `community` | [autohand-ai/autohand](https://github.com/autohand-ai/autohand) | autohand-ai contributors | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `every-code` | Every Code | `community` | [just-every/code](https://github.com/just-every/code) | Every Inc. (just-every) | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `mimo-code` | MiMo Code | `community` | [XiaomiMiMo/mimo-code](https://github.com/XiaomiMiMo/mimo-code) | Xiaomi MiMo Team | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `fx` | fx CLI | `community` | [fx-sh/fx](https://github.com/fx-sh/fx) | fx-sh contributors | `MIT` | User-fetched subprocess (not bundled) |
| `prime-agent` | Prime Agent | `community` | [PrimeIntellect-ai/prime-agent](https://github.com/PrimeIntellect-ai/prime-agent) | Prime Intellect | `MIT` | User-fetched subprocess (not bundled) |
| `deepseek-harness` | DeepSeek Harness | `community` | [deepseek-ai/deepseek-harness](https://github.com/deepseek-ai/deepseek-harness) | DeepSeek | `MIT` | User-fetched subprocess (not bundled) |
| `deepagents` | Deep Agents CLI | `community` | [langchain-ai/deepagents](https://github.com/langchain-ai/deepagents) | LangChain, Inc. | `MIT` | User-fetched subprocess (not bundled) |
| `vtcode` | VT Code | `community` | [vinhnx/vtcode](https://github.com/vinhnx/vtcode) | Vinh Nguyen (vinhnx) | `MIT` | User-fetched subprocess (not bundled) |
| `neovate-code` | Neovate Code | `community` | [neovateai/neovate-code](https://github.com/neovateai/neovate-code) | Neovate AI | `MIT` | User-fetched subprocess (not bundled) |
| `rpi` | rpi (pi-rust) | `community` | [bigfish1913/pi-rust](https://github.com/bigfish1913/pi-rust) | bigfish1913 | `MIT` | User-fetched subprocess (not bundled) |
| `aichat` | AIChat | `utility` | [sigoden/aichat](https://github.com/sigoden/aichat) | sigoden | `MIT OR Apache-2.0` | User-fetched subprocess (not bundled) |
| `llm` | Datasette llm | `utility` | [simonw/llm](https://github.com/simonw/llm) | Simon Willison | `Apache-2.0` | User-fetched subprocess (not bundled) |
| `mods` | Charm Mods | `utility` | [charmbracelet/mods](https://github.com/charmbracelet/mods) | Charmbracelet, Inc. | `MIT` | User-fetched subprocess (not bundled) |
| `pr-agent` | PR-Agent | `utility` | [qodo-ai/pr-agent](https://github.com/qodo-ai/pr-agent) | Qodo AI (CodiumAI) | `AGPL-3.0-only` | User-fetched subprocess (subject to upstream license/ToS) |
<!-- END HARNESS_ATTRIBUTIONS -->

---

## 5. Open-Weight Model Families & Required Upstream Notices

LocAIlity does not distribute model weights. When you download, run, or stage open-weight models across your own cluster, upstream model licenses often impose attribution, Acceptable Use Policy (AUP), Monthly Active User (MAU), or non-commercial conditions. Major model license classes tracked by LocAIlity's `licensing` registry include:

| License ID | Upstream License / Terms | Commercial Use | Redistribution & Attribution Duties |
|---|---|---|---|
| `apache-2.0` | Apache License 2.0 (e.g. Qwen3/3.5/4, Mistral-Nemo/Small/Devstral) | Allowed | Preserve copyright, license, `NOTICE`, and state modifications |
| `mit` | MIT License (e.g. DeepSeek-R1, Microsoft BitNet b1.58 2B, Phi-4) | Allowed | Preserve copyright notice and MIT permission notice |
| `llama3` / `llama3.1` / `llama3.2` / `llama3.3` / `llama4` | Meta Llama Community License Agreements | Threshold & AUP (`< 700M` MAU at release) | Include copy of Llama License Agreement, prominently display **`"Built with Llama"`** on related UI/docs, and retain `"Llama"` prefix on derivatives |
| `gemma` | Google Gemma Terms of Use | Allowed subject to Gemma Prohibited Use Policy | Include Gemma Terms of Use notice and enforceable Prohibited Use restrictions on any redistribution |
| `tongyi-qianwen` | Alibaba Tongyi Qianwen License Agreement | Threshold (`< 100M` MAU without commercial license) | Preserve license agreement and attribution notices |
| `deepseek` | DeepSeek Model License Agreement | Allowed subject to Attachment A use restrictions | Include DeepSeek Model License and use-based restrictions on any redistribution |
| `nvidia-open-model` | NVIDIA Open Model License Agreement | Allowed subject to license terms | Preserve copyright and NVIDIA Open Model License notice |
| `cc-by-4.0` / `cc-by-sa-4.0` | Creative Commons Attribution / ShareAlike 4.0 | Allowed | Provide TASL attribution (and ShareAlike license on adaptations for `CC-BY-SA-4.0`) |
| `cc-by-nc-4.0` / `cc-by-nc-sa-4.0` | Creative Commons Attribution-NonCommercial 4.0 (e.g. Cohere Command-R / Aya) | **Non-Commercial Only** | Commercial use prohibited without separate publisher license; attribution required |
| `mistral-research` | Mistral AI Research License (MRL) | **Non-Commercial / Research Only** | Personal, research, or testing only; commercial deployment and third-party redistribution prohibited without Mistral commercial license |
| `msr` / `rail-nc` | Microsoft Research License / RAIL-NC | **Non-Commercial Only** | Academic/research use only; review upstream repository LICENSE before use or transfer |

> **Conditional Llama Notice:** When a user downloads, configures, or serves any Meta Llama family model (or Llama-derived quantized/fine-tuned checkpoint) through LocAIlity, that deployment is **"Built with Llama"** and subject to the applicable Meta Llama Community License Agreement and Acceptable Use Policy published by Meta Platforms, Inc. LocAIlity dynamically surfaces the `"Built with Llama"` badge in `locaility credits`, `GET /admin/licenses`, and the Dashboard footer whenever a Llama-licensed model is configured.
