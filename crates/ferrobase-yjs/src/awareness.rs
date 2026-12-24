//! The awareness states of a room (spec 12.5): y-octo's `Awareness`, with the connection that introduced each client
//! id. Awareness is not stored.
//!
//! The local id of y-octo's `Awareness` is `u64::MAX`, an id that no client uses: y-octo never stores an update for
//! its local id. An entry for `u64::MAX` is dropped.

use std::collections::{BTreeMap, BTreeSet};

use y_octo::{AwarenessState, AwarenessStates};

use crate::doc::DocError;

/// The local id of the server's `Awareness`: no client uses it (JavaScript Yjs makes 32-bit ids).
const SERVER_LOCAL_ID: u64 = u64::MAX;

/// The most client ids that one connection introduces. A JavaScript client sends its own id (a few with more than one
/// document in one tab); the limit keeps one connection from filling the room's states, which go to each connection.
pub const MAX_IDS_PER_CONNECTION: usize = 8;

/// The content of a state that left (y-protocols).
const NULL: &str = "null";

/// The most bytes of a lib0 varint of a `u64`.
const VARINT_BYTES: usize = 10;

/// The most client ids that the principals of one room bind for the life of the room (plan 2d-3 ruling 52). It bounds
/// the memory of a room that many connections join; a new id past it is not taken.
pub const MAX_BOUND_IDS: usize = 4_096;

/// The most client ids that one principal binds in one room for the life of the room (plan 2d-3 ruling 55), inside
/// [`MAX_BOUND_IDS`]: a principal that closes and opens the document again keeps its bindings, so without this cap one
/// principal could bind every place of the room and stop the presence of each later client.
pub const MAX_IDS_PER_PRINCIPAL: usize = 32;

/// The awareness states of one room, the connection that introduced each client id, and the principal that each id is
/// bound to.
pub struct Awareness {
    states: y_octo::Awareness,
    owners: BTreeMap<u64, u64>,
    /// The principal of each client id that a connection used in this room (ruling 52). A leave does not remove it.
    bound: BTreeMap<u64, String>,
    /// The number of ids of `bound` of each principal (ruling 55).
    per_principal: BTreeMap<String, usize>,
}

/// What [`Awareness::apply_as`] gives: the update to send to the other connections, each client id of the update that
/// it dropped because the id is bound to another principal (with that principal), and whether it dropped a new id
/// because the principal is at [`MAX_IDS_PER_PRINCIPAL`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Relayed {
    /// The entries that the room took, as an awareness update; empty when nothing is to be sent.
    pub update: Vec<u8>,
    /// The client ids that another principal holds, each with that principal.
    pub foreign: Vec<(u64, String)>,
    /// True when an entry for a new id was dropped at the cap of the principal.
    pub over_cap: bool,
}

impl Default for Awareness {
    fn default() -> Self {
        Awareness::new()
    }
}

/// The entries of an awareness update (y-protocols, without the outer message tag).
fn decode(update: &[u8]) -> Result<AwarenessStates, DocError> {
    let mut decoded = y_octo::Awareness::new(SERVER_LOCAL_ID);
    decoded.apply_update_v1(update).map_err(|_| DocError::InvalidUpdate)?;
    Ok(decoded.get_states().clone())
}

/// The awareness update of `states`, or None when it has none.
fn encode(states: AwarenessStates) -> Option<Vec<u8>> {
    if states.is_empty() {
        return None;
    }
    let mut holder = y_octo::Awareness::new(SERVER_LOCAL_ID);
    holder.apply_update(states);
    holder.encode_update(None).ok()
}

