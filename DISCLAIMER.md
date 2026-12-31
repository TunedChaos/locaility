# Disclaimer of Warranty, Limitation of Liability & Third-Party Risk Allocation

`SPDX-License-Identifier: Apache-2.0`

LocAIlity is local-first AI routing, scheduling, and agent-orchestration software developed by **Tuned Chaos LLC**. By installing, configuring, or operating LocAIlity (under either its open-source dual-license tracks or a commercial license agreement, except solely to the extent expressly agreed otherwise in a signed written commercial agreement with Tuned Chaos LLC), you acknowledge and agree to the following boundaries and risk allocations.

## 1. Non-Distributor Posture (User-Directed Third-Party Fetches Only)

LocAIlity is local orchestration software only. **Tuned Chaos LLC does not host, mirror, bundle, sell, sublicense, or redistribute third-party AI model weights, external inference engine binaries (such as `llama.cpp`, `ik_llama.cpp`, `mlx-lm`, or `ollama`), third-party coding harness binaries, community skills, or external Model Context Protocol (MCP) servers.**

Whenever you invoke commands or UI actions such as `llm-find get --download`, `locaility harness select <id> --install`, `locaility harness skills install`, or `locaility harness mcp install`, your machine fetches those artifacts directly from their respective upstream publishers and public package registries (such as Hugging Face, GitHub, PyPI, npm, or crates.io) at your explicit direction and into your own user space.

## 2. Third-Party Model Licenses, Thresholds, Acceptable Use & Outputs

1. **Informational Metadata Only (Not Legal Advice):** Any license identifiers, commercial-use indicators, redistribution classifications, attribution badges, or cloud pricing figures displayed by LocAIlity, `rules/model_profiles.json`, or `TunedChaos/locaility-profiles` are best-effort informational conveniences only. Model creators may amend license terms, Monthly Active User (MAU) or revenue thresholds, Acceptable Use Policies, or pricing without notice. **Nothing in LocAIlity or its documentation constitutes legal advice.**
2. **Authoritative Upstream Terms Govern:** Your download, storage, LAN cluster staging, commercial deployment, fine-tuning, or redistribution of any model weights is governed exclusively by the license agreement published by the upstream model creator (including, where applicable, Meta Llama Community Licenses and required `"Built with Llama"` notices, Google Gemma Terms of Use and Prohibited Use Policies, Alibaba Tongyi Qianwen commercial thresholds, DeepSeek Model Licenses, Mistral Research Licenses, and Creative Commons Non-Commercial `CC-BY-NC-4.0` licenses).
3. **LAN Worker Staging Responsibility:** Multi-node model staging (`POST /models/stage` and `POST /admin/nodes/{name}/stage`) is intended solely for internal transfers across machines owned or controlled by the same individual or legal entity. You are solely responsible for ensuring that copying model weights across machines in your environment complies with the upstream model license and export-control laws.
4. **Model Outputs:** Large language models can produce inaccurate, incomplete, insecure, biased, or infringing outputs. You are solely responsible for reviewing, testing, and validating all model-generated code, text, commands, and decisions before relying on or deploying them.

## 3. Autonomous Agent Execution, Workspace Mutations & Cloud Spend

LocAIlity coordinates coding harnesses and AI agents that may read files, modify source code, execute shell commands, run builds and tests, or escalate requests to paid cloud APIs when configured by you:

- **Workspace & System Risk:** Autonomous or semi-autonomous agents can delete or corrupt files, introduce software defects or security vulnerabilities, execute unintended system commands, or expose local data. Always use version control, sandboxes, backups, and least-privilege credentials.
- **API & Electricity Costs:** Cloud fallback routing, pricing estimates, ROI savings calculations, and reference electricity metrics (`$0.16/kWh` USD baseline or configured tariff) are telemetry estimates only, not billing guarantees. You remain solely responsible for monitoring and paying any cloud provider charges or utility costs incurred by your workloads.

## 4. Third-Party Coding Harnesses, Vendor Terms of Service & Trademarks

- **Subprocess Isolation & Vendor Terms:** Cataloged coding harnesses execute strictly as separate user-installed OS processes. Wiring an external CLI through isolated environment files (`~/.config/locaility/harnesses/<id>.env`) or OpenAI/Anthropic-compatible base URLs does not modify third-party binaries, bypass authentication or access controls, or grant any exemption from third-party vendor Terms of Service (including Anthropic, OpenAI, Google, Cursor, Charmbracelet, or Qodo agreements). You are solely responsible for ensuring your use of any third-party CLI complies with your agreement with that vendor.
- **Trademarks & Non-Endorsement:** All third-party product names, model names, logos, and brands referenced in LocAIlity catalogs, documentation, or UI are the property of their respective owners. Their nominative listing indicates technical interoperability or benchmark measurement only and implies zero affiliation, partnership, sponsorship, or endorsement by or of Tuned Chaos LLC.

## 5. "AS IS" Warranty Disclaimer & Limitation of Liability

TO THE MAXIMUM EXTENT PERMITTED BY APPLICABLE LAW, LOCAILITY AND ALL ASSOCIATED RULES, PROFILES, BENCHMARKS, METADATA FEEDS, AND DOCUMENTATION ARE PROVIDED **"AS IS"** AND **"AS AVAILABLE"**, WITHOUT WARRANTY OF ANY KIND, EXPRESS, IMPLIED, OR STATUTORY, INCLUDING WITHOUT LIMITATION ANY WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE, TITLE, ACCURACY, QUIET ENJOYMENT, OR NON-INFRINGEMENT.

IN NO EVENT SHALL TUNED CHAOS LLC, ITS MEMBERS, OFFICERS, CONTRIBUTORS, OR LICENSORS BE LIABLE FOR ANY INDIRECT, INCIDENTAL, SPECIAL, CONSEQUENTIAL, EXEMPLARY, OR PUNITIVE DAMAGES, OR FOR ANY LOSS OF DATA, SOURCE CODE, PROFITS, REVENUE, GOODWILL, BUSINESS INTERRUPTION, UNAUTHORIZED CLOUD API SPEND, OR THIRD-PARTY LICENSE / TERMS-OF-SERVICE ENFORCEMENT CLAIMS, ARISING OUT OF OR IN CONNECTION WITH THE USE OF OR INABILITY TO USE LOCAILITY OR ANY THIRD-PARTY MODEL, RUNTIME, HARNESS, SKILL, OR FEED, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGES.

---

Copyright 2026 Tuned Chaos LLC
