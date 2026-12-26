# Vendored: `y-octo` 0.5.0

This directory is a copy of the files of the crate `y-octo` 0.5.0, as published on crates.io, with three recorded local
changes, patches (a), (b) and (e) (see "Local changes"). Do not edit it otherwise. It is the Yjs engine of the server
(`crates/ferrobase-yjs`); its decode engine is `vendor/y-octo-core` (vendor/y-octo-core/VENDORED.md). The tests of
`crates/ferrobase-yjs/tests/vendored.rs` check it:

- `vendored_copy_is_the_recorded_copy` (V1) fails when a file of this directory does not have the hash of the table
  below, when a file is not listed, or when a listed file is not there.
- `the_copy_is_upstream_after_the_patch_file_is_reversed` (V2) fails when this directory, with `LOCAL-CHANGES.patch`
  applied in reverse, does not have the hash of the package (the `upstream:` line below).
- `each_added_line_of_the_local_change_is_marked` (V3) fails when a line that the patch adds has no marker or the
  marker of another patch than (a), (b) or (e), when a marker is on a line that the patch does not add, or when the patch
  file is not the one whose hash the `patch:` line below records.
- `a_changed_added_or_deleted_file_changes_the_hash` (V4) shows that V1 and V2 can fail.

## Source

- Crate: `y-octo` 0.5.0, https://crates.io/crates/y-octo
- SHA-256 of the `.crate` file (`y-octo-0.5.0.crate`, fact Y14):
  `e6e65bb1a48f544378944b7a4733e263c3e8425c4f76297e68a9b7f4370a7643`
- Source commit (from `.cargo_vcs_info.json`): `1210cf6f38472e14edbc8cdb864be9913e3c20ed`, directory `y-octo` of
  https://github.com/toeverything/y-octo
- Copied on: 2026-12-22
- Licence: MIT (the `LICENSE` file of the package; the manifest says `license = "MIT"`).
- `unsafe`: 0 lines of `src/` (93 files) hold the word `unsafe` (`grep -rw unsafe src | wc -l`), and `src/lib.rs`
  has `#![forbid(unsafe_code)]`.

## Why it is vendored

Spec ruling 39 (revised by the owner on 2026-12-22, docs/specs/2026-12-17-sync-2d-design.md) and spec section 26,
"Engine choice": the server Yjs engine is y-octo, which bounds the decode memory of each input with `ReadLimits`
(yrs did not). It needs patches (a) and (b) to read real tinycld data, and patch (e) so that the workspace keeps the
hardened ahash 0.8.15. A copy in the repository lets the build use it
with no network, and makes each local change visible and tested.

## How it was copied

From the registry cache, with no network. `tar -xzf` gives the files of the package only.

```sh
tar -xzf "$HOME/code/vendor/cargo/registry/cache/index.crates.io-1949cf8c6b5b557f/y-octo-0.5.0.crate" -C vendor
mv vendor/y-octo-0.5.0 vendor/y-octo
git apply --directory=vendor/y-octo vendor/y-octo/LOCAL-CHANGES.patch
```

The directory is a member of the vendor workspace (`vendor/Cargo.toml`), and the root `Cargo.toml` names it in
`[workspace.dependencies]` as `y-octo = { path = "vendor/y-octo", default-features = false, features = ["session"] }`
(the next section gives why). Its dependency
`y-octo-core = "0.2.0"` gets `vendor/y-octo-core` through `[patch.crates-io]` of the root `Cargo.toml`. The
published manifest has `autotests = false`, `exclude = ["tests/oracle/**/*"]` and eight `[[bench]]` targets; no
build of this repository runs its tests or benches.

## The features that are on

`session` only. The default features are `random` (`rand`, `nanoid`, `ahash/runtime-rng`) and `session` (no
dependency); the root entry has `default-features = false, features = ["session"]`.

