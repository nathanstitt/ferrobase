//! The edges of a lock row (ruling 15). **\[hard\]**
//!
//! The form: `{"<key>": {"range": "<as written>", "name": "<target>", "to": "<version>" | "app", "git": "<identity>"}}`,
//! compact, keys in order, `name` only for an alias and written between `range` and `to`, `git` only for an edge to a
//! git row and written after `to`. An edge has `name` or `git`, never both, and a `git` edge goes to a version.

use std::collections::BTreeMap;

use ferrobase_data::GitIdentity;
use serde_json::Value;

use super::{NpmError, NpmName, NpmVersion, clip};

/// The `to` text of an edge to the app's copy.
const APP: &str = "app";

/// Where an edge goes (ruling 15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdgeTarget {
    /// The row of this version of the target name.
    Version(String),
    /// The app's copy of a framework pin.
    App,
}

/// One edge of a lock row, keyed by its directory name (the npm name or the alias, ruling 15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    /// The spec as written.
    pub range: String,
    /// The target npm name of an alias; `None` for a plain edge.
    pub name: Option<String>,
    /// Where the edge goes.
    pub to: EdgeTarget,
    /// The identity of the git row that the edge goes to; `None` for a registry row or the app.
    pub git: Option<GitIdentity>,
}

impl Edge {
    /// The npm name of the row that the edge reaches: `name`, else the key.
    #[must_use]
    pub fn target<'a>(&'a self, key: &'a str) -> &'a str {
        self.name.as_deref().unwrap_or(key)
    }
}

/// The JSON text of the edges of a row, in key order.
#[must_use]
pub fn edges_json(edges: &BTreeMap<String, Edge>) -> String {
    let items: Vec<String> = edges
        .iter()
        .map(|(key, edge)| {
            let name = edge.name.as_deref().map_or_default(|name| format!(",\"name\":{}", quoted(name)));
            let to = match &edge.to {
                EdgeTarget::Version(version) => quoted(version),
                EdgeTarget::App => quoted(APP),
            };
            let git = edge.git.as_ref().map_or_default(|git| format!(",\"git\":{}", quoted(&git.text())));
            format!("{}:{{\"range\":{}{name},\"to\":{to}{git}}}", quoted(key), quoted(&edge.range))
        })
        .collect();
    format!("{{{}}}", items.join(","))
}

/// A JSON string literal.
fn quoted(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

/// The edges of a JSON text.
///
/// # Errors
/// `npm_metadata` for another form: not an object, an edge with a missing, extra or non-text field, a key or an alias
/// `name` that is not an npm name, a `to` that is neither `app` nor a version, a `git` that is not an identity, a `git`
/// with a `name` or with the `to` `app`.
pub fn parse_edges(text: &str) -> Result<BTreeMap<String, Edge>, NpmError> {
    let root: Value = ferrobase_json::from_str(text).map_err(|_| bad(text, "not JSON"))?;
    let root = root.as_object().ok_or_else(|| bad(text, "not an object"))?;
    let mut edges = BTreeMap::new();
    for (key, value) in root {
        NpmName::parse(key).map_err(|_| bad(text, "a key is not an npm name"))?;
        let fields = value.as_object().ok_or_else(|| bad(text, "an edge is not an object"))?;
        if fields.keys().any(|field| !matches!(field.as_str(), "range" | "name" | "to" | "git")) {
            return Err(bad(text, "an edge has a field other than range, name, to and git"));
        }
        let field = |name: &str| -> Result<Option<String>, NpmError> {
            match fields.get(name) {
                None => Ok(None),
                Some(Value::String(value)) => Ok(Some(value.clone())),
                Some(_) => Err(bad(text, "a field of an edge is not text")),
            }
        };
        let range = field("range")?.ok_or_else(|| bad(text, "an edge has no range"))?;
        let name = field("name")?;
        if let Some(name) = &name {
            NpmName::parse(name).map_err(|_| bad(text, "the name of an alias is not an npm name"))?;
        }
        let to = match field("to")?.ok_or_else(|| bad(text, "an edge has no to"))? {
            to if to == APP => EdgeTarget::App,
            to => {
                NpmVersion::parse(&to).map_err(|_| bad(text, "the to of an edge is not a version"))?;
                EdgeTarget::Version(to)
            }
        };
        let git = match field("git")? {
            None => None,
            Some(_) if name.is_some() => return Err(bad(text, "an edge has both name and git")),
            Some(_) if to == EdgeTarget::App => return Err(bad(text, "a git edge goes to the app")),
            Some(git) => Some(GitIdentity::parse(&git).map_err(|reason| bad(text, &format!("the git of an edge: {reason}")))?),
        };
        edges.insert(key.clone(), Edge { range, name, to, git });
    }
    Ok(edges)
}

fn bad(text: &str, reason: &str) -> NpmError {
    NpmError::new("npm_metadata", format!("the edges \"{}\" of a lock row: {reason}", clip(text)))
}
