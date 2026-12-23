## Summary

<!-- Describe what this pull request changes and why. Link related issues (for example: Closes #123). -->

## Checklist

- [ ] Targets `dev` (unless promoting a release to `main`)
- [ ] Tests pass (`cargo test --manifest-path gateway/Cargo.toml --locked` and `python3 -m unittest discover -s tests -v`)
- [ ] `./scripts/scrub-check.sh` reports `scrub: clean` and `./scripts/sync-wiki.sh --dry-run` passes
- [ ] Updated `README.md`, relevant `docs/` and `profiles/` files, and affected `docs/wiki/` pages so documentation matches the state landing on `main`

## Contributor License Agreement (CLA)

- [ ] I confirm that I have the legal authority to submit this contribution and agree to the Contributor License Agreement (ICLA/CCLA) in `CONTRIBUTING.md` (retaining my copyright while granting Tuned Chaos LLC rights to distribute under both open-source and commercial licenses).
