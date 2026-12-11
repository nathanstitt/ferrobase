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

/// What the sockets tell the loop.
#[derive(Debug)]
pub enum ClientEvent {
    /// A page of the current session and build: the loop registers it with the engine.
    Joined {
        /// The client id of the page.
        client: String,
    },
    /// The socket of a page that joined closed: the loop removes the page from the engine (`remove_client`).
    Gone {
        /// The client id of the page.
        client: String,
    },
    /// A patch or a lazy chunk ran in a page.
    Delivered {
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
    pages: Mutex<BTreeMap<String, mpsc::UnboundedSender<ServerFrame>>>,
    events: mpsc::UnboundedSender<ClientEvent>,
    /// The open sockets (before and after `hello`), at most [`MAX_DEV_SOCKETS`].
    sockets: watch::Sender<usize>,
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
    pub fn new(session: String, port: u16) -> (Arc<Clients>, mpsc::UnboundedReceiver<ClientEvent>) {
        let (events, receiver) = mpsc::unbounded_channel();
        let clients = Clients {
            session,
            port,
            state: watch::Sender::new(PageState { build: 1, error: None }),
            pages: Mutex::default(),
            events,
            sockets: watch::Sender::new(0),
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

    /// The ids of the pages after `hello`, sorted.
    #[must_use]
    pub fn ids(&self) -> Vec<String> {
        self.lock_pages().keys().cloned().collect()
    }

    /// Sends one frame to one page; `false` when the page is gone.
    pub fn send(&self, client: &str, frame: ServerFrame) -> bool {
        self.lock_pages().get(client).is_some_and(|page| page.send(frame).is_ok())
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
        let Some(slot) = Slot::take(&self) else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        upgrade.max_message_size(MAX_CLIENT_FRAME).max_frame_size(MAX_CLIENT_FRAME).on_upgrade(move |socket| async move {
            self.serve(socket).await;
            drop(slot);
        })
    }

    fn lock_pages(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, mpsc::UnboundedSender<ServerFrame>>> {
        // The map has no invariant that a panic can break half way.
        self.pages.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The task of one socket: `hello`, then the frames of the page and the frames to it, until either side ends.
    async fn serve(&self, mut socket: WebSocket) {
        let Some(Ok(ClientFrame::Hello { client, session, build })) = next_text(&mut socket).await.map(|text| parse_client_frame(&text))
        else {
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
        let (sender, mut frames) = mpsc::unbounded_channel();
        // A second socket with the id of a page that is open is no page of its own.
        let added = match self.lock_pages().entry(client.clone()) {
            std::collections::btree_map::Entry::Occupied(_) => false,
            std::collections::btree_map::Entry::Vacant(place) => {
                place.insert(sender);
                true
            }
        };
        if !added {
            close(socket).await;
            return;
        }
        let _ = self.events.send(ClientEvent::Joined { client: client.clone() });
        if send(&mut socket, &ServerFrame::Ready { build: state.build, error: state.error }).await {
            self.run(&mut socket, &client, &mut frames).await;
        }
        self.lock_pages().remove(&client);
        let _ = self.events.send(ClientEvent::Gone { client });
        close(socket).await;
    }

    /// The frames of a page that joined, and the frames to it, until the socket ends or a frame is refused.
    async fn run(&self, socket: &mut WebSocket, client: &str, frames: &mut mpsc::UnboundedReceiver<ServerFrame>) {
        loop {
            tokio::select! {
                text = next_text(socket) => {
                    let event = match text.map(|text| parse_client_frame(&text)) {
                        Some(Ok(ClientFrame::Delivered { file })) => ClientEvent::Delivered { file },
                        Some(Ok(ClientFrame::Applied { build, result })) => ClientEvent::Applied { client: client.to_string(), build, result },
                        // A second `hello`, a frame that is refused, or the end of the socket.
                        _ => return,
                    };
                    let _ = self.events.send(event);
                }
                frame = frames.recv() => {
                    let Some(frame) = frame else { return };
                    if !send(socket, &frame).await {
                        return;
                    }
                }
            }
        }
    }
}

/// The next text frame of the page; `None` when the socket ended, failed, or sent a frame that is not text.
async fn next_text(socket: &mut WebSocket) -> Option<String> {
    loop {
        match socket.recv().await? {
            Ok(Message::Text(text)) => return Some(text.to_string()),
            Ok(Message::Ping(_) | Message::Pong(_)) => {}
            Ok(Message::Binary(_) | Message::Close(_)) | Err(_) => return None,
        }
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
