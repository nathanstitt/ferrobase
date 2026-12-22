//! Spike S7: the tests of record 9.1 again, in Rust, on the vendored y-octo (docs/specs/2026-12-17-sync-2d-design.md,
//! section 20), with fixed client ids. Also the limits of `YDoc`: a bad update, a deep value, a size.
use std::process::Command;

use ferrobase_yjs::{DocError, MAX_STATE_BYTES, PRODUCTION_READ_LIMITS, ReadLimits, SERVER_CLIENT_ID, YDoc, decode_update, merge_updates};
use y_octo::{
    Any, Awareness, AwarenessState, AwarenessStates, Doc, DocOptions, JwstCodecResult, Origin, StateVector, TextAttributes, TextDeltaOp,
    TextInsert, TextWrite, Value,
};

/// A peer with a fixed client id and GC on, as the server and the JavaScript clients.
pub(crate) fn peer(id: u64) -> Doc {
    DocOptions::from_identity(id, format!("peer-{id}")).auto_gc(true).build()
}

/// Makes one edit of the text root `t` of `doc` in one transaction, and gives the update of that transaction (the
/// diff from the state vector before it).
pub(crate) fn edit(doc: &Doc, change: impl FnOnce(&mut TextWrite<'_, '_>) -> JwstCodecResult) -> Vec<u8> {
    let before = doc.get_state_vector();
    let text = doc.get_or_create_text("t").unwrap_or_else(|e| panic!("text root: {e}"));
    doc.transact_mut(None::<Origin>, |txn| {
        let mut write = txn.text(&text)?;
        change(&mut write)
    })
    .unwrap_or_else(|e| panic!("edit: {e}"));
    doc.encode_state_as_update_v1(&before).unwrap_or_else(|e| panic!("encode: {e}"))
}

/// Applies an update to a peer, with the production limits.
pub(crate) fn apply(doc: &Doc, update: &[u8]) {
    doc.apply_update_from_binary_v1_with_origin_and_limits(update, None::<Origin>, &PRODUCTION_READ_LIMITS)
        .unwrap_or_else(|e| panic!("apply: {e}"));
}

pub(crate) fn text_of(doc: &Doc) -> String {
    doc.get_or_create_text("t").unwrap_or_else(|e| panic!("text root: {e}")).to_string()
}

fn state_vector_of(doc: &Doc) -> Vec<u8> {
    doc.get_state_vector().encode_v1().unwrap_or_else(|e| panic!("{e}"))
}

pub(crate) fn ok<T>(result: Result<T, DocError>) -> T {
    result.unwrap_or_else(|e| panic!("{e}"))
}

/// The text of the root `t` of a full state, read by a new peer.
pub(crate) fn text_of_state(state: &[u8]) -> String {
    let reader = peer(99);
    apply(&reader, state);
    text_of(&reader)
}

pub(crate) fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn vector(bytes: &[u8]) -> StateVector {
    StateVector::decode_v1(bytes).unwrap_or_else(|e| panic!("{e}"))
}

/// K1: a client that edited offline comes back after a delete, GC, and a load of the full state. Its diff against
/// the server's state vector applies, and both peers have the same text.
#[test]
fn reconnect_after_gc_and_full_state() {
    let a = peer(1);
    let base = edit(&a, |t| t.insert(0, "ABC"));
    let server = YDoc::new();
    ok(server.apply(&base));

    // `a` goes offline and inserts `!` after `B`. The server does not get it yet.
    edit(&a, |t| t.insert(2, "!"));

    // Another client deletes `B` through the server.
    let c = peer(3);
    apply(&c, &ok(server.encode_state()));
    let delete = edit(&c, |t| t.remove(1, 1));
    ok(server.apply(&delete));

    // A compaction: the full state, with GC on, then a load of it.
    let state = ok(server.encode_state());
    assert!(!contains(&state, &[1, b'B']), "GC must remove the content of the deleted `B`");
    let server = ok(YDoc::load(Some(&state), &[]));
    let d = edit(&c, |t| {
        let end = t.len();
        t.insert(end, "D")
    });
    ok(server.apply(&d));

    // `a` reconnects: it sends its diff against the server's state vector, and gets the server's diff.
    let server_vector = vector(&ok(server.state_vector()));
    let from_a = a.encode_state_as_update_v1(&server_vector).unwrap_or_else(|e| panic!("{e}"));
    ok(server.apply(&from_a));
    apply(&a, &ok(server.encode_diff(&state_vector_of(&a))));

    assert_eq!(text_of(&a), "A!CD");
    assert_eq!(text_of_state(&ok(server.encode_state())), "A!CD");
    assert!(!ok(server.has_pending()));
}

