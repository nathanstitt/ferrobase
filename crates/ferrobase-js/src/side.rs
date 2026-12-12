//! The side requests of a call on a shared thread (plan 3b, ruling 11): the requests that are served at the same time
//! as each other request of the call (fetch, the timers, the body streams). The requests of the database primitive keep
//! their order (`shared.rs`); a side request never waits for one of them, and none waits for another.
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Weak};
use std::time::Instant;

use ::bytes::Bytes;
use ferrobase_data::Clock;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;

use crate::pool::Pool;
use crate::primitives::error_text;

/// The kinds of request that are served at the same time as each other request of the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SideKind {
    /// A timer. It is no work in flight at the end of its call (ruling 17).
    Timer,
    /// A `fetch`.
    Fetch,
    /// A read of a body stream.
    BodyRead,
    /// A write of a body stream.
    BodyWrite,
    /// The answer of a route.
    Respond,
    /// The end of another side request.
    Cancel,
    /// A request that the test server of the pool answers with the bytes that it got (`__test.echoBytes`). A side kind
    /// only in a build with the feature `test-support`.
    #[cfg(feature = "test-support")]
    TestEcho,
}

/// True when `text` is a side request: a JSON object whose `op` is `timer`, `fetch`, `body.read`, `body.write`,
/// `respond` or `cancel` (and in a build with the feature `test-support` `test.echo`). `Side` serves `cancel` and
/// `timer` and refuses the others with `unavailable_here`; Tasks 5, 7 and 12 add their kinds.
///
/// The JS half builds each side request with one function (`sideRequest` in `server_module.js`), which writes `op` as
/// the first key, so the text begins `{"op":"<op>"`: this reads only that part, and the text of a database request is
/// not parsed.
pub(crate) fn side_kind(text: &str) -> Option<SideKind> {
    let rest = text.strip_prefix("{\"op\":\"")?;
    let op = rest.get(..rest.find('"')?)?;
    match op {
        "timer" => Some(SideKind::Timer),
        "fetch" => Some(SideKind::Fetch),
        "body.read" => Some(SideKind::BodyRead),
        "body.write" => Some(SideKind::BodyWrite),
        "respond" => Some(SideKind::Respond),
        "cancel" => Some(SideKind::Cancel),
        #[cfg(feature = "test-support")]
        "test.echo" => Some(SideKind::TestEcho),
        _ => None,
    }
}

impl SideKind {
    /// The name of the kind in a message: the `op` of its requests.
    pub(crate) fn name(self) -> &'static str {
        match self {
            SideKind::Timer => "timer",
            SideKind::Fetch => "fetch",
            SideKind::BodyRead => "body.read",
            SideKind::BodyWrite => "body.write",
            SideKind::Respond => "respond",
            SideKind::Cancel => "cancel",
            #[cfg(feature = "test-support")]
            SideKind::TestEcho => "test.echo",
        }
    }

    /// True for a kind that waits on the network or on a peer: the writer scope refuses it (ruling 34).
    pub(crate) fn waits_on_a_peer(self) -> bool {
        match self {
            SideKind::Timer | SideKind::Fetch | SideKind::BodyRead | SideKind::BodyWrite | SideKind::Respond => true,
            SideKind::Cancel => false,
            #[cfg(feature = "test-support")]
            SideKind::TestEcho => false,
        }
    }

    /// The message of a refusal while a kind is not built yet.
    fn not_built(self) -> &'static str {
        match self {
            SideKind::Timer => "the timers are built",
            SideKind::Fetch => "Task 5 adds fetch",
            SideKind::BodyRead | SideKind::BodyWrite => "Task 5 adds the body streams",
            SideKind::Respond => "Task 12 adds the answer of a route",
            SideKind::Cancel => "cancel is built",
            #[cfg(feature = "test-support")]
            SideKind::TestEcho => "the test server answers test.echo",
        }
    }
}

/// The answer text of a refusal with the code `unavailable_here`.
pub(crate) fn unavailable_here(message: String) -> String {
    error_text(&ferrobase_data::DbError { code: "unavailable_here", message, field: None, reason: None })
}

/// The refusal of a side request in a guard or a hook: the hook holds a write runtime.
pub(crate) fn refused_in_hook() -> String {
    unavailable_here("fetch, the timers and the body streams do not work in a guard or a hook: the hook holds a write runtime".to_string())
}

/// The refusal of a side request in the writer scope of a call on a shared thread (spec 8.6, ruling 34).
pub(crate) fn refused_in_transaction(kind: SideKind) -> String {
    unavailable_here(format!("{} is not available while a transaction is open: the call holds the single writer", kind.name()))
}

/// The streams of the body of a call. Task 5 fills it.
#[derive(Default)]
pub(crate) struct StreamTable {
    #[allow(dead_code, reason = "a placeholder: Task 5 replaces it with the streams")]
    streams: (),
}

/// A body that the call reads. Task 5 fills it.
#[allow(dead_code, reason = "declared here for Task 5, which fills it")]
pub(crate) struct Incoming;

/// A body that the call writes. Task 5 fills it.
#[allow(dead_code, reason = "declared here for Task 5, which fills it")]
pub(crate) struct Outgoing;

/// What a side request may use: the clock of the database (the clock itself, not the database or the pool: an attempt
/// does not keep an `Arc` of the pool, whose drop joins the threads), the pool, the end of the call, the streams and the
/// fetch count of the call.
#[allow(dead_code, reason = "Tasks 5, 7 and 12 read the other fields; the timers read `clock`")]
pub(crate) struct SideContext {
    pub(crate) clock: Option<Arc<dyn Clock>>,
    pub(crate) pool: Weak<Pool>,
    pub(crate) ends: Instant,
    pub(crate) streams: StreamTable,
    pub(crate) fetches: Arc<tokio::sync::Semaphore>,
}

