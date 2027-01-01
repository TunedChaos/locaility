# Tuned Chaos LLC Commercial License Agreement Template (LocAIlity)

`SPDX-License-Identifier: Apache-2.0`

> **IMPORTANT NOTICE (DRAFTING TEMPLATE - NOT LEGAL ADVICE):** This document is Tuned Chaos LLC's baseline commercial AGPL-exemption agreement template for **LocAIlity**. It is provided for transparency and contracting preparation only, does not constitute legal advice, and creates no binding license unless and until a bilateral Order Form incorporating these terms is executed in writing by an authorized officer of **Tuned Chaos LLC** (`support@tunedchaos.com`) and Customer. Both parties should have qualified legal counsel review any final agreement before execution.

---

## 1. Parties and Structure

This Commercial Software License Agreement ("**Agreement**") is entered into as of the Effective Date set forth in **Schedule A (Commercial Order Form)** by and between:

- **Licensor:** **Tuned Chaos LLC** ("**Tuned Chaos**" or "**Licensor**"), contact: `support@tunedchaos.com`; and
- **Customer:** The legal entity identified as Customer in Schedule A ("**Customer**").

This Agreement governs Customer's commercial use of the **LocAIlity Software** (defined below) free from the copyleft and network source-disclosure obligations of the GNU Affero General Public License v3.0 (`AGPL-3.0-or-later`), subject to timely payment of the Fees and strict compliance with the scope and exclusions herein.

---

## 2. Definitions

- **"LocAIlity Software"** means solely the original first-party gateway, CLI (`locaility`, `llm-use`, `llm-ask`, `llm-find`, `locaility-node`, `locaility-mcp`), Dashboard UI, configuration rules, and documentation authored and owned by Tuned Chaos LLC in the `TunedChaos/locaility` repository as delivered or tagged under the covered version(s) in Schedule A.
- **"Compiled Permissive Dependencies"** means the third-party permissive open-source Rust crates, bundled Public Domain SQLite engine, and permissive JavaScript/CSS frontend libraries compiled into prebuilt LocAIlity binaries, as inventoried in [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md).
- **"Excluded Third-Party Assets"** means any and all software, weights, binaries, services, APIs, skills, plugins, or datasets not authored and owned by Tuned Chaos LLC, including without limitation:
  1. **Third-Party AI Model Weights & Checkpoints** (including GGUF, SafeTensors, quantized derivatives, adapters, and fine-tunes from publishers or community quantizers such as Meta Llama, Google Gemma, Alibaba Qwen, DeepSeek, Mistral AI, Microsoft, NVIDIA, TII Falcon, Cohere, OpenAI, Anthropic, or Hugging Face repositories);
  2. **External Inference Runtimes & Drivers** (including `llama.cpp`, `ik_llama.cpp`, `BitNet`, `KTransformers`, `AirLLM`, `vLLM`, `SGLang`, `mlx-lm`, `ollama`, CUDA, ROCm, Metal, and Vulkan toolchains);
  3. **External Coding Harnesses, Skills & MCP Servers** (including all third-party CLIs, IDE extensions, and packages cataloged in `rules/harnesses.json` and [ATTRIBUTIONS.md](../ATTRIBUTIONS.md), such as `opencode`, `aider`, `cecli`, `goose`, `codex`, `claude-code`, `cursor-cli`, `copilot-cli`, `windsurf`, `crush`, `cline`, `continue`, and optional `agent-harnesses` skills or MCP packages);
  4. **External Datasets, Benchmarks & Metadata Feeds** (including `RyanAlberts/best-of-Agent-Harnesses` under `CC-BY-SA-4.0` / `MIT`, `yyh-001/llm-value-rankings`, OpenRouter catalog APIs, and Hugging Face Hub metadata APIs); and
  5. **Third-Party Cloud AI & SaaS Providers** accessed using Customer's own credentials or API keys.

---

## 3. Commercial License Grant and Restrictions

### 3.1 First-Party Commercial Grant (AGPL Exemption)

