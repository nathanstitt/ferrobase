//! The engine of `ferrobase-yjs`: the approved read limits (N1), no change (c) or (d) in the vendored y-octo (N2, N3;
//! plan ruling 26), the integration step budget and the poison after an integration error (K13, K14; ruling 27), and
//! V2 bytes (K15), the server's client id on the client path (ruling 31), a diff from inside a struct, and the
//! `_with_limits` forms of the decode and the merge.
use ferrobase_yjs::{
    DocError, INTEGRATION_STEPS, PRODUCTION_READ_LIMITS, ReadLimits, YDoc, decode_update, decode_update_with_limits, merge_updates,
    merge_updates_with_limits,
};
use y_octo::{Any, StateVector, Value};

use crate::record_tests::{
    SERVER_CLIENT_ID, apply, contains, edit, item_update, ok, peer, text_of, text_of_state, value_of, var_int, var_string, var_uint,
};

/// N1: each field of `PRODUCTION_READ_LIMITS` is the owner's value (2026-12-22), and the step budget is 32 steps for
/// each struct.
#[test]
fn the_read_limits_are_the_approved_values() {
    let limits = PRODUCTION_READ_LIMITS;
    assert_eq!(limits.max_input_bytes, 134_217_728);
    assert_eq!(limits.max_structs, 1_000_000);
    assert_eq!(limits.max_clients, 10_000);
    assert_eq!(limits.max_collection_entries, 2_000_000);
    assert_eq!(limits.max_any_depth, 128);
    assert_eq!(limits.max_content_bytes, 134_217_728);
    assert_eq!(INTEGRATION_STEPS, 32_000_000);
    assert_eq!(INTEGRATION_STEPS, 32 * u64::try_from(limits.max_structs).unwrap_or_else(|e| panic!("{e}")));
}