/// The awareness updates of `states`, each of at most `max_bytes` when each entry fits (an entry larger than
/// `max_bytes` goes alone).
fn split<'a>(states: impl Iterator<Item = (&'a u64, &'a AwarenessState)>, max_bytes: usize) -> Vec<Vec<u8>> {
    let mut parts = Vec::new();
    let mut part = AwarenessStates::new();
    let mut size = VARINT_BYTES;
    for (id, state) in states {
        // An upper bound of the entry: the id, the clock and the length of the state as varints, then the state.
        let entry = 3 * VARINT_BYTES + state.content().len();
        if !part.is_empty() && size.saturating_add(entry) > max_bytes {
            parts.extend(encode(std::mem::take(&mut part)));
            size = VARINT_BYTES;
        }
        part.insert(*id, state.clone());
        size = size.saturating_add(entry);
    }
    parts.extend(encode(part));
    parts
}

/// Awareness updates merged into the newest entry of each client id, also a null entry (a leave): the awareness frames
/// that wait for the `state_reply` of a connection. Its size is bounded by the entries of the room, not by the count
/// of the frames (plan 2d-3 ruling 49).
#[derive(Default)]
pub struct AwarenessMerge {
    states: AwarenessStates,
}

impl AwarenessMerge {
    /// An empty merge.
    #[must_use]
    pub fn new() -> AwarenessMerge {
        AwarenessMerge::default()
    }

    /// Merges `update`: an entry replaces the held entry of its client id when its clock is higher, or when the clocks
    /// are equal and the new entry is null (as y-protocols applies a remote update).
    ///
    /// # Errors
    /// [`DocError::InvalidUpdate`] when the bytes are not an awareness update; nothing changes.
    pub fn add(&mut self, update: &[u8]) -> Result<(), DocError> {
        for (id, state) in decode(update)? {
            if id == SERVER_LOCAL_ID {
                continue;
            }
            let newer = self.states.get(&id).is_none_or(|held| {
                state.clock() > held.clock() || (state.clock() == held.clock() && state.is_deleted() && !held.is_deleted())
            });
            if newer {
                self.states.insert(id, state);
            }
        }
        Ok(())
    }

    /// The client ids that the merge holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.states.len()
    }

    /// True when the merge holds no entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// The merged entries as awareness updates of at most `max_bytes` each (null entries included).
    #[must_use]
    pub fn parts(&self, max_bytes: usize) -> Vec<Vec<u8>> {
        split(self.states.iter(), max_bytes)
    }
}

impl Awareness {
    /// An empty awareness.
    #[must_use]
    pub fn new() -> Awareness {
        Awareness {
            states: y_octo::Awareness::new(SERVER_LOCAL_ID),
            owners: BTreeMap::new(),
            bound: BTreeMap::new(),
            per_principal: BTreeMap::new(),
        }
    }

    /// Applies an update from connection `from` and gives the update to send to the other connections: the entries
    /// that the room took. It drops each entry for a client id that another connection introduced (spec 12.5), each
    /// entry for a new id past the [`MAX_IDS_PER_CONNECTION`] ids of the connection (the lowest new ids are kept), and
    /// each entry that is not newer than the state of the room. Empty when nothing is to be sent.
    ///
    /// # Errors
    /// [`DocError::InvalidUpdate`] when the bytes are not an awareness update; nothing is applied.
    pub fn apply_from(&mut self, from: u64, update: &[u8]) -> Result<Vec<u8>, DocError> {
        Ok(self.apply_as(from, &format!("connection:{from}"), update)?.update)
    }

