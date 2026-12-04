//! What the server keeps for a subscription with `expand` (spec section 6), and the `expanded` list of its
//! snapshot.
//!
//! The server keeps the plan only: the snapshot's rows go to the client and are not kept. The nodes are not
//! followed after the snapshot yet; the members of the root and of each node that the live feed of spec
//! section 6.5 needs (ids, link values, fingerprints) are not kept either. So the memory of one expansion is
//! that of its plan: at most `MAX_EXPAND_PATHS` times `MAX_EXPAND_DEPTH` nodes, each with a path of at most
//! `MAX_EXPAND_PATH_BYTES` bytes.
use ferrobase_data::{ExpandPlan, Link, NodeRows};

use crate::protocol::ExpandedNode;

/// The expansion of one subscription: the nodes that its `expand` names, from `Schema::expand_plan`.
pub(crate) struct Expansion {
    /// The nodes, in breadth-first order.
    plan: ExpandPlan,
}

impl Expansion {
    /// The expansion of a subscription whose snapshot read `plan`.
    pub(crate) fn new(plan: ExpandPlan) -> Expansion {
        Expansion { plan }
    }

    /// The `expanded` list of the snapshot: one entry for each node, in the plan's (breadth-first) order,
    /// with the node's rows from `nodes` (one entry for each node, in the same order). A back node has its
    /// capped parents (an empty list when none); a forward node has no `capped`.
    pub(crate) fn snapshot_nodes(&self, nodes: Vec<NodeRows>) -> Vec<ExpandedNode> {
        self.plan
            .nodes()
            .iter()
            .zip(nodes)
            .map(|(node, NodeRows { rows, capped })| ExpandedNode {
                path: node.path.clone(),
                collection: node.collection.to_string(),
                rows,
                capped: match node.link {
                    Link::Forward { .. } => None,
                    Link::Back { .. } => Some(capped),
                },
            })
            .collect()
    }
}
