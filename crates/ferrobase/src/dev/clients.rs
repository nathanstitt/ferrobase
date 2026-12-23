//! The dev sockets (spec 13): `GET /__ferrobase/dev/ws`, one socket for each page. A page sends `hello` with its
//! client id, the session and its build number; a page of the current session and build is registered and gets
//! `ready`, any other page gets `reload`. The loop of the session reads what the sockets tell it ([`ClientEvent`]) and
//! sends frames to a page by its client id.
use std::{
    collections::BTreeMap,
    net::IpAddr,
    sync::{Arc, Mutex, PoisonError},
};

use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use tokio::sync::{mpsc, watch};

use super::frames::{
    ClientFrame, ClientPlatform, ErrorBody, LogLevel, MAX_CLIENT_FRAME, MAX_DEV_SOCKETS, ServerFrame, is_log_frame, parse_client_frame,
};
use super::guard;
use super::native_log::{LogLimit, dropped_line, terminal_line};
use super::rules::Action;
use super::secret::SessionSecret;
use crate::build_command::printable;

/// The shell part of the dev client, served at `/__ferrobase/dev/client.js`.
pub const DEV_SHELL: &str = include_str!("shell.js");

/// The most frames that wait for one page. A page that falls behind by more gets no more frames: its socket closes
/// with [`CLOSE_BEHIND`], and the page reloads (review of Task 22).
pub const PAGE_QUEUE: usize = 256;

/// The close code of the socket of a page that fell behind ([`PAGE_QUEUE`]): the shell reloads the page.
pub const CLOSE_BEHIND: u16 = 4001;

/// The close code of a native `hello` with no secret or a wrong one, or of a platform with no engine (spec 9 of 5e):
/// the bundle of the phone is of an earlier start of the dev server, and the shell reloads it one time.
pub const CLOSE_SECRET: u16 = 4003;

/// Why a `hello` gets no `ready` ([`Clients::hello_build`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelloRefused {
    /// The build of the client is not the build of the engine of its platform: `reload` with this build.
    Reload(u64),
    /// The session has no engine of the platform of the client: close with [`CLOSE_SECRET`].
    NoEngine,
}

/// What the sockets tell the loop.
#[derive(Debug)]
pub enum ClientEvent {
    /// A page of the current session and build: the loop registers it with the engine.
    Joined {
        /// The client id of the page.
        client: String,
        /// The platform of the client.
        platform: ClientPlatform,
        /// The runtime version of a native binary, when its `hello` gave one.
        fingerprint: Option<String>,
    },
    /// The socket of a page that joined closed. The page can connect again with its id (spec D34): the loop keeps its
    /// state in the engine until the next build, and removes it then (`remove_client`). A page that went away (a reload,
    /// a link to another site, a closed tab) is removed at once (final review, item 1).
    Gone {
        /// The client id of the page.
        client: String,
        /// The platform of the client.
        platform: ClientPlatform,
        /// The page closed its socket with the code 1001 ("going away"), as a browser does when it unloads a page.
        left: bool,
    },
    /// A patch or a lazy chunk ran in a page.
    Delivered {
        /// The client id of the page.
        client: String,
        /// The file name of the payload.
        file: String,
        /// The platform of the client.
        platform: ClientPlatform,
    },
    /// What a page did with an update.
    Applied {
        /// The client id of the page.
        client: String,
        /// The platform of the client.
        platform: ClientPlatform,
        /// The build number of the page after the update.
        build: u64,
        /// What the page did.
        result: Action,
    },
    /// A phone sent a `log` frame, and the rate limit let its line out (spec 9 of 5e).
    Log {
        /// The client id of the phone.
        client: String,
        /// The platform of the client.
        platform: ClientPlatform,
        /// The `console` function.
        level: LogLevel,
        /// The text.
        message: String,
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
    /// The session secret, which a native `hello` must give (spec 9 of 5e).
    secret: Arc<SessionSecret>,
    /// The state of the engine of each platform that has one: a `hello` is checked against the state of its own
    /// platform (ruling H3 of the pre-flight review).
    state: watch::Sender<BTreeMap<ClientPlatform, PageState>>,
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
    /// The lazy requests that wait for the `hello` of their client id ([`Clients::wait_for_page`]), by client id.
    held: watch::Sender<BTreeMap<String, Held>>,
    /// Raised by a test: each lazy request that waits ends as at [`LAZY_HOLD_LIMIT`].
    #[cfg(feature = "test-support")]
    lazy_hold_fired: watch::Sender<u64>,
}

/// The lazy requests of one client id that wait for its `hello`.
#[derive(Debug, Default)]
struct Held {
    /// The number of requests that wait.
    count: usize,
    /// A `hello` of the id was refused: the page reloads with another id, so each wait ends.
    refused: bool,
}

/// What the wait of a lazy request for the `hello` of its client id gives ([`Clients::wait_for_page`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageWait {
    /// The page of the id said `hello` and joined: its `Joined` is in the queue of the loop.
    Joined,
    /// A `hello` of the id was refused (another session or build, or a refused native or LAN `hello`): 404.
    Refused,
    /// No `hello` came within [`LAZY_HOLD_LIMIT`]: 404.
    Limit,
    /// No place to wait ([`MAX_HELD_LAZY`], [`MAX_HELD_LAZY_PER_PAGE`]): 404 at once.
    Full,
    /// The session ended ([`Clients::close_all`]): 503.
    Closed,
}

