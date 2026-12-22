//! The static sections of the result file: the API fit of each engine against the plan's server needs, and the
//! update format that tinycld uses. Written from source reading (file:line); the rows marked "run" are exercised by
//! the checks above them in the result file.

pub const API_FIT: &str = r#"## API fit: the plan's server needs against each engine's public API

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
"#;

pub const FORMAT: &str = r#"## Update format of tinycld (read from source, no V2)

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
"#;
