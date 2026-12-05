//! Expand paths and the expand plan (spec section 6.2): which related rows a subscription reads, as a
//! tree of nodes, computed from the schema and the path list alone.
//!
//! The plan has no user and no data, so its refusals are the same for every user and reveal nothing.
use std::collections::BTreeMap;

use crate::{
    names::{CollectionName, PackageName, RowId},
    order::WindowEnd,
    scalar::Row,
    schema::{Collection, FieldType, Schema},
};

/// The marker between the collection and the field of a back-relation segment.
const VIA: &str = "_via_";

/// The most segments of one path.
pub const MAX_EXPAND_DEPTH: usize = 3;

/// The most paths of one subscription.
pub const MAX_EXPAND_PATHS: usize = 16;

/// The most children that one parent keeps in a back-relation node.
pub const MAX_BACK_RELATION_ROWS: usize = 1_000;

/// The most bytes of one path. A longer path is refused before it is parsed, with a message that does not
/// hold the path, so that an error text never echoes a large input.
pub const MAX_EXPAND_PATH_BYTES: usize = 256;

/// The most bytes of the rows of one `expanded` (spec section 10.4): the rows of every node, each counted
/// as its JSON and a comma, while they are read; the root rows do not count. A node that would pass it is
/// left out, with every node under it. The answer is built in memory and sent as one frame, so this
/// bounds the memory of one `expanded`. `Database::query_children` refuses more than this with
/// `QueryError::ExpandTooLarge`.
pub const MAX_EXPANDED_BYTES: usize = 16 * 1_048_576;

/// The bounds of one expansion (spec section 10.4). A node above `node_rows` rows, or a node that would make
/// the rows of all nodes pass `bytes`, is left out with every node under it; it is never an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpandLimits {
    /// The most children of one parent in a back node; a parent with more is capped.
    pub back_relation_rows: usize,
    /// The most rows of one node.
    pub node_rows: usize,
    /// The most bytes of the rows of all nodes as JSON.
    pub bytes: usize,
}

impl Default for ExpandLimits {
    /// The limits of the spec: [`MAX_BACK_RELATION_ROWS`], `MAX_SNAPSHOT_ROWS` and [`MAX_EXPANDED_BYTES`].
    fn default() -> Self {
        ExpandLimits {
            back_relation_rows: MAX_BACK_RELATION_ROWS,
            node_rows: crate::database::MAX_SNAPSHOT_ROWS,
            bytes: MAX_EXPANDED_BYTES,
        }
    }
}

/// The rows of one node of an expansion.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeRows {
    /// The index of the node in [`ExpandPlan::nodes`]. A node that is left out has no `NodeRows`, so the
    /// index tells which node this is.
    pub node: usize,
    /// The rows of the node that the user may read, projected for the user, in id order (byte by byte).
    pub rows: Vec<Row>,
    /// For a back node: the parents that have more readable children than the cap, in id order. Empty
    /// for a forward node.
    pub capped: Vec<RowId>,
}

/// The root rows of a subscription and the rows of every node of its expand plan, from one read
/// transaction (spec section 6.4).
#[derive(Debug, Clone, PartialEq)]
pub struct ExpandedSnapshot {
    /// The root rows, as `Database::query` (in id order) or `Database::query_ordered` (in the order)
    /// gives them.
    pub rows: Vec<Row>,
    /// The end of the window for an ordered root; `None` for a root with no order.
    pub end: Option<WindowEnd>,
    /// One entry for each node of the plan that is not left out (spec section 10.4), in plan order.
    pub nodes: Vec<NodeRows>,
    /// The sequence number of the last commit that every row includes.
    pub seq: u64,
}

/// The children of some parents in a back node (`Database::query_children`).
#[derive(Debug, Clone, PartialEq)]
pub struct Children {
    /// The readable children, at most the cap for each parent, projected for the user, in id order.
    pub rows: Vec<Row>,
    /// The parents that have more readable children than the cap, in id order.
    pub capped: Vec<RowId>,
    /// The sequence number of the last commit that the rows include.
    pub seq: u64,
}

/// How a node's rows relate to its parent's rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// The parent rows' relation field `field`; the node's rows are its targets.
    Forward {
        /// The relation field of the parent collection.
        field: String,
    },
    /// The node collection's relation field `field`, which targets the parent's collection.
    Back {
        /// The relation field of the node collection.
        field: String,
    },
}