/// The longest time that a lazy request waits for the `hello` of its client id. A reloaded page imports its first route
/// before its socket says `hello`; a page whose `hello` does not come in this time gets 404.
pub const LAZY_HOLD_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The most lazy requests that wait for a `hello`, of all ids: the size of the lazy queue of the loop. Each one keeps a
/// connection open; a request over the limit gets 404 at once.
///
/// Any client that passes the guard (same origin, or a listed peer) can keep all places full with random ids. A real
/// reloaded page then gets 404 at once, as before the hold. Accepted for the dev server (controller ruling,
/// 2026-12-22).
pub const MAX_HELD_LAZY: usize = 64;

/// The most lazy requests of one client id that wait for its `hello`. A page asks for its layouts and its route before
/// its `hello`: a few. A request over the limit gets 404 at once.
pub const MAX_HELD_LAZY_PER_PAGE: usize = 8;

/// The most events of the sockets that wait for the loop.
pub const CLIENT_EVENTS: usize = 1024;

/// The longest time that a socket may wait before its `hello`. Else 32 sockets that say nothing would keep each page
/// out (review of Task 22).
pub const HELLO_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A page after `hello`: its queue of frames, and the signal that it fell behind.
struct Page {
    sender: mpsc::Sender<ServerFrame>,
    behind: Arc<tokio::sync::Notify>,
    platform: ClientPlatform,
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

/// One place of a lazy request that waits for a `hello` ([`Clients::wait_for_page`]), given back when the wait ends or
/// its future is dropped (a connection that closed).
struct Hold<'a> {
    clients: &'a Clients,
    client: &'a str,
}

impl<'a> Hold<'a> {
    /// A place for one more request of `client`; `None` over [`MAX_HELD_LAZY`] or [`MAX_HELD_LAZY_PER_PAGE`].
    fn take(clients: &'a Clients, client: &'a str) -> Option<Hold<'a>> {
        let taken = clients.held.send_if_modified(|held| {
            let all: usize = held.values().map(|page| page.count).sum();
            let mine = held.get(client).map_or(0, |page| page.count);
            let free = all < MAX_HELD_LAZY && mine < MAX_HELD_LAZY_PER_PAGE;
            if free {
                held.entry(client.to_string()).or_default().count += 1;
            }
            free
        });
        // Lazy: a guard made for a refused place would give back a place of another request when it drops.
        taken.then(|| Hold { clients, client })
    }
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        self.clients.held.send_modify(|held| {
            if let Some(page) = held.get_mut(self.client) {
                page.count = page.count.saturating_sub(1);
                if page.count == 0 {
                    held.remove(self.client);
                }
            }
        });
    }
}

