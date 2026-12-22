//! The generic restore of a version (spec 15.2): an update that makes each root equal to its content in the version.
//!
//! The restore never changes `current` or `version`. It loads a scratch copy of each (the copy of `current` with the
//! client id of `current`, ruling 31 (d)), makes its edit in the copy of `current` in one transaction, and gives the
//! update of that transaction: its new blocks and its deletes, nothing older. The room applies it with
//! `YDoc::apply_server_edit` (ruling 31 (b)).
//!
//! Update V1 does not hold the kind of a root. The restore reads it from the content: a root with text or a format is
//! a text, another list is a list (an array; an XML fragment is the same on the wire), a root with keys is a map.
//! Known limits: a text that holds only embeds reads as a list; a root with both a list and keys (a text with
//! attributes, a root XML element), a root whose kind differs in the two documents, a subdocument and an XML hook are
//! refused with `InvalidUpdate`.
//!
//! A root whose content is equal in the two documents stays out of the update, so an offline edit inside it stays
//! (prep `2d-3.md` section 3). The compare reads each root as a deep value: a text as its delta (each run with its
//! format attributes, and each embed), an XML element as its tag, its attributes (keys sorted) and its children, a map
//! as its keys sorted with their values, a list as its values in order, and each `Any` as the engine gives it (never
//! through serde, ruling 26; a float and an integer of the same number differ). It reads no client id and no clock.

use std::sync::{Arc, Mutex, PoisonError};

use y_octo::{Any, Array, Doc, JwstCodecError, Map, Origin, ReadDoc, ReadTextRun, Text, TextDelta, Value};

use crate::doc::{DocError, ServerEdit, YDoc, merge_updates_with_limits};

/// The deepest nesting of shared types that the restore reads and writes. A deeper value would recurse deeper on the
/// stack; it is refused.
const MAX_TYPE_DEPTH: usize = 128;

/// The empty update: no struct, no delete.
const EMPTY_UPDATE: [u8; 2] = [0, 0];

/// The kind of a root, read from its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// No visible content.
    Empty,
    Text,
    /// A list: an array or an XML fragment.
    List,
    Map,
}

/// The deep value of a shared type or of a value, for the compare and the copy.
#[derive(Debug, PartialEq)]
enum Deep {
    Any(Any),
    Text(TextDelta),
    XmlText(TextDelta),
    Map(Vec<(String, Deep)>),
    Array(Vec<Deep>),
    Element { tag: String, attributes: Vec<(String, Deep)>, children: Vec<Deep> },
    Fragment(Vec<Deep>),
}

/// A root of the copy of `current`, with the handle of its kind.
enum Root {
    Text(Text),
    List(Array),
    Map(Map),
}

/// What the restore writes into one root: the version's content, as preliminary values.
enum Write {
    Text(Text, TextDelta),
    List(Array, Vec<Value>),
    Map(Map, Vec<(String, Value)>),
}

fn engine_error(_: JwstCodecError) -> DocError {
    DocError::InvalidUpdate
}

/// The kind of the root `name` in `read`.
fn kind_of(read: &ReadDoc, name: &str) -> Result<Kind, DocError> {
    let is_text =
        read.text(name).is_some_and(|text| text.runs().any(|run| matches!(run, ReadTextRun::Text(_) | ReadTextRun::Format { .. })));
    let is_list = read.array(name).is_some_and(|list| !list.is_empty());
    let is_map = read.map(name).is_some_and(|map| !map.is_empty());
    match (is_text || is_list, is_map) {
        (true, true) => Err(DocError::InvalidUpdate),
        (true, false) if is_text => Ok(Kind::Text),
        (true, false) => Ok(Kind::List),
        (false, true) => Ok(Kind::Map),
        (false, false) => Ok(Kind::Empty),
    }
}

/// The handle of the root `name` of `doc` with the kind `kind` (the first such read fixes the kind of the root).
fn root_of(doc: &Doc, name: &str, kind: Kind) -> Result<Option<Root>, DocError> {
    Ok(match kind {
        Kind::Empty => None,
        Kind::Text => Some(Root::Text(doc.get_or_create_text(name).map_err(engine_error)?)),
        Kind::List => Some(Root::List(doc.get_or_create_array(name).map_err(engine_error)?)),
        Kind::Map => Some(Root::Map(doc.get_or_create_map(name).map_err(engine_error)?)),
    })
}

/// The deep value of a root.
fn deep_root(root: &Root) -> Result<Deep, DocError> {
    match root {
        Root::Text(text) => Ok(Deep::Text(text.to_delta())),
        Root::List(list) => Ok(Deep::Array(deep_all(list.iter(), 1)?)),
        Root::Map(map) => Ok(Deep::Map(deep_sorted(map.iter(), 1)?)),
    }
}

