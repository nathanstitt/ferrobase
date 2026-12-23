//! One room: the Yjs document of one `_yjs_documents` row in memory, the connections that opened it, and its state in
//! the life cycle of spec 2d section 11.1.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use ferrobase_data::yjs::DocumentId;
use ferrobase_yjs::YDoc;
use tokio::sync::watch;

use super::{OpenRefusal, RoomConn};

/// The state of a room (spec 11.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomState {
    /// The first open reads the checkpoint and the log, and builds the document.
    Loading,
    /// The document is in memory, and a connection has it open or an open of it runs.
    Open,
    /// No connection has the document open since `since` (the hub's clock, from the Unix epoch). After
    /// `yjs.parkAfterMs` the room parks.
    Idle {
        /// The time of the last leave.
        since: Duration,
    },
    /// The room leaves the hub and frees its memory (Task 10 adds the checkpoint).
    Parking,
    /// The load failed. Each open that waited gets `storage`; the next open makes a new room and loads again.
    Broken,
}

/// The document of an open room, as its load made it.
pub(crate) struct Opened {
    /// The document, with the server client id of the load.
    pub(crate) doc: YDoc,
    /// The document sequence of the load.
    pub(crate) seq: u64,
    /// `server_client_id(Database::database_id())`, read in the load (ruling 9).
    pub(crate) server_id: u64,
}

/// What the lock of a room holds.
pub(crate) struct Inner {
    pub(crate) state: RoomState,
    /// The document, once the load has made it.
    pub(crate) opened: Option<Arc<Opened>>,
    /// Why the load failed, for a room in `Broken`: `UnknownDocument` or `Storage`.
    pub(crate) failure: Option<OpenRefusal>,
    /// The connections that have the document open, by connection id.
    pub(crate) conns: HashMap<u64, RoomConn>,
    /// The opens that run now: a room with one is not idle, and is never parked.
    pub(crate) openers: usize,
    /// The number of the last use of the room ([`super::Rooms`] counts the uses): the least recently used idle room parks
    /// first.
    pub(crate) last_use: u64,
    /// The task that parks the room after `yjs.parkAfterMs` of idle time; aborted when the room is used again.
    pub(crate) park: Option<tokio::task::AbortHandle>,
}

/// One room. Its lock is taken after the lock of the table of the rooms, never before it.
pub struct Room {
    document: DocumentId,
    inner: Mutex<Inner>,
    /// True once the load has ended (with a document or with a failure). The opens that did not load wait for it.
    loaded: watch::Sender<bool>,
}

impl Room {
    /// A new room in `Loading`, with one opener.
    pub(crate) fn loading(document: DocumentId, last_use: u64) -> Room {
        let inner =
            Inner { state: RoomState::Loading, opened: None, failure: None, conns: HashMap::new(), openers: 1, last_use, park: None };
        Room { document, inner: Mutex::new(inner), loaded: watch::Sender::new(false) }
    }

    /// The id of the document.
    #[must_use]
    pub fn document(&self) -> &DocumentId {
        &self.document
    }

    /// The lock of the room.
    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The state now.
    #[must_use]
    pub fn state(&self) -> RoomState {
        self.lock().state
    }

    /// The server client id of the room: `server_client_id(Database::database_id())` as the load read it (ruling 9). It
    /// stays until the room parks; a room that has not loaded has none.
    #[must_use]
    pub fn server_id(&self) -> Option<u64> {
        self.lock().opened.as_ref().map(|opened| opened.server_id)
    }

    /// The connections that have the document open now.
    #[must_use]
    pub fn connections(&self) -> usize {
        self.lock().conns.len()
    }

    /// The opens of the room that run now. A test and diagnostic reading.
    #[must_use]
    pub fn openers(&self) -> usize {
        self.lock().openers
    }

    /// Ends the load: the room is `Open` with `opened`, or `Broken` with `failure` (also a loaded room whose document is
    /// poisoned: its document goes). Each waiting open goes on.
    pub(crate) fn end_load(&self, outcome: Result<Opened, OpenRefusal>) {
        {
            let mut inner = self.lock();
            match outcome {
                Ok(opened) => {
                    inner.opened = Some(Arc::new(opened));
                    inner.state = RoomState::Open;
                }
                Err(failure) => {
                    inner.opened = None;
                    inner.failure = Some(failure);
                    inner.state = RoomState::Broken;
                }
            }
        }
        self.loaded.send_replace(true);
    }

    /// Waits until the load has ended.
    pub(crate) async fn wait_loaded(&self) {
        let mut loaded = self.loaded.subscribe();
        // The sender lives as long as the room, which the caller holds: the wait ends only with the load.
        let _ = loaded.wait_for(|done| *done).await;
    }

    /// The document of the room, or why the load failed.
    pub(crate) fn opened(&self) -> Result<Arc<Opened>, OpenRefusal> {
        let inner = self.lock();
        match (&inner.opened, inner.failure) {
            (Some(opened), _) => Ok(opened.clone()),
            (None, Some(failure)) => Err(failure),
            (None, None) => Err(OpenRefusal::Storage),
        }
    }
}