- `random` is off: the server gives each client id itself (plan ruling 9). No test of `ferrobase-yjs` needs it.
- `session` is on for the build, not for a test: no code or test of `ferrobase-yjs` uses it. With no feature, rustc
  gives two warnings for this copy (rustc 1.100.1, 2026-12-22): "method `len` is never used"
  (`src/doc/store.rs:68`) and "function `transact_mut_capturing_events` is never used"
  (`src/doc/transaction/mod.rs:1363`); `session` uses both. Cargo shows the rustc warnings of a path dependency, so
  `CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets` (CI) failed with "`y-octo` (lib) generated 2
  warnings". With `session` on, the build has no warning. The other way, a `[lints.rust] warnings = "allow"` table
  in this copy's `Cargo.toml`, is a local change that the owner has not approved.

## ahash

y-octo keys its maps of client ids and of map keys, which come from the wire, with `ahash::RandomState`
(`src/doc/hasher.rs`, `src/doc/read/mod.rs`), so that a peer cannot pick values that collide. Two facts of this copy:

- **The seed.** y-octo's `Cargo.toml` asks for ahash with `default-features = false` and `std`, `compile-time-rng`
  only: a seed made at build time and fixed in the binary. With `runtime-rng`, ahash takes its seed from the OS once
  for each process, and this choice comes first (ahash 0.8.15 `src/random_state.rs:73`, before the
  `compile-time-rng` branch at line 86; the branch at line 53 is for ahash's own tests and fuzzing only). The `random` feature of y-octo, which is off, is what turns `runtime-rng` on.
  So `ferrobase-yjs` asks for ahash itself, with `std` and `runtime-rng` (the root `[workspace.dependencies]` entry
  `ahash`), and the seed does not depend on another crate of the build (before, `runtime-rng` came only by feature
  unification from another crate of the workspace). The check (run 2026-12-22, it shows `runtime-rng` from
  `ferrobase-yjs`):

  ```sh
  cargo tree --offline -p ferrobase-yjs -e features -i ahash
  ```

- **The version.** The package asks for `ahash = ">=0.8.0, <0.8.13"`. Cargo keeps one version of ahash 0.8 for the
  whole workspace, so that bound took the workspace down from 0.8.15 to 0.8.12 (`Cargo.lock`), also for the other
  crates that use ahash 0.8. Patch (e) widens the bound to `<0.8.16`, and the workspace is on ahash 0.8.15 again
  (the root `[workspace.dependencies]` entry `ahash` asks for `0.8.15`). See "(e)" below.

## Local changes

Three changes, in `LOCAL-CHANGES.patch` beside this file: a unified diff with paths from this directory (`a/src/...`,
`a/Cargo.toml`), from the package to the copy, with no `index` lines. `git apply --check -R --directory=vendor/y-octo
vendor/y-octo/LOCAL-CHANGES.patch` checks it. Each line that it adds has the comment `ferrobase patch (a)`,
`ferrobase patch (b)` or `ferrobase patch (e)`. Patches (a) and (b) are the spike's patch
(`spike/vendor/y-octo/LOCAL-CHANGES.patch`, Task 4b) with the word `spike` taken out of each marker, a marker on each
added line, and no added empty line; the code is the same.

The owner approved exactly these three changes for production on 2026-12-22 (plan ruling 7): (a) and (b) at the
Task 4 gate, (e) after it. Changes (c) (a serde read
of `Any::Float32` as an exact f64) and (d) (a write of a wide integer as Yjs writes it) are refused (plan ruling 26);
any other change needs a new approval.

### (a) An `Any` varInt of up to 53 bits (`src/doc/codec/any.rs`, `src/doc/codec/io/codec_v1.rs`, `src/doc/codec/io/reader.rs`)

- What: `Any::read` reads an `Any` varInt (lib0 tag 125) in the 53-bit range of JavaScript (lib0 `readVarInt`), with
  a new `CrdtReader::read_var_i64_with_sign` (a default for each reader, and one for `RawDecoder` that reads the sign
  bit of the first byte). It gives `Any::Integer` when the value fits 32 bits, else `Any::Float64` (exact up to 53
  bits), through a new `Any::from_js_integer`. Nothing else is widened: `Any::Integer` stays `i32`. y-octo writes
  such a value back as a float64 (tag 123), which JavaScript reads as the same number. The Go server writes it as a
  varInt and Yjs as a float32 (tag 124) when that is exact, else a float64; so the bytes can differ, and the value
  is the same. The same change is in `vendor/y-octo-core` (the update decode).
- Why: the tinycld Go server writes a millisecond time (41 bits) as an `Any` varInt. Without the change, a real Text
  checkpoint is `invalid_update` (`varint_too_large`).
- Evidence before the change: spec 26, S5 row 3 (a real tinycld Text checkpoint, `invalid_update/varint_too_large`)
  and the S7 row "an `Any` integer of 2^40".
- Tests: N3 `a_wide_integer_is_written_back_as_a_float64` in `crates/ferrobase-yjs/tests/engine.rs`.

### (b) A number of `serde_json` with `arbitrary_precision` reads as a number (`src/doc/codec/any.rs`)

- What: the `visit_map` of the `Deserialize` of `Any` reads the first key. When it is
  `$serde_json::private::Number`, it reads the number's text: an integer text as in (a) (`Any::from_js_integer`),
  else a float64; a text that is not a number is a decode error. Else the map is read as before.
- Why: the root `Cargo.toml` turns on `serde_json/arbitrary_precision` for the whole build. y-octo reads a format
  value and an embed of a text as JSON text through `serde_json`. With the feature on, `serde_json` gives each number
  to `visit_map` as a map of one entry, and y-octo made `{"$serde_json::private::Number": "12.5"}` of `fontSize`
  12.5, with no error. The same kind of fix as the old `vendor/yrs` local change 1 (spec 26 evidence).
- Evidence before the change: spec 26, the S7 K7 rows and the text fixture rows (`fontSize` 12.5 became a map).
- Tests: K7 `a_number_in_a_format_and_in_an_embed_stays_a_number` in `crates/ferrobase-yjs/tests/record_tests.rs`
  (a fixed update of JavaScript Yjs 13.6.33).

### (e) The ahash bound allows 0.8.15 (`Cargo.toml`)

- What: one line of the published manifest, `[dependencies.ahash]`: `version = ">=0.8.0, <0.8.13"` becomes
  `version = ">=0.8.0, <0.8.16" # ferrobase patch (e)`. Cargo reads `Cargo.toml` (the normalized manifest);
  `Cargo.toml.orig` is not read (it takes ahash from y-octo's own workspace) and is not changed. The bound is the
  smallest that allows 0.8.15: a later ahash needs a new approval. Nothing else of the manifest changes.
- Why: the bound took the whole workspace down to ahash 0.8.12. ahash 0.8.13 to 0.8.15 harden the hash against forced
  collisions (hash flooding: many keys with one hash), which y-octo's maps of client ids and map keys from the wire
  need: they change the hash rounds of the AES hasher (`src/aes_hash.rs`) and of the fallback hasher
  (`src/fallback_hash.rs`, the one that a build with no `aes` target feature uses, as the Linux build does); in
  0.8.15 a difference in one block of the input cannot be cancelled by the next block, and the fallback hasher of
  0.8.12 makes long inputs that are mostly zeros collide (the comment of `combine` in 0.8.15).
- Approval: the owner, 2026-12-22 (through the coordinator): "widen its ahash bound so the workspace returns to ahash
  0.8.15 ... keep it minimal (the bound only)".
- Evidence: `cargo tree -i ahash --offline` shows ahash 0.8.15 only for ahash 0.8 (and 0.7.9 for its own users);
  `Cargo.lock` has ahash 0.8.15 with the checksum
  `3019c0b8d883a8a17df3129e417ef463c087807d245e8881a31d583dee1c0519` (the SHA-256 of `ahash-0.8.15.crate` of the
  cargo cache). The tests of `ferrobase-yjs` (the fixture loads, the K tests and the S5 rows) pass with it
  (brokkr, 2026-12-22).
- Tests: V1 and V3 (`crates/ferrobase-yjs/tests/vendored.rs`): the hash of `Cargo.toml` in the table, and the marker
  (e) is allowed in `y-octo` only.

### Not in this copy

N2 `an_any_float32_reads_back_rounded_through_serde` (`crates/ferrobase-yjs/tests/engine.rs`) proves that change (c)
is not here, and N3 proves that change (d) is not here.

### At an upgrade

Copy the new package as "How it was copied" says (without the `git apply`), and record its hash on the `upstream:`
line and in `COPIES` of `crates/ferrobase-yjs/tests/vendored.rs`. Make each patch again (if upstream has made one of
them, remove it), write the patch file again, apply it, and record the hash of the patch file and the table again
with the commands below.

## When the toolchain changes

- rustfmt: `vendor/.rustfmt.toml` (`disable_all_formatting = true`) keeps rustfmt off this copy
  (`vendor/oxc_react_compiler/VENDORED.md`, "When the toolchain changes").
- rustc and clippy: this copy is not a member of the root workspace, so the root lints and clippy do not apply to it.
  Cargo shows the rustc warnings of a path dependency; a new rustc warning here fails a build with
  `CARGO_BUILD_WARNINGS=deny`. A fix of the vendored code for a tool is a local change and needs the owner's approval.

## The hashes

SHA-256 of `LOCAL-CHANGES.patch`:

patch: 35c30ead6c1d71cd3ea6be5cb440ae1df8bb4a9c7ded5b8ef946ecb5ccc63d09

The hash of the package (the untouched extraction of the `.crate` file), by the scheme of
`vendor/oxc_react_compiler/VENDORED.md` ("The hash") over each file but this file and `LOCAL-CHANGES.patch`:

upstream: 8e162edb3121b55217a0c1183757620539b2b3be22cf8159b40d4096984b0cc7

```sh
cd vendor/y-octo
find . -type f ! -path ./VENDORED.md ! -path ./LOCAL-CHANGES.patch | sed 's|^\./||' | LC_ALL=C sort \
  | while read -r f; do printf '%s\n%s\n' "$f" "$(shasum -a 256 < "$f" | cut -d' ' -f1)"; done | shasum -a 256
```

## The files

SHA-256 of each file of this directory but this file and `LOCAL-CHANGES.patch`, after the local changes:

```sh
cd vendor/y-octo
find . -type f ! -path ./VENDORED.md ! -path ./LOCAL-CHANGES.patch | sed 's|^\./||' | LC_ALL=C sort \
  | while read -r f; do printf '| `%s` | %s |\n' "$f" "$(shasum -a 256 < "$f" | cut -d' ' -f1)"; done
```

| File | SHA-256 |
| --- | --- |
| `.cargo_vcs_info.json` | dfcba89a681a06ef8b8e1a661de54637db6c4bed845c227c7fa9afa6142d5e29 |
| `Cargo.lock` | 05ec0651e757fe79c1090d8e08ff835835ffa2ebc2848894dc8ce5ca4a1b5df5 |
| `Cargo.toml` | d02d69c0fb0f6fb330c52c20e2f801792e0cb92b9491ececbdaa69a978c6c653 |
| `Cargo.toml.orig` | 44166677dbfe89504bee7562b3d1322cf48731b3b7a3d0b5aecf2c4d5eb0805c |
| `LICENSE` | 464b92746f3d366a41e5637a2c8d4401efcc8c9358480a21eb70334664907f0c |
| `README.md` | 82f0174075efa8743e70d9f9865386b5785aa202f0e1bc8b81a479c7cada3d4f |
| `benches/apply_benchmarks.rs` | 8af8dd341b350781e9d8199b4013d66084befe8f484b811f46b5a0d510cac40d |
| `benches/apply_scaling_benchmarks.rs` | 111acb25e4642e5ee100832974a9e52968f15efa40488604a81e17f23a29b49b |
| `benches/array_ops_benchmarks.rs` | 3d03033caefcc3c45f0983be7822c439351d5cb64622661d3225a86139fd37dc |
| `benches/codec_benchmarks.rs` | 37eec2d131cc5366f27254bd9e9f3292012ad2573c5b2fb676b27d2882716cc4 |
| `benches/map_ops_benchmarks.rs` | 6662e7079e816cdc54ce7e12801061c501f3f915edbc74f08ce49f1da71acae9 |
| `benches/readonly_benchmarks.rs` | 411022e5b3b154b7bd664eb4e9e3e5a9c26650826c1b77bce6d12406503aa3c6 |
| `benches/text_ops_benchmarks.rs` | 8f39271fb01df14d55f338c1274c375ff7850424c1a61c977ddd7256b21b83c9 |
| `benches/update_benchmarks.rs` | 9679e51e5ffcfde7d531929e6a8d792e2de43c3151376ffc260207655a35d93e |
| `benches/utils/files.rs` | e4983b8f3f602b47aa77578f443f2c050b90075584dfcf7d1fad1ff4025e9fac |
| `benches/utils/mod.rs` | a69b1d052a638c4e707396627bffed2c155958541010d8481bce62b18042fac8 |
| `src/codec/buffer.rs` | b0e51b3e069ab440c9463b6b7b4031d39bec19887246a7f9b2852907b09c383d |
| `src/codec/integer.rs` | 6f58450a76da0c6c3149ab3e8b2902b329f74d986be3a102fb2319fb9871db34 |
| `src/codec/mod.rs` | 2bf082b779d8e497cf97b15caa521525675dc91769ec12149a5adc66af11838d |
| `src/codec/string.rs` | b785972eed36db9d8ae0aef373e94b5341a7c3e2d3b1f3726aea28b422204d72 |
| `src/doc/awareness.rs` | d53bbd6f256a3949daca0be8187fc9495427849350b75683c828afd3e637709d |
| `src/doc/codec/any.rs` | 5c50e2d6211579f9f26ffc74e5f5125cbe12dd214b8c1f25e35efe0f0560d1fe |
| `src/doc/codec/content.rs` | 829e837f58538471fc7126199312bdd4a6ce44911d4dad5e996fe1cf3c3ab9aa |
| `src/doc/codec/decoder/mod.rs` | 813737e37e547f9b370b638665701a71cef4b54aa63d84086616db496733b2bc |
| `src/doc/codec/decoder/v1.rs` | 35b17b1fa991bd862b6716f91f6a58544056528bc38bfc8762954579390d5689 |
| `src/doc/codec/delete_set.rs` | 9e3f3de224539a8c926223dab5663d4866696ceb7138a66198af79c3064939e1 |
| `src/doc/codec/id.rs` | 6713d57162bd55984fe76bcadf7d3577d4976c9978bf1b94827a61da9b236970 |
| `src/doc/codec/io/codec_v1.rs` | e3a8ac73d86ca5832af16152422408967dca559dfe5ece34941971d8070c2e9e |
| `src/doc/codec/io/mod.rs` | b28241f93a221c10d10cbe53624bd2d20e9021063c3adcd32b811d28573316d1 |
| `src/doc/codec/io/reader.rs` | c44c21619fcc1c60673b3ecb6ef5a122876a826fa4839af9f84a1d28d90d4674 |
| `src/doc/codec/io/writer.rs` | ad479cf24555b9ba066d1924695e165addaa861c8ec35433e5eb2468b069dc9c |
| `src/doc/codec/item.rs` | 7239d6eeffca1f45253d37c1bd1950953f399fcdf19f9979de3863708333cb8b |
| `src/doc/codec/item_flag.rs` | f47ab01771b68706846dea1f12095f560b4ca058a9cf1694476e3235585c9d37 |
| `src/doc/codec/mod.rs` | 153d3ecd110f93c3fbf386caf17a1d4d27496ee3368c09f3232e6733d09905e5 |
| `src/doc/codec/refs.rs` | 69e2a0c0553f5a91ef3bd02bbcc85a47665f904c1af572dbe864c772c2f85b77 |
| `src/doc/codec/update.rs` | e73f9dd128521acc4127eda7ef3a49328f87768d7fa621846b870fa724c68e51 |
| `src/doc/codec/utils/items.rs` | 5a9fb64c327f952d1a57b5a43a752f9bd0aa3084ef6a71f0a9e939055e072c37 |
| `src/doc/codec/utils/mod.rs` | 56934cbdaa56479cdf40ef7daa85d182f9b2c537c2fab8c31b8a1cd11ad105f5 |
| `src/doc/codec/wire.rs` | b57c5d245a7c502a658c5f1d8fa025da74d883604c13b348d5b663cf07fd2286 |
| `src/doc/codec/wire_struct.rs` | 26c39c0b60d0ac789709cfcecb7418744bab6adaef07aaa7de3cc03f3a8fd80b |
| `src/doc/common/algorithm.rs` | 8929324877d1a87e976ce2494a5e2d46acc34c9a3baf9e2c63ed2c5720bde8f7 |
| `src/doc/common/mod.rs` | 9ed3aa980cbbe98f88292a1bd1e7338b8279cd94200e6171c7e80321fc02cd42 |
| `src/doc/common/range.rs` | 04d7220dee8521670c1360a8658913a5ed174a2fed829e1ae9488cc587af4a82 |
| `src/doc/common/room.rs` | 01714593e104991a85c4dabd3bf430af826dc408d37407997bb0902289cfc0f7 |
| `src/doc/common/state.rs` | cd31785734b9232d99a9d0f4321fd6e24e3facb9d0e43770104b8555d2c32f2b |
| `src/doc/document/mod.rs` | be3c90ee2ffc5aaa1c566fad92582bca55755d34667e4858f07ceccb73f75c29 |
| `src/doc/document/tests/client_identity.rs` | 6972e91b0d6a7edc1f02d9a771912af065053d2c204d84d079c52db03c2f1b72 |
| `src/doc/document/tests/local_update.rs` | 396f01c90f62c2e786b0fb9000f7137695f20a0e85a4f52f4318ed93285bc3a8 |
| `src/doc/document/tests/pending_refusal.rs` | bde80699571f760f5574e2b61ab3858f2259d8a691e30343fa5bce62ec1daee3 |
| `src/doc/hasher.rs` | 904a468fb9a3eef4ab11d404d5eed1d1e783945489e43f8c8f80a0607322be15 |
| `src/doc/history.rs` | bc0e54d6cdb0f81d408aa2feaab08bdc65e6a02f3e6d467b9797170404dfaf9c |
| `src/doc/mod.rs` | ae0e33ae8488464d99d958de2f27a949d841a1003e16808e53503551f27d560b |
| `src/doc/read/freeze.rs` | 0664a296c21a74aac1dd88135bd4a282e419ce69bd7bc854b729b77b71a131fe |
| `src/doc/read/limits.rs` | e43e69f65ac60be9e6a06a10b35131344d13c71730030a34a02c3d2d9139a116 |
| `src/doc/read/mod.rs` | faa39a91c02a22280e54de73c941154035fe6d44163ae08f1a3402aff3fbd66d |
| `src/doc/read/resolve.rs` | bd1d3060879f4bc2cff2879f4fc51abc647f407b89b31b473f31651939c696cf |
| `src/doc/read/scan.rs` | 9c612296092794e0af5f4819230f40d3e215d0e8bd7728188b181c536d40452f |
| `src/doc/read/value.rs` | 6286318e7d2593f06f2b1c2e96fc026ce17f6ea81b9e4c950a46981cda106d02 |
| `src/doc/redo.rs` | 43f1fc89423aa5205d86a7798f40949c8e48eeb7db338c863e9340121f9faad0 |
| `src/doc/relative_position/mod.rs` | aad9b28aabb912c2591cb9681198f4a7d08fd9d3a92d87f2a08fe58862720f9e |
| `src/doc/relative_position/tests.rs` | 86c335d8a8981f3d798c007e5e347f0151962eb609f81000e7489f51c4567196 |
| `src/doc/retention.rs` | 45cbfbc65f3b661f5f5ca02d60cde946949048e71e4a23066d20149b1195eb04 |
| `src/doc/session/history.rs` | 0b644a5a4464a7b13c1ec0dc84ac8ef913a8bee6238a677d552f08f4c7add947 |
| `src/doc/session/mod.rs` | 618ad5337670a3fce07075284735c1949e01f95738cf42eebe52e31e81a5fe2c |
| `src/doc/session/ops.rs` | b604d8f7f73fce60e6b88d9df8644288d10f6ad8f7781f252e529831c4248ab7 |
| `src/doc/session/tests.rs` | 37aa082e2903ea93f7131d0a5bdaf7700af193e14f0d24d04daba1f859b37463 |
| `src/doc/store.rs` | 5b3c9795813afd52f8ea332011ca179d661c378cb2c7574a5c9083e15ad9e115 |
| `src/doc/store/client_blocks.rs` | 97ea074d7f406b4742fa18216cabf445f82bb2d83c3e7ba3909876a3611cf044 |
| `src/doc/store/client_blocks/regressions.rs` | 22636db8f3464a7fba8f100bf70f8193e13e609af7c41be9917a4f45da54210c |
| `src/doc/store/item_space.rs` | b1baef60a0f04f2150cd6475f2fb10aad449f9b6be510d4740ffbd9d42b2c88b |
| `src/doc/store/item_space/regressions.rs` | 184eb3ebede856aa4f1ffa2ed5a11ae5df6146593f839de5c5cd2a07b29ecdfa |
| `src/doc/tests/bounded_merge_and_budget.rs` | 15c61eecb0ad32d86fa65f592574368dfa6feb3749d56aa6067fa91f4e424344 |
| `src/doc/tests/concurrency.rs` | a39aecbe3f4c9a9f66c82fb38fdd24a101a31ed9cc2783e9e7e7c9cad21f8d61 |
| `src/doc/tests/hardening.rs` | ac2bdbfd58f461c0e1ad1992fccf503483ca468937b2c2cd84ac63f77be094c3 |
| `src/doc/tests/live_edit.rs` | f4dfa66712a5763f756936a6a1385e4cc7efed182f054210f536283fbd036345 |
| `src/doc/tests/mod.rs` | fac8a53abd57d6d95029f96ff5bf99d1f53ee3d336c94f0b6fc77089034b44bb |
| `src/doc/tests/perf_fast_paths.rs` | 92648e4d503d193b547555fcfb6d53305414f51bb1da18766cdea1f0656c98b7 |
| `src/doc/transaction/mod.rs` | 251978f8a791820d237d9807a49daa00856ecf9b49fdb3e4d8aa26225ec93f8a |
| `src/doc/transaction/tests.rs` | fab1c8ef3c3b85a7ec03200b91966f0474b79a14aba2bc4840ee99734aab96df |
| `src/doc/types/arena.rs` | c6b98d5a12b899f356e055f9c3086352a2b836bdbde4d0a011f7a539ec18fa94 |
| `src/doc/types/array.rs` | da2de6d0b146f6fd4b242f74fa41bc58fc53d46b5327dedef5bed18151633287 |
| `src/doc/types/list/mod.rs` | 31032fa0275bb37263d64506c4ace309365d8198b22cd353e1e033b5449d5b4b |
| `src/doc/types/list/search_marker.rs` | 212198c3e38eba215ee8df30a09ec2626ef81027754d3bfd3313b938f4e44a9a |
| `src/doc/types/map.rs` | ba2f1b89954919bdba8d02222a1e18343f8099ad8f3dffd9331ea97759de7a72 |
| `src/doc/types/mod.rs` | 08aceed6a1cf520f06935dfc9f925efc3715f53a9dcf0243e96b9b26cec66c8c |
| `src/doc/types/preliminary.rs` | aadadda7907f74a43f66677ea27b6487a3c4cb963324254fb6580443aab0d788 |
| `src/doc/types/text/cleanup.rs` | 0e08eaaefc4156f3f28f01a842b237aeb75b841eae86c9f5ed9952d470e828e3 |
| `src/doc/types/text/identity.rs` | e65144d675bfdc018224e69ac6e16f5dcd43a75f9027f33de8e459df984d86f6 |
| `src/doc/types/text/mod.rs` | c3a4a6e64b900a8a4a34c739a17629cbbc2c9ffe78de83f2198c62e4b43b6465 |
| `src/doc/types/value.rs` | 9d78c292c53014f6df6f4766ddaa9727ec67033167ea0039cc43e97238e44286 |
| `src/doc/types/xml.rs` | aad2590b7182a3bd9b292d2c43729d6915eab6b8c5fc9fb676040749a45f7dce |
| `src/doc/undo/mod.rs` | b15a6b35b1008fdf95800928392c5e57a3bc071a186ec90b283546fc5f057400 |
| `src/doc/undo/tests.rs` | 3fed200a92df2fb9c7c29298b31c08c843bc8c77b194a345976bde208d524a6d |
| `src/doc/utils.rs` | e0f42f23818971c0d9988eb73ab529ee3cc094abefc8025472204ee9917100b5 |
| `src/fixtures/basic.bin` | d329c6590aca561d022a8edcc9bccd7ba8ecdd7c45cedc8054cbf50c0e240634 |
| `src/fixtures/database.bin` | e141c2f20f5074e8819eb2fecd8408a92360889b314e153ed0e99a8acc5fd5c0 |
| `src/fixtures/edge-case-left-right-same-node.bin` | e04ed7e87b61dc700186751302dac3f7c679b7074fd0f66c0537e6d08f513e4c |
| `src/fixtures/large.bin` | 8476edd95459080d85ac90dce02acb968730c27ac60128f17d6a1532271f0e61 |
| `src/fixtures/local_docs.json` | 37517e5f3dc66819f61f5a7bb8ace1921282415f10551d2defa5c3eb0985b570 |
| `src/fixtures/with-subdoc.bin` | 2f7b4216f1552c8e52390abb6b621291340294c70811e858162dadc565663f5d |
| `src/fixtures/yjs-integers.jsonl.gz` | 49091a3c64f7e596fd4d62a913fa04b5d02708021c25f103d9c1f0730f958fec |
| `src/fixtures/yjs-legacy.jsonl.gz` | 13ab7902c56053b73bfe3247bf019c6e768dc0bef99e1265ee3dc0db0e433d34 |
| `src/lib.rs` | eba6874c0e8b828c95cc89700ad3f7712c7361565e305385538ae7dbb68bc37c |
| `src/protocol/awareness.rs` | c31afc707cda30a8bb79dc4c3f85f7c6ccf33d6908dc66f7d46ea065ba1449ee |
| `src/protocol/doc.rs` | a2ae06a5525f2165d4bab85444df884b5b095bd449bc3817b3669d3546d77ad7 |
| `src/protocol/mod.rs` | 71947c33e406d8cbfd29661a501e9eb65367556896260ca8668ee180c86554a3 |
| `src/protocol/scanner.rs` | a98d1027d17c83992cc9e13b731ac21aa42f289862c2683ce6f95c6de2fc39ea |
| `src/protocol/sync.rs` | 72e8e139ae7583e36b97b58a9ed9212ee61caf3201ed37043733f5e76573190f |
| `src/sync.rs` | d5bfdce2edb6ec1e3c71ea07d2a8bf97290f21da87401142ccfc718134ea8570 |
| `tests/oracle/README.md` | fecfa3c47581880fa1ff39cd8f62e429ddf3e97a402e83cc31b60162a6b795ac |