Subject to Customer's timely payment of all Fees in Schedule A and continuous compliance with this Agreement, Tuned Chaos grants Customer a non-exclusive, non-transferable, non-sublicensable (except to Authorized Affiliates or Permitted Contractors expressly listed in Schedule A), worldwide license during the License Term, under Tuned Chaos LLC's own copyright and patent rights in the LocAIlity Software, to:

1. Install and operate the LocAIlity Software internally across Customer's covered machines, clusters, or sites up to the Licensed Deployment Scope in Schedule A without triggering `AGPL-3.0` Section 13 network source-disclosure obligations;
2. Create internal proprietary modifications or integrations to the LocAIlity Software without being required to release Customer's proprietary modifications under `AGPL-3.0`; and
3. Only if **OEM / Embedded Distribution** is expressly checked and paid for in Schedule A, distribute unmodified or authorized embedded binaries of the LocAIlity Software as an integrated component of Customer's named Commercial Product, provided Customer preserves all copyright notices and [THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md) attributions required by Compiled Permissive Dependencies.

### 3.2 License Restrictions

Except as expressly permitted in Schedule A (or as independently permitted under the open-source `AGPL-3.0-or-later` / `Apache-2.0` licenses if Customer elects to comply in full with those open-source licenses instead), Customer shall not:

- Resell, rent, lease, white-label, or offer the standalone LocAIlity Software as a managed competing routing gateway service to unaffiliated third parties unless OEM / Managed Service rights are purchased in Schedule A;
- Remove, obscure, or alter Tuned Chaos LLC copyright notices, `THIRD_PARTY_NOTICES.md`, or required upstream model/dataset attribution notices; or
- Represent that Tuned Chaos LLC has certified, licensed, or approved Customer's third-party model weights, AI outputs, or regulatory compliance.

---

## 4. Explicit Carve-Out of Excluded Third-Party Assets (No Sublicense)

### 4.1 Non-Distributor Architecture

Customer acknowledges that LocAIlity is local orchestration software only and that **Tuned Chaos LLC does not host, mirror, bundle, sell, distribute, or sublicense any Excluded Third-Party Assets**. Whenever Customer or Customer's personnel, scripts, or agents invoke commands or Dashboard actions (including `llm-find get --download`, `POST /models/stage`, `locaility harness select --install`, interactive PTY installers, or skill/MCP installers), Customer's own machines fetch those Excluded Third-Party Assets directly from their upstream publishers or registries.

### 4.2 Zero Grant or Waiver of Third-Party Rights

**NOTHING IN THIS AGREEMENT GRANTS, SUBLICENSES, WAIVES, MODIFIES, OR INDEMNIFIES ANY RIGHTS OR OBLIGATIONS UNDER ANY THIRD-PARTY LICENSE OR TERMS OF SERVICE.** Without limiting the foregoing:

1. This Agreement does **not** authorize commercial use of non-commercial models (such as `CC-BY-NC-4.0`, `CC-BY-NC-SA-4.0`, Mistral Research License, Microsoft Research License, or `RAIL-NC` weights);
2. This Agreement does **not** waive monthly active user (MAU), revenue, naming, or `"Built with Llama"` attribution conditions under community licenses (such as Meta Llama Community Licenses, Google Gemma Terms of Use, Alibaba Tongyi Qianwen Research/Commercial licenses, NVIDIA Open Model License, or DeepSeek Model License);
3. This Agreement does **not** grant seats, subscriptions, or redistribution rights for proprietary or source-available coding harnesses (such as Anthropic Claude Code, Cursor CLI, GitHub Copilot CLI, Windsurf, Charmbracelet Crush `FSL-1.1-MIT`, or Sourcegraph Amp); and
4. Catalog license badges, sidecars (`.license.json`), and `GET /admin/licenses` / `locaility credits` reports inside the LocAIlity Software are best-effort informational metadata only and do not replace review by Customer's own legal counsel.

### 4.3 Customer Compliance & LAN Cluster Boundary

Customer is solely responsible for:

- Auditing and complying with the upstream license, Acceptable Use Policy (AUP), export-control rules, and Terms of Service governing every Excluded Third-Party Asset used by Customer;
- Ensuring that any multi-node LAN model weight staging (`POST /models/stage` / `same_entity_cluster` attestation) occurs strictly across machines owned or controlled by the same authorized legal entity where permitted by the applicable upstream model license; and
- All charges, token usage, and API fees incurred on Customer's third-party cloud provider accounts.

