//! The side requests of a call on a shared thread (plan 3b, ruling 11): the requests that are served at the same time
//! as each other request of the call (fetch, the timers, the body streams). The requests of the database primitive keep
//! their order (`shared.rs`); a side request never waits for one of them, and none waits for another.
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ::bytes::Bytes;
use ferrobase_data::{Clock, HookTimer};
use futures_util::StreamExt;
use futures_util::future::{AbortHandle, Aborted, abortable};
use futures_util::stream::FuturesUnordered;

use crate::egress::Egress;
use crate::fetch;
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
    /// A new stream that the JS writes (`body.outgoing`): the body of a `fetch` request. It waits on nothing.
    BodyOutgoing,
    /// The answer of a route.
    Respond,
    /// The end of another side request.
    Cancel,
    /// `files.put`: an upload to the files service (ruling 25).
    FilesPut,
    /// `files.get`: the row and a stream of the bytes of a file.
    FilesGet,
    /// `files.url`: the URL of a file.
    FilesUrl,
    /// `files.delete`: the delete of an unattached file.
    FilesDelete,
    /// `mail.send`: one mail to the mail service (plan 1e-3).
    MailSend,
    /// `mail.limits`: the limits of the settings of the mail service (g14). Answered at once.
    MailLimits,
    /// `push.send`: one push message to the push service (plan 1e-7).
    PushSend,
    /// `push.removeDevices`: a delete of push devices through the push service.
    PushRemove,
    /// `convert.file`: one file to another format, through the convert service (plan 2d-4).
    ConvertFile,
    /// `convert.read`: the model of a file.
    ConvertRead,
    /// `convert.write`: a model as a file.
    ConvertWrite,
    /// `convert.text`: the text of a file.
    ConvertText,
    /// `ctx.users.create` of a seed (plan 4d, ruling 12). Served only in a seed call.
    SeedUserCreate,
    /// `ctx.users.get` of a seed. Served only in a seed call.
    SeedUserGet,
    /// `ctx.users.list` of a seed (ruling 36). Served only in a seed call.
    SeedUserList,
    /// `ctx.users.delete` of a seed (ruling 36). Served only in a seed call.
    SeedUserDelete,
    /// `ctx.assets.read` of a seed (ruling 11). Served only in a seed call.
    SeedAsset,
    /// `ctx.write` of a listener call (plan 3c-2, ruling 16): bytes to the output buffer of the connection of the call.
    /// Served only in a listener call.
    ListenerWrite,
    /// `ctx.authenticate` of a listener call (ruling 14): a bearer for the connection of the call. Served only in a
    /// listener call.
    ListenerAuthenticate,
    /// The frame of a listener call: its bytes, once, before the handler runs. Served only in a listener call.
    ListenerFrame,
    /// `ctx.auth.events` (the read of the auth event log by managers, Task 4): a page of the auth event log for the caller of the
    /// call. Served only in a route call with a caller and in a call of `rpc.define`.
    AuthEvents,
    /// `ctx.auth.users.ensure` (the package-sessions design, R12): the user of an email that the call proved, or a new
    /// one. Served only in a route call, outside a transaction.
    AuthUsersEnsure,
    /// `ctx.auth.sessions.start` (the package-sessions design, R13): a session of the kind `package`. Served only in a
    /// route call, outside a transaction, before the answer, one time for each call.
    AuthSessionsStart,
    /// `auth.admin.remove` and `auth.removeSelf` (plan offboard, rulings C4 and C6): a user delete as the user of the
    /// call. Served only in a route call, a call of `rpc.define` and a listener call.
    AuthDelete,
    /// The `signal` of a statement of `ctx.db.read` aborted (ruling 2 of plan user-sql-read): interrupts the statement of
    /// that read of the call that works now. Served at once, also while a request of the read waits.
    ReadCancel,
    /// A request that the test server of the pool answers with the bytes that it got (`__test.echoBytes`). A side kind
    /// only in a build with the feature `test-support`.
    #[cfg(feature = "test-support")]
    TestEcho,
    /// A request that the test server answers with a new `Incoming` stream (`__test.incoming`). Feature `test-support`.
    #[cfg(feature = "test-support")]
    TestIncoming,
    /// A request that the test server answers with a new `Outgoing` stream (`__test.outgoing`). Feature `test-support`.
    #[cfg(feature = "test-support")]
    TestOutgoing,
    /// A request that `Side` answers with the email proof of the attempt (`__test.proof`). Feature `test-support`.
    #[cfg(feature = "test-support")]
    TestProof,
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
        "body.outgoing" => Some(SideKind::BodyOutgoing),
        "respond" => Some(SideKind::Respond),
        "cancel" => Some(SideKind::Cancel),
        "files.put" => Some(SideKind::FilesPut),
        "files.get" => Some(SideKind::FilesGet),
        "files.url" => Some(SideKind::FilesUrl),
        "files.delete" => Some(SideKind::FilesDelete),
        "mail.send" => Some(SideKind::MailSend),
        "mail.limits" => Some(SideKind::MailLimits),
        "push.send" => Some(SideKind::PushSend),
        "push.removeDevices" => Some(SideKind::PushRemove),
        "convert.file" => Some(SideKind::ConvertFile),
        "convert.read" => Some(SideKind::ConvertRead),
        "convert.write" => Some(SideKind::ConvertWrite),
        "convert.text" => Some(SideKind::ConvertText),
        "seed.users.create" => Some(SideKind::SeedUserCreate),
        "seed.users.get" => Some(SideKind::SeedUserGet),
        "seed.users.list" => Some(SideKind::SeedUserList),
        "seed.users.delete" => Some(SideKind::SeedUserDelete),
        "seed.asset" => Some(SideKind::SeedAsset),
        "listener.write" => Some(SideKind::ListenerWrite),
        "listener.authenticate" => Some(SideKind::ListenerAuthenticate),
        "listener.frame" => Some(SideKind::ListenerFrame),
        "auth.events" => Some(SideKind::AuthEvents),
        "auth.users.ensure" => Some(SideKind::AuthUsersEnsure),
        "auth.sessions.start" => Some(SideKind::AuthSessionsStart),
        "auth.delete" => Some(SideKind::AuthDelete),
        "read.cancel" => Some(SideKind::ReadCancel),
        #[cfg(feature = "test-support")]
        "test.echo" => Some(SideKind::TestEcho),
        #[cfg(feature = "test-support")]
        "test.incoming" => Some(SideKind::TestIncoming),
        #[cfg(feature = "test-support")]
        "test.outgoing" => Some(SideKind::TestOutgoing),
        #[cfg(feature = "test-support")]
        "test.proof" => Some(SideKind::TestProof),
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
            SideKind::BodyOutgoing => "body.outgoing",
            SideKind::Respond => "respond",
            SideKind::Cancel => "cancel",
            SideKind::FilesPut => "files.put",
            SideKind::FilesGet => "files.get",
            SideKind::FilesUrl => "files.url",
            SideKind::FilesDelete => "files.delete",
            SideKind::MailSend => "mail.send",
            SideKind::MailLimits => "mail.limits",
            SideKind::PushSend => "push.send",
            SideKind::PushRemove => "push.removeDevices",
            SideKind::ConvertFile => "convert.file",
            SideKind::ConvertRead => "convert.read",
            SideKind::ConvertWrite => "convert.write",
            SideKind::ConvertText => "convert.text",
            SideKind::SeedUserCreate => "seed.users.create",
            SideKind::SeedUserGet => "seed.users.get",
            SideKind::SeedUserList => "seed.users.list",
            SideKind::SeedUserDelete => "seed.users.delete",
            SideKind::SeedAsset => "seed.asset",
            SideKind::ListenerWrite => "listener.write",
            SideKind::ListenerAuthenticate => "listener.authenticate",
            SideKind::ListenerFrame => "listener.frame",
            SideKind::AuthEvents => "auth.events",
            SideKind::AuthUsersEnsure => "auth.users.ensure",
            SideKind::AuthSessionsStart => "auth.sessions.start",
            SideKind::AuthDelete => "auth.delete",
            SideKind::ReadCancel => "read.cancel",
            #[cfg(feature = "test-support")]
            SideKind::TestEcho => "test.echo",
            #[cfg(feature = "test-support")]
            SideKind::TestIncoming => "test.incoming",
            #[cfg(feature = "test-support")]
            SideKind::TestOutgoing => "test.outgoing",
            #[cfg(feature = "test-support")]
            SideKind::TestProof => "test.proof",
        }
    }

    /// True for a kind that a global of server code makes (`fetch`, the timers, the body streams, the answer of a route,
    /// and the test kinds): the shared natives carry it. The others (`files`, `mail`, `push`) are primitives of a package
    /// and go through its own natives. The seed kinds go through them too: a web global never makes one.
    pub(crate) fn is_global(self) -> bool {
        !matches!(
            self,
            SideKind::FilesPut
                | SideKind::FilesGet
                | SideKind::FilesUrl
                | SideKind::FilesDelete
                | SideKind::MailSend
                | SideKind::MailLimits
                | SideKind::PushSend
                | SideKind::PushRemove
                | SideKind::ConvertFile
                | SideKind::ConvertRead
                | SideKind::ConvertWrite
                | SideKind::ConvertText
                | SideKind::SeedUserCreate
                | SideKind::SeedUserGet
                | SideKind::SeedUserList
                | SideKind::SeedUserDelete
                | SideKind::SeedAsset
                | SideKind::ListenerWrite
                | SideKind::ListenerAuthenticate
                | SideKind::ListenerFrame
                | SideKind::AuthEvents
                | SideKind::AuthUsersEnsure
                | SideKind::AuthSessionsStart
                | SideKind::AuthDelete
                | SideKind::ReadCancel
        )
    }

    /// True for a kind that holds one of the in-flight permits of its call (8): the JS takes it when it makes the request,
    /// so that the cap follows the order of the JS and not the order in which the caller serves the requests. A
    /// conversion takes one too: its input, which can be large, is held in Rust outside the memory limit of the call
    /// while it waits for a place of the convert service. A read of the auth event log takes one, so that one call cannot
    /// park an unbounded number of reads on the blocking pool; so does an ensure.
    pub(crate) fn takes_permit(self) -> bool {
        matches!(
            self,
            SideKind::Fetch
                | SideKind::MailSend
                | SideKind::AuthEvents
                | SideKind::AuthUsersEnsure
                | SideKind::AuthSessionsStart
                | SideKind::AuthDelete
                | SideKind::PushSend
                | SideKind::PushRemove
                | SideKind::FilesPut
                | SideKind::FilesGet
                | SideKind::ConvertFile
                | SideKind::ConvertRead
                | SideKind::ConvertWrite
                | SideKind::ConvertText
        )
    }

    /// True for a kind that waits on the network or on a peer: the writer scope refuses it (ruling 34).
    pub(crate) fn waits_on_a_peer(self) -> bool {
        match self {
            SideKind::Timer
            | SideKind::Fetch
            | SideKind::BodyRead
            | SideKind::BodyWrite
            | SideKind::Respond
            | SideKind::FilesPut
            | SideKind::FilesGet
            | SideKind::FilesUrl
            | SideKind::FilesDelete
            | SideKind::MailSend
            | SideKind::PushSend
            | SideKind::PushRemove
            | SideKind::SeedUserCreate
            | SideKind::SeedUserGet
            | SideKind::SeedUserList
            | SideKind::SeedUserDelete
            | SideKind::SeedAsset
            // A write waits on the peer that reads the bytes, and an authenticate on the check of its token (ruling 34).
            | SideKind::ListenerWrite
            | SideKind::ListenerAuthenticate => true,
            // A conversion can take minutes (ruling 14 of plan 2d-4): a transaction must not hold the writer for it.
            SideKind::ConvertFile | SideKind::ConvertRead | SideKind::ConvertWrite | SideKind::ConvertText => true,
            // The frame is in Rust already; the JS half asks for it before the handler runs, so no transaction is open.
            // A read is refused in a transaction (`unavailable_here`), so no statement of it runs there to cancel.
            SideKind::Cancel | SideKind::BodyOutgoing | SideKind::ListenerFrame | SideKind::ReadCancel => false,
            // The recheck of the caller and the read of the page are both reads on the auth read connection, not on
            // the writer, so a transaction that waits for them holds the writer for no peer.
            SideKind::AuthEvents => false,
            // A read of the limits is a read of the settings in memory; the JS half refuses it in a transaction (C10).
            SideKind::MailLimits => false,
            // An ensure and a start write through the single writer, which an open transaction of the call holds (R11).
            SideKind::AuthUsersEnsure | SideKind::AuthSessionsStart => true,
            // A delete is a write: a transaction that waits for it holds the writer that the delete needs.
            SideKind::AuthDelete => true,
            #[cfg(feature = "test-support")]
            SideKind::TestEcho | SideKind::TestIncoming | SideKind::TestOutgoing | SideKind::TestProof => false,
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

/// The largest chunk of a body that crosses one request or one answer.
pub const CHUNK_BYTES: usize = 64 * 1024;

/// The most chunks that an `Outgoing` holds that the receiver did not take: the back-pressure of `body.write`.
pub(crate) const OUTGOING_CHUNKS: usize = 4;

/// Why an incoming stream ended early: `too_large` (the limit), `cut` (the peer went away), `aborted`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StreamError {
    /// The body is larger than its limit, in bytes.
    TooLarge { limit: u64 },
    /// The peer went away.
    Cut,
    /// The reader or its caller ended the stream.
    #[cfg_attr(not(feature = "test-support"), expect(dead_code, reason = "no producer outside the test server yet"))]
    Aborted,
}

impl StreamError {
    /// The `code` of the error in the answer of `body.read`.
    fn code(&self) -> &'static str {
        match self {
            StreamError::TooLarge { .. } => "too_large",
            StreamError::Cut => "cut",
            StreamError::Aborted => "aborted",
        }
    }
}