fn deep_all(values: impl Iterator<Item = Value>, depth: usize) -> Result<Vec<Deep>, DocError> {
    values.map(|value| deep(value, depth)).collect()
}

fn deep_sorted(entries: impl IntoIterator<Item = (String, Value)>, depth: usize) -> Result<Vec<(String, Deep)>, DocError> {
    let mut out = entries.into_iter().map(|(key, value)| Ok((key, deep(value, depth)?))).collect::<Result<Vec<_>, DocError>>()?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// The deep value of `value`, at nesting `depth`.
fn deep(value: Value, depth: usize) -> Result<Deep, DocError> {
    if depth > MAX_TYPE_DEPTH {
        return Err(DocError::InvalidUpdate);
    }
    let next = depth + 1;
    Ok(match value {
        Value::Any(any) => Deep::Any(any),
        Value::Text(text) => Deep::Text(text.to_delta()),
        Value::XMLText(text) => Deep::XmlText(text.to_delta()),
        Value::Map(map) => Deep::Map(deep_sorted(map.iter(), next)?),
        Value::Array(list) => Deep::Array(deep_all(list.iter(), next)?),
        Value::XMLElement(element) => Deep::Element {
            tag: element.tag_name(),
            attributes: deep_sorted(element.attributes(), next)?,
            children: deep_all(element.iter(), next)?,
        },
        Value::XMLFragment(fragment) => Deep::Fragment(deep_all(fragment.iter(), next)?),
        Value::Doc(_) | Value::XMLHook(_) => return Err(DocError::InvalidUpdate),
    })
}

/// A preliminary value of `doc` that holds `deep`: it enters the document when it is inserted.
fn prelim(doc: &Doc, deep: &Deep) -> Result<Value, JwstCodecError> {
    Ok(match deep {
        Deep::Any(any) => Value::Any(any.clone()),
        Deep::Text(delta) => {
            let mut text = doc.create_text()?;
            text.apply_delta(delta)?;
            Value::Text(text)
        }
        Deep::XmlText(delta) => {
            let mut text = doc.create_xml_text()?;
            text.apply_delta(delta)?;
            Value::XMLText(text)
        }
        Deep::Map(entries) => {
            let mut map = doc.create_map()?;
            for (key, value) in entries {
                map.insert(key.clone(), prelim(doc, value)?)?;
            }
            Value::Map(map)
        }
        Deep::Array(items) => {
            let mut list = doc.create_array()?;
            for item in items {
                list.push(prelim(doc, item)?)?;
            }
            Value::Array(list)
        }
        Deep::Element { tag, attributes, children } => {
            let mut element = doc.create_xml_element(tag.clone())?;
            for (key, value) in attributes {
                element.set_attribute(key.clone(), prelim(doc, value)?)?;
            }
            for child in children {
                element.push(prelim(doc, child)?)?;
            }
            Value::XMLElement(element)
        }
        Deep::Fragment(children) => {
            let mut fragment = doc.create_xml_fragment()?;
            for child in children {
                fragment.push(prelim(doc, child)?)?;
            }
            Value::XMLFragment(fragment)
        }
    })
}

/// What the restore writes into `root` so that it holds `version` (nothing when the version root is empty: only the
/// delete of the current content).
fn write_of(doc: &Doc, root: Root, version: Option<&Deep>) -> Result<Write, DocError> {
    Ok(match (root, version) {
        (Root::Text(text), Some(Deep::Text(delta))) => Write::Text(text, delta.clone()),
        (Root::Text(text), None) => Write::Text(text, TextDelta::new()),
        (Root::List(list), Some(Deep::Array(items))) => {
            Write::List(list, items.iter().map(|item| prelim(doc, item)).collect::<Result<_, _>>().map_err(engine_error)?)
        }
        (Root::List(list), None) => Write::List(list, Vec::new()),
        (Root::Map(map), Some(Deep::Map(entries))) => Write::Map(
            map,
            entries
                .iter()
                .map(|(key, value)| Ok((key.clone(), prelim(doc, value)?)))
                .collect::<Result<_, JwstCodecError>>()
                .map_err(engine_error)?,
        ),
        (Root::Map(map), None) => Write::Map(map, Vec::new()),
        _ => return Err(DocError::InvalidUpdate),
    })
}

/// The content of each root of `version`: its name, its kind and its deep value (None when it is empty).
fn version_roots(version: &YDoc) -> Result<Vec<(String, Kind, Option<Deep>)>, DocError> {
    let state = version.encode_state()?;
    let read = ReadDoc::from_update_v1_with_limits(state.clone(), version.limits().clone()).map_err(|_| DocError::InvalidUpdate)?;
    let mut names: Vec<String> = read.root_names().map(str::to_string).collect();
    names.sort();
    let kinds = names.iter().map(|name| kind_of(&read, name)).collect::<Result<Vec<_>, _>>()?;
    drop(read);
    let copy = YDoc::load_with_limits(version.client_id(), version.limits().clone(), Some(&state), &[])?;
    copy.run(DocError::InvalidUpdate, |doc| {
        names
            .into_iter()
            .zip(kinds)
            .map(|(name, kind)| {
                let content = root_of(doc, &name, kind)?.map(|root| deep_root(&root)).transpose()?;
                Ok((name, kind, content))
            })
            .collect()
    })
}

/// Runs `writes` in one transaction of `doc` and gives its update.
fn commit(doc: &Doc, writes: Vec<Write>, limits: &crate::ReadLimits) -> Result<Vec<u8>, DocError> {
    let updates: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let sink = Arc::clone(&updates);
    let subscription = doc.subscribe(move |event| sink.lock().unwrap_or_else(PoisonError::into_inner).push(event.update.clone()));
    let written = doc.transact_mut(None::<Origin>, |txn| {
        for write in writes {
            match write {
                Write::Text(text, delta) => {
                    let mut text = txn.text(&text)?;
                    let length = text.len();
                    text.remove(0, length)?;
                    text.apply_delta(&delta)?;
                }
                Write::List(list, values) => {
                    let mut list = txn.array(&list)?;
                    let length = list.len();
                    list.remove(0, length)?;
                    for value in values {
                        list.push(value)?;
                    }
                }
                Write::Map(map, entries) => {
                    let mut map = txn.map(&map)?;
                    // The transaction form of a delete, never `Map::remove` (ruling 31 (e)).
                    map.clear();
                    for (key, value) in entries {
                        map.insert(key, value)?;
                    }
                }
            }
        }
        Ok(())
    });
    // y-octo delivers the event of the commit on this thread when the transaction lets its store lock go.
    drop(subscription);
    written.map_err(engine_error)?;
    let updates = std::mem::take(&mut *updates.lock().unwrap_or_else(PoisonError::into_inner));
    match updates.as_slice() {
        [] => Ok(EMPTY_UPDATE.to_vec()),
        [one] => Ok(one.clone()),
        many => merge_updates_with_limits(&many.iter().map(Vec::as_slice).collect::<Vec<_>>(), limits),
    }
}

/// The update that makes each root of `current` equal to its content in `version` (spec 15.2), with the client id of
/// `current` (the room's server client id, ruling 9). It copies each root of the version deeply (a text with its
/// formats, an XML tree with its elements, attributes and texts, maps and lists with nested types), deletes the
/// current content of each such root, and leaves the roots that the version does not have. A root whose content is
/// equal in the two documents stays out of the update. Neither document changes.
///
/// # Errors
/// [`DocError::Poisoned`] when a document is poisoned; [`DocError::InvalidUpdate`] when a root cannot be copied (a
/// kind that differs in the two documents, a root with both a list and keys, a subdocument, an XML hook, types nested
/// deeper than 128) or y-octo refuses the edit.
pub fn restore_update(current: &YDoc, version: &YDoc) -> Result<ServerEdit, DocError> {
    let roots = version_roots(version)?;
    let state = current.encode_state()?;
    let limits = current.limits().clone();
    let read = ReadDoc::from_update_v1_with_limits(state.clone(), limits.clone()).map_err(|_| DocError::InvalidUpdate)?;
    let current_kinds = roots.iter().map(|(name, _, _)| kind_of(&read, name)).collect::<Result<Vec<_>, _>>()?;
    drop(read);
    // The copy calls `set_client` after its load (ruling 31 (d)): its edit continues at the next clock of the id.
    let copy = YDoc::load_with_limits(current.client_id(), limits.clone(), Some(&state), &[])?;
    let update = copy.run(DocError::InvalidUpdate, |doc| {
        let mut writes = Vec::new();
        for ((name, version_kind, content), current_kind) in roots.iter().zip(current_kinds) {
            let kind = match (*version_kind, current_kind) {
                (Kind::Empty, other) | (other, Kind::Empty) => other,
                (one, other) if one == other => one,
                _ => return Err(DocError::InvalidUpdate),
            };
            let Some(root) = root_of(doc, name, kind)? else { continue };
            let now = (current_kind != Kind::Empty).then(|| deep_root(&root)).transpose()?;
            if now.as_ref() == content.as_ref() {
                continue;
            }
            writes.push(write_of(doc, root, content.as_ref())?);
        }
        if writes.is_empty() {
            return Ok(EMPTY_UPDATE.to_vec());
        }
        commit(doc, writes, &limits)
    })?;
    Ok(ServerEdit::new(update))
}
