LocAIlity is built to stay on your own machine: the gateway binds to 127.0.0.1 by default, keeps
prompt and response text out of `locaility.db` and logs (with opt-out private `0600` `queue.db`
storage for queued-prompt inspection), and ships signed release binaries with reproducible source
builds (`--from-source`).
This page covers the security posture, the dual license split, the trademark rules, and what a
contributor must do before a pull request can merge.

## Security model

### Loopback bind and Host allowlist

The gateway binds to 127.0.0.1 by default (`gateway.host`). Every request passes a strict `Host`
header allowlist controlled by `gateway.allowed_hosts`:

- Loopback names and addresses, plus the configured bind host, always pass.
- Entries must be exact hostnames or IP literals, matched case-insensitively. Wildcards are not
  accepted because they would reintroduce DNS rebinding through subdomains.
- Bound to a wildcard address with an empty allowlist, only loopback and IP-literal Hosts pass.
- A missing, malformed, duplicated, or unlisted Host is rejected with `403 host_forbidden`.

That is the DNS-rebinding defense: a rebinding name that resolves to 127.0.0.1 is never on the
allowlist, so it cannot ride a browser origin into your local endpoint.

### CSRF and content-type gauntlet

Mutating methods (POST, PUT, PATCH, DELETE) and dashboard WebSocket upgrades additionally run CSRF
checks on `Sec-Fetch-Site` and `Origin`, plus a JSON `Content-Type` rule. Violations return
`403 csrf_forbidden` or `415 unsupported_media_type`.

### Admin authentication

Admin endpoints live under `/admin`. If the environment variable named by `gateway.admin_token_env`
is set, admin requests must present `Authorization: Bearer <token>`; otherwise they are open to
loopback clients only. `GET /admin/live` enforces admin auth first (`401`) and then the
live-content rules (`403 live_forbidden`).

`Authorization` on ordinary proxied requests is ignored by default and is never forwarded upstream
unless `gateway.forward_auth` is true.

### Secret guard and thought-signature sanitization

Before a request is queued or proxied, the gateway scans the body for secret-looking material (API
keys, tokens, private key blocks). `gateway.secret_guard` picks the mode:

| Mode | Behavior |
|---|---|
| `redact` | Default. Replaces detections and records the count. |
| `block` | Returns `400 secret_detected`, naming detected kinds only, never the secret bytes. |
| `off` | Disables the scan. |

`gateway.sanitize_thought_signatures` (default true) strips foreign provider reasoning and thought
signature blobs so a local backend never receives provider material it cannot verify or replay.
Plain text, thinking and summary text, and tool call structures are preserved.

### What is stored, and what never is

`locaility.db` holds metadata, telemetry, and counts only. The `usage` table records timestamps,
agent, tag, model, slot, endpoint, status, outcome, token totals, queue and latency times, and
stream flag. Prompt and response text is never written to `locaility.db` or logs, and a million
usage rows are roughly 150 MB at most.

Active live streaming output stays strictly in memory: each slot keeps the last 16 KiB of prompt
and output plus a 400-character preview. For crash-durable Upcoming queue inspection and
non-retryable cancellation, waiting prompts are mirrored after `secret_guard` redaction into a
separate private (`0600`) SQLite WAL store (`queue.db`, or optional Valkey) and deleted
immediately on completion, cancel, disconnect, or timeout; set
`queue_store.persist_queued_prompts: false` (or `backend: "memory"`) to keep queued prompts
strictly in memory without creating `queue.db`. `dashboard.live_content` turns live prompt and
output serving off entirely, and content is served only to loopback clients or to an admin-token
holder.

### Signed release binaries and reproducible source builds

Releases publish prebuilt archives for Linux (`x86_64`, `aarch64`), macOS (`arm64`), and Windows
(`x86_64`) alongside `SHA256SUMS` and GitHub SLSA build provenance attestations (`gh attestation
verify`). The deterministic installers (`scripts/install.sh` and `scripts/install.ps1`) fail closed
on any checksum mismatch. Building from source remains a first-class path via `--from-source` or
`cargo build --release --locked` in `gateway/`.

### Verified remote profile registry and zero-telemetry contributions

