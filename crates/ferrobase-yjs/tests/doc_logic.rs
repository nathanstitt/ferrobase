//! Task 7: the document logic of a room. The roots that an update changes (L1, L2), the text of a root (L3), the
//! generic restore (L4, L5, L7, L11, L13), the server client id and the raw wire checks of an update (L6, L8, L9, L10,
//! L12), and awareness with a leave (W1, W2). All documents have fixed client ids.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use ferrobase_data::Extractor;
use ferrobase_yjs::{
    Awareness, DocError, PRODUCTION_READ_LIMITS, SERVER_ID_END, SERVER_ID_MIN, ServerEdit, UpdateScan, YDoc, apply_with_roots,
    extract_text, has_new_blocks_of, has_new_deletes_of, restore_update, scan_update, server_client_id, touches_protected,
};
use y_octo::{Any, DeleteSet, Doc, IncomingUpdate, JwstCodecResult, Origin, StateVector, TextAttributes, TextDeltaOp, Value, XMLText};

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
    assert_eq!(ok(apply_with_roots(&server, &first)), names(&["clientAuthors", "meta", "prosemirror"]));

    let nested = changes(&a, |_| paragraph_text(&a).insert(2, "!"));
    assert_eq!(ok(apply_with_roots(&server, &nested)), names(&["prosemirror"]));

    let delete = changes(&a, |_| paragraph_text(&a).remove(0, 1));
    assert_eq!(ok(apply_with_roots(&server, &delete)), names(&["prosemirror"]));

    let in_map = changes(&a, |doc| {
        let Some(Value::Map(mut inner)) = doc.get_or_create_map("meta")?.get("inner") else { panic!("no inner map") };
        inner.insert("k".to_string(), Value::Any(Any::True))
    });
    assert_eq!(ok(apply_with_roots(&server, &in_map)), names(&["meta"]));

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
    let roots = ok(apply_with_roots(&server, &both));
    assert!(touches_protected(&roots, &protected), "{roots:?}");
    assert!(!touches_protected(&roots, &[]), "no protected root: {roots:?}");

    let inside = changes(&a, |doc| {
        let Some(Value::Map(mut author)) = doc.get_or_create_map("clientAuthors")?.get("1") else { panic!("no author map") };
        author.insert("name".to_string(), string_value("a"))
    });
    let roots = ok(apply_with_roots(&server, &inside));
    assert!(touches_protected(&roots, &protected), "{roots:?}");

    let other = changes(&a, |_| paragraph_text(&a).insert(0, "x"));
    let roots = ok(apply_with_roots(&server, &other));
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
    ok(apply_with_roots(&copy, edit.bytes()))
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
    let scan = ok(scan_update(restore.bytes()));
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
    let new_block = ok(scan_update(&text_item(x, "x")));
    assert!(ok(has_new_blocks_of(&empty, &new_block, x)));
    assert!(!ok(has_new_blocks_of(&empty, &ok(scan_update(&text_item(7, "x"))), x)));

    let held = ok(YDoc::load(x, Some(&text_item(x, "x")), &[]));
    let held_vector = ok(held.state_vector());
    assert!(!ok(has_new_blocks_of(&held_vector, &new_block, x)), "a duplicate is not a new block");
    assert!(ok(has_new_blocks_of(&held_vector, &ok(scan_update(&text_item(x, "xy"))), x)), "the block reaches past the state");
    let delete = ok(scan_update(&wire(&[], &[(x, vec![(0, 1)])])));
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
/// decode before it. The pass twins: the value 2^53 - 1 in each place scans, and the scan gives the full value.
#[test]
fn a_client_id_of_2_pow_53_or_more_is_refused_before_any_engine_decode() {
    let refused = id_places(OVER);
    assert_eq!(refused.len(), 5);
    for (place, update) in &refused {
        assert!(matches!(scan_update(update), Err(DocError::InvalidUpdate)), "{place}");
    }
    for (place, update) in id_places(TOP) {
        let scan = scan_update(&update).unwrap_or_else(|e| panic!("{place}: {e}"));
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
    let scan = scan_update(update).unwrap_or_else(|e| panic!("{name}: {e}"));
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

/// L10: the scan agrees with the engine. The blocks (with their end clocks) and the delete set of `scan_update` equal
/// what y-octo decodes, for the fixed updates of JavaScript Yjs (the record fixtures of Task 1 and the tinycld fixtures
/// of S7) and for hand-made updates of each kind that the grammar accepts. Each refused byte of the grammar is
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
    let kinds = wire_kinds();
    assert!(!kinds.is_empty());
    for (name, update) in &kinds {
        assert_agrees(name, &peer(99), update);
    }
    // The clock length of a string is its length in UTF-16 code units: `a😀` is 3, not its 5 UTF-8 bytes.
    assert_eq!(ok(scan_update(&text_item(7, "a😀"))).groups, [(7, 0, 3)]);
    assert_eq!(ok(scan_update(&kinds[14].1)).groups, [(7, 0, 2), (7, 5, 6)], "a Skip holds no block");
    assert_eq!(ok(scan_update(&kinds[13].1)).structs, 2);

    for (name, update) in refused_wires() {
        assert!(matches!(scan_update(&update), Err(DocError::InvalidUpdate)), "{name}: {update:?}");
    }
    for (name, update) in passing_twins() {
        assert!(scan_update(&update).is_ok(), "{name}: {update:?}");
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
    let deletes = |ranges: Vec<(u64, u64)>| ok(scan_update(&wire(&[], &[(x, ranges)])));
    assert!(ok(has_new_deletes_of(&vector, &deletes(vec![(3, 2)]), x)));
    assert!(!ok(has_new_deletes_of(&vector, &deletes(vec![(0, 1)]), x)));
    assert!(!ok(has_new_deletes_of(&vector, &deletes(vec![(1, 1)]), x)), "the range ends at the state");
    assert!(ok(has_new_deletes_of(&vector, &deletes(vec![(1, 2)]), x)), "the range ends one past the state");
    let other = ok(scan_update(&wire(&[], &[(7, vec![(5, 1)])])));
    assert!(!ok(has_new_deletes_of(&vector, &other, x)));
    assert!(!ok(has_new_deletes_of(&vector, &ok(scan_update(&text_item(7, "z"))), x)));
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
        doc.get_or_create_map("m")?.remove("k");
        let mut text = doc.get_or_create_text("t")?;
        text.remove(0, 2)?;
        text.insert(0, "other")
    });
    let version = ok(YDoc::load(77, Some(&must(p.encode_update_v1())), &[]));

    let current = ok(YDoc::load(s, Some(&state), &[]));
    let restore = ok(restore_update(&current, &version));
    let scan = ok(scan_update(restore.bytes()));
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
    let scan = ok(scan_update(back.bytes()));
    assert_eq!(scan.groups.first().map(|group| (group.0, group.1)), Some((s, end)), "{scan:?}");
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
