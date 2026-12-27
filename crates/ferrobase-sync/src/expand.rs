//! Expand as a prefetch (spec 2b, Part B, section 10): the server reads the rows related to the rows of one
//! frame at that moment, sends them as the frame's `expanded`, and keeps nothing. This module shapes
//! `expanded` from the nodes that the data crate reads (`ferrobase_data::NodeRows`), splits the nodes of
//! one read of many rows into the nodes of each row (the prefetch of the `change` frames of one commit), and
//! finds the forward link fields that an update changed.
use std::collections::{BTreeSet, HashMap, HashSet};

use ferrobase_data::{ExpandPlan, Link, NodeRows, Row, Value};

use crate::protocol::ExpandedNode;

/// The `expanded` list of a frame: one entry for each node that the read did not leave out, in plan order
/// (breadth-first), with the node's path and collection. A back node has its `capped` parents (an empty
/// list when none); a forward node has no `capped`.
pub(crate) fn expanded(plan: &ExpandPlan, nodes: Vec<NodeRows>) -> Vec<ExpandedNode> {
    nodes
        .into_iter()
        .filter_map(|NodeRows { node, rows, capped }| {
            let node = plan.nodes().get(node)?;
            Some(ExpandedNode {
                path: node.path.clone(),
                collection: node.collection.to_string(),
                rows,
                capped: match node.link {
                    Link::Forward { .. } => None,
                    Link::Back { .. } => Some(capped),
                },
            })
        })
        .collect()
}

/// The text value of `field` in `row`: a link value, or the id for `id`.
fn text<'a>(row: &'a Row, field: &str) -> Option<&'a str> {
    match row.get(field) {
        Some(Value::Text(value)) => Some(value.as_str()),
        _ => None,
    }
}

/// The forward link fields at depth 1 of `plan` (the fields of the root's rows that its forward nodes read)
/// whose value in `new` differs from the value in `old`. Empty when no such field changed: the update then
/// gets no `expanded`.
pub(crate) fn changed_links(plan: &ExpandPlan, old: &Row, new: &Row) -> BTreeSet<String> {
    plan.link_fields(None).into_iter().filter(|field| old.get(*field) != new.get(*field)).map(str::to_string).collect()
}

/// Splits the nodes of ONE read of the parent rows `rows` (`Database::expand_rows`) into the nodes of each
/// row, in the order of `rows`: for each row, the rows of each node that the row reaches through the plan,
/// as a read of that row alone gives them.
///
/// A node of a row holds, from the node of the read, the rows that link to the row's own rows of the parent
/// node (for the root: the row itself): for a forward node on the field `f`, the rows whose id is a value of
/// `f` in those parent rows; for a back node on the child's field `f`, the rows whose `f` is the id of one of
/// them, and the capped parents among them. The cap of a back node counts for each parent, so a parent has the
/// same first children in both reads. A node that the read left out has no entry for any row, nor has a node
/// under it. (The bounds of rows and bytes of the left-out rule count the whole read, so a row can lose a
/// node that a read of that row alone would keep: the prefetch is then smaller, never different.)
pub(crate) fn split(plan: &ExpandPlan, rows: &[Row], nodes: &[NodeRows]) -> Vec<Vec<NodeRows>> {
    let read: HashMap<usize, &NodeRows> = nodes.iter().map(|node| (node.node, node)).collect();
    rows.iter()
        .map(|row| {
            // The row's own rows of each node of the plan so far; `None` for a node that it does not reach.
            let mut own: Vec<Option<NodeRows>> = Vec::with_capacity(plan.nodes().len());
            for (index, node) in plan.nodes().iter().enumerate() {
                let parents: Option<&[Row]> = match node.parent {
                    None => Some(std::slice::from_ref(row)),
                    Some(parent) => own.get(parent).and_then(Option::as_ref).map(|parent| parent.rows.as_slice()),
                };
                let mine = match (parents, read.get(&index)) {
                    (Some(parents), Some(all)) => Some(rows_of(&node.link, parents, all)),
                    _ => None,
                };
                own.push(mine);
            }
            own.into_iter().flatten().collect()
        })
        .collect()
}

/// The rows of the node `all` of a read that link to `parents`, as `split` describes.
fn rows_of(link: &Link, parents: &[Row], all: &NodeRows) -> NodeRows {
    match link {
        Link::Forward { field } => {
            let keys: HashSet<&str> = parents.iter().filter_map(|parent| text(parent, field)).collect();
            let rows = all.rows.iter().filter(|row| text(row, "id").is_some_and(|id| keys.contains(id))).cloned().collect();
            NodeRows { node: all.node, rows, capped: Vec::new() }
        }
        Link::Back { field } => {
            let ids: HashSet<&str> = parents.iter().filter_map(|parent| text(parent, "id")).collect();
            let rows = all.rows.iter().filter(|row| text(row, field).is_some_and(|parent| ids.contains(parent))).cloned().collect();
            let capped = all.capped.iter().filter(|parent| ids.contains(parent.as_str())).cloned().collect();
            NodeRows { node: all.node, rows, capped }
        }
    }
}

