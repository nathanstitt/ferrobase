# Spike (sub-project 0)

Throwaway code that answered the 9 spike questions of `docs/specs/2026-11-30-ferrobase-design.md`. The results are in `answers/` (start with `answers/SUMMARY.md`).

Not in git, and made again by these steps:
- `fixture/node_modules`: `cd fixture && pnpm install`, then apply `patches/one-2.24.0-updates-runtime-url.patch` to `node_modules/one`.
- `fixture/assets/logo.png`: `scripts/make-fixture-assets.sh`.
- `fixture/ios`, `fixture/android` and the release binaries in `reference/bin/`: the build commands in `docs/plans/2026-11-30-spike.md`, Task 1.
- `hermes/bin/`: `hermes/build.sh <tag>` for the two tags in `answers/VERSIONS.md`. `spike-build` does not compile without them.
- `target/`: `cargo build --release -p spike-build`.
