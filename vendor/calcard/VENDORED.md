# Vendored: `calcard` 0.3.14

This directory is an exact copy of the files of the crate `calcard` 0.3.14, as published on crates.io, without the
directory `resources/`. There are no local changes. Do not edit it. A test (`the_calcard_copy_is_the_crate` in
`crates/ferrobase-pkg-dav/tests/vendored.rs`) fails when a file of this directory is not the file that the table
below records, when a file is not listed, or when a path starts with `resources/`.

## Source

- Crate: `calcard` 0.3.14, https://crates.io/crates/calcard
- SHA-256 of the `.crate` file (`calcard-0.3.14.crate`): `c601473ec15a875626bce73db1a1f0fc81e9c949ca25f1463b714947c0a70a1f`.
  It is equal to the `cksum` of the line of 0.3.14 in the crates.io index (`https://index.crates.io/ca/lc/calcard`).
- Licence: MIT, chosen of `Apache-2.0 OR MIT` (`LICENSES/MIT.txt`; the copy also holds `LICENSES/Apache-2.0.txt`).
- Local changes: none.
- Left out: `resources/` (3,361 files, about 25 MB, test data from other projects, `resources/SOURCES.txt` of the
  crate names them; owner answer 1 of 2026-12-21). The unit tests of the crate that read them cannot run in this
  copy.

## Why it is vendored

Spec owner decision 2: each new crate of the DAV server is vendored. The CalDAV part of the WebDAV package reads
and writes iCalendar texts with this crate (plan dav-3, ruling 2). Its own dependencies come from crates.io.

## Features

The root `Cargo.toml` has `calcard = { path = "vendor/calcard", default-features = false, features = ["jmap"] }`.
The feature `jmap` is on for one reason: with it off, the crate gives two rustc warnings (`dead_code`: the enum
`common::IdReference` and its function `parse`, `src/common/mod.rs:247` and `:254`; only `jscontact`, which needs
`jmap`, uses them). A path dependency does not get `--cap-lints`, and CI denies warnings
(`CARGO_BUILD_WARNINGS=deny`). The other way, a local change of the copy, is refused (owner answer 2). `jmap` turns
on the crate's feature `serde` too, and adds `jmap-tools`, `uuid` and `serde_json`. `rkyv` stays off.

## How it was copied

In a new empty directory `<scratch>` (mode 0700). The hash was checked before `tar`, and `resources/` was never
extracted. The directory of the archive was renamed with `mv`. No file was changed. `<scratch>` was deleted.

```sh
curl -sSfL -o <scratch>/calcard-0.3.14.crate https://static.crates.io/crates/calcard/calcard-0.3.14.crate
shasum -a 256 <scratch>/calcard-0.3.14.crate
curl -sSf https://index.crates.io/ca/lc/calcard   # the "cksum" of the line with "vers":"0.3.14"
tar -xzf <scratch>/calcard-0.3.14.crate -C vendor --exclude 'calcard-0.3.14/resources'
mv vendor/calcard-0.3.14 vendor/calcard
```

The crate's own `.gitignore` (a file of the copy) names `Cargo.lock` and `*.md`. So `vendor/calcard/Cargo.lock` and
this file are added to git with `git add -f`.

The directory is a member of the vendor workspace (`vendor/Cargo.toml`).

## The licences of its crates.io dependencies

Each crate that the copy added to `Cargo.lock` (plan ruling P11), with the licence of its `Cargo.toml`:

| Crate | Version | Licence |
| --- | --- | --- |
| `chrono` | 0.4.46 | MIT OR Apache-2.0 |
| `chrono-tz` | 0.10.4 | MIT OR Apache-2.0 |
| `hashify` | 0.2.9 | Apache-2.0 OR MIT |
| `iana-time-zone` | 0.1.65 | MIT OR Apache-2.0 |
| `iana-time-zone-haiku` | 0.1.2 | MIT OR Apache-2.0 |
| `jmap-tools` | 0.1.8 | Apache-2.0 OR MIT (`#![forbid(unsafe_code)]`) |
| `mail-builder` | 1.0.0 | Apache-2.0 OR MIT |
| `mail-parser` | 0.11.9 | Apache-2.0 OR MIT |
| `phf` | 0.12.1 | MIT |
| `phf_shared` | 0.12.1 | MIT |
| `sha1_smol` | 1.0.1 | BSD-3-Clause (through `uuid` with `v5`) |

`ahash`, `siphasher`, `serde`, `serde_json` and `uuid` were in `Cargo.lock` before. No crate has an AGPL, GPL or LGPL
licence (spec 28).

`chrono`, `iana-time-zone`, `iana-time-zone-haiku` and `sha1_smol` hold `unsafe` code. They are accepted as dependencies
(controller ruling of Task 1): the ban on `unsafe` applies to the code of this repository, not to its dependencies.

