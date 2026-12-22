//! The kind of each root of a document, read from the content kinds of its state on the wire (M2).
//!
//! Update V1 does not hold the kind of a root, and y-octo's reads cannot give it from the content: an embed and an
//! `Any` value both read as an `Any`. The V1 decoder of y-octo-core gives each content kind, so the read uses it. A
//! string, a format or an embed is only in a text, so a root with one is a text (a text that holds only embeds, such as
//! images, is a text). An `Any`, a binary, a JSON value, a subdocument or a nested type is a list item (an array; an XML
//! fragment is the same on the wire), so a root with one is a list. An item with a key (`parent_sub`) is a map entry.
//! A deleted item tells nothing. A root whose kinds disagree (a text and a list item, or a key and a list or text
//! item: a text with attributes, a root XML element) is refused.

use std::collections::BTreeMap;

use y_octo_core::CodecError;
use y_octo_core::decoder_v1::{DecodeLimitsCore, ItemMetaCore, Span, V1Sink, WireId, WireParentCore, decode_update_v1};

use crate::doc::DocError;
use crate::limits::ReadLimits;

/// The kind of a root, read from its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// No content that tells the kind.
    Empty,
    Text,
    /// A list: an array or an XML fragment.
    List,
    Map,
}

/// What the content of an item tells about the kind of its parent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Class {
    /// A deleted item: nothing.
    #[default]
    None,
    Text,
    List,
}

/// Where an item is, as the wire gives it.
#[derive(Debug, Clone, Copy)]
enum Place {
    /// In the root with this index in the names.
    Root(usize),
    /// In a nested type: not in a root.
    Nested,
    /// In the parent of the item that holds this id (its origin, else its right origin).
    Inherit(WireId),
    /// Unknown: no origin and no parent.
    Unknown,
}

/// One item of the update.
struct Item {
    start: u64,
    end: u64,
    place: Place,
    keyed: bool,
    class: Class,
}

/// The sink of the decode: the items of each client in wire order, the root names, and the content class of the item
/// that the decoder reads now (the content callbacks come before `on_item`).
struct Sink<'a> {
    input: &'a [u8],
    names: BTreeMap<&'a [u8], usize>,
    clients: BTreeMap<u64, Vec<Item>>,
    class: Class,
}

impl<'a> Sink<'a> {
    fn content(&mut self, class: Class) -> Result<(), CodecError> {
        self.class = class;
        Ok(())
    }

    fn name(&mut self, span: Span) -> usize {
        let name = self.input.get(span.start..span.end).unwrap_or_default();
        let next = self.names.len();
        *self.names.entry(name).or_insert(next)
    }

    /// The position (client, index) of the item that holds `id`.
    fn find(&self, id: WireId) -> Option<(u64, usize)> {
        let items = self.clients.get(&id.client)?;
        let index = items.partition_point(|item| item.end <= id.clock);
        items.get(index).filter(|item| item.start <= id.clock).map(|_| (id.client, index))
    }

    /// The root of each item, by its position, and whether the item is a map entry: its parent and its key, else those
    /// of the item that holds its origin (Yjs writes no parent and no key for an item with an origin: a map key set
    /// again has the earlier value as its origin). Each item is resolved once (the chain that leads to it takes its
    /// result), so the work grows with the item count; an origin chain that loops, or that ends at an id that no item
    /// holds, gives None.
    fn resolve(&self) -> BTreeMap<u64, Vec<Option<(usize, bool)>>> {
        let mut done: BTreeMap<u64, Vec<Resolve>> =
            self.clients.iter().map(|(client, items)| (*client, items.iter().map(|_| Resolve::Open).collect())).collect();
        for (client, items) in &self.clients {
            for index in 0..items.len() {
                let mut chain = Vec::new();
                let mut at = Some((*client, index));
                let root = loop {
                    let Some((at_client, at_index)) = at else { break None };
                    match done.get(&at_client).and_then(|states| states.get(at_index)).copied() {
                        Some(Resolve::Done(root)) => break root,
                        Some(Resolve::Visiting) | None => break None,
                        Some(Resolve::Open) => {}
                    }
                    if let Some(state) = done.get_mut(&at_client).and_then(|states| states.get_mut(at_index)) {
                        *state = Resolve::Visiting;
                    }
                    chain.push((at_client, at_index));
                    let (place, keyed) = self
                        .clients
                        .get(&at_client)
                        .and_then(|items| items.get(at_index))
                        .map_or((Place::Unknown, false), |item| (item.place, item.keyed));
                    match place {
                        Place::Root(root) => break Some((root, keyed)),
                        Place::Nested | Place::Unknown => break None,
                        Place::Inherit(id) => at = self.find(id),
                    }
                };
                for (at_client, at_index) in chain {
                    if let Some(state) = done.get_mut(&at_client).and_then(|states| states.get_mut(at_index)) {
                        *state = Resolve::Done(root);
                    }
                }
            }
        }
        done.into_iter()
            .map(|(client, states)| {
                let roots = states.into_iter().map(|state| if let Resolve::Done(root) = state { root } else { None }).collect();
                (client, roots)
            })
            .collect()
    }
}

/// The state of the resolve of one item.
#[derive(Debug, Clone, Copy)]
enum Resolve {
    Open,
    /// On the chain that the resolve follows now: meeting it again is a loop.
    Visiting,
    /// The root and the key flag of the item, or None.
    Done(Option<(usize, bool)>),
}

