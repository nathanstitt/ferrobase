//! The dependency check of an update against a state vector (plan 2d-3 Task 7 fix round 6, M-1), built on the raw wire
//! reader of the scan (`server_id`). Task 15 adds `split_update` to this file.
//!
//! A server append depends only on the committed state of its room: the room checks it with [`check_dependencies`]
//! against the state vector of that state, so no `_yjs_updates` row holds content that waits for a dependency.

use std::collections::BTreeMap;

use crate::doc::DocError;
use crate::server_id::{WireStruct, clocks_of, read_update};

/// The structs of one client of an update, as (start clock, end clock, index of the node), in clock order.
type Runs = Vec<(u64, u64, usize)>;

/// One struct of the update that is not a Skip: the ids that it needs.
struct Node {
    needs: Vec<(u64, u64)>,
}

/// `InvalidUpdate` when a dependency of `update` is in neither the update nor `room_state_vector`: the origin, the right
/// origin or the parent id of a struct, the struct before it of the same client (a group that starts past the clock of
/// its client with no struct for the gap, or a Skip that a later struct needs), or a delete range; or when the
/// dependencies of the update make a loop. The cost is the size of the update; no document is built.
///
/// # Errors
/// [`DocError::InvalidUpdate`] for a missing dependency, a loop, or bytes that the wire grammar of the scan refuses.
pub fn check_dependencies(update: &[u8], room_state_vector: &[u8]) -> Result<(), DocError> {
    let held = clocks_of(room_state_vector)?;
    let read = read_update(update)?;
    let clock_of = |client: u64| held.get(&client).copied().unwrap_or(0);
    let mut nodes: Vec<Node> = Vec::new();
    let mut runs: BTreeMap<u64, Runs> = BTreeMap::new();
    for (client, start, structs) in &read.groups {
        let (client, mut clock) = (*client, *start);
        // The clocks of the client before `clock` must be held: in the state, or by the struct before it in the update.
        let mut before = false;
        for WireStruct { length, skip, origin, right_origin, parent } in structs {
            let end = clock + length;
            if *skip {
                // A Skip is a gap: a later struct of the group needs its clocks in the state.
                before = false;
                clock = end;
                continue;
            }
            if !before && clock > clock_of(client) {
                return Err(DocError::InvalidUpdate);
            }
            let mut needs: Vec<(u64, u64)> = [origin, right_origin, parent].into_iter().flatten().copied().collect();
            if before && clock > 0 {
                // The struct before it in the update: an edge of the loop check.
                needs.push((client, clock - 1));
            }
            let index = nodes.len();
            nodes.push(Node { needs });
            runs.entry(client).or_default().push((clock, end, index));
            before = true;
            clock = end;
        }
    }
    // The node of the update that holds the clock `clock` of `client`, when one does.
    let node_of = |client: u64, clock: u64| -> Option<usize> {
        let runs = runs.get(&client)?;
        let at = runs.partition_point(|(_, end, _)| *end <= clock);
        runs.get(at).filter(|(start, _, _)| *start <= clock).map(|(_, _, index)| *index)
    };
    // Each dependency is in the state or in the update; the edges of the loop check go to the nodes of the update.
    let mut edges: Vec<Vec<usize>> = Vec::with_capacity(nodes.len());
    for node in &nodes {
        let mut targets = Vec::new();
        for (client, clock) in &node.needs {
            if *clock < clock_of(*client) {
                continue;
            }
            match node_of(*client, *clock) {
                Some(target) => targets.push(target),
                None => return Err(DocError::InvalidUpdate),
            }
        }
        edges.push(targets);
    }
    for (client, ranges) in &read.deletes {
        for (start, length) in ranges {
            if !held_range(clock_of(*client), runs.get(client), *start, start + length) {
                return Err(DocError::InvalidUpdate);
            }
        }
    }
    if has_loop(&edges) {
        return Err(DocError::InvalidUpdate);
    }
    Ok(())
}

/// True when each clock of `[start, end)` is below `state` or in a run of the update.
fn held_range(state: u64, runs: Option<&Runs>, start: u64, end: u64) -> bool {
    // The first clock of the range that the state does not hold.
    let mut from = start.max(state.min(end));
    for (run_start, run_end, _) in runs.into_iter().flatten() {
        if from >= end {
            break;
        }
        if *run_end <= from {
            continue;
        }
        if *run_start > from {
            return false;
        }
        from = *run_end;
    }
    from >= end
}

/// True when the graph `edges` (each node's dependencies in the update) has a loop: an iterative depth-first search
/// with three colors, so a long chain does not grow the stack.
fn has_loop(edges: &[Vec<usize>]) -> bool {
    // 0: not seen; 1: on the path; 2: done.
    let mut color = vec![0u8; edges.len()];
    for root in 0..edges.len() {
        if color[root] != 0 {
            continue;
        }
        let mut path: Vec<(usize, usize)> = vec![(root, 0)];
        color[root] = 1;
        while let Some((node, next)) = path.last_mut() {
            let node = *node;
            match edges[node].get(*next) {
                Some(target) => {
                    *next += 1;
                    match color[*target] {
                        0 => {
                            color[*target] = 1;
                            path.push((*target, 0));
                        }
                        1 => return true,
                        _ => {}
                    }
                }
                None => {
                    color[node] = 2;
                    path.pop();
                }
            }
        }
    }
    false
}