/// I-3 (ruling 28): the step budget of a document is 32 steps for each struct of its read limits.
#[test]
fn the_step_budget_follows_max_structs() {
    let production = u64::try_from(YDoc::new(SERVER_CLIENT_ID).integration_steps()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(production, INTEGRATION_STEPS);
    let small = ReadLimits { max_structs: 100, ..PRODUCTION_READ_LIMITS };
    assert_eq!(YDoc::new_with_limits(SERVER_CLIENT_ID, small.clone()).integration_steps(), 3_200);
    let loaded = YDoc::load_with_limits(SERVER_CLIENT_ID, small, None, &[]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(loaded.integration_steps(), 3_200);
}

/// An update of JavaScript Yjs 13.6.33 (client id 8): `doc.getMap('m').set('k', 2 ** 40)`. Yjs writes 2^40 as a
/// float32 (tag 124, the 4 bytes `53 80 00 00`), because the float32 holds it exactly.
pub(crate) const FLOAT32_2_40_UPDATE: &[u8] = &[1, 1, 8, 0, 40, 1, 1, 109, 1, 107, 1, 124, 83, 128, 0, 0, 0];

/// N2: change (c) (a serde read of `Any::Float32` as an exact f64) is not in the engine. The engine keeps the float32
/// of 2^40 exactly (the state keeps tag 124 and its 4 bytes), and a serde read of that `Any` gives the rounded
/// 1099511600000 (spec 26, S7 row "An `Any` float32 of 2^40").
#[test]
fn an_any_float32_reads_back_rounded_through_serde() {
    let doc = YDoc::new(SERVER_CLIENT_ID);
    ok(doc.apply(FLOAT32_2_40_UPDATE));
    let state = ok(doc.encode_state());
    assert!(contains(&state, &[124, 0x53, 0x80, 0, 0]), "{state:?}");

    let value = value_of(&state);
    assert_eq!(value, Any::Float32((2_f32).powi(40).into()));
    let read = serde_json::to_value(&value).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(read.as_f64(), Some(1_099_511_600_000.0), "{read}");
}

/// The update of one item at `m.k` (client 5) whose value is the `Any` varInt `value` (tag 125, as the Go server
/// writes a millisecond time).
fn varint_update(value: i64) -> Vec<u8> {
    let mut any = vec![125];
    var_int(value, &mut any);
    item_update(5, 8, 1, &any)
}

/// N3: change (d) (a write of a wide integer as Yjs writes it) is not in the engine. A varInt of 2^40 loads (patch
/// (a)) and is written back as a float64 (tag 123) of the same value; the twin, 2^31 - 1, stays a varInt (tag 125).
#[test]
fn a_wide_integer_is_written_back_as_a_float64() {
    let wide = 1_i64 << 40;
    let doc = ok(YDoc::load(SERVER_CLIENT_ID, Some(&varint_update(wide)), &[]));
    let state = ok(doc.encode_state());
    let mut float64 = vec![123];
    float64.extend_from_slice(&(2_f64).powi(40).to_be_bytes());
    assert!(contains(&state, &float64), "{state:?}");
    let mut varint = vec![125];
    var_int(wide, &mut varint);
    assert!(!contains(&state, &varint), "{state:?}");
    assert_eq!(value_of(&state), Any::Float64((2_f64).powi(40).into()));

    let narrow = i64::from(i32::MAX);
    let doc = ok(YDoc::load(SERVER_CLIENT_ID, Some(&varint_update(narrow)), &[]));
    let state = ok(doc.encode_state());
    let mut varint = vec![125];
    var_int(narrow, &mut varint);
    assert!(contains(&state, &varint), "{state:?}");
    assert_eq!(value_of(&state), Any::Integer(i32::MAX));
}

/// One update of client 5: a string item of `2 n + 1` characters `a` in the text root `t` (one struct), and a delete
/// set of `n` ranges of length 1 (clocks 1, 3, 5, ...) inside it. The decoder sees 1 struct and `n` delete ranges; the
/// integration splits the item into `2 n + 1` structs, and charges the splits to its step budget.
fn split_by_deletes(n: u64) -> Vec<u8> {
    let chars = usize::try_from(2 * n + 1).unwrap_or_else(|e| panic!("{e}"));
    let mut out = Vec::new();
    var_uint(1, &mut out); // one client
    var_uint(1, &mut out); // one block
    var_uint(5, &mut out);
    var_uint(0, &mut out); // clock
    out.push(4); // a string, no origin, no parent key
    var_uint(1, &mut out); // the parent is a root, by name
    var_string("t", &mut out);
    var_string(&"a".repeat(chars), &mut out);
    var_uint(1, &mut out); // the delete set: one client
    var_uint(5, &mut out);
    var_uint(n, &mut out);
    for i in 0..n {
        var_uint(2 * i + 1, &mut out);
        var_uint(1, &mut out);
    }
    out
}

/// K13: an update that splits one long item 150,000 times is over the integration step budget (spec 26: refused by
/// the budget of `octo-prod`): `InvalidUpdate`. The twin, 1,000 delete ranges, applies.
#[test]
fn a_split_over_the_step_budget_is_invalid_update() {
    let doc = YDoc::new(SERVER_CLIENT_ID);
    assert!(matches!(doc.apply(&split_by_deletes(150_000)), Err(DocError::InvalidUpdate)));

    let twin = YDoc::new(SERVER_CLIENT_ID);
    ok(twin.apply(&split_by_deletes(1_000)));
    assert_eq!(text_of_state(&ok(twin.encode_state())), "a".repeat(1_001));
}

/// K14: an integration error poisons the document (ruling 27): after K13's refusal, each call on the same `YDoc` is
/// `Poisoned`. A new load of the stored state (which never got the refused update) has no part of it.
#[test]
fn an_integration_error_poisons_the_document() {
    let a = peer(1);
    let hello = edit(&a, |t| t.insert(0, "hello"));
    let doc = YDoc::new(SERVER_CLIENT_ID);
    ok(doc.apply(&hello));
    let stored = ok(doc.encode_state());

    assert!(matches!(doc.apply(&split_by_deletes(150_000)), Err(DocError::InvalidUpdate)));
    assert!(matches!(doc.apply(&hello), Err(DocError::Poisoned)));
    assert!(matches!(doc.encode_state(), Err(DocError::Poisoned)));
    assert!(matches!(doc.state_vector(), Err(DocError::Poisoned)));
    assert!(matches!(doc.encode_diff(&[0]), Err(DocError::Poisoned)));
    assert!(matches!(doc.has_pending(), Err(DocError::Poisoned)));

    let loaded = ok(YDoc::load(SERVER_CLIENT_ID, Some(&stored), &[]));
    let state = ok(loaded.encode_state());
    assert_eq!(text_of_state(&state), "hello");
    let vector = StateVector::decode_v1(ok(loaded.state_vector())).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(vector.get(&5), 0, "the stored state holds a part of the refused update of client 5");
    assert!(!ok(loaded.has_pending()));
}

/// A Yjs Update V2 of JavaScript Yjs 13.6.33 (client 7): `doc.getText('t').insert(0, 'hello')`, then
/// `encodeStateAsUpdateV2`.
const HELLO_V2: &[u8] = &[0, 0, 1, 7, 0, 0, 1, 4, 9, 6, 116, 104, 101, 108, 108, 111, 1, 5, 1, 1, 0, 0, 1, 1, 0, 0];

/// The same edit as [`HELLO_V2`], with `encodeStateAsUpdate` (V1).
pub(crate) const HELLO_V1: &[u8] = &[1, 1, 7, 0, 4, 1, 1, 116, 5, 104, 101, 108, 108, 111, 0];

/// K15: V2 bytes are refused (`InvalidUpdate`), never read as V1 or kept as pending; the twin, the V1 bytes of the same
/// edit, applies.
#[test]
fn v2_bytes_are_invalid_update() {
    let doc = YDoc::new(SERVER_CLIENT_ID);
    assert!(matches!(doc.apply(HELLO_V2), Err(DocError::InvalidUpdate)));
    assert!(matches!(decode_update(HELLO_V2), Err(DocError::InvalidUpdate)));
    assert!(matches!(merge_updates(&[HELLO_V2]), Err(DocError::InvalidUpdate)));
    assert!(matches!(YDoc::load(SERVER_CLIENT_ID, Some(HELLO_V2), &[]), Err(DocError::InvalidUpdate)));

    let twin = ok(YDoc::load(SERVER_CLIENT_ID, Some(HELLO_V1), &[]));
    assert!(!ok(twin.has_pending()));
    assert_eq!(text_of_state(&ok(twin.encode_state())), "hello");
}

/// One update of client `client`, written byte by byte: one item at clock 0 in the root `root`, with no origin and no
/// parent key, of content kind `content_ref` (4: a string, 8: a list of `Any`) and the content bytes `content`.
fn root_item(client: u64, root: &str, content_ref: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    var_uint(1, &mut out); // one client
    var_uint(1, &mut out); // one block
    var_uint(client, &mut out);
    var_uint(0, &mut out); // clock
    out.push(content_ref);
    var_uint(1, &mut out); // the parent is a root, by name
    var_string(root, &mut out);
    out.extend_from_slice(content);
    var_uint(0, &mut out); // the delete set: no client
    out
}

/// A string item of client `client` in the text root `t`.
fn string_item(client: u64, text: &str) -> Vec<u8> {
    let mut content = Vec::new();
    var_string(text, &mut content);
    root_item(client, "t", 4, &content)
}

/// An `Any` list item of client 7 in the array root `a`: the integers `1..=n`.
fn any_list_item(n: i64) -> Vec<u8> {
    let mut content = Vec::new();
    var_uint(n.unsigned_abs(), &mut content);
    for value in 1..=n {
        content.push(125);
        var_int(value, &mut content);
    }
    root_item(7, "a", 8, &content)
}

/// Ruling 31 (c): a client update that moves the clock of the server's client id (a new block of the server's id) is
/// `InvalidUpdate`, and the document is poisoned. Twins that apply with no poison: the same block of another client; a
/// client echo of server blocks that the document holds already (a duplicate, as K3); a client delete of a server item
/// that the document holds; a new block of an old server id.
#[test]
fn a_client_block_of_the_server_id_is_invalid_update() {
    let doc = YDoc::new(SERVER_CLIENT_ID);
    assert!(matches!(doc.apply(&string_item(SERVER_CLIENT_ID, "x")), Err(DocError::InvalidUpdate)));
    assert!(matches!(doc.has_pending(), Err(DocError::Poisoned)));

    let other = YDoc::new(SERVER_CLIENT_ID);
    ok(other.apply(&string_item(7, "x")));
    assert_eq!(text_of_state(&ok(other.encode_state())), "x");

    let held = string_item(SERVER_CLIENT_ID, "x");
    let loaded = ok(YDoc::load(SERVER_CLIENT_ID, Some(&held), &[]));
    ok(loaded.apply(&held));
    assert_eq!(text_of_state(&ok(loaded.encode_state())), "x");

    // A client deletes the first of the two held server characters: an update with no struct and one delete range
    // (the server's id, clock 0, length 1).
    let loaded = ok(YDoc::load(SERVER_CLIENT_ID, Some(&string_item(SERVER_CLIENT_ID, "xy")), &[]));
    let mut delete = Vec::new();
    var_uint(0, &mut delete); // no client with structs
    var_uint(1, &mut delete); // the delete set: one client
    var_uint(SERVER_CLIENT_ID, &mut delete);
    var_uint(1, &mut delete); // one range
    var_uint(0, &mut delete);
    var_uint(1, &mut delete);
    ok(loaded.apply(&delete));
    assert_eq!(text_of_state(&ok(loaded.encode_state())), "y");

    // A new block of an old server id (the id before the current one).
    let doc = YDoc::new(SERVER_CLIENT_ID);
    ok(doc.apply(&string_item(SERVER_CLIENT_ID - 1, "x")));
    assert!(!ok(doc.has_pending()));
    assert_eq!(text_of_state(&ok(doc.encode_state())), "x");
}

/// A diff for a state vector whose clock falls inside one struct: the struct of a multi-character string (`hello`,
/// clocks 0 to 4) and the struct of an `Any` list (5 values, clocks 0 to 4), each with the clock 2 of client 7 in the
/// state vector. The diff starts at clock 2, as the rest of the struct with its left origin (7, 1), and a peer that
/// holds clocks 0 and 1 gets the whole content from it.
#[test]
fn a_diff_from_inside_a_struct_starts_at_the_clock() {
    let state_vector = [1, 7, 2];

    let doc = YDoc::new(SERVER_CLIENT_ID);
    ok(doc.apply(&string_item(7, "hello")));
    let diff = ok(doc.encode_diff(&state_vector));
    // One client, one struct, client 7, clock 2; a string (4) with a left origin (0x80): (7, 1).
    assert!(diff.starts_with(&[1, 1, 7, 2, 4 | 0x80, 7, 1]), "{diff:?}");
    let holder = peer(9);
    apply(&holder, &string_item(7, "he"));
    apply(&holder, &diff);
    assert_eq!(text_of(&holder), "hello");

    let doc = YDoc::new(SERVER_CLIENT_ID);
    ok(doc.apply(&any_list_item(5)));
    let diff = ok(doc.encode_diff(&state_vector));
    // As above, a list of `Any` (8) with 3 values.
    assert!(diff.starts_with(&[1, 1, 7, 2, 8 | 0x80, 7, 1, 3]), "{diff:?}");
    let holder = peer(9);
    apply(&holder, &any_list_item(2));
    apply(&holder, &diff);
    let array = holder.get_or_create_array("a").unwrap_or_else(|e| panic!("{e}"));
    let values: Vec<Option<Value>> = (0..array.len()).map(|index| array.get(index)).collect();
    let expected: Vec<Option<Value>> = (1..=5).map(|n| Some(Value::Any(Any::Integer(n)))).collect();
    assert_eq!(values, expected);
}

/// The `_with_limits` forms use the limits that they get. y-octo counts `max_collection_entries` over the whole
/// update: the struct count (1) and the 5 values of the `Any` list make 6 entries, over a limit of 5 and in a limit of
/// 6, for the decode and for the merge.
#[test]
fn decode_and_merge_use_the_given_limits() {
    let update = any_list_item(5);
    let small = ReadLimits { max_collection_entries: 5, ..PRODUCTION_READ_LIMITS };
    let enough = ReadLimits { max_collection_entries: 6, ..PRODUCTION_READ_LIMITS };
    assert!(matches!(decode_update_with_limits(&update, &small), Err(DocError::InvalidUpdate)));
    assert!(matches!(merge_updates_with_limits(&[&update], &small), Err(DocError::InvalidUpdate)));
    assert!(decode_update_with_limits(&update, &enough).is_ok());
    assert!(merge_updates_with_limits(&[&update], &enough).is_ok());
}
