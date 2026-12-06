# Vendored: `oxc_react_compiler` from Oxc 0.158.0

This directory is a copy of the crate `oxc_react_compiler` from the Oxc repository. Do not edit it. A test
(`vendored_copy` in `crates/ferrobase-react-compiler/tests/vendored.rs`) fails when a file of `vendor/` (this
directory and the two files beside it) is not the file that this document records.

## Source

- Repository: https://github.com/oxc-project/oxc
- Tag: `crates_v0.158.0` (the Oxc release of the Oxc crates that Rolldown =1.3.2 uses)
- Commit: `74e5e665ab8227c3d43abf3ce0e4383830e80c12` ("release(crates): oxc v0.158.0 (#29091)", 2026-11-09)
- Directory in the repository: `crates/oxc_react_compiler`
- Copied on: 2026-12-06
- Licence: MIT, in `LICENSE` (Copyright (c) Meta Platforms, Inc. and affiliates; Copyright (c) 2026-present
  VoidZero Inc. & Contributors).

The crate's own manifest at this tag says `version = "0.143.0"` and `publish = false`: Oxc stopped the
releases of this crate after 0.143.0 and did not change its version. The source is the source of Oxc 0.158.0.
This workspace names it by the tag's version, 0.158.0 (`COMPILER_VERSION` in
`crates/ferrobase-react-compiler/src/lib.rs`).

## Why it is vendored

`oxc_react_compiler` 0.143.0 on crates.io gives an empty span to each node that its code generator makes, so a
source map has no place inside a compiled function. Oxc fixed this in pull request 25462 ("react_compiler:
Preserve source spans", released with Oxc 0.145.0) and 25393 (hook spans, 0.144.0). No release of the crate
after 0.143.0 is on crates.io. This copy also puts the compiler on the Oxc version of Rolldown (0.158.0), so
the build links one Oxc version, not two.

## What is copied

The files that the crate's manifest puts in a release (its `include` list: `src/**/*`, `examples/**/*`,
`LICENSE`, `README.md`, `CHANGELOG.md`) and `Cargo.toml`. These are the files of a crates.io package of the
crate. Three entries of the crate's directory at the tag are not copied:

- `tests/` and `fixtures/` (17 MB, 4,236 files of Oxc's snapshot tests): they need Oxc's workspace and `insta`,
  and no build or test of this repository runs them.
- `AGENTS.md`: Oxc's notes for coding agents that work in the Oxc repository. It is not in the `include` list,
  and no build reads it.

`diff -r <tag>/crates/oxc_react_compiler vendor/oxc_react_compiler` gives only these lines: `Only in` the tag for
`AGENTS.md`, `fixtures` and `tests`, and `Only in` the copy for `VENDORED.md`. No file differs.

The copy command (from an empty scratch directory; the fetch sends nothing but the tag name):

```sh
git init -q && git remote add origin https://github.com/oxc-project/oxc
git fetch -q --depth 1 origin tag crates_v0.158.0 && git checkout -q crates_v0.158.0
cd crates/oxc_react_compiler
rsync -a Cargo.toml LICENSE README.md CHANGELOG.md src examples <repository>/vendor/oxc_react_compiler/
```

## Local changes

None. Each file is byte-equal to the file at the tag.

The files beside this directory are this repository's, not Oxc's:

- `vendor/Cargo.toml`: the workspace that the crate's `workspace = true` fields read (Oxc's root manifest has
  them). It copies Oxc's entries for the crate's dependencies, with the Oxc crates from crates.io at `=0.158.0`.
- `vendor/.rustfmt.toml`: `disable_all_formatting = true`. rustfmt does not format a file below `vendor/` (see
  "When the toolchain changes").

## The hash

SHA-256 over a list of the files of `vendor/`, this file (`oxc_react_compiler/VENDORED.md`) not included: for
each file, sorted by its path from `vendor/` (bytes, `/` between the parts), the path on one line and the SHA-256
of its bytes (hex) on the next line. The list includes `vendor/Cargo.toml` (it sets the dependency features and
the `rust-version` of the crate) and `vendor/.rustfmt.toml`. `.gitattributes` has `vendor/** -text`, so that git
does not change a line end of these files on checkout.