/// A stream whose bytes come from Rust (a route's request body, a fetch answer): the JS reads it with `body.read`.
pub(crate) struct Incoming {
    pub(crate) chunks: tokio::sync::mpsc::Receiver<Result<Bytes, StreamError>>,
    /// The most bytes that the stream gives; a chunk that passes it is the error `too_large`.
    pub(crate) limit: u64,
    /// The bytes that the stream gave so far.
    pub(crate) seen: u64,
    /// The task that fills the stream, if there is one (a fetch answer): the end of the stream ends the task, and so
    /// closes the connection and frees its permit.
    pump: Option<(tokio::task::AbortHandle, Arc<Permits>)>,
}

/// The permits of a fetch (one of its call, one of the process) while its answer body is open. They are freed when the
/// body ends (the task that fills the stream calls `release` before it closes the stream), and when the stream is
/// dropped (a cancel, or the end of the call): in both cases before anyone sees the stream end.
pub(crate) struct Permits(Mutex<Vec<tokio::sync::OwnedSemaphorePermit>>);

impl Permits {
    pub(crate) fn new(permits: Vec<tokio::sync::OwnedSemaphorePermit>) -> Arc<Permits> {
        Arc::new(Permits(Mutex::new(permits)))
    }

    pub(crate) fn release(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

impl Incoming {
    /// A stream of `chunks` that gives at most `limit` bytes, filled by the sender of `chunks`.
    pub(crate) fn new(chunks: tokio::sync::mpsc::Receiver<Result<Bytes, StreamError>>, limit: u64) -> Incoming {
        Incoming { chunks, limit, seen: 0, pump: None }
    }

    /// The same stream, with the task that fills it and the permits that the task frees at its end: the task is aborted
    /// and the permits are freed when the stream is dropped.
    pub(crate) fn pumped_by(mut self, pump: tokio::task::AbortHandle, permits: Arc<Permits>) -> Incoming {
        self.pump = Some((pump, permits));
        self
    }
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if let Some((pump, permits)) = &self.pump {
            pump.abort();
            permits.release();
        }
    }
}

/// A stream whose bytes go to Rust (a route's answer body, a fetch request body): the JS writes it with `body.write`.
/// Make it with [`outgoing_channel`]: the consumer reads the other end, an [`OutgoingBody`], which tells a complete
/// body from a cut one.
#[derive(Clone)]
pub(crate) struct Outgoing {
    chunks: tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
    complete: Arc<AtomicBool>,
}

/// The consumer end of an [`Outgoing`]. A body is complete only when the JS wrote its end (`body.write` with `end`):
/// a stream that closes any other way (the writer aborted, the source errored, the call ended or was cut, the JS
/// dropped it) gives one `Err` (kind `ConnectionAborted`) and then `None`, never a clean end.
pub(crate) struct OutgoingBody {
    chunks: tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>,
    complete: Arc<AtomicBool>,
    cut_given: bool,
}

/// A new `Outgoing` that holds at most `OUTGOING_CHUNKS` chunks, and the body that reads it.
pub(crate) fn outgoing_channel() -> (Outgoing, OutgoingBody) {
    let (sender, receiver) = tokio::sync::mpsc::channel(OUTGOING_CHUNKS);
    let complete = Arc::new(AtomicBool::new(false));
    (Outgoing { chunks: sender, complete: complete.clone() }, OutgoingBody { chunks: receiver, complete, cut_given: false })
}

impl OutgoingBody {
    /// The next chunk; `Some(Err)` once when the body was cut; `None` at the end (complete, or after the cut).
    pub(crate) async fn next(&mut self) -> Option<Result<Bytes, std::io::Error>> {
        match self.chunks.recv().await {
            Some(item) => Some(item),
            None if self.complete.load(Ordering::Acquire) || self.cut_given => None,
            None => {
                self.cut_given = true;
                Some(Err(std::io::Error::new(std::io::ErrorKind::ConnectionAborted, "the body was cut: its writer did not end it")))
            }
        }
    }
}

/// An `Incoming` and what a read keeps between two answers: the rest of a chunk that was larger than `CHUNK_BYTES`, and
/// the error that ended the stream (each later read gives it again).
struct Reading {
    stream: Incoming,
    rest: Bytes,
    ended: Option<StreamError>,
}

impl Reading {
    /// The answer of one `body.read`: the next piece of at most `CHUNK_BYTES`, the end, or the error.
    async fn read(&mut self) -> (String, Option<Bytes>) {
        if let Some(error) = &self.ended {
            return (error_answer(error.code()), None);
        }
        if self.rest.is_empty() {
            match self.stream.chunks.recv().await {
                None => return (DONE_STREAM.to_string(), None),
                Some(Err(error)) => return self.end_with(error),
                Some(Ok(chunk)) => {
                    let size = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
                    self.stream.seen = self.stream.seen.saturating_add(size);
                    if self.stream.seen > self.stream.limit {
                        return self.end_with(StreamError::TooLarge { limit: self.stream.limit });
                    }
                    self.rest = chunk;
                }
            }
        }
        let piece = self.rest.split_to(self.rest.len().min(CHUNK_BYTES));
        (r#"{"done":false}"#.to_string(), Some(piece))
    }

    fn end_with(&mut self, error: StreamError) -> (String, Option<Bytes>) {
        let answer = error_answer(error.code());
        self.ended = Some(error);
        (answer, None)
    }
}

const DONE_STREAM: &str = r#"{"done":true}"#;

fn error_answer(code: &str) -> String {
    format!(r#"{{"error":{{"code":"{code}"}}}}"#)
}

/// The most streams that the JS writes that one call keeps open (`body.outgoing`).
pub(crate) const MAX_OUTGOING_STREAMS: usize = 16;

/// The answer text of an error with a message.
pub(crate) fn error_message(code: &str, message: &str) -> String {
    serde_json::json!({ "error": { "code": code, "message": message } }).to_string()
}

/// The streams of the body of a call, by their id (a number that Rust makes, from 1).
#[derive(Default, Clone)]
pub(crate) struct StreamTable {
    inner: Arc<Mutex<Streams>>,
}

#[derive(Default)]
struct Streams {
    last: u64,
    incoming: HashMap<u64, Arc<tokio::sync::Mutex<Reading>>>,
    outgoing: HashMap<u64, Outgoing>,
    /// The consumer ends of the streams of `new_outgoing`, until a `fetch` takes them.
    bodies: HashMap<u64, OutgoingBody>,
}

impl StreamTable {
    fn streams(&self) -> MutexGuard<'_, Streams> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a stream that the JS reads; the id of the stream.
    pub(crate) fn add_incoming(&self, stream: Incoming) -> u64 {
        let mut streams = self.streams();
        streams.last += 1;
        let id = streams.last;
        streams.incoming.insert(id, Arc::new(tokio::sync::Mutex::new(Reading { stream, rest: Bytes::new(), ended: None })));
        id
    }

    /// Adds a stream that the JS writes; the id of the stream.
    pub(crate) fn add_outgoing(&self, stream: Outgoing) -> u64 {
        let mut streams = self.streams();
        streams.last += 1;
        let id = streams.last;
        streams.outgoing.insert(id, stream);
        id
    }

    /// Makes a stream that the JS writes, and keeps its consumer end for [`StreamTable::take_body`]; the id. `None` when
    /// the call already has `MAX_OUTGOING_STREAMS` such streams: their channels are outside the memory of the call.
    pub(crate) fn new_outgoing(&self) -> Option<u64> {
        if self.streams().outgoing.len() >= MAX_OUTGOING_STREAMS {
            return None;
        }
        let (outgoing, body) = outgoing_channel();
        let id = self.add_outgoing(outgoing);
        self.streams().bodies.insert(id, body);
        Some(id)
    }

    /// The consumer end of the stream `id` of `new_outgoing`; `None` when it was taken or never made.
    pub(crate) fn take_body(&self, id: u64) -> Option<OutgoingBody> {
        self.streams().bodies.remove(&id)
    }

    /// Drops the stream `id` that the JS reads: its sender sees the end of the receiver.
    fn drop_incoming(&self, id: u64) {
        self.streams().incoming.remove(&id);
    }

    fn reading(&self, id: u64) -> Option<Arc<tokio::sync::Mutex<Reading>>> {
        self.streams().incoming.get(&id).cloned()
    }

    fn writer(&self, id: u64) -> Option<Outgoing> {
        self.streams().outgoing.get(&id).cloned()
    }

    /// Closes the stream `id` that the JS writes. Its body is complete only if `complete` was set before.
    fn finish_outgoing(&self, id: u64) {
        self.streams().outgoing.remove(&id);
    }
}

/// The in-flight permit that a request took when the JS made it (`Control::hold_permit`): `None` when the call had no
/// permit left, and the request is refused. A request of a kind that takes none (`SideKind::takes_permit`) gets `None`
/// and never reads it.
pub(crate) type Taken = Option<tokio::sync::OwnedSemaphorePermit>;

/// The wall end of the attempt of a call, on the clock of the pool's timer (ruling 27 of lane mail-gaps, G222). The
/// attempt writes it: at its start, and again at the rearm of an `after` run and a job, before the JS runs. A side
/// request reads it from here, never from the text of the request.
#[derive(Clone)]
pub(crate) struct CallEnd {
    timer: Arc<dyn HookTimer>,
    end: Arc<Mutex<Instant>>,
}

impl CallEnd {
    /// The end `end` on the clock of `timer`.
    pub(crate) fn new(timer: Arc<dyn HookTimer>, end: Instant) -> CallEnd {
        CallEnd { timer, end: Arc::new(Mutex::new(end)) }
    }

    /// The call now ends at `end`.
    pub(crate) fn set(&self, end: Instant) {
        *self.end.lock().unwrap_or_else(PoisonError::into_inner) = end;
    }

    /// The time from now to the end; zero when the end has passed.
    pub(crate) fn rest(&self) -> Duration {
        let end = *self.end.lock().unwrap_or_else(PoisonError::into_inner);
        end.saturating_duration_since(self.timer.now())
    }
}

/// What a side request may use: the clock of the database (the clock itself, not the database or the pool: an attempt
/// does not keep an `Arc` of the pool, whose drop joins the threads), the files service, the streams and the fetch count
/// of the call.
pub(crate) struct SideContext {
    pub(crate) clock: Option<Arc<dyn Clock>>,
    pub(crate) streams: StreamTable,
    /// The HTTP client of the pool, and its limits.
    pub(crate) egress: Arc<Egress>,
    /// Where the `respond` of a route call puts the head of its answer.
    pub(crate) head: crate::route_call::HeadSlot,
    /// What the seed requests need: `Some` only in the attempt of a seed call (plan 4d, Task 4).
    pub(crate) seed: Option<crate::seed::SeedAttempt>,
    /// The files service that `files.*` use; `None` when none is attached to the pool.
    pub(crate) files: Option<Arc<ferrobase_data::files::Files>>,
    /// The mail service that `mail.send` uses; `None` when none is attached to the pool.
    pub(crate) mail: Option<Arc<dyn crate::mail::AppMail>>,
    /// The push service that `push.send` uses; `None` when none is attached to the pool.
    pub(crate) push: Option<Arc<dyn crate::push::AppPush>>,
    /// The thumbnail service that `files.get` with `thumb` uses; `None` when none is attached to the pool.
    pub(crate) thumbs: Option<Arc<dyn crate::AppThumbs>>,
    /// The convert service that `convert.*` use; `None` when none is attached to the pool.
    pub(crate) convert: Option<Arc<dyn crate::convert::AppConvert>>,
    /// The wall end of this attempt of the call: a conversion waits for a place at most until a margin before it.
    pub(crate) call_end: CallEnd,
    /// The grant `fetch` of the package of the call (plan 4f, ruling 6).
    pub(crate) fetch: Arc<fetch::FetchGrant>,
    /// The connection of a listener call (plan 3c-2, ruling 16): `Some` only in the attempt of a listener call. The
    /// listener requests take the connection from here, never from the text of a request.
    pub(crate) listener: Option<Arc<crate::listener_call::ListenerCallSide>>,
    /// The caller of a route call, of a call of `rpc.define`, of a function rule of a channel and of a listener call
    /// (`RouteChannels::scope`); `None` for each other call. `auth.events` takes its caller from here, never from the text
    /// of a request.
    pub(crate) route: Option<crate::route_call::RouteScope>,
    /// The record of a call of `rpc.define`, of a function rule of a channel and of a listener call: a caller that a
    /// recheck found gone marks it. `None` for each other call.
    pub(crate) seq: Option<Arc<crate::rpc::CallSeq>>,
    /// The read of the auth event log that `auth.events` uses; `None` when none is attached to the pool.
    pub(crate) auth_events: Option<Arc<dyn crate::auth_events::AppAuthEvents>>,
    /// The sessions service of `ctx.auth` (the package-sessions design); `None` when none is attached to the pool.
    pub(crate) sessions: Option<Arc<dyn crate::package_sessions::AppSessions>>,
    /// The user delete that `auth.delete` uses; `None` when none is attached to the pool.
    pub(crate) auth_delete: Option<Arc<dyn crate::auth_delete::AppAuthDelete>>,
    /// The cancels of the open reads of the call (`read.cancel`, ruling 2 of plan user-sql-read): the reads of this call
    /// only, never a read that a request names by another table.
    pub(crate) reads: crate::user_reads::ReadCancels,
}

/// Serves `{ op: 'read.cancel', h, read, as: { id } }` of the package `package` (ruling 2 of plan user-sql-read): the
/// read is a read of this call that `package` began as that user. A read that is not open, a read of another package or
/// another user, and a read that runs no statement, are not an error: nothing stops. The answer is `{ done: true }`.
/// The user comes from the text of the request, so it is a second guard only: the limits are the package of the asker
/// (`package`, from the natives that sent the request) and the call (`context.reads` holds the reads of this call only).
pub(crate) fn serve_read_cancel(text: &str, package: &ferrobase_data::PackageName, context: &SideContext) -> String {
    let Ok(message) = ferrobase_json::from_str::<serde_json::Value>(text) else {
        return unavailable_here("a read.cancel request is a JSON object".to_string());
    };
    let read = message.get("read").and_then(serde_json::Value::as_u64);
    let user = message.get("as").and_then(|user| user.get("id")).and_then(serde_json::Value::as_str);
    match (read, user.map(ferrobase_data::UserId::from)) {
        (Some(read), Some(user)) => {
            context.reads.cancel(read, package, &user);
            DONE.to_string()
        }
        _ => unavailable_here("a read.cancel request has an integer read and the user of the read".to_string()),
    }
}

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
    /// The kinds that run as a future of their own: the body reads and writes (Task 7 adds `fetch`).
    running: FuturesUnordered<Flying>,
    /// The answers that are ready at once (a refusal, the answer of a `cancel`, a request that a `cancel` ended), in order.
    ready: VecDeque<Answer>,
    /// The timers in flight, by (`at`, request): the timers that are due are answered in that order, so the timers of
    /// one time end in the order of their creation, and a timer of an earlier time ends first.
    timers: BTreeMap<(i64, u64), u64>,
    /// The key in `timers` of each handle `h` of the JS half that a `cancel` can end.
    handles: HashMap<u64, (i64, u64)>,
    /// The body reads in flight, by handle `h`: the request that each one answers, and the way to end it.
    reads: HashMap<u64, (u64, AbortHandle)>,
    /// The handle of each body read in flight, by request: `finished` forgets the read when it answers.
    read_handles: HashMap<u64, u64>,
    /// The requests of the body reads that a `cancel` ended: `cancel` answered them, so the answer of the future that
    /// is left (its end, or a chunk that it had read) is dropped.
    cancelled_reads: HashSet<u64>,
    /// The clock of the timers (the clock of the call's database).
    clock: Option<Arc<dyn Clock>>,
}

/// The JSON value of the request text `text`; `None` when it is not JSON.
fn request_json(text: &str) -> Option<serde_json::Value> {
    ferrobase_json::from_str(text).ok()
}

/// The JSON integer `field` of the request text `text`.
fn integer_field(text: &str, field: &str) -> Option<i64> {
    request_json(text)?.get(field)?.as_i64()
}

/// The non-negative JSON integer `field` of the request text `text`.
fn id_field(text: &str, field: &str) -> Option<u64> {
    integer_field(text, field).and_then(|value| u64::try_from(value).ok())
}

impl Side {
    /// Starts the request `request` with a kind that takes no in-flight permit (see `start_taken`); for the unit tests.
    #[cfg(test)]
    pub(crate) fn start(&mut self, request: u64, text: &str, bytes: Option<Bytes>, context: &SideContext) {
        self.start_taken(request, text, bytes, context, None);
    }

