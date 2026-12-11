//! The control socket (spec 26.1, 26.2): a Unix domain socket `<data>/control.sock` with mode 0600, through which the
//! CLI changes users, sessions, keys and org settings while a server runs. One request for each connection: one line of
//! JSON (at most 64 KiB), one line of JSON back, then the close. The authority is access to the data directory; the
//! server also takes only its own uid and root as the peer (fact B13).
//!
//! [`reach`] is the order of spec 26.1 for the CLI: the socket, else the lock of the data directory (no server runs),
//! else `server_unreachable`.
use std::{
    future::Future,
    io::ErrorKind,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{UnixListener, UnixStream},
    sync::Semaphore,
};
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult, ops,
    service::{Actor, Auth},
};

/// The name of the socket file in the data directory.
pub const CONTROL_SOCKET: &str = "control.sock";

/// The name at which the server binds before it sets the mode (fact B13).
const TEMPORARY: &str = "control.sock.tmp";

/// The longest request line, without its line feed (spec 26.2).
pub const MAX_LINE: usize = 64 * 1024;

/// The time that a request has to arrive whole (spec 26.2).
pub const REQUEST_TIME: Duration = Duration::from_secs(10);

/// The connections that are served at a time (spec 26.2); the next one waits.
pub const MAX_CONNECTIONS: usize = 8;

/// The version of the request format.
pub const VERSION: u32 = 1;

/// The ops that [`dispatch`] knows. Later tasks add theirs.
pub const OPS: &[&str] = &[
    "ping",
    "user.create",
    "user.set_password",
    "user.set_role",
    "user.set_superuser",
    "user.disable",
    "user.enable",
    "user.delete",
    "user.end_sessions",
    "session.token",
    "key.rotate",
    "settings.get",
    "settings.set",
    "events.list",
];

/// One request.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlRequest {
    /// The version of the format: 1.
    pub v: u32,
    /// The op, one of [`OPS`].
    pub op: String,
    /// The arguments of the op.
    #[serde(default)]
    pub args: Value,
}

/// The effective uid of this process: the uid of a server, and the actor of the direct path of the CLI.
#[must_use]
pub fn own_uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

/// True when a peer with `peer_uid` may use the socket of a server that runs as `own_uid`: the same uid, or root.
#[must_use]
pub fn peer_allowed(peer_uid: u32, own_uid: u32) -> bool {
    peer_uid == own_uid || peer_uid == 0
}

/// The answer of an error.
fn failure(error: &AuthError) -> Value {
    json!({"ok": false, "error": {"code": error.code, "message": error.message}})
}

