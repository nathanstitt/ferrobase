//! A client document of one engine, with a fixed client id, GC on and UTF-16 offsets: the peers of the ported K
//! tests. Each edit is one transaction and gives its update. Errors are text for the result file (the spike's
//! own made-up content only).
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::engine::octo_delta_json;

pub type PeerResult<T> = Result<T, String>;

/// Text attributes (formats) as JSON values.
pub type Attrs = Vec<(String, Value)>;

pub trait Peer: Sized {
    fn new(client: u64) -> Self;
    /// Inserts `text` at `index` of the text root `root`, with the formats `attrs` (none when empty).
    fn insert(&self, root: &str, index: u32, text: &str, attrs: &Attrs) -> PeerResult<Vec<u8>>;
    fn remove(&self, root: &str, index: u32, len: u32) -> PeerResult<Vec<u8>>;
    fn format(&self, root: &str, index: u32, len: u32, attrs: &Attrs) -> PeerResult<Vec<u8>>;
    /// The length of a text root in UTF-16 units.
    fn len(&self, root: &str) -> PeerResult<u32>;
    fn apply(&self, update: &[u8]) -> PeerResult<()>;
    fn state_vector(&self) -> PeerResult<Vec<u8>>;
    fn diff(&self, state_vector: &[u8]) -> PeerResult<Vec<u8>>;
    fn text(&self, root: &str) -> PeerResult<String>;
    /// The delta of a text root as canonical chunks (`{insert, attrs}` / `{embed, attrs}`).
    fn delta(&self, root: &str) -> PeerResult<Vec<Value>>;
    /// In one transaction: deletes the content of a text root and inserts `chunks` (text with formats). The
    /// restore prototype of K9.
    fn replace_text(&self, root: &str, chunks: &[Value]) -> PeerResult<Vec<u8>>;
}

fn attrs_of(chunk: &Value) -> Attrs {
    chunk.get("attrs").and_then(Value::as_object).map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default()
}

fn utf16_len(text: &str) -> u32 {
    text.encode_utf16().count() as u32
}

// ---------------------------------------------------------------------------------------------------------------
// yrs

pub struct YrsPeer {
    doc: yrs::Doc,
}

/// A JSON value as a yrs `Any` (numbers: an integral value as an integer, else a float).
fn yrs_any(value: &Value) -> yrs::Any {
    match value {
        Value::Null => yrs::Any::Null,
        Value::Bool(b) => yrs::Any::Bool(*b),
        Value::Number(n) => match n.as_f64() {
            Some(x) if x.fract() == 0.0 && x.abs() < 9.007_199_254_740_992e15 => yrs::Any::Number(yrs::Number::Int(x as i64)),
            Some(x) => yrs::Any::Number(yrs::Number::Float(x)),
            None => yrs::Any::Null,
        },
        Value::String(s) => yrs::Any::String(Arc::from(s.as_str())),
        Value::Array(items) => yrs::Any::Array(items.iter().map(yrs_any).collect::<Vec<_>>().into()),
        Value::Object(map) => yrs::Any::Map(Arc::new(map.iter().map(|(k, v)| (k.clone(), yrs_any(v))).collect())),
    }
}

fn yrs_attrs(attrs: &Attrs) -> yrs::types::Attrs {
    attrs.iter().map(|(k, v)| (Arc::from(k.as_str()), yrs_any(v))).collect::<HashMap<_, _>>()
}

impl YrsPeer {
    fn edit(&self, root: &str, change: impl FnOnce(&yrs::TextRef, &mut yrs::TransactionMut)) -> PeerResult<Vec<u8>> {
        use yrs::Transact;
        let text = self.doc.get_or_insert_text(root);
        let mut txn = self.doc.transact_mut();
        change(&text, &mut txn);
        Ok(txn.encode_update_v1())
    }
}

impl Peer for YrsPeer {
    fn new(client: u64) -> Self {
        YrsPeer {
            doc: yrs::Doc::with_options(yrs::Options {
                client_id: yrs::ClientID::new(client),
                offset_kind: yrs::OffsetKind::Utf16,
                skip_gc: false,
                ..yrs::Options::default()
            }),
        }
    }

    fn insert(&self, root: &str, index: u32, text: &str, attrs: &Attrs) -> PeerResult<Vec<u8>> {
        use yrs::Text;
        self.edit(root, |t, txn| {
            if attrs.is_empty() {
                t.insert(txn, index, text);
            } else {
                t.insert_with_attributes(txn, index, text, yrs_attrs(attrs));
            }
        })
    }

    fn remove(&self, root: &str, index: u32, len: u32) -> PeerResult<Vec<u8>> {
        use yrs::Text;
        self.edit(root, |t, txn| t.remove_range(txn, index, len))
    }

