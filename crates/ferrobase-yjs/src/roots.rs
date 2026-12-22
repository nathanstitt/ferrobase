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

use y_octo::TypeIdentity;

use crate::doc::{DocError, YDoc};

/// What an apply with roots found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppliedUpdate {
    /// The names of the root types that the update changed.
    pub roots: BTreeSet<String>,
    /// True when the document holds pending structs or pending delete ranges after the apply: content whose roots
    /// are not known. A room keeps no pending content (it refuses such an update and builds its document again), so
    /// the pending content is from this update.
    pub pending: bool,
}

/// Applies `update` (as [`YDoc::apply`]) and returns the names of the root types that it changed (spec 11.2 step 3):
/// each root that holds a changed type, also when the change is inside a nested type of the root. It also tells
/// whether structs or delete ranges wait as pending after the apply.
///
/// # Errors
/// As [`YDoc::apply`].
pub fn apply_with_roots(doc: &YDoc, update: &[u8]) -> Result<AppliedUpdate, DocError> {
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
        let applied = doc.apply_client_update(inner, update);
        drop(subscription);
        applied?;
        let roots = std::mem::take(&mut *roots.lock().unwrap_or_else(PoisonError::into_inner));
        Ok(AppliedUpdate { roots, pending: inner.has_pending_updates() })
    })
}

/// True when `roots` meets `protected`.
#[must_use]
pub fn touches_protected(roots: &BTreeSet<String>, protected: &[String]) -> bool {
    protected.iter().any(|root| roots.contains(root))
}
