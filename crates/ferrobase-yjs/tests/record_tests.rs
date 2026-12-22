//! Spike S7: the tests of record 9.1 again, in Rust, on the vendored `yrs` (docs/specs/2026-12-17-sync-2d-design.md,
//! section 20), with fixed client ids. Also the limits of `YDoc`: a bad update, a deep value, a size, a panic.
use std::collections::HashMap;
use std::process::Command;

use ferrobase_yjs::{DocError, MAX_STATE_BYTES, SERVER_CLIENT_ID, YDoc, decode_update, merge_updates};
use yrs::sync::Awareness;
use yrs::sync::awareness::{AwarenessUpdate, AwarenessUpdateEntry};
use yrs::types::text::{Diff, YChange};
use yrs::updates::decoder::Decode;
use yrs::{
    Any, ClientID, Doc, GetString, Map, Number, OffsetKind, Options, Out, ReadTxn, StateVector, Text, TextRef, Transact, TransactionMut,
    Update,
};

/// A peer with a fixed client id, GC on and UTF-16 offsets, as the server and the JavaScript clients.
fn peer(id: u64) -> Doc {
    Doc::with_options(Options { client_id: ClientID::new(id), offset_kind: OffsetKind::Utf16, skip_gc: false, ..Options::default() })
}

/// Makes one edit of the text root `t` of `doc` in one transaction, and gives the update of that transaction.
fn edit(doc: &Doc, change: impl FnOnce(&TextRef, &mut TransactionMut)) -> Vec<u8> {
    let text = doc.get_or_insert_text("t");
    let mut txn = doc.transact_mut();
    change(&text, &mut txn);
    txn.encode_update_v1()
}

fn apply(doc: &Doc, update: &[u8]) {
    let update = Update::decode_v1(update).unwrap_or_else(|e| panic!("decode: {e}"));
    doc.transact_mut().apply_update(update).unwrap_or_else(|e| panic!("apply: {e}"));
}

fn text_of(doc: &Doc) -> String {
    let text = doc.get_or_insert_text("t");
    text.get_string(&doc.transact())
}

fn state_vector_of(doc: &Doc) -> Vec<u8> {
    use yrs::updates::encoder::Encode;
    doc.transact().state_vector().encode_v1()
}

fn ok<T>(result: Result<T, DocError>) -> T {
    result.unwrap_or_else(|e| panic!("{e}"))
}