    /// [`Awareness::apply_from`] for a connection of the principal `principal` (a user, or a share credential; plan 2d-3
    /// ruling 52). A client id is bound to the first principal that uses it, for the life of the room: an entry for an id
    /// that is bound to another principal is dropped, also after the connection that introduced it left; the same
    /// principal may use the id again from a new connection. The room binds at most [`MAX_BOUND_IDS`] ids; an entry for a
    /// new id past them is dropped.
    ///
    /// # Errors
    /// [`DocError::InvalidUpdate`] when the bytes are not an awareness update; nothing is applied.
    pub fn apply_as(&mut self, from: u64, principal: &str, update: &[u8]) -> Result<Relayed, DocError> {
        let mut own = decode(update)?;
        let mut foreign = Vec::new();
        own.retain(|id, _| match self.bound.get(id) {
            Some(bound) if bound != principal => {
                foreign.push((*id, bound.clone()));
                false
            }
            _ => true,
        });
        let free = MAX_IDS_PER_CONNECTION.saturating_sub(self.owners.values().filter(|owner| **owner == from).count());
        let mut new_ids: Vec<u64> = own.keys().copied().filter(|id| *id != SERVER_LOCAL_ID && !self.owners.contains_key(id)).collect();
        new_ids.sort_unstable();
        let mut room = MAX_BOUND_IDS.saturating_sub(self.bound.len());
        // Ruling 55: each principal binds at most `MAX_IDS_PER_PRINCIPAL` ids, so one principal cannot fill the room.
        let mut left = MAX_IDS_PER_PRINCIPAL.saturating_sub(self.per_principal.get(principal).copied().unwrap_or(0));
        let mut over_cap = false;
        let claimed: BTreeSet<u64> = new_ids
            .into_iter()
            .take(free)
            .filter(|id| {
                if self.bound.contains_key(id) {
                    return true;
                }
                if left == 0 {
                    over_cap = true;
                    return false;
                }
                let fits = room > 0;
                room = room.saturating_sub(1);
                left = left.saturating_sub(usize::from(fits));
                fits
            })
            .collect();
        own.retain(|id, _| claimed.contains(id) || self.owners.get(id) == Some(&from));
        for id in own.keys() {
            self.owners.insert(*id, from);
            if !self.bound.contains_key(id) {
                self.bound.insert(*id, principal.to_string());
                let count = self.per_principal.entry(principal.to_string()).or_insert(0);
                *count = count.saturating_add(1);
            }
        }
        self.states.apply_update(own.clone());
        let held = self.states.get_states();
        own.retain(|id, state| held.get(id) == Some(state));
        Ok(Relayed { update: encode(own).unwrap_or_default(), foreign, over_cap })
    }

    /// The synthetic leave of connection `from` (spec 12.5): each of its ids set to null with clock + 1. The room
    /// forgets those ids. None when it had none.
    pub fn leave(&mut self, from: u64) -> Option<Vec<u8>> {
        let ids: Vec<u64> = self.owners.iter().filter(|(_, owner)| **owner == from).map(|(id, _)| *id).collect();
        let held = self.states.get_states();
        let leaves: AwarenessStates = ids
            .iter()
            .filter_map(|id| held.get(id).map(|state| (*id, AwarenessState::new(state.clock().saturating_add(1), NULL.to_string()))))
            .collect();
        for id in &ids {
            self.owners.remove(id);
        }
        // y-octo's `Awareness` cannot remove an entry: keep the others in a new one.
        let kept: AwarenessStates = held.iter().filter(|(id, _)| !ids.contains(id)).map(|(id, state)| (*id, state.clone())).collect();
        self.states = y_octo::Awareness::new(SERVER_LOCAL_ID);
        self.states.apply_update(kept);
        encode(leaves)
    }

    /// The entries that the room holds now, including a state that its client set to null.
    #[must_use]
    pub fn len(&self) -> usize {
        self.states.get_states().len()
    }

    /// True when the room holds no entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The full awareness state for a new connection ([`Awareness::snapshot`]) as awareness updates of at most
    /// `max_bytes` each, so that each fits in one frame.
    #[must_use]
    pub fn snapshot_parts(&self, max_bytes: usize) -> Vec<Vec<u8>> {
        split(self.states.get_states().iter().filter(|(_, state)| !state.is_deleted()), max_bytes)
    }

    /// The full awareness state for a new connection: each state that has not left. None when there is none.
    #[must_use]
    pub fn snapshot(&self) -> Option<Vec<u8>> {
        let live: AwarenessStates =
            self.states.get_states().iter().filter(|(_, state)| !state.is_deleted()).map(|(id, state)| (*id, state.clone())).collect();
        encode(live)
    }
}
