//! Update bytes written byte by byte, with no type of either engine, so that the same bytes feed both. Copied from
//! `crates/ferrobase-yjs/tests/record_tests.rs` (`var_uint`, `var_string`, `item_update`, `nested_arrays`) and from
//! `.superpowers/sdd/2026-12-18-sync-2d-3-yjs/k11.rs` (the K11 cases).
use std::collections::BTreeMap;

/// Writes `value` as an unsigned variable-length integer of lib0.
pub fn var_uint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let low = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

/// Writes `value` as a signed variable-length integer of lib0 (`writeVarInt`): the first byte holds a continue bit, the
/// sign bit and 6 bits of the magnitude; each next byte a continue bit and 7 bits.
pub fn var_int(value: i64, out: &mut Vec<u8>) {
    let negative = value < 0;
    let mut magnitude = value.unsigned_abs();
    let mut first = (magnitude & 0x3f) as u8;
    magnitude >>= 6;
    if negative {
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
pub fn var_string(text: &str, out: &mut Vec<u8>) {
    var_uint(text.len() as u64, out);
    out.extend_from_slice(text.as_bytes());
}

/// A lib0 v1 update: one client `client` with one item at clock 0 in the map root `m`, key `k`. Its content has the
/// reference number `content_ref` (8: a list of `Any`, 2: a list of JSON strings), the count `count`, and the bytes
/// `content`. The delete set is empty.
pub fn item_update(client: u64, content_ref: u8, count: u64, content: &[u8]) -> Vec<u8> {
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

/// The largest update that a caller passes to a decode (docs/specs/2026-12-17-sync-2d-design.md: 262,144 bytes).
pub const UPDATE_LIMIT: usize = 262_144;

/// A lib0 v1 update that decodes but cannot integrate in full: client 2 has an item whose parent is the item (1, 0),
/// and client 1 has that item, a `null` at `m.k` (a value, not a type, so it cannot be a parent). The clients are
/// written in the order of Yjs (the higher client first). An engine that integrates client 1 before it finds the bad
/// parent of client 2 has changed the document when it gives the error.
pub fn bad_parent_update() -> Vec<u8> {
    let mut out = Vec::new();
    var_uint(2, &mut out); // two clients
    var_uint(1, &mut out); // client 2: one block
    var_uint(2, &mut out);
    var_uint(0, &mut out); // clock
    out.push(8 | 0x20); // a list of `Any`, no origin, a parent key
    var_uint(0, &mut out); // the parent is an item, by id
    var_uint(1, &mut out);
    var_uint(0, &mut out);
    var_string("x", &mut out);
    var_uint(1, &mut out);
    out.push(126);
    var_uint(1, &mut out); // client 1: one block
    var_uint(1, &mut out);
    var_uint(0, &mut out);
    out.push(8 | 0x20);
    var_uint(1, &mut out); // the parent is a root, by name
    var_string("m", &mut out);
    var_string("k", &mut out);
    var_uint(1, &mut out);
    out.push(126);
    var_uint(0, &mut out); // the delete set: no client
    out
}

/// A lib0 v1 update that decodes but whose last item cannot integrate: client 3 puts a `null` in the root array `b`,
/// client 1 a `null` in the root array `a`, and client 2 an item whose left origin is the item of client 1 and whose
/// right origin is the item of client 3: its two neighbours lie in two different lists. Client 2 needs both, so an
/// engine integrates clients 3 and 1 first; when it then refuses client 2, the first two items may stay.
pub fn split_origins_update() -> Vec<u8> {
    let mut out = Vec::new();
    var_uint(3, &mut out); // three clients, the higher first
    for (client, root) in [(3, "b"), (2, ""), (1, "a")] {
        var_uint(1, &mut out); // one block
        var_uint(client, &mut out);
        var_uint(0, &mut out); // clock
        if root.is_empty() {
            out.push(8 | 0x80 | 0x40); // a list of `Any`, a left and a right origin
            var_uint(1, &mut out);
            var_uint(0, &mut out);
            var_uint(3, &mut out);
            var_uint(0, &mut out);
        } else {
            out.push(8); // a list of `Any`, no origin, no parent key
            var_uint(1, &mut out); // the parent is a root, by name
            var_string(root, &mut out);
        }
        var_uint(1, &mut out);
        out.push(126);
    }
    var_uint(0, &mut out); // the delete set: no client
    out
}

/// An `Any` value of `depth` nested arrays, each with one element, around a `null`.
pub fn nested_arrays(depth: usize) -> Vec<u8> {
    let mut value = Vec::with_capacity(depth * 2 + 1);
    for _ in 0..depth {
        value.extend_from_slice(&[117, 1]);
    }
    value.push(126);
    value
}

/// An awareness update of y-protocols: for each entry, the client, its clock and its state as JSON text.
pub fn awareness_update(entries: &[(u64, u64, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    var_uint(entries.len() as u64, &mut out);
    for (client, clock, json) in entries {
        var_uint(*client, &mut out);
        var_uint(*clock, &mut out);
        var_string(json, &mut out);
    }
    out
}

/// Reads an unsigned variable-length integer of lib0 at `at`.
fn read_var_uint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0_u64;
    let mut shift = 0;
    loop {
        let byte = *bytes.get(*at)?;
        *at += 1;
        if shift > 63 {
            return None;
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
}

/// Decodes a lib0 v1 state vector into a map of client to clock, so that two engines' encodings (which can order
/// the clients differently) compare as sets. `None` when the bytes are not a state vector.
pub fn decode_state_vector(bytes: &[u8]) -> Option<BTreeMap<u64, u64>> {
    let mut at = 0;
    let count = read_var_uint(bytes, &mut at)?;
    let mut out = BTreeMap::new();
    for _ in 0..count {
        let client = read_var_uint(bytes, &mut at)?;
        let clock = read_var_uint(bytes, &mut at)?;
        out.insert(client, clock);
    }
    (at == bytes.len()).then_some(out)
}

/// The K11 cases (k11.rs), by name: the bytes of each update.
pub fn k11_case(name: &str) -> Option<Vec<u8>> {
    let mut any = Vec::new();
    Some(match name {
        // A value: a map (tag 118) of 2^26 entries, with no entry.
        "any_map_2_26" => {
            any.push(118);
            var_uint(1 << 26, &mut any);
            item_update(5, 8, 1, &any)
        }
        // A value: an array (tag 117) of 2^31 entries, with no entry.
        "any_array_2_31" => {
            any.push(117);
            var_uint(1 << 31, &mut any);
            item_update(5, 8, 1, &any)
        }
        // Four nested maps of 2^26 entries, each with one entry: the next map.
        "any_nested_maps_4x2_26" => {
            for _ in 0..4 {
                any.push(118);
                var_uint(1 << 26, &mut any);
                var_string("a", &mut any);
            }
            any.push(126);
            item_update(5, 8, 1, &any)
        }
        // 128 nested maps of 2^26 entries (the depth limit), each with one entry, around a string that fills the
        // update to the size limit of the spec (262,144 bytes): each level may reserve for the bytes that remain, and
        // all levels hold their reservation at the same time.
        "any_nested_maps_128x2_26_at_size_limit" => {
            for _ in 0..128 {
                any.push(118);
                var_uint(1 << 26, &mut any);
                var_string("a", &mut any);
            }
            let frame = item_update(5, 8, 1, &any).len() + 4;
            any.push(119);
            var_string(&"x".repeat(UPDATE_LIMIT.checked_sub(frame)?), &mut any);
            item_update(5, 8, 1, &any)
        }
        // The item content: a list of 2^31 `Any` values, with no value.
        "content_any_2_31" => item_update(5, 8, 1 << 31, &[]),
        // The item content: a list of 2^30 JSON strings, with no string.
        "content_json_2_30" => item_update(5, 2, 1 << 30, &[]),
        // The update: 2^26 clients, with no client.
        "update_clients_2_26" => {
            let mut out = Vec::new();
            var_uint(1 << 26, &mut out);
            out
        }
        // The update: one client with 2^31 blocks, with no block.
        "update_blocks_2_31" => {
            let mut out = Vec::new();
            var_uint(1, &mut out);
            var_uint(1 << 31, &mut out);
            var_uint(5, &mut out);
            var_uint(0, &mut out);
            out
        }
        // The twin: a map of 3 entries, with its 3 entries.
        "twin_map_3" => {
            any.push(118);
            var_uint(3, &mut any);
            for key in ["a", "b", "c"] {
                var_string(key, &mut any);
                any.push(126);
            }
            item_update(5, 8, 1, &any)
        }
        _ => return None,
    })
}

/// The K11 cases with a huge count, in the order of the task 1 report, then the twin.
pub const K11_CASES: [&str; 9] = [
    "any_map_2_26",
    "any_array_2_31",
    "any_nested_maps_4x2_26",
    "any_nested_maps_128x2_26_at_size_limit",
    "content_any_2_31",
    "content_json_2_30",
    "update_clients_2_26",
    "update_blocks_2_31",
    "twin_map_3",
];
