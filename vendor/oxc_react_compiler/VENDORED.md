# Vendored: `oxc_react_compiler` from Oxc 0.158.0

This directory is a copy of the crate `oxc_react_compiler` from the Oxc repository, with two recorded local changes
(see "Local changes"). Do not edit it otherwise. A test (`vendored_copy` in
`crates/ferrobase-react-compiler/tests/vendored.rs`) fails when a file of `vendor/` (this directory and the two
files beside it) is not the file that this document records. Another test
(`the_copy_is_upstream_after_the_patch_file_is_reversed`) applies `LOCAL-CHANGES.patch` in reverse to a temporary
copy, removes the patch file, and compares the hash with the hash of the exact copy of the tag. Thus the copy is
equal to upstream after the patch file is reversed.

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

Before the local changes, `diff -r <tag>/crates/oxc_react_compiler vendor/oxc_react_compiler` gave only these
lines: `Only in` the tag for `AGENTS.md`, `fixtures` and `tests`, and `Only in` the copy for `VENDORED.md`. No file
differed. Now the six files of `LOCAL-CHANGES.patch` differ by that patch, and the copy also has
`LOCAL-CHANGES.patch`.

The copy command (from an empty scratch directory; the fetch sends nothing but the tag name):

```sh
git init -q && git remote add origin https://github.com/oxc-project/oxc
git fetch -q --depth 1 origin tag crates_v0.158.0 && git checkout -q crates_v0.158.0
cd crates/oxc_react_compiler
rsync -a Cargo.toml LICENSE README.md CHANGELOG.md src examples <repository>/vendor/oxc_react_compiler/
```

## Local changes

Two changes, in one file `LOCAL-CHANGES.patch` beside this file (a `git diff` with paths from this directory).
Each line that it adds ends with `// ferrobase: local change, see VENDORED.md`.

### 1. Read functions for the counters (2026-12-06)

- What: three public functions that read the three process-wide counters of the port. They do not change
  behaviour. `next_value_id()` reads `NEXT_VALUE_ID` (`infer_mutation_aliasing_effects.rs`). `shape_counter()`
  reads the counter of `next_anon_id` (`object_shape.rs`). `ref_id_counter()` reads `REF_ID_COUNTER`
  (`validate_no_ref_access_in_render.rs`). `src/lib.rs` re-exports the three. The shape counter was a `static`
  inside `next_anon_id`. It moves to the start of its module, with the same name, type and start value, so that a
  function can read it. The one removed line is that `static`; a comment line takes its place.
