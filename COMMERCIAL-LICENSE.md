# Commercial Licensing

LocAIlity is dual-licensed by Tuned Chaos LLC:

- **Open source.** The code is licensed under AGPL-3.0-or-later (see `LICENSE`); the rules and documentation are licensed under Apache-2.0 (see `LICENSE-APACHE`). These licenses are free for use under their terms.
- **Commercial.** Tuned Chaos LLC offers commercial licenses that remove the AGPL's copyleft and network-use source-disclosure obligations, so LocAIlity can be used inside proprietary environments.

## What a commercial license covers

- Shared internal GPU clusters and enterprise deployments where legal or policy restricts AGPL software.
- Proprietary modifications and closed-source extensions of the gateway.
- OEM, appliance, platform, and SaaS embedding of LocAIlity into commercial offerings.
- Optional support, SLAs, signed binaries, and SBOMs.

## Supply chain

All 105 transitive Rust gateway crates and all bundled Dashboard runtime libraries use permissive open-source licenses (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0, BSL-1.0, Unlicense, and Public Domain SQLite), with zero copyleft dependencies compiled into the binary (see `THIRD_PARTY_NOTICES.md`). A commercial deployment therefore carries no compiled third-party copyleft obligations beyond LocAIlity's own license terms.

## Scope and third-party exclusions

A Tuned Chaos LLC commercial license covers **only** Tuned Chaos LLC's copyright and patent rights in LocAIlity's own software, rules, and documentation. Because LocAIlity never bundles or redistributes third-party model weights, external inference runtimes (`llama.cpp`, `mlx-lm`, `ollama`), or external user-space coding harnesses (`rules/harnesses.json`), a commercial license from Tuned Chaos LLC does **not** grant, sublicense, waive, or indemnify rights under any third-party model license (such as `CC-BY-NC-4.0`, Mistral Research License, Google Gemma Terms, or Meta Llama / Qwen commercial thresholds) or third-party CLI Terms of Service. Customers remain responsible for selecting models and external tools whose upstream licenses permit their intended commercial deployment (see [ATTRIBUTIONS.md](ATTRIBUTIONS.md) and [DISCLAIMER.md](DISCLAIMER.md)).

For Tuned Chaos LLC's standard commercial AGPL-exemption terms, third-party exclusion clauses, customer indemnification allocation, and Order Form schedule, see [docs/commercial-license-template.md](docs/commercial-license-template.md).

## Requesting a commercial license

Contact Tuned Chaos LLC at support@tunedchaos.com with:

- Your organization name.
- Deployment scope (machines, clusters, sites, or products involved).
- Support needs (standard support, SLA, signed binaries, SBOM, or none).

Tuned Chaos LLC will respond with terms and pricing.

---

Copyright 2026 Tuned Chaos LLC