    /// Starts the side request `mail.send` `request` of the package `package`: the package of the natives that sent it,
    /// which the loop of the call knows and the text does not say (ruling C14). It is the origin of the mail.
    pub(crate) fn start_mail(
        &mut self,
        request: u64,
        (text, bytes): (&str, Option<Bytes>),
        package: &ferrobase_data::PackageName,
        context: &SideContext,
        taken: Taken,
    ) {
        match crate::mail::prepare(text, bytes, package, context, taken) {
            Ok(work) => self.running.push(Box::pin(async move { (request, work.await, None) })),
            Err(answer) => self.answer_now(request, answer),
        }
    }

    /// Starts the side request `request` with the text `text` and the buffer `bytes`. Its answer comes from `next`.
    /// `timer` waits for the clock of the call; `cancel` ends the request with its handle, and is answered at once:
    /// `{ "done": true }`; `body.read` and `body.write` serve the body streams of the call. `taken` is the permit that
    /// a request of a kind that takes one (`SideKind::takes_permit`) took when the JS made it; `None` refuses it.
    pub(crate) fn start_taken(&mut self, request: u64, text: &str, bytes: Option<Bytes>, context: &SideContext, taken: Taken) {
        match side_kind(text) {
            Some(SideKind::Cancel) => self.cancel(request, text, context),
            // The loop of the call serves `read.cancel` (`serve_read_cancel`): it knows the package of the request.
            Some(SideKind::ReadCancel) => {
                self.answer_now(request, unavailable_here("read.cancel is served by the loop of its call".to_string()));
            }
            Some(SideKind::Timer) => self.timer(request, text, context),
            Some(SideKind::BodyRead) => self.body_read(request, text, context),
            Some(SideKind::BodyWrite) => self.body_write(request, text, bytes, context),
            Some(SideKind::Fetch) => self.fetch(request, text, bytes, context, taken),
            Some(SideKind::BodyOutgoing) => {
                let answer = match context.streams.new_outgoing() {
                    Some(stream) => format!(r#"{{"stream":{stream}}}"#),
                    None => error_message(
                        "limit_exceeded",
                        &format!("a call keeps at most {MAX_OUTGOING_STREAMS} streams that a fetch body or an answer writes"),
                    ),
                };
                self.answer_now(request, answer);
            }
            Some(SideKind::Respond) => {
                self.answer_now(request, crate::route_call::respond(text, bytes, &context.streams, &context.head));
            }
            Some(kind @ (SideKind::FilesPut | SideKind::FilesGet | SideKind::FilesUrl | SideKind::FilesDelete)) => {
                self.files(request, kind, text, bytes, context, taken);
            }
            // The loop of the call serves `mail.send` (`start_mail`): it knows the package of the request (ruling C14).
            Some(SideKind::MailSend) => {
                self.answer_now(request, unavailable_here("mail.send is served by the loop of its call".to_string()));
            }
            Some(SideKind::MailLimits) => self.answer_now(request, crate::mail::limits_answer(context)),
            Some(SideKind::AuthEvents) => match crate::auth_events::prepare(text, context, taken) {
                Ok(work) => self.running.push(Box::pin(async move { (request, work.await, None) })),
                Err(answer) => self.answer_now(request, answer),
            },
            Some(SideKind::AuthUsersEnsure) => match crate::package_sessions::prepare_ensure(text, context, taken) {
                Ok(work) => self.running.push(Box::pin(async move { (request, work.await, None) })),
                Err(answer) => self.answer_now(request, answer),
            },
            Some(SideKind::AuthSessionsStart) => match crate::package_sessions::prepare_start(text, context, taken) {
                Ok(work) => self.running.push(Box::pin(async move { (request, work.await, None) })),
                Err(answer) => self.answer_now(request, answer),
            },
            Some(SideKind::AuthDelete) => match crate::auth_delete::prepare(text, context, taken) {
                Ok(work) => self.running.push(Box::pin(async move { (request, work.await, None) })),
                Err(answer) => self.answer_now(request, answer),
            },
            Some(SideKind::PushSend) => match crate::push::prepare(text, context, taken) {
                Ok(work) => self.running.push(Box::pin(async move { (request, work.await, None) })),
                Err(answer) => self.answer_now(request, answer),
            },
            Some(SideKind::PushRemove) => match crate::push::prepare_remove(text, context, taken) {
                Ok(work) => self.running.push(Box::pin(async move { (request, work.await, None) })),
                Err(answer) => self.answer_now(request, answer),
            },
            Some(kind @ (SideKind::ConvertFile | SideKind::ConvertRead | SideKind::ConvertWrite | SideKind::ConvertText)) => {
                match crate::convert::prepare(kind, text, bytes, context, taken) {
                    Ok(work) => self.running.push(Box::pin(async move {
                        let (answer, bytes) = work.await;
                        (request, answer, bytes)
                    })),
                    Err(answer) => self.answer_now(request, answer),
                }
            }
            Some(
                kind @ (SideKind::SeedUserCreate
                | SideKind::SeedUserGet
                | SideKind::SeedUserList
                | SideKind::SeedUserDelete
                | SideKind::SeedAsset),
            ) => match crate::seed::prepare(kind, text, context) {
                Ok(work) => self.running.push(Box::pin(async move {
                    let (answer, bytes) = work.await;
                    (request, answer, bytes)
                })),
                Err(answer) => self.answer_now(request, answer),
            },
            Some(kind @ (SideKind::ListenerWrite | SideKind::ListenerAuthenticate | SideKind::ListenerFrame)) => {
                match crate::listener_call::prepare(kind, text, bytes, context) {
                    crate::listener_call::Prepared::Now(answer, bytes) => self.ready.push_back((request, answer, bytes)),
                    crate::listener_call::Prepared::Later(work) => self.running.push(Box::pin(async move { (request, work.await, None) })),
                }
            }
            // The test kinds are served by the test server of the pool, not by `Side`. Listed, so that a new kind
            // without an arm does not compile in either build.
            // The email proof of the attempt, as a test reads it: `{ "proof": null }` or `{ "proof": { package, email } }`.
            #[cfg(feature = "test-support")]
            Some(SideKind::TestProof) => {
                let proof = context.route.as_ref().and_then(|route| route.proof.get());
                let value = proof.map(|proof| serde_json::json!({ "package": proof.package.as_str(), "email": proof.email }));
                self.answer_now(request, serde_json::json!({ "proof": value }).to_string());
            }
            #[cfg(feature = "test-support")]
            Some(kind @ (SideKind::TestEcho | SideKind::TestIncoming | SideKind::TestOutgoing)) => {
                self.answer_now(request, unavailable_here(format!("{} is not served by the side requests", kind.name())));
            }
            None => self.answer_now(request, unavailable_here("the request is not a side request".to_string())),
        }
    }

    /// `{ op: 'cancel', h, stream? }`: ends the request in flight whose handle is `h`; its promise gets
    /// `{ "cancelled": true }`. With `stream`, it also drops that incoming stream of the call, so its sender sees the
    /// end of the receiver. A handle that is not in flight (its request was answered) is not an error: the answer is
    /// `{ "done": true }` too.
    fn cancel(&mut self, request: u64, text: &str, context: &SideContext) {
        if let Some(h) = id_field(text, "h") {
            if let Some(key) = self.handles.remove(&h)
                && self.timers.remove(&key).is_some()
            {
                self.ready.push_back((key.1, CANCELLED.to_string(), None));
            }
            // The read gets its answer before the answer of the `cancel`, as a timer does: a call that goes on after the
            // `cancel` finds no request of the read open.
            if let Some((read, handle)) = self.reads.remove(&h) {
                handle.abort();
                self.read_handles.remove(&read);
                self.cancelled_reads.insert(read);
                self.ready.push_back((read, CANCELLED.to_string(), None));
            }
        }
        if let Some(stream) = id_field(text, "stream") {
            context.streams.drop_incoming(stream);
        }
        self.answer_now(request, DONE.to_string());
    }

    /// `{ op: 'fetch', h, method, url, headers, body, redirect }` (see `fetch.rs`): the answer comes when the headers of
    /// the final response do. A `cancel` of `h` ends it as it ends a body read, and the end of the call drops it.
    fn fetch(&mut self, request: u64, text: &str, bytes: Option<Bytes>, context: &SideContext, taken: Taken) {
        let (Some(h), Some(json)) = (id_field(text, "h"), request_json(text)) else {
            self.answer_now(request, unavailable_here("a fetch request has an integer h".to_string()));
            return;
        };
        // A call has at most `per_call` fetches open (in flight, or with a body that is not at its end). The one past the
        // cap is refused at once: it must not wait for a permit that its own call holds.
        // The grant is checked before the permit: a refused request frees the one that `taken` holds with the request.
        let prepared = fetch::Prepared::new(&json, bytes, &context.streams)
            .and_then(|prepared| prepared.check_grant(&context.fetch).map(|()| prepared));
        let permit = match prepared.and_then(|prepared| fetch::call_permit(taken).map(|permit| (prepared, permit))) {
            Ok(both) => both,
            Err(failure) => {
                self.answer_now(request, failure.answer());
                return;
            }
        };
        let (egress, streams, grant) = (context.egress.clone(), context.streams.clone(), context.fetch.clone());
        let (work, handle) = abortable(async move {
            let (prepared, permit) = permit;
            fetch::run(&egress, grant, prepared, permit, &streams).await
        });
        self.reads.insert(h, (request, handle));
        self.read_handles.insert(request, h);
        self.running.push(Box::pin(async move {
            match work.await {
                Ok(answer) => (request, answer, None),
                Err(Aborted) => (request, CANCELLED.to_string(), None),
            }
        }));
    }

    /// `{ op: 'files.<name>', h, ... }` (see `files.rs`): answered when the files service has done the work. With no files
    /// service attached it is `unavailable_here`.
    fn files(&mut self, request: u64, kind: SideKind, text: &str, bytes: Option<Bytes>, context: &SideContext, taken: Taken) {
        match crate::files::prepare(kind, text, bytes, context, taken) {
            Ok(work) => self.running.push(Box::pin(async move { (request, work.await, None) })),
            Err(answer) => self.answer_now(request, answer),
        }
    }

    /// `{ op: 'timer', h, at }`: answered `{ "fired": true }` when the clock of the call reaches `at` (milliseconds).
    fn timer(&mut self, request: u64, text: &str, context: &SideContext) {
        let (Some(h), Some(at)) = (id_field(text, "h"), integer_field(text, "at")) else {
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

    /// `{ op: 'body.read', h, stream }`: the next piece of an incoming stream. The answer is `{ "done": false }` with the
    /// bytes (at most `CHUNK_BYTES`), `{ "done": true }`, or `{ "error": { "code" } }` with `too_large`, `cut` or
    /// `aborted`; a `cancel` of `h` ends the read with `{ "cancelled": true }`.
    fn body_read(&mut self, request: u64, text: &str, context: &SideContext) {
        let (Some(h), Some(stream)) = (id_field(text, "h"), id_field(text, "stream")) else {
            self.answer_now(request, unavailable_here("a body.read request has an integer h and an integer stream".to_string()));
            return;
        };
        let Some(reading) = context.streams.reading(stream) else {
            self.answer_now(request, error_answer("cut"));
            return;
        };
        let (read, handle) = abortable(async move { reading.lock().await.read().await });
        self.reads.insert(h, (request, handle));
        self.read_handles.insert(request, h);
        self.running.push(Box::pin(async move {
            match read.await {
                Ok((answer, bytes)) => (request, answer, bytes),
                Err(Aborted) => (request, CANCELLED.to_string(), None),
            }
        }));
    }

    /// `{ op: 'body.write', h, stream, end, abort }` with one chunk: `{ "done": true }` when the receiver took the chunk
    /// (the channel holds `OUTGOING_CHUNKS` chunks, so a write waits when the receiver is slow), or
    /// `{ "error": { "code": "cut" } }` when the receiver is gone. `end` completes the body after the chunk. `abort`
    /// closes the stream at once with no chunk and no `end`: its body is cut (see [`OutgoingBody`]), as it is when the
    /// call ends with the stream still open.
    fn body_write(&mut self, request: u64, text: &str, bytes: Option<Bytes>, context: &SideContext) {
        let (Some(stream), Some(spec)) = (id_field(text, "stream"), request_json(text)) else {
            self.answer_now(request, unavailable_here("a body.write request has an integer stream".to_string()));
            return;
        };
        let flag = |name: &str| spec.get(name).and_then(serde_json::Value::as_bool) == Some(true);
        let (end, abort) = (flag("end"), flag("abort"));
        if abort {
            context.streams.finish_outgoing(stream);
            self.answer_now(request, DONE.to_string());
            return;
        }
        let Some(Outgoing { chunks: sender, complete }) = context.streams.writer(stream) else {
            self.answer_now(request, error_answer("cut"));
            return;
        };
        let streams = context.streams.clone();
        self.running.push(Box::pin(async move {
            let taken = match bytes {
                Some(chunk) if !chunk.is_empty() => sender.send(Ok(chunk)).await.is_ok(),
                _ => !sender.is_closed(),
            };
            if end {
                if taken {
                    complete.store(true, Ordering::Release);
                }
                streams.finish_outgoing(stream);
            }
            (request, if taken { DONE.to_string() } else { error_answer("cut") }, None)
        }));
    }

    /// Answers `request` at once with `text`.
    pub(crate) fn answer_now(&mut self, request: u64, text: String) {
        self.ready.push_back((request, text, None));
    }

    /// Forgets what a finished request left, and gives its answer; `None` for the leftover of a read that a `cancel`
    /// already answered.
    fn finished(&mut self, answer: Answer) -> Option<Answer> {
        if self.cancelled_reads.remove(&answer.0) {
            return None;
        }
        if let Some(h) = self.read_handles.remove(&answer.0) {
            self.reads.remove(&h);
        }
        Some(answer)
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
                let answer = self.running.next().await?;
                if let Some(answer) = self.finished(answer) {
                    return Some(answer);
                }
                continue;
            };
            let clock = self.clock.clone()?;
            if clock.now_ms() >= at {
                self.timers.remove(&(at, request));
                self.handles.remove(&h);
                return Some((request, FIRED.to_string(), None));
            }
            // A clock can wake a waiter early (`SystemClock` computes its wait once): the loop reads the time again.
            let answer = tokio::select! {
                Some(answer) = self.running.next() => Some(answer),
                () = clock.sleep_until(at) => None,
            };
            if let Some(answer) = answer.and_then(|answer| self.finished(answer)) {
                return Some(answer);
            }
        }
    }

    /// A wait that is registered with the clock for the earliest timer, when the only requests of the call in flight are
    /// timers (plan 4d, ruling 33): the call waits for time, and for nothing else. The wait keeps the time known to the
    /// clock (`SeedClock::earliest_sleep`) for as long as the caller holds it. `None` when other work is open, or no
    /// timer.
    pub(crate) fn wait_for_time(&self) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>> {
        if !self.running.is_empty() || !self.ready.is_empty() {
            return None;
        }
        let (&(at, _), _) = self.timers.first_key_value()?;
        Some(self.clock.clone()?.sleep_until(at))
    }

    /// True when the only requests in flight are timers.
    pub(crate) fn only_timers_open(&self) -> bool {
        self.running.is_empty() && self.ready.is_empty() && !self.timers.is_empty()
    }

    /// Drops each request in flight (at the end of the attempt). A dropped request gets no answer and no event.
    pub(crate) fn clear(&mut self) {
        self.running.clear();
        self.ready.clear();
        self.timers.clear();
        self.handles.clear();
        self.reads.clear();
        self.read_handles.clear();
        self.cancelled_reads.clear();
    }
}

#[cfg(test)]
mod tests {
    use futures_util::FutureExt;

