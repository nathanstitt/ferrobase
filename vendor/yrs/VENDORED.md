# Vendored: `yrs` 0.28.2

This directory is a copy of the files of the crate `yrs` 0.28.2, as published on crates.io, with four recorded local
changes (see "Local changes"). Do not edit it otherwise. A test (`the_copy_is_the_crates_io_package` in
`crates/ferrobase-yjs/tests/vendored.rs`) fails when a file of this directory, after `LOCAL-CHANGES.patch` is
applied in reverse, is not the file that the table below records, when a file is not listed, or when the patch file
is not the recorded one. A second test (`each_added_line_of_the_local_changes_is_marked`) fails when a line that the
patch adds has no mark.

## Source

- Crate: `yrs` 0.28.2, https://crates.io/crates/yrs
- SHA-256 of the `.crate` file (`yrs-0.28.2.crate`): `66d201de14c6b37b866118d07877abb471f07959c2c6a5cfb0f94235944804d3`
- Source commit (from `.cargo_vcs_info.json`): `1c77e8b456828535ed7e71284cd43a14c5d9c237`, directory `yrs` of
  https://github.com/y-crdt/y-crdt
- Copied on: 2026-12-21
- Licence: MIT, as the manifest says (`license = "MIT"`). The package has no licence file, so this copy has none.
- `unsafe`: 72 lines of `src/` hold the word `unsafe` (`grep -rn unsafe src | wc -l`; owner question 2). The workspace
  forbids `unsafe` in its own crates; this copy is not a member of the workspace, so the rule does not apply to it.

## Why it is vendored

Spec ruling 39 (docs/specs/2026-12-17-sync-2d-design.md): the server Yjs library is `yrs`, the version that the
decision record tested (0.28.2), vendored. A copy in the repository lets the build use it with no network, and makes
each local change visible and tested.

## How it was copied

From the registry cache, with no network. The directory of the archive was renamed with `mv`. `tar -xzf` gives the
files of the package only (`cp -R` from `registry/src` also copies `.cargo-ok`, which is not in the package).

```sh
tar -xzf "$HOME/code/vendor/cargo/registry/cache/<index>/yrs-0.28.2.crate" -C vendor
mv vendor/yrs-0.28.2 vendor/yrs
```

The directory is a member of the vendor workspace (`vendor/Cargo.toml`), and the root `Cargo.toml` names it in
`[workspace.dependencies]` as `yrs = { path = "vendor/yrs" }`. The published manifest has `edition = "2018"`,
`autotests = false` and four `[[bench]]` targets; no build of this repository runs its tests or benches.

## Local changes

Four changes, in one file `LOCAL-CHANGES.patch` beside this file (a `git diff` with paths from this directory, made
with `git diff --relative=vendor/yrs -- vendor/yrs` after the exact copy was staged; for change 4, the same diff made
in a scratch git repository of the `.crate` files with the four changes copied in, `git diff --abbrev=8`). Each line that the patch adds
ends with the mark `ferrobase: local change, see VENDORED.md` (`//` in Rust, `#` in TOML). In the patch file, an
empty context line has no space (`git apply` reads both forms).

The owner approved exactly these four changes, each only after a test or a build showed the need (changes 1-3 on
2026-12-21; change 4 approved on 2026-12-21, held until the engine test, written on 2026-12-22). Any other change
needs a new approval.

### 1. A number of `serde_json` with `arbitrary_precision` reads as a number (`src/encoding/serde/de.rs`)

- What: `visit_map` of the `Deserialize` of `Any` reads the first key. When it is `$serde_json::private::Number`, it
  reads the number's text and gives `Any::Number` through `visit_i64`, then `visit_u64`, then `visit_f64` (the same
  calls as with the feature off). Else the first entry goes into the map, as before. A JSON object from a client
  whose first key is the text `$serde_json::private::Number` is read in the same way: as a number when its value is
  the text of a number, else it is refused (a decode error, `invalid_update`).
- Why: the root `Cargo.toml` turns on `serde_json/arbitrary_precision` for the whole build. `yrs` reads a format
  value and an embed of a text as JSON text (`read_json` -> `Any::from_json` -> `serde_json::from_str`). With the
  feature on, `serde_json` gives each number to `visit_map` as a map of one entry, and `yrs` made
  `{"$serde_json::private::Number": "12"}` of `fontSize: 12`, with no error.
- Evidence before the change: `a_number_in_a_format_and_in_an_embed_stays_a_number` (K7) failed with "the encoded
  state holds the private number token of serde_json".