/// One node of an expand plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandNode {
    /// The path from the root to this node: its segments joined with `.`.
    pub path: String,
    /// The index of the parent node in [`ExpandPlan::nodes`]; `None` when the parent is the root.
    pub parent: Option<usize>,
    /// The collection of the node's rows.
    pub collection: CollectionName,
    /// How the node's rows relate to the parent's rows.
    pub link: Link,
}

/// The nodes of an expansion.
///
/// Only `Schema::expand_plan` makes one, so every plan passed the checks of spec section 6.2 (depth, path
/// count, no hidden link, an index on each back field) for its root; a plan cannot be built by hand:
///
/// ```compile_fail,E0451
/// let plan = ferrobase_data::ExpandPlan { nodes: Vec::new() };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandPlan {
    /// Breadth-first: by depth, then by first appearance in the path list. Every parent is before its children.
    pub(crate) nodes: Vec<ExpandNode>,
}

impl ExpandPlan {
    /// The nodes, in breadth-first order: by depth, then by first appearance in the path list. Every
    /// parent is before its children.
    #[must_use]
    pub fn nodes(&self) -> &[ExpandNode] {
        &self.nodes
    }

    /// The nodes whose parent is `parent` (`None`: the root), with their indexes, in node order.
    #[must_use = "the nodes are found only when the iterator is read"]
    pub fn children(&self, parent: Option<usize>) -> impl Iterator<Item = (usize, &ExpandNode)> {
        self.nodes.iter().enumerate().filter(move |(_, node)| node.parent == parent)
    }

    /// The fields of `parent`'s rows (`None`: the root's) that its forward children read, each once, in node order.
    #[must_use]
    pub fn link_fields(&self, parent: Option<usize>) -> Vec<&str> {
        let mut fields: Vec<&str> = Vec::new();
        for (_, node) in self.children(parent) {
            if let Link::Forward { field } = &node.link
                && !fields.contains(&field.as_str())
            {
                fields.push(field);
            }
        }
        fields
    }
}

/// Why a list of expand paths is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ExpandError {
    /// The list has no path.
    #[error("expand needs at least one path")]
    NoPaths,
    /// The list has more than `limit` paths.
    #[error("expand has more than {limit} paths")]
    TooManyPaths {
        /// The most paths ([`MAX_EXPAND_PATHS`]).
        limit: usize,
    },
    /// A path has more than `limit` bytes. The message does not hold the path.
    #[error("a path of expand has more than {limit} bytes")]
    PathTooLong {
        /// The most bytes of a path ([`MAX_EXPAND_PATH_BYTES`]).
        limit: usize,
    },
    /// The path is empty or has an empty segment.
    #[error("the path \"{path}\" has an empty segment")]
    EmptySegment {
        /// The path as given.
        path: String,
    },
    /// The path has more than `limit` segments.
    #[error("the path \"{path}\" has more than {limit} segments")]
    TooDeep {
        /// The path as given.
        path: String,
        /// The most segments ([`MAX_EXPAND_DEPTH`]).
        limit: usize,
    },
    /// The root collection is not in the schema.
    #[error("unknown collection \"{collection}\"")]
    UnknownRoot {
        /// The root collection.
        collection: CollectionName,
    },
    /// The segment names no field, and no back-relation, of its collection.
    #[error(
        "the segment \"{segment}\" of the path \"{path}\" names no relation (a back-relation is \"<collection>_via_<field>\", split at the last \"_via_\")"
    )]
    UnknownSegment {
        /// The path as given.
        path: String,
        /// The segment.
        segment: String,
    },
    /// The field of the segment is not of type `relation`.
    #[error("the segment \"{segment}\" of the path \"{path}\" is not a relation field")]
    NotARelation {
        /// The path as given.
        path: String,
        /// The segment.
        segment: String,
    },
    /// The relation field of a back-relation segment does not point to the collection before it.
    #[error("the segment \"{segment}\" of the path \"{path}\" names a relation field that does not point to the collection before it")]
    WrongTarget {
        /// The path as given.
        path: String,
        /// The segment.
        segment: String,
    },
    /// The collection of a back-relation segment is in another package than the collection before it.
    #[error("the segment \"{segment}\" of the path \"{path}\" names a collection of another package")]
    OtherPackage {
        /// The path as given.
        path: String,
        /// The segment.
        segment: String,
    },
    /// More than one relation has the name of the segment: a forward field, or a split at another `_via_`.
    #[error("the segment \"{segment}\" of the path \"{path}\" names more than one relation")]
    AmbiguousSegment {
        /// The path as given.
        path: String,
        /// The segment.
        segment: String,
    },
    /// The path goes through a relation field that has a field read rule: the expansion would show which row the hidden value names.
    #[error("the path \"{path}\" goes through the field \"{field}\", which has a read rule")]
    HiddenLink {
        /// The path as given.
        path: String,
        /// The field.
        field: String,
    },
    /// A back-relation reads the child collection by a field that is the first column of no index.
    #[error("the path \"{path}\" reads \"{collection}\" by the field \"{field}\", which has no index: declare an index on the field")]
    UnindexedLink {
        /// The path as given.
        path: String,
        /// The child collection.
        collection: CollectionName,
        /// The relation field of the child collection.
        field: String,
    },
}

