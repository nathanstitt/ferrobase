//! Task 7: the document logic of a room. The roots that an update changes (L1, L2), the text of a root (L3), the
//! generic restore (L4, L5, L7, L11, L13), the server client id and the raw wire checks of an update (L6, L8, L9, L10,
//! L12), and awareness with a leave (W1, W2). All documents have fixed client ids.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_data::Extractor;
use ferrobase_yjs::{
    AppliedUpdate, Awareness, AwarenessMerge, DocError, PRODUCTION_READ_LIMITS, ReadLimits, SERVER_ID_END, SERVER_ID_MIN, ServerEdit,
    UpdateScan, YDoc, apply_with_roots, extract_text, has_new_blocks_of, has_new_deletes_of, restore_update, scan_update, server_client_id,
    touches_protected,
};
use y_octo::{Any, DeleteSet, Doc, IncomingUpdate, JwstCodecResult, Origin, StateVector, TextAttributes, TextDeltaOp, Value, XMLText};
use y_octo_core::CodecError;
use y_octo_core::decoder_v1::{DecodeLimitsCore, ItemMetaCore, Span, V1Sink, WireId, WireParentCore, decode_update_v1};

use crate::engine::{FLOAT32_2_40_UPDATE, HELLO_V1};
use crate::record_tests::{K7_UPDATE, SERVER_CLIENT_ID, apply, nested_arrays, ok, peer, var_int, var_string, var_uint};

/// The value of `result`, or a panic with its error.
fn must<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    result.unwrap_or_else(|e| panic!("{e}"))
}

/// The number of `items`, as a varint value.
fn len<T>(items: &[T]) -> u64 {
    must(u64::try_from(items.len()))
}

/// The scan of `update` with the production limits.
fn scan(update: &[u8]) -> Result<UpdateScan, DocError> {
    scan_update(update, &PRODUCTION_READ_LIMITS)
}

/// Scans `update` with the document's limits and applies it with roots.
fn roots_apply(doc: &YDoc, update: &[u8]) -> Result<AppliedUpdate, DocError> {
    apply_with_roots(doc, &doc.scan(update)?)
}

/// Applies `update` with roots, asserts that nothing waits as pending, and gives the changed roots.
fn applied(doc: &YDoc, update: &[u8]) -> BTreeSet<String> {
    let result = ok(roots_apply(doc, update));
    assert!(!result.pending, "pending after the apply: {:?}", result.roots);
    result.roots
}

/// A set of root names.
fn names(roots: &[&str]) -> BTreeSet<String> {
    roots.iter().map(|root| (*root).to_string()).collect()
}

/// Runs `edit` on the peer `doc`, and gives the update of what it changed (the diff from the state vector before it).
fn changes(doc: &Doc, edit: impl FnOnce(&Doc) -> JwstCodecResult) -> Vec<u8> {
    let before = doc.get_state_vector();
    must(edit(doc));
    must(doc.encode_state_as_update_v1(&before))
}

/// A new peer that holds `state`.
fn reader(state: &[u8]) -> Doc {
    let doc = peer(99);
    apply(&doc, state);
    doc
}

fn state_of(doc: &YDoc) -> Vec<u8> {
    ok(doc.encode_state())
}

/// What the server sends to `to`: its diff against the state vector of `to`.
fn diff_for(server: &YDoc, to: &Doc) -> Vec<u8> {
    ok(server.encode_diff(&must(to.get_state_vector().encode_v1())))
}

/// What `from` sends to the server: its diff against the server's state vector.
fn diff_from(from: &Doc, server: &YDoc) -> Vec<u8> {
    let vector = must(StateVector::decode_v1(ok(server.state_vector())));
    must(from.encode_state_as_update_v1(&vector))
}

fn string_value(text: &str) -> Value {
    Value::Any(Any::String(text.to_string()))
}

/// The value of the key `key` of the map root `root`, as a string.
fn map_string(doc: &Doc, root: &str, key: &str) -> Option<String> {
    match must(doc.get_or_create_map(root)).get(key) {
        Some(Value::Any(Any::String(text))) => Some(text),
        None => None,
        other => panic!("not a string at {root}.{key}: {other:?}"),
    }
}

fn map_keys(doc: &Doc, root: &str) -> Vec<String> {
    let mut keys: Vec<String> = must(doc.get_or_create_map(root)).keys().collect();
    keys.sort();
    keys
}

fn xml_of(doc: &Doc, root: &str) -> String {
    must(doc.get_or_create_xml_fragment(root)).to_string()
}

fn text_of(doc: &Doc, root: &str) -> String {
    must(doc.get_or_create_text(root)).to_string()
}

fn delta_of(doc: &Doc, root: &str) -> Vec<TextDeltaOp> {
    must(doc.get_or_create_text(root)).to_delta()
}

/// Appends a paragraph with the text `text` to the XML fragment `root`.
fn push_paragraph(doc: &Doc, root: &str, text: &str) -> JwstCodecResult {
    let mut fragment = doc.get_or_create_xml_fragment(root)?;
    let mut paragraph = doc.create_xml_element("paragraph")?;
    let mut inner = doc.create_xml_text()?;
    inner.insert(0, text)?;
    paragraph.push(Value::XMLText(inner))?;
    fragment.push(Value::XMLElement(paragraph))
}

/// The text of the first paragraph of the XML fragment `prosemirror`.
fn paragraph_text(doc: &Doc) -> XMLText {
    let fragment = must(doc.get_or_create_xml_fragment("prosemirror"));
    let Some(Value::XMLElement(paragraph)) = fragment.get(0) else { panic!("no paragraph: {fragment}") };
    let Some(Value::XMLText(text)) = paragraph.get(0) else { panic!("no text in the paragraph: {fragment}") };
    text
}

/// L1: an update that changes `prosemirror` and `clientAuthors` names both roots, and only them; a change inside a
/// nested type of a root (the text of a paragraph, a map in a map) and a delete name the root.
#[test]
fn the_changed_roots_are_named() {
    let a = peer(1);
    let first = changes(&a, |doc| {
        push_paragraph(doc, "prosemirror", "hi")?;
        doc.get_or_create_map("clientAuthors")?.insert("1".to_string(), string_value("a"))?;
        let mut meta = doc.get_or_create_map("meta")?;
        meta.insert("inner".to_string(), Value::Map(doc.create_map()?))
    });
    let server = YDoc::new(SERVER_CLIENT_ID);
    assert_eq!(applied(&server, &first), names(&["clientAuthors", "meta", "prosemirror"]));

    let nested = changes(&a, |_| paragraph_text(&a).insert(2, "!"));
    assert_eq!(applied(&server, &nested), names(&["prosemirror"]));

    let delete = changes(&a, |_| paragraph_text(&a).remove(0, 1));
    assert_eq!(applied(&server, &delete), names(&["prosemirror"]));

    let in_map = changes(&a, |doc| {
        let Some(Value::Map(mut inner)) = doc.get_or_create_map("meta")?.get("inner") else { panic!("no inner map") };
        inner.insert("k".to_string(), Value::Any(Any::True))
    });
    assert_eq!(applied(&server, &in_map), names(&["meta"]));

    // The applies took effect: a peer that holds the server's state sees each change.
    let copy = reader(&state_of(&server));
    assert_eq!(xml_of(&copy, "prosemirror"), "<paragraph>i!</paragraph>");
    assert_eq!(map_string(&copy, "clientAuthors", "1").as_deref(), Some("a"));
}

/// L2: `touches_protected` sees a change of a protected root, also a change inside a nested type of it. The twin: an
/// update that changes only other roots does not touch it.
#[test]
fn a_protected_root_is_seen() {
    let protected = vec!["clientAuthors".to_string()];
    let a = peer(1);
    let server = YDoc::new(SERVER_CLIENT_ID);

    let both = changes(&a, |doc| {
        push_paragraph(doc, "prosemirror", "hi")?;
        let mut authors = doc.get_or_create_map("clientAuthors")?;
        authors.insert("1".to_string(), Value::Map(doc.create_map()?))
    });
    let roots = applied(&server, &both);
    assert!(touches_protected(&roots, &protected), "{roots:?}");
    assert!(!touches_protected(&roots, &[]), "no protected root: {roots:?}");

    let inside = changes(&a, |doc| {
        let Some(Value::Map(mut author)) = doc.get_or_create_map("clientAuthors")?.get("1") else { panic!("no author map") };
        author.insert("name".to_string(), string_value("a"))
    });
    let roots = applied(&server, &inside);
    assert!(touches_protected(&roots, &protected), "{roots:?}");

    let other = changes(&a, |_| paragraph_text(&a).insert(0, "x"));
    let roots = applied(&server, &other);
    assert_eq!(roots, names(&["prosemirror"]));
    assert!(!touches_protected(&roots, &protected), "{roots:?}");
}

