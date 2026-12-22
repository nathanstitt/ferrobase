//! The engine of `ferrobase-yjs`: the approved read limits (N1), no change (c) or (d) in the vendored y-octo (N2, N3;
//! plan ruling 26), the integration step budget and the poison after an integration error (K13, K14; ruling 27), and
//! V2 bytes (K15).
use ferrobase_yjs::{DocError, INTEGRATION_STEPS, PRODUCTION_READ_LIMITS, YDoc, decode_update, merge_updates};
use y_octo::{Any, StateVector};

use crate::record_tests::{contains, edit, item_update, ok, peer, text_of_state, value_of, var_int, var_string, var_uint};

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

/// An update of JavaScript Yjs 13.6.33 (client id 8): `doc.getMap('m').set('k', 2 ** 40)`. Yjs writes 2^40 as a
/// float32 (tag 124, the 4 bytes `53 80 00 00`), because the float32 holds it exactly.
const FLOAT32_2_40_UPDATE: &[u8] = &[1, 1, 8, 0, 40, 1, 1, 109, 1, 107, 1, 124, 83, 128, 0, 0, 0];

/// N2: change (c) (a serde read of `Any::Float32` as an exact f64) is not in the engine. The engine keeps the float32
/// of 2^40 exactly (the state keeps tag 124 and its 4 bytes), and a serde read of that `Any` gives the rounded
/// 1099511600000 (spec 26, S7 row "An `Any` float32 of 2^40").
#[test]
fn an_any_float32_reads_back_rounded_through_serde() {
    let doc = YDoc::new();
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
    let doc = ok(YDoc::load(Some(&varint_update(wide)), &[]));
    let state = ok(doc.encode_state());
    let mut float64 = vec![123];
    float64.extend_from_slice(&(2_f64).powi(40).to_be_bytes());
    assert!(contains(&state, &float64), "{state:?}");
    let mut varint = vec![125];
    var_int(wide, &mut varint);
    assert!(!contains(&state, &varint), "{state:?}");
    assert_eq!(value_of(&state), Any::Float64((2_f64).powi(40).into()));

    let narrow = i64::from(i32::MAX);
    let doc = ok(YDoc::load(Some(&varint_update(narrow)), &[]));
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
    let doc = YDoc::new();
    assert!(matches!(doc.apply(&split_by_deletes(150_000)), Err(DocError::InvalidUpdate)));

    let twin = YDoc::new();
    ok(twin.apply(&split_by_deletes(1_000)));
    assert_eq!(text_of_state(&ok(twin.encode_state())), "a".repeat(1_001));
}

/// K14: an integration error poisons the document (ruling 27): after K13's refusal, each call on the same `YDoc` is
/// `Poisoned`. A new load of the stored state (which never got the refused update) has no part of it.
#[test]
fn an_integration_error_poisons_the_document() {
    let a = peer(1);
    let hello = edit(&a, |t| t.insert(0, "hello"));
    let doc = YDoc::new();
    ok(doc.apply(&hello));
    let stored = ok(doc.encode_state());

    assert!(matches!(doc.apply(&split_by_deletes(150_000)), Err(DocError::InvalidUpdate)));
    assert!(matches!(doc.apply(&hello), Err(DocError::Poisoned)));
    assert!(matches!(doc.encode_state(), Err(DocError::Poisoned)));
    assert!(matches!(doc.state_vector(), Err(DocError::Poisoned)));
    assert!(matches!(doc.encode_diff(&[0]), Err(DocError::Poisoned)));
    assert!(matches!(doc.has_pending(), Err(DocError::Poisoned)));

    let loaded = ok(YDoc::load(Some(&stored), &[]));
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
const HELLO_V1: &[u8] = &[1, 1, 7, 0, 4, 1, 1, 116, 5, 104, 101, 108, 108, 111, 0];

/// K15: V2 bytes are refused (`InvalidUpdate`), never read as V1 or kept as pending; the twin, the V1 bytes of the same
/// edit, applies.
#[test]
fn v2_bytes_are_invalid_update() {
    let doc = YDoc::new();
    assert!(matches!(doc.apply(HELLO_V2), Err(DocError::InvalidUpdate)));
    assert!(matches!(decode_update(HELLO_V2), Err(DocError::InvalidUpdate)));
    assert!(matches!(merge_updates(&[HELLO_V2]), Err(DocError::InvalidUpdate)));
    assert!(matches!(YDoc::load(Some(HELLO_V2), &[]), Err(DocError::InvalidUpdate)));

    let twin = ok(YDoc::load(Some(HELLO_V1), &[]));
    assert!(!ok(twin.has_pending()));
    assert_eq!(text_of_state(&ok(twin.encode_state())), "hello");
}
