//! The `engines` subcommand: the engine checks of S7 for each engine, written to `results/s7-engines.md`.
//!
//! - K1-K10 of `crates/ferrobase-yjs/tests/record_tests.rs`, ported to the [`Engine`] and [`Peer`] traits, with the
//!   same fixed client ids; each runs for each engine with peers of the same engine, and across (the server of one
//!   engine, the peers of the other).
//! - The depth case of K8 and the K11 cases, each in a child process (exit status, signal, time, peak memory).
//! - The fixed client updates of tinycld's shapes (fixtures/, made by js/gen-fixtures.cjs with tinycld's yjs), and
//!   JavaScript reading each engine's encoded state (js/check-engine-output.cjs).
//!
//! Each check gives a row: `pass`, or `FAIL: <reason>`. A check that did not run is `not run`, never a pass. Spike
//! code: it measures, and asserts nothing on time.
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Instant;

use serde_json::{Value, json};

use crate::builders::{K11_CASES, awareness_update, bad_parent_update, decode_state_vector, item_update, split_origins_update, var_int};
use crate::canon::canonical;
use crate::child::peak_kib;
use crate::engine::{Engine, EngineError, OctoLimited, OctoProd, RootKind, SERVER_CLIENT_ID, Yrs};
use crate::peer::{Attrs, OctoPeer, Peer, YrsPeer};

pub struct Options {
    pub node_modules: Option<PathBuf>,
    pub node: PathBuf,
    pub out: PathBuf,
}

type Check = Result<(), String>;

fn ensure(condition: bool, message: impl Into<String>) -> Check {
    if condition { Ok(()) } else { Err(message.into()) }
}

fn eng<T>(result: Result<T, EngineError>, what: &str) -> Result<T, String> {
    result.map_err(|e| format!("{what}: {}", e.code()))
}

fn same<T: PartialEq + std::fmt::Debug>(got: T, want: T, what: &str) -> Check {
    ensure(got == want, format!("{what}: got {got:?}, want {want:?}"))
}

