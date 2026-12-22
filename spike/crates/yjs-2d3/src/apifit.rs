//! The static sections of the result file: the API fit of each engine against the plan's server needs, and the
//! update format that tinycld uses. Written from source reading (file:line); the rows marked "run" are exercised by
//! the checks above them in the result file.

pub const API_FIT: &str = r#"## API fit: the plan's server needs against each engine's public API

Each engine is graded by its own public API. The column "Wrapper work" lists what a server crate must add on top:
for yrs, a change to `ferrobase-yjs` (`crates/ferrobase-yjs/src/doc.rs`, which today gives apply, encode, state
vector, pending, load and merge only); for y-octo, a new wrapper crate with the same functions (the spike's `Octo`
in `engine.rs` is a prototype of it). Paths: yrs = `vendor/yrs/src/` (0.28.2 + local changes); y-octo =
`y-octo-0.5.0/src/` (crates.io 0.5.0, with `y-octo-core` 0.2.0; the spike builds the copies of `spike/vendor/` with
the spike patches (a) and (b), `spike/vendor/README.md`). "run" = exercised by the checks above. In the
spike both engines read through a copy of the full state (`Yrs::reader`, `Octo::reader` in `engine.rs`), so a read
never types a root of the server document.

| Need | yrs | y-octo | Wrapper work |
| --- | --- | --- | --- |
| Apply update V1 | yes: `Update::decode_v1` + `TransactionMut::apply_update`, through `YDoc::apply` (doc.rs:110), run | yes: `Doc::apply_update_from_binary_v1_with_origin_and_limits` (doc/document/mod.rs:594) with `ReadLimits`, run. On an integration error the structs already applied stay committed (doc comment of `apply_update_from_binary_v1`, doc/document/mod.rs:538-542); K6 (decode errors) changed nothing. The spike's `Octo::apply` poisons the document when the update decodes but the apply fails (the split-origins row), so a partial apply is never read; no cost on success. yrs: `TransactionMut::apply_update` also keeps a part of an update that it refuses (the value-parent row, which JavaScript and y-octo apply in full); `YDoc` poisons only on a panic | yrs: `YDoc::apply` needs the same poison on an error after the decode. y-octo: new wrapper (size check, limits, catch and poison, poison after an integration error, error codes) |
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
| Bounds on decode (counts, depth, sizes) | depth (local change 2 of vendor/yrs) and a count reservation capped by the remaining input (local change 4; K11 green, at most 44 MiB at the 262,144-byte update limit; it grows with the input size and the depth) | `ReadLimits` (doc/read/limits.rs: input bytes, structs, clients, entries, depth 128, content bytes) and an integration step budget; preallocation capped by `HASHMAP_SAFE_CAPACITY` (doc/codec/update.rs:452-597); also on the plain apply path | yrs: done in `vendor/yrs` (change 4); the caller keeps its size limit on each input. y-octo: pass `ReadLimits` |
| Numbers in formats and embeds (JSON text) with the workspace's `serde_json/arbitrary_precision` | yes after local change 1 of vendor/yrs (K7) | yes after spike patch (b) (`visit_map` of `Any`'s `Deserialize`, doc/codec/any.rs); unpatched 0.5.0 keeps the private number map and writes it back (K7, text fixture, JS check: red before the patch). Unpatched, without the feature, `visit_i64` gives `Any::BigInt64` (tag 122, a JavaScript BigInt) for a negative integer (from source, not run) | yrs: none. y-octo: patch (b) in the vendored copy |
| `Any` integers above 32 bits (lib0 tag 125, 53 bits) | yes (i64) | yes after spike patch (a) (y-octo-core `decode_any_scalar`, y-octo `Any::read`): `Any::Float64`, written back as tag 123; unpatched 0.5.0 refuses them (`varint_too_large`, S5 row 3) | y-octo: patch (a) in the vendored copies |
| A large `Any` float32 (tag 124) read through serde | yes (yrs reads a float32 into an f64) | no: `Serialize` of `Any::Float32` (doc/codec/any.rs, `serialize_f32`) writes the shortest float32 text, so 2^40 reads back as 1099511600000 (float32 row). The encoded bytes keep the value | y-octo: a third change (serialize a float32 as an f64), or no serde read of values |
| Panic boundary | `YDoc` catches and poisons (`crates/ferrobase-yjs/src/doc.rs`) | y-octo marks a document poisoned after a panic inside `transact_mut` (doc/document/mod.rs:1109); the spike's `Octo` catches and poisons (engine.rs) | yrs: none. y-octo: new wrapper |
| Unsafe | 72 lines with `unsafe` in `vendor/yrs/src` (VENDORED.md) | `#![forbid(unsafe_code)]` in y-octo (lib.rs:1) and y-octo-core (lib.rs:2); 0 lines with `unsafe` | none |

