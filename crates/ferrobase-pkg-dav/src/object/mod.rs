//! What calendar objects and contacts share (plan dav-3): the values of the index columns of one object and their
//! mark ([`mark`], spec 16.3, ruling 6). The PUT pipeline, the GET and the merge come with the tasks that follow.

pub mod mark;

use std::collections::BTreeMap;

/// The values of the index columns of one object, by the spec's key (ruling 6). A value is JSON as the column stores it.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexValues(pub BTreeMap<&'static str, serde_json::Value>);
