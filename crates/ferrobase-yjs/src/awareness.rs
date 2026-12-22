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

/// The awareness states of one room, and the connection that introduced each client id.
pub struct Awareness {
    states: y_octo::Awareness,
    owners: BTreeMap<u64, u64>,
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

impl Awareness {
    /// An empty awareness.
    #[must_use]
    pub fn new() -> Awareness {
        Awareness { states: y_octo::Awareness::new(SERVER_LOCAL_ID), owners: BTreeMap::new() }
    }

    /// Applies an update from connection `from` and gives the update to send to the other connections: the entries
    /// that the room took. It drops each entry for a client id that another connection introduced (spec 12.5), each
    /// entry for a new id past the [`MAX_IDS_PER_CONNECTION`] ids of the connection (the lowest new ids are kept), and
    /// each entry that is not newer than the state of the room. Empty when nothing is to be sent.
    ///
    /// # Errors
    /// [`DocError::InvalidUpdate`] when the bytes are not an awareness update; nothing is applied.
    pub fn apply_from(&mut self, from: u64, update: &[u8]) -> Result<Vec<u8>, DocError> {
        let mut own = decode(update)?;
        let free = MAX_IDS_PER_CONNECTION.saturating_sub(self.owners.values().filter(|owner| **owner == from).count());
        let mut new_ids: Vec<u64> = own.keys().copied().filter(|id| *id != SERVER_LOCAL_ID && !self.owners.contains_key(id)).collect();
        new_ids.sort_unstable();
        let claimed: BTreeSet<u64> = new_ids.into_iter().take(free).collect();
        own.retain(|id, _| claimed.contains(id) || self.owners.get(id) == Some(&from));
        for id in own.keys() {
            self.owners.insert(*id, from);
        }
        self.states.apply_update(own.clone());
        let held = self.states.get_states();
        own.retain(|id, state| held.get(id) == Some(state));
        Ok(encode(own).unwrap_or_default())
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

    /// The full awareness state for a new connection: each state that has not left. None when there is none.
    #[must_use]
    pub fn snapshot(&self) -> Option<Vec<u8>> {
        let live: AwarenessStates =
            self.states.get_states().iter().filter(|(_, state)| !state.is_deleted()).map(|(id, state)| (*id, state.clone())).collect();
        encode(live)
    }
}
