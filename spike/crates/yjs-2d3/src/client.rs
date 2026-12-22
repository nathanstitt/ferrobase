//! A client document of S1-S4 and S6 (yrs, a stand-in for a JavaScript Yjs client): it sets keys of a `Y.Map` root,
//! and each edit is one transaction that gives its update. All its values are the spike's own made-up text.
use serde_json::Value;

pub struct MapClient {
    doc: yrs::Doc,
}

impl MapClient {
    pub fn new(client: u64) -> MapClient {
        MapClient {
            doc: yrs::Doc::with_options(yrs::Options {
                client_id: yrs::ClientID::new(client),
                offset_kind: yrs::OffsetKind::Utf16,
                skip_gc: false,
                ..yrs::Options::default()
            }),
        }
    }

    /// Sets `key` of the map root `root` to `value`; the update of the transaction.
    pub fn set(&self, root: &str, key: &str, value: &str) -> Vec<u8> {
        self.set_many(root, std::iter::once((key.to_string(), value.to_string())))
    }

    /// Sets many keys in one transaction; its update.
    pub fn set_many(&self, root: &str, pairs: impl Iterator<Item = (String, String)>) -> Vec<u8> {
        use yrs::{Map, Transact};
        let map = self.doc.get_or_insert_map(root);
        let mut txn = self.doc.transact_mut();
        for (key, value) in pairs {
            map.insert(&mut txn, key, value);
        }
        txn.encode_update_v1()
    }

    pub fn apply(&self, update: &[u8]) -> Result<(), String> {
        use yrs::Transact;
        use yrs::updates::decoder::Decode;
        let update = yrs::Update::decode_v1(update).map_err(|_| "client: decode refused".to_string())?;
        self.doc.transact_mut().apply_update(update).map_err(|_| "client: apply refused".to_string())
    }

    pub fn state_vector(&self) -> Vec<u8> {
        use yrs::updates::encoder::Encode;
        use yrs::{ReadTxn, Transact};
        self.doc.transact().state_vector().encode_v1()
    }

    /// The diff against a state vector.
    pub fn diff(&self, state_vector: &[u8]) -> Result<Vec<u8>, String> {
        use yrs::updates::decoder::Decode;
        use yrs::{ReadTxn, Transact};
        let sv = yrs::StateVector::decode_v1(state_vector).map_err(|_| "client: state vector refused".to_string())?;
        Ok(self.doc.transact().encode_state_as_update_v1(&sv))
    }

    /// The full state.
    pub fn state(&self) -> Vec<u8> {
        use yrs::{ReadTxn, Transact};
        self.doc.transact().encode_state_as_update_v1(&yrs::StateVector::default())
    }

    /// The JSON of the map root `root`.
    pub fn map_json(&self, root: &str) -> Value {
        use yrs::Transact;
        use yrs::types::ToJson;
        let map = self.doc.get_or_insert_map(root);
        serde_json::to_value(map.to_json(&self.doc.transact())).unwrap_or(Value::String("unserializable".to_string()))
    }
}

/// The keys of a map read (`Engine::map_of` or [`MapClient::map_json`]).
pub fn keys_of(map: &Value) -> std::collections::BTreeSet<String> {
    map.as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default()
}
