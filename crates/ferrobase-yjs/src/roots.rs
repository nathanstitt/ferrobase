//! The roots that an update changes (spec 11.2 step 3), for the protected roots of a `yjs` field.
//!
//! y-octo reports each commit to its subscribers (`Doc::subscribe`): the types that changed and their ancestors, up to
//! the root. A type that the update creates shows up as a change of its parent. The subscription lives only for the
//! one apply: while someone is subscribed, y-octo also builds the update bytes of each commit.
//!
//! What it does not see: the structs and the delete ranges of an update that wait as pending (a missing dependency)
//! change no type yet, so they name no root. They would show up as a change of a later update that fills the gap,
//! which can come from another connection. So the apply reports pending content ([`AppliedUpdate::pending`]): the room
//! refuses such an update and builds its document again from the store (Task 10). An honest client of the hub never
//! sends an update with a gap. A change inside a type that is deleted already changes no visible content and names no
//! root.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use y_octo::{StateVector, TypeIdentity};

use crate::doc::{DocError, YDoc};
use crate::server_id::{ScannedUpdate, UpdateScan};

/// What an apply with roots found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppliedUpdate {
    /// The names of the root types that the update changed.
    pub roots: BTreeSet<String>,
    /// True when this apply left content of its own update pending (structs or delete ranges that wait for a missing
    /// dependency): content whose roots are not known. Pending content that an earlier apply left does not count.
    pub pending: bool,
}

/// Applies `update` (as [`YDoc::apply`]) and returns the names of the root types that it changed (spec 11.2 step 3):
/// each root that holds a changed type, also when the change is inside a nested type of the root. It also tells
/// whether structs or delete ranges of this update wait as pending after the apply. It reads the caller's scan of the
/// update (one scan for each apply, fix round 3, M3); a [`ScannedUpdate`] holds the bytes with their own scan, so the
/// scan of another update cannot be passed.
///
/// # Errors
/// As [`YDoc::apply`].
pub fn apply_with_roots(doc: &YDoc, update: &ScannedUpdate<'_>) -> Result<AppliedUpdate, DocError> {
    let (bytes, scan) = (update.bytes(), update.scan());
    doc.run(DocError::InvalidUpdate, |inner| {
        let roots: Arc<Mutex<BTreeSet<String>>> = Arc::default();
        let sink = Arc::clone(&roots);
        let subscription = inner.subscribe(move |event| {
            let mut roots = sink.lock().unwrap_or_else(PoisonError::into_inner);
            let identities = event.changed.iter().map(|changed| &changed.identity).chain(&event.ancestors);
            for identity in identities {
                if let TypeIdentity::Root(name) = identity {
                    roots.insert(name.clone());
                }
            }
        });
        // y-octo delivers the events of a commit on this thread when the apply lets its store lock go, so each event
        // of the apply has come when it returns.
        let applied = doc.apply_client_update(inner, bytes);
        drop(subscription);
        applied?;
        let roots = std::mem::take(&mut *roots.lock().unwrap_or_else(PoisonError::into_inner));
        Ok(AppliedUpdate { roots, pending: left_pending(scan, &inner.get_state_vector()) })
    })
}

/// True when content of `scan` is not in the document after its apply (`held`, the state vector after it). The structs
/// of a client integrate in clock order, so a run of structs that ends past the clock of its client waits as pending;
/// a delete range that ends past that clock waits as pending too. Content that an earlier apply left pending, and that
/// this update does not hold, does not count.
fn left_pending(scan: &UpdateScan, held: &StateVector) -> bool {
    let clock = |client: u64| held.get(&client);
    scan.groups.iter().any(|(client, _, end)| *end > clock(*client))
        || scan.deletes.iter().any(|(client, ranges)| ranges.iter().any(|(start, length)| start.saturating_add(*length) > clock(*client)))
}

/// True when `roots` meets `protected`.
#[must_use]
pub fn touches_protected(roots: &BTreeSet<String>, protected: &[String]) -> bool {
    protected.iter().any(|root| roots.contains(root))
}