/// The state of the documents of L3: a text root `t`, an XML fragment `prosemirror`, and a map `cells`.
fn extractor_state() -> Vec<u8> {
    let a = peer(1);
    changes(&a, |doc| {
        let mut text = doc.get_or_create_text("t")?;
        text.insert(0, "Hello world")?;
        text.format(6, 5, TextAttributes::from([("bold".to_string(), Any::True)]))?;
        text.insert_embed(11, Any::True)?;

        let mut fragment = doc.get_or_create_xml_fragment("prosemirror")?;
        let mut heading = doc.create_xml_element("heading")?;
        let mut title = doc.create_xml_text()?;
        title.insert(0, "Title")?;
        heading.push(Value::XMLText(title))?;
        fragment.push(Value::XMLElement(heading))?;
        let mut paragraph = doc.create_xml_element("paragraph")?;
        let mut two = doc.create_xml_text()?;
        two.insert(0, "two")?;
        paragraph.push(Value::XMLText(two))?;
        paragraph.push(Value::XMLElement(doc.create_xml_element("hardbreak")?))?;
        let mut lines = doc.create_xml_text()?;
        lines.insert(0, "lines")?;
        paragraph.push(Value::XMLText(lines))?;
        fragment.push(Value::XMLElement(paragraph))?;
        let mut list = doc.create_xml_element("bulletlist")?;
        let mut item = doc.create_xml_element("listitem")?;
        let mut inner = doc.create_xml_element("paragraph")?;
        let mut item_text = doc.create_xml_text()?;
        item_text.insert(0, "item")?;
        inner.push(Value::XMLText(item_text))?;
        item.push(Value::XMLElement(inner))?;
        list.push(Value::XMLElement(item))?;
        fragment.push(Value::XMLElement(list))?;

        let mut cells = doc.get_or_create_map("cells")?;
        let mut beta = doc.create_text()?;
        beta.insert(0, "beta")?;
        cells.insert("b".to_string(), Value::Text(beta))?;
        let mut alpha = doc.create_text()?;
        alpha.insert(0, "alpha")?;
        cells.insert("a".to_string(), Value::Text(alpha))?;
        cells.insert("c".to_string(), string_value("not a text"))
    })
}

fn extractor(text: &str) -> Extractor {
    must(Extractor::parse(text))
}

/// L3: each extractor gives the exact text of its root: `text:` the characters (no embed), `xmlFragment:` the text
/// nodes with a newline after each block element, `map:` each `Y.Text` value, keys sorted, one line each. Also the
/// tinycld fixtures of S7 (JavaScript Yjs). A missing root gives no text; a poisoned document gives `Poisoned`.
#[test]
fn each_extractor() {
    let doc = ok(YDoc::load(SERVER_CLIENT_ID, Some(&extractor_state()), &[]));
    assert_eq!(ok(extract_text(&doc, &extractor("text:t"))), "Hello world");
    assert_eq!(ok(extract_text(&doc, &extractor("xmlFragment:prosemirror"))), "Title\ntwo\nlines\nitem");
    assert_eq!(ok(extract_text(&doc, &extractor("map:cells"))), "alpha\nbeta");
    assert_eq!(ok(extract_text(&doc, &extractor("text:missing"))), "");

    let text = ok(YDoc::load(SERVER_CLIENT_ID, Some(include_bytes!("fixtures/s7-text.state")), &[]));
    assert_eq!(
        ok(extract_text(&text, &extractor("xmlFragment:prosemirror"))),
        "Quarterly plan ✓ 😀\nShip the first draft, see the notes and size.\ntwo\nlines"
    );
    let boards = ok(YDoc::load(SERVER_CLIENT_ID, Some(include_bytes!("fixtures/s7-boards.state")), &[]));
    assert_eq!(ok(extract_text(&boards, &extractor("xmlFragment:card:c1"))), "Fix the login page today");

    let poisoned = ok(YDoc::load(SERVER_CLIENT_ID, Some(&extractor_state()), &[]));
    assert!(matches!(poisoned.apply(&[0xff; 12]), Err(DocError::InvalidUpdate)));
    assert!(matches!(extract_text(&poisoned, &extractor("text:t")), Err(DocError::Poisoned)));
}

/// L4: S7's restore on the generic restore. A version with an XML fragment and a map; later edits on two peers, one
/// of them offline; the restore applied on the server. After the sync both peers and the server have the version's
/// content: the offline insert was in the paragraph that the restore deleted, and the restore's map key has the
/// higher client id.
#[test]
fn restore_converges_on_two_peers() {
    let a = peer(1);
    let base = changes(&a, |doc| {
        push_paragraph(doc, "prosemirror", "Hello")?;
        doc.get_or_create_map("meta")?.insert("title".to_string(), string_value("One"))
    });
    let server = YDoc::new(SERVER_CLIENT_ID);
    ok(server.apply(&base));
    let version = ok(YDoc::load(SERVER_CLIENT_ID + 1, Some(&state_of(&server)), &[]));

    let later = changes(&a, |doc| {
        paragraph_text(doc).insert(5, " world")?;
        doc.get_or_create_map("meta")?.insert("title".to_string(), string_value("Two"))
    });
    ok(server.apply(&later));
    let b = peer(2);
    apply(&b, &state_of(&server));
    changes(&b, |doc| {
        paragraph_text(doc).insert(0, "!")?;
        doc.get_or_create_map("meta")?.insert("title".to_string(), string_value("Three"))
    });

    let restore = ok(restore_update(&server, &version));
    ok(server.apply_server_edit(&restore));
    apply(&a, &diff_for(&server, &a));
    ok(server.apply(&diff_from(&b, &server)));
    apply(&b, &diff_for(&server, &b));
    apply(&a, &diff_for(&server, &a));

    for doc in [&a, &b, &reader(&state_of(&server))] {
        assert_eq!(xml_of(doc, "prosemirror"), "<paragraph>Hello</paragraph>");
        assert_eq!(map_string(doc, "meta", "title").as_deref(), Some("One"));
    }
}

/// The roots that `edit` changes in a document that holds `state` (a copy, with a client id of its own).
fn roots_of(state: &[u8], edit: &ServerEdit) -> BTreeSet<String> {
    let copy = ok(YDoc::load(SERVER_CLIENT_ID + 50, Some(state), &[]));
    applied(&copy, edit.bytes())
}