- Why: the counters are never reset. Past their limits a compile can be wrong with no panic ("Known limits of the
  port" in `crates/ferrobase-react-compiler/src/lib.rs`). The use of a counter for each byte of source has no
  bound: a function gets one `ValueId` for each value that it and its nested functions capture. Thus an estimate
  from the source size cannot keep a long-lived process safe. The crate reads the real values before and after
  each compile.

### 2. One walk of each inner function in `rename_variables` (2026-12-07)

- What: the trait `ReactiveFunctionVisitor` (`react_compiler_reactive_scopes/visitors.rs`) gets the method
  `should_walk_hir_function`. Its default gives `true`, so each other visitor works as before. `visit_hir_function`
  calls it first, and returns when it gives `false`. The visitor of `rename_variables.rs` keeps a set of the
  functions that it walked (`Scopes::walked`) and walks each function once. A counter for each thread counts the
  walks of `visit_hir_function` (`hir_function_walks()`, re-exported in `src/lib.rs`). The counter does not change
  behaviour.
- Why: the visitor of `rename_variables.rs` reaches each inner function on two paths. Its `visit_value` walks a
  function expression, and the default `visit_hir_function` walks each function expression of the function that it
  walks. The port's comments quote the TypeScript source with the same two calls. Thus a function nested N deep was
  walked 2^(N-1) times, and a file with closures nested 24 deep took 18.6 s in a release build. A second walk
  of a function names nothing: each name that it finds is in `seen` after the first walk, the walk does not change
  the environment, and it does not go into a block that pushes or pops a scope of names. So one walk gives the same
  names. The output of the corpus tests and of nested closures 1 to 14 deep (with and without outlining, with
  maps) is byte-equal before and after the change.
- Test: `crates/ferrobase-react-compiler/tests/deep_nesting.rs` counts the walks: one for each inner function.

### At an upgrade

- Copy the new tag as "The copy command" says. Record the hash of this unpatched copy as
  `UPSTREAM_HASH` in `crates/ferrobase-react-compiler/tests/vendored.rs`. Then, in this directory, run
  `git apply LOCAL-CHANGES.patch` (or `patch -p1 < LOCAL-CHANGES.patch`). If a hunk does not apply, make the same
  change by hand (each counter must stay a process-wide atomic, and a function loads it; the walk counter stays
  for each thread). If upstream walks each inner function once, remove change 2 and keep the test. Then write the
  patch again with `git diff --relative=vendor/oxc_react_compiler -- vendor/ > vendor/oxc_react_compiler/LOCAL-CHANGES.patch`
  (the unpatched copy must be committed or staged first), and record the new hash below.
- Hash: the exact copy had `88afc42d5e2091a83a14aa499bc5e4502c539eb6fcd9e0ee47378385f96f1295`. Then `vendor/Cargo.toml`
  got the member `quick-xml` (a change of a file beside the crate, not of the crate), and the exact copy has
  `3dddf0b848b49d66514d72b23355fa0fa3a84f612cb74eb7d904bd53eed72777`. The copy with change 1 had `6fb05314191aaa64e0da9a09141c4c01e36721e143ae9d44335db80d82c04933`.
  The copy with both changes had `cd7513ea5356a16f54d59c5c78328fddfb04b58ed8e0ffbaa718c44fd8276083`. Then (dav-3,
  Task 1) `vendor/Cargo.toml` got the member `calcard` and a comment, and the hash leaves out `vendor/calcard/` too
  (another copy, with its own record). The exact copy had
  `472bdd10b287b4a9a7151ad3c36b668c06a86ab2e5b115bbc0da645802755a4c`, and the copy with both changes had
  `f1459b1e69e1e193c31b0987217cad086f73d0a36cbd8faf7090639e3e0671f4`. On a branch at the same time,
  `vendor/Cargo.toml` got the member `yrs`, then the members `y-octo` and `y-octo-core` in its place (each again a
  change of a file beside the crate). When the two lines came together, `vendor/Cargo.toml` got all of the members
  and a comment, and the hash leaves out `vendor/y-octo/` and `vendor/y-octo-core/` too (other copies, each with its
  own record). The exact copy now has `e76a3f4ea5ff342f0296947e2d23e0a6f4f2b543c33de7997b8e784cc8f8750b` (now
  `UPSTREAM_HASH`), and the copy with both changes has
  `473fa20d2a2663f915a37ff927dc63c2176eb28530e90c1d3bd6fd0771f2f327`, the hash below.

The files beside this directory are this repository's, not Oxc's:

- `vendor/Cargo.toml`: the workspace that the crate's `workspace = true` fields read (Oxc's root manifest has
  them). It copies Oxc's entries for the crate's dependencies, with the Oxc crates from crates.io at `=0.158.0`.
- `vendor/.rustfmt.toml`: `disable_all_formatting = true`. rustfmt does not format a file below `vendor/` (see
  "When the toolchain changes").

## The hash

SHA-256 over a list of the files of `vendor/`, with this file (`oxc_react_compiler/VENDORED.md`) and the directories
`vendor/quick-xml/`, `vendor/calcard/`, `vendor/y-octo/` and `vendor/y-octo-core/` (other copies, each with its own
record) not included: for
each file, sorted by its path from `vendor/` (bytes, `/` between the parts), the path on one line and the SHA-256
of its bytes (hex) on the next line. The list includes `vendor/Cargo.toml` (it sets the dependency features and
the `rust-version` of the crate) and `vendor/.rustfmt.toml`. `.gitattributes` has `vendor/** -text`, so that git
does not change a line end of these files on checkout.

```sh
cd vendor
find . -type f ! -path ./oxc_react_compiler/VENDORED.md ! -path './quick-xml/*' ! -path './calcard/*' \
  ! -path './y-octo/*' ! -path './y-octo-core/*' | sed 's|^\./||' \
  | LC_ALL=C sort | while read -r f; do printf '%s\n%s\n' "$f" "$(shasum -a 256 < "$f" | cut -d' ' -f1)"; done | shasum -a 256
```

hash: 473fa20d2a2663f915a37ff927dc63c2176eb28530e90c1d3bd6fd0771f2f327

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