- Test: K7 in `crates/ferrobase-yjs/tests/record_tests.rs` (a fixed update of JavaScript Yjs 13.6.33).

### 2. A depth limit in `Any::decode` (`src/any.rs`)

- What: `Any::decode` calls `decode_nested` with the depth 0; an array or a map decodes its entries with the depth
  + 1. A value deeper than 128 levels (`Any::MAX_DEPTH`) is `Error::UnexpectedValue`.
- Why: the decode calls itself for each nested array or map, with no limit. One nested array costs 2 bytes, so an
  update below 256 KiB can nest 130,000 levels. The stack overflow aborts the process; `catch_unwind` does not catch
  it. Each org of the process stops.
- Evidence before the change: `a_deep_value_is_invalid_update` (K8, 100,000 nested arrays, in a child process): the
  child stopped with signal 6 and "thread 'record_tests::a_deep_value_child' has overflowed its stack / fatal
  runtime error: stack overflow, aborting". `a_value_at_the_depth_limit_applies` failed: 129 levels applied.
- Tests: K8, and `a_value_at_the_depth_limit_applies` (1, 32 and 128 levels apply; 129 is `InvalidUpdate`).

### 3. rustc warnings off for this crate (`Cargo.toml`)

- What: a `[lints.rust]` table with `warnings = "allow"` at the end of the manifest.
- Why: Cargo shows the rustc warnings of a path dependency (it caps the lints only of a crates.io or git
  dependency), and `CARGO_BUILD_WARNINGS=deny` (CI) then fails the build. This does for the copy what Cargo does for
  a crates.io dependency. Never edit the vendored code for a tool.