/// L5: an offline edit inside a root that the restore keeps stays: a root that the version does not have (`notes`),
/// and a root whose content is equal in the two documents (`meta`). The restore's update has no block and no delete in
/// either root. The twins: a text equal but for a format attribute of one run, and an XML element with another
/// attribute value, are restored.
#[test]
fn restore_keeps_offline_edits_of_kept_content() {
    let a = peer(1);
    let base = changes(&a, |doc| {
        doc.get_or_create_text("t")?.insert(0, "v")?;
        doc.get_or_create_map("meta")?.insert("title".to_string(), string_value("One"))
    });
    let server = YDoc::new(SERVER_CLIENT_ID);
    ok(server.apply(&base));
    let version = ok(YDoc::load(SERVER_CLIENT_ID + 1, Some(&state_of(&server)), &[]));

    let later = changes(&a, |doc| {
        let mut text = doc.get_or_create_text("t")?;
        text.remove(0, 1)?;
        text.insert(0, "w")?;
        doc.get_or_create_map("notes")?.insert("x".to_string(), string_value("1"))
    });
    ok(server.apply(&later));
    let b = peer(2);
    apply(&b, &state_of(&server));
    changes(&b, |doc| {
        doc.get_or_create_map("notes")?.insert("y".to_string(), string_value("2"))?;
        doc.get_or_create_map("meta")?.insert("extra".to_string(), string_value("x"))
    });

    let before = state_of(&server);
    let restore = ok(restore_update(&server, &version));
    assert_eq!(roots_of(&before, &restore), names(&["t"]));
    ok(server.apply_server_edit(&restore));
    ok(server.apply(&diff_from(&b, &server)));
    apply(&b, &diff_for(&server, &b));
    apply(&a, &diff_for(&server, &a));
    for doc in [&a, &b] {
        assert_eq!(text_of(doc, "t"), "v");
        assert_eq!(map_keys(doc, "notes"), ["x", "y"]);
        assert_eq!(map_keys(doc, "meta"), ["extra", "title"]);
        assert_eq!(map_string(doc, "meta", "title").as_deref(), Some("One"));
    }

    // The twin: `B` is bold in the version and not in the current document (same characters).
    let bold = TextAttributes::from([("bold".to_string(), Any::True)]);
    let c = peer(3);
    let formatted = changes(&c, |doc| {
        let mut text = doc.get_or_create_text("t")?;
        text.insert(0, "AB")?;
        text.format(1, 1, bold.clone())
    });
    let server = ok(YDoc::load(SERVER_CLIENT_ID, Some(&formatted), &[]));
    let version = ok(YDoc::load(SERVER_CLIENT_ID + 1, Some(&formatted), &[]));
    ok(server
        .apply(&changes(&c, |doc| doc.get_or_create_text("t")?.format(1, 1, TextAttributes::from([("bold".to_string(), Any::Null)])))));
    assert_ne!(delta_of(&reader(&state_of(&server)), "t"), delta_of(&reader(&formatted), "t"));
    let before = state_of(&server);
    let restore = ok(restore_update(&server, &version));
    assert_eq!(roots_of(&before, &restore), names(&["t"]));
    ok(server.apply_server_edit(&restore));
    assert_eq!(delta_of(&reader(&state_of(&server)), "t"), delta_of(&reader(&formatted), "t"));

    // The twin: the attribute `textAlign` of the paragraph is `left` in the version and `right` now.
    let d = peer(4);
    let left = changes(&d, |doc| {
        push_paragraph(doc, "prosemirror", "text")?;
        let Some(Value::XMLElement(mut paragraph)) = doc.get_or_create_xml_fragment("prosemirror")?.get(0) else { panic!("no paragraph") };
        paragraph.set_attribute("textAlign", string_value("left"))
    });
    let server = ok(YDoc::load(SERVER_CLIENT_ID, Some(&left), &[]));
    let version = ok(YDoc::load(SERVER_CLIENT_ID + 1, Some(&left), &[]));
    ok(server.apply(&changes(&d, |doc| {
        let Some(Value::XMLElement(mut paragraph)) = doc.get_or_create_xml_fragment("prosemirror")?.get(0) else { panic!("no paragraph") };
        paragraph.set_attribute("textAlign", string_value("right"))
    })));
    let before = state_of(&server);
    let restore = ok(restore_update(&server, &version));
    assert_eq!(roots_of(&before, &restore), names(&["prosemirror"]));
    ok(server.apply_server_edit(&restore));
    assert_eq!(xml_of(&reader(&state_of(&server)), "prosemirror"), r#"<paragraph textAlign="left">text</paragraph>"#);
}

/// L6: each server client id is in the server range, the same database id gives the same id, and two database ids
/// give two ids.
#[test]
fn the_server_client_id_is_in_the_server_range() {
    let ids = [0, 1, 1 << 32, 1 << 53, u64::MAX, 12_345, 987_654_321];
    let results: Vec<u64> = ids.iter().map(|id| server_client_id(*id)).collect();
    assert!(!results.is_empty());
    for (id, result) in ids.iter().zip(&results) {
        assert!((SERVER_ID_MIN..SERVER_ID_END).contains(result), "{id}: {result}");
        assert_eq!(server_client_id(*id), *result, "{id}");
    }
    assert_eq!(server_client_id(5), (1 << 32) + 5);
    assert_ne!(server_client_id(12_345), server_client_id(987_654_321));
}

/// L7: the blocks of `restore_update` have the client id of `current`.
#[test]
fn restore_writes_with_the_client_id_of_the_doc() {
    let a = peer(1);
    let base = changes(&a, |doc| doc.get_or_create_text("t")?.insert(0, "old"));
    let current_id = SERVER_CLIENT_ID + 9;
    let current = YDoc::new(current_id);
    ok(current.apply(&base));
    let version = ok(YDoc::load(SERVER_CLIENT_ID, Some(&base), &[]));
    ok(current.apply(&changes(&a, |doc| doc.get_or_create_text("t")?.insert(3, " and new"))));

    let restore = ok(restore_update(&current, &version));
    let scan = ok(scan(restore.bytes()));
    assert!(!scan.groups.is_empty(), "the restore wrote no block");
    for (client, _, _) in &scan.groups {
        assert_eq!(*client, current_id);
    }
    assert_eq!(current.client_id(), current_id);
}

/// An Update V1, written byte by byte: each group (client, clock, structs), then the delete set.
fn wire(groups: &[(u64, u64, Vec<Vec<u8>>)], deletes: &[(u64, Vec<(u64, u64)>)]) -> Vec<u8> {
    let mut out = Vec::new();
    var_uint(len(groups), &mut out);
    for (client, clock, structs) in groups {
        var_uint(len(structs), &mut out);
        var_uint(*client, &mut out);
        var_uint(*clock, &mut out);
        for one in structs {
            out.extend_from_slice(one);
        }
    }
    var_uint(len(deletes), &mut out);
    for (client, ranges) in deletes {
        var_uint(*client, &mut out);
        var_uint(len(ranges), &mut out);
        for (clock, length) in ranges {
            var_uint(*clock, &mut out);
            var_uint(*length, &mut out);
        }
    }
    out
}

fn string(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    var_string(text, &mut out);
    out
}

fn uint(value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    var_uint(value, &mut out);
    out
}

/// Concatenates byte parts.
fn join(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// An item of content kind `kind` whose parent is the root `root`.
fn at_root(kind: u8, root: &str, content: &[u8]) -> Vec<u8> {
    join(&[&[kind], &uint(1), &string(root), content])
}

/// An item of content kind `kind` at the key `key` of the root `root` (bit 0x20 and the parentSub string).
fn at_key(kind: u8, root: &str, key: &str, content: &[u8]) -> Vec<u8> {
    join(&[&[kind | 0x20], &uint(1), &string(root), &string(key), content])
}

/// An item with an origin (bit 0x80).
fn after(kind: u8, origin: (u64, u64), content: &[u8]) -> Vec<u8> {
    join(&[&[kind | 0x80], &uint(origin.0), &uint(origin.1), content])
}

/// An item with a right origin (bit 0x40).
fn before(kind: u8, right: (u64, u64), content: &[u8]) -> Vec<u8> {
    join(&[&[kind | 0x40], &uint(right.0), &uint(right.1), content])
}

/// An item whose parent is the item `parent` (parentInfo 0), with a parentSub when `key` is set.
fn in_parent(kind: u8, parent: (u64, u64), key: Option<&str>, content: &[u8]) -> Vec<u8> {
    match key {
        Some(key) => join(&[&[kind | 0x20], &uint(0), &uint(parent.0), &uint(parent.1), &string(key), content]),
        None => join(&[&[kind], &uint(0), &uint(parent.0), &uint(parent.1), content]),
    }
}

fn gc(length: u64) -> Vec<u8> {
    join(&[&[0], &uint(length)])
}

fn skip(length: u64) -> Vec<u8> {
    join(&[&[10], &uint(length)])
}

/// One string item of client `client` at clock 0 in the text root `t`.
fn text_item(client: u64, text: &str) -> Vec<u8> {
    wire(&[(client, 0, vec![at_root(4, "t", &string(text))])], &[])
}

/// L8: `has_new_blocks_of` reads the raw scan: a block of X that the document does not hold gives true; a block of
/// another id, the same block when the document holds it already, and an update that only deletes an item of X give
/// false.
#[test]
fn has_new_blocks_of_reads_the_raw_scan() {
    let x = SERVER_CLIENT_ID;
    let empty = ok(YDoc::new(x).state_vector());
    let new_block = ok(scan(&text_item(x, "x")));
    assert!(ok(has_new_blocks_of(&empty, &new_block, x)));
    assert!(!ok(has_new_blocks_of(&empty, &ok(scan(&text_item(7, "x"))), x)));

    let held = ok(YDoc::load(x, Some(&text_item(x, "x")), &[]));
    let held_vector = ok(held.state_vector());
    assert!(!ok(has_new_blocks_of(&held_vector, &new_block, x)), "a duplicate is not a new block");
    assert!(ok(has_new_blocks_of(&held_vector, &ok(scan(&text_item(x, "xy"))), x)), "the block reaches past the state");
    let delete = ok(scan(&wire(&[], &[(x, vec![(0, 1)])])));
    assert!(!ok(has_new_blocks_of(&held_vector, &delete, x)));
    assert!(matches!(has_new_blocks_of(&[0xff; 12], &new_block, x), Err(DocError::InvalidUpdate)));
}

/// A client id at 2^53 or more: X + 2^53, X a server id.
const OVER: u64 = SERVER_CLIENT_ID + (1 << 53);

/// The highest client id that JavaScript Yjs reads exactly.
const TOP: u64 = (1 << 53) - 1;

/// The five places of a client id, each holding `id`: a group, an origin, a right origin, a parent id, a delete set.
fn id_places(id: u64) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("group", text_item(id, "x")),
        ("origin", wire(&[(7, 0, vec![after(4, (id, 0), &string("x"))])], &[])),
        ("right origin", wire(&[(7, 0, vec![before(4, (id, 0), &string("x"))])], &[])),
        ("parent id", wire(&[(7, 0, vec![in_parent(4, (id, 0), None, &string("x"))])], &[])),
        ("delete set", wire(&[], &[(id, vec![(0, 1)])])),
    ]
}

/// L9: a client id of 2^53 or more in each of the five places is `invalid_update` from the scan, with no engine
/// decode before it. The pass twins: the value 2^53 - 1 in each place scans. For a group and a delete set the scan
/// gives the full value; `UpdateScan` keeps no origin or parent id, so for those three places the twin shows only that
/// the scan accepts the value.
#[test]
fn a_client_id_of_2_pow_53_or_more_is_refused_before_any_engine_decode() {
    let refused = id_places(OVER);
    assert_eq!(refused.len(), 5);
    for (place, update) in &refused {
        assert!(matches!(scan(update), Err(DocError::InvalidUpdate)), "{place}");
    }
    for (place, update) in id_places(TOP) {
        let scan = scan(&update).unwrap_or_else(|e| panic!("{place}: {e}"));
        match place {
            "group" => assert_eq!(scan.groups, [(TOP, 0, 1)]),
            "delete set" => assert_eq!(scan.deletes, [(TOP, vec![(0, 1)])]),
            _ => assert_eq!(scan.groups, [(7, 0, 1)], "{place}"),
        }
    }
}

/// Client to its runs of clocks (start, end), sorted and merged.
type Ranges = BTreeMap<u64, Vec<(u64, u64)>>;

fn merged(entries: impl IntoIterator<Item = (u64, u64, u64)>) -> Ranges {
    let mut by_client: Ranges = BTreeMap::new();
    for (client, start, end) in entries {
        if start < end {
            by_client.entry(client).or_default().push((start, end));
        }
    }
    for ranges in by_client.values_mut() {
        ranges.sort_unstable();
        let mut out: Vec<(u64, u64)> = Vec::new();
        for (start, end) in ranges.drain(..) {
            match out.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => out.push((start, end)),
            }
        }
        *ranges = out;
    }
    by_client
}

/// The blocks and the deletes that the scan found, as ranges.
fn scan_view(scan: &UpdateScan) -> (Ranges, Ranges) {
    let blocks = merged(scan.groups.iter().copied());
    let deletes =
        merged(scan.deletes.iter().flat_map(|(client, ranges)| ranges.iter().map(|(clock, length)| (*client, *clock, clock + length))));
    (blocks, deletes)
}

fn set_view(set: &DeleteSet) -> Ranges {
    merged(set.iter().flat_map(|(client, ranges)| ranges.into_iter().map(|range| (*client, range.start, range.end))))
}