/// Runs one check; a panic is a failure (the panic hook prints only "panic").
fn outcome(check: impl FnOnce() -> Check) -> String {
    match catch_unwind(AssertUnwindSafe(check)) {
        Ok(Ok(())) => "pass".to_string(),
        Ok(Err(reason)) => format!("FAIL: {reason}"),
        Err(_) => "FAIL: panic".to_string(),
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn sv_of(bytes: &[u8], what: &str) -> Result<BTreeMap<u64, u64>, String> {
    decode_state_vector(bytes).ok_or_else(|| format!("{what}: not a state vector"))
}

fn none() -> Attrs {
    Vec::new()
}

// ---------------------------------------------------------------------------------------------------------------
// K1-K10

/// K1: a client that edited offline comes back after a delete, GC, and a load of the full state.
fn k1<E: Engine, P: Peer>() -> Check {
    let a = P::new(1);
    let base = a.insert("t", 0, "ABC", &none())?;
    let server = E::new_server_doc();
    eng(server.apply(&base), "apply base")?;
    a.insert("t", 2, "!", &none())?;
    let c = P::new(3);
    c.apply(&eng(server.encode_state(), "encode")?)?;
    let delete = c.remove("t", 1, 1)?;
    eng(server.apply(&delete), "apply delete")?;
    let state = eng(server.encode_state(), "encode")?;
    ensure(!contains(&state, &[1, b'B']), "GC did not remove the content of the deleted `B`")?;
    let server = eng(E::load(Some(&state), &[]), "load")?;
    let end = c.len("t")?;
    let d = c.insert("t", end, "D", &none())?;
    eng(server.apply(&d), "apply D")?;
    let from_a = a.diff(&eng(server.state_vector(), "state vector")?)?;
    eng(server.apply(&from_a), "apply a's diff")?;
    a.apply(&eng(server.encode_diff(&a.state_vector()?), "diff")?)?;
    same(a.text("t")?, "A!CD".to_string(), "a")?;
    same(eng(server.text_of("t"), "read")?, "A!CD".to_string(), "server")?;
    ensure(!eng(server.has_pending(), "pending")?, "the server has a pending update")
}

/// K2: an update whose dependency is missing stays pending through `encode_state` and `load`.
fn k2<E: Engine, P: Peer>() -> Check {
    let a = P::new(1);
    let first = a.insert("t", 0, "X", &none())?;
    let second = a.insert("t", 1, "Y", &none())?;
    let server = E::new_server_doc();
    eng(server.apply(&second), "apply second")?;
    ensure(eng(server.has_pending(), "pending")?, "an update with a missing dependency is not pending")?;
    same(eng(server.text_of("t"), "read")?, String::new(), "text while pending")?;
    let server = eng(E::load(Some(&eng(server.encode_state(), "encode")?), &[]), "load")?;
    ensure(eng(server.has_pending(), "pending")?, "the full state lost the pending update")?;
    eng(server.apply(&first), "apply first")?;
    ensure(!eng(server.has_pending(), "pending")?, "still pending after the dependency came")?;
    same(eng(server.text_of("t"), "read")?, "XY".to_string(), "text")
}

/// K3: an update that comes two times changes nothing the second time.
fn k3<E: Engine, P: Peer>() -> Check {
    let a = P::new(1);
    let update = a.insert("t", 0, "hello", &none())?;
    let server = E::new_server_doc();
    eng(server.apply(&update), "apply")?;
    let once = eng(server.encode_state(), "encode")?;
    eng(server.apply(&update), "apply again")?;
    ensure(eng(server.encode_state(), "encode")? == once, "the second delivery changed the state")?;
    same(eng(server.text_of("t"), "read")?, "hello".to_string(), "text")
}

/// K4: a reseeded document holds the base two times; the same document with its own history does not.
fn k4<E: Engine, P: Peer>() -> Check {
    let a = P::new(1);
    let history = a.insert("t", 0, "ABC", &none())?;
    let reseeded = P::new(SERVER_CLIENT_ID);
    reseeded.insert("t", 0, "ABC", &none())?;
    reseeded.apply(&history)?;
    let text = reseeded.text("t")?;
    ensure(text.len() == 6 && text.matches("ABC").count() == 2, format!("reseeded text {text:?}"))?;
    let kept = eng(E::load(Some(&history), &[]), "load")?;
    eng(kept.apply(&history), "apply")?;
    same(eng(kept.text_of("t"), "read")?, "ABC".to_string(), "twin")
}

/// K5: the merge of the updates of a batch gives the document that the updates give one by one.
fn k5<E: Engine, P: Peer>() -> Check {
    let a = P::new(1);
    let b = P::new(2);
    let one = a.insert("t", 0, "ab", &none())?;
    b.apply(&one)?;
    let two = b.insert("t", 2, "cd", &none())?;
    let three = a.remove("t", 0, 1)?;
    let by_parts = E::new_server_doc();
    for update in [&one, &two, &three] {
        eng(by_parts.apply(update), "apply part")?;
    }
    let merged = eng(E::merge(&[&one, &two, &three]), "merge")?;
    let by_merge = E::new_server_doc();
    eng(by_merge.apply(&merged), "apply merged")?;
    same(eng(by_merge.text_of("t"), "read")?, "bcd".to_string(), "by merge")?;
    same(eng(by_parts.text_of("t"), "read")?, "bcd".to_string(), "by parts")?;
    same(sv_of(&eng(by_merge.state_vector(), "sv")?, "merge")?, sv_of(&eng(by_parts.state_vector(), "sv")?, "parts")?, "state vectors")
}

/// K6: bytes that are not an update or a state vector are `invalid_update`, never a success; a refused update did
/// not change the document; the twins pass.
fn k6<E: Engine, P: Peer>() -> Check {
    let a = P::new(1);
    let good = a.insert("t", 0, "hello", &none())?;
    let truncated = good[..good.len() - 3].to_vec();
    let overlong = vec![0xff_u8; 12];
    let server = E::new_server_doc();
    for (name, bad) in [("truncated", &truncated), ("overlong", &overlong)] {
        same(server.apply(bad), Err(EngineError::InvalidUpdate), &format!("apply {name}"))?;
        same(E::merge(&[&good, bad]).err(), Some(EngineError::InvalidUpdate), &format!("merge {name}"))?;
        same(E::load(Some(bad), &[]).err(), Some(EngineError::InvalidUpdate), &format!("load checkpoint {name}"))?;
        same(E::load(None, std::slice::from_ref(bad)).err(), Some(EngineError::InvalidUpdate), &format!("load log {name}"))?;
    }
    same(server.encode_diff(&overlong).err(), Some(EngineError::InvalidUpdate), "diff of a bad state vector")?;
    same(eng(server.text_of("t"), "read")?, String::new(), "the refused updates changed the document")?;
    eng(server.apply(&good), "apply good")?;
    eng(E::merge(&[&good]), "merge good")?;
    eng(server.encode_diff(&a.state_vector()?), "diff")?;
    same(eng(server.text_of("t"), "read")?, "hello".to_string(), "text")
}

/// The update of JavaScript Yjs 13.6.33 (client id 7) of record_tests.rs, K7: the text root `t` with `ab`
/// formatted `{ fontSize: 12, ratio: 1.5 }`, and the embed `{ width: 3 }` after it.
const K7_UPDATE: &[u8] = &[
    1, 6, 7, 0, 6, 1, 1, 116, 8, 102, 111, 110, 116, 83, 105, 122, 101, 2, 49, 50, 134, 7, 0, 5, 114, 97, 116, 105, 111, 3, 49, 46, 53,
    132, 7, 1, 2, 97, 98, 134, 7, 3, 8, 102, 111, 110, 116, 83, 105, 122, 101, 4, 110, 117, 108, 108, 134, 7, 4, 5, 114, 97, 116, 105, 111,
    4, 110, 117, 108, 108, 133, 7, 5, 11, 123, 34, 119, 105, 100, 116, 104, 34, 58, 51, 125, 0,
];

/// K7: a number in a format value and in an embed (JSON text in the update) stays a number through a load, an
/// encode, a load in a reader of engine `R`, and a read of the delta.
fn k7<E: Engine, R: Peer>() -> Check {
    let server = E::new_server_doc();
    eng(server.apply(K7_UPDATE), "apply")?;
    let state = eng(server.encode_state(), "encode")?;
    ensure(!contains(&state, b"$serde_json"), "the encoded state holds the private number token of serde_json")?;
    let reloaded = eng(E::load(Some(&state), &[]), "load")?;
    let state = eng(reloaded.encode_state(), "encode again")?;
    let reader = R::new(99);
    reader.apply(&state)?;
    let want = json!([
        { "insert": "ab", "attrs": { "fontSize": 12, "ratio": 1.5 } },
        { "embed": { "width": 3 }, "attrs": {} },
    ]);
    let got = Value::Array(reader.delta("t")?);
    same(canonical(&got), canonical(&want), "delta")
}

/// The prototype of the generic restore (spec section 15.2), on peers of engine `P`.
fn restore_prototype<P: Peer>(current: &[u8], version: &[u8], root: &str) -> Result<Vec<u8>, String> {
    let old = P::new(SERVER_CLIENT_ID - 1);
    old.apply(version)?;
    let chunks = old.delta(root)?;
    let server = P::new(SERVER_CLIENT_ID);
    server.apply(current)?;
    server.replace_text(root, &chunks)
}

/// K9: a restore of a version converges on two peers, one of them with an offline edit. Observed: a restore made by
/// a yrs peer (`remove_range`, then `insert` / `insert_with_attributes` for each chunk) gives `ABCX`; a restore made
/// by a y-octo peer (`remove`, then `apply_delta`) and JavaScript Yjs 13.6.33 (in node, with both `insert` for each
/// chunk and `applyDelta`) give `XABC`. The cause was not tested; yrs `apply_delta` was not tried. Both orders are
/// accepted here; [`k9_order`] checks the order against JavaScript.
fn k9<E: Engine, P: Peer>() -> Check {
    k9_text::<E, P>().and_then(|text| ensure(text == "ABCX" || text == "XABC", format!("converged on {text:?}")))
}

/// K9's order against JavaScript Yjs, which gives `XABC` for the same scenario.
fn k9_order<E: Engine, P: Peer>() -> Check {
    same(k9_text::<E, P>()?, "XABC".to_string(), "order (JavaScript Yjs gives XABC)")
}

/// The K9 scenario; gives the text that all three converged on.
fn k9_text<E: Engine, P: Peer>() -> Result<String, String> {
    let a = P::new(1);
    let b = P::new(2);
    let server = E::new_server_doc();
    eng(server.apply(&a.insert("t", 0, "ABC", &none())?), "apply base")?;
    eng(server.apply(&a.format("t", 1, 1, &vec![("bold".to_string(), json!(true))])?), "apply bold")?;
    let version = eng(server.encode_state(), "encode")?;
    eng(server.apply(&a.insert("t", 3, "DE", &none())?), "apply later")?;
    b.apply(&eng(server.encode_state(), "encode")?)?;
    b.insert("t", 5, "X", &none())?;
    let restore = restore_prototype::<P>(&eng(server.encode_state(), "encode")?, &version, "t")?;
    eng(server.apply(&restore), "apply restore")?;
    a.apply(&eng(server.encode_diff(&a.state_vector()?), "diff a")?)?;
    eng(server.apply(&b.diff(&eng(server.state_vector(), "sv")?)?), "apply b")?;
    b.apply(&eng(server.encode_diff(&b.state_vector()?), "diff b")?)?;
    a.apply(&eng(server.encode_diff(&a.state_vector()?), "diff a")?)?;
    let text = a.text("t")?;
    same(b.text("t")?, text.clone(), "b and a")?;
    same(eng(server.text_of("t"), "read")?, text.clone(), "server and a")?;
    let (da, db) = (a.delta("t")?, b.delta("t")?);
    same(canonical(&Value::Array(da.clone())), canonical(&Value::Array(db)), "formats of a and b")?;
    let formatted = da.iter().filter(|c| c.get("attrs").and_then(Value::as_object).is_some_and(|m| !m.is_empty())).count();
    same(formatted, 1, "chunks with a format (the bold of `B`)")?;
    Ok(text)
}

/// K10, yrs: a leave (state `null`, clock + 1) removes the state; a stale leave (older clock) does not. The
/// updates are the bytes of y-protocols, written by hand.
fn k10_yrs(join: &[u8], stale: &[u8], leave: &[u8]) -> Check {
    use yrs::sync::Awareness;
    use yrs::sync::awareness::AwarenessUpdate;
    use yrs::updates::decoder::Decode;
    let mut b = Awareness::new(yrs::Doc::new());
    let apply = |aw: &mut Awareness, bytes: &[u8]| -> Check {
        let update = AwarenessUpdate::decode_v1(bytes).map_err(|_| "decode refused".to_string())?;
        aw.apply_update(update).map_err(|_| "apply refused".to_string())
    };
    let has = |aw: &Awareness| aw.state::<Value>(yrs::ClientID::new(1)).is_some();
    apply(&mut b, join)?;
    ensure(has(&b), "the join gave no state")?;
    apply(&mut b, stale)?;
    ensure(has(&b), "a stale leave removed the state")?;
    apply(&mut b, leave)?;
    ensure(!has(&b), "the leave did not remove the state")
}

/// K10, y-octo, with the same bytes.
fn k10_octo(join: &[u8], stale: &[u8], leave: &[u8]) -> Check {
    let mut b = y_octo::Awareness::new(2);
    let has = |aw: &y_octo::Awareness| aw.get_states().get(&1).is_some_and(|s| !s.is_deleted());
    b.apply_update_v1(join).map_err(|_| "join refused".to_string())?;
    ensure(has(&b), "the join gave no state")?;
    b.apply_update_v1(stale).map_err(|_| "stale leave refused".to_string())?;
    ensure(has(&b), "a stale leave removed the state")?;
    b.apply_update_v1(leave).map_err(|_| "leave refused".to_string())?;
    ensure(!has(&b), "the leave did not remove the state")
}

/// The awareness frames of the JavaScript fixture (join, then leave of client 31): present, then gone.
fn awareness_js(frames: &[Vec<u8>], yrs_side: bool) -> Check {
    let [join, leave] = frames else { return Err(format!("{} frames, want 2", frames.len())) };
    if yrs_side {
        use yrs::sync::Awareness;
        use yrs::sync::awareness::AwarenessUpdate;
        use yrs::updates::decoder::Decode;
        let mut aw = Awareness::new(yrs::Doc::new());
        let mut step = |bytes: &[u8]| -> Check {
            let update = AwarenessUpdate::decode_v1(bytes).map_err(|_| "decode refused".to_string())?;
            aw.apply_update(update).map_err(|_| "apply refused".to_string())
        };
        step(join)?;
        step(leave)?;
        let mut check = Awareness::new(yrs::Doc::new());
        check
            .apply_update(AwarenessUpdate::decode_v1(join).map_err(|_| "decode refused".to_string())?)
            .map_err(|_| "apply refused".to_string())?;
        ensure(check.state::<Value>(yrs::ClientID::new(31)).is_some(), "the JS join gave no state")?;
        ensure(aw.state::<Value>(yrs::ClientID::new(31)).is_none(), "the JS leave did not remove the state")
    } else {
        let mut aw = y_octo::Awareness::new(2);
        aw.apply_update_v1(join).map_err(|_| "join refused".to_string())?;
        ensure(aw.get_states().get(&31).is_some_and(|s| !s.is_deleted()), "the JS join gave no state")?;
        aw.apply_update_v1(leave).map_err(|_| "leave refused".to_string())?;
        ensure(!aw.get_states().get(&31).is_some_and(|s| !s.is_deleted()), "the JS leave did not remove the state")
    }
}

/// UTF-16 offsets after a character outside the BMP: `a😀b` (😀 is 2 UTF-16 units), an insert at offset 3 (after
/// the emoji) gives `a😀Xb`, a remove of (1, 2) removes only the emoji. The edits are made by peers of `P`; the
/// server of `E` and a peer of the other engine `Q` read the same text, and the lengths are in UTF-16 units.
fn utf16_offsets<E: Engine, P: Peer, Q: Peer>() -> Check {
    let a = P::new(1);
    let server = E::new_server_doc();
    let other = Q::new(2);
    let mut updates = vec![a.insert("t", 0, "a😀b", &none())?];
    same(a.len("t")?, 4, "length of a😀b in UTF-16 units")?;
    updates.push(a.insert("t", 3, "X", &none())?);
    same(a.text("t")?, "a😀Xb".to_string(), "insert after the emoji")?;
    updates.push(a.format("t", 3, 1, &vec![("bold".to_string(), json!(true))])?);
    updates.push(a.remove("t", 1, 2)?);
    same(a.text("t")?, "aXb".to_string(), "remove of the emoji")?;
    for update in &updates {
        eng(server.apply(update), "server apply")?;
        other.apply(update)?;
    }
    same(eng(server.text_of("t"), "server read")?, "aXb".to_string(), "server")?;
    same(other.text("t")?, "aXb".to_string(), "other engine")?;
    same(other.len("t")?, 3, "other engine length")?;
    let want = json!([{ "insert": "a", "attrs": {} }, { "insert": "X", "attrs": { "bold": true } }, { "insert": "b", "attrs": {} }]);
    same(canonical(&Value::Array(other.delta("t")?)), canonical(&want), "the format after the emoji")
}

/// The label of the wide-integer row (also the key of its cause in [`cause_of`]).
const ANY_INT_2_40: &str = "an `Any` integer of 2^40 (tag 125, a 41-bit varInt) in a map value applies and reads back";

/// An `Any` integer of 2^40 written as lib0 tag 125 (a signed varInt of 41 bits) in a map value: the form in which
/// the tinycld Go server writes a millisecond time (`text/server/authorship_stamper.go` `nowMS`, `UnixMilli()`; S5 row
/// 3). Yjs `readVarInt` reads up to 53 bits. yrs writes 2^40 as a float32 (tag 124), so the bytes are made by hand.
fn any_int_2_40<E: Engine>() -> Check {
    let mut content = vec![125];
    var_int(1 << 40, &mut content);
    let update = item_update(7, 8, 1, &content);
    let doc = E::new_server_doc();
    eng(doc.apply(&update), "apply")?;
    ensure(!eng(doc.has_pending(), "pending")?, "the update is pending")?;
    same(eng(doc.map_text_of("m"), "read")?, "{\"k\":1099511627776}".to_string(), "map m")
}

/// The label of the float32 row.
const ANY_F32_2_40: &str = "an `Any` float32 of 2^40 (tag 124: JavaScript Yjs writes 2^40 so) in a map value reads back";

/// An `Any` float32 of 2^40 in a map value: Yjs `writeAny` writes an integer above 31 bits as a float32 when that is
/// exact (2^40 is), so a JavaScript client sends this. The read of the map must give the number exactly.
fn any_f32_2_40<E: Engine>() -> Check {
    let mut content = vec![124];
    content.extend_from_slice(&1_099_511_627_776_f32.to_be_bytes());
    let update = item_update(7, 8, 1, &content);
    let doc = E::new_server_doc();
    eng(doc.apply(&update), "apply")?;
    same(eng(doc.map_text_of("m"), "read")?, "{\"k\":1099511627776}".to_string(), "map m")
}

/// The label of the partial-apply row.
const PARTIAL_APPLY: &str =
    "an update whose item has a value (not a type) as its parent: applied in full as Yjs does, or refused with no partial change";

/// An update that decodes, with two clients: client 1 puts a `null` at `m.k`; client 2 has an item whose parent is that
/// value. JavaScript Yjs 13.6.33 applies it with no error (`Item.getMissing` gives the item no parent type, so it is
/// kept as GC) and reads `{"k":null}`. An engine may refuse it, but then it must not keep a part of it: after the
/// error the state is the state before, or the document refuses each later call (`document_poisoned`: the room drops
/// it and loads again from the store, spec 11.2 step 7).
fn partial_apply<E: Engine>() -> Check {
    refused_with_no_part::<E>("partial-apply", &bad_parent_update(), Some(("m", "{\"k\":null}")))
}

/// The label of the split-origins row.
const SPLIT_ORIGINS: &str =
    "an update whose last item has its two origins in two different lists: refused with no partial change (or applied)";

/// An update that decodes, whose last item (client 2) has its left origin in the root array `a` and its right origin
/// in the root array `b`. An engine may refuse it; then it must not keep the items of clients 1 and 3, which it
/// integrates first. An apply with no error passes (the row is about a partial apply, not about the result).
fn split_origins<E: Engine>() -> Check {
    refused_with_no_part::<E>("split-origins", &split_origins_update(), None)
}

/// Applies `update` to a new server document. `Ok` passes when `read` is `None`, or when the map root `read.0` reads
/// `read.1`. `invalid_update` passes when the state after is the state before, or when the document refuses each
/// later call (`document_poisoned`). Prints which branch it took (no content).
fn refused_with_no_part<E: Engine>(name: &str, update: &[u8], read: Option<(&str, &str)>) -> Check {
    let server = E::new_server_doc();
    let before = eng(server.encode_state(), "encode before")?;
    match server.apply(update) {
        Ok(()) => {
            println!("{name} {}: applied with no error", E::NAME);
            match read {
                Some((root, want)) => same(eng(server.map_text_of(root), "read")?, want.to_string(), "applied with no error: the map"),
                None => Ok(()),
            }
        }
        Err(EngineError::InvalidUpdate) => match server.encode_state() {
            Err(EngineError::Poisoned) => {
                println!("{name} {}: refused; the document is poisoned", E::NAME);
                Ok(())
            }
            Ok(after) if after == before => {
                println!("{name} {}: refused; the state is the state before", E::NAME);
                Ok(())
            }
            Ok(_) => Err("refused (invalid_update), but the document keeps a part of the update".to_string()),
            Err(e) => Err(format!("refused, then encode: {}", e.code())),
        },
        Err(e) => Err(format!("apply: {}", e.code())),
    }
}

/// Cross-engine: peers of both engines edit the same text offline, exchange diffs, and converge; two servers (one
/// of each engine) get the updates in different orders and give the same text and state vector; each server's
/// full state loads in the other engine.
fn cross_converge() -> Check {
    let a = YrsPeer::new(1);
    let b = OctoPeer::new(2);
    let base = a.insert("t", 0, "shared", &none())?;
    b.apply(&base)?;
    let ua = a.insert("t", 0, "yrs:", &vec![("bold".to_string(), json!(true))])?;
    let ub = b.insert("t", 6, ":octo ✓😀", &none())?;
    let uc = b.remove("t", 1, 2)?;
    a.apply(&b.diff(&a.state_vector()?)?)?;
    b.apply(&a.diff(&b.state_vector()?)?)?;
    same(a.text("t")?, b.text("t")?, "peer texts")?;
    same(canonical(&Value::Array(a.delta("t")?)), canonical(&Value::Array(b.delta("t")?)), "peer deltas")?;
    let yrs_server = Yrs::new_server_doc();
    let octo_server = OctoLimited::new_server_doc();
    for update in [&base, &ua, &ub, &uc] {
        eng(yrs_server.apply(update), "yrs apply")?;
    }
    for update in [&uc, &ub, &ua, &base] {
        eng(octo_server.apply(update), "octo apply")?;
    }
    let want = a.text("t")?;
    same(eng(yrs_server.text_of("t"), "yrs read")?, want.clone(), "yrs server")?;
    same(eng(octo_server.text_of("t"), "octo read")?, want.clone(), "octo server")?;
    same(
        sv_of(&eng(yrs_server.state_vector(), "sv")?, "yrs")?,
        sv_of(&eng(octo_server.state_vector(), "sv")?, "octo")?,
        "server state vectors",
    )?;
    let into_octo = eng(OctoLimited::load(Some(&eng(yrs_server.encode_state(), "yrs encode")?), &[]), "octo load")?;
    let into_yrs = eng(Yrs::load(Some(&eng(octo_server.encode_state(), "octo encode")?), &[]), "yrs load")?;
    same(eng(into_octo.text_of("t"), "read")?, want.clone(), "yrs state in octo")?;
    same(eng(into_yrs.text_of("t"), "read")?, want, "octo state in yrs")
}

// ---------------------------------------------------------------------------------------------------------------
// Fixtures of tinycld's shapes

struct Fixture {
    name: &'static str,
    updates: Vec<Vec<u8>>,
    state: Vec<u8>,
    roots: Vec<(String, RootKind, String, Option<String>)>,
    state_vector: BTreeMap<u64, u64>,
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

fn unframe(bytes: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let head: [u8; 4] = bytes.get(at..at + 4).and_then(|h| h.try_into().ok()).ok_or("a short frame")?;
        let len = u32::from_le_bytes(head) as usize;
        at += 4;
        out.push(bytes.get(at..at + len).ok_or("a short frame")?.to_vec());
        at += len;
    }
    Ok(out)
}

fn load_fixture(name: &'static str) -> Result<Fixture, String> {
    let dir = fixtures_dir();
    let read = |file: String| std::fs::read(dir.join(&file)).map_err(|e| format!("{file}: {}", e.kind()));
    let updates = unframe(&read(format!("{name}.updates"))?)?;
    let state = read(format!("{name}.state"))?;
    let expect: Value =
        serde_json::from_slice(&read(format!("{name}.expect.json"))?).map_err(|_| format!("{name}.expect.json: not JSON"))?;
    let mut roots = Vec::new();
    for (root, entry) in expect["roots"].as_object().ok_or("no roots")? {
        let kind = entry["kind"].as_str().and_then(RootKind::parse).ok_or("a root kind")?;
        let string = entry.get("string").and_then(Value::as_str).map(str::to_string);
        roots.push((root.clone(), kind, canonical(&entry["value"]), string));
    }
    ensure(!roots.is_empty(), "the fixture lists no root")?;
    let mut state_vector = BTreeMap::new();
    for pair in expect["stateVector"].as_array().ok_or("no state vector")? {
        let client = pair[0].as_f64().ok_or("a client")? as u64;
        let clock = pair[1].as_f64().ok_or("a clock")? as u64;
        state_vector.insert(client, clock);
    }
    let count = expect["updates"].as_f64().ok_or("no update count")? as usize;
    same(updates.len(), count, "updates in the fixture")?;
    Ok(Fixture { name, updates, state, roots, state_vector })
}

/// Where two reads first differ: the offset and a few characters of each (the fixtures hold made-up text only).
fn first_difference(got: &str, want: &str) -> String {
    let at = got.chars().zip(want.chars()).take_while(|(g, w)| g == w).count();
    let around = |s: &str| s.chars().skip(at.saturating_sub(20)).take(60).collect::<String>().replace('|', "/");
    format!("at char {at}: got `{}` want `{}`", around(got), around(want))
}

/// The reads of a document against the fixture: each root, the state vector, nothing pending.
fn compare<E: Engine>(doc: &E, fixture: &Fixture, what: &str) -> Check {
    let mut differ = Vec::new();
    for (root, kind, want, _) in &fixture.roots {
        match doc.read_root(root, *kind) {
            Ok(got) if &got == want => {}
            Ok(got) => differ.push(format!("{root} differs {}", first_difference(&got, want))),
            Err(e) => differ.push(format!("{root}: {}", e.code())),
        }
    }
    ensure(differ.is_empty(), format!("{what}: {}", differ.join(", ")))?;
    same(sv_of(&eng(doc.state_vector(), "sv")?, what)?, fixture.state_vector.clone(), &format!("{what}: state vector"))?;
    ensure(!eng(doc.has_pending(), "pending")?, format!("{what}: pending updates"))
}

/// Fixture rows for engine `E` (the other engine `O` reads what `E` encodes). Writes `E`'s encoded state to
/// `out_dir` for the JavaScript check.
fn fixture_rows<E: Engine, O: Engine>(fixture: &Fixture, out_dir: Option<&Path>, rows: &mut Vec<[String; 3]>) {
    let mut row = |case: &str, result: String| rows.push([format!("{} {case}", fixture.name), E::NAME.to_string(), result]);
    row(
        "client updates one by one",
        outcome(|| {
            let doc = E::new_server_doc();
            for (i, update) in fixture.updates.iter().enumerate() {
                eng(doc.apply(update), &format!("update {i}"))?;
            }
            compare(&doc, fixture, "after the updates")
        }),
    );
    row(
        "client full state (encodeStateAsUpdate)",
        outcome(|| compare(&eng(E::load(Some(&fixture.state), &[]), "load")?, fixture, "loaded")),
    );
    row(
        "merge of the client updates",
        outcome(|| {
            let parts: Vec<&[u8]> = fixture.updates.iter().map(Vec::as_slice).collect();
            let merged = eng(E::merge(&parts), "merge")?;
            compare(&eng(E::load(Some(&merged), &[]), "load")?, fixture, "merged")
        }),
    );
    row(
        "encode, then load again in the same engine",
        outcome(|| {
            let doc = eng(E::load(Some(&fixture.state), &[]), "load")?;
            let again = eng(E::load(Some(&eng(doc.encode_state(), "encode")?), &[]), "load again")?;
            compare(&again, fixture, "reloaded")
        }),
    );
    row(
        &format!("encode, then load in {}", O::NAME),
        outcome(|| {
            let doc = eng(E::load(Some(&fixture.state), &[]), "load")?;
            let other = eng(O::load(Some(&eng(doc.encode_state(), "encode")?), &[]), "load in the other engine")?;
            compare(&other, fixture, "in the other engine")
        }),
    );
    row(
        "XML string equals Yjs toString() (info)",
        outcome(|| {
            let doc = eng(E::load(Some(&fixture.state), &[]), "load")?;
            let mut differ = Vec::new();
            for (root, _, _, string) in &fixture.roots {
                if let Some(want) = string {
                    let got = eng(doc.xml_string_of(root), "xml string")?;
                    if &got != want {
                        differ.push(format!("{root} {}", first_difference(&got, want)));
                    }
                }
            }
            ensure(differ.is_empty(), format!("differs for {}", differ.join(", ")))
        }),
    );
    if let Some(dir) = out_dir {
        let written =
            E::load(Some(&fixture.state), &[]).and_then(|doc| doc.encode_state()).map_err(|e| e.code().to_string()).and_then(|state| {
                std::fs::write(dir.join(format!("{}.{}.state", E::NAME, fixture.name)), state).map_err(|e| e.kind().to_string())
            });
        if let Err(reason) = written {
            row("state written for the JavaScript check", format!("FAIL: {reason}"));
        }
    }
}

/// V2 bytes given to the V1 apply: `invalid_update` passes. When they apply, the row says what the document holds
/// then (clients of its state vector, pending, the size of its full state).
fn v2_row<E: Engine>(v2: &[u8]) -> String {
    let doc = E::new_server_doc();
    match doc.apply(v2) {
        Err(EngineError::InvalidUpdate) => "pass".to_string(),
        Err(e) => format!("FAIL: {}", e.code()),
        Ok(()) => {
            let clients = doc.state_vector().ok().and_then(|sv| decode_state_vector(&sv)).map_or("-".to_string(), |sv| format!("{sv:?}"));
            let pending = doc.has_pending().map_or_else(|e| e.code().to_string(), |p| p.to_string());
            let size = doc.encode_state().map_or_else(|e| e.code().to_string(), |s| s.len().to_string());
            let text = doc.read_root("prosemirror", RootKind::Xml).map_or_else(|e| e.code().to_string(), |t| t.len().to_string());
            format!(
                "FAIL: the V2 bytes ({} bytes) applied as V1 with no error: state vector {clients}, pending {pending}, full state {size} \
                 bytes, prosemirror read {text} chars",
                v2.len()
            )
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Child processes (K8 depth, K11)

struct ChildRow {
    status: String,
    line: BTreeMap<String, String>,
    parent_ms: u128,
    children_peak_kib: String,
}

fn run_child(engine: &str, case: &str) -> ChildRow {
    use std::os::unix::process::ExitStatusExt;
    let start = Instant::now();
    let output = std::env::current_exe().and_then(|exe| Command::new(exe).args(["child", engine, case]).output());
    let parent_ms = start.elapsed().as_millis();
    let children_peak_kib = peak_kib(nix::sys::resource::UsageWho::RUSAGE_CHILDREN).map_or("-".to_string(), |v| v.to_string());
    let Ok(output) = output else {
        return ChildRow { status: "not started".to_string(), line: BTreeMap::new(), parent_ms, children_peak_kib };
    };
    let status = match (output.status.code(), output.status.signal()) {
        (Some(code), _) => format!("exit {code}"),
        (None, Some(signal)) => format!("signal {signal}"),
        _ => "unknown".to_string(),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find(|l| l.starts_with("child "))
        .map(|l| l.split_whitespace().skip(1).filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect())
        .unwrap_or_default();
    ChildRow { status, line, parent_ms, children_peak_kib }
}

fn field<'a>(row: &'a ChildRow, key: &str) -> &'a str {
    row.line.get(key).map_or("-", String::as_str)
}

// ---------------------------------------------------------------------------------------------------------------
// The temp dir of the JavaScript check

/// A temp dir with mode 0700, deleted on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<TempDir, String> {
        use std::os::unix::fs::DirBuilderExt;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!("yjs-2d3-{}-{nanos}", std::process::id()));
        std::fs::DirBuilder::new().mode(0o700).create(&path).map_err(|e| format!("temp dir: {}", e.kind()))?;
        Ok(TempDir(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The run

fn table(out: &mut String, head: &[&str], rows: &[Vec<String>]) {
    let _ = writeln!(out, "| {} |", head.join(" | "));
    let _ = writeln!(out, "|{}", " --- |".repeat(head.len()));
    for row in rows {
        let _ = writeln!(out, "| {} |", row.join(" | "));
    }
    let _ = writeln!(out);
}

/// The engine columns of the K table.
const K_COLUMNS: [&str; 4] = ["yrs", "octo", "yrs server, octo peers", "octo server, yrs peers"];

/// The cause of a row that is not `pass`, from its label and verdict. `None` is an information row.
fn cause_of(label: &str, verdict: &str) -> Option<&'static str> {
    if label.contains("(info)") {
        None
    } else if verdict.contains("$serde_json::private::Number") || verdict.contains("private number token") {
        Some("y-octo with serde_json `arbitrary_precision` (on in this workspace): a float in a format or an embed becomes a map")
    } else if verdict.contains("order (JavaScript") {
        Some("K9: the restore made by a yrs peer gives the order ABCX; JavaScript gives XABC (both converge)")
    } else if verdict.contains("peak") {
        Some("K11: the peak memory of the child is 64 MiB or more")
    } else if label.contains(ANY_INT_2_40) {
        Some(
            "y-octo reads an `Any` varInt (tag 125) as i32 (y-octo any.rs:179, y-octo-core varint.rs:73): a 41-bit value, as the tinycld Go server writes a millisecond time, is `invalid_update` (S5 row 3)",
        )
    } else if label.contains(ANY_F32_2_40) {
        Some(
            "y-octo's `Serialize` of `Any::Float32` writes the shortest float32 text, so a large float32 (2^40 as Yjs writes it) reads back rounded through serde (the encoded bytes keep the value)",
        )
    } else if label.contains(PARTIAL_APPLY) || label.contains(SPLIT_ORIGINS) {
        Some("an update that decodes but fails during integration: refused, and a part of it stays in the document")
    } else if verdict.contains("V2 bytes") {
        Some("V2 bytes apply as V1 with no error (kept as pending), not refused")
    } else {
        Some("other (see the row)")
    }
}

/// Writes the summary: the real failures by cause, then the information rows. Gives the count of real failures.
fn summary(out: &mut String, not_pass: &[(String, String)]) -> usize {
    let mut causes: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut info = Vec::new();
    for (label, verdict) in not_pass {
        match cause_of(label, verdict) {
            None => info.push(label.as_str()),
            Some(cause) => match causes.iter_mut().find(|(c, _)| *c == cause) {
                Some((_, labels)) => labels.push(label),
                None => causes.push((cause, vec![label])),
            },
        }
    }
    let failures: usize = causes.iter().map(|(_, labels)| labels.len()).sum();
    let _ = writeln!(out, "## Summary\n\n{failures} rows fail, by cause:\n");
    for (cause, labels) in &causes {
        let _ = writeln!(out, "- {} row(s): {cause}. Rows: {}.", labels.len(), labels.join("; "));
    }
    let _ = writeln!(
        out,
        "\n{} information rows are not `pass` (search reads the canonical tree, not the XML string; yrs `get_string` differs from Yjs `toString()` in two ways: it keeps the case of a tag name where Yjs writes it in lower case, `bulletList` against `bulletlist`, and it writes the attributes in the order of a `HashMap`, which changes from run to run, so the first difference moves between runs): {}.\n",
        info.len(),
        if info.is_empty() { "none".to_string() } else { info.join("; ") }
    );
    failures
}

// ---------------------------------------------------------------------------------------------------------------
// K11 at the transfer and state sizes (Task 4d fix round 1)

/// A row of the big K11 tables: the case, the engine, and the child's numbers. Information rows: no pass or fail.
fn big_row(label: &str, engine: &str, case: &str) -> Vec<String> {
    let row = run_child(engine, case);
    let before: Option<u64> = field(&row, "peak_kib_before").parse().ok();
    let peak: Option<u64> = field(&row, "peak_kib").parse().ok();
    let bytes: Option<u64> = field(&row, "bytes").parse().ok();
    let growth = before.zip(peak).map(|(b, p)| p.saturating_sub(b));
    let mib = |kib: u64| format!("{:.1}", kib as f64 / 1024.0);
    let ratio = growth.zip(bytes).filter(|(_, b)| *b > 0).map_or("-".to_string(), |(g, b)| format!("{:.1}", (g * 1024) as f64 / b as f64));
    vec![
        label.to_string(),
        engine.to_string(),
        field(&row, "bytes").to_string(),
        row.status.clone(),
        field(&row, "result").to_string(),
        field(&row, "refused_by").to_string(),
        before.map_or("-".to_string(), mib),
        peak.map_or("-".to_string(), mib),
        growth.map_or("-".to_string(), mib),
        ratio,
    ]
}

fn not_run_row(label: &str, engine: &str, bytes: usize, reason: &str) -> Vec<String> {
    let mut row = vec![label.to_string(), engine.to_string(), bytes.to_string(), "not run".to_string()];
    row.extend(["-", "-", "-", "-", "-", reason].map(str::to_string));
    row
}

const BIG_HEAD: [&str; 10] =
    ["Case", "Engine", "Bytes", "Child exit", "Result", "y-octo refused by", "Peak before MiB", "Peak MiB", "Growth MiB", "Growth / input"];

/// yrs grows its memory with the square of the item count of a chain (the counted rows), so a large chain needs far
/// more memory than the Mac has. Manual probes (Task 4d fix round 1 report): 40,000 items (263,494 bytes) gave a peak of
/// 18.3 GiB; the 64 MiB chain ended with no result line at a peak of about 26 GiB.
const YRS_CHAIN_NOT_RUN: &str = "not run: about 9.6 million items (64 MiB) or 19 million (128 MiB); yrs memory grows with the square of the items (counted rows); a manual 64 MiB probe ended with no result at a peak of about 26 GiB";

fn big_k11(out: &mut String) {
    use crate::builders::{BIG_SHAPES, BIG_SIZES_MIB, big_case, counted_case};
    use crate::engine::{PROD_MAX_CLIENTS, PROD_MAX_ENTRIES, PROD_MAX_STRUCTS};
    let engines = ["yrs", "octo", "octo-prod"];
    let _ = writeln!(out, "## K11 at the transfer and state sizes (64 MiB, 128 MiB), in a child process\n");
    let _ = writeln!(
        out,
        "Information rows (no pass or fail; the budget is an owner item). Each input is valid lib0 v1: the same bytes \
         go to each engine. The parent writes the bytes to a file and the child reads them, so the child's peak before \
         the decode holds the input once. Growth: the peak after the decode less the peak before (`getrusage` \
         `ru_maxrss`, the high-water mark of the child). `octo`: the default `ReadLimits` (`max_input_bytes` 128 MiB, \
         `max_structs` 2,000,000, `max_clients` 100,000, `max_collection_entries` 10,000,000, `max_any_depth` 128, \
         `max_content_bytes` 1 GiB). `octo-prod`: the candidate production limits (`max_input_bytes` 128 MiB, \
         `max_structs` {PROD_MAX_STRUCTS}, `max_clients` {PROD_MAX_CLIENTS}, `max_collection_entries` \
         {PROD_MAX_ENTRIES}, `max_any_depth` 128, `max_content_bytes` 128 MiB). y-octo checks a declared count against \
         these limits before it reads the entries, so a refused input costs no memory. Times are not recorded (the Mac \
         is loaded).\n"
    );
    let _ = writeln!(
        out,
        "Shapes: `nested_maps_8`: 8 nested `Any` maps that each declare 2^26 entries and hold one, around a string that \
         fills the input (the Task 4b probe of 724 MiB). `nested_maps_8_honest`: the same content with a count of 1 at \
         each level (no false count). `any_array_nulls`: one `Any` array of `null`s (1 byte each). \
         `content_any_nulls`: one item whose content is a list of `null`s (1 byte each). `struct_chain`: one client, \
         many items of one `null`, each to the right of the one before (about 7 bytes each). `text_chain`: the same \
         with a one-character string in each item (a text typed one character at a time, sent with no merge).\n"
    );
    let temp = TempDir::new().ok();
    let mut rows = Vec::new();
    for shape in BIG_SHAPES {
        for mib in BIG_SIZES_MIB {
            let label = format!("{shape}, {mib} MiB");
            let Some(bytes) = big_case(shape, mib * 1024 * 1024) else {
                rows.push(not_run_row(&label, "all", 0, "the case does not build"));
                continue;
            };
            let path = temp.as_ref().map(|t| t.0.join(format!("{shape}-{mib}.bin")));
            let written = path.as_ref().is_some_and(|p| std::fs::write(p, &bytes).is_ok());
            for engine in engines {
                if engine == "yrs" && shape == "struct_chain" {
                    rows.push(not_run_row(&label, engine, bytes.len(), YRS_CHAIN_NOT_RUN));
                } else if let (true, Some(path)) = (written, &path) {
                    rows.push(big_row(&label, engine, &format!("file:{}", path.display())));
                } else {
                    rows.push(not_run_row(&label, engine, bytes.len(), "the temp file was not written"));
                }
            }
            if let Some(path) = &path {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    table(out, &BIG_HEAD, &rows);

    // Counted cases: a given number of entries or structs, just under a y-octo limit, or a yrs chain small enough to run.
    // The last field: `None` runs yrs too; `Some(reason)` does not run yrs (its memory by the square rule).
    let counted: [(&str, u64, Option<&str>); 22] = [
        ("text_chain", 10_000, None),
        ("text_chain", 20_000, None),
        // 262,094 bytes: under the update limit of 262,144 bytes.
        ("text_chain", 39_800, None),
        ("text_chain", 999_999, Some("not run: by the square rule of the rows above, about 650 GiB")),
        ("struct_chain", 10_000, None),
        ("struct_chain", 20_000, None),
        (
            "struct_chain",
            39_800,
            Some("not run: by the square rule, about 18 GiB (a manual probe of 40,000 items, 263,494 bytes: a peak of 18.3 GiB)"),
        ),
        ("struct_chain", 999_999, Some("not run: by the square rule of the rows above, about 11 TiB")),
        ("struct_chain", 1_999_999, Some("not run: by the square rule of the rows above, about 45 TiB")),
        ("content_any_nulls", 999_990, None),
        ("content_any_nulls", 1_999_990, None),
        ("content_any_nulls", 9_999_990, None),
        ("any_array_nulls", 999_990, None),
        ("any_array_nulls", 1_999_990, None),
        ("any_array_nulls", 9_999_990, None),
        // Integration splits one long item: the document gets more structs than the input declares.
        ("split_by_deletes", 10_000, None),
        ("split_by_deletes", 100_000, None),
        ("split_by_deletes", 150_000, None),
        ("split_by_origins", 10_000, None),
        // 261,762 bytes: under the update limit of 262,144 bytes.
        ("split_by_origins", 30_000, None),
        (
            "split_by_origins",
            150_000,
            Some(
                "not run: upper estimate by the square rule, about 27 GiB (the rows above grow about with the square: x7.3 for x3 items, an exponent of about 1.8)",
            ),
        ),
        // 999,998 items + the long item: just under `max_structs` of `octo-prod`.
        (
            "split_by_origins",
            999_998,
            Some("not run: upper estimate by the square rule, about 1.2 TiB (measured growth: x7.3 for x3 items)"),
        ),
    ];
    let mut rows = Vec::new();
    for (shape, n, yrs_not_run) in counted {
        let label = format!("{shape}, {n}");
        let len = counted_case(shape, n).map_or(0, |b| b.len());
        for engine in engines {
            match (engine, yrs_not_run) {
                ("yrs", Some(reason)) => rows.push(not_run_row(&label, engine, len, reason)),
                _ => rows.push(big_row(&label, engine, &format!("count:{shape}:{n}"))),
            }
        }
    }
    let _ = writeln!(out, "### Counted cases: just under a y-octo limit, and yrs chains that fit in memory\n");
    let _ = writeln!(
        out,
        "The child builds the bytes (no file), so the peak before holds the input and its build buffer. A chain item \
         takes about 7 input bytes and an entry 1 byte. The split cases: `split_by_deletes` n is one string item of 2n+1 \
         characters and a delete set of n ranges of length 1 inside it (the document gets about 2n structs); \
         `split_by_origins` n is the same item and n one-character items of another client whose left origins are \
         inside it (the document gets about 3n structs). y-octo charges these splits to its integration step budget \
         (32 x `max_structs`), not to `max_structs`; `integration:integration_steps` in the refused column is a \
         refusal by that budget after the decode passed, and the memory of the row is what the apply used before it.\n"
    );
    table(out, &BIG_HEAD, &rows);
    honest_edits_table(out);

    // The production limits must not refuse real data.
    let mut rows = Vec::new();
    let workbook = crate::load::workbook_state(crate::load::WORKBOOK_CELLS);
    let applied = OctoProd::new_server_doc().apply(&workbook).map_or_else(|e| format!("FAIL: {}", e.code()), |()| "pass".to_string());
    rows.push(vec![format!("S3/S4 workbook state ({} cells, {} bytes)", crate::load::WORKBOOK_CELLS, workbook.len()), applied]);
    for name in ["text", "calc", "boards"] {
        let verdict = match load_fixture(name) {
            Err(reason) => format!("FAIL: fixture: {reason}"),
            Ok(fixture) => {
                let doc = OctoProd::new_server_doc();
                let one_by_one = fixture.updates.iter().try_for_each(|u| doc.apply(u));
                let state = OctoProd::new_server_doc().apply(&fixture.state);
                match (one_by_one, state) {
                    (Ok(()), Ok(())) => "pass".to_string(),
                    (Err(e), _) | (_, Err(e)) => format!("FAIL: {}", e.code()),
                }
            }
        };
        rows.push(vec![format!("fixture {name}: each update, then the full state"), verdict]);
    }
    let _ = writeln!(out, "### Real data with the candidate production limits (`octo-prod`)\n");
    let _ = writeln!(
        out,
        "Each struct and each entry takes at least 1 input byte, so an input under {PROD_MAX_STRUCTS} bytes (the 256 KiB \
         update limit included) can never be over `max_structs` or `max_collection_entries` of `octo-prod`. The S5 rows \
         are at most 72,692 bytes. The integration step budget is a second refusal path that these rows do not test: \
         its cost comes from the length of the items that an update splits, not from the size of the update (the honest \
         edit table above).\n"
    );
    table(out, &["Input", "octo-prod apply"], &rows);
}

/// The honest edit cases (Task 4d fix round 3): (characters of the long item, edits inside it). The edit counts go to
/// each side of the `octo-prod` step limit of each size; every case stays below 1 GiB in each engine.
const HONEST_EDITS: [(usize, usize); 13] = [
    (1_000_000, 1_000),
    (1_000_000, 3_000),
    (1_000_000, 10_000),
    (1_000_000, 50_000),
    (1_000_000, 70_000),
    (10_000_000, 1_000),
    (10_000_000, 3_000),
    (10_000_000, 6_000),
    (10_000_000, 7_000),
    (10_000_000, 10_000),
    (100_000_000, 300),
    (100_000_000, 600),
    (100_000_000, 1_000),
];

/// The honest edits: a document with one long text item (applied first, not measured), then one client update with
/// many one-character inserts inside it. Information rows.
pub fn honest_edits_table(out: &mut String) {
    let mut rows = Vec::new();
    for (chars, edits) in HONEST_EDITS {
        let label = format!("{chars} characters, {edits} edits");
        for engine in ["yrs", "octo", "octo-prod"] {
            rows.push(big_row(&label, engine, &format!("edits:{chars}:{edits}")));
        }
    }
    let _ = writeln!(out, "### Honest edits inside one long text item (the integration step budget)\n");
    let _ = writeln!(
        out,
        "The child applies a base state first (not measured): one string item of n characters (a long pasted text). \
         Then it applies one client update of another client with k one-character inserts, spread evenly in the item \
         from its start, each with a left origin inside it (a client that typed at k places, then sent its diff in one \
         update). The inserts have left origins only; a Yjs client also sends a right origin, and from the code the \
         step cost is the same. Bytes: the update only. Peak before: after the base. y-octo charges each split to its \
         integration step budget (32 x `max_structs`: 32,000,000 for `octo-prod`, 64,000,000 for `octo`) at about 1 \
         step for each KiB of the part that it splits, so in this order (from the start of the item to its end, the \
         worst measured order) the cost of the update is about n x k / 2,048 steps and does not depend on its size. \
         From the code, the reverse order costs about 2 x n / 1,024 steps (not measured). `integration_steps` in the \
         refused column: a refusal by that budget.\n"
    );
    table(out, &BIG_HEAD, &rows);
}

pub fn run(options: &Options) -> ExitCode {
    // A panic of a check prints only "panic" (no content in output; checklist rows 9 and 10).
    std::panic::set_hook(Box::new(|_| eprintln!("panic")));
    let mut out = String::new();
    let mut not_pass: Vec<(String, String)> = Vec::new();
    let mut count = |label: &str, result: &str| {
        if result != "pass" {
            not_pass.push((label.to_string(), result.to_string()));
        }
    };
    let _ = writeln!(
        out,
        "# S7 engines: yrs (vendored 0.28.2 + local changes 1-4) and y-octo 0.5.0 (spike copy with patches (a) and (b), \
         spike/vendor/README.md)\n"
    );
    let _ = writeln!(
        out,
        "Made by `cargo run --release --manifest-path spike/Cargo.toml -p yjs-2d3 -- engines` ({} build, {}). \
         Each row is `pass`, `FAIL: <reason>` or `not run`. Commit: {}.\n",
        if cfg!(debug_assertions) { "debug" } else { "release" },
        std::env::consts::OS,
        crate::report::commit()
    );

    // K1-K10.
    type Run = fn() -> Check;
    let k_cases: [(&str, Run, Run, Run, Run); 8] = [
        (
            "K1 reconnect after GC and a full state",
            k1::<Yrs, YrsPeer>,
            k1::<OctoLimited, OctoPeer>,
            k1::<Yrs, OctoPeer>,
            k1::<OctoLimited, YrsPeer>,
        ),
        (
            "K2 a full state keeps pending updates",
            k2::<Yrs, YrsPeer>,
            k2::<OctoLimited, OctoPeer>,
            k2::<Yrs, OctoPeer>,
            k2::<OctoLimited, YrsPeer>,
        ),
        (
            "K3 a duplicate delivery is harmless",
            k3::<Yrs, YrsPeer>,
            k3::<OctoLimited, OctoPeer>,
            k3::<Yrs, OctoPeer>,
            k3::<OctoLimited, YrsPeer>,
        ),
        (
            "K4 a reseed duplicates the base (twin: same document)",
            k4::<Yrs, YrsPeer>,
            k4::<OctoLimited, OctoPeer>,
            k4::<Yrs, OctoPeer>,
            k4::<OctoLimited, YrsPeer>,
        ),
        (
            "K5 the merge of a batch equals its parts",
            k5::<Yrs, YrsPeer>,
            k5::<OctoLimited, OctoPeer>,
            k5::<Yrs, OctoPeer>,
            k5::<OctoLimited, YrsPeer>,
        ),
        (
            "K6 a bad update is invalid_update and changes nothing",
            k6::<Yrs, YrsPeer>,
            k6::<OctoLimited, OctoPeer>,
            k6::<Yrs, OctoPeer>,
            k6::<OctoLimited, YrsPeer>,
        ),
        (
            "K9 the restore prototype converges on two peers",
            k9::<Yrs, YrsPeer>,
            k9::<OctoLimited, OctoPeer>,
            k9::<Yrs, OctoPeer>,
            k9::<OctoLimited, YrsPeer>,
        ),
        (
            "K9 order equals JavaScript Yjs (XABC; the restore is made by the peer engine)",
            k9_order::<Yrs, YrsPeer>,
            k9_order::<OctoLimited, OctoPeer>,
            k9_order::<Yrs, OctoPeer>,
            k9_order::<OctoLimited, YrsPeer>,
        ),
    ];
    let mut rows = Vec::new();
    for (name, yy, oo, yo, oy) in k_cases {
        let results = [outcome(yy), outcome(oo), outcome(yo), outcome(oy)];
        results.iter().zip(K_COLUMNS).for_each(|(r, column)| count(&format!("{name} ({column})"), r));
        rows.push(std::iter::once(name.to_string()).chain(results).collect());
    }
    let k7 = [
        outcome(k7::<Yrs, YrsPeer>),
        outcome(k7::<OctoLimited, OctoPeer>),
        outcome(k7::<Yrs, OctoPeer>),
        outcome(k7::<OctoLimited, YrsPeer>),
    ];
    k7.iter().zip(K_COLUMNS).for_each(|(r, column)| count(&format!("K7 ({column})"), r));
    rows.push(std::iter::once("K7 a number in a format and an embed stays a number (JS bytes)".to_string()).chain(k7).collect());
    let join = awareness_update(&[(1, 1, r#"{"name":"a"}"#)]);
    let stale = awareness_update(&[(1, 0, "null")]);
    let leave = awareness_update(&[(1, 2, "null")]);
    let k10 = [outcome(|| k10_yrs(&join, &stale, &leave)), outcome(|| k10_octo(&join, &stale, &leave))];
    k10.iter().zip(K_COLUMNS).for_each(|(r, column)| count(&format!("K10 ({column})"), r));
    rows.push(vec![
        "K10 an awareness leave removes the state; a stale leave does not".to_string(),
        k10[0].clone(),
        k10[1].clone(),
        "n/a".to_string(),
        "n/a".to_string(),
    ]);
    let cross = outcome(cross_converge);
    count("Cross", &cross);
    let utf16 = [
        outcome(utf16_offsets::<Yrs, YrsPeer, OctoPeer>),
        outcome(utf16_offsets::<OctoLimited, OctoPeer, YrsPeer>),
        outcome(utf16_offsets::<Yrs, OctoPeer, YrsPeer>),
        outcome(utf16_offsets::<OctoLimited, YrsPeer, OctoPeer>),
    ];
    utf16.iter().zip(K_COLUMNS).for_each(|(r, column)| count(&format!("UTF-16 ({column})"), r));
    rows.push(
        std::iter::once("UTF-16: insert, format and remove at offsets after 😀 (2 units); the other engine reads the same".to_string())
            .chain(utf16)
            .collect(),
    );
    rows.push(vec![
        "Cross: yrs and octo peers converge; two servers in other orders agree; each full state loads in the other".to_string(),
        cross.clone(),
        cross,
        "-".to_string(),
        "-".to_string(),
    ]);
    let _ = writeln!(out, "## K1-K10 (record_tests.rs ported), fixed client ids\n");
    let _ = writeln!(
        out,
        "Columns: the server engine with peers of the same engine, then across (server of one engine, peers of the \
         other). K7 reads the delta with a reader peer of the column's peer engine. K10 uses awareness bytes of \
         y-protocols written by hand (join clock 1, stale leave clock 0, leave clock 2).\n"
    );
    table(&mut out, &["Case", "yrs", "octo", "yrs server, octo peers", "octo server, yrs peers"], &rows);

    // K8 depth.
    let mut rows = Vec::new();
    for (case, want_ok) in [("depth:100000", false), ("depth:32", true), ("depth:128", true), ("depth:129", false)] {
        for engine in ["yrs", "octo"] {
            let row = run_child(engine, case);
            let result = field(&row, "result");
            let depth: usize = case.trim_start_matches("depth:").parse().unwrap_or(0);
            let verdict = if row.status != "exit 0" {
                format!("FAIL: {} (no result line)", row.status)
            } else if want_ok && (result != "ok" || field(&row, "depth_read") != depth.to_string()) {
                format!("FAIL: result {result}, depth read {}", field(&row, "depth_read"))
            } else if !want_ok && result != "invalid_update" {
                format!("FAIL: result {result} (want invalid_update)")
            } else {
                "pass".to_string()
            };
            count(&format!("K8 {case} ({engine})"), &verdict);
            rows.push(vec![
                case.to_string(),
                engine.to_string(),
                row.status.clone(),
                result.to_string(),
                field(&row, "depth_read").to_string(),
                field(&row, "micros").to_string(),
                verdict,
            ]);
        }
    }
    let _ = writeln!(out, "## K8: nested arrays in one map value, in a child process (2 MiB stack)\n");
    let _ =
        writeln!(out, "Want: 32 and 128 levels apply and read back at the same depth; 129 and 100,000 are `invalid_update`. No signal.\n");
    table(&mut out, &["Case", "Engine", "Child exit", "Result", "Depth read", "Decode µs", "Verdict"], &rows);

    // K11.
    let mut rows = Vec::new();
    for name in K11_CASES {
        for engine in ["yrs", "octo", "octo-plain"] {
            let row = run_child(engine, &format!("k11:{name}"));
            let result = field(&row, "result");
            let peak: u64 = field(&row, "peak_kib").parse().unwrap_or(u64::MAX);
            let twin = name.starts_with("twin");
            let verdict = if row.status != "exit 0" {
                format!("FAIL: {}", row.status)
            } else if twin && result != "ok" {
                format!("FAIL: the twin gave {result}")
            } else if !twin && result != "invalid_update" {
                format!("FAIL: result {result} (want invalid_update)")
            } else if peak >= 64 * 1024 {
                format!("FAIL: peak {peak} KiB >= 64 MiB")
            } else {
                "pass".to_string()
            };
            count(&format!("K11 {name} ({engine})"), &verdict);
            rows.push(vec![
                name.to_string(),
                engine.to_string(),
                field(&row, "bytes").to_string(),
                row.status.clone(),
                result.to_string(),
                field(&row, "micros").to_string(),
                field(&row, "peak_kib_before").to_string(),
                field(&row, "peak_kib").to_string(),
                row.children_peak_kib.clone(),
                row.parent_ms.to_string(),
                verdict,
            ]);
        }
    }
    let _ = writeln!(out, "## K11: a small update with a huge count, in a child process\n");
    let _ = writeln!(
        out,
        "Want: `invalid_update` (twin: ok) and a peak below 64 MiB. `octo` applies with the default `ReadLimits` and \
         `max_input_bytes` = 128 MiB; `octo-plain` with the plain `apply_update_from_binary_v1`. Peak: the child's own \
         `getrusage(RUSAGE_SELF).ru_maxrss` before and after the decode. \"Children max\" is the parent's \
         `RUSAGE_CHILDREN` after the wait (a running maximum over all children so far).\n"
    );
    table(
        &mut out,
        &[
            "Case",
            "Engine",
            "Bytes",
            "Child exit",
            "Result",
            "Decode µs",
            "Peak before KiB",
            "Peak KiB",
            "Children max KiB",
            "Parent ms",
            "Verdict",
        ],
        &rows,
    );
    big_k11(&mut out);

    // Fixtures.
    let temp = if options.node_modules.is_some() { TempDir::new().ok() } else { None };
    let out_dir = temp.as_ref().map(|t| t.0.as_path());
    let mut rows: Vec<[String; 3]> = Vec::new();
    let mut fixtures_loaded = Vec::new();
    for name in ["text", "calc", "boards"] {
        match load_fixture(name) {
            Ok(fixture) => {
                fixture_rows::<Yrs, OctoLimited>(&fixture, out_dir, &mut rows);
                fixture_rows::<OctoLimited, Yrs>(&fixture, out_dir, &mut rows);
                fixtures_loaded.push(name);
            }
            Err(reason) => rows.push([name.to_string(), "both".to_string(), format!("FAIL: fixture: {reason}")]),
        }
    }
    match std::fs::read(fixtures_dir().join("text.v2.state")) {
        Ok(v2) => {
            rows.push(["text V2 state (encodeStateAsUpdateV2) is refused, not misread".to_string(), "yrs".to_string(), v2_row::<Yrs>(&v2)]);
            rows.push([
                "text V2 state (encodeStateAsUpdateV2) is refused, not misread".to_string(),
                "octo".to_string(),
                v2_row::<OctoLimited>(&v2),
            ]);
        }
        Err(e) => rows.push(["text V2 state".to_string(), "both".to_string(), format!("FAIL: fixture: {}", e.kind())]),
    }
    rows.push([ANY_INT_2_40.to_string(), "yrs".to_string(), outcome(any_int_2_40::<Yrs>)]);
    rows.push([ANY_INT_2_40.to_string(), "octo".to_string(), outcome(any_int_2_40::<OctoLimited>)]);
    rows.push([ANY_F32_2_40.to_string(), "yrs".to_string(), outcome(any_f32_2_40::<Yrs>)]);
    rows.push([ANY_F32_2_40.to_string(), "octo".to_string(), outcome(any_f32_2_40::<OctoLimited>)]);
    rows.push([PARTIAL_APPLY.to_string(), "yrs".to_string(), outcome(partial_apply::<Yrs>)]);
    rows.push([PARTIAL_APPLY.to_string(), "octo".to_string(), outcome(partial_apply::<OctoLimited>)]);
    rows.push([SPLIT_ORIGINS.to_string(), "yrs".to_string(), outcome(split_origins::<Yrs>)]);
    rows.push([SPLIT_ORIGINS.to_string(), "octo".to_string(), outcome(split_origins::<OctoLimited>)]);
    match unframe(&std::fs::read(fixtures_dir().join("boards.awareness")).unwrap_or_default()) {
        Ok(frames) => {
            rows.push([
                "boards awareness join then leave (JS y-protocols bytes)".to_string(),
                "yrs".to_string(),
                outcome(|| awareness_js(&frames, true)),
            ]);
            rows.push([
                "boards awareness join then leave (JS y-protocols bytes)".to_string(),
                "octo".to_string(),
                outcome(|| awareness_js(&frames, false)),
            ]);
        }
        Err(reason) => rows.push(["boards awareness".to_string(), "both".to_string(), format!("FAIL: {reason}")]),
    }
    rows.iter().for_each(|r| count(&format!("{} ({})", r[0], r[1]), &r[2]));
    let _ = writeln!(out, "## tinycld client updates (fixtures/, JavaScript yjs 13.6.33 and @tiptap/y-tiptap 3.0.9)\n");
    let _ = writeln!(
        out,
        "Each fixture holds the updates of each local transaction of two clients (V1, `doc.on('update')`), the full \
         state (`Y.encodeStateAsUpdate`) and what JavaScript reads. A read compares the canonical form of \
         js/canon.cjs: the XML tree (tags, attributes, text with formats), the map JSON, and the state vector.\n"
    );
    let rows: Vec<Vec<String>> = rows.into_iter().map(Vec::from).collect();
    table(&mut out, &["Case", "Engine", "Result"], &rows);

    // JavaScript reads each engine's state.
    let _ = writeln!(out, "## JavaScript yjs reads each engine's encoded state\n");
    let js_rows = match (&options.node_modules, &temp) {
        (Some(modules), Some(temp)) => {
            let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("js/check-engine-output.cjs");
            let output =
                Command::new(&options.node).current_dir(&temp.0).arg(script).arg(modules).arg(fixtures_dir()).arg(&temp.0).output();
            match output {
                Ok(output) if output.status.success() => {
                    let text = String::from_utf8_lossy(&output.stdout).to_string();
                    let mut js = Vec::new();
                    for line in text.lines().filter(|l| l.starts_with("js-check engine=")) {
                        let fields: BTreeMap<&str, &str> = line.split_whitespace().filter_map(|kv| kv.split_once('=')).collect();
                        let get = |k: &str| fields.get(k).copied().unwrap_or("-").to_string();
                        let verdict = if get("result") == "ok" { "pass".to_string() } else { format!("FAIL: {}", get("result")) };
                        js.push(vec![
                            get("fixture"),
                            get("engine"),
                            get("result"),
                            get("differ"),
                            get("state_vector"),
                            get("pending"),
                            verdict,
                        ]);
                    }
                    let want = fixtures_loaded.len() * 2;
                    if js.len() != want {
                        js.push(vec![
                            "(count)".to_string(),
                            "-".to_string(),
                            format!("{} rows, want {want}", js.len()),
                            "-".to_string(),
                            "-".to_string(),
                            "-".to_string(),
                            "FAIL: missing rows".to_string(),
                        ]);
                    }
                    js
                }
                Ok(output) => vec![vec![
                    "-".to_string(),
                    "-".to_string(),
                    format!("node {}", output.status),
                    "-".to_string(),
                    "-".to_string(),
                    "-".to_string(),
                    "FAIL: node failed".to_string(),
                ]],
                Err(e) => vec![vec![
                    "-".to_string(),
                    "-".to_string(),
                    format!("node: {}", e.kind()),
                    "-".to_string(),
                    "-".to_string(),
                    "-".to_string(),
                    "FAIL: node did not start".to_string(),
                ]],
            }
        }
        _ => vec![vec![
            "-".to_string(),
            "-".to_string(),
            "-".to_string(),
            "-".to_string(),
            "-".to_string(),
            "-".to_string(),
            "not run (no --node-modules)".to_string(),
        ]],
    };
    js_rows.iter().for_each(|r| count(&format!("JavaScript read of {} ({})", r[0], r[1]), &r[6]));
    table(&mut out, &["Fixture", "Engine", "JS result", "Roots that differ", "State vector", "Pending in JS", "Verdict"], &js_rows);
    drop(temp);

    let failures = summary(&mut out, &not_pass);
    out.push_str(crate::apifit::API_FIT);
    out.push('\n');
    out.push_str(crate::apifit::FORMAT);
    match std::fs::create_dir_all(options.out.parent().unwrap_or(Path::new("."))).and_then(|()| std::fs::write(&options.out, &out)) {
        Ok(()) => {
            println!("{} written; {failures} rows fail (information rows not counted)", options.out.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("cannot write the result file: {}", e.kind());
            ExitCode::FAILURE
        }
    }
}
