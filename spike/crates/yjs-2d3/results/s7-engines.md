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
| Cross: yrs and octo peers converge; two servers in other orders agree; each full state loads in the other | pass | pass | - | - |

## K8: nested arrays in one map value, in a child process (2 MiB stack)

Want: 32 and 128 levels apply and read back at the same depth; 129 and 100,000 are `invalid_update`. No signal.

| Case | Engine | Child exit | Result | Depth read | Decode µs | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| depth:100000 | yrs | exit 0 | invalid_update | - | 24 | pass |
| depth:100000 | octo | exit 0 | invalid_update | - | 68 | pass |
| depth:32 | yrs | exit 0 | ok | 32 | 40 | pass |
| depth:32 | octo | exit 0 | ok | 32 | 47 | pass |
| depth:128 | yrs | exit 0 | ok | 128 | 51 | pass |
| depth:128 | octo | exit 0 | ok | 128 | 53 | pass |
| depth:129 | yrs | exit 0 | invalid_update | - | 24 | pass |
| depth:129 | octo | exit 0 | invalid_update | - | 34 | pass |

## K11: a small update with a huge count, in a child process

Want: `invalid_update` (twin: ok) and a peak below 64 MiB. `octo` applies with `ReadLimits` (the server's choice); `octo-plain` with the plain `apply_update_from_binary_v1`. Peak: the child's own `getrusage(RUSAGE_SELF).ru_maxrss` before and after the decode. "Children max" is the parent's `RUSAGE_CHILDREN` after the wait (a running maximum over all children so far).

| Case | Engine | Bytes | Child exit | Result | Decode µs | Peak before KiB | Peak KiB | Children max KiB | Parent ms | Verdict |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| any_map_2_26 | yrs | 17 | exit 0 | invalid_update | 12117 | 2192 | 133488 | 133488 | 17 | FAIL: peak 133488 KiB >= 64 MiB |
| any_map_2_26 | octo | 17 | exit 0 | invalid_update | 23 | 2192 | 2464 | 133488 | 4 | pass |
| any_map_2_26 | octo-plain | 17 | exit 0 | invalid_update | 43 | 2192 | 2496 | 133488 | 5 | pass |
| any_array_2_31 | yrs | 18 | exit 0 | invalid_update | 144 | 2208 | 2496 | 133488 | 6 | pass |
| any_array_2_31 | octo | 18 | exit 0 | invalid_update | 23 | 2208 | 2464 | 133488 | 9 | pass |
| any_array_2_31 | octo-plain | 18 | exit 0 | invalid_update | 23 | 2208 | 2496 | 133488 | 6 | pass |
| any_nested_maps_4x2_26 | yrs | 41 | exit 0 | invalid_update | 56521 | 2208 | 526864 | 526864 | 77 | FAIL: peak 526864 KiB >= 64 MiB |
| any_nested_maps_4x2_26 | octo | 41 | exit 0 | invalid_update | 57 | 2208 | 2464 | 526864 | 9 | pass |
| any_nested_maps_4x2_26 | octo-plain | 41 | exit 0 | invalid_update | 24 | 2208 | 2496 | 526864 | 4 | pass |
| content_any_2_31 | yrs | 16 | exit 0 | invalid_update | 137 | 2192 | 2480 | 526864 | 5 | pass |
| content_any_2_31 | octo | 16 | exit 0 | invalid_update | 24 | 2192 | 2464 | 526864 | 3 | pass |
| content_any_2_31 | octo-plain | 16 | exit 0 | invalid_update | 24 | 2192 | 2496 | 526864 | 5 | pass |
| content_json_2_30 | yrs | 16 | exit 0 | invalid_update | 127 | 2192 | 2480 | 526864 | 3 | pass |
| content_json_2_30 | octo | 16 | exit 0 | invalid_update | 21 | 2192 | 2464 | 526864 | 3 | pass |
| content_json_2_30 | octo-plain | 16 | exit 0 | invalid_update | 23 | 2192 | 2496 | 526864 | 5 | pass |
| update_clients_2_26 | yrs | 4 | exit 0 | invalid_update | 9360 | 2192 | 133440 | 526864 | 13 | FAIL: peak 133440 KiB >= 64 MiB |
| update_clients_2_26 | octo | 4 | exit 0 | invalid_update | 17 | 2176 | 2432 | 526864 | 4 | pass |
| update_clients_2_26 | octo-plain | 4 | exit 0 | invalid_update | 21 | 2192 | 2480 | 526864 | 5 | pass |
| update_blocks_2_31 | yrs | 8 | exit 0 | invalid_update | 136 | 2192 | 2448 | 526864 | 6 | pass |
| update_blocks_2_31 | octo | 8 | exit 0 | invalid_update | 18 | 2192 | 2448 | 526864 | 2 | pass |
| update_blocks_2_31 | octo-plain | 8 | exit 0 | invalid_update | 25 | 2192 | 2480 | 526864 | 7 | pass |
| twin_map_3 | yrs | 23 | exit 0 | ok | 40 | 2208 | 2624 | 526864 | 5 | pass |
| twin_map_3 | octo | 23 | exit 0 | ok | 42 | 2208 | 2672 | 526864 | 3 | pass |
| twin_map_3 | octo-plain | 23 | exit 0 | ok | 73 | 2208 | 2672 | 526864 | 2 | pass |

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

17 rows are not `pass`. The rows "XML string equals Yjs toString() (info)" are for information (search reads the canonical tree, not the string).

## API fit: the plan's server needs against each engine's public API

yrs = vendored `vendor/yrs` 0.28.2 behind `ferrobase_yjs::YDoc` (`crates/ferrobase-yjs/src/doc.rs`); y-octo = crates.io
0.5.0 (`y-octo/src/...`, with `y-octo-core` 0.2.0). "run" = exercised by the checks above.

| Need | yrs | y-octo |
| --- | --- | --- |
| Apply update V1 | yes: `YDoc::apply` (doc.rs:110), run | yes: `Doc::apply_update_from_binary_v1_with_origin_and_limits` (document/mod.rs:594) with `ReadLimits`, run. On an integration error the structs already applied stay committed (doc comment of `apply_update_from_binary_v1`, document/mod.rs:538-542); K6 (decode errors) changed nothing |
| State vector | yes: `YDoc::state_vector` (doc.rs:142), run | yes: `Doc::get_state_vector` (document/mod.rs:1615) + `StateVector::encode_v1`, run |
| Diff from a state vector, pending kept | yes: `YDoc::encode_diff` = `encode_state_as_update_v1(&sv)` (doc.rs:131), run (K1, K9) | yes: `Doc::encode_state_as_update_v1` (document/mod.rs:1533), run (K1, K9); K2 shows the full state keeps the pending update (same function, empty state vector) |
| Full-state encode | yes: `YDoc::encode_state`, run | yes: `Doc::encode_update_v1` (document/mod.rs:1529), run |
| Merge updates | yes: `ferrobase_yjs::merge_updates` (`yrs::merge_updates_v1`, alt.rs:15), run (K5, fixtures) | yes: `merge_updates_v1_with_limits` (doc/utils.rs:50) then `Update::encode_v1`, run (K5, fixtures) |
| Read Text / XmlFragment / Map (search text) | partial: yrs has `GetString`, `XmlFragment::children` (types/xml.rs:1064), `Xml::attributes` (xml.rs:1039), `Text::diff` (types/text.rs:420), `ToJson` (types/mod.rs:1054); `ferrobase_yjs` gives no read and re-exports no yrs type, so the spike loads the full state into a reader `yrs::Doc` (engine.rs, `Yrs::reader`), run. `get_string` of an element does not match Yjs `toString()` (attribute order of a HashMap; see the fixture rows) | yes: `Doc::get_or_create_text` + `Text::to_string`, `get_or_create_xml_fragment` + `XMLFragment::iter`, `XMLElement::attributes` (types/xml.rs:595, sorted), `XMLText::to_delta`, `Map` `Serialize` (types/map.rs:229), `to_xml_string` (xml.rs:484, Yjs `toString()` form), run. `get_or_create_*` types a root on the live document; the read-only `ReadDoc` (read/mod.rs:376) reads text/map/array of a full update but no XML |
| Observe changed root names (spec 11.2 step 3) | partial: `TransactionMut::changed_parent_types` (transaction.rs:628) inside the apply transaction; `YDoc::apply` closes its transaction, so `ferrobase-yjs` needs a change (not run) | yes: `Doc::subscribe` (document/mod.rs:1172) gives a `CommitEvent` whose `changed: Vec<ChangedType>` holds `TypeIdentity::Root(name)` or an item id, with `ancestors` up to the root (transaction/mod.rs:297-331); delivered after the document unlocks (not run) |
| Set the client id | yes: `Options::client_id` (`ClientID::new`; a release build masks ids >= 2^53, task-1 report), run | yes: `DocOptions::from_identity(client_id, guid)` (document/mod.rs:123), run |
| GC on | yes: `skip_gc: false`, run (K1: the deleted content is gone) | yes: `DocOptions::auto_gc(true)` (document/mod.rs:141; the default), `Doc::gc` (:1626), run (K1) |
| UTF-16 offsets | yes: `OffsetKind::Utf16`, run (cross check with `✓😀`) | yes: offsets are UTF-16 units (README "Editor integration"), run (cross check with `✓😀`) |
| Awareness | yes: `yrs::sync::Awareness` (`apply_update`, `state`), run (K10, JS bytes) | yes: `Awareness` (awareness.rs:145 `apply_update_v1`, `get_states`, `encode_update`), run (K10, JS bytes). Remote states for the local id are never stored (awareness.rs doc); the server has no local state |
| Snapshots | not needed: the spec stores a full encoded state, never a `yrs::Snapshot` (docs/specs/2026-12-17-sync-2d-design.md:410, ruling 22 at :982) | not needed; y-octo has `revert_update_v1` (document/mod.rs:1775), not a Yjs snapshot |
| Update V2 | has V2 (`decode_v2`, `merge_updates_v2`); not needed (tinycld sends V1). The V1 decode accepts V2 bytes with no error (fixture row): it does not fail closed | V1 only ("Update V2 encoding and decoding" is in development, README); refuses V2 bytes, run |
| Bounds on decode (counts, depth, sizes) | depth only (local change 2 of vendor/yrs); counts reserve before reading (K11: 130-515 MiB from 4-41 bytes) | `ReadLimits` (read/limits.rs: input bytes, structs, clients, entries, depth 128, content bytes) and an integration step budget; preallocation capped by `HASHMAP_SAFE_CAPACITY` (codec/update.rs:452-597); also on the plain apply path |
| Numbers in formats and embeds (JSON text) with the workspace's `serde_json/arbitrary_precision` | yes after local change 1 of vendor/yrs (K7) | no: `Any`'s `Deserialize` (codec/any.rs, `visit_map`) keeps the private number map; a float in a format or embed reads as `{"$serde_json::private::Number": "1.5"}` and is written back so (K7, text fixture, JS check). Without `arbitrary_precision` it reads `1.5` (scratch run, task-1b-report.md) |
| Panic boundary | `YDoc` catches and poisons (doc.rs) | the spike's `Octo` catches and poisons (engine.rs); y-octo marks a document poisoned after a panic inside `transact_mut` (document/mod.rs:1109) |
| Unsafe | 72 lines with `unsafe` in `vendor/yrs/src` (VENDORED.md) | `#![forbid(unsafe_code)]` in y-octo (lib.rs:1) and y-octo-core (lib.rs:2); 0 lines with `unsafe` |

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