## The gaps

The gaps of the crate (plan dav-3, ruling 3). Each is pinned by a test of `crates/ferrobase-pkg-dav/tests/calcard_gaps.rs`
on this copy, with its input in `crates/ferrobase-pkg-dav/tests/fixtures/ical/gaps/`. `dav` does the correct work in
its own code; the copy does not change.

- G1 `expand_dates` has no time window; each walked instance counts toward `limit` (`a_limit_counts_the_past`).
- G2 A VTIMEZONE resolves only by its TZID, `X-LIC-LOCATION` or a Microsoft id; its own rules are not read
  (`a_custom_zone_falls_to_the_default`).
- G3 An RRULE that does not parse is kept as text (one instance, no error); one that does not validate gives an error
  and no instance (`a_bad_rrule_is_text_or_an_error`).
- G4 An override that matches no instance is appended (`an_unmatched_override_is_appended`).
- G5 The ranges of BYSETPOS and of the BYDAY number for DAILY and YEARLY are `TODO`s (`datecalc/validate.rs`;
  `the_range_todos_are_pinned`).
- G6 VJOURNAL parses (`vjournal_parses`).
- G7 UNTIL in UTC is compared with the local time of DTSTART as if it were UTC (`until_in_utc_is_read_as_local`).
- G8 An override is matched by (SEQUENCE, RECURRENCE-ID) (`an_override_with_another_sequence_does_not_replace`).
- G9 A local DTSTART in a DST gap or overlap is an error (`dst_overlap_and_gap`).
- G10 A DATE-TIME event with no DTEND and no DURATION ends at 23:59:59 (`no_dtend_ends_at_235959`).
- G11 EXDATE does not apply to an RDATE; RDATEs do not count toward `limit` (`exdate_does_not_apply_to_rdate`).
- G12 After a THISANDFUTURE override, a later EXDATE does not match (`after_thisandfuture_exdate_does_not_match`).
- G13 A VTODO with DUE only ends at 23:59:59 of the DUE day (`vtodo_due_only_ends_at_235959`).

## The files

SHA-256 of each file of this directory but this file.

