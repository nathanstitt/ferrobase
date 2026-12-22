# S7 engines: yrs (vendored 0.28.2 + local changes) and y-octo 0.5.0

Made by `cargo run --release --manifest-path spike/Cargo.toml -p yjs-2d3 -- engines` (release build, macos). Each row is `pass`, `FAIL: <reason>` or `not run`.

## K1-K10 (record_tests.rs ported), fixed client ids

Columns: the server engine with peers of the same engine, then across (server of one engine, peers of the other). K7 reads the delta with a reader peer of the column's peer engine. K10 uses awareness bytes of y-protocols written by hand (join clock 1, stale leave clock 0, leave clock 2).

| Case | yrs | octo | yrs server, octo peers | octo server, yrs peers |
| --- | --- | --- | --- | --- |
| K1 reconnect after GC and a full state | pass | pass | pass | pass |
| K2 a full state keeps pending updates | pass | pass | pass | pass |
| K3 a duplicate delivery is harmless | pass | pass | pass | pass |
| K4 a reseed duplicates the base (twin: same document) | pass | pass | pass | pass |
| K5 the merge of a batch equals its parts | pass | pass | pass | pass |
| K6 a bad update is invalid_update and changes nothing | pass | pass | pass | pass |
| K9 the restore prototype converges on two peers | pass | pass | pass | pass |
| K9 order equals JavaScript Yjs (XABC; the restore is made by the peer engine) | FAIL: order (JavaScript Yjs gives XABC): got "ABCX", want "XABC" | pass | pass | FAIL: order (JavaScript Yjs gives XABC): got "ABCX", want "XABC" |
| K7 a number in a format and an embed stays a number (JS bytes) | pass | FAIL: the encoded state holds the private number token of serde_json | FAIL: delta: got "[{\"attrs\":{\"fontSize\":12,\"ratio\":{\"$serde_json::private::Number\":\"1.5\"}},\"insert\":\"ab\"},{\"attrs\":{},\"embed\":{\"width\":3}}]", want "[{\"attrs\":{\"fontSize\":12,\"ratio\":1.5},\"insert\":\"ab\"},{\"attrs\":{},\"embed\":{\"width\":3}}]" | FAIL: the encoded state holds the private number token of serde_json |
| K10 an awareness leave removes the state; a stale leave does not | pass | pass | n/a | n/a |
| UTF-16: insert, format and remove at offsets after 😀 (2 units); the other engine reads the same | pass | pass | pass | pass |
| Cross: yrs and octo peers converge; two servers in other orders agree; each full state loads in the other | pass | pass | - | - |

## K8: nested arrays in one map value, in a child process (2 MiB stack)

Want: 32 and 128 levels apply and read back at the same depth; 129 and 100,000 are `invalid_update`. No signal.

| Case | Engine | Child exit | Result | Depth read | Decode µs | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| depth:100000 | yrs | exit 0 | invalid_update | - | 19 | pass |
| depth:100000 | octo | exit 0 | invalid_update | - | 30 | pass |
| depth:32 | yrs | exit 0 | ok | 32 | 29 | pass |
| depth:32 | octo | exit 0 | ok | 32 | 40 | pass |
| depth:128 | yrs | exit 0 | ok | 128 | 43 | pass |
| depth:128 | octo | exit 0 | ok | 128 | 50 | pass |
| depth:129 | yrs | exit 0 | invalid_update | - | 17 | pass |
| depth:129 | octo | exit 0 | invalid_update | - | 27 | pass |

## K11: a small update with a huge count, in a child process

