# Vendored: `y-octo-core` 0.2.0

This directory is a copy of the files of the crate `y-octo-core` 0.2.0, as published on crates.io, with one recorded
local change, patch (a) (see "Local changes"). Do not edit it otherwise. It is the decode engine of `vendor/y-octo`
(vendor/y-octo/VENDORED.md). The tests of `crates/ferrobase-yjs/tests/vendored.rs` check it:

- `vendored_copy_is_the_recorded_copy` (V1) fails when a file of this directory does not have the hash of the table
  below, when a file is not listed, or when a listed file is not there.
- `the_copy_is_upstream_after_the_patch_file_is_reversed` (V2) fails when this directory, with `LOCAL-CHANGES.patch`
  applied in reverse, does not have the hash of the package (the `upstream:` line below).
- `each_added_line_of_the_local_change_is_marked` (V3) fails when a line that the patch adds has no marker or the
  marker of another patch than (a), when a marker is on a line that the patch does not add, or when the patch file
  is not the one whose hash the `patch:` line below records.
- `a_changed_added_or_deleted_file_changes_the_hash` (V4) shows that V1 and V2 can fail.

## Source

- Crate: `y-octo-core` 0.2.0, https://crates.io/crates/y-octo-core
- SHA-256 of the `.crate` file (`y-octo-core-0.2.0.crate`, fact Y14):
  `3f33df5bbde25f7e99f2fee94a7e94b5207f3837485a8562655368d24437d1da`
- Source commit (from `.cargo_vcs_info.json`): `847c017b0902d87ac4aef0abb9f940203c5ca7c4`, directory `y-octo-core`
  of https://github.com/toeverything/y-octo
- Copied on: 2026-12-22
- Licence: MIT (the `LICENSE` file of the package; the manifest says `license = "MIT"`).
- `unsafe`: 0 lines of `src/` (15 files) hold the word `unsafe` (`grep -rw unsafe src | wc -l`), and `src/lib.rs`
  has `#![forbid(unsafe_code)]`.

## Why it is vendored

Spec ruling 39 (revised by the owner on 2026-12-22, docs/specs/2026-12-17-sync-2d-design.md) and spec section 26,
"Engine choice": the server Yjs engine is y-octo, which bounds the decode memory of each input with `ReadLimits`
(yrs did not). y-octo needs patch (a) in this crate to read real tinycld data. A copy in the repository lets the build
use it with no network, and makes the local change visible and tested.

## How it was copied

From the registry cache, with no network. `tar -xzf` gives the files of the package only.

```sh
tar -xzf "$HOME/code/vendor/cargo/registry/cache/index.crates.io-1949cf8c6b5b557f/y-octo-core-0.2.0.crate" -C vendor
mv vendor/y-octo-core-0.2.0 vendor/y-octo-core
git apply --directory=vendor/y-octo-core vendor/y-octo-core/LOCAL-CHANGES.patch
```

The directory is a member of the vendor workspace (`vendor/Cargo.toml`). The vendored `y-octo` names it as the
crates.io package `y-octo-core = "0.2.0"`; the root `Cargo.toml` gives it this copy with
`[patch.crates-io] y-octo-core = { path = "vendor/y-octo-core" }`. No feature of this crate is on (its one feature,
`diagnostics`, is for the tests of y-octo). The published manifest has `autotests = false`; no build of this
repository runs its tests.

## Local changes

One change, in `LOCAL-CHANGES.patch` beside this file: a unified diff with paths from this directory (`a/src/...`),
from the package to the copy, with no `index` lines. `git apply --check -R --directory=vendor/y-octo-core
vendor/y-octo-core/LOCAL-CHANGES.patch` checks it. Each line that it adds has the comment `ferrobase patch (a)`.
The patch is the spike's patch (`spike/vendor/y-octo-core/LOCAL-CHANGES.patch`, Task 4b) with the word `spike` taken
out of each marker, a marker on each added line, and no added empty line; the code is the same.

The owner approved exactly this change for production on 2026-12-22 (plan ruling 7). Changes (c) and (d) are refused
(plan ruling 26); any other change needs a new approval.

### (a) An `Any` varInt of up to 53 bits (`src/decoder_v1.rs`, `src/varint.rs`)

- What: the decode of an `Any` varInt (lib0 tag 125) reads the 53-bit range of JavaScript (lib0 `readVarInt`), not
  only 32 bits: a new `varint::decode_var_i53_with_sign`, and `decode_any_scalar` gives `on_any_i32` when the value
  fits 32 bits, else `on_any_f64_bits` (a float64, exact up to 53 bits). A magnitude over 2^53 - 1 is still
  `VarintOverflow`. y-octo writes such a value back as a float64 (tag 123), which JavaScript reads as the same number.
- Why: the tinycld Go server writes a millisecond time (41 bits) as an `Any` varInt. Without the change, a real Text
  checkpoint is `invalid_update` (`varint_too_large`).
- Evidence before the change: spec 26, S5 row 3 (a real tinycld Text checkpoint, `invalid_update/varint_too_large`)
  and the S7 row "an `Any` integer of 2^40".
- Tests: N3 `a_wide_integer_is_written_back_as_a_float64` in `crates/ferrobase-yjs/tests/engine.rs`.

### At an upgrade