| File | SHA-256 |
| --- | --- |
| `.cargo_vcs_info.json` | d5724e6603707ef5ac4448027ad8c4638dd9ca58caac0e9e93fc4b31760bd3e5 |
| `.github/workflows/pages.yml` | 3d2a0eed228cf060ca7d26d97a0f3e4f4aa430754595f0e33f1a068f88f428ed |
| `.github/workflows/rust.yml` | f3fb2cba71e32cd265cdd0b5f375acf73155028565b0d3a56d7534921cde3e2d |
| `.gitignore` | 49c798c2635b818ab99863a5c59a8f6fff34f5fb7730290294da6c8ba1e7f1c8 |
| `CHANGELOG.md` | 51ac2303df3efc4633e4ba605d85e915529117c9de2d6f307cab3a2599421d3d |
| `Cargo.lock` | b364ea944b9f0c16ed0635d56d0183bb384c9fb5a9cc006fb643ea258d861f4d |
| `Cargo.toml` | ecc1931410d9eb7cb02d996a3429f764bc02d3331d850f42e45ffd18c140e53a |
| `Cargo.toml.orig` | 7ed6e56337a3b91bc8454af6c5658450162aa0edad3fb7fbe738120565b56a68 |
| `LICENSES/Apache-2.0.txt` | a60eea817514531668d7e00765731449fe14d059d3249e0bc93b36de45f759f2 |
| `LICENSES/MIT.txt` | 23f18e03dc49df91622fe2a76176497404e46ced8a715d9d2b67a7446571cca3 |
| `README.md` | de39a3b5cb418267da91452d17e64dfc5e20156876aeef835af05a3d0d389f6d |
| `src/common/iana.rs` | e9a81ed8d3dc0086e23faf9c13790cbf4e84b3d6875575a29af9094ef8e68626 |
| `src/common/mod.rs` | 141a7d1840fad376805cd32584caa7bba9672c895e6f68765a24bf688332d722 |
| `src/common/parser.rs` | 05c71ea6ffb3fcd394ea31d5a31fd1353c96701f0bf31541cae4d530586f2c4e |
| `src/common/timezone.rs` | 826ea438e23a0d0bee135d9e96c976ae21a5ff8679255efbc975fa40c40ed940 |
| `src/common/tokenizer.rs` | 58a47303a652640625996fa3535b768a018fc2bc4ac82f26b5b7afe9a996fc6e |
| `src/common/types.rs` | 633ac7430a2e902eb689c1a94d077889f4f104addf8214f53e46b5c3c5d34f2b |
| `src/common/writer.rs` | 1da11202ca63b4fc799cb3181930ced9fe4febb9010982afd887b23a319bc65b |
| `src/datecalc/checks.rs` | d2015d9d15e33209e0fb017d2fd9eff6986bc090784d5171dcab646c873108c7 |
| `src/datecalc/counter_date.rs` | ea5b6c011ddebf72abcce8adb00cc40575ffd1fffb0b08118d6ad78c01e56483 |
| `src/datecalc/easter.rs` | 60c0fb6a852ab07d2792f05e3700c3aa862cfd8952930b6c29c323704001759a |
| `src/datecalc/error.rs` | a94ffeef3948a76137a1ac359209dff2b7953112bc38d23de52a331fbb39ea95 |
| `src/datecalc/filters.rs` | 4422ff7eb3948ae203b220d713026348c98ea00a8a0ea596b7a3d3ec91bec506 |
| `src/datecalc/iterinfo.rs` | 06369110dcabbc2712da54c0fc5a79f7da09540cfac22d4e72bcb1632489798a |
| `src/datecalc/masks.rs` | 7f907ac112da85f66d34841f16895dd873041fe4e9bcc2e31c562747cd97049e |
| `src/datecalc/mod.rs` | 068a5a34f7cffe08e1315cc2f5620c372944c6e1060a80aa92ffeb223912e25d |
| `src/datecalc/monthinfo.rs` | a2a59fa790d353272f3c15fea5c44215b941e5f5676ef369ad76b360df36d56c |
| `src/datecalc/pos_list.rs` | b1c93448420122decd435fe851a9d42db3b08568cff255aa37989cf99d24aae6 |
| `src/datecalc/rrule.rs` | 25bd85bcec5d60fad31e0c01785e7663b37107369b95463a0d72710177c5322f |
| `src/datecalc/rrule_iter.rs` | a55118667c4dbacc683650bd7d45bbf56cb4d369aafb744e5e951f3b290e8edd |
| `src/datecalc/utils.rs` | 81bd5fc6b9a34175b507ee903da6b1811ee4d3a423ac04a02bb92c30a26963b5 |
| `src/datecalc/validate.rs` | d03a90af541ad7057a90dee0d8cd12cac42f089e996d4df649ab9187f5096748 |
| `src/datecalc/yearinfo.rs` | 87ae6cb9c3b7000b866bf45cf9bd9d1ad9fb7a62d018949e7f1f5c57c2783955 |
| `src/icalendar/builder.rs` | 745548e925c6a20e94930d62c33fd858665926bd06f5326f220a307c80e07aaf |
| `src/icalendar/dates.rs` | 012e2bac8d54ec8c8eaaaef79e9fbfc746d399902e868068f08426f51f6e910a |
| `src/icalendar/mod.rs` | 62b4d153ab2e1dc356e8ba032f4e74590d427bb3348aa5cb1756d96c50e54b6a |
| `src/icalendar/parser.rs` | 0b5a47f49b1b9f019cdaa862dcf0b54239882cfacdc81faa78b292afb5204c4e |
| `src/icalendar/rkyv_timezone.rs` | f12391c92e37490ba997be28cd133129463a517cfd248f66c2f37cb1af533a20 |
| `src/icalendar/rkyv_types.rs` | 898b8a36efbadcc56ff6a00ab496f96825872dc33b5ce0ce7dc7ade0d2c14e0d |
| `src/icalendar/rkyv_utils.rs` | ee755558074384e5df32bc1845265a9c39d56490fc536e0a81cb1e98f55bd725 |
| `src/icalendar/rkyv_writer.rs` | 6d64a7cc55e155a095a02b8b9ee8844cf00cf20aac45fce51124ad110e821f4f |
| `src/icalendar/timezone.rs` | 5e9c97b51afff48d3af9f9cf2ccffd04ffde31914322d2f7264cf56a8889088b |
| `src/icalendar/types.rs` | d84a51cb1f2932106e7ed5955492e599a0d341aa7e05c2d6c4693a7f36a9b083 |
| `src/icalendar/utils.rs` | d4f55c48888c2a57dfe0d13699c33f138880f3c30da4f64845e9151080caa8cd |
| `src/icalendar/writer.rs` | 9aba259582522654f4da6eef52631d528f4ea7f0fda0dda417c105546ad04511 |
| `src/jscalendar/export/convert.rs` | a184a97a14eb7268fc6a8dd33a283b587378bf661a3d6d855415fb8fb7de06d3 |
| `src/jscalendar/export/mod.rs` | d5d96d62e292d646ccc747ab195b42eb68bc23fc508ce6a1b77be8e8ecd62435 |
| `src/jscalendar/export/params.rs` | 07fd2864b54399db17d7d97822fdca98e09b3d4ae2aac0910138e1233eaab7b2 |
| `src/jscalendar/export/props.rs` | 2d6becea0f2c7b3b744710854f6ab0a9e2f9e155c800c0b84828343070dade0c |
| `src/jscalendar/import/convert.rs` | ed68ddd2c59188e8eece8bff860a2e7e443aed672a9dbb22d3940ceb064849fe |
| `src/jscalendar/import/mod.rs` | d519c64deb3b57dc08cb34d419afbaa6de9db5883cf5ee59fe1a7c2f1093dd74 |
| `src/jscalendar/import/params.rs` | a1060302c4f4ba999d2c669b9c3e9082fd6cf081ec13c98e6b1037624a97a659 |
| `src/jscalendar/import/props.rs` | 9e040e26bf17c2ed24e6d927978973c2b05a89959345167c4a6ac3b83700a6c3 |
| `src/jscalendar/mod.rs` | acbf99a60338ce8a0fb3371621e0b9a99ea12cfeccee99c88256588c13f98ce3 |
| `src/jscalendar/parser.rs` | af630132663eccaea10778f5ad3c96ec117f1fa4734bcc213e4f5df12359bd72 |
| `src/jscalendar/types.rs` | f83b81cee515ac2ee019359063700c61532526ee992b4e94e83fea11847a224d |
| `src/jscontact/export/convert.rs` | 89d8f05cc5a8717994700e47abc9685033039b470af81e098d53158a2eb86b1d |
| `src/jscontact/export/entry.rs` | 29cb3b806802562bd5c7ee54370f1e6aaa521e080f220b48b1f09afd7191b63f |
| `src/jscontact/export/mod.rs` | ea39b27f1172a5f8772c42e6f4d6b32fe69e7a32e8b8b4de3f028748e53474cb |
| `src/jscontact/export/params.rs` | 4fe86a235ba8b775e4360af40207b65ee1294b92f45b7c64c20de195460abd0e |
| `src/jscontact/export/props.rs` | 87305b05005b535d11292a3ed38bb05215c7cf0bdfb599ff841814f25f50a460 |
| `src/jscontact/import/convert.rs` | 21ff9b8169e67441f8f93f3f1aa20ea899ccaf8eb7d172d784f9d2089fa83f0d |
| `src/jscontact/import/entry.rs` | 18ef600b1fa3377b990b2a40d8053021698596b6d89a5247bc9a205b6e96261c |
| `src/jscontact/import/mod.rs` | be12b4d18047e4cc26f9f93ad948eff1cb63d714ec93782ef25cc8b4f8b57645 |
| `src/jscontact/import/params.rs` | 919b302c6afe9e6aa4f0d6cafec9e248e25b87604d7906272687a13346ac8942 |
| `src/jscontact/import/props.rs` | 7e0bb2328852ec66946547406595b519793985b64d768dd64b64d87f88ce5ab8 |
| `src/jscontact/mod.rs` | 5ae0853075a98771be3d1b4ec9590b954c172da173741c52223ba78ed856fbe4 |
| `src/jscontact/parser.rs` | fad204ba4582c8063483a5cdf3e0875b082fbacab0ae8d9dfbfbb01da5e3e2ed |
| `src/jscontact/types.rs` | cd6f8ace963d9e2e822642d54f8867ab7c57da86d7fc3b66f60d3dcb177ce02c |
| `src/lib.rs` | 5be240bc7844713ff27f92d9a4b80535c17037b07dce4df7fc3ba25e2a53de9a |
| `src/vcard/builder.rs` | 9f56a68c7da49e5d35c1069210cdb3e2d4fdc20fb9153c3f0d90864f8ed73efd |
| `src/vcard/media_type.rs` | 7979527122c8e9d1ad8bd57ec4870aa372c82c2df1dc6fd09522235cf079f9c1 |
| `src/vcard/mod.rs` | 180b388b5b7c929e8780dc152f090269fcf8c079a1a5c501facd3d9bc5f7c26c |
| `src/vcard/parser.rs` | 101548a1e953f12daaec685d5cd5b0a35de97898cc332ca40a5155ed7725c31f |
| `src/vcard/rkyv_types.rs` | c2a203d7209ce9a20e472abedc5ec58c414eaf6886f5bf8f515a4577f93d6300 |
| `src/vcard/rkyv_utils.rs` | 631f366d020980567bfb32b64c7663e7ddabdcd4f9d4451f90b425e7553f6730 |
| `src/vcard/rkyv_writer.rs` | 3b636783caedef421a5de8ce1c576a7294ce76c594984dad4dc5eb5f9172711b |
| `src/vcard/types.rs` | de0f0d30f355362a983f38935b29f8f8619369c0a6090ab02182a775c916b4c9 |
| `src/vcard/utils.rs` | 2aa782b051a55d4c7fd5bdb1f93351e1e6d7805b2f72ab2a2adfdbb469ee0098 |
| `src/vcard/writer.rs` | 1e4875d5c57da78349555fcb8b537f8e8f80a5ae0c3c6b8500854565e9855fb8 |
