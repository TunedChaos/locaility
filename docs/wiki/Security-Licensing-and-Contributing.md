# Security, Licensing, and Contributing

LocAIlity is built to stay on your own machine: the gateway binds to 127.0.0.1 by default, keeps
prompt and response text out of every persisted artifact, and ships as source you build yourself.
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

The SQLite database holds metadata and counts only. The `usage` table records timestamps, agent,
tag, model, slot, endpoint, status, outcome, token totals, queue and latency times, and stream flag.
Prompt and response text is never stored, and a million usage rows are roughly 150 MB at most.

Live content is the single place prompt text is exposed, and it is memory only: each slot keeps the
last 16 KiB of prompt and output plus a 400-character preview, never written to the database or
logs. `dashboard.live_content` turns it off entirely, and content is served only to loopback clients
or to an admin-token holder.

### Source-only distribution

The project ships source, never compiled binaries. `locaility install` builds `gateway/` on your
machine with `cargo build --release --locked`, checks the binary's `/health`, and installs it into
the launcher directory. You can read and reproduce every byte you run.

### Remote nodes

Multi-node setups add per-node transport, signing, identity pinning, and CA verification.
`GET /admin/nodes` exposes the non-secret indicators (`transport`, `signed`, `identity_pinned`,
`ca_verified`) alongside health state. Runtime-registered webhooks are limited to hosts listed in
`gateway.webhook_allowed_hosts`, their secret environment variables must start with
`LOCAILITY_WEBHOOK_`, and runtime hooks cannot set a CA bundle: custom CA bundles belong in
`config.json`. See [docs/distributed.md](https://github.com/flyingmongoose/locaility/blob/main/docs/distributed.md)
and [[Multi-Node and Distributed|Multi-Node-and-Distributed]].

## Dual licensing

LocAIlity is dual-licensed by Tuned Chaos LLC. The split is enumerated in
[NOTICE](https://github.com/flyingmongoose/locaility/blob/main/NOTICE):

| Track | Covers | License |
|---|---|---|
| Code | `gateway/` (except `gateway/README.md`), `src/`, `bin/`, `scripts/`, `tests/`, `.github/` | AGPL-3.0-or-later, [LICENSE](https://github.com/flyingmongoose/locaility/blob/main/LICENSE) |
| Rules and docs | `rules/`, `docs/`, `profiles/`, `AGENTS.md`, `README.md`, `INSTALL.md`, `COMMERCIAL-LICENSE.md`, `CONTRIBUTING.md`, `TRADEMARK.md`, `gateway/README.md` | Apache-2.0, [LICENSE-APACHE](https://github.com/flyingmongoose/locaility/blob/main/LICENSE-APACHE) |

GitHub Wiki pages live in [docs/wiki](https://github.com/flyingmongoose/locaility/tree/main/docs/wiki)
under Apache-2.0 and auto-sync to the Wiki on pushes to `main`. Edit them there, not in the Wiki UI.

### Commercial licensing

A commercial license removes the AGPL copyleft and network-use source-disclosure obligations, for
shared internal clusters, proprietary modifications, OEM, appliance, platform, and SaaS embedding,
plus optional support, SLAs, signed binaries, and SBOMs. All 105 transitive Rust gateway crates are
permissive (MIT, Apache-2.0, BSD, Zlib, Unicode-3.0) with zero copyleft dependencies, so a
commercial deployment carries no third-party copyleft obligations beyond LocAIlity's own terms.
Request terms from `support@tunedchaos.com` with your scope and support needs. Details in
[COMMERCIAL-LICENSE.md](https://github.com/flyingmongoose/locaility/blob/main/COMMERCIAL-LICENSE.md).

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
[TRADEMARK.md](https://github.com/flyingmongoose/locaility/blob/main/TRADEMARK.md).

## Contributing

[CONTRIBUTING.md](https://github.com/flyingmongoose/locaility/blob/main/CONTRIBUTING.md) is the
full policy. The short version:

- Branch names: `feat/*`, `fix/*`, `docs/*`, and similar prefixes such as `refactor/*`, `test/*`.
  Commit messages are semantic (`feat: ...`, `fix: ...`, `docs: ...`).
- Pull requests target the `dev` branch.
- Hygiene: no em-dashes or en-dashes, no personal names, no private RFC1918 addresses, no hostnames.
  Verify with `./scripts/scrub-check.sh` and expect `scrub: clean`.
- 750 lines is the cap per code file; refactor into short-named subdirectories past that, and keep
  logic DRY.
- Rust: `cargo fmt` and `cargo clippy --all-targets -- -D warnings` must pass with zero warnings.
- Keep all documentation (`docs/`, `profiles/`, `INSTALL.md`, `CONTRIBUTING.md`), `README.md`,
  and GitHub Wiki pages (`docs/wiki/`) up to date with the current state of the project on `main`:
  update them in the same commit or PR as any feature, behavior, flag, config, endpoint, or
  workflow change (including the [gateway spec](https://github.com/flyingmongoose/locaility/blob/main/docs/gateway-spec.md)
  when applicable), and audit parity before promoting `dev` to `main`. See
  [AGENTS.md](https://github.com/flyingmongoose/locaility/blob/main/AGENTS.md).
- Verify wiki edits with `./scripts/sync-wiki.sh --dry-run`; never edit pages directly in the
  GitHub Wiki UI.

Run both suites before opening a pull request:

```sh
cargo test --manifest-path gateway/Cargo.toml --locked
python3 -m unittest discover -s tests -v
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
