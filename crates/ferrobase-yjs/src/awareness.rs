//! The awareness states of a room (spec 12.5): y-octo's `Awareness`, with the connection that introduced each client
//! id. Awareness is not stored.
//!
//! The local id of y-octo's `Awareness` is `u64::MAX`, an id that no client uses: y-octo never stores an update for
//! its local id. An entry for `u64::MAX` is dropped.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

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

/// The most client ids that one cap key binds in one room (plan 2d-3 rulings 55 and 57), inside [`MAX_BOUND_IDS`]. The
/// cap key of a user is the user; the cap key of a share is the share row and the connection, so each viewer of one link
/// has its own cap. At the cap, the key frees its oldest bound id that no live member holds (ruling 56: Yjs makes a new
/// client id for each new `Y.Doc`, so each reload of a client brings a new id). The cost: a freed id has no binding, so
/// any principal can then bind it, and a later frame of the old client with that id is dropped as foreign.
pub const MAX_IDS_PER_PRINCIPAL: usize = 32;

/// The binding of one client id (ruling 52): the principal that may use it, and the cap key that counts it.
struct Binding {
    principal: String,
    key: String,
}

/// The awareness states of one room, the connection that introduced each client id, and the principal that each id is
/// bound to.
pub struct Awareness {
    states: y_octo::Awareness,
    /// The live member (connection) that holds each client id; a leave removes its ids.
    owners: BTreeMap<u64, u64>,
    /// The binding of each client id that a connection used in this room (ruling 52). A leave does not remove it; a
    /// release of ruling 56 does.
    bound: BTreeMap<u64, Binding>,
    /// The ids of `bound`, oldest first (ruling 56).
    order: VecDeque<u64>,
    /// The number of ids of `bound` of each cap key (rulings 55 and 57).
    per_key: BTreeMap<String, usize>,
    /// The number of ids of `bound` of each principal (ruling 59: the total cap of a share).
    per_principal: BTreeMap<String, usize>,
}

/// What [`Awareness::apply_as`] gives: the update to send to the other connections, each client id of the update that
/// it dropped because the id is bound to another principal (with that principal), whether it dropped a new id at a cap
/// of its principal (its key, or the total of a share) or of the room with no idle own id to free, and whether it
/// dropped an entry for an id that another live connection holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Relayed {
    /// The entries that the room took, as an awareness update; empty when nothing is to be sent.
    pub update: Vec<u8>,
    /// The client ids that another principal holds, each with that principal.
    pub foreign: Vec<(u64, String)>,
    /// True when an entry for a new id was dropped at the cap of its key or at the total cap of its share.
    pub over_cap: bool,
    /// True when an entry for a new id was dropped at the room cap ([`MAX_BOUND_IDS`]).
    pub room_full: bool,
    /// True when an entry was dropped because another live connection holds its id (ruling 57).
    pub held_by_other: bool,
}

/// One more in the count of `key` of `counts`.
fn count_up(counts: &mut BTreeMap<String, usize>, key: &str) {
    let count = counts.entry(key.to_string()).or_insert(0);
    *count = count.saturating_add(1);
}