/// The most fetches that one call has in flight (ruling 18).
pub(crate) const FETCHES_PER_CALL: usize = 8;

/// A side request in flight: the request that it answers, and its answer.
type Flying = std::pin::Pin<Box<dyn std::future::Future<Output = Answer> + Send>>;

/// The answer of a side request: (request, text, bytes).
type Answer = (u64, String, Option<Bytes>);

const FIRED: &str = r#"{"fired":true}"#;
const CANCELLED: &str = r#"{"cancelled":true}"#;
const DONE: &str = r#"{"done":true}"#;

/// The side requests of one attempt that are in flight.
#[derive(Default)]
pub(crate) struct Side {
    /// The kinds that run as a future of their own. No kind builds one yet (Task 5 adds `fetch`).
    running: FuturesUnordered<Flying>,
    /// The answers that are ready at once (a refusal, the answer of a `cancel`, a request that a `cancel` ended), in order.
    ready: VecDeque<Answer>,
    /// The timers in flight, by (`at`, request): the timers that are due are answered in that order, so the timers of
    /// one time end in the order of their creation, and a timer of an earlier time ends first.
    timers: BTreeMap<(i64, u64), u64>,
    /// The key in `timers` of each handle `h` of the JS half that a `cancel` can end.
    handles: HashMap<u64, (i64, u64)>,
    /// The clock of the timers (the clock of the call's database).
    clock: Option<Arc<dyn Clock>>,
}

/// The JSON integer `field` of the request text `text`.
fn integer_field(text: &str, field: &str) -> Option<i64> {
    serde_json::from_str::<serde_json::Value>(text).ok()?.get(field)?.as_i64()
}

impl Side {
    /// Starts the side request `request` with the text `text` and the buffer `bytes`. Its answer comes from `next`.
    /// `timer` waits for the clock of the call; `cancel` ends the request with its handle, and is answered at once:
    /// `{ "done": true }`. Each other kind is refused with `unavailable_here` until its task builds it.
    pub(crate) fn start(&mut self, request: u64, text: &str, _bytes: Option<Bytes>, context: &SideContext) {
        match side_kind(text) {
            Some(SideKind::Cancel) => self.cancel(request, text),
            Some(SideKind::Timer) => self.timer(request, text, context),
            Some(kind) => {
                self.answer_now(request, unavailable_here(format!("{} does not work here yet: {}", kind.name(), kind.not_built())));
            }
            None => self.answer_now(request, unavailable_here("the request is not a side request".to_string())),
        }
    }

    /// `{ op: 'cancel', h }`: ends the request in flight whose handle is `h`; its promise gets `{ "cancelled": true }`. A
    /// handle that is not in flight (its request was answered) is not an error: the answer is `{ "done": true }` too.
    fn cancel(&mut self, request: u64, text: &str) {
        let key = integer_field(text, "h").and_then(|h| u64::try_from(h).ok()).and_then(|h| self.handles.remove(&h));
        if let Some(key) = key
            && self.timers.remove(&key).is_some()
        {
            self.ready.push_back((key.1, CANCELLED.to_string(), None));
        }
        self.answer_now(request, DONE.to_string());
    }

    /// `{ op: 'timer', h, at }`: answered `{ "fired": true }` when the clock of the call reaches `at` (milliseconds).
    fn timer(&mut self, request: u64, text: &str, context: &SideContext) {
        let h = integer_field(text, "h").and_then(|h| u64::try_from(h).ok());
        let (Some(h), Some(at)) = (h, integer_field(text, "at")) else {
            self.answer_now(request, unavailable_here("a timer request has an integer h and an integer at".to_string()));
            return;
        };
        let Some(clock) = context.clock.clone() else {
            self.answer_now(request, unavailable_here("timers do not work here: no database is attached to the pool".to_string()));
            return;
        };
        self.clock = Some(clock);
        self.timers.insert((at, request), h);
        self.handles.insert(h, (at, request));
    }

    /// Answers `request` at once with `text`.
    pub(crate) fn answer_now(&mut self, request: u64, text: String) {
        self.ready.push_back((request, text, None));
    }

    /// The next answer: (request, text, bytes). `None` at once when no side request is in flight and no answer is ready.
    ///
    /// Cancel safe: it changes no state before it returns an answer.
    pub(crate) async fn next(&mut self) -> Option<Answer> {
        loop {
            if let Some(answer) = self.ready.pop_front() {
                return Some(answer);
            }
            let Some((&(at, request), &h)) = self.timers.first_key_value() else {
                return self.running.next().await;
            };
            let clock = self.clock.clone()?;
            if clock.now_ms() >= at {
                self.timers.remove(&(at, request));
                self.handles.remove(&h);
                return Some((request, FIRED.to_string(), None));
            }
            // A clock can wake a waiter early (`SystemClock` computes its wait once): the loop reads the time again.
            tokio::select! {
                Some(answer) = self.running.next() => return Some(answer),
                () = clock.sleep_until(at) => {}
            }
        }
    }

    /// Drops each request in flight (at the end of the attempt). A dropped request gets no answer and no event.
    pub(crate) fn clear(&mut self) {
        self.running.clear();
        self.ready.clear();
        self.timers.clear();
        self.handles.clear();
    }
}