impl V1Sink for Sink<'_> {
    fn core_validates_utf8(&self) -> bool {
        true
    }
    fn validate_utf8_early(&mut self, _slot: u8, _value: Span) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_decode_error(&mut self, _err: CodecError, _a: usize, _b: u64) {}
    fn record_client(&mut self, client: u64) -> Result<bool, CodecError> {
        let new = !self.clients.contains_key(&client);
        self.clients.entry(client).or_default();
        Ok(new)
    }
    fn begin_client(&mut self, _client: u64, _count: usize) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_gc(&mut self, _id: WireId, _len: u64) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_skip(&mut self, _id: WireId, _len: u64) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_item(&mut self, id: WireId, len: u64, meta: ItemMetaCore) -> Result<(), CodecError> {
        let place = match meta.parent {
            WireParentCore::Root(span) => Place::Root(self.name(span)),
            WireParentCore::Item(_) => Place::Nested,
            WireParentCore::Inherit => meta.origin_left.or(meta.origin_right).map_or(Place::Unknown, Place::Inherit),
        };
        let class = std::mem::take(&mut self.class);
        let item = Item { start: id.clock, end: id.clock.saturating_add(len), place, keyed: meta.parent_sub.is_some(), class };
        self.clients.entry(id.client).or_default().push(item);
        Ok(())
    }
    fn on_deleted(&mut self, _len: u64) -> Result<(), CodecError> {
        self.content(Class::None)
    }
    fn on_json_start(&mut self, _count: usize) -> Result<(), CodecError> {
        self.content(Class::List)
    }
    fn on_json_value(&mut self, _value: Span) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_json_finish(&mut self) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_binary(&mut self, _value: Span) -> Result<(), CodecError> {
        self.content(Class::List)
    }
    fn on_string(&mut self, _value: Span) -> Result<(), CodecError> {
        self.content(Class::Text)
    }
    fn on_embed(&mut self, _value: Span) -> Result<(), CodecError> {
        self.content(Class::Text)
    }
    fn on_format(&mut self, _key: Span, _value: Span) -> Result<(), CodecError> {
        self.content(Class::Text)
    }
    fn on_type(&mut self, _kind: u64, _tag: Option<Span>) -> Result<(), CodecError> {
        self.content(Class::List)
    }
    fn on_any_content_start(&mut self, _count: usize) -> Result<(), CodecError> {
        self.content(Class::List)
    }
    fn on_any_content_value(&mut self) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_content_finish(&mut self) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_doc(&mut self, _guid: Span) -> Result<(), CodecError> {
        self.content(Class::List)
    }
    fn on_any_start(&mut self) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_undefined(&mut self) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_null(&mut self) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_i32(&mut self, _value: i32) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_f32_bits(&mut self, _bits: u32) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_f64_bits(&mut self, _bits: u64) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_i64_bits(&mut self, _bits: u64) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_bool(&mut self, _value: bool) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_str(&mut self, _value: Span) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_bytes(&mut self, _value: Span) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_begin_object(&mut self, _count: usize) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_object_key(&mut self, _key: Span) -> Result<(), CodecError> {
        Ok(())
    }
    fn on_any_begin_array(&mut self, _count: usize) -> Result<(), CodecError> {
        Ok(())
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
        Ok(())
    }
}

/// What the items of one root hold.
#[derive(Default)]
struct Seen {
    text: bool,
    list: bool,
    keyed: bool,
}

/// Adds what `item` holds to its resolved root `root` (an item of no root adds nothing).
fn note(seen: &mut [Seen], item: &Item, root: Option<(usize, bool)>) {
    let Some((index, keyed)) = root else { return };
    let Some(root) = seen.get_mut(index) else { return };
    if keyed {
        root.keyed = true;
    } else {
        root.text |= item.class == Class::Text;
        root.list |= item.class == Class::List;
    }
}

/// The kind of each root of the state `state` (an update with all of a document), by name. A root that only a deleted
/// item names is `Empty`.
///
/// # Errors
/// [`DocError::InvalidUpdate`] when the decoder refuses `state` under `limits`, or a root holds content of two kinds.
pub(crate) fn root_kinds(state: &[u8], limits: &ReadLimits) -> Result<BTreeMap<String, Kind>, DocError> {
    let decode_limits = DecodeLimitsCore {
        max_structs: limits.max_structs,
        max_clients: limits.max_clients,
        max_collection_entries: limits.max_collection_entries,
        max_any_depth: limits.max_any_depth,
        max_content_bytes: limits.max_content_bytes,
    };
    let mut sink = Sink { input: state, names: BTreeMap::new(), clients: BTreeMap::new(), class: Class::None };
    decode_update_v1(state, &mut sink, &decode_limits).map_err(|_| DocError::InvalidUpdate)?;
    let roots = sink.resolve();
    let mut seen: Vec<Seen> = (0..sink.names.len()).map(|_| Seen::default()).collect();
    for (client, items) in &sink.clients {
        for (item, root) in items.iter().zip(roots.get(client).into_iter().flatten()) {
            note(&mut seen, item, *root);
        }
    }
    let mut kinds = BTreeMap::new();
    for (name, index) in &sink.names {
        let name = std::str::from_utf8(name).map_err(|_| DocError::InvalidUpdate)?.to_string();
        let kind = match seen.get(*index).map_or((false, false, false), |root| (root.text, root.list, root.keyed)) {
            (false, false, false) => Kind::Empty,
            (true, false, false) => Kind::Text,
            (false, true, false) => Kind::List,
            (false, false, true) => Kind::Map,
            _ => return Err(DocError::InvalidUpdate),
        };
        kinds.insert(name, kind);
    }
    Ok(kinds)
}