    fn format(&self, root: &str, index: u32, len: u32, attrs: &Attrs) -> PeerResult<Vec<u8>> {
        use yrs::Text;
        self.edit(root, |t, txn| t.format(txn, index, len, yrs_attrs(attrs)))
    }

    fn len(&self, root: &str) -> PeerResult<u32> {
        use yrs::{Text, Transact};
        let text = self.doc.get_or_insert_text(root);
        Ok(text.len(&self.doc.transact()))
    }

    fn apply(&self, update: &[u8]) -> PeerResult<()> {
        use yrs::Transact;
        use yrs::updates::decoder::Decode;
        let update = yrs::Update::decode_v1(update).map_err(|_| "yrs peer: decode refused".to_string())?;
        self.doc.transact_mut().apply_update(update).map_err(|_| "yrs peer: apply refused".to_string())
    }

    fn state_vector(&self) -> PeerResult<Vec<u8>> {
        use yrs::updates::encoder::Encode;
        use yrs::{ReadTxn, Transact};
        Ok(self.doc.transact().state_vector().encode_v1())
    }

    fn diff(&self, state_vector: &[u8]) -> PeerResult<Vec<u8>> {
        use yrs::updates::decoder::Decode;
        use yrs::{ReadTxn, Transact};
        let sv = yrs::StateVector::decode_v1(state_vector).map_err(|_| "yrs peer: state vector refused".to_string())?;
        Ok(self.doc.transact().encode_state_as_update_v1(&sv))
    }

    fn text(&self, root: &str) -> PeerResult<String> {
        use yrs::{GetString, Transact};
        let text = self.doc.get_or_insert_text(root);
        Ok(text.get_string(&self.doc.transact()))
    }

    fn delta(&self, root: &str) -> PeerResult<Vec<Value>> {
        use yrs::types::text::YChange;
        use yrs::{Text, Transact};
        let text = self.doc.get_or_insert_text(root);
        let txn = self.doc.transact();
        Ok(text
            .diff(&txn, YChange::identity)
            .into_iter()
            .map(|chunk| {
                let attrs: serde_json::Map<String, Value> = chunk
                    .attributes
                    .map(|a| a.iter().map(|(k, v)| (k.to_string(), serde_json::to_value(v).unwrap_or(Value::Null))).collect())
                    .unwrap_or_default();
                match chunk.insert {
                    yrs::Out::Any(yrs::Any::String(s)) => json!({ "insert": s.to_string(), "attrs": attrs }),
                    yrs::Out::Any(any) => json!({ "embed": serde_json::to_value(&any).unwrap_or(Value::Null), "attrs": attrs }),
                    _ => json!({ "embed": "shared type", "attrs": attrs }),
                }
            })
            .collect())
    }