## Open items for the owner (Task 4b review)

1. y-octo patch (a) writes an integer above 32 bits back as a float64 (tag 123). JavaScript reads the same number,
   but the bytes differ from Yjs (a float32 when it is exact, else a float64) and from the Go server (a varInt). A
   byte check (a fingerprint) of a re-encoded wide integer would differ.
2. y-octo `Serialize` of `Any::Float32` rounds a large float32 in a serde read: 2^40 from a JavaScript client reads
   back as 1099511600000 (the float32 row). If y-octo is chosen, a third y-octo change is needed; it is not approved.
3. yrs change 4 does not bound the decode memory of the 64 MiB transfer and the 128 MiB state inputs (section "K11 at
   the transfer and state sizes"): 8 nested maps with false counts grow it by 9 times the input; honest dense content
   by 24 times (`content_any_nulls`) or 48 times (`any_array_nulls`) the input. yrs has no count limit. y-octo refuses
   each of these inputs before it allocates (`ReadLimits`), but its default limits permit about 722 MiB for 2 million
   structs and 308 MiB for 10 million entries in an input of 10 to 14 MB. A production `ReadLimits` with smaller
   counts is necessary (candidate `octo-prod`).
8. yrs grows its memory with the square of the number of items in one chain of one client (counted rows:
   `struct_chain` 10,000 items, 59,878 bytes: about 1.2 GiB; 20,000 items: about 4.7 GiB; `text_chain` 39,800 items,
   262,094 bytes, under the update limit: 1,024 MiB). From the code: at the commit, `ClientBlockList::squash_left`
   (vendor/yrs/src/block_store.rs:222) merges the chain from right to left; each step appends a clone of the merged
   content on its right (`ItemContent::try_squash`, block.rs:2124-2139), and the merged blocks are dropped only after
   the loop. The input of this case is under the 256 KiB update limit, so the limit does not stop it. y-octo grows
   linearly (about 370 bytes for each struct). If yrs is chosen, a vendored change to the squash is necessary.
4. yrs refuses a Yjs-valid update (an item whose parent is a value; JavaScript Yjs 13.6.33 and y-octo apply it) and
   keeps a part of it (the value-parent row). If yrs is chosen, `YDoc::apply` needs a poison on any error after the
   decode.
5. The S4 writer connection has a WAL hook that replaces SQLite's auto-checkpoint with a timed copy of the same work
   (a PASSIVE checkpoint at `wal_autocheckpoint` frames). `ferrobase-data` has no WAL hook of its own.
6. The spike's `Octo` re-checks a failed apply with the public decoder; y-octo's apply uses the same decoder with
   another sink (`decode_batch_v1_with_limits`, not public). A production wrapper must close that gap (a public batch
   decode, or a poison on every error after the size check).
7. Four sites of yrs change 4 (2: the blocks of a client; 4: an `Any` array; 5: the JSON content; 6: the `Any`
   content) are `Vec` reservations. K11 measures resident memory, which does not count an unwritten reservation, so
   with one of these caps removed K11 stays green. These four sites rest on code reading only: an open proof gap. A
   test needs a counting global allocator, which is `unsafe` code; no `unsafe` is allowed without the owner's approval.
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