fn invalid(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

/// The arguments of an op as `T`; a missing field, a wrong type or an unknown field is `invalid_request`.
fn args<T: serde::de::DeserializeOwned>(op: &str, args: Value) -> AuthResult<T> {
    let args = if args.is_null() { json!({}) } else { args };
    serde_json::from_value(args).map_err(|error| {
        // The text of serde names a field or a type, never a value.
        invalid(format!("the arguments of {op}: {}", error.to_string().split(" at line").next().unwrap_or_default()))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserArgs {
    user: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PasswordArgs {
    user: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleArgs {
    user: String,
    role: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SuperuserArgs {
    user: String,
    on: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenArgs {
    user: String,
    #[serde(default)]
    refresh: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingArgs {
    key: String,
    value: Value,
}

/// Runs one request as `actor` and gives its answer: `{"ok": true, "result": …}` or `{"ok": false, "error": {code,
/// message}}`. The direct path of the CLI calls it too.
pub async fn dispatch(auth: &Auth, actor: &Actor, request: ControlRequest) -> Value {
    #[cfg(feature = "test-support")]
    if let Some(gate) = auth.control_gate() {
        gate.pass().await;
    }
    let op = request.op.clone();
    match run(auth, actor, request).await {
        Ok(result) => {
            tracing::info!(op = %op, "control op done");
            json!({"ok": true, "result": result})
        }
        Err(error) => {
            tracing::info!(op = %op, code = error.code, "control op refused");
            failure(&error)
        }
    }
}

async fn run(auth: &Auth, actor: &Actor, request: ControlRequest) -> AuthResult<Value> {
    if request.v != VERSION {
        return Err(AuthError::new("unsupported_version", 400, format!("this server reads requests of version {VERSION}")));
    }
    let ControlRequest { op, args: given, .. } = request;
    let actor = actor.clone();
    match op.as_str() {
        "ping" => {
            let NoArgs {} = args(&op, given)?;
            Ok(
                json!({"version": env!("CARGO_PKG_VERSION"), "protocol": ferrobase_sync::protocol::PROTOCOL_VERSION, "pid": std::process::id()}),
            )
        }
        "user.create" => {
            let create: ops::UserCreate = args(&op, given)?;
            let created = ops::user_create(auth, &actor, create).await?;
            serde_json::to_value(created).map_err(|error| AuthError::storage(format!("an answer does not serialize: {error}")))
        }
        "user.set_password" => {
            let PasswordArgs { user, password } = args(&op, given)?;
            let password = Zeroizing::new(password);
            let ended = ops::user_set_password(auth, &actor, &user, &password).await?;
            Ok(json!({"sessionsEnded": ended}))
        }
        "user.set_role" => {
            let RoleArgs { user, role } = args(&op, given)?;
            let view = auth.blocking(move |auth| ops::user_set_role(auth, &actor, &user, &role)).await?;
            Ok(json!({"user": view}))
        }
        "user.set_superuser" => {
            let SuperuserArgs { user, on } = args(&op, given)?;
            let view = auth.blocking(move |auth| ops::user_set_superuser(auth, &actor, &user, on)).await?;
            Ok(json!({"user": view}))
        }
        "user.disable" | "user.enable" => {
            let UserArgs { user } = args(&op, given)?;
            let disabled = op == "user.disable";
            let (view, ended) = auth.blocking(move |auth| ops::user_set_disabled(auth, &actor, &user, disabled)).await?;
            Ok(json!({"user": view, "sessionsEnded": ended}))
        }
        "user.delete" => {
            let UserArgs { user } = args(&op, given)?;
            auth.blocking(move |auth| ops::user_delete(auth, &actor, &user)).await?;
            Ok(json!({}))
        }
        "user.end_sessions" => {
            let UserArgs { user } = args(&op, given)?;
            let ended = auth.blocking(move |auth| ops::user_end_sessions(auth, &actor, &user)).await?;
            Ok(json!({"sessionsEnded": ended}))
        }
        "session.token" => {
            let TokenArgs { user, refresh } = args(&op, given)?;
            let answer = auth.blocking(move |auth| ops::session_token(auth, &actor, &user, refresh)).await?;
            let mut result = json!({"accessToken": answer.access_token, "expiresAt": answer.expires_at});
            if let Some(token) = &answer.refresh_token {
                result["refreshToken"] = Value::from(token.as_str());
            }
            Ok(result)
        }
        "key.rotate" => {
            let NoArgs {} = args(&op, given)?;
            let kid = auth.blocking(move |auth| ops::key_rotate(auth, &actor)).await?;
            Ok(json!({"kid": kid}))
        }
        "settings.get" => {
            let NoArgs {} = args(&op, given)?;
            auth.blocking(ops::settings_get).await
        }
        "settings.set" => {
            let SettingArgs { key, value } = args(&op, given)?;
            auth.blocking(move |auth| ops::settings_set(auth, &actor, &key, value)).await
        }
        "events.list" => {
            let filter: ops::EventFilter = args(&op, given)?;
            let events = auth.blocking(move |auth| ops::events_list(auth, filter)).await?;
            Ok(json!({"events": events}))
        }
        _ => Err(AuthError::new("unknown_op", 400, "this server has no such op")),
    }
}

/// Serves the control socket of `data` until `shutdown` ends (spec 26.2). It removes a socket file of an earlier
/// process (the caller holds the lock of the data directory), binds at a temporary name, sets the mode 0600, and
/// renames the file to [`CONTROL_SOCKET`]. A peer that is not the own uid or root gets `forbidden` (a connection can
/// reach the temporary name before the mode is set). One task for each connection, at most [`MAX_CONNECTIONS`] at a
/// time. At the end it removes its socket file.
///
/// # Errors
///
/// `storage` when the socket cannot be made.
pub async fn serve(auth: Arc<Auth>, data: &Path, shutdown: impl Future<Output = ()>) -> AuthResult<()> {
    let listener = bind(data)?;
    let path = data.join(CONTROL_SOCKET);
    let own = own_uid();
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    tokio::pin!(shutdown);
    tracing::info!(path = %path.display(), "control socket listening");
    loop {
        let permit = tokio::select! {
            () = &mut shutdown => break,
            permit = permits.clone().acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => break,
            },
        };
        let stream = tokio::select! {
            () = &mut shutdown => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(error) => {
                    tracing::warn!(%error, "a control connection was not accepted");
                    continue;
                }
            },
        };
        let auth = auth.clone();
        tokio::spawn(async move {
            let _permit = permit;
            connection(&auth, stream, own).await;
        });
    }
    remove(&path)?;
    tracing::info!("control socket closed");
    Ok(())
}

/// Removes the file at `path` when it exists.
fn remove(path: &Path) -> AuthResult<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AuthError::storage(format!("cannot remove {}: {error}", path.display()))),
    }
}

/// The listener of `data`: the socket file of an earlier process goes, a new one is bound at the temporary name, gets
/// the mode 0600, and takes the name [`CONTROL_SOCKET`].
fn bind(data: &Path) -> AuthResult<UnixListener> {
    let (path, temporary): (PathBuf, PathBuf) = (data.join(CONTROL_SOCKET), data.join(TEMPORARY));
    remove(&path)?;
    remove(&temporary)?;
    let failed = |what: &str, error: std::io::Error| AuthError::storage(format!("the control socket {}: {what}: {error}", path.display()));
    let listener = UnixListener::bind(&temporary).map_err(|error| failed("cannot bind", error))?;
    std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600)).map_err(|error| failed("cannot set the mode", error))?;
    std::fs::rename(&temporary, &path).map_err(|error| failed("cannot rename", error))?;
    Ok(listener)
}

/// One connection: the uid of the peer, one line in [`REQUEST_TIME`] of the clock, the answer, the close. The line is
/// never logged.
async fn connection(auth: &Auth, mut stream: UnixStream, own: u32) {
    let answer = match stream.peer_cred() {
        Ok(peer) if peer_allowed(peer.uid(), own) => match read_request(auth, &mut stream).await {
            Ok(request) => dispatch(auth, &Actor::Cli { uid: peer.uid() }, request).await,
            Err(error) => {
                tracing::info!(code = error.code, "control request refused");
                failure(&error)
            }
        },
        Ok(peer) => {
            tracing::warn!(uid = peer.uid(), "a control connection of another uid was refused");
            failure(&AuthError::new("forbidden", 403, "only the user of the server or root can use the control socket"))
        }
        Err(error) => {
            tracing::warn!(%error, "the uid of a control connection cannot be read");
            failure(&AuthError::new("forbidden", 403, "the uid of the peer cannot be read"))
        }
    };
    let mut line = answer.to_string().into_bytes();
    line.push(b'\n');
    let _ = stream.write_all(&line).await;
    let _ = stream.shutdown().await;
}

/// The one line of a request, in [`REQUEST_TIME`] of the clock of `auth`.
async fn read_request(auth: &Auth, stream: &mut UnixStream) -> AuthResult<ControlRequest> {
    let read = read_line(stream);
    let line = tokio::select! {
        line = read => line?,
        () = auth.timer.sleep(REQUEST_TIME) => {
            return Err(AuthError::new("timeout", 408, "the request did not arrive whole in 10 s"));
        }
    };
    let value = crate::json::parse_unique(&line).map_err(|_| invalid("the request is not one line of JSON with each key one time"))?;
    if !value.is_object() {
        return Err(invalid("the request must be a JSON object"));
    }
    serde_json::from_value(value).map_err(|_| invalid("the request has v (a number), op (a text) and args (an object), and no other field"))
}

/// The bytes of one line, without its line feed: at most [`MAX_LINE`] bytes, and nothing after the line feed.
async fn read_line(stream: &mut UnixStream) -> AuthResult<Zeroizing<Vec<u8>>> {
    let mut buffer = Zeroizing::new(Vec::with_capacity(1024));
    let mut chunk = Zeroizing::new([0_u8; 8192]);
    loop {
        let count = stream.read(chunk.as_mut_slice()).await.map_err(|error| invalid(format!("the request cannot be read: {error}")))?;
        if count == 0 {
            return Err(invalid("the request ends with no line feed"));
        }
        buffer.extend_from_slice(&chunk[..count]);
        if let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
            if end > MAX_LINE {
                return Err(AuthError::new("too_large", 413, "the request line is larger than 64 KiB"));
            }
            if buffer.len() > end + 1 {
                return Err(invalid("the request is more than one line"));
            }
            buffer.truncate(end);
            return Ok(buffer);
        }
        if buffer.len() > MAX_LINE {
            return Err(AuthError::new("too_large", 413, "the request line is larger than 64 KiB"));
        }
    }
}

/// How the CLI reaches the data directory (spec 26.1).
#[derive(Debug)]
pub enum Reach {
    /// A server listens on the control socket.
    Socket(std::os::unix::net::UnixStream),
    /// No server runs: the CLI holds the lock of the data directory (the file), and works directly.
    Direct(std::fs::File),
    /// The lock is held and the socket does not answer: the CLI writes nothing.
    Unreachable,
}

/// The order of spec 26.1: connect to `<data>/control.sock`; when there is no socket file or nothing listens, take the
/// lock `<data>/lock`; when the lock is held, try the socket one more time (a server that is starting), else
/// [`Reach::Unreachable`]. It makes the data directory when it does not exist.
///
/// # Errors
///
/// `storage` when the socket or the lock file fails in another way.
pub fn reach(data: &Path) -> AuthResult<Reach> {
    let socket = data.join(CONTROL_SOCKET);
    let connect = || match std::os::unix::net::UnixStream::connect(&socket) {
        Ok(stream) => Ok(Some(stream)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
        Err(error) => Err(AuthError::storage(format!("cannot connect to {}: {error}", socket.display()))),
    };
    if let Some(stream) = connect()? {
        return Ok(Reach::Socket(stream));
    }
    std::fs::create_dir_all(data).map_err(|error| AuthError::storage(format!("cannot make {}: {error}", data.display())))?;
    let path = data.join("lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|error| AuthError::storage(format!("cannot open {}: {error}", path.display())))?;
    match file.try_lock() {
        Ok(()) => Ok(Reach::Direct(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(connect()?.map_or(Reach::Unreachable, Reach::Socket)),
        Err(std::fs::TryLockError::Error(error)) => Err(AuthError::storage(format!("cannot lock {}: {error}", path.display()))),
    }
}

/// Sends one request line on `stream` and reads the answer line (the CLI's side of the socket).
///
/// # Errors
///
/// `server_unreachable` when the socket fails or the answer is not JSON.
pub async fn call(stream: std::os::unix::net::UnixStream, request: &Value) -> AuthResult<Value> {
    let unreachable = |what: &str| AuthError::new("server_unreachable", 503, format!("the control socket {what}"));
    stream.set_nonblocking(true).map_err(|_| unreachable("cannot be used"))?;
    let mut stream = UnixStream::from_std(stream).map_err(|_| unreachable("cannot be used"))?;
    let mut line = Zeroizing::new(request.to_string().into_bytes());
    line.push(b'\n');
    stream.write_all(&line).await.map_err(|_| unreachable("closed before the request was sent"))?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.map_err(|_| unreachable("closed before the answer"))?;
    serde_json::from_slice(&answer).map_err(|_| unreachable("gave no answer"))
}

/// A gate inside [`dispatch`] for the tests of the bound of connections: each request waits at the gate until the test
/// opens it.
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, Default)]
pub struct ControlGate(Arc<GateInner>);

#[cfg(feature = "test-support")]
#[derive(Debug)]
struct GateInner {
    inside: std::sync::Mutex<usize>,
    changed: tokio::sync::Notify,
    open: tokio::sync::Semaphore,
}

#[cfg(feature = "test-support")]
impl Default for GateInner {
    fn default() -> GateInner {
        GateInner { inside: std::sync::Mutex::default(), changed: tokio::sync::Notify::new(), open: tokio::sync::Semaphore::new(0) }
    }
}

#[cfg(feature = "test-support")]
impl ControlGate {
    pub(crate) async fn pass(&self) {
        {
            let mut inside = self.0.inside.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *inside += 1;
        }
        self.0.changed.notify_waiters();
        if let Ok(permit) = self.0.open.acquire().await {
            permit.forget();
        }
    }

    /// How many requests reached the gate so far.
    #[must_use]
    pub fn inside(&self) -> usize {
        *self.0.inside.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Ends when `count` requests have reached the gate.
    pub async fn entered(&self, count: usize) {
        loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.inside() >= count {
                return;
            }
            changed.await;
        }
    }

    /// Lets `count` more requests through.
    pub fn open(&self, count: usize) {
        self.0.open.add_permits(count);
    }
}