#[cfg(test)]
mod tests {
    use ferrobase_data::{CollectionName, PackageName, RowId, Schema, test_id};

    use super::*;

    fn row(cells: &[(&str, Option<&str>)]) -> Row {
        cells.iter().map(|(field, name)| ((*field).to_string(), name.map_or(Value::Null, |name| Value::Text(test_id(name))))).collect()
    }

    /// `notes.author` and `notes.editor` to `authors`; `comments.note` to `notes` (indexed) and `comments.author`
    /// to `authors`.
    fn plan(paths: &[&str]) -> ExpandPlan {
        let schema = Schema::from_compiled(
            &PackageName::parse("demo").unwrap(),
            r#"{"formatVersion":7,"collections":{
                "authors":{"fields":{},"indexes":[],"rules":{"read":{}}},
                "notes":{"fields":{"author":{"type":"relation","target":"authors","onDelete":"setNull","required":false},
                                   "editor":{"type":"relation","target":"authors","onDelete":"setNull","required":false}},
                         "indexes":[],"rules":{"read":{}}},
                "comments":{"fields":{"note":{"type":"relation","target":"notes","onDelete":"cascade","required":false},
                                      "author":{"type":"relation","target":"authors","onDelete":"setNull","required":false}},
                            "indexes":[{"fields":["note"],"unique":false}],"rules":{"read":{}}}}}"#,
        )
        .unwrap();
        let paths: Vec<String> = paths.iter().map(ToString::to_string).collect();
        schema.expand_plan(&CollectionName::parse("demo/notes").unwrap(), &paths).unwrap()
    }

    /// Each node of each row, as (node, ids, number of capped parents).
    fn shape(split: &[Vec<NodeRows>]) -> Vec<Vec<(usize, Vec<String>, usize)>> {
        let ids = |node: &NodeRows| node.rows.iter().map(|row| text(row, "id").unwrap().to_string()).collect();
        split.iter().map(|nodes| nodes.iter().map(|node| (node.node, ids(node), node.capped.len())).collect()).collect()
    }

    /// Each row gets the rows that it reaches through its own links, at every depth, and its own capped
    /// parents; a row with a null link reaches no row. A node that the read left out has no entry for any
    /// row, nor has the node under it.
    #[test]
    fn the_nodes_of_one_read_split_into_the_nodes_of_each_row() {
        let plan = plan(&["author", "comments_via_note", "comments_via_note.author"]);
        let rows = [
            row(&[("id", Some("n1")), ("author", Some("a1"))]),
            row(&[("id", Some("n2")), ("author", Some("a1"))]),
            row(&[("id", Some("n3")), ("author", None)]),
        ];
        let nodes = vec![
            NodeRows { node: 0, rows: vec![row(&[("id", Some("a1"))])], capped: Vec::new() },
            NodeRows {
                node: 1,
                rows: vec![
                    row(&[("id", Some("c1")), ("note", Some("n1")), ("author", Some("a2"))]),
                    row(&[("id", Some("c2")), ("note", Some("n2")), ("author", Some("a3"))]),
                    row(&[("id", Some("c3")), ("note", Some("n1")), ("author", Some("a3"))]),
                ],
                capped: vec![RowId::from(test_id("n1").as_str())],
            },
            NodeRows { node: 2, rows: vec![row(&[("id", Some("a2"))]), row(&[("id", Some("a3"))])], capped: Vec::new() },
        ];
        let id = test_id;
        assert_eq!(
            shape(&split(&plan, &rows, &nodes)),
            [
                vec![(0, vec![id("a1")], 0), (1, vec![id("c1"), id("c3")], 1), (2, vec![id("a2"), id("a3")], 0)],
                vec![(0, vec![id("a1")], 0), (1, vec![id("c2")], 0), (2, vec![id("a3")], 0)],
                vec![(0, vec![], 0), (1, vec![], 0), (2, vec![], 0)],
            ]
        );
        // The back node is left out: so is the node under it, and the forward node keeps its entry.
        assert_eq!(shape(&split(&plan, &rows[..1], &nodes[..1])), [vec![(0, vec![id("a1")], 0)]]);
    }

    #[test]
    fn an_update_changes_the_links_whose_value_differs() {
        let plan = plan(&["author", "editor", "comments_via_note"]);
        let old = row(&[("id", Some("n1")), ("author", Some("a1")), ("editor", Some("a1"))]);
        let new = row(&[("id", Some("n1")), ("author", Some("a2")), ("editor", Some("a1"))]);
        assert_eq!(changed_links(&plan, &old, &new), BTreeSet::from(["author".to_string()]));
        assert!(changed_links(&plan, &old, &old).is_empty());
        let cleared = row(&[("id", Some("n1")), ("author", Some("a1")), ("editor", None)]);
        assert_eq!(changed_links(&plan, &old, &cleared), BTreeSet::from(["editor".to_string()]));
    }
}