---

## 5. Autonomous Agent Execution & Operational Risk Allocation

LocAIlity coordinates autonomous and semi-autonomous coding agents, PTY install sessions, local and remote model servers, and user-configured commands capable of modifying files, executing code, and interacting with networked systems. **Customer assumes sole responsibility for:**

- Configuring sandboxes, OS permissions, network firewalls, backups, human approval hooks (`PreToolUse`), and secret-management policies across Customer's infrastructure;
- Reviewing, testing, and validating all AI-generated code, diffs, prompts, and command executions prior to deployment; and
- Any data loss, unintended command execution, downtime, or defective output produced by models or external harnesses routed through the LocAIlity Software.

---

## 6. Warranties and Disclaimers

### 6.1 Limited First-Party Performance Warranty (Optional Enterprise Tier Only)

If and only if **Enterprise Support & SLA** is purchased in Schedule A, Tuned Chaos warrants for thirty (30) days following initial delivery that the unmodified LocAIlity Software will perform materially in accordance with its published documentation in `docs/gateway-spec.md`. Customer's exclusive remedy and Tuned Chaos's entire liability for breach of this limited warranty shall be commercially reasonable efforts to repair or replace the non-conforming LocAIlity Software, or if Tuned Chaos determines repair is impracticable, a pro-rata refund of prepaid unused License Fees for the affected period.

### 6.2 General Disclaimer

EXCEPT AS EXPRESSLY STATED IN SECTION 6.1 (WHEN APPLICABLE), THE LOCAILITY SOFTWARE IS PROVIDED **"AS IS"** AND **"AS AVAILABLE"**, AND TUNED CHAOS LLC EXPRESSLY DISCLAIMS ALL OTHER WARRANTIES, EXPRESS, IMPLIED, OR STATUTORY, INCLUDING IMPLIED WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE, TITLE, NON-INFRINGEMENT, ACCURACY OF CATALOG METADATA, AND QUIET ENJOYMENT. **TUNED CHAOS LLC MAKES ZERO WARRANTIES OF ANY KIND RESPECTING ANY EXCLUDED THIRD-PARTY ASSETS OR ANY AI MODEL OUTPUTS.**

---

## 7. Indemnification

### 7.1 Customer Indemnification of Tuned Chaos LLC

Customer shall defend, indemnify, and hold harmless Tuned Chaos LLC and its members, officers, employees, and contractors from and against any third-party claims, regulatory actions, damages, fines, settlements, and reasonable attorneys' fees arising out of or relating to:

1. Customer's acquisition, hosting, quantization, LAN staging, redistribution, or commercial use of any **Excluded Third-Party Assets** (including any alleged breach of third-party model weight licenses, MAU thresholds, Acceptable Use Policies, or external harness Terms of Service);
2. Customer's inputs, prompts, training or fine-tuning datasets, or AI-generated outputs;
3. Modifications or combinations of the LocAIlity Software not authored by Tuned Chaos LLC; or
4. Customer's breach of Section 3 (License Restrictions) or Section 4 (Excluded Third-Party Assets).

### 7.2 Optional Licensor First-Party IP Indemnity (Enterprise Tier Only)

Only if expressly elected in Schedule A, Tuned Chaos shall defend Customer against unaffiliated third-party claims alleging that the unmodified first-party Rust/TypeScript source code authored by Tuned Chaos LLC in the LocAIlity Software directly infringes a valid United States copyright or trade secret, subject to the Liability Cap in Section 8. Tuned Chaos shall have **no** obligation or liability under this Section 7.2 for any claim arising from: (a) **Excluded Third-Party Assets** or Compiled Permissive Dependencies; (b) combinations of the LocAIlity Software with third-party models, harnesses, hardware, or data; (c) Customer modifications or configurations; or (d) use of a superseded version after Tuned Chaos makes a non-infringing update available.

---

## 8. Limitation of Liability

