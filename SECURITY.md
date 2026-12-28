# Security Policy

## Reporting a Vulnerability

Please report suspected security vulnerabilities, sandbox/auth bypasses, or supply-chain issues **privately** using GitHub Private Vulnerability Reporting:

- https://github.com/TunedChaos/locaility/security/advisories/new

Please do not open public issues or pull requests containing live exploit payloads or unredacted secrets.

## Supported Versions

Security fixes land on `main` and ship in the latest tagged `0.x.y` release. Run `locaility update-check` to inspect available updates.

## Core Security Architecture

- **Zero telemetry during inference:** LocAIlity never transmits usage, prompt, or model telemetry. Network calls occur only on explicit user commands (`locaility install`, `locaility update`, `llm-find get --download`, `locaility profile sync`, or `locaility profile contribute` after interactive `[y/N]` confirmation).
- **HTTP & node transport protections:** The gateway enforces a strict `Host` header allowlist (DNS-rebinding defense), `Origin` / `Sec-Fetch-Site` + `Content-Type` CSRF checks on mutating routes and WebSocket upgrades, configurable outbound secret redaction/blocking, and bearer-token + HMAC-SHA256 request signing with timestamp/nonce replay protection for remote worker nodes.
- **Fail-closed community profile sync:** Remote profile bundles from [`TunedChaos/locaility-profiles`](https://github.com/TunedChaos/locaility-profiles) are bounded to `<= 2 MiB` and `<= 4,096` patterns, fetched over TLS 1.2+, checked against `SHA256SUMS`, verified against GitHub OIDC SLSA v1 build-provenance attestations via `gh attestation verify` when `gh` is authenticated (or enforced strictly via `--require-attestation` / `preferences.require_attestation`), and sanitized entry-by-entry on both write and cache load (forbidding `extra_body`, raw prose `notes`, and `"policy": "enforce"`).
- **Immutable, SLSA-attested releases:** All workflow actions are pinned to full 40-character commit SHAs. Binary and profile releases are immutable on GitHub and include SLSA v1 build-provenance attestations:

```sh
sha256sum -c SHA256SUMS

gh attestation verify locaility-v*-*.tar.gz \
  --repo TunedChaos/locaility \
  --signer-workflow TunedChaos/locaility/.github/workflows/release.yml \
  --source-ref refs/heads/main \
  --deny-self-hosted-runners
```
