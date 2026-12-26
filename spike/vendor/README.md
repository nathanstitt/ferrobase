# Patched copies of y-octo (spike only)

These directories are copies of two crates.io packages, with local patches that the owner approved for the spike only
(2026-12-22: "write the 2 y-octo patches (64-bit varInt, float/arbitrary_precision fix; approved for the spike
only)"). `spike/Cargo.toml` uses them through `[patch.crates-io]` and excludes this directory from the spike
workspace. They are not in the root workspace and not in `/vendor`. Do not use them outside `spike/`.

| Directory | Package | SHA-256 of the `.crate` file | Source commit (`.cargo_vcs_info.json`) |
| --- | --- | --- | --- |
| `y-octo` | `y-octo` 0.5.0 | `e6e65bb1a48f544378944b7a4733e263c3e8425c4f76297e68a9b7f4370a7643` | `1210cf6f38472e14edbc8cdb864be9913e3c20ed` |
| `y-octo-core` | `y-octo-core` 0.2.0 | `3f33df5bbde25f7e99f2fee94a7e94b5207f3837485a8562655368d24437d1da` | `847c017b0902d87ac4aef0abb9f940203c5ca7c4` |

Licence: MIT (the `LICENSE` file of each package).

## How they were copied

From the registry cache, with no network: `tar -xzf "$HOME/code/vendor/cargo/registry/cache/<index>/<name>.crate"`
in this directory, then `mv` of `y-octo-0.5.0` to `y-octo` and `y-octo-core-0.2.0` to `y-octo-core`.

## The patches

Each crate has a `LOCAL-CHANGES.patch` (a `git diff --abbrev=8` from the package files to the copy, made in a scratch
git repository of the `.crate` files; an empty context line has no space). `git apply -R --check
--directory=spike/vendor/<dir> spike/vendor/<dir>/LOCAL-CHANGES.patch` checks it. Each changed line has the comment
`ferrobase spike patch (a)` or `(b)`. No other file differs from the package.

| Patch | Crate | SHA-256 of `LOCAL-CHANGES.patch` |
| --- | --- | --- |
| (a) | `y-octo-core` | `805d9117644d630c828d3db87f0b6b83115537fda817c2a0d357a261e4378cb3` |
| (a), (b) | `y-octo` | `63b567661c276273c18efd5e3265f09cd41b5124ef2336517ccc4f018bebebae` |

- (a) An `Any` varInt (lib0 tag 125) reads the 53-bit range of JavaScript (lib0 `readVarInt`), not only 32 bits.
  The update decode (`y-octo-core` `decoder_v1.rs` `decode_any_scalar`, new `varint::decode_var_i53_with_sign`) and
  `Any::read` (`y-octo` `doc/codec/any.rs`, new `CrdtReader::read_var_i64_with_sign`) give `Any::Integer` when the
  value fits 32 bits, else `Any::Float64` (exact up to 53 bits). Nothing else is widened: `Any::Integer` stays
  `i32`. y-octo writes such a value back as a float64 (tag 123), which JavaScript reads as the same number. The Go
  server writes it as a varInt and Yjs writes it as a float32 (tag 124) when that is exact, else a float64; so the
  bytes can differ from what Yjs writes for an integer that is an exact float32 (for example 2^40), and the value is
  the same. Evidence: S5 row 3 (a real tinycld Text checkpoint, `invalid_update/varint_too_large`) and the S7 row
  "an `Any` integer of 2^40".
- (b) With serde_json `arbitrary_precision` (on in the root workspace), `Any`'s `Deserialize` reads the private
  number map `{"$serde_json::private::Number": "<text>"}` as a number: an integer text as in (a), else a float64.
  The same kind of fix as `vendor/yrs` local change 1. Evidence: the S7 K7 rows and the text fixture rows
  (`fontSize` 12.5 became a map).