impl Clients {
    /// The sockets of the session `session` with the secret `secret`, with web build 1 and no error (and no native
    /// engine until [`Clients::set_state`] gives one), and the receiver of their events. The sockets of all listeners
    /// of a session share one set; each upgrade is checked against the lists of its own listener
    /// ([`Clients::upgrade`]).
    #[must_use]
    pub fn new(session: String, secret: Arc<SessionSecret>) -> (Arc<Clients>, mpsc::Receiver<ClientEvent>) {
        let (events, receiver) = mpsc::channel(CLIENT_EVENTS);
        let web = PageState { build: 1, error: None, route_errors: BTreeMap::new() };
        let clients = Clients {
            session,
            secret,
            state: watch::Sender::new(BTreeMap::from([(ClientPlatform::Web, web)])),
            pages: Mutex::default(),
            events,
            closing: watch::Sender::new(false),
            sockets: watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            hello_fired: watch::Sender::new(0),
            #[cfg(feature = "test-support")]
            frames_held: watch::Sender::new(false),
            held: watch::Sender::new(BTreeMap::new()),
            #[cfg(feature = "test-support")]
            lazy_hold_fired: watch::Sender::new(0),
        };
        (Arc::new(clients), receiver)
    }

    /// The session id.
    #[must_use]
    pub fn session(&self) -> &str {
        &self.session
    }

    /// The build and the error that a client of `platform` that says `hello` gets.
    pub fn set_state(&self, platform: ClientPlatform, state: PageState) {
        self.state.send_modify(|states| {
            states.insert(platform, state);
        });
    }

    /// The errors of the routes that pages could not open ([`PageState::route_errors`]); the rest of the web state
    /// stays.
    pub fn set_route_errors(&self, route_errors: BTreeMap<String, ErrorBody>) {
        self.state.send_modify(|states| {
            if let Some(web) = states.get_mut(&ClientPlatform::Web) {
                web.route_errors = route_errors;
            }
        });
    }

    /// The state that a `hello` of `platform` with the build `build` gets in `ready`; else why it gets none. The build
    /// is compared with the build of the engine of `platform` only.
    ///
    /// # Errors
    ///
    /// [`HelloRefused::Reload`] for another build, [`HelloRefused::NoEngine`] for a platform with no engine.
    pub fn hello_build(&self, platform: ClientPlatform, build: u64) -> Result<PageState, HelloRefused> {
        let states = self.state.borrow();
        let Some(state) = states.get(&platform) else { return Err(HelloRefused::NoEngine) };
        if state.build == build { Ok(state.clone()) } else { Err(HelloRefused::Reload(state.build)) }
    }