```sh
cd vendor
find . -type f ! -path ./oxc_react_compiler/VENDORED.md | sed 's|^\./||' | LC_ALL=C sort \
  | while read -r f; do printf '%s\n%s\n' "$f" "$(shasum -a 256 < "$f" | cut -d' ' -f1)"; done | shasum -a 256
```

hash: 88afc42d5e2091a83a14aa499bc5e4502c539eb6fcd9e0ee47378385f96f1295

## When the toolchain changes

`rust-toolchain.toml` sets the Rust version. Two tools of a new version can report the vendored code, because
the vendored crate is a path dependency:

- rustfmt. `cargo fmt --all` formats the path dependencies of the workspace too, and rustfmt reads the nearest
  config file. `vendor/.rustfmt.toml` sets `disable_all_formatting = true` (a stable option), so rustfmt does not
  format or check a file below `vendor/`, with any rustfmt version. This was tested on a scratch copy of the
  repository (rustfmt 1.11.0): a format difference in a vendored file gives no difference with this config, and
  the same difference fails `cargo fmt --all --check` with Oxc's config. A difference in a crate of the workspace
  still fails the check. Nothing more is necessary when rustfmt changes.
- rustc. Clippy does not read the vendored crate: `cargo clippy` runs clippy only on the members of the
  workspace, and the vendored crate is not a member. Its own `[lints.clippy]` table has no effect here. But Cargo
  shows rustc's warnings for each path dependency (it caps the lints only of a crates.io or git dependency), and
  `CARGO_BUILD_WARNINGS=deny` then fails the build. Today rustc gives no warning for the vendored crate. If a new
  rustc gives one, do not change the vendored code to remove it. Add this local change to
  `oxc_react_compiler/Cargo.toml`, as its own commit:

  ```toml
  [lints.rust]
  warnings = "allow"
  ```

  This does for the vendored crate what Cargo does for a crates.io dependency. List it in "Local changes", with
  the rustc version and the warning, and record the new hash. This was tested on a scratch workspace with a path
  dependency outside the workspace: an unused variable fails `cargo clippy --workspace --all-targets` with
  `CARGO_BUILD_WARNINGS=deny`, and passes with this table.

The rule: never edit the vendored code for a tool. Keep the tool off the vendored code with configuration, and
record each such change here.

## How the workspace uses it

`crates/ferrobase-react-compiler/Cargo.toml` names it as a path dependency:
`oxc_react_compiler = { path = "../../vendor/oxc_react_compiler" }`. A path dependency and not a
`[patch.crates-io]` entry, because the copy's version (0.143.0) is the version of the crates.io release that
has the defect: a patch would put another source under that same version number, and `Cargo.lock` would name
0.143.0 for code that is not 0.143.0. With a path, the source is in the repository: `cargo build --locked` needs
no network fetch for it, on each target of CI.

## Back to crates.io

When Oxc publishes a release of `oxc_react_compiler` with the span fix, for the Oxc version of Rolldown:

1. In `crates/ferrobase-react-compiler/Cargo.toml`, replace the path dependency with
   `oxc_react_compiler = "=<version>"`, and set the other Oxc crates to Rolldown's Oxc version.
2. Delete `vendor/` (this directory, `vendor/Cargo.toml`, `vendor/.rustfmt.toml`), and the test
   `crates/ferrobase-react-compiler/tests/vendored.rs`. In the root `Cargo.toml`, remove `"vendor"` from the
   `exclude` list of `[workspace]` (keep `"spike"`). In `.gitattributes`, remove the line `vendor/** -text` and
   its comment.
3. Set `COMPILER_VERSION` in `crates/ferrobase-react-compiler/src/lib.rs` to the release's version, and do the
   upgrade steps in the header of `tools/regenerate-react-compiler-expected.mjs`.
4. Copy `src/candidates.rs` again from the release (see its header), and run the crate's tests and
   `cargo test -p ferrobase-build`.