/// K2: an update whose dependency is missing stays pending through `encode_state` and `load`, and applies when the
/// dependency comes.
#[test]
fn full_state_keeps_pending_updates() {
    let a = peer(1);
    let first = edit(&a, |t| t.insert(0, "X"));
    let second = edit(&a, |t| t.insert(1, "Y"));

    let server = YDoc::new();
    ok(server.apply(&second));
    assert!(ok(server.has_pending()), "an update with a missing dependency must be pending");
    assert_eq!(text_of_state(&ok(server.encode_state())), "");

    let server = ok(YDoc::load(Some(&ok(server.encode_state())), &[]));
    assert!(ok(server.has_pending()), "the full state must keep the pending update");

    ok(server.apply(&first));
    assert!(!ok(server.has_pending()));
    assert_eq!(text_of_state(&ok(server.encode_state())), "XY");
}

/// K3: an update that comes two times changes nothing the second time.
#[test]
fn duplicate_delivery_is_harmless() {
    let a = peer(1);
    let update = edit(&a, |t| t.insert(0, "hello"));
    let server = YDoc::new();
    ok(server.apply(&update));
    let once = ok(server.encode_state());
    ok(server.apply(&update));
    assert_eq!(ok(server.encode_state()), once);
    assert_eq!(text_of_state(&once), "hello");
}

/// K4 (the negative case of the record): a new document seeded again with the base text, and then the old client's
/// full history, holds the base two times. This is why a document keeps its identity and the server its fixed
/// client id.
#[test]
fn a_reseed_duplicates_the_base() {
    let a = peer(1);
    let history = edit(&a, |t| t.insert(0, "ABC"));

    let reseeded = peer(SERVER_CLIENT_ID);
    edit(&reseeded, |t| t.insert(0, "ABC"));
    apply(&reseeded, &history);
    let text = text_of(&reseeded);
    assert_eq!(text.len(), 6, "{text}");
    assert_eq!(text.matches("ABC").count(), 2, "{text}");

    // The twin: the same document (its own history) does not duplicate.
    let kept = ok(YDoc::load(Some(&history), &[]));
    ok(kept.apply(&history));
    assert_eq!(text_of_state(&ok(kept.encode_state())), "ABC");
}

/// K5: the merge of the updates of a batch gives the document that the updates give one by one.
#[test]
fn merge_of_a_batch_equals_its_parts() {
    let a = peer(1);
    let b = peer(2);
    let one = edit(&a, |t| t.insert(0, "ab"));
    apply(&b, &one);
    let two = edit(&b, |t| t.insert(2, "cd"));
    let three = edit(&a, |t| t.remove(0, 1));

    let by_parts = YDoc::new();
    for update in [&one, &two, &three] {
        ok(by_parts.apply(update));
    }
    let merged = ok(merge_updates(&[&one, &two, &three]));
    let by_merge = YDoc::new();
    ok(by_merge.apply(&merged));

    assert_eq!(text_of_state(&ok(by_merge.encode_state())), "bcd");
    assert_eq!(text_of_state(&ok(by_parts.encode_state())), "bcd");
    let parts_vector = vector(&ok(by_parts.state_vector()));
    assert_eq!(vector(&ok(by_merge.state_vector())), parts_vector);
    ok(decode_update(&merged));
    let merged_vector = y_octo::encode_state_vector_from_update_v1(&merged).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(vector(&merged_vector), parts_vector);
}

