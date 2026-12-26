//! The dependency check of an update against a state vector (plan 2d-3 Task 7 fix round 6, M-1), built on the raw wire
//! reader of the scan (`server_id`), and the split of a large update into slices in causal order ([`split_update`]).
//!
//! A server append depends only on the committed state of its room: the room checks it with [`check_dependencies`]
//! against the state vector of that state, so no `_yjs_updates` row holds content that waits for a dependency.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use crate::doc::DocError;
use crate::server_id::{WireStruct, clocks_of, read_update};

/// The largest slice size: 262,144 bytes. The slice size of the server is `min(yjs.maxUpdateBytes, SLICE_BYTES)`.
pub const SLICE_BYTES: usize = 262_144;

/// Splits an Update V1 into updates of at most `slice_bytes` each, in causal order (Task 7 fix round 2, I2-R1): the
/// origin, the right origin, the parent id and the earlier clocks of its own client of each struct are in
/// `room_state_vector`, in an earlier slice or in the same slice. Applied in order, the slices give the state of the
/// whole, and no slice leaves pending content. The bytes of each struct are copied as they are. An update of at most
/// `slice_bytes` gives itself. A struct, or a delete set, larger than `slice_bytes` is a slice alone. The delete set is
/// in the last slice.
///
/// # Errors
/// [`DocError::InvalidUpdate`] as [`check_dependencies`], which runs first for each size.
pub fn split_update(update: &[u8], slice_bytes: usize, room_state_vector: &[u8]) -> Result<Vec<Vec<u8>>, DocError> {
    check_dependencies(update, room_state_vector)?;
    if update.len() <= slice_bytes {
        return Ok(vec![update.to_vec()]);
    }
    let held = clocks_of(room_state_vector)?;
    let read = read_update(update)?;
    let mut parts: Vec<Part> = Vec::new();
    let mut runs: BTreeMap<u64, Runs> = BTreeMap::new();
    for (client, start, structs) in &read.groups {
        let mut clock = *start;
        for found in structs {
            let end = clock + found.length;
            // A Skip is not a part: a slice that needs the gap writes its own.
            if !found.skip {
                runs.entry(*client).or_default().push((clock, end, parts.len()));
                let bytes = update.get(found.at.0..found.at.1).ok_or(DocError::InvalidUpdate)?;
                parts.push(Part { client: *client, clock, length: found.length, bytes, wire: *found });
            }
            clock = end;
        }
    }
    let order = causal_order(&parts, &runs, &held)?;
    let deletes = update.get(read.deletes_at..).ok_or(DocError::InvalidUpdate)?;
    let mut slices = Vec::new();
    let mut slice = Slice::default();
    for index in order {
        let part = parts.get(index).ok_or(DocError::InvalidUpdate)?;
        // A slice that is not the last one ends with an empty delete set of 1 byte.
        if !slice.groups.is_empty() && slice.size_with(part) + 1 > slice_bytes {
            slices.push(std::mem::take(&mut slice).encode(&[0]));
        }
        slice.push(part);
    }
    if !slice.groups.is_empty() && slice.size() + deletes.len() > slice_bytes && !read.deletes.is_empty() {
        slices.push(std::mem::take(&mut slice).encode(&[0]));
    }
    slices.push(slice.encode(deletes));
    Ok(slices)
}

/// One struct of the update that is not a Skip, with its own bytes.
struct Part<'a> {
    client: u64,
    clock: u64,
    length: u64,
    bytes: &'a [u8],
    wire: WireStruct,
}