- Evidence before the change: with rustc 1.100.1, `CARGO_BUILD_WARNINGS=deny cargo clippy -p ferrobase-yjs
  --all-targets` failed: "`yrs` (lib) generated 56 warnings" and "warnings are denied by `build.warnings`
  configuration". The warnings: 17 `mismatched_lifetime_syntaxes` (for example `src/sync/awareness.rs:141`, `fn
  iter(&self) -> AwarenessIter`), and `dead_code`, `unused_imports`, `unused_variables`, `unused_mut`,
  `unused_assignments`.

### 4. A decoded count reserves at most what the remaining input can hold (`src/encoding/read.rs`, `src/updates/decoder.rs`, `src/any.rs`, `src/block.rs`, `src/update.rs`, `src/state_vector.rs`, `src/sync/awareness.rs`)

- What: the trait `Read` gets a required method `remaining()`, the bytes left in the input (`Cursor`: the buffer
  after `next`; `DecoderV1` and `DecoderV2`: their main cursor). Each reservation that a decode sizes from a count
  that it read reserves at most `count.min(remaining())` entries; a map of `Any` reserves at most
  `remaining() / 2` entries, because each entry needs at least two bytes (the length of its key and the tag of its
  value). Only the reservation changes: the loop still reads `count` entries, so a list that the input really holds
  decodes as before (it grows on push past the reservation), and a list that the input cannot hold stops at the end
  of the input (`EndOfBuffer`, `invalid_update`). The JSON content keeps its old error for a count of 2^31 or more
  (the count is an `i32` there, and a negative count still makes the reservation overflow).
- The sites (each reservation from a decoded count in `src/`):
  1. `update.rs` `Update::decode`: `clients.try_reserve` (the client count).
  2. `update.rs` `Update::decode`: `blocks.try_reserve` (the block count of a client).
  3. `any.rs` `Any::decode_nested`, tag 118: `map.try_reserve` (the entry count of a map; `/ 2`).
  4. `any.rs` `Any::decode_nested`, tag 117: `arr.try_reserve` (the entry count of an array).
  5. `block.rs` `ItemContent::decode`, JSON: `buf.try_reserve` (the string count).
  6. `block.rs` `ItemContent::decode`, Any: `values.try_reserve` (the value count).
  7. `state_vector.rs` `StateVector::decode`: `sv.try_reserve` (the client count).
  8. `sync/awareness.rs` `AwarenessUpdate::decode`: `clients.try_reserve` (the client count).
  Not changed, because they reserve nothing from a count (they grow on push): `id_set.rs` `IdRanges::decode` and
  `IdSet::decode`, `id_map.rs` `IdMap::decode`, `state_vector.rs` `Snapshot::decode`, `sync/protocol.rs`
  (`read_buf` checks the length against the input). Other `with_capacity` calls of `src/` take a length of data
  already in memory (an encode, a read of a document, a serde size hint of our own value), not a decoded count.
- Why: the upstream `try_reserve(count)` fails only when the allocator refuses. A `HashMap` writes its control bytes
  at the reservation, so a count of 2^26 in 4 bytes touched about 128 MiB, and nested maps add up: 4 levels gave
  515 MiB from 41 bytes, and 128 levels gave 8.1 GiB from an update of 262,144 bytes (the update limit of the spec).
  A `Vec` reservation is only address space: macOS and Linux both map a large block lazily, so it adds no resident
  memory until written (with strict overcommit Linux refuses it, which is also `invalid_update`). The cap still
  matters there: it keeps an input from making the allocator reserve gigabytes of address space.
- Evidence before the change (`crates/ferrobase-yjs/tests/k11.rs`, debug test build, macOS, peak of the child
  process): `any_map_2_26` 134,112 KiB; `any_nested_maps_4x2_26` 527,520 KiB; `any_nested_maps_128x2_26_at_size_limit`
  8,500,416 KiB; `update_clients_2_26` 134,032 KiB (limit 65,536 KiB). With the cap at one byte for each map entry
  too, the 128-level case gave 73,504 KiB; with two bytes for each map entry, 40,768 KiB.
- Limit: the cap follows the input size. Nested maps still add up to about depth x input size: a probe (not a test)
  of 8 nested maps in a 64 MiB input gave a peak of 724,320 KiB (199,472 KiB before the decode). A caller must keep
  its own size limit for each input (update 262,144 bytes; the larger transfer and state inputs are not bounded by
  this change).
- Tests: K11 `a_huge_count_is_invalid_update` (10 cases, each `invalid_update` with a child peak below 64 MiB) and its
  twin `a_normal_count_applies`, in `crates/ferrobase-yjs/tests/k11.rs`. The peak rule proves the `HashMap` sites
  (1, 3, 7, 8): with its cap removed, each one's case goes over 64 MiB. It does not prove the `Vec` sites (2, 4, 5,
  6): with their caps removed, their cases stay green, because the reservation is never written. Those four sites rest
  on code reading only: an open proof gap for the owner. A test of them needs a counting global allocator, which is
  `unsafe` code, and no `unsafe` is allowed without the owner's approval.

### At an upgrade

Copy the new package as "How it was copied" says, and write the table again with the command below. Stage the
exact copy. Make each change again (if upstream has made one of them, remove it from this list), write the patch
again with the command above (the patch file must not be in its own diff), and record its hash below.

## When the toolchain changes

- rustfmt: `vendor/.rustfmt.toml` (`disable_all_formatting = true`) keeps rustfmt off this copy
  (`vendor/oxc_react_compiler/VENDORED.md`, "When the toolchain changes").
- rustc: change 3 already allows each rustc warning of this crate. Clippy does not read it: it is not a member of
  the root workspace.

## The patch

SHA-256 of `LOCAL-CHANGES.patch`:

patch: 316716bab854947255fa713d363b09b5651eb0bc4c4df954c4bc483212f1cb9b

## The files

SHA-256 of each file of the package (from the `.crate` file), that is of each file of this directory but this file
and `LOCAL-CHANGES.patch`, before the local changes:

```sh
cd vendor/yrs
find . -type f ! -path ./VENDORED.md ! -path ./LOCAL-CHANGES.patch | sed 's|^\./||' | LC_ALL=C sort \
  | while read -r f; do printf '| `%s` | %s |\n' "$f" "$(shasum -a 256 < "$f" | cut -d' ' -f1)"; done