LocAIlity ships core provider and starter local profiles inside `rules/model_profiles.json`
(Layer 0) and optionally overlays a verified community cache (`<state_dir>/model_profiles.cache.json`,
Layer 1) from [`TunedChaos/locaility-profiles`](https://github.com/TunedChaos/locaility-profiles).

- **Zero background fetches during inference:** Remote sync runs only during explicit network
  commands (`locaility install`, `locaility update`, `llm-find get --download`, or
  `locaility profile sync`), subject to a 24-hour TTL. Disable it anytime with `--offline` or
  `locaility configure --set profile_sync=off`.
- **Fail-closed integrity, SLSA provenance, and anti-poisoning validation:** Bundles are bounded to
  `<= 2 MiB` and `<= 4,096` patterns, downloaded over HTTPS TLS 1.2+ (plaintext HTTP is rejected for
  non-loopback URLs), verified against `SHA256SUMS`, verified against GitHub OIDC SLSA v1
  build-provenance attestations (`gh attestation verify --repo TunedChaos/locaility-profiles
  --signer-workflow TunedChaos/locaility-profiles/.github/workflows/publish-bundle.yml
  --source-ref refs/heads/main --deny-self-hosted-runners`) whenever `gh` is authenticated (enforce
  strictly with `locaility profile sync --require-attestation` or `preferences.require_attestation=true`),
  and validated per entry both before caching and again on read. Remote bundles cannot set `extra_body`,
  raw free-form `notes`, `policy: "enforce"`, out-of-range parameters, overly broad or bare-brand
  glob patterns, URLs, shell metacharacters, PII/private IPs, or prompt-injection markers. Any
  violation rejects the bundle and preserves the previous verified cache.
- **Zero-telemetry opt-in contributions:** `locaility profile contribute <MODEL>` never runs
  automatically and skips models already covered by Layer 0 or Layer 1. Hardware is anonymized to
  a coarse VRAM/RAM bracket (`gpu-24g`, `unified-32g`, `cpu-only`), the generated JSON passes both
  `verify_scrubbed` PII checks and the anti-poisoning schema validator, and the exact verbatim JSON
  is shown on screen for explicit `[y/N]` user confirmation before opening a GitHub draft PR (or
  saving locally with `--no-pr` / `--out`).

### Remote nodes

Multi-node setups add per-node transport, signing, identity pinning, and CA verification.
`GET /admin/nodes` exposes the non-secret indicators (`transport`, `signed`, `identity_pinned`,
`ca_verified`) alongside health state. Runtime-registered webhooks are limited to hosts listed in
`gateway.webhook_allowed_hosts`, their secret environment variables must start with
`LOCAILITY_WEBHOOK_`, and runtime hooks cannot set a CA bundle: custom CA bundles belong in
`config.json`. See [docs/distributed.md](https://github.com/TunedChaos/locaility/blob/main/docs/distributed.md)
and [[Multi-Node and Distributed|Multi-Node-and-Distributed]].

## Dual licensing

LocAIlity is dual-licensed by Tuned Chaos LLC. The split is enumerated in
[NOTICE](https://github.com/TunedChaos/locaility/blob/main/NOTICE):

| Track | Covers | License |
|---|---|---|
| Code | `gateway/` (except `gateway/README.md`), `dashboard/`, `bin/`, `scripts/`, `packaging/`, `tests/`, `.github/` | AGPL-3.0-or-later, [LICENSE](https://github.com/TunedChaos/locaility/blob/main/LICENSE) |
| Rules and docs | `rules/`, `docs/`, `profiles/`, `README.md`, `INSTALL.md`, `STABILITY.md`, `SECURITY.md`, `COMMERCIAL-LICENSE.md`, `CONTRIBUTING.md`, `TRADEMARK.md`, `ATTRIBUTIONS.md`, `DISCLAIMER.md`, `THIRD_PARTY_NOTICES.md`, `gateway/README.md` | Apache-2.0, [LICENSE-APACHE](https://github.com/TunedChaos/locaility/blob/main/LICENSE-APACHE) |

Third-party dataset TASL notices (`RyanAlberts/best-of-Agent-Harnesses`), model-intel feeds, external coding harnesses, and open-weight model family notices live in [ATTRIBUTIONS.md](https://github.com/TunedChaos/locaility/blob/main/ATTRIBUTIONS.md); compiled Rust, SQLite, and frontend dependency notices live in [THIRD_PARTY_NOTICES.md](https://github.com/TunedChaos/locaility/blob/main/THIRD_PARTY_NOTICES.md); and non-distributor boundaries plus warranty disclaimers live in [DISCLAIMER.md](https://github.com/TunedChaos/locaility/blob/main/DISCLAIMER.md) (all accessible offline via `locaility credits` and `GET /admin/licenses`).

GitHub Wiki pages live in [docs/wiki](https://github.com/TunedChaos/locaility/tree/main/docs/wiki)
under Apache-2.0 and auto-sync to the Wiki on pushes to `main`. Edit them there, not in the Wiki UI.

### Commercial licensing

A commercial license removes the AGPL copyleft and network-use source-disclosure obligations, for
shared internal clusters, proprietary modifications, OEM, appliance, platform, and SaaS embedding,
plus optional support, SLAs, signed binaries, and SBOMs. All 105 transitive Rust gateway crates are
permissive (MIT, Apache-2.0, BSD, Zlib, Unicode-3.0) with zero copyleft dependencies, so a
commercial deployment carries no third-party copyleft obligations beyond LocAIlity's own terms.
Request terms from `support@tunedchaos.com` with your scope and support needs. Details in
[COMMERCIAL-LICENSE.md](https://github.com/TunedChaos/locaility/blob/main/COMMERCIAL-LICENSE.md) and
the standard commercial agreement template in
[docs/commercial-license-template.md](https://github.com/TunedChaos/locaility/blob/main/docs/commercial-license-template.md).

## Trademark policy

The names "LocAIlity", its logos, and its branding are trademarks of Tuned Chaos LLC. The
open-source licenses grant copyright and patent rights only; they grant no trademark rights.

Permitted: truthful reference to official unmodified releases ("uses LocAIlity", "based on LocAIlity
1.x"), factual compatibility statements that do not imply endorsement, and community blogs, talks,
tutorials, and reviews.

Not permitted: using the name as the primary name of a commercial product, service, platform, or
organization, or using the name, logos, or branding in a way that implies sponsorship, partnership,
or endorsement.

Forks are welcome with conditions: use a distinct name and branding, remove LocAIlity logos and
marks, and state clearly that the project is an unofficial fork or derivative. Full text in
[TRADEMARK.md](https://github.com/TunedChaos/locaility/blob/main/TRADEMARK.md).

## Contributing

[CONTRIBUTING.md](https://github.com/TunedChaos/locaility/blob/main/CONTRIBUTING.md) is the
full policy. The short version:

- Branch names: `feat/*`, `fix/*`, `docs/*`, and similar prefixes such as `refactor/*`, `test/*`.
  Commit messages are semantic (`feat: ...`, `fix: ...`, `docs: ...`).
- Pull requests target the `main` branch.
- Hygiene: no em-dashes or en-dashes, no personal names, no private RFC1918 addresses, no hostnames.
  Verify with `./scripts/scrub-check.sh` and expect `scrub: clean`.
- 750 lines is the cap per code file; refactor into short-named subdirectories past that, and keep
  logic DRY.
- Rust: `cargo fmt` and `cargo clippy --all-targets -- -D warnings` must pass with zero warnings.
- Any behavior or flag change updates `README.md` and the relevant `docs/` files in the same PR,
  including the [gateway spec](https://github.com/TunedChaos/locaility/blob/main/docs/gateway-spec.md)
  when it covers the behavior.
- Wiki edits are verified with `./scripts/sync-wiki.sh --dry-run`.

Run the full release preflight (or individual verification checks) before opening a pull request; see [STABILITY.md](https://github.com/TunedChaos/locaility/blob/main/STABILITY.md) for the `1.x` compatibility contract and [docs/release-checklist.md](https://github.com/TunedChaos/locaility/blob/main/docs/release-checklist.md) for the full release checklist:

```sh
./scripts/release-preflight.sh --base origin/main
```

Or run each gate individually:

```sh
cargo fmt --manifest-path gateway/Cargo.toml --check
cargo clippy --manifest-path gateway/Cargo.toml --locked --all-targets -- -D warnings
cargo-deny --manifest-path gateway/Cargo.toml --locked check advisories licenses sources
cargo test --manifest-path gateway/Cargo.toml --locked
./scripts/check-interface-freeze.sh
./scripts/check-docs-sync.sh
./scripts/sync-wiki.sh --dry-run
./scripts/check-no-python.sh
./scripts/check-file-size.sh
./scripts/scrub-check.sh
```

### Contributor License Agreement

Every external contribution is submitted under a CLA. It does not transfer copyright: you retain
ownership and grant Tuned Chaos LLC a perpetual, worldwide, non-exclusive, no-charge, royalty-free,
irrevocable copyright and patent license to distribute the contribution under both license tracks,
and you represent that you have the legal authority to submit it.

- Individual CLA: confirm in the pull request; the PR template includes the confirmation.
- Corporate CLA: email `support@tunedchaos.com` when your employer holds rights in the work.

Pull requests not covered by a signed or confirmed CLA cannot be merged.

## Related pages

- [[Getting Started|Getting-Started]]
- [[Architecture and Hybrid Workflow|Architecture-and-Hybrid-Workflow]]
- [[Multi-Node and Distributed|Multi-Node-and-Distributed]]
- [[CLI and MCP Reference|CLI-and-MCP-Reference]]
- [[Dashboard, ROI, and Energy|Dashboard-ROI-and-Energy]]
- [[Troubleshooting and FAQ|Troubleshooting-and-FAQ]]