/// The text of the root `t` of a full state, read by a new peer.
fn text_of_state(state: &[u8]) -> String {
    let reader = peer(99);
    apply(&reader, state);
    text_of(&reader)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// K1: a client that edited offline comes back after a delete, GC, and a load of the full state. Its diff against
/// the server's state vector applies, and both peers have the same text.
#[test]
fn reconnect_after_gc_and_full_state() {
    let a = peer(1);
    let base = edit(&a, |t, txn| t.insert(txn, 0, "ABC"));
    let server = YDoc::new();
    ok(server.apply(&base));

    // `a` goes offline and inserts `!` after `B`. The server does not get it yet.
    edit(&a, |t, txn| t.insert(txn, 2, "!"));

    // Another client deletes `B` through the server.
    let c = peer(3);
    apply(&c, &ok(server.encode_state()));
    let delete = edit(&c, |t, txn| t.remove_range(txn, 1, 1));
    ok(server.apply(&delete));

    // A compaction: the full state, with GC on, then a load of it.
    let state = ok(server.encode_state());
    assert!(!contains(&state, &[1, b'B']), "GC must remove the content of the deleted `B`");
    let server = ok(YDoc::load(Some(&state), &[]));
    let d = edit(&c, |t, txn| {
        let end = t.len(txn);
        t.insert(txn, end, "D");
    });
    ok(server.apply(&d));

    // `a` reconnects: it sends its diff against the server's state vector, and gets the server's diff.
    let server_vector = StateVector::decode_v1(&ok(server.state_vector())).unwrap_or_else(|e| panic!("{e}"));
    let from_a = a.transact().encode_state_as_update_v1(&server_vector);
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
    let first = edit(&a, |t, txn| t.insert(txn, 0, "X"));
    let second = edit(&a, |t, txn| t.insert(txn, 1, "Y"));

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
    let update = edit(&a, |t, txn| t.insert(txn, 0, "hello"));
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
    let history = edit(&a, |t, txn| t.insert(txn, 0, "ABC"));

    let reseeded = peer(SERVER_CLIENT_ID);
    edit(&reseeded, |t, txn| t.insert(txn, 0, "ABC"));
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
    let one = edit(&a, |t, txn| t.insert(txn, 0, "ab"));
    apply(&b, &one);
    let two = edit(&b, |t, txn| t.insert(txn, 2, "cd"));
    let three = edit(&a, |t, txn| t.remove_range(txn, 0, 1));

    let by_parts = YDoc::new();
    for update in [&one, &two, &three] {
        ok(by_parts.apply(update));
    }
    let merged = ok(merge_updates(&[&one, &two, &three]));
    let by_merge = YDoc::new();
    ok(by_merge.apply(&merged));

    assert_eq!(text_of_state(&ok(by_merge.encode_state())), "bcd");
    assert_eq!(text_of_state(&ok(by_parts.encode_state())), "bcd");
    let vector = |doc: &YDoc| StateVector::decode_v1(&ok(doc.state_vector())).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(vector(&by_merge), vector(&by_parts));
    assert!(ok(decode_update(&merged)).state_vector() == vector(&by_parts));
}

/// K6: bytes that are not an update or a state vector are `InvalidUpdate`, never a success; the twins pass.
#[test]
fn a_bad_update_is_invalid_update() {
    let a = peer(1);
    let good = edit(&a, |t, txn| t.insert(txn, 0, "hello"));
    let truncated = &good[..good.len() - 3];
    let overlong = [0xff_u8; 12];

    let server = YDoc::new();
    for bad in [truncated, &overlong[..]] {
        assert!(matches!(server.apply(bad), Err(DocError::InvalidUpdate)), "{bad:?}");
        assert!(matches!(decode_update(bad), Err(DocError::InvalidUpdate)), "{bad:?}");
        assert!(matches!(merge_updates(&[&good, bad]), Err(DocError::InvalidUpdate)), "{bad:?}");
        assert!(matches!(YDoc::load(Some(bad), &[]), Err(DocError::InvalidUpdate)), "{bad:?}");
        assert!(matches!(YDoc::load(None, &[bad.to_vec()]), Err(DocError::InvalidUpdate)), "{bad:?}");
    }
    assert!(matches!(server.encode_diff(&overlong), Err(DocError::InvalidUpdate)));

    // The twins: the good bytes pass, and a refused update did not change the document.
    assert_eq!(text_of_state(&ok(server.encode_state())), "");
    ok(server.apply(&good));
    ok(decode_update(&good));
    ok(merge_updates(&[&good]));
    ok(server.encode_diff(&state_vector_of(&a)));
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
/// text in the update) must stay a number through a load, an encode and a decode.
#[test]
fn a_number_in_a_format_and_in_an_embed_stays_a_number() {
    let server = YDoc::new();
    ok(server.apply(K7_UPDATE));
    let state = ok(server.encode_state());
    assert!(!contains(&state, b"$serde_json"), "the encoded state holds the private number token of serde_json");

    let reader = peer(99);
    apply(&reader, &state);
    let text = reader.get_or_insert_text("t");
    let diff: Vec<Diff<YChange>> = text.diff(&reader.transact(), YChange::identity);
    assert_eq!(diff.len(), 2, "{diff:?}");
    assert_eq!(diff[0].insert, Out::Any(Any::from("ab")));
    let attributes = diff[0].attributes.as_deref().unwrap_or_else(|| panic!("no format: {diff:?}"));
    let font_size = attributes.get("fontSize").unwrap_or_else(|| panic!("{attributes:?}"));
    assert!(matches!(font_size, Any::Number(Number::Int(12))), "{font_size:?}");
    let ratio = attributes.get("ratio").unwrap_or_else(|| panic!("{attributes:?}"));
    assert_eq!(ratio, &Any::Number(Number::Float(1.5)));

    let Out::Any(Any::Map(embed)) = &diff[1].insert else { panic!("not an embed map: {diff:?}") };
    let width = embed.get("width").unwrap_or_else(|| panic!("{embed:?}"));
    assert!(matches!(width, Any::Number(Number::Int(3))), "{width:?}");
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

/// Writes a string of lib0: its length in bytes, then its bytes.
pub(crate) fn var_string(text: &str, out: &mut Vec<u8>) {
    var_uint(u64::try_from(text.len()).unwrap_or_else(|e| panic!("{e}")), out);
    out.extend_from_slice(text.as_bytes());
}

/// A lib0 v1 update, written byte by byte with no `yrs` type (so that the same bytes can feed another engine): one
/// client `client` with one item at clock 0 in the map root `m`, key `k`. Its content has the reference number
/// `content_ref` (8: a list of `Any`, 2: a list of JSON strings), the count `count`, and the bytes `content`. The
/// delete set is empty.
pub(crate) fn item_update(client: u64, content_ref: u8, count: u64, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    var_uint(1, &mut out); // one client
    var_uint(1, &mut out); // one block
    var_uint(client, &mut out);
    var_uint(0, &mut out); // clock
    out.push(content_ref | 0x20); // no origin, a parent key
    var_uint(1, &mut out); // the parent is a root, by name
    var_string("m", &mut out);
    var_string("k", &mut out);
    var_uint(count, &mut out);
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

/// The depth of the nested arrays at `m.k` of a full state.
fn depth_of(state: &[u8]) -> usize {
    let reader = peer(99);
    apply(&reader, state);
    let map = reader.get_or_insert_map("m");
    let txn = reader.transact();
    let mut value = match map.get(&txn, "k") {
        Some(Out::Any(any)) => any,
        other => panic!("not a value: {other:?}"),
    };
    let mut depth = 0;
    while let Any::Array(items) = value {
        depth += 1;
        value = items.first().cloned().unwrap_or_else(|| panic!("an empty array at depth {depth}"));
    }
    assert_eq!(value, Any::Null);
    depth
}

/// The full name of a test of this file in the test binary.
fn this_file(test: &str) -> String {
    format!("record_tests::{test}")
}

/// Runs the ignored test `test` of this binary in a child process with `env`, and gives its exit status and output.
/// The output must show that the test ran (an exact filter that matches nothing also exits with success).
fn run_child(test: &str, env: &[(&str, &str)]) -> (std::process::ExitStatus, String) {
    let binary = std::env::current_exe().unwrap_or_else(|e| panic!("current_exe: {e}"));
    let output = Command::new(binary)
        .args(["--exact", &this_file(test), "--ignored", "--nocapture", "--test-threads=1"])
        .envs(env.iter().copied())
        .output()
        .unwrap_or_else(|e| panic!("the child process: {e}"));
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    (output.status, text)
}

/// The value of an env variable that the parent test gives to its child process. A missing value fails: a child
/// that runs with no input must not pass.
pub(crate) fn child_input(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: this test runs only as a child process"))
}

/// K8: 100,000 nested arrays in one map value. Without a depth limit the recursive decode overflows the stack, and
/// that aborts the process (catch_unwind does not catch it), so the decode runs in a child process.
#[test]
fn a_deep_value_is_invalid_update() {
    let (status, output) = run_child("a_deep_value_child", &[("FERROBASE_TEST_YJS_DEPTH", "100000")]);
    assert!(status.success(), "the child process failed ({status:?}):\n{output}");
    assert!(output.contains("test result: ok. 1 passed"), "the child test did not run:\n{output}");
}

/// The child process of [`a_deep_value_is_invalid_update`].
#[test]
#[ignore = "the child process of a_deep_value_is_invalid_update"]
fn a_deep_value_child() {
    let depth: usize = child_input("FERROBASE_TEST_YJS_DEPTH").parse().unwrap_or_else(|e| panic!("{e}"));
    let update = item_update(5, 8, 1, &nested_arrays(depth));
    let doc = YDoc::new();
    assert!(matches!(doc.apply(&update), Err(DocError::InvalidUpdate)));
    assert!(matches!(decode_update(&update), Err(DocError::InvalidUpdate)));
}

/// The twins of K8: a value 32 deep applies, and so does a value at the depth limit of the local change
/// (vendor/yrs/VENDORED.md, change 2); one level more is `InvalidUpdate`.
#[test]
fn a_value_at_the_depth_limit_applies() {
    for depth in [1, 32, 128] {
        let doc = YDoc::new();
        ok(doc.apply(&item_update(5, 8, 1, &nested_arrays(depth))));
        assert_eq!(depth_of(&ok(doc.encode_state())), depth);
    }
    let doc = YDoc::new();
    assert!(matches!(doc.apply(&item_update(5, 8, 1, &nested_arrays(129))), Err(DocError::InvalidUpdate)));
}

/// The update builder of this file writes what `yrs` reads: a `null` at `m.k`.
#[test]
fn the_update_builder_writes_an_item() {
    let doc = YDoc::new();
    ok(doc.apply(&item_update(5, 8, 1, &[126])));
    assert_eq!(depth_of(&ok(doc.encode_state())), 0);
}

/// `load` refuses a checkpoint or a log batch over [`MAX_STATE_BYTES`] before it decodes; at the limit it decodes.
#[test]
fn a_state_over_the_limit_is_too_large() {
    let over = vec![0_u8; MAX_STATE_BYTES + 1];
    assert!(matches!(YDoc::load(Some(&over), &[]), Err(DocError::TooLarge)));
    assert!(matches!(YDoc::load(None, &[over]), Err(DocError::TooLarge)));
    // The twin: bytes at the limit are read (zeros: an empty update, then bytes that the decode does not read).
    let at = vec![0_u8; MAX_STATE_BYTES];
    ok(YDoc::load(Some(&at), std::slice::from_ref(&at)));
}

/// A panic inside `yrs` is caught at the `YDoc` boundary: the call gives `InvalidUpdate`, and the document refuses
/// each later call. In a debug build, `ClientID::new` asserts that a client id has 53 bits; a release build has no
/// such panic, so this test is for debug builds (the test profile).
#[cfg(debug_assertions)]
#[test]
fn a_panic_in_yrs_poisons_the_document() {
    let good = item_update(5, 8, 1, &[126]);
    let doc = YDoc::new();
    let panics = item_update(1 << 53, 8, 1, &[126]);
    assert!(matches!(doc.apply(&panics), Err(DocError::InvalidUpdate)));
    assert!(matches!(doc.apply(&good), Err(DocError::Poisoned)));
    assert!(matches!(doc.encode_state(), Err(DocError::Poisoned)));
    assert!(matches!(doc.state_vector(), Err(DocError::Poisoned)));
    assert!(matches!(doc.encode_diff(&[0]), Err(DocError::Poisoned)));
    assert!(matches!(doc.has_pending(), Err(DocError::Poisoned)));
    assert!(matches!(decode_update(&panics), Err(DocError::InvalidUpdate)));
    assert!(matches!(merge_updates(&[&panics]), Err(DocError::InvalidUpdate)));
    assert!(matches!(YDoc::load(Some(&panics), &[]), Err(DocError::InvalidUpdate)));
    // The twin: a document with no panic takes the same good update.
    let other = YDoc::new();
    ok(other.apply(&good));
}

/// The prototype of the generic restore (spec section 15.2): in one transaction with the server's client id, for
/// each text root, delete its content and insert the content of the version (text and formats). Gives the update.
fn restore_prototype(current: &[u8], version: &[u8], roots: &[&str]) -> Vec<u8> {
    let old = peer(SERVER_CLIENT_ID - 1);
    apply(&old, version);
    let contents: Vec<Vec<Diff<YChange>>> = roots
        .iter()
        .map(|root| {
            let text = old.get_or_insert_text(*root);
            text.diff(&old.transact(), YChange::identity)
        })
        .collect();

    let server = peer(SERVER_CLIENT_ID);
    apply(&server, current);
    let texts: Vec<TextRef> = roots.iter().map(|root| server.get_or_insert_text(*root)).collect();
    let mut txn = server.transact_mut();
    for (text, chunks) in texts.iter().zip(contents) {
        let length = text.len(&txn);
        text.remove_range(&mut txn, 0, length);
        let mut at = 0;
        for chunk in chunks {
            let Out::Any(Any::String(part)) = chunk.insert else { panic!("the prototype restores text only") };
            match chunk.attributes {
                Some(attributes) => text.insert_with_attributes(&mut txn, at, &part, *attributes),
                None => text.insert(&mut txn, at, &part),
            }
            at += u32::try_from(part.encode_utf16().count()).unwrap_or_else(|e| panic!("{e}"));
        }
    }
    txn.encode_update_v1()
}

fn formatted(doc: &Doc) -> Vec<Diff<YChange>> {
    let text = doc.get_or_insert_text("t");
    text.diff(&doc.transact(), YChange::identity)
}

/// K9: a restore of a version converges on two peers, one of them with an offline edit.
#[test]
fn restore_prototype_converges_on_two_peers() {
    let a = peer(1);
    let b = peer(2);
    let server = YDoc::new();
    let base = edit(&a, |t, txn| {
        t.insert(txn, 0, "ABC");
        let bold = HashMap::from([(std::sync::Arc::from("bold"), Any::Bool(true))]);
        t.format(txn, 1, 1, bold);
    });
    ok(server.apply(&base));
    let version = ok(server.encode_state());

    let later = edit(&a, |t, txn| t.insert(txn, 3, "DE"));
    ok(server.apply(&later));
    apply(&b, &ok(server.encode_state()));
    // `b` goes offline and appends `X`.
    edit(&b, |t, txn| t.insert(txn, 5, "X"));

    let restore = restore_prototype(&ok(server.encode_state()), &version, &["t"]);
    ok(server.apply(&restore));
    apply(&a, &ok(server.encode_diff(&state_vector_of(&a))));

    // `b` reconnects.
    let server_vector = StateVector::decode_v1(&ok(server.state_vector())).unwrap_or_else(|e| panic!("{e}"));
    ok(server.apply(&b.transact().encode_state_as_update_v1(&server_vector)));
    apply(&b, &ok(server.encode_diff(&state_vector_of(&b))));
    apply(&a, &ok(server.encode_diff(&state_vector_of(&a))));

    assert_eq!(text_of(&a), "ABCX");
    assert_eq!(text_of(&b), "ABCX");
    assert_eq!(text_of_state(&ok(server.encode_state())), "ABCX");
    assert_eq!(formatted(&a), formatted(&b));
    let bold = formatted(&a).into_iter().filter(|chunk| chunk.attributes.is_some()).count();
    assert_eq!(bold, 1, "the restore keeps the format of `B`: {:?}", formatted(&a));
}

/// K10: a leave (the client's state `null` with its clock + 1) on a second `Awareness` removes the state; a stale
/// leave (an older clock) does not.
#[test]
fn awareness_leave_removes_the_state() {
    let mut a = Awareness::new(peer(1));
    a.set_local_state_raw(r#"{"name":"a"}"#);
    let mut b = Awareness::new(peer(2));
    b.apply_update(a.update().unwrap_or_else(|e| panic!("{e}"))).unwrap_or_else(|e| panic!("{e}"));
    let client = ClientID::new(1);
    assert!(b.state::<serde_json::Value>(client).is_some());
    let (clock, _) = b.meta(client).unwrap_or_else(|| panic!("no meta"));

    let leave = |clock| AwarenessUpdate { clients: HashMap::from([(client, AwarenessUpdateEntry { clock, json: "null".into() })]) };
    assert!(clock >= 1, "the first state has the clock 1");
    b.apply_update(leave(clock - 1)).unwrap_or_else(|e| panic!("{e}"));
    assert!(b.state::<serde_json::Value>(client).is_some(), "a leave with an older clock is stale");
    b.apply_update(leave(clock + 1)).unwrap_or_else(|e| panic!("{e}"));
    assert!(b.state::<serde_json::Value>(client).is_none(), "the leave must remove the state");
}
