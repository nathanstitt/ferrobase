//! The dev sockets (spec 13): `GET /__ferrobase/dev/ws`, one socket for each page. A page sends `hello` with its
//! client id, the session and its build number; a page of the current session and build is registered and gets
//! `ready`, any other page gets `reload`. The loop of the session reads what the sockets tell it ([`ClientEvent`]) and
//! sends frames to a page by its client id.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
};

use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use tokio::sync::{mpsc, watch};

use super::frames::{ClientFrame, ErrorBody, MAX_CLIENT_FRAME, MAX_DEV_SOCKETS, ServerFrame, parse_client_frame};
use super::guard;
use super::rules::Action;

/// The shell part of the dev client, served at `/__ferrobase/dev/client.js`.
pub const DEV_SHELL: &str = include_str!("shell.js");

/// The most frames that wait for one page. A page that falls behind by more gets no more frames: its socket closes
/// with [`CLOSE_BEHIND`], and the page reloads (review of Task 22).
pub const PAGE_QUEUE: usize = 256;

/// The close code of the socket of a page that fell behind ([`PAGE_QUEUE`]): the shell reloads the page.
pub const CLOSE_BEHIND: u16 = 4001;

/// What the sockets tell the loop.
#[derive(Debug)]
pub enum ClientEvent {
    /// A page of the current session and build: the loop registers it with the engine.
    Joined {
        /// The client id of the page.
        client: String,
    },
    /// The socket of a page that joined closed. The page can connect again with its id (spec D34): the loop keeps its
    /// state in the engine until the next build, and removes it then (`remove_client`). A page that went away (a reload,
    /// a link to another site, a closed tab) is removed at once (final review, item 1).
    Gone {
        /// The client id of the page.
        client: String,
        /// The page closed its socket with the code 1001 ("going away"), as a browser does when it unloads a page.
        left: bool,
    },
    /// A patch or a lazy chunk ran in a page.
    Delivered {
        /// The client id of the page.
        client: String,
        /// The file name of the payload.
        file: String,
    },
    /// What a page did with an update.
    Applied {
        /// The client id of the page.
        client: String,
        /// The build number of the page after the update.
        build: u64,
        /// What the page did.
        result: Action,
    },
}

/// What the sockets read of the session, set by the loop.
#[derive(Debug, Clone)]
pub struct PageState {
    /// The current build number.
    pub build: u64,
    /// The current error, which `ready` carries.
    pub error: Option<ErrorBody>,
    /// The error of the route that a page could not open, by its client id. `ready` of that page carries it when there
    /// is no current error: a page that connects again keeps its state until the next build (D34, review 26).
    pub route_errors: BTreeMap<String, ErrorBody>,
}

/// True for a client id that a page can have: a UUID as `crypto.randomUUID()` writes it (lower case, with its four
/// hyphens). So no page can use the id of the observer or guess the id of another page.
#[must_use]
pub fn is_client_id(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(byte),
        })
}

/// The dev sockets of a session.
pub struct Clients {
    session: String,
    /// The port of the listener, for the Origin and Host checks.
    port: u16,
    state: watch::Sender<PageState>,
    /// The pages after `hello`, by client id.
    pages: Mutex<BTreeMap<String, Page>>,
    /// The events for the loop, at most [`CLIENT_EVENTS`] waiting: a socket waits for a place (review of Task 23).
    events: mpsc::Sender<ClientEvent>,
    /// `true` when the session ended ([`Clients::close_all`]): each socket closes, and no new socket opens.
    closing: watch::Sender<bool>,
    /// The open sockets (before and after `hello`), at most [`MAX_DEV_SOCKETS`].
    sockets: watch::Sender<usize>,
    /// Raised by a test: the wait for `hello` of each socket that was open before ends as at [`HELLO_LIMIT`].
    #[cfg(feature = "test-support")]
    hello_fired: watch::Sender<u64>,
    /// Set by a test: the task of each socket takes no frame from its queue while it is `true`.
    #[cfg(feature = "test-support")]
    frames_held: watch::Sender<bool>,
}

/// The most events of the sockets that wait for the loop.
pub const CLIENT_EVENTS: usize = 1024;

/// The longest time that a socket may wait before its `hello`. Else 32 sockets that say nothing would keep each page
/// out (review of Task 22).
pub const HELLO_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A page after `hello`: its queue of frames, and the signal that it fell behind.
struct Page {
    sender: mpsc::Sender<ServerFrame>,
    behind: Arc<tokio::sync::Notify>,
}