/// K6: bytes that are not an update or a state vector are `InvalidUpdate`, never a success; the twins pass. A refused
/// apply poisons its document (ruling 27); a refused state vector does not (it changes nothing).
#[test]
fn a_bad_update_is_invalid_update() {
    let a = peer(1);
    let good = edit(&a, |t| t.insert(0, "hello"));
    let truncated = &good[..good.len() - 3];
    let overlong = [0xff_u8; 12];

    for bad in [truncated, &overlong[..]] {
        let server = YDoc::new();
        assert!(matches!(server.apply(bad), Err(DocError::InvalidUpdate)), "{bad:?}");
        assert!(matches!(server.has_pending(), Err(DocError::Poisoned)), "{bad:?}");
        assert!(matches!(decode_update(bad), Err(DocError::InvalidUpdate)), "{bad:?}");
        assert!(matches!(merge_updates(&[&good, bad]), Err(DocError::InvalidUpdate)), "{bad:?}");
        assert!(matches!(YDoc::load(Some(bad), &[]), Err(DocError::InvalidUpdate)), "{bad:?}");
        assert!(matches!(YDoc::load(None, &[bad.to_vec()]), Err(DocError::InvalidUpdate)), "{bad:?}");
    }
    let server = YDoc::new();
    assert!(matches!(server.encode_diff(&overlong), Err(DocError::InvalidUpdate)));

    // The twins: the good bytes pass, and a refused state vector did not change or poison the document.
    assert_eq!(text_of_state(&ok(server.encode_state())), "");
    ok(server.apply(&good));
    ok(decode_update(&good));
    ok(merge_updates(&[&good]));
    ok(server.encode_diff(&state_vector_of(&a)));
    assert_eq!(text_of_state(&ok(server.encode_state())), "hello");
}

/// An update over `max_input_bytes` is `TooLarge` before any decode, and does not poison the document; the twin at
/// the limit applies.
#[test]
fn an_update_over_the_input_limit_is_too_large() {
    let a = peer(1);
    let good = edit(&a, |t| t.insert(0, "hello"));
    let limits = ReadLimits { max_input_bytes: good.len(), ..PRODUCTION_READ_LIMITS };
    let server = YDoc::new_with_limits(limits.clone());
    let mut over = good.clone();
    over.push(0);
    assert!(matches!(server.apply(&over), Err(DocError::TooLarge)));
    assert!(matches!(YDoc::load_with_limits(limits, None, &[over]), Err(DocError::TooLarge)));
    ok(server.apply(&good));
    assert_eq!(text_of_state(&ok(server.encode_state())), "hello");
}

/// An update of JavaScript Yjs 13.6.33 (client id 7): the text root `t` with `ab` formatted
/// `{ fontSize: 12, ratio: 1.5 }`, and the embed `{ width: 3 }` after it.
/// `text.insert(0, 'ab', { fontSize: 12, ratio: 1.5 }); text.insertEmbed(2, { width: 3 })`.
const K7_UPDATE: &[u8] = &[
    1, 6, 7, 0, 6, 1, 1, 116, 8, 102, 111, 110, 116, 83, 105, 122, 101, 2, 49, 50, 134, 7, 0, 5, 114, 97, 116, 105, 111, 3, 49, 46, 53,
    132, 7, 1, 2, 97, 98, 134, 7, 3, 8, 102, 111, 110, 116, 83, 105, 122, 101, 4, 110, 117, 108, 108, 134, 7, 4, 5, 114, 97, 116, 105, 111,
    4, 110, 117, 108, 108, 133, 7, 5, 11, 123, 34, 119, 105, 100, 116, 104, 34, 58, 51, 125, 0,
];

/// K7: the workspace turns on `serde_json/arbitrary_precision`. A number in a format value and in an embed (JSON
/// text in the update) must stay a number of y-octo (an `Integer` or a `Float64`, never a map) through a load, an
/// encode and a decode (patch (b) of vendor/y-octo).
#[test]
fn a_number_in_a_format_and_in_an_embed_stays_a_number() {
    let server = YDoc::new();
    ok(server.apply(K7_UPDATE));
    let state = ok(server.encode_state());
    assert!(!contains(&state, b"$serde_json"), "the encoded state holds the private number token of serde_json");

    let reader = peer(99);
    apply(&reader, &state);
    let delta = reader.get_or_create_text("t").unwrap_or_else(|e| panic!("{e}")).to_delta();
    assert_eq!(delta.len(), 2, "{delta:?}");
    let TextDeltaOp::Insert { insert: TextInsert::Text(text), format: Some(format) } = &delta[0] else {
        panic!("not formatted text: {delta:?}")
    };
    assert_eq!(text, "ab");
    assert_eq!(format.get("fontSize"), Some(&Any::Integer(12)), "{format:?}");
    assert_eq!(format.get("ratio"), Some(&Any::Float64(1.5.into())), "{format:?}");

    let TextDeltaOp::Insert { insert: TextInsert::Embed(values), format: None } = &delta[1] else { panic!("not an embed: {delta:?}") };
    let [Any::Object(embed)] = &values[..] else { panic!("not an embed map: {values:?}") };
    assert_eq!(embed.get("width"), Some(&Any::Integer(3)), "{embed:?}");
}