Copy the new package as "How it was copied" says (without the `git apply`), and record its hash on the `upstream:`
line and in `COPIES` of `crates/ferrobase-yjs/tests/vendored.rs`. Make patch (a) again (if upstream has made it,
remove it), write the patch file again, apply it, and record the hash of the patch file and the table again with the
commands below.

## When the toolchain changes

- rustfmt: `vendor/.rustfmt.toml` (`disable_all_formatting = true`) keeps rustfmt off this copy
  (`vendor/oxc_react_compiler/VENDORED.md`, "When the toolchain changes").
- rustc and clippy: this copy is not a member of the root workspace, so the root lints and clippy do not apply to it.
  Cargo shows the rustc warnings of a path dependency; a new rustc warning here fails a build with
  `CARGO_BUILD_WARNINGS=deny`. A fix of the vendored code for a tool is a local change and needs the owner's approval.

## The hashes

SHA-256 of `LOCAL-CHANGES.patch`:

patch: 9686fda80e0a22b642c08031a0a12a59a4f87a923324e2eec52a5e434776c4fe

The hash of the package (the untouched extraction of the `.crate` file), by the scheme of
`vendor/oxc_react_compiler/VENDORED.md` ("The hash") over each file but this file and `LOCAL-CHANGES.patch`:

upstream: 00bbe55c73329a059324fa7d1a85bb036d24d3bd7054c56957fdee4fd97ebf0f

```sh
cd vendor/y-octo-core
find . -type f ! -path ./VENDORED.md ! -path ./LOCAL-CHANGES.patch | sed 's|^\./||' | LC_ALL=C sort \
  | while read -r f; do printf '%s\n%s\n' "$f" "$(shasum -a 256 < "$f" | cut -d' ' -f1)"; done | shasum -a 256
```

## The files

SHA-256 of each file of this directory but this file and `LOCAL-CHANGES.patch`, after the local change:

```sh
cd vendor/y-octo-core
find . -type f ! -path ./VENDORED.md ! -path ./LOCAL-CHANGES.patch | sed 's|^\./||' | LC_ALL=C sort \
  | while read -r f; do printf '| `%s` | %s |\n' "$f" "$(shasum -a 256 < "$f" | cut -d' ' -f1)"; done
```

| File | SHA-256 |
| --- | --- |
| `.cargo_vcs_info.json` | 92abbb4b5af2d420262dae51f687a46e135d56018a7d8015c5c73411e360beb2 |
| `Cargo.lock` | d038f09cc4fcb0c4eef677e6a598c0d57e9ea38369baf43fb4a8d7a3feb692ff |
| `Cargo.toml` | 556cb30113683552bc80b6021f17303a84675055a44daf3d3e7555c68c9dcaf0 |
| `Cargo.toml.orig` | 4882e1b7b71eb8667fd512e235bf546d732094a03ba69e8943e5899020454df2 |
| `LICENSE` | 464b92746f3d366a41e5637a2c8d4401efcc8c9358480a21eb70334664907f0c |
| `README.md` | 2f38cba15b00b75894fd1d06c3c4c190923da1ff2d963dea91a989bb7a7dadac |
| `src/client_blocks.rs` | 84a0d152421b5c1d7c3a3abe693a8aa2f8757b982794695088c3c9e07d225126 |
| `src/clock_search.rs` | 9b36b2344cefe26fd5380b9ea18bcba5087c52bd803d63985bfa62928da4a112 |
| `src/decoder_v1.rs` | c8cdeea353feb8713b1e4152e88dae81cf41201623d0ba0b8a907dbe1a6f25c4 |
| `src/delete_set.rs` | 6e55c30b707fa0f244f32c58f44b126a5e75cf4e6ef468bb3510f6970284757b |
| `src/doc_kernel.rs` | 2af24946d67b3b501a3a82b017b83070cb4b012c528fdf58e60fa87d34b24f3f |
| `src/id_order.rs` | ec350c67924e34513e2d78c7bb7c3dec595327e57c61cddad3d079673949f236 |
| `src/id_set.rs` | f152f56f90631d016af9fe30933c7d89e599abb03e057da01336b311e1c4945b |
| `src/item_space.rs` | 06c8751bc46db942ea6673fcf64192524510454c82c36816b8b8b289c184cdaf |
| `src/lib.rs` | f472a0522ebdf653cf31f4d4c973f8843d549815dda8efcc4f1014b4dd29f319 |
| `src/order_range.rs` | e06ef88c45bc39bd9c5d5cdee4007a441e6e489ef1a18a890d1caefcbb82c34a |
| `src/pending.rs` | a09716490063a359bd54eb2850eff7dedfdfbad67c41527fb0d3306b1511563f |
| `src/state_vector.rs` | 73b0fa6a2416c86da403b7dda6d285438a371907f745d6872a82fdb4316ba68b |
| `src/utf16.rs` | 42d8cf9082b6418ec7a64fa536adcda41d5e50c58afbe0582f216e76951b15c8 |
| `src/varint.rs` | 228cad51810758b3683770bf9aa5d809c5539caf177dd448a15f705bd4f37e99 |
| `src/yata_store.rs` | c31633a9c5d788cd7320af563b622a957dec8f0e633bc5d69e6eea87ed3b3c5a |