```

| File | SHA-256 |
| --- | --- |
| `.cargo_vcs_info.json` | 08ecd25b9e38af338135741e8d57a33d459627d13518f67208c8b85b177828fc |
| `.gitignore` | 206b35dbf8d7a73bad6e0f3afc1ad34f3b7c7b05be2c74057b7ae8febb96cc0d |
| `Cargo.lock` | de53a6904e05d0e9a1bacd33140b24255c8b540dd59109bc080af167a204a4f8 |
| `Cargo.toml` | cc65d69dc476941ea663ab7d9e841b591e3338f03f9d1b1b09ce2e7593a8a731 |
| `Cargo.toml.orig` | 163ff848427e3d7aa618894270f46c10b5e920ed1fcbf75ce5e8f6a010e752f3 |
| `README.md` | 6c56d67ee262839d49c3d5bba0930800274f78d5a3a3aacb7225d9649f019b6c |
| `benches/benches.rs` | b3196024b9e3904085a3927e1cfcfee3dce38baeb71c7f259d83384a38bb6784 |
| `benches/id_set.rs` | 90790cde288a056b6dcf33f5b4e006295e4e400eebafc3c936fc904350be6761 |
| `benches/serialization.rs` | ba868f355a910b39e4121621b585ef885a583340d1fca856d7c3c1249042fb23 |
| `benches/text_utf16.rs` | c33941da03ee9f0cccf436c7d2a7a455aceb6bddbe03375fb0c713fb0416a10d |
| `src/alt.rs` | cdd569c656ac5bb94f353886f5f1bf9d49e07b40bff2033d840c75975d50e272 |
| `src/any.rs` | 2e5ee918b0c29a707ae259bd71474f5f6a72045f8bf062de2f5aa979c4591230 |
| `src/atomic.rs` | 3a3f2cfeacbc6d97a678d72a6a975ee0fde6e54f8e95a8ed8c74989cafb24784 |
| `src/block.rs` | b2a7adca50a0e711dd36dbb996539cad8c06e802ebc030b60ba6c87033e10b21 |
| `src/block_iter.rs` | 176074723260296892a8567cb660c5a81b87984c7149407bee745483fd9354b2 |
| `src/block_store.rs` | f847209b60ca6e2b9d5667a586fe8fc5271dfa1b844e9b3d9b2d6d0bdd976391 |
| `src/branch.rs` | 22734a9877161f87f1543fbd6fe27099dc4a14d886f9485e04d8b328008aa794 |
| `src/doc.rs` | 78d7474d2301eddd44d662c2b3345a7b946c798d739a2ee5ffd99830faeaac1f |
| `src/encoding/mod.rs` | bde6947363f0c42106035b2da31d5e62e964d15af507f533e8a7a4d052fc3c02 |
| `src/encoding/read.rs` | 884de5cefcde0b36f8e9adb06a53611c52c69048498cd1239bcf4aec1eef9649 |
| `src/encoding/serde/de.rs` | a4cfb97aca9fa5045dafd55ac89406a1ff00846f543319c569f78b378f3cf31c |
| `src/encoding/serde/mod.rs` | fcc015de3dd54231a2588b4827961e2f65de0cbe0d5ada574eb25de81e7b1a78 |
| `src/encoding/serde/ser.rs` | 02c607ee20c839a5a74047446b4ac29b04bdbd83251dd541737c54d83edbd211 |
| `src/encoding/varint.rs` | 37d24f5ee019a59ec83d95e1b85b2d12432e8ac09ec26d2ac4ac352c728c7dfc |
| `src/encoding/write.rs` | a0117c689ec93bcb2871115791e33e3e91588486561b5811d41a0c5e53e5090d |
| `src/error.rs` | 4a57f59683c17347022fd087fad9a2a30b22ee825f8ff52b29b992558da6f2f2 |
| `src/event.rs` | 2658442ab8b5eea485217ec2ff7dae57599f9c5623734ad2d893f3604642bd9a |
| `src/gc.rs` | de5d40a6856789e6c000ab735c9ff8f93e34854025663c1477cf1c86336b1055 |
| `src/id_map.rs` | 579ccb3ec2208eb983106d65ffcae30c500b3e24c92174451868e709b09105cf |
| `src/id_set.rs` | 49e386c51b6297ae278361abea6f3181c8939ef5bb5c33c70d0f8060f07f0d25 |
| `src/ids.rs` | 9040539c9ef680ca10e04f765cfc0a23052be0f0b56ef8b17891f7c0099c299d |
| `src/input.rs` | 78eff9f0128a0bb2b13e9c6e844d5a1b15904c6b30498469944f0b4df3ba5fd1 |
| `src/iter.rs` | c1303953bec70bb2b68b02b7948fa7c2f43b8c3f7389885f457e8d9a501c552f |
| `src/json_path/iter_any.rs` | 8a4d997539c6a25df95ad606c12d2087f9be849ee8d193fc29477bea1d2efa9e |
| `src/json_path/iter_txn.rs` | ce864d642ec05dfc5bceabf0c526ed340c0a99c16e13332af899363462729585 |
| `src/json_path/mod.rs` | da4d9067a1e8d868899d0c6762a2afabf51ab04a8d0601008b6a3a56fdf8dd1e |
| `src/json_path/parse.rs` | 4f521787b5bb445d02ab601a0e2cf0acf6ee4b59a0552993f7938e4aece16829 |
| `src/lib.rs` | e8ce7ff1ba92cfbaa6158e1dcac7b200b02664c2cae513fd1efcfa4f3fa87b5a |
| `src/observer.rs` | b08f6e1c3f390eec764d316033373eb460437d1b6ccc308e2215895da6133aac |
| `src/out.rs` | 7f4562d84cc16d56e679d0ec178617367660e70a0c86bab5147ee340a38a7c85 |
| `src/slice.rs` | 1ff0a2f67813bb17a4289f786815929fa3ec342f898ffc132614f2bacdaeaf10 |
| `src/state_vector.rs` | 19a03d6cf0a4f174df9d7e2b22ed1f96d13064aed42f3af41edcfd3e4ba6680b |
| `src/sticky_index.rs` | 706b682e817f072ed5ce6182c1b688c5d39b113a80e5da7c9df35bab92e79c92 |
| `src/store.rs` | 57ff76bbc9c48b46a74cefce5a884732352dd7ca830b9513c435c1b5730d625a |
| `src/sync/awareness.rs` | c322d3efeec96b36a0c2fa53c96c49c84ead2de51c7e307ae09f8dc8e74440e8 |
| `src/sync/mod.rs` | 5999c93424d3bba819de2922ef49f93857e5b286f334150e2a9358b977cb7f7a |
| `src/sync/protocol.rs` | 0887f7e7d1007a879316bc8adb1fe1dbd7aabfa71842571ce6183b7779a7bbdd |
| `src/sync/time.rs` | bc302d99aa85f9d3169752c3369882e6cd806e5856f70e4c2828f6063c35087c |
| `src/test_utils.rs` | 1c8a82325fbd4974cd973bb4bd4150021734a432b70149f14bc4eb8e823bb044 |
| `src/tests/compatibility_tests.rs` | 6a6e9761d6174f598b530901ccfec965b07eba2cf54e9ff652fc18e146ac5947 |
| `src/tests/edit_traces.rs` | f8b5965ae50bd369fc5e2ce73e1ed7a43b29d6461224512fed93f8dd5d810e8f |
| `src/tests/edit_traces_tests.rs` | 11f875b7abbbc6ec664c1e7f28ccaac9c903307f05baada6e65bfa440aad1962 |
| `src/tests/mod.rs` | bed339b92949cceadfc5d128c85a35a6009a72cb4affb676988f41e440431eca |
| `src/transact.rs` | e0ee48b3a108a0bf05669be06c90db5b2dc6c846579d624ac587b7759ea0520c |
| `src/transaction.rs` | 7fa11d9846943101d5e918211b5c8c227b4a3a144980f063a1e52ad831287f23 |
| `src/types/array.rs` | 93d985cb367551577af2d6534a85f09ad057a42cee8dab9cd58054dd3c490e88 |
| `src/types/map.rs` | 15a756f5c915199733fbb54ba3de628330dfdff33befaffd8ab7fe184ba8deac |
| `src/types/mod.rs` | f72f80be52806a46d23450a82dad0e7dd1b9a02fc09ae3027513ab562580af43 |
| `src/types/text.rs` | 14c8c42b006de5d799441d606141e77c1f6ff3b39003456ebf8c465b10853226 |
| `src/types/weak.rs` | d27a49c7ab115e8e72b729c153cc7065f5293a348df542fcf94d1e4db269fa39 |
| `src/types/xml.rs` | aa1071730511d373d2766e9af38326e160099e03bf4b6928817d53722e14f0e2 |
| `src/undo.rs` | ef1895a510a042cabcbbde6adb9fa2c7524e26e2b8302ef99d33917f442433b2 |
| `src/update.rs` | 505a6331a45e5fe8d37a47ae2c3dd71c3b9246cb233c1787bd33b4dc13a3e396 |
| `src/updates/decoder.rs` | 01510012ceff7c5af73bb9735a96a212ddd2b15298b781e10053ee02c88d6a9b |
| `src/updates/encoder.rs` | 1f46ca23a3108d86a1ac4687e7dc0bdf762b8c61b834ea0c31a3066316fa7bf6 |
| `src/updates/mod.rs` | 12954b9be2c0512f93e93d6bf57584536aaed2689c9003a11873cc36d2850903 |
| `src/utils/client_hasher.rs` | f72c959781699537adc96b036d62aa6b91cf7f64da7c8a615be7f035b6ccc3d6 |
| `src/utils/mod.rs` | 814a38a0ca1b078d656b8e70236d3b0412cd8d0aee4a5405299d8342fb4574b1 |