/// A segment read against one collection: the collection of its rows and how they relate to the parent's.
struct Resolved {
    collection: CollectionName,
    link: Link,
}

/// The positions of `_via_` in `segment`, also where two of them overlap, with a non-empty text before
/// and after. Each one is a place where a back-relation segment can split.
fn via_splits(segment: &str) -> Vec<usize> {
    let bytes = segment.as_bytes();
    (1..bytes.len()).filter(|&at| bytes[at..].starts_with(VIA.as_bytes()) && at + VIA.len() < bytes.len()).collect()
}

/// The collection that a back-relation segment names in the package of `current`, or in core for a core collection.
fn back_child<'a>(schema: &'a Schema, current: &CollectionName, short: &str) -> Option<(CollectionName, &'a Collection)> {
    let package = current.package().cloned().unwrap_or_else(PackageName::core);
    let name = CollectionName::new(&package, short).ok()?;
    let collection = schema.collections.get(&name)?;
    Some((name, collection))
}

/// What a segment names, or why it names nothing or more than one thing. It checks only what the
/// schema says of the relation: the read rule and the index are checked on the one reading that is left.
fn resolve(schema: &Schema, path: &str, current: &CollectionName, segment: &str) -> Result<Resolved, ExpandError> {
    let fail = |build: fn(String, String) -> ExpandError| build(path.to_string(), segment.to_string());
    let Some(parent) = schema.collections.get(current) else {
        return Err(ExpandError::UnknownRoot { collection: current.clone() });
    };
    let field_of = |collection: &Collection, field: &str| collection.fields.get(field).map(|field| field.field_type.clone());

    let forward = match field_of(parent, segment) {
        Some(FieldType::Relation { target, .. }) => {
            Some(Resolved { collection: target, link: Link::Forward { field: segment.to_string() } })
        }
        _ => None,
    };
    let splits = via_splits(segment);
    let back_readings: Vec<(usize, Resolved)> = splits
        .iter()
        .filter_map(|&at| {
            let (child_name, child) = back_child(schema, current, &segment[..at])?;
            let field = &segment[at + VIA.len()..];
            match field_of(child, field) {
                Some(FieldType::Relation { target, .. }) if &target == current => {
                    Some((at, Resolved { collection: child_name, link: Link::Back { field: field.to_string() } }))
                }
                _ => None,
            }
        })
        .collect();

    if usize::from(forward.is_some()) + back_readings.len() > 1 {
        return Err(fail(|path, segment| ExpandError::AmbiguousSegment { path, segment }));
    }
    if let Some(forward) = forward {
        return Ok(forward);
    }
    if let Some((at, reading)) = back_readings.into_iter().next() {
        // The one reading splits at an earlier `_via_`: the rule splits at the last one, so the segment names nothing.
        return if Some(&at) == splits.last() {
            Ok(reading)
        } else {
            Err(fail(|path, segment| ExpandError::UnknownSegment { path, segment }))
        };
    }

    // Nothing is named: say why, from the forward field or from the split at the last `_via_`.
    if parent.fields.contains_key(segment) {
        return Err(fail(|path, segment| ExpandError::NotARelation { path, segment }));
    }
    let Some(&at) = splits.last() else {
        return Err(fail(|path, segment| ExpandError::UnknownSegment { path, segment }));
    };
    let (short, field) = (&segment[..at], &segment[at + VIA.len()..]);
    let Some((_, child)) = back_child(schema, current, short) else {
        let elsewhere = schema.collections.keys().any(|name| name.short() == short && name.package() != current.package());
        return Err(if elsewhere {
            fail(|path, segment| ExpandError::OtherPackage { path, segment })
        } else {
            fail(|path, segment| ExpandError::UnknownSegment { path, segment })
        });
    };
    Err(match field_of(child, field) {
        None => fail(|path, segment| ExpandError::UnknownSegment { path, segment }),
        Some(FieldType::Relation { .. }) => fail(|path, segment| ExpandError::WrongTarget { path, segment }),
        Some(_) => fail(|path, segment| ExpandError::NotARelation { path, segment }),
    })
}

