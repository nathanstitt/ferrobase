//! The server's Yjs document behind one trait, with two backends: [`Yrs`] (over `ferrobase_yjs::YDoc`, the vendored
//! yrs 0.28.2 with its local changes) and [`Octo`] (over y-octo 0.5.0). Tasks 2 and 3 run S1-S6 through it.
//!
//! Each call returns our own error codes ([`EngineError`]), never the text of an engine error (it can hold document
//! content). Each backend catches a panic at its boundary, as `ferrobase-yjs` does: the call gives an error and the
//! document is poisoned (each later call gives [`EngineError::Poisoned`]).
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use ferrobase_yjs::{DocError, YDoc};
use serde_json::{Value, json};

pub use ferrobase_yjs::{MAX_STATE_BYTES, SERVER_CLIENT_ID};

/// Why a document refused a call. Our own codes: no engine error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineError {
    /// The bytes are not a valid update or state vector, or the engine refused or panicked on them.
    InvalidUpdate,
    /// A checkpoint or log batch is larger than [`MAX_STATE_BYTES`].
    TooLarge,
    /// A call panicked before (or a call with no input panicked now): drop the document and load it again.
    Poisoned,
    /// A root read as a type that the engine does not give for it.
    WrongType,
}

impl EngineError {
    pub fn code(self) -> &'static str {
        match self {
            EngineError::InvalidUpdate => "invalid_update",
            EngineError::TooLarge => "document_too_large",
            EngineError::Poisoned => "document_poisoned",
            EngineError::WrongType => "wrong_type",
        }
    }
}

/// The kind of a root, for a read of its content (search text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKind {
    Text,
    Xml,
    Map,
}

impl RootKind {
    pub fn parse(kind: &str) -> Option<RootKind> {
        match kind {
            "text" => Some(RootKind::Text),
            "xml" => Some(RootKind::Xml),
            "map" => Some(RootKind::Map),
            _ => None,
        }
    }
}

/// The server document of one engine.
pub trait Engine: Sized {
    const NAME: &'static str;

    /// An empty document with the server's client id, GC on and UTF-16 offsets.
    fn new_server_doc() -> Self;
    /// A checkpoint (or nothing) and the log batches after it, in order. `TooLarge` over [`MAX_STATE_BYTES`].
    fn load(checkpoint: Option<&[u8]>, log: &[Vec<u8>]) -> Result<Self, EngineError>;
    /// Applies one update (lib0 v1).
    fn apply(&self, update: &[u8]) -> Result<(), EngineError>;
    /// The full state, with the pending updates.
    fn encode_state(&self) -> Result<Vec<u8>, EngineError>;
    /// The diff against a state vector, with the pending updates.
    fn encode_diff(&self, state_vector: &[u8]) -> Result<Vec<u8>, EngineError>;
    /// The state vector (lib0 v1).
    fn state_vector(&self) -> Result<Vec<u8>, EngineError>;
    /// True when an update waits for a dependency.
    fn has_pending(&self) -> Result<bool, EngineError>;
    /// The text of a `Y.Text` root.
    fn text_of(&self, root: &str) -> Result<String, EngineError>;
    /// The canonical tree of an `XmlFragment` root (the form of `js/canon.cjs`).
    fn xml_of(&self, root: &str) -> Result<Value, EngineError>;
    /// The engine's own string of an `XmlFragment` root (to compare with Yjs `toString()`).
    fn xml_string_of(&self, root: &str) -> Result<String, EngineError>;
    /// The JSON of a `Y.Map` root (nested types as JSON).
    fn map_of(&self, root: &str) -> Result<Value, EngineError>;
    /// The merge of the updates of one batch (lib0 v1).
    fn merge(updates: &[&[u8]]) -> Result<Vec<u8>, EngineError>;

    /// The canonical text of a root of any kind: what search reads and what the checks compare.
    fn map_text_of(&self, root: &str) -> Result<String, EngineError> {
        Ok(crate::canon::canonical(&self.map_of(root)?))
    }