/// The blocks and the deletes that the engine decoded from `update` (y-octo's `IncomingUpdate` of the commit), as
/// ranges. `doc` is the peer that applies it.
fn engine_view(doc: &Doc, update: &[u8]) -> (Ranges, Ranges) {
    let seen: Arc<Mutex<Option<IncomingUpdate>>> = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&seen);
    let subscription = doc.subscribe(move |event| {
        if let Some(incoming) = &event.incoming {
            *sink.lock().unwrap_or_else(PoisonError::into_inner) = Some(incoming.clone());
        }
    });
    must(doc.apply_update_from_binary_v1_with_origin_and_limits(update, None::<Origin>, &PRODUCTION_READ_LIMITS));
    drop(subscription);
    let incoming = seen.lock().unwrap_or_else(PoisonError::into_inner).take().unwrap_or_else(|| panic!("no commit of {update:?}"));
    (set_view(&incoming.structs), set_view(&incoming.delete_set))
}

/// Asserts that the scan and the engine agree on `update`, applied to `doc`.
fn assert_agrees(name: &str, doc: &Doc, update: &[u8]) {
    let scan = scan(update).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(!scan.groups.is_empty() || !scan.deletes.is_empty(), "{name}: an empty update");
    assert_eq!(scan_view(&scan), engine_view(doc, update), "{name}");
}

/// The frames of an S7 `.updates` file: each a u32 little-endian length, then the bytes.
fn unframe(mut bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while let Some((head, rest)) = bytes.split_first_chunk::<4>() {
        let size = must(usize::try_from(u32::from_le_bytes(*head)));
        let (frame, after) = rest.split_at(size);
        out.push(frame.to_vec());
        bytes = after;
    }
    assert!(bytes.is_empty(), "a short frame");
    out
}

/// Each Any tag of the grammar, in one list.
fn each_any() -> Vec<u8> {
    let mut values = vec![127, 126, 125];
    var_int(-5, &mut values);
    values.push(124);
    values.extend_from_slice(&1.5_f32.to_be_bytes());
    values.push(123);
    values.extend_from_slice(&2.25_f64.to_be_bytes());
    values.push(122);
    values.extend_from_slice(&(-7_i64).to_be_bytes());
    values.extend_from_slice(&[121, 120, 119]);
    var_string("s", &mut values);
    values.extend_from_slice(&[118, 1]);
    var_string("k", &mut values);
    values.extend_from_slice(&[117, 2, 126, 118, 0, 116, 2, 1, 2]);
    // 11 values: the map holds the array, the buffer is the last value.
    join(&[&uint(11), &values])
}