/// One less in the count of `key` of `counts`; a count of zero leaves the map.
fn count_down(counts: &mut BTreeMap<String, usize>, key: &str) {
    if let Some(count) = counts.get_mut(key) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            counts.remove(key);
        }
    }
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
            order: VecDeque::new(),
            per_key: BTreeMap::new(),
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
        Ok(self.apply_as(from, &format!("connection:{from}"), None, update)?.update)
    }

    /// [`Awareness::apply_from`] for a connection of the principal `principal` (a user, or a share credential; plan 2d-3
    /// ruling 52). A client id is bound to the first principal that uses it: an entry for an id that is bound to another
    /// principal is dropped, also after the connection that introduced it left; the same principal may use the id again
    /// from a new connection, once no other live connection holds it (ruling 57); the id then counts for the cap key of
    /// the new connection. Each cap key binds at most [`MAX_IDS_PER_PRINCIPAL`] ids: the principal, or for a share
    /// (`share_total` is `Some`) the principal and `from`. A share binds at most `share_total` ids in all (ruling 59). The
    /// room binds at most [`MAX_BOUND_IDS`] ids. At each of these caps the key, or the principal, frees its own oldest id
    /// that no live connection holds (ruling 56); with none, the new id is dropped.
    ///
    /// # Errors
    /// [`DocError::InvalidUpdate`] when the bytes are not an awareness update; nothing is applied.
    pub fn apply_as(&mut self, from: u64, principal: &str, share_total: Option<usize>, update: &[u8]) -> Result<Relayed, DocError> {
        let mut own = decode(update)?;
        let mut foreign = Vec::new();
        own.retain(|id, _| match self.bound.get(id) {
            Some(bound) if bound.principal != principal => {
                foreign.push((*id, bound.principal.clone()));
                false
            }
            _ => true,
        });
        let held_by_other = own.keys().any(|id| self.owners.get(id).is_some_and(|owner| *owner != from));
        let key = if share_total.is_some() { format!("{principal}#{from}") } else { principal.to_string() };
        let free = MAX_IDS_PER_CONNECTION.saturating_sub(self.owners.values().filter(|owner| **owner == from).count());
        let mut new_ids: Vec<u64> = own.keys().copied().filter(|id| *id != SERVER_LOCAL_ID && !self.owners.contains_key(id)).collect();
        new_ids.sort_unstable();
        // The ids of this update are never freed for one of its own new ids.
        let keep: BTreeSet<u64> = own.keys().copied().collect();
        let (mut over_cap, mut room_full) = (false, false);
        let mut claimed = BTreeSet::new();
        for id in new_ids.into_iter().take(free) {
            // An id of this principal that another of its connections bound: a reconnect takes it again.
            let reclaim = match self.bound.get(&id) {
                Some(binding) if binding.key == key => {
                    claimed.insert(id);
                    continue;
                }
                Some(_) => true,
                None => false,
            };
            if self.per_key.get(&key).copied().unwrap_or(0) >= MAX_IDS_PER_PRINCIPAL && !self.release_idle(&keep, |bound| bound.key == key)
            {
                over_cap = true;
                continue;
            }
            if reclaim {
                // Re-review 2, item 3: the id counts for the key of the connection that holds it now.
                if let Some(binding) = self.bound.get_mut(&id) {
                    count_down(&mut self.per_key, &binding.key);
                    binding.key.clone_from(&key);
                    count_up(&mut self.per_key, &key);
                }
                claimed.insert(id);
                continue;
            }
            if let Some(total) = share_total
                && self.per_principal.get(principal).copied().unwrap_or(0) >= total
                && !self.release_idle(&keep, |bound| bound.principal == principal)
            {
                over_cap = true;
                continue;
            }
            if self.bound.len() >= MAX_BOUND_IDS && !self.release_idle(&keep, |bound| bound.principal == principal) {
                room_full = true;
                continue;
            }
            self.bound.insert(id, Binding { principal: principal.to_string(), key: key.clone() });
            self.order.push_back(id);
            count_up(&mut self.per_key, &key);
            count_up(&mut self.per_principal, principal);
            claimed.insert(id);
        }
        own.retain(|id, _| claimed.contains(id) || self.owners.get(id) == Some(&from));
        for id in own.keys() {
            self.owners.insert(*id, from);
        }
        self.states.apply_update(own.clone());
        let held = self.states.get_states();
        own.retain(|id, state| held.get(id) == Some(state));
        Ok(Relayed { update: encode(own).unwrap_or_default(), foreign, over_cap, room_full, held_by_other })
    }

    /// Frees the oldest bound id that `releasable` takes, that no live connection holds and that is not in `keep`
    /// (ruling 56). False when there is none. The freed id has no binding: any principal can bind it next.
    fn release_idle(&mut self, keep: &BTreeSet<u64>, releasable: impl Fn(&Binding) -> bool) -> bool {
        let found = self
            .order
            .iter()
            .position(|id| !keep.contains(id) && !self.owners.contains_key(id) && self.bound.get(id).is_some_and(&releasable));
        let Some(id) = found.and_then(|at| self.order.remove(at)) else { return false };
        if let Some(binding) = self.bound.remove(&id) {
            count_down(&mut self.per_key, &binding.key);
            count_down(&mut self.per_principal, &binding.principal);
        }
        true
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

    /// The client ids that are bound to `principal` now (ruling 52), live or idle. A test and diagnostic reading.
    #[must_use]
    pub fn bound_of(&self, principal: &str) -> usize {
        self.bound.values().filter(|binding| binding.principal == principal).count()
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
