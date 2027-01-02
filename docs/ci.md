<!-- docs/ci.md -->
<!-- SPDX-License-Identifier: Apache-2.0 -->

# CI runner routing

Linux and macOS jobs in [`.github/workflows/ci.yml`](../.github/workflows/ci.yml) and the compute jobs in [`.github/workflows/weekly-ecosystem-verify.yml`](../.github/workflows/weekly-ecosystem-verify.yml) choose a runner at runtime. Windows CI jobs stay on GitHub-hosted runners. Release builds, wiki sync, and the weekly issue reporter also stay on GitHub-hosted runners.

## Toggle

Repository variables enable each OS independently:

| Variable | When `true` | Labels |
| --- | --- | --- |
| `SELF_HOSTED_LINUX` | Trusted Linux jobs use the Linux self-hosted runner | `self-hosted`, `Linux`, `X64`, `tc-trusted` |
| `SELF_HOSTED_MACOS` | Trusted macOS jobs use the macOS self-hosted runner | `self-hosted`, `macOS`, `ARM64`, `tc-trusted-macos` |

If a variable is unset or not exactly `true`, that OS keeps using the current GitHub-hosted runner (`ubuntu-latest` or `macos-latest`). Set the variable to `false` or delete it to turn routing off. GitHub does not fail over from self-hosted to hosted runners, so the workflow always names the runner explicitly.

## Trust rules

Self-hosted labels are used only when every condition below is true. Otherwise the job stays on a GitHub-hosted runner.

- The repository owner is `TunedChaos`.
- `github.actor` and `github.triggering_actor` are `flyingmongoose`.
- The event is `push`, `workflow_dispatch`, or `schedule`, or it is a `pull_request` whose head repository is this repository.

Fork pull requests, `pull_request_target`, and other actors never receive self-hosted labels. The shared selector is [`.github/workflows/select-runners.yml`](../.github/workflows/select-runners.yml).

## Self-hosted job hygiene

Self-hosted runners are unprivileged: jobs do not use `sudo`, `apt-get`, or Docker. A job that may run on self-hosted must not reference any Docker-based action, because the runner builds every referenced Docker action during job setup even when that step is later skipped. Linux supply-chain checks run the pinned `cargo deny` CLI on both hosted and self-hosted runners. Missing Rust, Node.js, jq, or cargo-deny are installed into the runner account home directory. Playwright installs Chromium without the hosted `--with-deps` helper, so the Linux runner needs Chromium runtime libraries already present. macOS self-hosted jobs set `CARGO_BUILD_JOBS=2` and `RUST_TEST_THREADS=2`. Hosted macOS jobs keep the default Cargo and test parallelism. After each self-hosted job, bulky workspace artifacts are removed and the Cargo registry cache is pruned if it grows past 3 GiB.