/// The parts of `parts` in an order in which each comes after the parts that it needs: the part that holds its origin,
/// its right origin or its parent id when `held` does not hold that id, and the part before it of its client. Among the
/// parts that can come, the first in the wire comes first.
fn causal_order(parts: &[Part<'_>], runs: &BTreeMap<u64, Runs>, held: &BTreeMap<u64, u64>) -> Result<Vec<usize>, DocError> {
    let mut waiting = vec![0_usize; parts.len()];
    let mut next: Vec<Vec<usize>> = vec![Vec::new(); parts.len()];
    let mut needs = |from: usize, to: usize| {
        if let (Some(count), Some(after)) = (waiting.get_mut(to), next.get_mut(from)) {
            *count += 1;
            after.push(to);
        }
    };
    for run in runs.values() {
        for pair in run.windows(2) {
            if let [(_, _, before), (_, _, after)] = pair {
                needs(*before, *after);
            }
        }
    }
    for (index, part) in parts.iter().enumerate() {
        for (client, clock) in [part.wire.origin, part.wire.right_origin, part.wire.parent].into_iter().flatten() {
            if clock < held.get(&client).copied().unwrap_or(0) {
                continue;
            }
            let target = runs.get(&client).and_then(|run| {
                let at = run.partition_point(|(_, end, _)| *end <= clock);
                run.get(at).filter(|(start, _, _)| *start <= clock).map(|(_, _, target)| *target)
            });
            needs(target.ok_or(DocError::InvalidUpdate)?, index);
        }
    }
    let mut ready: BinaryHeap<Reverse<usize>> =
        waiting.iter().enumerate().filter(|(_, count)| **count == 0).map(|(index, _)| Reverse(index)).collect();
    let mut order = Vec::with_capacity(parts.len());
    while let Some(Reverse(index)) = ready.pop() {
        order.push(index);
        for after in next.get(index).into_iter().flatten() {
            if let Some(count) = waiting.get_mut(*after) {
                *count -= 1;
                if *count == 0 {
                    ready.push(Reverse(*after));
                }
            }
        }
    }
    // A part that never came is in a loop.
    if order.len() != parts.len() {
        return Err(DocError::InvalidUpdate);
    }
    Ok(order)
}

/// The structs of one client in a slice: its start clock, its end clock, the count of structs and their bytes.
struct SliceGroup {
    start: u64,
    end: u64,
    structs: u64,
    bytes: Vec<u8>,
}

/// A slice that is being filled.
#[derive(Default)]
struct Slice {
    groups: BTreeMap<u64, SliceGroup>,
    /// The bytes of the groups on the wire, without the count of groups.
    bytes: usize,
}

impl Slice {
    /// The bytes of the slice without its delete set.
    fn size(&self) -> usize {
        var_len(count_of(self.groups.len())) + self.bytes
    }

    /// The bytes of the slice without its delete set, after `part`.
    fn size_with(&self, part: &Part<'_>) -> usize {
        let (groups, added) = match self.groups.get(&part.client) {
            None => (self.groups.len() + 1, var_len(1) + var_len(part.client) + var_len(part.clock) + part.bytes.len()),
            Some(group) => {
                let gap = part.clock.saturating_sub(group.end);
                let skip = if gap > 0 { 1 + var_len(gap) } else { 0 };
                let structs = group.structs + 1 + u64::from(gap > 0);
                (self.groups.len(), var_len(structs) - var_len(group.structs) + skip + part.bytes.len())
            }
        };
        var_len(count_of(groups)) + self.bytes + added
    }

    fn push(&mut self, part: &Part<'_>) {
        let size = self.size_with(part);
        let group = self.groups.entry(part.client).or_insert_with(|| SliceGroup {
            start: part.clock,
            end: part.clock,
            structs: 0,
            bytes: Vec::new(),
        });
        let gap = part.clock.saturating_sub(group.end);
        if gap > 0 {
            group.bytes.push(SKIP);
            write_var(gap, &mut group.bytes);
            group.structs += 1;
        }
        group.bytes.extend_from_slice(part.bytes);
        group.structs += 1;
        group.end = part.clock + part.length;
        self.bytes = size - var_len(count_of(self.groups.len()));
    }

    /// The update of the slice with the delete set `deletes`: the groups with the higher client first, as Yjs writes.
    fn encode(self, deletes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.size() + deletes.len());
        write_var(count_of(self.groups.len()), &mut out);
        for (client, group) in self.groups.into_iter().rev() {
            write_var(group.structs, &mut out);
            write_var(client, &mut out);
            write_var(group.start, &mut out);
            out.extend_from_slice(&group.bytes);
        }
        out.extend_from_slice(deletes);
        out
    }
}

/// The info byte of a Skip struct.
const SKIP: u8 = 10;

fn count_of(count: usize) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX)
}

/// The bytes of the unsigned varint of `value`.
fn var_len(value: u64) -> usize {
    let bits = 64 - value.leading_zeros();
    usize::try_from(bits.div_ceil(7).max(1)).unwrap_or(10)
}

fn write_var(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let low = u8::try_from(value & 0x7f).unwrap_or(0);
        value >>= 7;
        if value == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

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
        for WireStruct { length, skip, origin, right_origin, parent, .. } in structs {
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