    /// The ids of the clients of `platform` after `hello`, sorted.
    #[must_use]
    pub fn ids_of(&self, platform: ClientPlatform) -> Vec<String> {
        self.lock_pages().iter().filter(|(_, page)| page.platform == platform).map(|(id, _)| id.clone()).collect()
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

    /// The end of the wait for `hello` of a socket whose upgrade had the mark `mark`. In a test build only
    /// [`Clients::fire_hello_limit`] ends it, so no test depends on how fast the machine is (review M4 of NB-3).
    async fn hello_limit(&self, mark: u64) {
        #[cfg(feature = "test-support")]
        {
            // The sender lives as long as `self`.
            let _ = self.hello_fired.subscribe().wait_for(|fired| *fired > mark).await;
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

    /// What a lazy request of the client id `client` may do. A reloaded page imports its first route before its socket
    /// says `hello`, so a request of an id with no page waits for the `hello` of that id (NB-3):
    /// - [`PageWait::Joined`]: the page of the id joined, at once or during the wait. Its `Joined` is then in the queue
    ///   of the loop, and each select of the loop takes the events of the sockets before the lazy requests: the loop
    ///   knows the page when it judges the request.
    /// - [`PageWait::Refused`]: a `hello` of the id was refused during the wait; the page reloads with another id. A
    ///   `hello` refused before the request came does not end its wait (ruling R3 is of a wait that exists): the
    ///   request waits for its limit, then gets 404. The exception: when another request of the id still waits, the
    ///   id keeps its refusal, and the new request ends `Refused` at once. Both give 404.
    /// - [`PageWait::Limit`]: no `hello` within [`LAZY_HOLD_LIMIT`] (in a test build: until
    ///   [`Clients::fire_lazy_hold_limit`]).
    /// - [`PageWait::Full`]: [`MAX_HELD_LAZY_PER_PAGE`] requests of the id, or [`MAX_HELD_LAZY`] in all, wait already.
    /// - [`PageWait::Closed`]: the session ended.
    pub async fn wait_for_page(&self, client: &str) -> PageWait {
        if self.lock_pages().contains_key(client) {
            return PageWait::Joined;
        }
        // The mark comes before the place: a fire after the count of the place is visible (`until_lazy_held`) is
        // after the mark, so it ends this wait.
        let mark = self.lazy_hold_mark();
        let Some(_hold) = Hold::take(self, client) else {
            return PageWait::Full;
        };
        // The place is taken before the first check: `serve` changes `held` after it inserts the page or refuses the
        // `hello`, and `wait_for` checks the current value first, so no `hello` is missed. The check takes the lock of
        // `pages` under the read lock of `held`; `serve` never changes `held` under the lock of `pages`.
        let mut held = self.held.subscribe();
        let page_open = || self.lock_pages().contains_key(client);
        tokio::select! {
            biased;
            () = self.closed() => PageWait::Closed,
            ended = held.wait_for(|held| page_open() || held.get(client).is_some_and(|page| page.refused)) => {
                // The sender lives as long as `self`.
                let refused = ended.is_ok_and(|held| held.get(client).is_some_and(|page| page.refused));
                if refused && !page_open() { PageWait::Refused } else { PageWait::Joined }
            }
            () = self.lazy_hold_limit(mark) => PageWait::Limit,
        }
    }

    /// Ends each wait of a lazy request of `client` ([`Clients::wait_for_page`]): a `hello` of the id was refused.
    fn refuse_held(&self, client: &str) {
        self.held.send_if_modified(|held| {
            let Some(page) = held.get_mut(client) else { return false };
            page.refused = true;
            true
        });
    }

    /// The mark of the time of the start of a wait, for [`Clients::lazy_hold_limit`].
    fn lazy_hold_mark(&self) -> u64 {
        #[cfg(feature = "test-support")]
        return *self.lazy_hold_fired.borrow();
        #[cfg(not(feature = "test-support"))]
        0
    }

    /// The end of the wait of a lazy request that began with the mark `mark`. In a test build only
    /// [`Clients::fire_lazy_hold_limit`] ends it, so no test depends on how fast the machine is (review I1 of NB-3).
    async fn lazy_hold_limit(&self, mark: u64) {
        #[cfg(feature = "test-support")]
        {
            // The sender lives as long as `self`.
            let _ = self.lazy_hold_fired.subscribe().wait_for(|fired| *fired > mark).await;
        }
        #[cfg(not(feature = "test-support"))]
        {
            let _ = mark;
            tokio::time::sleep(LAZY_HOLD_LIMIT).await;
        }
    }

    /// Ends the wait of each lazy request that waits for a `hello` and began before this call, as the end of
    /// [`LAZY_HOLD_LIMIT`] does. A test hook.
    #[cfg(feature = "test-support")]
    pub fn fire_lazy_hold_limit(&self) {
        self.lazy_hold_fired.send_modify(|fired| *fired += 1);
    }

    /// Waits until `count` lazy requests wait for a `hello`. A test hook: the event of a request that began or ended
    /// its wait.
    #[cfg(feature = "test-support")]
    pub async fn until_lazy_held(&self, count: usize) {
        // The sender lives as long as `self`, so the wait ends only by its condition.
        let _ = self.held.subscribe().wait_for(|held| held.values().map(|page| page.count).sum::<usize>() == count).await;
    }

    /// The handler of `GET /__ferrobase/dev/ws`: 403 for a request that `guard::check` refuses (with the `lists` of the
    /// listener that took the connection and the `peer` address of the connection), 503 when [`MAX_DEV_SOCKETS`]
    /// sockets are open.
    pub async fn upgrade(self: Arc<Self>, lists: &guard::Lists, headers: HeaderMap, peer: IpAddr, upgrade: WebSocketUpgrade) -> Response {
        if let Err(status) = guard::check(&headers, lists, peer) {
            return status.into_response();
        }
        if *self.closing.borrow() {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let Some(slot) = Slot::take(&self) else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let mark = self.hello_mark();
        let phones_only = lists.phones_only;
        upgrade.max_message_size(MAX_CLIENT_FRAME).max_frame_size(MAX_CLIENT_FRAME).on_upgrade(move |socket| async move {
            self.serve(socket, mark, phones_only).await;
            drop(slot);
        })
    }

    fn lock_pages(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Page>> {
        // The map has no invariant that a panic can break half way.
        self.pages.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The task of one socket: `hello`, then the frames of the page and the frames to it, until either side ends.
    async fn serve(&self, mut socket: WebSocket, mark: u64, phones_only: bool) {
        let hello = tokio::select! {
            text = next_text(&mut socket) => text,
            () = self.hello_limit(mark) => None,
            () = self.closed() => None,
        };
        let Some(Ok(ClientFrame::Hello { client, session, build, platform, secret, fingerprint })) =
            hello.map(|text| parse_client_frame(&text))
        else {
            close(socket).await;
            return;
        };
        // Spec 9 of 5e: a native `hello` gives the secret of the head line, checked before the session and the build
        // (in the same time for each wrong value); else the socket closes with 4003 and no frame, and nothing is
        // registered. A platform with no engine cannot come from a bundle of this session either.
        let native = platform != ClientPlatform::Web;
        // Each refused `hello` ends the waits of the lazy requests of its id (NB-3): no page of that id comes.
        if phones_only && !native {
            self.refuse_held(&client);
            close_with(socket, CLOSE_SECRET, "the LAN listener serves phones only").await;
            return;
        }
        if native && !secret.is_some_and(|secret| self.secret.matches(secret.expose())) {
            self.refuse_held(&client);
            close_with(socket, CLOSE_SECRET, "no session secret").await;
            return;
        }
        let state = match self.hello_build(platform, build) {
            Ok(state) => state,
            Err(HelloRefused::Reload(current)) => PageState { build: current, error: None, route_errors: BTreeMap::new() },
            Err(HelloRefused::NoEngine) => {
                self.refuse_held(&client);
                close_with(socket, CLOSE_SECRET, "no engine of the platform").await;
                return;
            }
        };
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
            self.refuse_held(&client);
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
                place.insert(Page { sender, behind: behind.clone(), platform });
                permit.send(ClientEvent::Joined { client: client.clone(), platform, fingerprint });
                true
            }
        };
        // After the lock of `pages` is dropped: the lazy requests of the id that wait see the page
        // ([`Clients::wait_for_page`]). A second socket of an open id adds nothing, and its waits saw the page already.
        if added {
            self.held.send_if_modified(|held| held.contains_key(&client));
        }
        if !added {
            close(socket).await;
            return;
        }
        let mut end = End::default();
        let error = state.error.or_else(|| state.route_errors.get(&client).cloned());
        if send(&mut socket, &ServerFrame::Ready { build: state.build, error }).await {
            end = self.run(&mut socket, (&client, platform), &mut frames, &behind).await;
        }
        {
            // `Gone` under the lock (review of Task 22): a page that connects again with its id after the removal
            // sends its `Joined` after this `Gone`, so the loop never removes the new page by mistake. Its place in the
            // queue is taken before the lock; with no place (the loop ended) no one reads it.
            let permit = self.events.reserve().await;
            let mut pages = self.lock_pages();
            pages.remove(&client);
            if let Ok(permit) = permit {
                permit.send(ClientEvent::Gone { client, platform, left: end.left });
            }
        }
        match end.close {
            Some(code) => close_with(socket, code, "the page fell behind").await,
            None => close(socket).await,
        }
    }

    /// The frames of a page that joined, and the frames to it, until the socket ends or a frame is refused. A page that
    /// fell behind gives [`CLOSE_BEHIND`], the code of its close.
    async fn run(
        &self,
        socket: &mut WebSocket,
        page: (&str, ClientPlatform),
        frames: &mut mpsc::Receiver<ServerFrame>,
        behind: &tokio::sync::Notify,
    ) -> End {
        let (client, platform) = page;
        let mut logs = LogLimit::default();
        let end = loop {
            tokio::select! {
                biased;
                () = behind.notified() => break End { close: Some(CLOSE_BEHIND), left: false },
                () = self.closed() => break End::default(),
                incoming = next_frame(socket) => {
                    let text = match incoming {
                        Incoming::Text(text) => text,
                        Incoming::Left => break End { close: None, left: true },
                        Incoming::Ended => break End::default(),
                    };
                    let event = match parse_client_frame(&text) {
                        Ok(ClientFrame::Delivered { file }) => ClientEvent::Delivered { client: client.to_string(), file, platform },
                        Ok(ClientFrame::Applied { build, result }) => {
                            ClientEvent::Applied { client: client.to_string(), platform, build, result }
                        }
                        Ok(ClientFrame::Log { level, message }) => {
                            if !admit(&mut logs, platform, client) {
                                continue;
                            }
                            write_line(&terminal_line(platform, client, level, &message));
                            ClientEvent::Log { client: client.to_string(), platform, level, message }
                        }
                        // Review 13, item 2: a `log` frame is text of the app (a lone surrogate, a cut message); one that
                        // does not parse is dropped, and the socket stays open. Review 14, item 1: its line is a fixed
                        // text (no text of the frame or of the parser), and the rate limit counts it.
                        Err(_) if is_log_frame(&text) => {
                            if admit(&mut logs, platform, client) {
                                tracing::warn!(
                                    platform = platform.as_str(),
                                    client = %printable(client),
                                    kind = "log",
                                    "a frame of a client does not parse: it is dropped"
                                );
                            }
                            continue;
                        }
                        // A second `hello`, or a frame that is refused.
                        _ => break End::default(),
                    };
                    // A full queue makes the socket wait; an error is a loop that ended.
                    let _ = self.events.send(event).await;
                }
                frame = async {
                    self.frames_released().await;
                    frames.recv().await
                } => {
                    // The sender is in the map until this task ends: the queue does not end first.
                    let Some(frame) = frame else { break End::default() };
                    if !send(socket, &frame).await {
                        break End::default();
                    }
                }
            }
        };
        if let Some(count) = logs.finish() {
            write_line(&dropped_line(platform, client, count));
        }
        end
    }
}

/// Whether the rate limit lets the line of one more `log` frame out; writes the line of the lines that it dropped
/// before, when a window with drops ended.
fn admit(logs: &mut LogLimit, platform: ClientPlatform, client: &str) -> bool {
    let (dropped, line) = logs.admit(std::time::Instant::now());
    if let Some(count) = dropped {
        write_line(&dropped_line(platform, client, count));
    }
    line
}

/// One line on stderr for a `log` frame (spec 9). The line is escaped already ([`terminal_line`]).
fn write_line(line: &str) {
    // In a test build the line goes through `eprintln!`, which the test harness captures: a test's lines are shown only
    // with its failure, not among the results of each run.
    #[cfg(feature = "test-support")]
    eprintln!("{line}");
    #[cfg(not(feature = "test-support"))]
    {
        use std::io::Write;

        // A stderr that cannot be written has no one to tell.
        let _ = writeln!(std::io::stderr().lock(), "{line}");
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

/// Closes the socket with `code` and the reason `reason`.
async fn close_with(mut socket: WebSocket, code: u16, reason: &'static str) {
    let frame = axum::extract::ws::CloseFrame { code, reason: reason.into() };
    let _ = socket.send(Message::Close(Some(frame))).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrobase_sync::test_support::HANG_GUARD;

    fn state(build: u64) -> PageState {
        PageState { build, error: None, route_errors: BTreeMap::new() }
    }

    /// Ruling H3 of the pre-flight review: a `hello` is checked against the build of the engine of its own platform.
    #[test]
    fn a_native_hello_with_the_build_of_its_engine_gets_ready_when_the_web_build_differs() {
        let secret = Arc::new(SessionSecret::new().unwrap());
        let (clients, _events) = Clients::new("s".into(), secret);
        clients.set_state(ClientPlatform::Web, state(5));
        clients.set_state(ClientPlatform::Ios, state(3));
        let answer = |platform, build| clients.hello_build(platform, build).map(|state| state.build);
        assert_eq!(answer(ClientPlatform::Ios, 3), Ok(3));
        assert_eq!(answer(ClientPlatform::Web, 5), Ok(5));
        assert_eq!(answer(ClientPlatform::Ios, 5), Err(HelloRefused::Reload(3)));
        assert_eq!(answer(ClientPlatform::Web, 3), Err(HelloRefused::Reload(5)));
        // No engine of the platform: no bundle of this session can name it.
        assert_eq!(answer(ClientPlatform::Android, 3), Err(HelloRefused::NoEngine));
    }

    /// The limits of the product: the tests end each wait with a fire, so this is the one check of the values.
    #[test]
    fn the_limits_of_the_product_are_5_s_for_a_lazy_request_and_10_s_for_a_hello() {
        assert_eq!(LAZY_HOLD_LIMIT, std::time::Duration::from_secs(5));
        assert_eq!(HELLO_LIMIT, std::time::Duration::from_secs(10));
    }

    fn clients() -> Arc<Clients> {
        Clients::new("s".into(), Arc::new(SessionSecret::new().unwrap())).0
    }

    /// Review I1 of NB-3: in a test build only the fire ends a lazy hold, so no test depends on how fast the machine is.
    /// The paused clock of this runtime goes to the next timer when the runtime has nothing to do: a timer of the hold
    /// would end it before the hang guard.
    #[tokio::test(start_paused = true)]
    async fn in_a_test_build_no_timer_ends_a_lazy_hold() {
        let clients = clients();
        let wait = tokio::time::timeout(HANG_GUARD, clients.wait_for_page("0b7f3c4e-2d1a-4c55-9a7e-1f2b3c4d5e6f")).await;
        assert!(wait.is_err(), "a timer ended the hold: {wait:?}");
    }

    /// Review M4 of NB-3: in a test build only the fire ends the wait for `hello`.
    #[tokio::test(start_paused = true)]
    async fn in_a_test_build_no_timer_ends_the_wait_for_hello() {
        let clients = clients();
        let mark = clients.hello_mark();
        assert!(tokio::time::timeout(HANG_GUARD, clients.hello_limit(mark)).await.is_err(), "a timer ended the wait");
    }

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