TO THE MAXIMUM EXTENT PERMITTED BY APPLICABLE LAW:

1. **Exclusion of Consequential Damages:** IN NO EVENT SHALL TUNED CHAOS LLC BE LIABLE FOR ANY INDIRECT, INCIDENTAL, SPECIAL, CONSEQUENTIAL, EXEMPLARY, OR PUNITIVE DAMAGES, OR FOR ANY LOSS OF PROFITS, REVENUE, GOODWILL, DATA, COMPUTE CREDITS, OR BUSINESS INTERRUPTION, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGES.
2. **Aggregate Liability Cap:** TUNED CHAOS LLC'S TOTAL CUMULATIVE LIABILITY ARISING OUT OF OR RELATED TO THIS AGREEMENT (WHETHER IN CONTRACT, TORT, NEGLIGENCE, STRICT LIABILITY, OR INDEMNITY) SHALL NOT EXCEED THE ACTUAL LICENSE FEES PAID BY CUSTOMER TO TUNED CHAOS LLC UNDER SCHEDULE A DURING THE TWELVE (12) MONTHS IMMEDIATELY PRECEDING THE EVENT GIVING RISE TO LIABILITY.
3. **Zero Liability for Excluded Third-Party Assets:** TUNED CHAOS LLC SHALL HAVE **ZERO ($0.00) LIABILITY** FOR ANY CLAIM, AUDIT, PENALTY, OR DAMAGE ARISING FROM EXCLUDED THIRD-PARTY ASSETS OR AI MODEL OUTPUTS.

---

## 9. Term, Termination, and General Provisions

- **Term & Termination:** This Agreement commences on the Effective Date and continues for the License Term in Schedule A unless terminated earlier. Either party may terminate for material breach not cured within thirty (30) days after written notice (ten (10) days for non-payment). Upon expiration or termination without renewal, Customer's commercial AGPL-exemption rights cease immediately, and Customer must either cease commercial use or comply in full with the public `AGPL-3.0-or-later` / `Apache-2.0` open-source licenses. Sections 2, 4, 5, 6.2, 7, 8, and 9 survive termination.
- **Export & Sanctions Compliance:** Customer represents that it is not subject to U.S. or applicable export sanctions and will not use the LocAIlity Software in violation of export-control laws.
- **Governing Law & Entire Agreement:** Governed by the laws of the jurisdiction of organization of Tuned Chaos LLC (excluding conflict-of-law rules). This Agreement together with Schedule A constitutes the entire agreement respecting the commercial license of the LocAIlity Software and supersedes prior proposals or purchase-order boilerplate. Amendments require a written instrument signed by both parties.

---

## Schedule A: Commercial Order Form (Fill-In Block)

| Field | Value |
|---|---|
| **Effective Date** | `YYYY-MM-DD` |
| **Licensor** | Tuned Chaos LLC (`support@tunedchaos.com`) |
| **Customer Legal Name & Jurisdiction** | `[Customer Entity Name, State/Country]` |
| **Customer Billing & Legal Notice Address** | `[Address & Email]` |
| **Covered LocAIlity Version(s)** | `v0.27.x and 12 months of minor updates` |
| **Deployment Scope** | `[e.g., Internal Enterprise Cluster up to N Nodes / Seats]` |
| **OEM / Embedded Redistribution Included?** | `[ ] No (Internal / Hosted SaaS Use Only)` / `[ ] Yes (Named Product: ________)` |
| **Enterprise Support / First-Party IP Indemnity Elected?** | `[ ] No (Standard AGPL Exemption)` / `[ ] Yes (Per Attached SLA Addendum)` |
| **Excluded Third-Party Assets Acknowledged?** | `[x] Yes - Customer independently licenses all model weights, runtimes, and external harnesses (Section 4)` |
| **License Term** | `[12 Months from Effective Date]` |
| **Annual License Fee & Payment Terms** | `USD $[Amount], Net 30` |

**AGREED AND ACCEPTED:**

- **Tuned Chaos LLC:** By: `________________________` Name: `________________` Title: `________________` Date: `__________`
- **Customer:** By: `________________________` Name: `________________` Title: `________________` Date: `__________`