/// Writes `value` as an unsigned variable-length integer of lib0.
pub(crate) fn var_uint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let low = u8::try_from(value & 0x7f).unwrap_or_else(|e| panic!("{e}"));
        value >>= 7;
        if value == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

/// The number of bytes of `value` as an unsigned variable-length integer of lib0.
pub(crate) fn var_uint_len(value: u64) -> usize {
    let mut out = Vec::new();
    var_uint(value, &mut out);
    out.len()
}

/// Writes `value` as a signed variable-length integer of lib0 (`writeVarInt`): the first byte holds a continue bit, the
/// sign bit and 6 bits of the magnitude; each next byte a continue bit and 7 bits.
pub(crate) fn var_int(value: i64, out: &mut Vec<u8>) {
    let mut magnitude = value.unsigned_abs();
    let mut first = u8::try_from(magnitude & 0x3f).unwrap_or_else(|e| panic!("{e}"));
    magnitude >>= 6;
    if value < 0 {
        first |= 0x40;
    }
    if magnitude == 0 {
        out.push(first);
        return;
    }
    out.push(first | 0x80);
    var_uint(magnitude, out);
}

/// Writes a string of lib0: its length in bytes, then its bytes.
pub(crate) fn var_string(text: &str, out: &mut Vec<u8>) {
    var_uint(u64::try_from(text.len()).unwrap_or_else(|e| panic!("{e}")), out);
    out.extend_from_slice(text.as_bytes());
}

/// Writes the start of the update of [`item_update`] (all bytes before the content) to `out`.
pub(crate) fn item_update_head(client: u64, content_ref: u8, count: u64, out: &mut Vec<u8>) {
    var_uint(1, out); // one client
    var_uint(1, out); // one block
    var_uint(client, out);
    var_uint(0, out); // clock
    out.push(content_ref | 0x20); // no origin, a parent key
    var_uint(1, out); // the parent is a root, by name
    var_string("m", out);
    var_string("k", out);
    var_uint(count, out);
}

/// A lib0 v1 update, written byte by byte with no type of the engine: one client `client` with one item at clock 0 in
/// the map root `m`, key `k`. Its content has the reference number `content_ref` (8: a list of `Any`, 2: a list of
/// JSON strings, 4: a string), the count `count`, and the bytes `content`. The delete set is empty.
pub(crate) fn item_update(client: u64, content_ref: u8, count: u64, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    item_update_head(client, content_ref, count, &mut out);
    out.extend_from_slice(content);
    var_uint(0, &mut out); // the delete set: no client
    out
}

/// An `Any` value of `depth` nested arrays, each with one element, around a `null`.
fn nested_arrays(depth: usize) -> Vec<u8> {
    let mut value = Vec::with_capacity(depth * 2 + 1);
    for _ in 0..depth {
        value.extend_from_slice(&[117, 1]);
    }
    value.push(126);
    value
}

/// The value at `m.k` of a full state, read by a new peer.
pub(crate) fn value_of(state: &[u8]) -> Any {
    let reader = peer(99);
    apply(&reader, state);
    let map = reader.get_or_create_map("m").unwrap_or_else(|e| panic!("{e}"));
    match map.get("k") {
        Some(Value::Any(any)) => any,
        other => panic!("not a value: {other:?}"),
    }
}

/// The depth of the nested arrays at `m.k` of a full state.
fn depth_of(state: &[u8]) -> usize {
    let mut value = value_of(state);
    let mut depth = 0;
    while let Any::Array(items) = value {
        depth += 1;
        value = items.first().cloned().unwrap_or_else(|| panic!("an empty array at depth {depth}"));
    }
    assert_eq!(value, Any::Null);
    depth
}

/// The variable that makes this test binary, started again by a test, run the body of that test in the child. Only
/// the command of the child sets it; no test sets it in its own process.
const CHILD: &str = "FERROBASE_YJS_RECORD_CHILD";