/// One place of the socket limit, given back when the socket ends.
struct Slot(Arc<Clients>);

impl Slot {
    fn take(clients: &Arc<Clients>) -> Option<Slot> {
        let taken = clients.sockets.send_if_modified(|open| {
            let free = *open < MAX_DEV_SOCKETS;
            if free {
                *open += 1;
            }
            free
        });
        taken.then(|| Slot(clients.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.sockets.send_modify(|open| *open = open.saturating_sub(1));
    }
}

impl Clients {
    /// The sockets of the session `session` on the listener's `port`, with build 1 and no error, and the receiver of
    /// their events.
    #[must_use]
    pub fn new(session: String, port: u16) -> (Arc<Clients>, mpsc::Receiver<ClientEvent>) {
        let (events, receiver) = mpsc::channel(CLIENT_EVENTS);
        let clients = Clients {
            session,
            port,
            state: watch::Sender::new(PageState { build: 1, error: None, route_errors: BTreeMap::new() }),
            pages: Mutex::default(),
            events,
            closing: watch::Sender::new(false),
            sockets: watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            hello_fired: watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            frames_held: watch::Sender::new(false),
        };
        (Arc::new(clients), receiver)
    }

    /// The session id.
    #[must_use]
    pub fn session(&self) -> &str {
        &self.session
    }

    /// The build and the error that a page that says `hello` gets.
    pub fn set_state(&self, state: PageState) {
        self.state.send_replace(state);
    }

    /// The errors of the routes that pages could not open ([`PageState::route_errors`]); the rest of the state stays.
    pub fn set_route_errors(&self, route_errors: BTreeMap<String, ErrorBody>) {
        self.state.send_modify(|state| state.route_errors = route_errors);
    }

    /// The ids of the pages after `hello`, sorted.
    #[must_use]
    pub fn ids(&self) -> Vec<String> {
        self.lock_pages().keys().cloned().collect()
    }

    /// Sends one frame to one page; `false` when the page is gone, or when it fell behind by [`PAGE_QUEUE`] frames: its
    /// socket then closes with [`CLOSE_BEHIND`].
    pub fn send(&self, client: &str, frame: ServerFrame) -> bool {
        let pages = self.lock_pages();
        let Some(page) = pages.get(client) else { return false };
        match page.sender.try_send(frame) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                page.behind.notify_one();
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// Closes each socket, and refuses each later upgrade with 503: the session ended (review of Task 23).
    pub fn close_all(&self) {
        self.closing.send_replace(true);
    }

    /// Ends when [`Clients::close_all`] was called.
    async fn closed(&self) {
        // The sender lives as long as `self`.
        let _ = self.closing.subscribe().wait_for(|closing| *closing).await;
    }

    /// Ends the wait for `hello` of each socket whose upgrade was answered before this call, as the end of
    /// [`HELLO_LIMIT`] does. A test hook.
    #[cfg(feature = "test-support")]
    pub fn fire_hello_limit(&self) {
        self.hello_fired.send_modify(|fired| *fired += 1);
    }

    /// While `held`, the task of each socket takes no frame from its queue, so that a test can fill the queue. A test
    /// hook.
    #[cfg(feature = "test-support")]
    pub fn hold_frames(&self, held: bool) {
        self.frames_held.send_replace(held);
    }

    /// Ends when no test holds the frames ([`Clients::hold_frames`]); at once in the product.
    async fn frames_released(&self) {
        #[cfg(feature = "test-support")]
        {
            // The sender lives as long as `self`.
            let _ = self.frames_held.subscribe().wait_for(|held| !*held).await;
        }
    }

    /// The mark of the time of an upgrade, for [`Clients::hello_limit`].
    fn hello_mark(&self) -> u64 {
        #[cfg(feature = "test-support")]
        return *self.hello_fired.borrow();
        #[cfg(not(feature = "test-support"))]
        0
    }

    /// The end of the wait for `hello` of a socket whose upgrade had the mark `mark`.
    async fn hello_limit(&self, mark: u64) {
        #[cfg(feature = "test-support")]
        {
            let mut fired = self.hello_fired.subscribe();
            tokio::select! {
                () = tokio::time::sleep(HELLO_LIMIT) => {}
                // The sender lives as long as `self`.
                _ = fired.wait_for(|fired| *fired > mark) => {}
            }
        }
        #[cfg(not(feature = "test-support"))]
        {
            let _ = mark;
            tokio::time::sleep(HELLO_LIMIT).await;
        }
    }

    /// Waits until `count` sockets are open. A test hook: the event of a socket that ended.
    #[cfg(feature = "test-support")]
    pub async fn until_sockets(&self, count: usize) {
        // The sender lives as long as `self`, so the wait ends only by its condition.
        let _ = self.sockets.subscribe().wait_for(|open| *open == count).await;
    }

    /// The handler of `GET /__ferrobase/dev/ws`: 403 for a request that `guard::check` refuses, 503 when
    /// [`MAX_DEV_SOCKETS`] sockets are open.
    pub async fn upgrade(self: Arc<Self>, headers: HeaderMap, upgrade: WebSocketUpgrade) -> Response {
        if let Err(status) = guard::check(&headers, self.port) {
            return status.into_response();
        }
        if *self.closing.borrow() {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let Some(slot) = Slot::take(&self) else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let mark = self.hello_mark();
        upgrade.max_message_size(MAX_CLIENT_FRAME).max_frame_size(MAX_CLIENT_FRAME).on_upgrade(move |socket| async move {
            self.serve(socket, mark).await;
            drop(slot);
        })
    }

    fn lock_pages(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Page>> {
        // The map has no invariant that a panic can break half way.
        self.pages.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The task of one socket: `hello`, then the frames of the page and the frames to it, until either side ends.
    async fn serve(&self, mut socket: WebSocket, mark: u64) {
        let hello = tokio::select! {
            text = next_text(&mut socket) => text,
            () = self.hello_limit(mark) => None,
            () = self.closed() => None,
        };
        let Some(Ok(ClientFrame::Hello { client, session, build })) = hello.map(|text| parse_client_frame(&text)) else {
            close(socket).await;
            return;
        };
        let state = self.state.borrow().clone();
        let refused = if !is_client_id(&client) {
            Some(None)
        } else if session != self.session {
            Some(Some("another session"))
        } else if build != state.build {
            Some(Some("another build"))
        } else {
            None
        };
        if let Some(reason) = refused {
            if let Some(reason) = reason {
                let _ = send(&mut socket, &ServerFrame::Reload { build: state.build, reason: reason.to_string() }).await;
            }
            close(socket).await;
            return;
        }
        let (sender, mut frames) = mpsc::channel(PAGE_QUEUE);
        let behind = Arc::new(tokio::sync::Notify::new());
        // The place of `Joined` in the queue of the loop is taken before the lock (no wait under it). It fails only when
        // the loop ended.
        let Ok(permit) = self.events.reserve().await else {
            close(socket).await;
            return;
        };
        // A second socket with the id of a page that is open is no page of its own. `Joined` is sent under the lock,
        // as `Gone` is: so the loop gets the events of one id in the order of the map's changes.
        let added = match self.lock_pages().entry(client.clone()) {
            std::collections::btree_map::Entry::Occupied(_) => false,
            std::collections::btree_map::Entry::Vacant(place) => {
                place.insert(Page { sender, behind: behind.clone() });
                permit.send(ClientEvent::Joined { client: client.clone() });
                true
            }
        };
        if !added {
            close(socket).await;
            return;
        }
        let mut end = End::default();
        let error = state.error.or_else(|| state.route_errors.get(&client).cloned());
        if send(&mut socket, &ServerFrame::Ready { build: state.build, error }).await {
            end = self.run(&mut socket, &client, &mut frames, &behind).await;
        }
        {
            // `Gone` under the lock (review of Task 22): a page that connects again with its id after the removal
            // sends its `Joined` after this `Gone`, so the loop never removes the new page by mistake. Its place in the
            // queue is taken before the lock; with no place (the loop ended) no one reads it.
            let permit = self.events.reserve().await;
            let mut pages = self.lock_pages();
            pages.remove(&client);
            if let Ok(permit) = permit {
                permit.send(ClientEvent::Gone { client, left: end.left });
            }
        }
        match end.close {
            Some(code) => close_with(socket, code).await,
            None => close(socket).await,
        }
    }

    /// The frames of a page that joined, and the frames to it, until the socket ends or a frame is refused. A page that
    /// fell behind gives [`CLOSE_BEHIND`], the code of its close.
    async fn run(
        &self,
        socket: &mut WebSocket,
        client: &str,
        frames: &mut mpsc::Receiver<ServerFrame>,
        behind: &tokio::sync::Notify,
    ) -> End {
        loop {
            tokio::select! {
                biased;
                () = behind.notified() => return End { close: Some(CLOSE_BEHIND), left: false },
                () = self.closed() => return End::default(),
                incoming = next_frame(socket) => {
                    let text = match incoming {
                        Incoming::Text(text) => text,
                        Incoming::Left => return End { close: None, left: true },
                        Incoming::Ended => return End::default(),
                    };
                    let event = match parse_client_frame(&text) {
                        Ok(ClientFrame::Delivered { file }) => ClientEvent::Delivered { client: client.to_string(), file },
                        Ok(ClientFrame::Applied { build, result }) => ClientEvent::Applied { client: client.to_string(), build, result },
                        // A second `hello`, or a frame that is refused.
                        _ => return End::default(),
                    };
                    // A full queue makes the socket wait; an error is a loop that ended.
                    let _ = self.events.send(event).await;
                }
                frame = async {
                    self.frames_released().await;
                    frames.recv().await
                } => {
                    // The sender is in the map until this task ends: the queue does not end first.
                    let Some(frame) = frame else { return End::default() };
                    if !send(socket, &frame).await {
                        return End::default();
                    }
                }
            }
        }
    }
}

/// How the socket of a page that joined ended.
#[derive(Default)]
struct End {
    /// The code of the server's close, if not the plain close.
    close: Option<u16>,
    /// The page closed with the code 1001 ("going away"): a browser that unloads the page does so.
    left: bool,
}

/// The close code that a browser sends for each socket of a page that it unloads (RFC 6455, 7.4.1).
const GOING_AWAY: u16 = 1001;

/// What the page sent.
enum Incoming {
    Text(String),
    /// The page went away (a close with [`GOING_AWAY`]).
    Left,
    /// The socket ended or failed, or the page sent a frame that is not text.
    Ended,
}

/// The next frame of the page.
async fn next_frame(socket: &mut WebSocket) -> Incoming {
    loop {
        match socket.recv().await {
            Some(Ok(Message::Text(text))) => return Incoming::Text(text.to_string()),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(Message::Close(Some(frame)))) if frame.code == GOING_AWAY => return Incoming::Left,
            Some(Ok(Message::Binary(_) | Message::Close(_)) | Err(_)) | None => return Incoming::Ended,
        }
    }
}

/// The next text frame of the page; `None` when the socket ended, failed, or sent a frame that is not text.
async fn next_text(socket: &mut WebSocket) -> Option<String> {
    match next_frame(socket).await {
        Incoming::Text(text) => Some(text),
        Incoming::Left | Incoming::Ended => None,
    }
}

/// Sends `frame` as JSON text; `false` when the socket failed.
async fn send(socket: &mut WebSocket, frame: &ServerFrame) -> bool {
    let Ok(text) = serde_json::to_string(frame) else {
        return false;
    };
    socket.send(Message::Text(text.into())).await.is_ok()
}

/// Closes the socket; a socket that failed already needs nothing more.
async fn close(mut socket: WebSocket) {
    let _ = socket.send(Message::Close(None)).await;
}

/// Closes the socket with `code`.
async fn close_with(mut socket: WebSocket, code: u16) {
    let frame = axum::extract::ws::CloseFrame { code, reason: "the page fell behind".into() };
    let _ = socket.send(Message::Close(Some(frame))).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_id_is_a_uuid_in_lower_case() {
        assert!(is_client_id("0b7f3c4e-2d1a-4c55-9a7e-1f2b3c4d5e6f"));
        for refused in [
            "ferrobase-observer",
            "",
            "0B7F3C4E-2D1A-4C55-9A7E-1F2B3C4D5E6F",
            "0b7f3c4e2d1a4c559a7e1f2b3c4d5e6f",
            "0b7f3c4e-2d1a-4c55-9a7e-1f2b3c4d5e6g",
            "0b7f3c4e-2d1a-4c55-9a7e-1f2b3c4d5e6f0",
            "0b7f3c4e-2d1a-4c55-9a7e_1f2b3c4d5e6f",
        ] {
            assert!(!is_client_id(refused), "{refused:?}");
        }
    }
}