Want: `invalid_update` (twin: ok) and a peak below 64 MiB. `octo` applies with `ReadLimits` (the server's choice); `octo-plain` with the plain `apply_update_from_binary_v1`. Peak: the child's own `getrusage(RUSAGE_SELF).ru_maxrss` before and after the decode. "Children max" is the parent's `RUSAGE_CHILDREN` after the wait (a running maximum over all children so far).

| Case | Engine | Bytes | Child exit | Result | Decode µs | Peak before KiB | Peak KiB | Children max KiB | Parent ms | Verdict |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| any_map_2_26 | yrs | 17 | exit 0 | invalid_update | 7651 | 2288 | 133616 | 133616 | 9 | FAIL: peak 133616 KiB >= 64 MiB |
| any_map_2_26 | octo | 17 | exit 0 | invalid_update | 25 | 2288 | 2576 | 133616 | 2 | pass |
| any_map_2_26 | octo-plain | 17 | exit 0 | invalid_update | 16 | 2288 | 2624 | 133616 | 1 | pass |
| any_array_2_31 | yrs | 18 | exit 0 | invalid_update | 157 | 2304 | 2576 | 133616 | 2 | pass |
| any_array_2_31 | octo | 18 | exit 0 | invalid_update | 23 | 2304 | 2576 | 133616 | 1 | pass |
| any_array_2_31 | octo-plain | 18 | exit 0 | invalid_update | 17 | 2304 | 2624 | 133616 | 1 | pass |
| any_nested_maps_4x2_26 | yrs | 41 | exit 0 | invalid_update | 37753 | 2304 | 526976 | 526976 | 39 | FAIL: peak 526976 KiB >= 64 MiB |
| any_nested_maps_4x2_26 | octo | 41 | exit 0 | invalid_update | 23 | 2304 | 2576 | 526976 | 2 | pass |
| any_nested_maps_4x2_26 | octo-plain | 41 | exit 0 | invalid_update | 19 | 2304 | 2624 | 526976 | 1 | pass |
| content_any_2_31 | yrs | 16 | exit 0 | invalid_update | 136 | 2288 | 2544 | 526976 | 1 | pass |
| content_any_2_31 | octo | 16 | exit 0 | invalid_update | 20 | 2272 | 2544 | 526976 | 1 | pass |
| content_any_2_31 | octo-plain | 16 | exit 0 | invalid_update | 15 | 2288 | 2608 | 526976 | 1 | pass |
| content_json_2_30 | yrs | 16 | exit 0 | invalid_update | 85 | 2288 | 2544 | 526976 | 1 | pass |
| content_json_2_30 | octo | 16 | exit 0 | invalid_update | 13 | 2288 | 2560 | 526976 | 1 | pass |
| content_json_2_30 | octo-plain | 16 | exit 0 | invalid_update | 15 | 2272 | 2592 | 526976 | 1 | pass |
| update_clients_2_26 | yrs | 4 | exit 0 | invalid_update | 7851 | 2288 | 133552 | 526976 | 9 | FAIL: peak 133552 KiB >= 64 MiB |
| update_clients_2_26 | octo | 4 | exit 0 | invalid_update | 19 | 2288 | 2544 | 526976 | 2 | pass |
| update_clients_2_26 | octo-plain | 4 | exit 0 | invalid_update | 14 | 2288 | 2592 | 526976 | 1 | pass |
| update_blocks_2_31 | yrs | 8 | exit 0 | invalid_update | 142 | 2288 | 2528 | 526976 | 1 | pass |
| update_blocks_2_31 | octo | 8 | exit 0 | invalid_update | 16 | 2288 | 2544 | 526976 | 1 | pass |
| update_blocks_2_31 | octo-plain | 8 | exit 0 | invalid_update | 17 | 2288 | 2592 | 526976 | 1 | pass |
| twin_map_3 | yrs | 23 | exit 0 | ok | 42 | 2304 | 2736 | 526976 | 1 | pass |
| twin_map_3 | octo | 23 | exit 0 | ok | 41 | 2304 | 2880 | 526976 | 1 | pass |
| twin_map_3 | octo-plain | 23 | exit 0 | ok | 36 | 2304 | 2880 | 526976 | 1 | pass |

## tinycld client updates (fixtures/, JavaScript yjs 13.6.33 and @tiptap/y-tiptap 3.0.9)

Each fixture holds the updates of each local transaction of two clients (V1, `doc.on('update')`), the full state (`Y.encodeStateAsUpdate`) and what JavaScript reads. A read compares the canonical form of js/canon.cjs: the XML tree (tags, attributes, text with formats), the map JSON, and the state vector.

| Case | Engine | Result |
| --- | --- | --- |
| text client updates one by one | yrs | pass |
| text client full state (encodeStateAsUpdate) | yrs | pass |
| text merge of the client updates | yrs | pass |
| text encode, then load again in the same engine | yrs | pass |
| text encode, then load in octo | yrs | FAIL: in the other engine: prosemirror differs at char 447: got `tStyle":{"fontSize":{"$serde_json::private::Number":"12.5"}}` want `tStyle":{"fontSize":12.5}},"insert":"size"},{"attrs":{},"ins` |
| text XML string equals Yjs toString() (info) | yrs | FAIL: differs for prosemirror at char 9: got `<heading textAlign="center" level="2">Quarterly plan ✓ 😀</he` want `<heading level="2" textAlign="center">Quarterly plan ✓ 😀</he` |
| text client updates one by one | octo | FAIL: after the updates: prosemirror differs at char 447: got `tStyle":{"fontSize":{"$serde_json::private::Number":"12.5"}}` want `tStyle":{"fontSize":12.5}},"insert":"size"},{"attrs":{},"ins` |
| text client full state (encodeStateAsUpdate) | octo | FAIL: loaded: prosemirror differs at char 447: got `tStyle":{"fontSize":{"$serde_json::private::Number":"12.5"}}` want `tStyle":{"fontSize":12.5}},"insert":"size"},{"attrs":{},"ins` |
| text merge of the client updates | octo | FAIL: merged: prosemirror differs at char 447: got `tStyle":{"fontSize":{"$serde_json::private::Number":"12.5"}}` want `tStyle":{"fontSize":12.5}},"insert":"size"},{"attrs":{},"ins` |
| text encode, then load again in the same engine | octo | FAIL: reloaded: prosemirror differs at char 447: got `tStyle":{"fontSize":{"$serde_json::private::Number":"12.5"}}` want `tStyle":{"fontSize":12.5}},"insert":"size"},{"attrs":{},"ins` |
| text encode, then load in yrs | octo | pass |
| text XML string equals Yjs toString() (info) | octo | FAIL: differs for prosemirror at char 230: got `textStyle fontSize="[object Object]">size</textStyle>.</para` want `textStyle fontSize="12.5">size</textStyle>.</paragraph><bull` |
| calc client updates one by one | yrs | pass |
| calc client full state (encodeStateAsUpdate) | yrs | pass |
| calc merge of the client updates | yrs | pass |
| calc encode, then load again in the same engine | yrs | pass |
| calc encode, then load in octo | yrs | pass |
| calc XML string equals Yjs toString() (info) | yrs | pass |
| calc client updates one by one | octo | pass |
| calc client full state (encodeStateAsUpdate) | octo | pass |
| calc merge of the client updates | octo | pass |
| calc encode, then load again in the same engine | octo | pass |
| calc encode, then load in yrs | octo | pass |
| calc XML string equals Yjs toString() (info) | octo | pass |
| boards client updates one by one | yrs | pass |
| boards client full state (encodeStateAsUpdate) | yrs | pass |
| boards merge of the client updates | yrs | pass |
| boards encode, then load again in the same engine | yrs | pass |
| boards encode, then load in octo | yrs | pass |
| boards XML string equals Yjs toString() (info) | yrs | pass |
| boards client updates one by one | octo | pass |
| boards client full state (encodeStateAsUpdate) | octo | pass |
| boards merge of the client updates | octo | pass |
| boards encode, then load again in the same engine | octo | pass |
| boards encode, then load in yrs | octo | pass |
| boards XML string equals Yjs toString() (info) | octo | pass |
| text V2 state (encodeStateAsUpdateV2) is refused, not misread | yrs | FAIL: the V2 bytes (633 bytes) applied as V1 with no error: state vector {}, pending true, full state 27 bytes, prosemirror read 2 chars |
| text V2 state (encodeStateAsUpdateV2) is refused, not misread | octo | pass |
| an `Any` integer of 2^40 (tag 125, a 41-bit varInt) in a map value applies and reads back | yrs | pass |
| an `Any` integer of 2^40 (tag 125, a 41-bit varInt) in a map value applies and reads back | octo | FAIL: apply: invalid_update |
| boards awareness join then leave (JS y-protocols bytes) | yrs | pass |
| boards awareness join then leave (JS y-protocols bytes) | octo | pass |

## JavaScript yjs reads each engine's encoded state

| Fixture | Engine | JS result | Roots that differ | State vector | Pending in JS | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| boards | octo | ok | - | equal | no | pass |
| calc | octo | ok | - | equal | no | pass |
| text | octo | differs | prosemirror | equal | no | FAIL: differs |
| boards | yrs | ok | - | equal | no | pass |
| calc | yrs | ok | - | equal | no | pass |
| text | yrs | ok | - | equal | no | pass |

## Summary

16 rows fail, by cause:

- 2 row(s): K9: the restore made by a yrs peer gives the order ABCX; JavaScript gives XABC (both converge). Rows: K9 order equals JavaScript Yjs (XABC; the restore is made by the peer engine) (yrs); K9 order equals JavaScript Yjs (XABC; the restore is made by the peer engine) (octo server, yrs peers).
- 8 row(s): y-octo with serde_json `arbitrary_precision` (on in this workspace): a float in a format or an embed becomes a map. Rows: K7 (octo); K7 (yrs server, octo peers); K7 (octo server, yrs peers); text encode, then load in octo (yrs); text client updates one by one (octo); text client full state (encodeStateAsUpdate) (octo); text merge of the client updates (octo); text encode, then load again in the same engine (octo).
- 3 row(s): K11: the peak memory of the child is 64 MiB or more. Rows: K11 any_map_2_26 (yrs); K11 any_nested_maps_4x2_26 (yrs); K11 update_clients_2_26 (yrs).
- 1 row(s): V2 bytes apply as V1 with no error (kept as pending), not refused. Rows: text V2 state (encodeStateAsUpdateV2) is refused, not misread (yrs).
- 1 row(s): y-octo reads an `Any` varInt (tag 125) as i32 (y-octo any.rs:179, y-octo-core varint.rs:73): a 41-bit value, as the tinycld Go server writes a millisecond time, is `invalid_update` (S5 row 3). Rows: an `Any` integer of 2^40 (tag 125, a 41-bit varInt) in a map value applies and reads back (octo).
- 1 row(s): other (see the row). Rows: JavaScript read of text (octo).

2 information rows are not `pass` (search reads the canonical tree, not the XML string): text XML string equals Yjs toString() (info) (yrs); text XML string equals Yjs toString() (info) (octo).

## API fit: the plan's server needs against each engine's public API

Each engine is graded by its own public API. The column "Wrapper work" lists what a server crate must add on top:
for yrs, a change to `ferrobase-yjs` (`crates/ferrobase-yjs/src/doc.rs`, which today gives apply, encode, state
vector, pending, load and merge only); for y-octo, a new wrapper crate with the same functions (the spike's `Octo`
in `engine.rs` is a prototype of it). Paths: yrs = `vendor/yrs/src/` (0.28.2 + local changes); y-octo =
`y-octo-0.5.0/src/` (crates.io 0.5.0, with `y-octo-core` 0.2.0). "run" = exercised by the checks above. In the
spike both engines read through a copy of the full state (`Yrs::reader`, `Octo::reader` in `engine.rs`), so a read
never types a root of the server document.

| Need | yrs | y-octo | Wrapper work |
| --- | --- | --- | --- |
| Apply update V1 | yes: `Update::decode_v1` + `TransactionMut::apply_update`, through `YDoc::apply` (doc.rs:110), run | yes: `Doc::apply_update_from_binary_v1_with_origin_and_limits` (doc/document/mod.rs:594) with `ReadLimits`, run. On an integration error the structs already applied stay committed (doc comment of `apply_update_from_binary_v1`, doc/document/mod.rs:538-542); K6 (decode errors) changed nothing | yrs: none. y-octo: new wrapper (size check, limits, catch and poison, error codes) |
| State vector | yes: `ReadTxn::state_vector`, through `YDoc::state_vector` (doc.rs:142), run | yes: `Doc::get_state_vector` (doc/document/mod.rs:1615) + `StateVector::encode_v1`, run | yrs: none. y-octo: new wrapper |
| Diff from a state vector, pending kept | yes: `encode_state_as_update_v1(&sv)`, through `YDoc::encode_diff` (doc.rs:131), run (K1, K9) | yes: `Doc::encode_state_as_update_v1` (doc/document/mod.rs:1533), run (K1, K9); K2 shows the full state keeps the pending update (same function, empty state vector) | yrs: none. y-octo: new wrapper |
| Full-state encode | yes, through `YDoc::encode_state`, run | yes: `Doc::encode_update_v1` (doc/document/mod.rs:1529), run | yrs: none. y-octo: new wrapper |
| Merge updates | yes: `merge_updates_v1` (alt.rs:15), through `ferrobase_yjs::merge_updates`, run (K5, fixtures) | yes: `merge_updates_v1_with_limits` (doc/utils.rs:50) then `Update::encode_v1`, run (K5, fixtures) | yrs: none. y-octo: new wrapper |
| Read Text / XmlFragment / Map (search text) | yes: `Doc::get_or_insert_text` / `_xml_fragment` / `_map` (doc.rs:230, :293, :251), `GetString`, `XmlFragment::children` (types/xml.rs:1064), `Xml::attributes` (types/xml.rs:1039), `Text::diff` (types/text.rs:420), `ToJson` (types/mod.rs:1054), run. `get_string` of an element does not match Yjs `toString()` (attribute order of a HashMap; see the fixture rows); the canonical tree matches | yes: `Doc::get_or_create_text` + `Text::to_string`, `get_or_create_xml_fragment` + `XMLFragment::iter`, `XMLElement::attributes` (doc/types/xml.rs:595, sorted), `XMLText::to_delta`, `Map` `Serialize` (doc/types/map.rs:229), `to_xml_string` (doc/types/xml.rs:484, Yjs `toString()` form), run. The read-only `ReadDoc` (doc/read/mod.rs:376) reads text, map and array of a full update but no XML | yrs: `ferrobase-yjs` gives no read and re-exports no yrs type; add read functions (a reader copy, as the spike does, or a read transaction). y-octo: the same read functions in the new wrapper |
| Observe changed root names (spec 11.2 step 3) | yes: `Doc::observe_after_transaction` (doc.rs:329, by the `define_doc_observer` macro, :73) gives the `TransactionMut`; `TransactionMut::changed_parent_types` (transaction.rs:628) lists the changed types; `Branch::id` (branch.rs:245) gives `BranchID::Root(name)` for a root. A nested type needs a walk to its root (not checked). Not run | yes: `Doc::subscribe` (doc/document/mod.rs:1172) gives a `CommitEvent` whose `changed: Vec<ChangedType>` holds `TypeIdentity::Root(name)` or an item id, with `ancestors` up to the root (doc/transaction/mod.rs:297-331); delivered after the document unlocks. Not run | yrs: `YDoc` owns its `yrs::Doc` and exposes no observer; add one (or return the changed roots from `apply`). y-octo: the same in the new wrapper |
| Set the client id | yes: `Options::client_id` (`ClientID::new`; a release build masks ids >= 2^53, task-1 report), run | yes: `DocOptions::from_identity(client_id, guid)` (doc/document/mod.rs:123), run | yrs: none (`SERVER_CLIENT_ID`). y-octo: new wrapper |
| GC on | yes: `skip_gc: false`, run (K1: the deleted content is gone) | yes: `DocOptions::auto_gc(true)` (doc/document/mod.rs:141; the default), `Doc::gc` (:1626), run (K1) | none |
| UTF-16 offsets | yes: `OffsetKind::Utf16`, run (UTF-16 row: insert, format and remove at offsets after `😀`) | yes: offsets are UTF-16 units (README "Editor integration"), run (UTF-16 row) | none (the server does not edit text) |
| Awareness | yes: `yrs::sync::Awareness` (`apply_update`, `state`), run (K10, JS bytes) | yes: `Awareness` (doc/awareness.rs:145 `apply_update_v1`, `get_states`, `encode_update`), run (K10, JS bytes). Remote states for the local id are never stored (doc/awareness.rs doc); the server has no local state | none in the document wrapper (awareness is not part of `YDoc`) |
| Snapshots | not needed: the spec stores a full encoded state, never a `yrs::Snapshot` (docs/specs/2026-12-17-sync-2d-design.md:410, ruling 22 at :982) | not needed; y-octo has `revert_update_v1` (doc/document/mod.rs:1775), not a Yjs snapshot | none |
| Update V2 | has V2 (`decode_v2`, `merge_updates_v2`); not needed (tinycld sends V1). The V1 decode accepts V2 bytes with no error (fixture row): it does not fail closed | V1 only ("Update V2 encoding and decoding" is in development, README); refuses V2 bytes, run | yrs: a V2 refusal, if wanted, is new wrapper code. y-octo: none |
| Bounds on decode (counts, depth, sizes) | depth only (local change 2 of vendor/yrs); counts reserve before reading (K11: 130-515 MiB from 4-41 bytes) | `ReadLimits` (doc/read/limits.rs: input bytes, structs, clients, entries, depth 128, content bytes) and an integration step budget; preallocation capped by `HASHMAP_SAFE_CAPACITY` (doc/codec/update.rs:452-597); also on the plain apply path | yrs: count bounds need a change in `vendor/yrs` (the decoder), not in the wrapper. y-octo: pass `ReadLimits` |
| Numbers in formats and embeds (JSON text) with the workspace's `serde_json/arbitrary_precision` | yes after local change 1 of vendor/yrs (K7) | no: `Any`'s `Deserialize` (doc/codec/any.rs:640 `visit_map`) keeps the private number map of `arbitrary_precision`; a float in a format or embed reads as `{"$serde_json::private::Number": "1.5"}` and is written back so (K7, text fixture, JS check). Without the feature serde_json calls `visit_f64` (doc/codec/any.rs:591) and the value is `Any::Float64`: from source, and from a scratch build without the feature (task-1b-report.md; not in the spike) | yrs: none. y-octo: a fix in y-octo's `Any` (as local change 1 of yrs), or a workspace without `arbitrary_precision` |
| Panic boundary | `YDoc` catches and poisons (`crates/ferrobase-yjs/src/doc.rs`) | y-octo marks a document poisoned after a panic inside `transact_mut` (doc/document/mod.rs:1109); the spike's `Octo` catches and poisons (engine.rs) | yrs: none. y-octo: new wrapper |
| Unsafe | 72 lines with `unsafe` in `vendor/yrs/src` (VENDORED.md) | `#![forbid(unsafe_code)]` in y-octo (lib.rs:1) and y-octo-core (lib.rs:2); 0 lines with `unsafe` | none |

## Update format of tinycld (read from source, no V2)

tinycld sends and stores Yjs Update V1 only:
- Client sync (core): `tinycld/core/lib/realtime/client.ts:123` `doc.on('update')` (the V1 event; the V2 event is
  `'updateV2'`), `:291` and `:363` `Y.applyUpdate`, `:271` `writeSyncStep1`, `:326`/`:359` `readSyncMessage`,
  `:376-378` `Y.encodeStateVectorFromUpdate`, `Y.encodeStateAsUpdate`, `Y.decodeUpdate`.
- y-protocols 1.0.7 sync: `node_modules/y-protocols/sync.js:50` `Y.encodeStateVector`, `:61` `Y.encodeStateAsUpdate`,
  `:84` `Y.applyUpdate` (V1).
- Editors: `text/tinycld/text/webview-editor/source/Editor.tsx:330` `doc.on('update')`, `:338`/`:476` `Y.applyUpdate`;
  `tinycld/core/lib/editor/rich/yjs-webview-host.ts:59` `doc.on('update')`, `:70` `Y.encodeStateAsUpdate`, `:92`
  `Y.applyUpdate`; `tinycld/core/lib/editor/rich/webview/source/Editor.tsx:407`/`:463` `Y.applyUpdate`, `:448`
  `doc.on('update')`.
- Go server: `tinycld/core/server/yjsdoc/runtime.go:200` `ycrdt.ApplyUpdate`, `:222` `ycrdt.EncodeStateAsUpdate`
  (skyterra/y-crdt `merge.go:514` `ApplyUpdate` and `:557` `EncodeStateAsUpdate`; even its `...V2` functions,
  `:506`/`:528`, take `UpdateDecoderV1`/`UpdateEncoderV1`); `tinycld/core/server/realtime/room.go:450`
  `ApplyUpdate`, `:490` `EncodeStateAsUpdate`.
- `rg` for `UpdateV2|updateV2|StateAsUpdateV2|mergeUpdatesV2|EncoderV2|DecoderV2` over tinycld (no node_modules,
  dist, server builds, test releases, embedded assets, docs) finds only the bundled yjs library inside the two
  generated `webview-editor/build/editorHtml.ts` / `webview/build/editorHtml.ts` bundles.