/// Runs the test `name` of this file again in a child process, with `CHILD` set, and asserts that the child ran it
/// and passed. A body that overflows its stack aborts the child, not this run: the test then fails. The output must
/// show one passed test, because an exact filter that matches nothing also exits with success.
fn in_child(name: &str) {
    let binary = std::env::current_exe().unwrap_or_else(|e| panic!("current_exe: {e}"));
    let output = Command::new(binary)
        .args(["--exact", &format!("record_tests::{name}"), "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap_or_else(|e| panic!("the child process: {e}"));
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "the child run of {name} did not pass ({}):\n{text}", output.status);
    assert!(text.contains("test result: ok. 1 passed"), "the child run of {name} did not run the test:\n{text}");
}

/// K8: a value one level over `max_any_depth` (129), and 100,000 nested arrays, in one map value. A recursive decode
/// with no depth limit overflows the stack, and that aborts the process (catch_unwind does not catch it), so the
/// decode runs in a child process.
#[test]
fn a_deep_value_is_invalid_update() {
    if std::env::var_os(CHILD).is_none() {
        in_child("a_deep_value_is_invalid_update");
        return;
    }
    for depth in [129, 100_000] {
        let update = item_update(5, 8, 1, &nested_arrays(depth));
        let doc = YDoc::new();
        assert!(matches!(doc.apply(&update), Err(DocError::InvalidUpdate)), "{depth}");
        assert!(matches!(decode_update(&update), Err(DocError::InvalidUpdate)), "{depth}");
        assert!(matches!(merge_updates(&[&update]), Err(DocError::InvalidUpdate)), "{depth}");
    }
}

/// The twins of K8: a value 1 and 32 deep applies, and so does a value at the depth limit (`max_any_depth`, 128).
#[test]
fn a_value_at_the_depth_limit_applies() {
    for depth in [1, 32, 128] {
        let doc = YDoc::new();
        ok(doc.apply(&item_update(5, 8, 1, &nested_arrays(depth))));
        assert_eq!(depth_of(&ok(doc.encode_state())), depth);
    }
}

/// The update builder of this file writes what y-octo reads: a `null` at `m.k`.
#[test]
fn the_update_builder_writes_an_item() {
    let doc = YDoc::new();
    ok(doc.apply(&item_update(5, 8, 1, &[126])));
    assert_eq!(depth_of(&ok(doc.encode_state())), 0);
}

/// A valid update of exactly `size` bytes, written into one buffer of that size: one item at `m.k` of client 5 whose
/// value is an `Any` string (tag 119) filled with `x`.
pub(crate) fn string_update_of_size(size: usize) -> Vec<u8> {
    // The update with an empty string, less the 1 byte of its length.
    let frame = item_update(5, 8, 1, &[119, 0]).len() - 1;
    let mut chars = size - frame;
    while frame + var_uint_len(u64::try_from(chars).unwrap_or_else(|e| panic!("{e}"))) + chars > size {
        chars -= 1;
    }
    let mut out = Vec::with_capacity(size);
    item_update_head(5, 8, 1, &mut out);
    out.push(119);
    var_uint(u64::try_from(chars).unwrap_or_else(|e| panic!("{e}")), &mut out);
    out.resize(out.len() + chars, b'x');
    var_uint(0, &mut out); // the delete set: no client
    assert_eq!(out.len(), size);
    out
}

/// `load` refuses a checkpoint or a log batch over [`MAX_STATE_BYTES`] before it decodes; at the limit it decodes.
#[test]
fn a_state_over_the_limit_is_too_large() {
    let over = vec![0_u8; MAX_STATE_BYTES + 1];
    assert!(matches!(YDoc::load(Some(&over), &[]), Err(DocError::TooLarge)));
    assert!(matches!(YDoc::load(None, &[over]), Err(DocError::TooLarge)));
    // The twin: a valid update of exactly the limit loads, as the checkpoint and again as a log batch.
    let at = string_update_of_size(MAX_STATE_BYTES);
    let doc = ok(YDoc::load(Some(&at), std::slice::from_ref(&at)));
    assert!(!ok(doc.has_pending()));
}

/// The prototype of the generic restore (spec section 15.2): in one transaction with the server's client id, for
/// each text root, delete its content and insert the content of the version (text and formats). Gives the update.
fn restore_prototype(current: &[u8], version: &[u8], roots: &[&str]) -> Vec<u8> {
    let old = peer(SERVER_CLIENT_ID - 1);
    apply(&old, version);
    let contents: Vec<Vec<TextDeltaOp>> =
        roots.iter().map(|root| old.get_or_create_text(*root).unwrap_or_else(|e| panic!("{e}")).to_delta()).collect();

    let server = peer(SERVER_CLIENT_ID);
    apply(&server, current);
    let before = server.get_state_vector();
    let texts: Vec<_> = roots.iter().map(|root| server.get_or_create_text(*root).unwrap_or_else(|e| panic!("{e}"))).collect();
    server
        .transact_mut(None::<Origin>, |txn| {
            for (text, delta) in texts.iter().zip(&contents) {
                let mut write = txn.text(text)?;
                let length = write.len();
                write.remove(0, length)?;
                write.apply_delta(delta)?;
            }
            Ok(())
        })
        .unwrap_or_else(|e| panic!("restore: {e}"));
    server.encode_state_as_update_v1(&before).unwrap_or_else(|e| panic!("{e}"))
}

fn formatted(doc: &Doc) -> Vec<TextDeltaOp> {
    doc.get_or_create_text("t").unwrap_or_else(|e| panic!("{e}")).to_delta()
}

/// K9: a restore of a version converges on two peers, one of them with an offline edit.
#[test]
fn restore_prototype_converges_on_two_peers() {
    let a = peer(1);
    let b = peer(2);
    let server = YDoc::new();
    let base = edit(&a, |t| {
        t.insert(0, "ABC")?;
        let bold = TextAttributes::from([("bold".to_string(), Any::True)]);
        t.format(1, 1, bold)
    });
    ok(server.apply(&base));
    let version = ok(server.encode_state());

    let later = edit(&a, |t| t.insert(3, "DE"));
    ok(server.apply(&later));
    apply(&b, &ok(server.encode_state()));
    // `b` goes offline and appends `X`.
    edit(&b, |t| t.insert(5, "X"));

    let restore = restore_prototype(&ok(server.encode_state()), &version, &["t"]);
    // The restore is the room's own edit, with the server's client id: it goes through the server-edit path
    // (ruling 31); the client path refuses new blocks of the server's id.
    ok(server.apply_server_edit(&restore));
    apply(&a, &ok(server.encode_diff(&state_vector_of(&a))));

    // `b` reconnects.
    let server_vector = vector(&ok(server.state_vector()));
    ok(server.apply(&b.encode_state_as_update_v1(&server_vector).unwrap_or_else(|e| panic!("{e}"))));
    apply(&b, &ok(server.encode_diff(&state_vector_of(&b))));
    apply(&a, &ok(server.encode_diff(&state_vector_of(&a))));

    // The order of JavaScript Yjs (spec section 26, K9): the restore inserts after the deleted `E`, as `X` does, and
    // the lower client id (`b`) goes first. The engine before y-octo gave `ABCX`.
    assert_eq!(text_of(&a), "XABC");
    assert_eq!(text_of(&b), "XABC");
    assert_eq!(text_of_state(&ok(server.encode_state())), "XABC");
    assert_eq!(formatted(&a), formatted(&b));
    let bold = formatted(&a).into_iter().filter(|op| matches!(op, TextDeltaOp::Insert { format: Some(_), .. })).count();
    assert_eq!(bold, 1, "the restore keeps the format of `B`: {:?}", formatted(&a));
}

/// K10: a leave (the client's state `null` with its clock + 1) on a second `Awareness` marks the state offline; a
/// stale leave (an older clock) does not. y-octo keeps the entry of a client that left, with the content `null`.
#[test]
fn awareness_leave_removes_the_state() {
    let mut a = Awareness::new(1);
    a.set_local_state(r#"{"name":"a"}"#.to_string());
    let mut b = Awareness::new(2);
    b.apply_update_v1(&a.encode_update(None).unwrap_or_else(|e| panic!("{e}"))).unwrap_or_else(|e| panic!("{e}"));
    let state = |b: &Awareness| b.get_states().get(&1).cloned().unwrap_or_else(|| panic!("no state of client 1"));
    assert!(!state(&b).is_deleted());
    let clock = state(&b).clock();

    let leave = |clock| -> AwarenessStates { [(1, AwarenessState::new(clock, "null".to_string()))].into_iter().collect() };
    assert!(clock >= 1, "the first state has the clock 1");
    b.apply_update(leave(clock - 1));
    assert!(!state(&b).is_deleted(), "a leave with an older clock is stale");
    b.apply_update(leave(clock + 1));
    assert!(state(&b).is_deleted(), "the leave must remove the state");
}