    /// The canonical read of a root of the kind `kind`.
    fn read_root(&self, root: &str, kind: RootKind) -> Result<String, EngineError> {
        match kind {
            RootKind::Text => Ok(crate::canon::canonical(&Value::String(self.text_of(root)?))),
            RootKind::Xml => Ok(crate::canon::canonical(&self.xml_of(root)?)),
            RootKind::Map => self.map_text_of(root),
        }
    }
}

/// Runs `call`, and gives `on_panic` when it panics. The panic payload is dropped, not shown.
fn guarded<T>(on_panic: EngineError, call: impl FnOnce() -> Result<T, EngineError>) -> Result<T, EngineError> {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or(Err(on_panic))
}

fn from_doc_error(error: DocError) -> EngineError {
    match error {
        DocError::InvalidUpdate => EngineError::InvalidUpdate,
        DocError::TooLarge => EngineError::TooLarge,
        DocError::Poisoned => EngineError::Poisoned,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// yrs

/// The yrs backend: `ferrobase_yjs::YDoc` for the document. `ferrobase-yjs` gives no read of root content (and
/// re-exports no yrs type), so the reads load the full state into a reader `yrs::Doc` of the same vendored yrs.
pub struct Yrs {
    doc: YDoc,
}

/// The client id of the reader copy of [`Yrs`]: a read makes no edit, so it writes no block of this id.
const READER_CLIENT_ID: u64 = 0x7fff_fffd;

fn yrs_options(client: u64) -> yrs::Options {
    yrs::Options { client_id: yrs::ClientID::new(client), offset_kind: yrs::OffsetKind::Utf16, skip_gc: false, ..yrs::Options::default() }
}

/// An `Out` of yrs as JSON (nested types through `ToJson`).
fn yrs_out_json<T: yrs::ReadTxn>(out: &yrs::Out, txn: &T) -> Value {
    use yrs::types::ToJson;
    serde_json::to_value(out.to_json(txn)).unwrap_or(Value::String("unserializable".to_string()))
}

fn yrs_any_json(any: &yrs::Any) -> Value {
    serde_json::to_value(any).unwrap_or(Value::String("unserializable".to_string()))
}

fn yrs_xml_nodes<T: yrs::ReadTxn>(txn: &T, nodes: yrs::types::xml::XmlNodes<'_, T>) -> Value {
    use yrs::types::text::YChange;
    use yrs::{Text, Xml, XmlFragment};
    let mut out = Vec::new();
    for node in nodes {
        match node {
            yrs::XmlOut::Element(element) => {
                let mut attrs = serde_json::Map::new();
                for (key, value) in element.attributes(txn) {
                    attrs.insert(key.to_string(), yrs_out_json(&value, txn));
                }
                out.push(json!({
                    "tag": element.try_tag().map(|t| t.to_string()).unwrap_or_default(),
                    "attrs": attrs,
                    "children": yrs_xml_nodes(txn, element.children(txn)),
                }));
            }
            yrs::XmlOut::Text(text) => {
                let chunks: Vec<Value> = text
                    .diff(txn, YChange::identity)
                    .into_iter()
                    .map(|chunk| {
                        let attrs: serde_json::Map<String, Value> =
                            chunk.attributes.map(|a| a.iter().map(|(k, v)| (k.to_string(), yrs_any_json(v))).collect()).unwrap_or_default();
                        match chunk.insert {
                            yrs::Out::Any(yrs::Any::String(s)) => json!({ "insert": s.to_string(), "attrs": attrs }),
                            other => json!({ "embed": yrs_out_json(&other, txn), "attrs": attrs }),
                        }
                    })
                    .collect();
                out.push(json!({ "text": chunks }));
            }
            yrs::XmlOut::Fragment(fragment) => out.push(json!({ "fragment": yrs_xml_nodes(txn, fragment.children(txn)) })),
        }
    }
    Value::Array(out)
}

impl Yrs {
    /// A reader copy of the full state.
    fn reader(&self) -> Result<yrs::Doc, EngineError> {
        use yrs::Transact;
        use yrs::updates::decoder::Decode;
        let state = self.encode_state()?;
        guarded(EngineError::InvalidUpdate, || {
            let doc = yrs::Doc::with_options(yrs_options(READER_CLIENT_ID));
            let update = yrs::Update::decode_v1(&state).map_err(|_| EngineError::InvalidUpdate)?;
            doc.transact_mut().apply_update(update).map_err(|_| EngineError::InvalidUpdate)?;
            Ok(doc)
        })
    }
}

impl Engine for Yrs {
    const NAME: &'static str = "yrs";

    fn new_server_doc() -> Self {
        Yrs { doc: YDoc::new() }
    }

    fn load(checkpoint: Option<&[u8]>, log: &[Vec<u8>]) -> Result<Self, EngineError> {
        YDoc::load(checkpoint, log).map(|doc| Yrs { doc }).map_err(from_doc_error)
    }

    fn apply(&self, update: &[u8]) -> Result<(), EngineError> {
        self.doc.apply(update).map_err(from_doc_error)
    }

    fn encode_state(&self) -> Result<Vec<u8>, EngineError> {
        self.doc.encode_state().map_err(from_doc_error)
    }

    fn encode_diff(&self, state_vector: &[u8]) -> Result<Vec<u8>, EngineError> {
        self.doc.encode_diff(state_vector).map_err(from_doc_error)
    }

    fn state_vector(&self) -> Result<Vec<u8>, EngineError> {
        self.doc.state_vector().map_err(from_doc_error)
    }

    fn has_pending(&self) -> Result<bool, EngineError> {
        self.doc.has_pending().map_err(from_doc_error)
    }

    fn text_of(&self, root: &str) -> Result<String, EngineError> {
        use yrs::{GetString, Transact};
        let doc = self.reader()?;
        guarded(EngineError::WrongType, || Ok(doc.get_or_insert_text(root).get_string(&doc.transact())))
    }

    fn xml_of(&self, root: &str) -> Result<Value, EngineError> {
        use yrs::{Transact, XmlFragment};
        let doc = self.reader()?;
        guarded(EngineError::WrongType, || {
            let fragment = doc.get_or_insert_xml_fragment(root);
            let txn = doc.transact();
            Ok(yrs_xml_nodes(&txn, fragment.children(&txn)))
        })
    }

    fn xml_string_of(&self, root: &str) -> Result<String, EngineError> {
        use yrs::{GetString, Transact};
        let doc = self.reader()?;
        guarded(EngineError::WrongType, || Ok(doc.get_or_insert_xml_fragment(root).get_string(&doc.transact())))
    }

    fn map_of(&self, root: &str) -> Result<Value, EngineError> {
        use yrs::Transact;
        use yrs::types::ToJson;
        let doc = self.reader()?;
        guarded(EngineError::WrongType, || Ok(yrs_any_json(&doc.get_or_insert_map(root).to_json(&doc.transact()))))
    }

    fn merge(updates: &[&[u8]]) -> Result<Vec<u8>, EngineError> {
        ferrobase_yjs::merge_updates(updates).map_err(from_doc_error)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// y-octo

/// The y-octo backend. `MODE` [`OCTO_DEFAULT`]: updates go through
/// `apply_update_from_binary_v1_with_origin_and_limits` with the default `ReadLimits` and `max_input_bytes` =
/// [`MAX_STATE_BYTES`]. [`OCTO_PROD`]: the same with the candidate production limits ([`octo_prod_limits`]).
/// [`OCTO_PLAIN`]: the plain `apply_update_from_binary_v1` (to show what the default path does, K11 only).
pub struct Octo<const MODE: u8> {
    doc: Mutex<y_octo::Doc>,
    poisoned: AtomicBool,
}

pub const OCTO_PLAIN: u8 = 0;
pub const OCTO_DEFAULT: u8 = 1;
pub const OCTO_PROD: u8 = 2;

/// The spike's y-octo backend: the default `ReadLimits` with `max_input_bytes` = [`MAX_STATE_BYTES`].
pub type OctoLimited = Octo<OCTO_DEFAULT>;
/// y-octo with the plain apply (no explicit limits), for K11.
pub type OctoPlain = Octo<OCTO_PLAIN>;
/// y-octo with the candidate production limits, for K11 and the fixtures.
pub type OctoProd = Octo<OCTO_PROD>;

fn octo_default_limits() -> y_octo::ReadLimits {
    y_octo::ReadLimits { max_input_bytes: MAX_STATE_BYTES, ..y_octo::ReadLimits::default() }
}

/// Candidate production limit: structs (items, GC and skip ranges) in one input.
pub const PROD_MAX_STRUCTS: usize = 1_000_000;
/// Candidate production limit: clients in one input.
pub const PROD_MAX_CLIENTS: usize = 10_000;
/// Candidate production limit: entries of all collections (content lists, `Any` arrays and maps) in one input.
pub const PROD_MAX_ENTRIES: usize = 2_000_000;

/// The candidate production `ReadLimits` (Task 4d fix round 1). The reasons are in `s7-engines.md`, section "K11 at
/// the transfer and state sizes".
pub fn octo_prod_limits() -> y_octo::ReadLimits {
    y_octo::ReadLimits {
        max_input_bytes: MAX_STATE_BYTES,
        max_structs: PROD_MAX_STRUCTS,
        max_clients: PROD_MAX_CLIENTS,
        max_collection_entries: PROD_MAX_ENTRIES,
        max_any_depth: y_octo::Any::DEFAULT_MAX_DEPTH,
        max_content_bytes: MAX_STATE_BYTES,
    }
}

/// The limits of a mode; `None` for the plain apply.
pub fn octo_limits(mode: u8) -> Option<y_octo::ReadLimits> {
    match mode {
        OCTO_DEFAULT => Some(octo_default_limits()),
        OCTO_PROD => Some(octo_prod_limits()),
        _ => None,
    }
}

/// A y-octo `Value` as JSON (y-octo's own `Serialize`).
pub fn octo_value_json(value: &y_octo::Value) -> Value {
    serde_json::to_value(value).unwrap_or(Value::String("unserializable".to_string()))
}

pub fn octo_any_json(any: &y_octo::Any) -> Value {
    serde_json::to_value(any).unwrap_or(Value::String("unserializable".to_string()))
}

/// A text delta of y-octo as the canonical chunks (`{insert, attrs}` / `{embed, attrs}`).
pub fn octo_delta_json(delta: &[y_octo::TextDeltaOp]) -> Vec<Value> {
    delta
        .iter()
        .filter_map(|op| match op {
            y_octo::TextDeltaOp::Insert { insert, format } => {
                let attrs: serde_json::Map<String, Value> = format.iter().flatten().map(|(k, v)| (k.clone(), octo_any_json(v))).collect();
                Some(match insert {
                    y_octo::TextInsert::Text(s) => json!({ "insert": s, "attrs": attrs }),
                    y_octo::TextInsert::Embed(values) => {
                        let embed = match values.as_slice() {
                            [one] => octo_any_json(one),
                            many => Value::Array(many.iter().map(octo_any_json).collect()),
                        };
                        json!({ "embed": embed, "attrs": attrs })
                    }
                })
            }
            _ => None,
        })
        .collect()
}

fn octo_xml_nodes(children: impl Iterator<Item = y_octo::Value>) -> Value {
    let mut out = Vec::new();
    for child in children {
        match child {
            y_octo::Value::XMLElement(element) => {
                let attrs: serde_json::Map<String, Value> =
                    element.attributes().iter().map(|(k, v)| (k.clone(), octo_value_json(v))).collect();
                out.push(json!({
                    "tag": element.tag_name(),
                    "attrs": attrs,
                    "children": octo_xml_nodes(element.iter()),
                }));
            }
            y_octo::Value::XMLText(text) => out.push(json!({ "text": octo_delta_json(&text.to_delta()) })),
            y_octo::Value::XMLFragment(fragment) => out.push(json!({ "fragment": octo_xml_nodes(fragment.iter()) })),
            other => out.push(json!({ "other": octo_value_json(&other) })),
        }
    }
    Value::Array(out)
}

impl<const MODE: u8> Octo<MODE> {
    fn from_doc(doc: y_octo::Doc) -> Self {
        Octo { doc: Mutex::new(doc), poisoned: AtomicBool::new(false) }
    }

    /// A reader copy of the full state, as for [`Yrs`]: `get_or_create_*` types a root, so the reads must not run on
    /// the server document (the two backends read the same way).
    fn reader(&self) -> Result<y_octo::Doc, EngineError> {
        let state = self.encode_state()?;
        guarded(EngineError::InvalidUpdate, || {
            let doc = y_octo::DocOptions::from_identity(READER_CLIENT_ID, "reader".to_string()).auto_gc(true).build();
            doc.apply_update_from_binary_v1_with_origin_and_limits(&state, None::<y_octo::Origin>, &octo_default_limits())
                .map_err(|_| EngineError::InvalidUpdate)?;
            Ok(doc)
        })
    }

    /// Runs `call` on the document, unless a call panicked before. A panic poisons the document and gives
    /// `on_panic`.
    fn run<T>(&self, on_panic: EngineError, call: impl FnOnce(&mut y_octo::Doc) -> Result<T, EngineError>) -> Result<T, EngineError> {
        let mut doc = self.doc.lock().map_err(|_| EngineError::Poisoned)?;
        // Read under the lock: a call that waited for the lock must see a poison set by the call before it.
        if self.poisoned.load(Ordering::Acquire) {
            return Err(EngineError::Poisoned);
        }
        match catch_unwind(AssertUnwindSafe(|| call(&mut doc))) {
            Ok(result) => result,
            Err(_) => {
                self.poisoned.store(true, Ordering::Release);
                Err(on_panic)
            }
        }
    }
}

impl<const MODE: u8> Engine for Octo<MODE> {
    const NAME: &'static str = match MODE {
        OCTO_DEFAULT => "octo",
        OCTO_PROD => "octo-prod",
        _ => "octo-plain",
    };

    fn new_server_doc() -> Self {
        Self::from_doc(y_octo::DocOptions::from_identity(SERVER_CLIENT_ID, "server".to_string()).auto_gc(true).build())
    }

    fn load(checkpoint: Option<&[u8]>, log: &[Vec<u8>]) -> Result<Self, EngineError> {
        let parts: Vec<&[u8]> = checkpoint.into_iter().chain(log.iter().map(Vec::as_slice)).collect();
        if parts.iter().any(|part| part.len() > MAX_STATE_BYTES) {
            return Err(EngineError::TooLarge);
        }
        let doc = Self::new_server_doc();
        for part in parts {
            doc.apply(part)?;
        }
        Ok(doc)
    }

    /// y-octo decodes the whole update before it integrates, but an error during the integration keeps what it
    /// integrated before (its `apply_update` doc). So on an error this decodes the update again with the same limits:
    /// when it decodes, the error came from the integration, and the document is poisoned (each later call gives
    /// `document_poisoned`; the room drops it and loads again from the store, which never got the update). A refused
    /// decode changed nothing, and the document stays usable. The success path does no extra work.
    ///
    /// The re-check and the poison run under the document lock, so no other call reads the partial state in between
    /// (review M1). The re-check uses the public `Update::decode_v1_with_limits` (or `decode_v1`); the apply decodes
    /// with `decode_batch_v1_with_limits`, the same decoder with another sink, which is `pub(crate)` in y-octo and so
    /// cannot be called here without a vendored change (review M2: a sink that refuses what the other accepts would
    /// leave a partial apply unpoisoned; the production wrapper must close this, see the Task 4b report).
    fn apply(&self, update: &[u8]) -> Result<(), EngineError> {
        self.run(EngineError::InvalidUpdate, |doc| {
            let limits = octo_limits(MODE);
            let applied = match &limits {
                Some(limits) => doc
                    .apply_update_from_binary_v1_with_origin_and_limits(update, None::<y_octo::Origin>, limits)
                    .map_err(|_| EngineError::InvalidUpdate),
                None => doc.apply_update_from_binary_v1(update).map_err(|_| EngineError::InvalidUpdate),
            };
            if applied.is_err() {
                // A panic in the re-check also poisons: `run` catches it.
                let decodes = match &limits {
                    Some(limits) => y_octo::Update::decode_v1_with_limits(update, limits).is_ok(),
                    None => y_octo::Update::decode_v1(update).is_ok(),
                };
                if decodes {
                    self.poisoned.store(true, Ordering::Release);
                }
            }
            applied
        })
    }

    fn encode_state(&self) -> Result<Vec<u8>, EngineError> {
        self.run(EngineError::Poisoned, |doc| doc.encode_update_v1().map_err(|_| EngineError::Poisoned))
    }

    fn encode_diff(&self, state_vector: &[u8]) -> Result<Vec<u8>, EngineError> {
        self.run(EngineError::InvalidUpdate, |doc| {
            let sv = y_octo::StateVector::decode_v1(state_vector).map_err(|_| EngineError::InvalidUpdate)?;
            doc.encode_state_as_update_v1(&sv).map_err(|_| EngineError::Poisoned)
        })
    }

    fn state_vector(&self) -> Result<Vec<u8>, EngineError> {
        self.run(EngineError::Poisoned, |doc| doc.get_state_vector().encode_v1().map_err(|_| EngineError::Poisoned))
    }

    fn has_pending(&self) -> Result<bool, EngineError> {
        self.run(EngineError::Poisoned, |doc| Ok(doc.has_pending_updates()))
    }

    fn text_of(&self, root: &str) -> Result<String, EngineError> {
        let doc = self.reader()?;
        guarded(EngineError::WrongType, || Ok(doc.get_or_create_text(root).map_err(|_| EngineError::WrongType)?.to_string()))
    }

    fn xml_of(&self, root: &str) -> Result<Value, EngineError> {
        let doc = self.reader()?;
        guarded(EngineError::WrongType, || {
            let fragment = doc.get_or_create_xml_fragment(root).map_err(|_| EngineError::WrongType)?;
            Ok(octo_xml_nodes(fragment.iter()))
        })
    }

    fn xml_string_of(&self, root: &str) -> Result<String, EngineError> {
        let doc = self.reader()?;
        guarded(EngineError::WrongType, || Ok(doc.get_or_create_xml_fragment(root).map_err(|_| EngineError::WrongType)?.to_xml_string()))
    }

    fn map_of(&self, root: &str) -> Result<Value, EngineError> {
        let doc = self.reader()?;
        guarded(EngineError::WrongType, || {
            let map = doc.get_or_create_map(root).map_err(|_| EngineError::WrongType)?;
            Ok(serde_json::to_value(&map).unwrap_or(Value::String("unserializable".to_string())))
        })
    }

    fn merge(updates: &[&[u8]]) -> Result<Vec<u8>, EngineError> {
        guarded(EngineError::InvalidUpdate, || {
            let merged = match octo_limits(MODE) {
                Some(limits) => {
                    y_octo::merge_updates_v1_with_limits(updates.iter().copied(), &limits).map_err(|_| EngineError::InvalidUpdate)?
                }
                None => y_octo::merge_updates_v1(updates.iter().copied()).map_err(|_| EngineError::InvalidUpdate)?,
            };
            merged.encode_v1().map_err(|_| EngineError::InvalidUpdate)
        })
    }
}