/// The checks of the one relation that a segment names: no field read rule (it would show which row the
/// hidden value names) and, for a back-relation, an index that starts with the field (the children are
/// read by it for each chunk of parents, on every snapshot and every follow).
fn check_link(schema: &Schema, path: &str, current: &CollectionName, resolved: &Resolved) -> Result<(), ExpandError> {
    let (owner, field) = match &resolved.link {
        Link::Forward { field } => (current, field),
        Link::Back { field } => (&resolved.collection, field),
    };
    let Some(collection) = schema.collections.get(owner) else {
        return Err(ExpandError::UnknownRoot { collection: owner.clone() });
    };
    if collection.fields.get(field).is_some_and(|definition| definition.read.is_some()) {
        return Err(ExpandError::HiddenLink { path: path.to_string(), field: field.clone() });
    }
    if matches!(resolved.link, Link::Back { .. }) && !collection.leads_index(field) {
        return Err(ExpandError::UnindexedLink { path: path.to_string(), collection: owner.clone(), field: field.clone() });
    }
    Ok(())
}

pub(crate) fn plan(schema: &Schema, root: &CollectionName, paths: &[String]) -> Result<ExpandPlan, ExpandError> {
    if paths.is_empty() {
        return Err(ExpandError::NoPaths);
    }
    if paths.len() > MAX_EXPAND_PATHS {
        return Err(ExpandError::TooManyPaths { limit: MAX_EXPAND_PATHS });
    }
    if paths.iter().any(|path| path.len() > MAX_EXPAND_PATH_BYTES) {
        return Err(ExpandError::PathTooLong { limit: MAX_EXPAND_PATH_BYTES });
    }
    if !schema.collections.contains_key(root) {
        return Err(ExpandError::UnknownRoot { collection: root.clone() });
    }

    // Nodes in the order of first appearance, with the parent as an index into this list.
    let mut found: Vec<ExpandNode> = Vec::new();
    let mut by_path: BTreeMap<String, usize> = BTreeMap::new();
    for path in paths {
        let segments: Vec<&str> = path.split('.').collect();
        if segments.iter().any(|segment| segment.is_empty()) {
            return Err(ExpandError::EmptySegment { path: path.clone() });
        }
        if segments.len() > MAX_EXPAND_DEPTH {
            return Err(ExpandError::TooDeep { path: path.clone(), limit: MAX_EXPAND_DEPTH });
        }
        let (mut parent, mut collection) = (None, root.clone());
        for (depth, segment) in segments.iter().enumerate() {
            let prefix = segments[..=depth].join(".");
            let index = match by_path.get(&prefix) {
                Some(&index) => index,
                None => {
                    let resolved = resolve(schema, path, &collection, segment)?;
                    check_link(schema, path, &collection, &resolved)?;
                    found.push(ExpandNode { path: prefix.clone(), parent, collection: resolved.collection, link: resolved.link });
                    by_path.insert(prefix, found.len() - 1);
                    found.len() - 1
                }
            };
            collection = found[index].collection.clone();
            parent = Some(index);
        }
    }

    // Breadth-first: by depth, and by first appearance within a depth (the sort is stable).
    let depth = |node: &ExpandNode| node.path.split('.').count();
    let mut order: Vec<usize> = (0..found.len()).collect();
    order.sort_by_key(|&index| depth(&found[index]));
    let mut position = vec![0; found.len()];
    for (new, &old) in order.iter().enumerate() {
        position[old] = new;
    }
    let nodes = order
        .into_iter()
        .map(|old| {
            let node = &found[old];
            ExpandNode { parent: node.parent.map(|parent| position[parent]), ..node.clone() }
        })
        .collect();
    Ok(ExpandPlan { nodes })
}