/// Hand-made updates, one for each struct kind, content kind, type ref and item form that the grammar accepts.
fn wire_kinds() -> Vec<(&'static str, Vec<u8>)> {
    let types = [0_u8, 1, 2, 4, 6].iter().map(|kind| at_key(7, "m", &format!("type{kind}"), &[*kind])).chain([at_key(
        7,
        "m",
        "element",
        &join(&[&[3], &string("p")]),
    )]);
    vec![
        ("string with a surrogate pair", text_item(7, "a😀")),
        ("deleted", wire(&[(7, 0, vec![at_root(1, "t", &uint(2))])], &[])),
        ("binary", wire(&[(7, 0, vec![at_key(3, "m", "b", &join(&[&uint(3), &[1, 2, 3]]))])], &[])),
        ("embed", wire(&[(7, 0, vec![at_root(5, "t", &string(r#"{"w":3}"#))])], &[])),
        ("format", wire(&[(7, 0, vec![at_root(6, "t", &join(&[&string("bold"), &string("true")])), at_root(4, "t", &string("b"))])], &[])),
        ("type refs", wire(&[(7, 0, types.collect())], &[])),
        ("each any", wire(&[(7, 0, vec![at_root(8, "a", &each_any())])], &[])),
        ("doc", wire(&[(7, 0, vec![at_key(9, "m", "sub", &join(&[&string("guid-1"), &[118, 0]]))])], &[])),
        ("origin", wire(&[(7, 0, vec![at_root(4, "t", &string("ab")), after(4, (7, 1), &string("c"))])], &[])),
        ("right origin", wire(&[(7, 0, vec![at_root(4, "t", &string("ab")), before(4, (7, 0), &string("c"))])], &[])),
        ("parent id with a key", wire(&[(7, 0, vec![at_key(7, "m", "inner", &[1]), in_parent(8, (7, 0), Some("k"), &[1, 120])])], &[])),
        ("parent id", wire(&[(7, 0, vec![at_root(7, "list", &[0]), in_parent(8, (7, 0), None, &[1, 121])])], &[])),
        ("a key set twice", wire(&[(7, 0, vec![at_key(8, "m", "k", &[1, 120]), vec![8 | 0x80 | 0x20, 7, 0, 1, 121]])], &[])),
        ("gc", wire(&[(7, 0, vec![gc(3), at_root(4, "t", &string("x"))])], &[])),
        ("skip", wire(&[(7, 0, vec![at_root(4, "t", &string("ab")), skip(3), at_root(4, "t", &string("c"))])], &[])),
        ("delete set", wire(&[(7, 0, vec![at_root(4, "t", &string("abc"))])], &[(7, vec![(0, 1), (2, 1)])])),
        ("two clients", wire(&[(7, 0, vec![at_root(4, "t", &string("a"))]), (8, 0, vec![at_root(4, "u", &string("b"))])], &[])),
    ]
}

/// The frames of `wire-kinds.bin`, made by `wire-kinds.mjs` with JavaScript Yjs 13.6.33: each struct kind, content
/// kind, type ref, Any tag and item form that the grammar accepts (`the_fixture_holds_each_wire_kind` counts them).
const WIRE_KINDS: &[u8] = include_bytes!("fixtures/wire-kinds.bin");

/// L10: the scan agrees with the engine. The blocks (with their end clocks) and the delete set of `scan_update` equal
/// what y-octo decodes, for the fixed updates of JavaScript Yjs (the record fixtures of Task 1, the tinycld fixtures
/// of S7 and `wire-kinds.bin`) and for hand-made updates of each kind that the grammar accepts. Each refused byte of the grammar is
/// `invalid_update`, with a pass twin where one exists.
#[test]
fn the_scan_agrees_with_the_engine() {
    for (name, update) in [("K7", K7_UPDATE), ("float32", FLOAT32_2_40_UPDATE), ("hello", HELLO_V1)] {
        assert_agrees(name, &peer(99), update);
    }
    let states: [(&str, &[u8]); 3] = [
        ("text state", include_bytes!("fixtures/s7-text.state")),
        ("calc state", include_bytes!("fixtures/s7-calc.state")),
        ("boards state", include_bytes!("fixtures/s7-boards.state")),
    ];
    for (name, state) in states {
        assert_agrees(name, &peer(99), state);
    }
    let updates: [(&str, &[u8]); 3] = [
        ("text updates", include_bytes!("fixtures/s7-text.updates")),
        ("calc updates", include_bytes!("fixtures/s7-calc.updates")),
        ("boards updates", include_bytes!("fixtures/s7-boards.updates")),
    ];
    for (name, framed) in updates {
        let doc = peer(99);
        let frames = unframe(framed);
        assert!(!frames.is_empty(), "{name}");
        for frame in frames {
            assert_agrees(name, &doc, &frame);
        }
    }
    let fixture = unframe(WIRE_KINDS);
    assert!(!fixture.is_empty());
    for frame in &fixture {
        assert_agrees("wire-kinds", &peer(99), frame);
    }
    let kinds = wire_kinds();
    assert!(!kinds.is_empty());
    for (name, update) in &kinds {
        assert_agrees(name, &peer(99), update);
    }
    // The clock length of a string is its length in UTF-16 code units: `a😀` is 3, not its 5 UTF-8 bytes.
    assert_eq!(ok(scan(&text_item(7, "a😀"))).groups, [(7, 0, 3)]);
    assert_eq!(ok(scan(&kinds[14].1)).groups, [(7, 0, 2), (7, 5, 6)], "a Skip holds no block");
    assert_eq!(ok(scan(&kinds[13].1)).structs, 2);

    for (name, update) in refused_wires() {
        assert!(matches!(scan(&update), Err(DocError::InvalidUpdate)), "{name}: {update:?}");
    }
    for (name, update) in passing_twins() {
        assert!(scan(&update).is_ok(), "{name}: {update:?}");
    }
}

/// One item of content kind `kind` in the root `t` with the bytes `content`, client 7, clock 0.
fn item(kind: u8, content: &[u8]) -> Vec<u8> {
    wire(&[(7, 0, vec![at_root(kind, "t", content)])], &[])
}

/// The refusals of L10, each with its name.
fn refused_wires() -> Vec<(&'static str, Vec<u8>)> {
    let mut over_u64 = vec![1, 1];
    over_u64.extend_from_slice(&[0xff; 10]);
    over_u64.push(1);
    let mut tenth_byte_over = vec![1, 1];
    tenth_byte_over.extend_from_slice(&[0xff; 9]);
    tenth_byte_over.push(2);
    let mut after_end = HELLO_V1.to_vec();
    after_end.push(0);
    let mut long_count = uint(1000);
    long_count.extend_from_slice(&[1, 7, 0]);
    vec![
        ("malformed", HELLO_V1[..HELLO_V1.len() - 3].to_vec()),
        ("invalid UTF-8", item(4, &[1, 0xff])),
        ("a count over the input", long_count),
        ("a struct count over the input", join(&[&uint(1), &uint(1000), &[7, 0, 0, 1]])),
        ("a varint of 11 bytes", over_u64),
        ("a varint over u64", tenth_byte_over),
        (
            "two groups of one client",
            wire(&[(7, 0, vec![at_root(4, "t", &string("a"))]), (7, 1, vec![at_root(4, "t", &string("b"))])], &[]),
        ),
        ("an end clock over 2^32 - 1", wire(&[(7, (1 << 32) - 1, vec![gc(2)])], &[])),
        ("an end clock of 2^32", wire(&[(7, (1 << 32) - 1, vec![gc(1)])], &[])),
        ("a delete end of 2^32", wire(&[], &[(7, vec![((1 << 32) - 1, 1)])])),
        ("JSON", item(2, &join(&[&uint(1), &string("1")]))),
        ("type ref 5", item(7, &join(&[&[5], &string("hook")]))),
        ("type ref 7", item(7, &[7])),
        ("type ref 9", item(7, &[9])),
        ("type ref 15", item(7, &[15])),
        ("content kind 11", item(11, &uint(1))),
        ("content kind 31", item(31, &uint(1))),
        ("info bit 0x10", item(4 | 0x10, &string("x"))),
        ("GC with a high bit", wire(&[(7, 0, vec![join(&[&[0x80], &uint(1)])])], &[])),
        ("Skip with a high bit", wire(&[(7, 0, vec![join(&[&[10 | 0x40], &uint(1)])])], &[])),
        ("parentInfo 2", wire(&[(7, 0, vec![join(&[&[4], &uint(2), &string("x")])])], &[])),
        ("GC of length 0", wire(&[(7, 0, vec![gc(0)])], &[])),
        ("Skip of length 0", wire(&[(7, 0, vec![skip(0)])], &[])),
        ("a clock of 2^32", wire(&[(7, 1 << 32, vec![gc(1)])], &[])),
        ("an origin clock of 2^32", wire(&[(7, 0, vec![after(4, (8, 1 << 32), &string("x"))])], &[])),
        ("a delete clock of 2^32", wire(&[], &[(7, vec![(1 << 32, 1)])])),
        ("Any tag 115", item(8, &[1, 115])),
        ("Any depth 129", item(8, &join(&[&[1], &nested_arrays(129)]))),
        ("bytes after the delete set", after_end),
    ]
}

/// The pass twins of the refusals of L10.
fn passing_twins() -> Vec<(&'static str, Vec<u8>)> {
    let mut ten_bytes = vec![1, 1];
    ten_bytes.extend_from_slice(&[0x80; 9]);
    ten_bytes.push(0);
    ten_bytes.extend_from_slice(&[0, 0, 1, 0]);
    vec![
        ("valid UTF-8", item(4, &string("é"))),
        ("a varint of 10 bytes", ten_bytes),
        ("an end clock of 2^32 - 1", wire(&[(7, (1 << 32) - 2, vec![gc(1)])], &[])),
        ("a delete end of 2^32 - 1", wire(&[], &[(7, vec![((1 << 32) - 2, 1)])])),
        ("type ref 3 with a tag", item(7, &join(&[&[3], &string("p")]))),
        ("Any tag 116", item(8, &[1, 116, 0])),
        ("Any depth 128", item(8, &join(&[&[1], &nested_arrays(128)]))),
        ("GC of length 1", wire(&[(7, 0, vec![gc(1)])], &[])),
    ]
}

/// The update of client 8 (a map root `m`): the key `f` with an `Any` float32 of 2^40 (tag 124, as JavaScript Yjs
/// writes it) and the key `w` with the varInt 2^40 (tag 125, a wide integer that patch (a) reads).
fn exact_numbers() -> Vec<u8> {
    let mut wide = vec![1, 125];
    var_int(1 << 40, &mut wide);
    wire(&[(8, 0, vec![at_key(8, "m", "f", &[1, 124, 0x53, 0x80, 0, 0]), at_key(8, "m", "w", &wide)])], &[])
}

fn map_value(doc: &Doc, key: &str) -> Any {
    match must(doc.get_or_create_map("m")).get(key) {
        Some(Value::Any(any)) => any,
        other => panic!("not a value at m.{key}: {other:?}"),
    }
}

/// L11: the restore keeps the exact `Any` of each value (ruling 26): a float32 of 2^40 stays a float32 (tag 124 with
/// its 4 bytes in the update), and a wide integer keeps the value that the engine reads (a float64 of 2^40). The twin:
/// a root whose values are equal stays out of the update.
#[test]
fn restore_keeps_the_exact_number_values() {
    let numbers = exact_numbers();
    let version = ok(YDoc::load(SERVER_CLIENT_ID + 1, Some(&numbers), &[]));
    let server = ok(YDoc::load(SERVER_CLIENT_ID, Some(&numbers), &[]));
    let a = peer(1);
    apply(&a, &numbers);
    ok(server.apply(&changes(&a, |doc| {
        let mut map = doc.get_or_create_map("m")?;
        map.insert("f".to_string(), Value::Any(Any::Integer(1)))?;
        map.insert("w".to_string(), Value::Any(Any::Integer(2)))
    })));

    let restore = ok(restore_update(&server, &version));
    assert!(restore.bytes().windows(5).any(|window| window == [124, 0x53, 0x80, 0, 0]), "{:?}", restore.bytes());
    ok(server.apply_server_edit(&restore));
    let restored = reader(&state_of(&server));
    assert_eq!(map_value(&restored, "f"), Any::Float32(2_f32.powi(40).into()));
    assert_eq!(map_value(&restored, "w"), Any::Float64(2_f64.powi(40).into()));

    // The twin: the map is equal, only the text root `t` differs.
    let b = peer(2);
    apply(&b, &numbers);
    let with_text = changes(&b, |doc| doc.get_or_create_text("t")?.insert(0, "v"));
    let log = [with_text];
    let version = ok(YDoc::load(SERVER_CLIENT_ID + 1, Some(&numbers), &log));
    let server = ok(YDoc::load(SERVER_CLIENT_ID, Some(&numbers), &log));
    ok(server.apply(&changes(&b, |doc| doc.get_or_create_text("t")?.insert(0, "x"))));
    let before = state_of(&server);
    let restore = ok(restore_update(&server, &version));
    assert_eq!(roots_of(&before, &restore), names(&["t"]));
}

/// L12: `has_new_deletes_of` reads the raw scan: a delete range of X that ends past the clock of X in the state vector
/// gives true. The pass twins: a range inside the state, a range that ends at the state (the last held item), a range
/// of another id past its state, and an update with no delete set give false.
#[test]
fn has_new_deletes_of_reads_the_raw_scan() {
    let x = SERVER_CLIENT_ID;
    let held = ok(YDoc::load(x, Some(&text_item(x, "xy")), &[]));
    let vector = ok(held.state_vector());
    let deletes = |ranges: Vec<(u64, u64)>| ok(scan(&wire(&[], &[(x, ranges)])));
    assert!(ok(has_new_deletes_of(&vector, &deletes(vec![(3, 2)]), x)));
    assert!(!ok(has_new_deletes_of(&vector, &deletes(vec![(0, 1)]), x)));
    assert!(!ok(has_new_deletes_of(&vector, &deletes(vec![(1, 1)]), x)), "the range ends at the state");
    assert!(ok(has_new_deletes_of(&vector, &deletes(vec![(1, 2)]), x)), "the range ends one past the state");
    let other = ok(scan(&wire(&[], &[(7, vec![(5, 1)])])));
    assert!(!ok(has_new_deletes_of(&vector, &other, x)));
    assert!(!ok(has_new_deletes_of(&vector, &ok(scan(&text_item(7, "z"))), x)));
    assert!(matches!(has_new_deletes_of(&[0xff; 12], &other, x), Err(DocError::InvalidUpdate)));
}

/// L13 (ruling 31 (e)): `current` is loaded from a state that holds blocks of its own client id (a map key and a
/// text). The version has the map with no key and another text. The restore succeeds, its blocks have the client id
/// of `current` and start at its next clock, a peer that holds the state shows it, and `apply_server_edit` of it on a
/// second load gives the version's content; one more server edit on that document then succeeds.
#[test]
fn restore_after_a_load_of_server_blocks_deletes_a_map_key() {
    let s = SERVER_CLIENT_ID;
    let source = peer(s);
    let state = changes(&source, |doc| {
        doc.get_or_create_map("m")?.insert("k".to_string(), Value::Any(Any::True))?;
        doc.get_or_create_text("t")?.insert(0, "hi")
    });
    let p = peer(9);
    apply(&p, &state);
    changes(&p, |doc| {
        let map = doc.get_or_create_map("m")?;
        // The transaction form of a delete (ruling 31 (e); clippy bans `Map::remove`).
        doc.transact_mut(None::<Origin>, |txn| {
            txn.map(&map)?.remove("k");
            Ok(())
        })?;
        let mut text = doc.get_or_create_text("t")?;
        text.remove(0, 2)?;
        text.insert(0, "other")
    });
    let version = ok(YDoc::load(77, Some(&must(p.encode_update_v1())), &[]));

    let current = ok(YDoc::load(s, Some(&state), &[]));
    let restore = ok(restore_update(&current, &version));
    let scan = ok(scan(restore.bytes()));
    assert_eq!(scan.groups.len(), 1, "{scan:?}");
    let (client, start, end) = scan.groups[0];
    assert_eq!((client, start), (current.client_id(), 3), "{scan:?}");
    assert!(end > start);

    let shown = reader(&state);
    apply(&shown, restore.bytes());
    assert!(map_keys(&shown, "m").is_empty());
    assert_eq!(text_of(&shown, "t"), "other");

    let second = ok(YDoc::load(s, Some(&state), &[]));
    ok(second.apply_server_edit(&restore));
    let restored = reader(&state_of(&second));
    assert!(map_keys(&restored, "m").is_empty());
    assert_eq!(text_of(&restored, "t"), "other");

    let back = ok(restore_update(&second, &ok(YDoc::load(78, Some(&state), &[]))));
    let back_scan = ok(scan_update(back.bytes(), &PRODUCTION_READ_LIMITS));
    assert_eq!(back_scan.groups.first().map(|group| (group.0, group.1)), Some((s, end)), "{back_scan:?}");
    ok(second.apply_server_edit(&back));
    let again = reader(&state_of(&second));
    assert_eq!(map_keys(&again, "m"), ["k"]);
    assert_eq!(text_of(&again, "t"), "hi");
}

/// An awareness update, written byte by byte: each entry (client id, clock, state JSON).
fn awareness_update(entries: &[(u64, u64, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    var_uint(len(entries), &mut out);
    for (id, clock, state) in entries {
        var_uint(*id, &mut out);
        var_uint(*clock, &mut out);
        var_string(state, &mut out);
    }
    out
}

/// The entries of an awareness update: client id to (clock, state).
fn entries_of(update: &[u8]) -> BTreeMap<u64, (u64, String)> {
    let mut decoded = y_octo::Awareness::new(u64::MAX);
    must(decoded.apply_update_v1(update));
    decoded.get_states().iter().map(|(id, state)| (*id, (state.clock(), state.content().to_string()))).collect()
}

fn entry(clock: u64, state: &str) -> (u64, String) {
    (clock, state.to_string())
}

/// W1: a connection changes only the awareness ids that it introduced; an update for another connection's id is
/// dropped, the rest of the update stays. The twin: the owner changes its own id.
#[test]
fn a_connection_changes_only_its_own_ids() {
    let mut awareness = Awareness::new();
    let sent = ok(awareness.apply_from(1, &awareness_update(&[(10, 1, "a")])));
    assert_eq!(entries_of(&sent), BTreeMap::from([(10, entry(1, "a"))]));

    let sent = ok(awareness.apply_from(2, &awareness_update(&[(10, 5, "evil"), (20, 1, "b")])));
    assert_eq!(entries_of(&sent), BTreeMap::from([(20, entry(1, "b"))]));
    assert_eq!(awareness.snapshot().map(|s| entries_of(&s)), Some(BTreeMap::from([(10, entry(1, "a")), (20, entry(1, "b"))])));

    let sent = ok(awareness.apply_from(1, &awareness_update(&[(10, 2, "a2")])));
    assert_eq!(entries_of(&sent), BTreeMap::from([(10, entry(2, "a2"))]));
    assert_eq!(awareness.snapshot().map(|s| entries_of(&s)), Some(BTreeMap::from([(10, entry(2, "a2")), (20, entry(1, "b"))])));

    assert!(matches!(awareness.apply_from(1, &[0xff; 3]), Err(DocError::InvalidUpdate)));
}

/// W2: the leave of a connection sets each of its ids to null with the clock + 1; a peer that applies it marks them
/// offline. The other connection's ids stay. A second leave, and the leave of a connection with no id, give nothing.
#[test]
fn leave_nulls_each_id_with_clock_plus_one() {
    let mut awareness = Awareness::new();
    let joined = ok(awareness.apply_from(1, &awareness_update(&[(10, 3, "a"), (11, 5, "b")])));
    ok(awareness.apply_from(2, &awareness_update(&[(20, 1, "c")])));
    let mut other = y_octo::Awareness::new(u64::MAX - 1);
    must(other.apply_update_v1(&joined));

    let leave = awareness.leave(1);
    assert_eq!(leave.as_deref().map(entries_of), Some(BTreeMap::from([(10, entry(4, "null")), (11, entry(6, "null"))])));
    must(other.apply_update_v1(leave.as_deref().unwrap_or_default()));
    assert!(other.get_states().values().all(y_octo::AwarenessState::is_deleted));
    assert_eq!(other.get_states().len(), 2);

    assert_eq!(awareness.snapshot().map(|s| entries_of(&s)), Some(BTreeMap::from([(20, entry(1, "c"))])));
    assert!(awareness.leave(1).is_none());
    assert!(awareness.leave(3).is_none());
    assert!(awareness.leave(2).is_some());
    assert!(awareness.snapshot().is_none());
}

/// The engine's decode of an update (the V1 decoder of y-octo-core), counted by kind: each struct kind, content kind,
/// type ref and Any tag, with the item headers and the embed spans.
#[derive(Default)]
struct Decoded {
    counts: BTreeMap<&'static str, usize>,
    items: Vec<ItemMetaCore>,
    embeds: Vec<Span>,
    clients: BTreeSet<u64>,
}

impl Decoded {
    fn add(&mut self, kind: &'static str) -> Result<(), CodecError> {
        *self.counts.entry(kind).or_default() += 1;
        Ok(())
    }
}

impl V1Sink for Decoded {
    fn core_validates_utf8(&self) -> bool {
        true
    }
    fn validate_utf8_early(&mut self, _slot: u8, _value: Span) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_decode_error(&mut self, _err: CodecError, _a: usize, _b: u64) {}
    fn record_client(&mut self, client: u64) -> Result<bool, CodecError> {
        Ok(self.clients.insert(client))
    }
    fn begin_client(&mut self, _client: u64, _count: usize) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_gc(&mut self, _id: WireId, _len: u64) -> Result<(), CodecError> {
        self.add("gc")
    }
    fn on_skip(&mut self, _id: WireId, _len: u64) -> Result<(), CodecError> {
        self.add("skip")
    }
    fn on_item(&mut self, _id: WireId, _len: u64, meta: ItemMetaCore) -> Result<(), CodecError> {
        self.items.push(meta);
        self.add("item")
    }
    fn on_deleted(&mut self, _len: u64) -> Result<(), CodecError> {
        self.add("deleted")
    }
    fn on_json_start(&mut self, _count: usize) -> Result<(), CodecError> {
        self.add("json")
    }
    fn on_json_value(&mut self, _value: Span) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_json_finish(&mut self) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_binary(&mut self, _value: Span) -> Result<(), CodecError> {
        self.add("binary")
    }
    fn on_string(&mut self, _value: Span) -> Result<(), CodecError> {
        self.add("string")
    }
    fn on_embed(&mut self, value: Span) -> Result<(), CodecError> {
        self.embeds.push(value);
        self.add("embed")
    }
    fn on_format(&mut self, _key: Span, _value: Span) -> Result<(), CodecError> {
        self.add("format")
    }
    fn on_type(&mut self, kind: u64, _tag: Option<Span>) -> Result<(), CodecError> {
        self.add(match kind {
            0 => "type array",
            1 => "type map",
            2 => "type text",
            3 => "type xml element",
            4 => "type xml fragment",
            6 => "type xml text",
            _ => "type other",
        })
    }
    fn on_any_content_start(&mut self, _count: usize) -> Result<(), CodecError> {
        self.add("any content")
    }
    fn on_any_content_value(&mut self) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_content_finish(&mut self) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_doc(&mut self, _guid: Span) -> Result<(), CodecError> {
        self.add("doc")
    }
    fn on_any_start(&mut self) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_undefined(&mut self) -> Result<(), CodecError> {
        self.add("any undefined")
    }
    fn on_any_null(&mut self) -> Result<(), CodecError> {
        self.add("any null")
    }
    fn on_any_i32(&mut self, _value: i32) -> Result<(), CodecError> {
        self.add("any integer")
    }
    fn on_any_f32_bits(&mut self, _bits: u32) -> Result<(), CodecError> {
        self.add("any float32")
    }
    fn on_any_f64_bits(&mut self, _bits: u64) -> Result<(), CodecError> {
        self.add("any float64")
    }
    fn on_any_i64_bits(&mut self, _bits: u64) -> Result<(), CodecError> {
        self.add("any bigint")
    }
    fn on_any_bool(&mut self, value: bool) -> Result<(), CodecError> {
        self.add(if value { "any true" } else { "any false" })
    }
    fn on_any_str(&mut self, _value: Span) -> Result<(), CodecError> {
        self.add("any string")
    }
    fn on_any_bytes(&mut self, _value: Span) -> Result<(), CodecError> {
        self.add("any buffer")
    }
    fn on_any_begin_object(&mut self, _count: usize) -> Result<(), CodecError> {
        self.add("any object")
    }
    fn on_any_object_key(&mut self, _key: Span) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_begin_array(&mut self, _count: usize) -> Result<(), CodecError> {
        self.add("any array")
    }
    fn on_any_end_container(&mut self) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_finish(&mut self, _range: Span) -> Result<(), CodecError> {
        Ok(())
    }
    fn begin_delete_client(&mut self, _client: u64, _count: usize) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_delete_range(&mut self, _client: u64, _start: u64, _end: u64) -> Result<(), CodecError> {
        self.add("delete range")
    }
}

/// The engine's decode of `update`.
fn decoded(update: &[u8]) -> Decoded {
    let mut sink = Decoded::default();
    decode_update_v1(update, &mut sink, &DecodeLimitsCore::default_update()).unwrap_or_else(|e| panic!("{e:?}"));
    sink
}

/// The item forms of the item `meta` of `update`.
fn item_forms(update: &[u8], meta: &ItemMetaCore) -> Vec<&'static str> {
    let mut forms = Vec::new();
    if meta.origin_left.is_some() {
        forms.push("origin");
    }
    if meta.origin_right.is_some() {
        forms.push("right origin");
    }
    match meta.parent {
        WireParentCore::Root(_) => forms.push("root parent"),
        WireParentCore::Item(_) => forms.push("parent id"),
        WireParentCore::Inherit => {}
    }
    if meta.parent_sub.is_some() {
        forms.push("parent sub");
    }
    let info = update.get(meta.raw_range.start).copied().unwrap_or_default();
    if meta.origin_left.is_some() && info & 0x20 != 0 {
        forms.push("key set twice");
    }
    forms
}

/// Each kind and item form that the fixture must hold (L10).
const EACH_KIND: [&str; 35] = [
    "gc",
    "skip",
    "item",
    "deleted",
    "binary",
    "string",
    "embed",
    "format",
    "type array",
    "type map",
    "type text",
    "type xml element",
    "type xml fragment",
    "type xml text",
    "any content",
    "doc",
    "any undefined",
    "any null",
    "any integer",
    "any float32",
    "any float64",
    "any bigint",
    "any false",
    "any true",
    "any string",
    "any object",
    "any array",
    "any buffer",
    "delete range",
    "origin",
    "right origin",
    "root parent",
    "parent id",
    "parent sub",
    "key set twice",
];

/// L10 (counts): the engine's decode of `wire-kinds.bin` (written by JavaScript Yjs) holds each struct kind, content
/// kind, type ref, Any tag and item form that the grammar accepts, at least once; it holds no JSON content, which the
/// grammar refuses. The counts come from the decode, not from names that the script writes.
#[test]
fn the_fixture_holds_each_wire_kind() {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for frame in unframe(WIRE_KINDS) {
        let decode = decoded(&frame);
        for (kind, count) in decode.counts {
            *counts.entry(kind).or_default() += count;
        }
        for meta in &decode.items {
            for form in item_forms(&frame, meta) {
                *counts.entry(form).or_default() += 1;
            }
        }
    }
    let missing: Vec<&str> = EACH_KIND.iter().copied().filter(|kind| counts.get(kind).is_none_or(|count| *count == 0)).collect();
    assert!(missing.is_empty(), "missing {missing:?} in {counts:?}");
    assert_eq!(counts.get("json"), None);
    assert_eq!(counts.get("type other"), None);
}

/// Read limits with small values, for the limit tests of the scan.
fn small_limits() -> ReadLimits {
    ReadLimits { max_structs: 4, max_clients: 2, max_collection_entries: 3, ..PRODUCTION_READ_LIMITS }
}

/// A group of `count` GC structs of length 1 of client `client`, at clock 0.
fn gcs(client: u64, count: usize) -> (u64, u64, Vec<Vec<u8>>) {
    (client, 0, vec![gc(1); count])
}

fn refused(result: &Result<UpdateScan, DocError>) -> bool {
    matches!(result, Err(DocError::InvalidUpdate))
}

/// I1: the scan keeps to the read limits that it gets, before it holds more than they allow: the structs of all
/// groups (`max_structs`), the groups and the delete-set clients (`max_clients`), and the delete ranges of all clients
/// (`max_collection_entries`). Each refusal has its pass twin at the limit.
#[test]
fn the_scan_keeps_to_the_read_limits() {
    let limits = small_limits();
    let at = |update: &[u8]| scan_update(update, &limits);

    assert!(at(&wire(&[gcs(7, 4)], &[])).is_ok(), "4 structs");
    assert!(refused(&at(&wire(&[gcs(7, 5)], &[]))), "5 structs");
    assert!(at(&wire(&[gcs(7, 2), gcs(8, 2)], &[])).is_ok(), "4 structs in two groups");
    assert!(refused(&at(&wire(&[gcs(7, 2), gcs(8, 3)], &[]))), "5 structs in two groups");

    assert!(refused(&at(&wire(&[gcs(7, 1), gcs(8, 1), gcs(9, 1)], &[]))), "3 groups");

    let ranges = |client: u64, count: u64| (client, (0..count).map(|index| (index * 2, 1)).collect::<Vec<_>>());
    assert!(at(&wire(&[], &[ranges(7, 1), ranges(8, 1)])).is_ok(), "2 delete clients");
    assert!(refused(&at(&wire(&[], &[ranges(7, 1), ranges(8, 1), ranges(9, 1)]))), "3 delete clients");
    assert!(at(&wire(&[], &[ranges(7, 3)])).is_ok(), "3 delete ranges");
    assert!(at(&wire(&[], &[ranges(7, 2), ranges(8, 1)])).is_ok(), "3 delete ranges of two clients");
    assert!(refused(&at(&wire(&[], &[ranges(7, 4)]))), "4 delete ranges");
    assert!(refused(&at(&wire(&[], &[ranges(7, 2), ranges(8, 2)]))), "4 delete ranges of two clients");

    let update = wire(&[gcs(7, 1)], &[]);
    let fits = ReadLimits { max_input_bytes: update.len(), ..limits.clone() };
    assert!(scan_update(&update, &fits).is_ok(), "the input at its limit");
    let short = ReadLimits { max_input_bytes: update.len() - 1, ..limits };
    assert!(refused(&scan_update(&update, &short)), "the input one byte over its limit");
}

/// M3: the read of a missing root creates no root, so it fixes no kind: a later update that makes the root an XML
/// fragment is read as one.
#[test]
fn the_read_of_a_missing_root_creates_nothing() {
    let doc = YDoc::new(SERVER_CLIENT_ID);
    assert_eq!(ok(extract_text(&doc, &extractor("text:x"))), "");
    ok(doc.apply(&changes(&peer(4), |peer_doc| push_paragraph(peer_doc, "x", "Hello"))));
    assert_eq!(ok(extract_text(&doc, &extractor("xmlFragment:x"))), "Hello");
}

/// I2: an update whose struct waits as pending (its origin is the next clock of another client) or whose delete range
/// waits as pending (it names items that the document does not hold) is reported: its roots are not known. The pass
/// twins: the same struct and delete with a held origin and a held range are applied and name the protected root.
#[test]
fn a_pending_update_is_reported() {
    let protected = vec!["clientAuthors".to_string()];
    let b = peer(5);
    let base = changes(&b, |doc| doc.get_or_create_map("clientAuthors")?.insert("1".to_string(), Value::Any(Any::True)));
    let fresh = || ok(YDoc::load(SERVER_CLIENT_ID, Some(&base), &[]));

    let waiting = ok(roots_apply(&fresh(), &wire(&[(9, 0, vec![after(8, (5, 1), &[1, 121])])], &[])));
    assert!(waiting.pending, "a struct after a missing clock");
    assert!(waiting.roots.is_empty(), "{:?}", waiting.roots);
    let held = ok(roots_apply(&fresh(), &wire(&[(9, 0, vec![after(8, (5, 0), &[1, 121])])], &[])));
    assert!(!held.pending, "a struct after a held clock");
    assert!(touches_protected(&held.roots, &protected), "{:?}", held.roots);

    let waiting = ok(roots_apply(&fresh(), &wire(&[], &[(5, vec![(1, 1)])])));
    assert!(waiting.pending, "a delete of a missing clock");
    let held = ok(roots_apply(&fresh(), &wire(&[], &[(5, vec![(0, 1)])])));
    assert!(!held.pending, "a delete of a held clock");
    assert_eq!(held.roots, names(&["clientAuthors"]));
}

/// I2-R1: `pending` reports only the pending content that this apply added. The document holds pending content from an
/// earlier apply (a struct after a missing clock); an honest update then gives no `pending` and names its root. Twin: a
/// second update with its own gap, on the same document, gives `pending`.
#[test]
fn pending_is_only_what_this_apply_added() {
    let b = peer(5);
    let base = changes(&b, |doc| doc.get_or_create_map("clientAuthors")?.insert("1".to_string(), Value::Any(Any::True)));
    let doc = ok(YDoc::load(SERVER_CLIENT_ID, Some(&base), &[]));
    // The origin (6, 0) never comes: the struct stays pending.
    assert!(ok(roots_apply(&doc, &wire(&[(9, 0, vec![after(8, (6, 0), &[1, 121])])], &[]))).pending);

    let honest = changes(&b, |peer_doc| peer_doc.get_or_create_text("t")?.insert(0, "x"));
    let result = ok(roots_apply(&doc, &honest));
    assert!(!result.pending, "an honest update after earlier pending content");
    assert_eq!(result.roots, names(&["t"]));

    assert!(ok(roots_apply(&doc, &wire(&[(10, 0, vec![after(8, (7, 0), &[1, 121])])], &[]))).pending, "a new gap");
    assert!(ok(roots_apply(&doc, &wire(&[], &[(7, vec![(0, 1)])]))).pending, "a delete of a missing clock");
}

/// Fix rounds 3 and 4, M3 and M-b: a `ScannedUpdate` holds its bytes with their own scan, made by `YDoc::scan` with
/// the document's own limits (the doc tests of `ScannedUpdate` show that no caller can pair bytes with another scan or
/// scan with other limits), and `delete_ranges` counts the ranges of all clients for the weight.
#[test]
fn a_scanned_update_holds_the_scan_of_its_bytes() {
    let update = wire(&[gcs(7, 3)], &[(7, vec![(0, 1), (2, 1)]), (8, vec![(5, 1)])]);
    let doc = YDoc::new(SERVER_CLIENT_ID);
    let scanned = ok(doc.scan(&update));
    assert_eq!(scanned.bytes(), update.as_slice());
    assert_eq!(scanned.scan(), &ok(scan(&update)));
    assert_eq!(scanned.scan().delete_ranges(), 3);
    assert_eq!(scanned.scan().structs, 3);
    let two_structs = YDoc::new_with_limits(1, ReadLimits { max_structs: 2, ..PRODUCTION_READ_LIMITS });
    assert!(matches!(two_structs.scan(&update), Err(DocError::InvalidUpdate)), "the scan has the document's limits");
}

/// I3: a connection introduces at most 8 awareness ids; the entries of more new ids are dropped (the lowest ids are
/// kept). The twins: the connection still changes its own ids at the limit, and another connection introduces its own.
#[test]
fn a_connection_has_at_most_8_ids() {
    let mut awareness = Awareness::new();
    let nine: Vec<(u64, u64, &str)> = (1..=9).map(|id| (id, 1, "x")).collect();
    let sent = ok(awareness.apply_from(1, &awareness_update(&nine)));
    let eight: BTreeMap<u64, (u64, String)> = (1..=8).map(|id| (id, entry(1, "x"))).collect();
    assert_eq!(entries_of(&sent), eight);
    assert!(ok(awareness.apply_from(1, &awareness_update(&[(10, 1, "y")]))).is_empty());

    let sent = ok(awareness.apply_from(1, &awareness_update(&[(3, 2, "z")])));
    assert_eq!(entries_of(&sent), BTreeMap::from([(3, entry(2, "z"))]));
    let sent = ok(awareness.apply_from(2, &awareness_update(&[(9, 1, "w")])));
    assert_eq!(entries_of(&sent), BTreeMap::from([(9, entry(1, "w"))]));
    assert_eq!(awareness.snapshot().map(|snapshot| entries_of(&snapshot).len()), Some(9));
    assert_eq!(awareness.leave(1).map(|leave| entries_of(&leave).len()), Some(8));
}

/// The snapshot in parts (plan 2d-3 Task 11): each part is at most the size given, the parts hold each live state once,
/// and no state that left. After a leave the room holds only the entries of the other connections (K10).
#[test]
fn a_snapshot_goes_in_parts() {
    let mut awareness = Awareness::new();
    let state = "s".repeat(100);
    for id in 1..=10u64 {
        ok(awareness.apply_from(id, &awareness_update(&[(id, 1, &state)])));
    }
    ok(awareness.apply_from(11, &awareness_update(&[(11, 1, "gone")])));
    assert_eq!(awareness.len(), 11);
    assert!(awareness.leave(11).is_some());
    assert_eq!(awareness.len(), 10, "the entry of a connection that left is not kept");
    let parts = awareness.snapshot_parts(350);
    assert!(parts.len() >= 4, "10 states of 100 bytes do not fit in fewer parts of 350 bytes: {}", parts.len());
    let mut all = BTreeMap::new();
    for part in &parts {
        assert!(part.len() <= 350, "a part of {} bytes", part.len());
        for (id, held) in entries_of(part) {
            assert!(all.insert(id, held).is_none(), "the state of {id} is in two parts");
        }
    }
    let expected: BTreeMap<u64, (u64, String)> = (1..=10).map(|id| (id, entry(1, &state))).collect();
    assert_eq!(all, expected);
    // The twin: a size that holds all gives one part, the same as the snapshot.
    let whole = awareness.snapshot_parts(1 << 20);
    assert_eq!(whole.len(), 1);
    assert_eq!(whole.first().map(|part| entries_of(part)), awareness.snapshot().map(|s| entries_of(&s)));
    assert!(Awareness::new().snapshot_parts(350).is_empty());
}

/// Ruling 49: a merge keeps the newest entry of each client id (a null entry at an equal clock wins), also a null
/// entry; its parts hold each id once. The twin: an older entry does not replace a newer one. A bad update changes
/// nothing.
#[test]
fn a_merge_keeps_the_newest_entry_of_each_id() {
    let mut merge = AwarenessMerge::new();
    for clock in 1..=10u64 {
        ok(merge.add(&awareness_update(&[(11, clock, &format!("s{clock}"))])));
    }
    ok(merge.add(&awareness_update(&[(12, 4, "b"), (13, 2, "c")])));
    ok(merge.add(&awareness_update(&[(12, 3, "older")])));
    ok(merge.add(&awareness_update(&[(13, 2, "null")])));
    assert!(matches!(merge.add(&[0xff; 3]), Err(DocError::InvalidUpdate)));
    assert_eq!(merge.len(), 3);
    let parts = merge.parts(1 << 20);
    assert_eq!(parts.len(), 1);
    let merged = parts.first().map_or_else(BTreeMap::new, |part| entries_of(part));
    assert_eq!(merged, BTreeMap::from([(11, entry(10, "s10")), (12, entry(4, "b")), (13, entry(2, "null"))]));
    let small = merge.parts(40);
    assert_eq!(small.len(), 3, "one entry for each part of 40 bytes");
    assert!(AwarenessMerge::new().parts(40).is_empty());
}

/// M1: the fields of `UpdateScan` are public, so a caller can build a range whose end is past `u64::MAX`; the check
/// does not overflow, and the range is past the state.
#[test]
fn a_delete_end_past_the_u64_range_is_new() {
    let scan = UpdateScan { deletes: vec![(7, vec![(u64::MAX, 2)])], ..UpdateScan::default() };
    assert!(ok(has_new_deletes_of(&[0], &scan, 7)));
    let held = UpdateScan { deletes: vec![(7, vec![(0, 0)])], ..UpdateScan::default() };
    assert!(!ok(has_new_deletes_of(&[0], &held, 7)));
}

/// The depth of the XML tree of C1. The extraction runs on a thread with a stack of `SMALL_STACK`: the old recursive
/// walk overflows that stack at this depth (fix round 2, M-b), so a small tree proves what a deep one did, in less time.
const DEPTH: u64 = 5_000;

/// The stack of the thread that reads the tree of C1: 128 KiB.
const SMALL_STACK: usize = 128 * 1024;

/// The levels of each update of the tree of C1. The engine charges the walk to the root of each new type (one step a
/// level) to the integration step budget of the update; a client can send a tree in many updates, each in the budget.
const LEVELS_PER_UPDATE: u64 = 250;

/// An XML fragment `prosemirror` with `DEPTH` nested elements and the text `deep` in the last one, as a list of
/// updates of `LEVELS_PER_UPDATE` levels, written in a loop.
fn deep_xml() -> Vec<Vec<u8>> {
    let element = join(&[&[3], &string("p")]);
    let mut updates = Vec::new();
    let mut start = 0;
    while start < DEPTH {
        let end = (start + LEVELS_PER_UPDATE).min(DEPTH);
        let mut structs = Vec::new();
        for clock in start..end {
            structs.push(if clock == 0 { at_root(7, "prosemirror", &element) } else { in_parent(7, (7, clock - 1), None, &element) });
        }
        if end == DEPTH {
            structs.push(in_parent(7, (7, DEPTH - 1), None, &[6]));
            structs.push(in_parent(4, (7, DEPTH), None, &string("deep")));
        }
        updates.push(wire(&[(7, start, structs)], &[]));
        start = end;
    }
    updates
}

/// C1: an XML tree 5,000 levels deep is read on a thread with a 128 KiB stack. The text extraction walks it with no
/// recursion and gives its text (the small stack also shows that y-octo's `iter` and `to_delta` do not recurse by
/// depth); the restore, on the main thread, refuses it (it copies types to a depth of 128 only).
#[test]
fn a_deep_xml_tree_is_read_with_no_recursion() {
    let tree = deep_xml();
    assert_eq!(len(&tree), DEPTH / LEVELS_PER_UPDATE);
    for update in &tree {
        assert!(scan(update).is_ok());
    }
    let doc = ok(YDoc::load(SERVER_CLIENT_ID + 1, None, &tree));
    let text = std::thread::scope(|scope| {
        let reader = ferrobase_spawn::thread("deep-xml")
            .stack_size(SMALL_STACK)
            .spawn_scoped(scope, || extract_text(&doc, &extractor("xmlFragment:prosemirror")))
            .unwrap_or_else(|e| panic!("{e}"));
        reader.join().unwrap_or_else(|_| panic!("the reader thread panicked"))
    });
    assert_eq!(ok(text), "deep");
    assert!(matches!(restore_update(&YDoc::new(SERVER_CLIENT_ID), &doc), Err(DocError::InvalidUpdate)));
}

/// The bytes of each embed of `update`, in wire order.
fn embed_bytes(update: &[u8]) -> Vec<Vec<u8>> {
    decoded(update).embeds.iter().map(|span| update[span.start..span.end].to_vec()).collect()
}

/// M2: a text root that holds only embeds (text of images only) is restored as a text: the update writes each embed
/// as an embed (content kind 5) with the version's bytes, and no `Any` content.
#[test]
fn restore_keeps_an_embed_only_text() {
    let c = peer(3);
    let embeds = changes(&c, |doc| {
        let mut text = doc.get_or_create_text("t")?;
        text.insert_embed(0, Any::String("img-a".to_string()))?;
        text.insert_embed(1, Any::Integer(7))
    });
    let version = ok(YDoc::load(SERVER_CLIENT_ID + 1, Some(&embeds), &[]));
    let server = ok(YDoc::load(SERVER_CLIENT_ID, Some(&embeds), &[]));
    ok(server.apply(&changes(&c, |doc| {
        let mut text = doc.get_or_create_text("t")?;
        text.remove(0, 2)?;
        text.insert_embed(0, Any::True)
    })));

    let restore = ok(restore_update(&server, &version));
    let written = decoded(restore.bytes());
    assert_eq!(written.counts.get("any content"), None, "{:?}", written.counts);
    let expected = embed_bytes(&embeds);
    assert_eq!(expected.len(), 2);
    assert_eq!(embed_bytes(restore.bytes()), expected);
    ok(server.apply_server_edit(&restore));
    assert_eq!(delta_of(&reader(&state_of(&server)), "t"), delta_of(&reader(&embeds), "t"));
}