    use super::*;

    fn context() -> SideContext {
        SideContext {
            clock: None,
            streams: StreamTable::default(),
            egress: Arc::new(Egress::new(&crate::EgressSettings::default()).unwrap()),
            head: crate::route_call::HeadSlot::default(),
            seed: None,
            files: None,
            thumbs: None,
            mail: None,
            push: None,
            convert: None,
            call_end: CallEnd::new(Arc::new(ferrobase_data::SystemTimer), crate::call::never_after(Instant::now())),
            fetch: Arc::new(fetch::FetchGrant { package: None, grants: ferrobase_data::Grants::app_code() }),
            listener: None,
            route: None,
            seq: None,
            auth_events: None,
            sessions: None,
            auth_delete: None,
            reads: crate::user_reads::ReadCancels::default(),
        }
    }

    fn write(stream: u64) -> String {
        format!(r#"{{"op":"body.write","h":1,"stream":{stream},"end":false}}"#)
    }

    /// The fifth write to an `Outgoing` that nobody reads waits (the channel holds 4 chunks) and is answered when the
    /// receiver takes one. This polls the answers with no wait, so no time takes part.
    #[tokio::test]
    async fn the_fifth_write_waits_until_the_receiver_takes_a_chunk() {
        let context = context();
        let (outgoing, mut receiver) = outgoing_channel();
        let stream = context.streams.add_outgoing(outgoing);
        let mut side = Side::default();
        for request in 1..=5 {
            side.start(request, &write(stream), Some(Bytes::from_static(b"x")), &context);
        }
        let mut answered = Vec::new();
        while let Some(Some(answer)) = side.next().now_or_never() {
            answered.push(answer.0);
        }
        assert_eq!(answered, [1, 2, 3, 4]);
        assert!(receiver.next().await.is_some());
        assert_eq!(side.next().await.map(|answer| answer.0), Some(5));
    }

    /// A write to a stream that its receiver dropped is answered `cut`, and a write with `end` closes the stream.
    #[tokio::test]
    async fn a_write_to_a_gone_receiver_is_cut_and_an_end_closes_the_stream() {
        let context = context();
        let (outgoing, receiver) = outgoing_channel();
        let stream = context.streams.add_outgoing(outgoing);
        drop(receiver);
        let mut side = Side::default();
        side.start(1, &write(stream), Some(Bytes::from_static(b"x")), &context);
        side.start(2, &format!(r#"{{"op":"body.write","h":2,"stream":{stream},"end":true}}"#), None, &context);
        side.start(3, &write(stream), Some(Bytes::from_static(b"x")), &context);
        let mut answers = Vec::new();
        while let Some(Some((request, text, _))) = side.next().now_or_never() {
            answers.push((request, text));
        }
        let cut = error_answer("cut");
        assert_eq!(answers, [(1, cut.clone()), (2, cut.clone()), (3, cut)]);
    }

    /// A read gives at most `CHUNK_BYTES` of a chunk, then the rest, then the end; a limit ends the stream with
    /// `too_large` for the read that passes it and for each read after.
    #[tokio::test]
    async fn a_read_gives_pieces_and_stops_at_the_limit() {
        let context = context();
        let (sender, chunks) = tokio::sync::mpsc::channel(4);
        let stream = context.streams.add_incoming(Incoming::new(chunks, 150_000));
        assert!(sender.send(Ok(Bytes::from(vec![7_u8; 100_000]))).await.is_ok());
        assert!(sender.send(Ok(Bytes::from(vec![8_u8; 100_000]))).await.is_ok());
        let mut side = Side::default();
        let mut sizes = Vec::new();
        for request in 1..=4 {
            side.start(request, &format!(r#"{{"op":"body.read","h":{request},"stream":{stream}}}"#), None, &context);
            let (_, text, bytes) = side.next().await.unwrap_or_default();
            sizes.push((text, bytes.map(|bytes| bytes.len())));
        }
        let done = r#"{"done":false}"#.to_string();
        let too_large = error_answer("too_large");
        assert_eq!(
            sizes,
            [(done.clone(), Some(CHUNK_BYTES)), (done, Some(100_000 - CHUNK_BYTES)), (too_large.clone(), None), (too_large, None)]
        );
    }

    /// A call keeps at most `MAX_OUTGOING_STREAMS` streams that it writes; the next `body.outgoing` is `limit_exceeded`.
    #[tokio::test]
    async fn a_call_keeps_a_bounded_number_of_outgoing_streams() {
        let context = context();
        let mut side = Side::default();
        for request in 1..=u64::try_from(MAX_OUTGOING_STREAMS + 1).unwrap() {
            side.start(request, r#"{"op":"body.outgoing","h":1}"#, None, &context);
        }
        let mut answers = Vec::new();
        while let Some(Some((_, text, _))) = side.next().now_or_never() {
            answers.push(text);
        }
        assert_eq!(answers.len(), MAX_OUTGOING_STREAMS + 1);
        assert!(answers[..MAX_OUTGOING_STREAMS].iter().all(|text| text.starts_with(r#"{"stream":"#)), "{answers:?}");
        assert!(answers[MAX_OUTGOING_STREAMS].contains("limit_exceeded"), "{answers:?}");
    }
}