    fn replace_text(&self, root: &str, chunks: &[Value]) -> PeerResult<Vec<u8>> {
        use yrs::Text;
        let mut parts = Vec::new();
        for chunk in chunks {
            let Some(text) = chunk.get("insert").and_then(Value::as_str) else {
                return Err("the restore prototype restores text only".to_string());
            };
            parts.push((text.to_string(), attrs_of(chunk)));
        }
        self.edit(root, |t, txn| {
            let length = t.len(txn);
            t.remove_range(txn, 0, length);
            let mut at = 0;
            for (text, attrs) in &parts {
                if attrs.is_empty() {
                    t.insert(txn, at, text);
                } else {
                    t.insert_with_attributes(txn, at, text, yrs_attrs(attrs));
                }
                at += utf16_len(text);
            }
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// y-octo

pub struct OctoPeer {
    doc: Mutex<y_octo::Doc>,
}

/// A JSON value as a y-octo `Any` (numbers: an integral value in i32 as an integer, else a float).
pub fn octo_any(value: &Value) -> y_octo::Any {
    match value {
        Value::Null => y_octo::Any::Null,
        Value::Bool(true) => y_octo::Any::True,
        Value::Bool(false) => y_octo::Any::False,
        Value::Number(n) => match n.as_f64() {
            Some(x) if x.fract() == 0.0 && x >= f64::from(i32::MIN) && x <= f64::from(i32::MAX) => y_octo::Any::Integer(x as i32),
            Some(x) => y_octo::Any::Float64(x.into()),
            None => y_octo::Any::Null,
        },
        Value::String(s) => y_octo::Any::String(s.clone()),
        Value::Array(items) => y_octo::Any::Array(items.iter().map(octo_any).collect()),
        Value::Object(map) => y_octo::Any::Object(Box::new(map.iter().map(|(k, v)| (k.clone(), octo_any(v))).collect())),
    }
}

fn octo_attrs(attrs: &Attrs) -> y_octo::TextAttributes {
    attrs.iter().map(|(k, v)| (k.clone(), octo_any(v))).collect()
}

fn octo_err(what: &str) -> impl FnOnce(y_octo::JwstCodecError) -> String + '_ {
    move |_| format!("octo peer: {what} refused")
}

impl OctoPeer {
    fn lock(&self) -> PeerResult<std::sync::MutexGuard<'_, y_octo::Doc>> {
        self.doc.lock().map_err(|_| "octo peer: poisoned".to_string())
    }

    /// One edit transaction on the text root `root`; gives the diff from the state vector before it.
    fn edit(&self, root: &str, change: impl FnOnce(&mut y_octo::TextWrite<'_, '_>) -> y_octo::JwstCodecResult) -> PeerResult<Vec<u8>> {
        let doc = self.lock()?;
        let before = doc.get_state_vector();
        let text = doc.get_or_create_text(root).map_err(octo_err("text root"))?;
        doc.transact_mut(None::<y_octo::Origin>, |tx| {
            let mut write = tx.text(&text)?;
            change(&mut write)
        })
        .map_err(octo_err("edit"))?;
        doc.encode_state_as_update_v1(&before).map_err(octo_err("encode"))
    }
}

fn insert_ops(index: u32, text: &str, attrs: &Attrs) -> Vec<y_octo::TextDeltaOp> {
    let mut ops = Vec::new();
    if index > 0 {
        ops.push(y_octo::TextDeltaOp::Retain { retain: u64::from(index), format: None });
    }
    ops.push(y_octo::TextDeltaOp::Insert {
        insert: y_octo::TextInsert::Text(text.to_string()),
        format: (!attrs.is_empty()).then(|| octo_attrs(attrs)),
    });
    ops
}

impl Peer for OctoPeer {
    fn new(client: u64) -> Self {
        OctoPeer { doc: Mutex::new(y_octo::DocOptions::from_identity(client, format!("peer-{client}")).auto_gc(true).build()) }
    }

    fn insert(&self, root: &str, index: u32, text: &str, attrs: &Attrs) -> PeerResult<Vec<u8>> {
        let ops = insert_ops(index, text, attrs);
        self.edit(root, |t| t.apply_delta(&ops))
    }

    fn remove(&self, root: &str, index: u32, len: u32) -> PeerResult<Vec<u8>> {
        self.edit(root, |t| t.remove(u64::from(index), u64::from(len)))
    }

    fn format(&self, root: &str, index: u32, len: u32, attrs: &Attrs) -> PeerResult<Vec<u8>> {
        let attrs = octo_attrs(attrs);
        self.edit(root, |t| t.format(u64::from(index), u64::from(len), attrs))
    }

    fn len(&self, root: &str) -> PeerResult<u32> {
        let doc = self.lock()?;
        let text = doc.get_or_create_text(root).map_err(octo_err("text root"))?;
        u32::try_from(text.len()).map_err(|_| "octo peer: length".to_string())
    }

    fn apply(&self, update: &[u8]) -> PeerResult<()> {
        self.lock()?.apply_update_from_binary_v1(update).map_err(octo_err("apply"))
    }

    fn state_vector(&self) -> PeerResult<Vec<u8>> {
        self.lock()?.get_state_vector().encode_v1().map_err(octo_err("state vector"))
    }

    fn diff(&self, state_vector: &[u8]) -> PeerResult<Vec<u8>> {
        let sv = y_octo::StateVector::decode_v1(state_vector).map_err(octo_err("state vector"))?;
        self.lock()?.encode_state_as_update_v1(&sv).map_err(octo_err("encode"))
    }

    fn text(&self, root: &str) -> PeerResult<String> {
        Ok(self.lock()?.get_or_create_text(root).map_err(octo_err("text root"))?.to_string())
    }

    fn delta(&self, root: &str) -> PeerResult<Vec<Value>> {
        let text = self.lock()?.get_or_create_text(root).map_err(octo_err("text root"))?;
        Ok(octo_delta_json(&text.to_delta()))
    }

    fn replace_text(&self, root: &str, chunks: &[Value]) -> PeerResult<Vec<u8>> {
        let mut ops = Vec::new();
        for chunk in chunks {
            let Some(text) = chunk.get("insert").and_then(Value::as_str) else {
                return Err("the restore prototype restores text only".to_string());
            };
            let attrs = attrs_of(chunk);
            ops.push(y_octo::TextDeltaOp::Insert {
                insert: y_octo::TextInsert::Text(text.to_string()),
                format: (!attrs.is_empty()).then(|| octo_attrs(&attrs)),
            });
        }
        self.edit(root, |t| {
            let length = t.len();
            t.remove(0, length)?;
            t.apply_delta(&ops)
        })
    }
}
