//! The control socket (spec 26.1, 26.2): a Unix domain socket `<data>/control.sock` with mode 0600, through which the
//! CLI changes users, sessions, keys and org settings while a server runs. One request for each connection: one line of
//! JSON (at most [`MAX_LINE`] bytes), one line of JSON back, then the close. The authority is access to the data directory; the
//! server also takes only its own uid and root as the peer (fact B13).
//!
//! [`reach`] is the order of spec 26.1 for the CLI: the socket, else the lock of the data directory (no server runs),
//! else `server_unreachable`.
use std::{
    fmt,
    future::Future,
    io::ErrorKind,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{UnixListener, UnixStream},
    sync::{Notify, Semaphore},
};
use zeroize::Zeroizing;

use crate::{
    AuthError, AuthResult,
    api_tokens::CliNewToken,
    config_secrets::MAX_SECRET_BYTES,
    ops,
    service::{Actor, Auth},
};

/// The name of the socket file in the data directory.
pub const CONTROL_SOCKET: &str = "control.sock";

/// The directory (mode 0700) in which the server binds before it sets the mode of the socket (fact B13; review 11,
/// item 5).
const BIND_DIR: &str = "control.sock.d";

/// The pointer file in the data directory: it holds the path of a socket that the server bound outside the data
/// directory, because the path in it is too long for the platform (the ruling after Task 18). The CLI reads it.
pub const CONTROL_POINTER: &str = "control.sock.path";

/// The longest socket path that the platform takes, in bytes: the size of `sun_path` less its NUL (104 on macOS and
/// the BSDs, 108 on Linux).
pub const MAX_SOCKET_PATH: usize = if cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)) {
    103
} else {
    107
};

/// The base of the last short directory of a long data path: `/tmp`, whose sticky bit keeps another user from removing
/// or renaming the directory of this user. Another user can make `/tmp/ferrobase-<uid>` first, so it is the last choice
/// (review 19, item 3).
pub const SHORT_BASE: &str = "/tmp";

/// The file in the data directory that holds the cause when the server runs with no control socket: each short
/// directory was refused (review 19, item 3). The CLI shows it.
pub const CONTROL_REFUSED: &str = "control.sock.refused";

/// The longest pointer file and cause file that the CLI reads.
const MAX_POINTER: u64 = 4096;

/// The short private directories for the socket of a long data path, in the order of choice (review 19, item 3): a
/// private directory of the user first (`$XDG_RUNTIME_DIR/ferrobase` on Linux, `~/Library/Caches/ferrobase/s` on
/// macOS), then `/tmp/ferrobase-<uid>`. A directory whose socket path is too long is skipped when the socket is bound.
#[must_use]
pub fn short_dirs() -> Vec<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    short_dirs_in(var("HOME").as_deref(), var("XDG_RUNTIME_DIR").as_deref())
}

/// [`short_dirs`] for the home directory `home` and the runtime directory `runtime` in place of `$HOME` and
/// `$XDG_RUNTIME_DIR`: the test helpers give a home of the test (the ruling after Task 20). A path that is not absolute
/// is skipped.
#[must_use]
pub fn short_dirs_in(home: Option<&Path>, runtime: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(target_os = "macos") {
        if let Some(home) = home.filter(|path| path.is_absolute()) {
            dirs.push(home.join("Library/Caches/ferrobase/s"));
        }
    } else if let Some(runtime) = runtime.filter(|path| path.is_absolute()) {
        dirs.push(runtime.join("ferrobase"));
    }
    dirs.push(Path::new(SHORT_BASE).join(format!("ferrobase-{}", own_uid())));
    dirs
}

/// The socket of the data directory with the canonical path `canonical`, in the short directory `dir`: the name is
/// the first 16 bytes of the SHA-256 of the path, in hex. One data directory has one server at a time (its lock), so
/// the name is used by one server only.
#[must_use]
pub fn short_socket_path(dir: &Path, canonical: &Path) -> PathBuf {
    use sha2::Digest as _;
    use std::{fmt::Write as _, os::unix::ffi::OsStrExt as _};
    let digest = sha2::Sha256::digest(canonical.as_os_str().as_bytes());
    let mut name = String::with_capacity(37);
    for byte in &digest[..16] {
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(".sock");
    dir.join(name)
}

/// The short private directory `<base>/ferrobase-<uid>` for the socket of a long data path. It is made with mode 0700
/// when it does not exist. A symbolic link, a directory of another owner, and a directory with a group or other bit
/// are refused: another user could then reach or replace the socket.
///
/// # Errors
///
/// `storage` when the directory cannot be made, or is refused.
pub fn short_dir(base: &Path, uid: u32) -> AuthResult<PathBuf> {
    private_dir(&base.join(format!("ferrobase-{uid}")), uid)
}

/// The private directory `dir` of the user `uid`: made with its missing parents with mode 0700, then checked as
/// [`short_dir`] checks it.
///
/// # Errors
///
/// `storage` when the directory cannot be made, or is refused.
pub fn private_dir(dir: &Path, uid: u32) -> AuthResult<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    let dir = dir.to_path_buf();
    match std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(AuthError::storage(format!("cannot make {}: {error}", dir.display()))),
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(|error| AuthError::storage(format!("cannot read {}: {error}", dir.display())))?;
    let refused = |why: &str| AuthError::storage(format!("{} {why}: the control socket cannot be bound there", dir.display()));
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(refused("is not a directory (a symbolic link is refused)"));
    }
    if meta.uid() != uid {
        return Err(refused(&format!("belongs to the user {}, not to {uid}", meta.uid())));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(refused("has a group or other bit; give it mode 0700"));
    }
    Ok(dir)
}

/// True when the platform can bind and connect `path`.
fn fits(path: &Path) -> bool {
    path.as_os_str().len() <= MAX_SOCKET_PATH
}

/// The canonical path of `data`, or `None` when it does not exist.
fn canonical_of(data: &Path) -> AuthResult<Option<PathBuf>> {
    match data.canonicalize() {
        Ok(canonical) => Ok(Some(canonical)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(AuthError::storage(format!("cannot read {}: {error}", data.display()))),
    }
}

/// True when the socket of the data directory with the canonical path `canonical` is in the data directory: its bind
/// path fits the platform. The server and the CLI both decide from the canonical path, so they agree whatever path
/// each was given (review 19, item 2).
fn in_data_dir(canonical: &Path) -> bool {
    fits(&canonical.join(BIND_DIR).join("socket"))
}

/// The socket path of the data directory `data` for the CLI, with the short directories of [`short_dirs`]: see
/// [`socket_path_with`].
///
/// # Errors
///
/// As [`socket_path_with`].
pub fn socket_path(data: &Path) -> AuthResult<Option<PathBuf>> {
    socket_path_with(data, &short_dirs())
}

/// The socket path of the data directory `data` for the CLI. When the canonical path of `data` fits, it is
/// `<data>/control.sock`. Else it is the path that the pointer file names, but only when that path is the socket name
/// of this data directory in one of `dirs` (review 19, item 1: a copied data directory keeps the pointer of another
/// one, which is then ignored). `None` when there is no socket to try. A pointer file that is a link, or that names a
/// socket in a directory that is not private (owned by this user or root, no group or other bit), is refused: the
/// request can hold a password.
///
/// # Errors
///
/// `storage` when the data path or the pointer file cannot be read, or the pointer is refused.
pub fn socket_path_with(data: &Path, dirs: &[PathBuf]) -> AuthResult<Option<PathBuf>> {
    use std::{
        io::Read as _,
        os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    };
    let Some(canonical) = canonical_of(data)? else { return Ok(None) };
    if in_data_dir(&canonical) {
        return Ok(Some(canonical.join(CONTROL_SOCKET)));
    }
    let pointer = canonical.join(CONTROL_POINTER);
    let failed = |why: String| AuthError::storage(format!("the pointer file {}: {why}", pointer.display()));
    let file = match std::fs::OpenOptions::new().read(true).custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits()).open(&pointer) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(format!("cannot be read: {error} (a symbolic link is refused)"))),
    };
    let mut text = String::new();
    file.take(MAX_POINTER).read_to_string(&mut text).map_err(|error| failed(format!("cannot be read: {error}")))?;
    let path = PathBuf::from(text.trim_end_matches('\n'));
    if !dirs.iter().any(|dir| short_socket_path(dir, &canonical) == path) {
        tracing::warn!(pointer = %pointer.display(), "the pointer file names no socket of this data directory (a copy of another one?): it is ignored");
        return Ok(None);
    }
    let dir = match path.parent() {
        Some(dir) if path.is_absolute() && fits(&path) => dir,
        _ => return Err(failed("does not name a short absolute path".into())),
    };
    let meta = std::fs::symlink_metadata(dir).map_err(|error| failed(format!("its directory cannot be read: {error}")))?;
    let own = own_uid();
    if meta.file_type().is_symlink() || !meta.is_dir() || !peer_allowed(meta.uid(), own) || meta.mode() & 0o077 != 0 {
        return Err(failed(format!("its directory {} is not private to this user", dir.display())));
    }
    Ok(Some(path))
}

/// Where the server binds the socket of the data directory with the canonical path `canonical`.
enum Place {
    /// In the data directory: bound in [`BIND_DIR`], then renamed to [`CONTROL_SOCKET`].
    Data,
    /// In a short private directory, with the pointer file in the data directory.
    Short(PathBuf),
    /// Nowhere: each short directory was refused. The text is the cause.
    Nowhere(String),
}

impl Place {
    /// The place of the data directory `canonical`: the data directory when its bind path fits the platform, else the
    /// first of `dirs` that is private and whose socket path fits.
    fn of(canonical: &Path, dirs: &[PathBuf]) -> Place {
        if in_data_dir(canonical) {
            return Place::Data;
        }
        let mut refused = Vec::new();
        for dir in dirs {
            let path = short_socket_path(dir, canonical);
            if !fits(&path) {
                refused.push(format!("the socket path {} is too long", path.display()));
                continue;
            }
            match private_dir(dir, own_uid()) {
                Ok(_) => return Place::Short(path),
                Err(error) => refused.push(error.message),
            }
        }
        Place::Nowhere(format!(
            "the data directory path is too long for a socket, and no short private directory can be used: {}",
            refused.join("; ")
        ))
    }
}

/// The cause that the server wrote in [`CONTROL_REFUSED`] of `data`, if any. A link is not read.
fn read_cause(data: &Path) -> Option<String> {
    use std::{io::Read as _, os::unix::fs::OpenOptionsExt as _};
    let file =
        std::fs::OpenOptions::new().read(true).custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits()).open(data.join(CONTROL_REFUSED)).ok()?;
    let mut text = String::new();
    file.take(MAX_POINTER).read_to_string(&mut text).ok()?;
    Some(text)
}

/// Writes `text` to the file `name` of `data`: a new file with mode 0600, then a rename over the name.
fn write_small_file(data: &Path, name: &str, text: &[u8]) -> AuthResult<()> {
    use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
    let (path, temporary) = (data.join(name), data.join(format!("{name}.new")));
    let failed = |error: std::io::Error| AuthError::storage(format!("cannot write {}: {error}", path.display()));
    remove_any(&temporary)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(&temporary)
        .map_err(failed)?;
    file.write_all(text).map_err(failed)?;
    file.sync_all().map_err(failed)?;
    std::fs::rename(&temporary, &path).map_err(failed)
}

/// Writes the pointer file of `data` that names `socket`: a new file with mode 0600, then a rename over the name.
fn write_pointer(data: &Path, socket: &Path) -> AuthResult<()> {
    use std::os::unix::ffi::OsStrExt as _;
    write_small_file(data, CONTROL_POINTER, socket.as_os_str().as_bytes())
}

/// The longest request line, without its line feed (spec 26.2): room for a secret value of the largest size with each
/// byte escaped to the most bytes (a control character is 6 bytes in JSON), and for the rest of the request.
pub const MAX_LINE: usize = MAX_SECRET_BYTES * 6 + 4096;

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
    "user.set_demo",
    "user.disable",
    "user.enable",
    "user.delete",
    "user.end_sessions",
    "user.reset_mfa",
    "user.password_reset_link",
    "session.token",
    "key.rotate",
    "key.rotate_master",
    "provider.set",
    "provider.remove",
    "provider.list",
    "settings.get",
    "settings.set",
    "events.list",
    "secret.set",
    "secret.remove",
    "secret.list",
    "app_password.list",
    "app_password.revoke",
    "api_token.create",
    "api_token.list",
    "api_token.revoke",
];

/// The most bytes of the answer of an op of [`ExtraOps`] (as JSON text): a longer answer is an error, so a part of the
/// server cannot make the socket write without a bound.
pub const EXTRA_ANSWER_MAX: usize = 1 << 20;

/// The future of an op of [`ExtraOps`].
pub type ExtraFuture<'a> = std::pin::Pin<Box<dyn Future<Output = AuthResult<Value>> + Send + 'a>>;

/// Ops of another part of the server (1e-6 ruling 21). The set of names is fixed when the hook is set. A request of
/// such an op passes the same checks as each other op (the peer uid, the version, the size of the line) and has the actor
/// of the socket. An op name of `names` must not be in [`OPS`] (the hook is refused then). The answer must hold no secret
/// and is at most [`EXTRA_ANSWER_MAX`] bytes.
pub trait ExtraOps: Send + Sync {
    /// The op names of this hook.
    fn names(&self) -> &'static [&'static str];
    /// Runs the op `op` (one of `names`) with its arguments.
    fn run<'a>(&'a self, actor: &'a Actor, op: &'a str, args: Value) -> ExtraFuture<'a>;
}

/// Runs an op of the hook of `auth`, when it names `op`.
async fn run_extra(auth: &Auth, actor: &Actor, op: &str, args: Value) -> AuthResult<Value> {
    let Some(extra) = auth.extra_ops().filter(|extra| extra.names().contains(&op)) else {
        return Err(AuthError::new("unknown_op", 400, "this server has no such op"));
    };
    let answer = extra.run(actor, op, args).await?;
    if answer.to_string().len() > EXTRA_ANSWER_MAX {
        return Err(AuthError::new("too_large", 500, "the answer of the op is too large"));
    }
    Ok(answer)
}

/// How long the accept loop waits, after an accept error with no free descriptor and no reserve, before it tries the
/// accept again (review 12, item 3), when no control connection closes first.
pub const ACCEPT_RETRY: std::time::Duration = std::time::Duration::from_secs(1);

/// One request.
#[derive(Clone, Deserialize)]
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

/// The arguments can hold a password or a secret value: `Debug` names the version and the op only.
impl fmt::Debug for ControlRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControlRequest").field("v", &self.v).field("op", &self.op).finish_non_exhaustive()
    }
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
    let mut body = json!({"code": error.code, "message": error.message});
    if let Some(detail) = &error.detail {
        body["detail"] = (**detail).clone();
    }
    json!({"ok": false, "error": body})
}

fn invalid(message: impl Into<String>) -> AuthError {
    AuthError::new("invalid_request", 400, message)
}

/// The arguments of an op as `T`; a missing field, a wrong type or an unknown field is `invalid_request`.
fn args<T: serde::de::DeserializeOwned>(op: &str, args: Value) -> AuthResult<T> {
    let args = if args.is_null() { json!({}) } else { args };
    ferrobase_json::from_value(args).map_err(|error| {
        // The text of serde names a field or a type, never a value.
        invalid(format!("the arguments of {op}: {}", error.to_string().split(" at line").next().unwrap_or_default()))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserArgs {
    user: String,
}

/// The arguments of `user.delete` (plan offboard, D4 and rulings C1, C5): the new owner and the user are each an id or
/// an email.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserDeleteArgs {
    user: String,
    #[serde(default)]
    transfer_to: Option<String>,
    #[serde(default)]
    options: Option<Value>,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppPasswordRevokeArgs {
    user: String,
    #[serde(default)]
    id: Option<String>,
}

/// The arguments of `api_token.create`: the life is required (remote-cli ruling 18).
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ApiTokenCreateArgs {
    user: String,
    #[serde(default)]
    name: Option<String>,
    scopes: Vec<String>,
    expires_in_days: u32,
}

/// The name of a token of `api_token.create` with no name (remote-cli ruling 18).
const CLI_TOKEN_NAME: &str = "ferrobase auth api-token create";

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

/// The args of `user.set_demo`: `package` is the package name of the demo marker; `null` clears it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DemoArgs {
    user: String,
    package: Option<String>,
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

/// No `Debug`: `value` is a secret.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretSetArgs {
    key: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretRemoveArgs {
    key: String,
    /// The host of one item of a list key; no host removes the whole key.
    #[serde(default)]
    host: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderRemoveArgs {
    id: String,
    /// Removes a provider that is the only sign-in method of a user (the ruling after Task 32).
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct MasterArgs {
    #[serde(default)]
    to_env: bool,
    /// With `toEnv`, the new key (base64url of 32 bytes), which the CLI made and wrote to its `--key-out` file first
    /// (review 12, item 1).
    #[serde(default)]
    key: Option<String>,
}

/// The new key of `key.rotate_master`: with `toEnv` it is required and is base64url of 32 bytes; without, there is none.
fn master_key_of(to_env: bool, key: Option<Zeroizing<String>>) -> AuthResult<Option<Zeroizing<[u8; 32]>>> {
    match (to_env, key) {
        (false, None) => Ok(None),
        (false, Some(_)) => Err(invalid("key.rotate_master takes a key only with toEnv")),
        (true, None) => Err(invalid("key.rotate_master with toEnv needs the new key: the CLI makes it and writes it to --key-out first")),
        (true, Some(text)) => {
            let bytes = Zeroizing::new(
                data_encoding::BASE64URL_NOPAD.decode(text.as_bytes()).map_err(|_| invalid("the key is not base64url with no padding"))?,
            );
            let key: [u8; 32] = bytes.as_slice().try_into().map_err(|_| invalid("the key must be 32 bytes"))?;
            Ok(Some(Zeroizing::new(key)))
        }
    }
}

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
        "user.set_demo" => {
            let DemoArgs { user, package } = args(&op, given)?;
            let view = auth.blocking(move |auth| ops::user_set_demo(auth, &actor, &user, package.as_deref())).await?;
            Ok(json!({"user": view}))
        }
        "user.disable" | "user.enable" => {
            let UserArgs { user } = args(&op, given)?;
            let disabled = op == "user.disable";
            let (view, ended) = auth.blocking(move |auth| ops::user_set_disabled(auth, &actor, &user, disabled)).await?;
            Ok(json!({"user": view, "sessionsEnded": ended}))
        }
        "user.delete" => {
            let UserDeleteArgs { user, transfer_to, options, dry_run } = args(&op, given)?;
            let request = ops::DeleteRequest { transfer_to, options: ops::DeleteRequest::options_of(options)?, dry_run };
            let answer = auth.blocking(move |auth| ops::user_delete_to(auth, &actor, &user, &request)).await?;
            Ok(serde_json::to_value(answer).map_err(|error| AuthError::storage(error.to_string()))?)
        }
        "user.end_sessions" => {
            let UserArgs { user } = args(&op, given)?;
            let ended = auth.blocking(move |auth| ops::user_end_sessions(auth, &actor, &user)).await?;
            Ok(json!({"sessionsEnded": ended}))
        }
        "user.reset_mfa" => {
            let UserArgs { user } = args(&op, given)?;
            let ended = auth.blocking(move |auth| ops::user_reset_mfa(auth, &actor, &user)).await?;
            Ok(json!({"sessionsEnded": ended}))
        }
        "user.password_reset_link" => {
            let UserArgs { user } = args(&op, given)?;
            let link = auth.blocking(move |auth| ops::user_password_reset_link(auth, &actor, &user)).await?;
            serde_json::to_value(link).map_err(|error| AuthError::storage(format!("an answer does not serialize: {error}")))
        }
        "app_password.list" => {
            let UserArgs { user } = args(&op, given)?;
            let rows = auth.blocking(move |auth| ops::app_password_list(auth, &actor, &user)).await?;
            Ok(json!({"appPasswords": rows}))
        }
        "app_password.revoke" => {
            let AppPasswordRevokeArgs { user, id } = args(&op, given)?;
            let revoked = auth.blocking(move |auth| ops::app_password_revoke(auth, &actor, &user, id.as_deref())).await?;
            Ok(json!({"revoked": revoked}))
        }
        "api_token.create" => {
            let ApiTokenCreateArgs { user, name, scopes, expires_in_days } = args(&op, given)?;
            let new = CliNewToken { name: name.unwrap_or_else(|| CLI_TOKEN_NAME.to_string()), scopes, expires_in_days };
            let created = auth.blocking(move |auth| ops::api_token_create(auth, &actor, &user, new)).await?;
            serde_json::to_value(created).map_err(|error| AuthError::storage(format!("an answer does not serialize: {error}")))
        }
        "api_token.list" => {
            let UserArgs { user } = args(&op, given)?;
            let tokens = auth.blocking(move |auth| ops::api_token_list(auth, &actor, &user)).await?;
            Ok(json!({"tokens": tokens}))
        }
        "api_token.revoke" => {
            let AppPasswordRevokeArgs { user, id } = args(&op, given)?;
            let revoked = auth.blocking(move |auth| ops::api_token_revoke(auth, &actor, &user, id.as_deref())).await?;
            Ok(json!({"revoked": revoked}))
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
        "key.rotate_master" => {
            let MasterArgs { to_env, key } = args(&op, given)?;
            let key = master_key_of(to_env, key.map(Zeroizing::new))?;
            let rotated = auth.blocking(move |auth| ops::key_rotate_master(auth, &actor, key)).await?;
            Ok(json!({"rewrapped": rotated.rewrapped}))
        }
        "provider.set" => {
            let provider: crate::oidc::providers::ProviderArgs = args(&op, given)?;
            let provider = auth.provider_set(&actor, provider).await?;
            serde_json::to_value(provider).map_err(|error| AuthError::storage(format!("an answer does not serialize: {error}")))
        }
        "provider.remove" => {
            let ProviderRemoveArgs { id, force } = args(&op, given)?;
            auth.blocking(move |auth| auth.provider_remove(&actor, &id, force)).await?;
            Ok(json!({}))
        }
        "provider.list" => {
            let NoArgs {} = args(&op, given)?;
            let providers = auth.blocking(Auth::providers).await?;
            crate::oidc::providers::providers_json(&providers)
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
        "secret.set" => {
            let SecretSetArgs { key, value } = args(&op, given)?;
            let value = Zeroizing::new(value);
            let view = auth.blocking(move |auth| auth.secrets().set(auth, &actor, &key, value)).await?;
            serde_json::to_value(view).map_err(|error| AuthError::storage(format!("an answer does not serialize: {error}")))
        }
        "secret.remove" => {
            let SecretRemoveArgs { key, host } = args(&op, given)?;
            let removed = auth
                .blocking(move |auth| match host {
                    Some(host) => auth.secrets().remove_item(auth, &actor, &key, &host),
                    None => auth.secrets().remove(auth, &actor, &key),
                })
                .await?;
            Ok(json!({"removed": removed}))
        }
        "secret.list" => {
            let NoArgs {} = args(&op, given)?;
            let secrets = auth.blocking(|auth| auth.secrets().list(auth)).await?;
            Ok(json!({"secrets": secrets}))
        }
        _ => run_extra(auth, &actor, &op, given).await,
    }
}

/// A level signal of the accept loop (review 11, item 7): true while the loop waits for a permit and none is free. A
/// connection whose answer cannot be written (its client does not read) then gives its permit back.
#[derive(Default)]
struct Demand {
    waiting: AtomicBool,
    changed: Notify,
}

impl Demand {
    fn set(&self, on: bool) {
        self.waiting.store(on, Ordering::SeqCst);
        if on {
            self.changed.notify_waiters();
        }
    }

    /// Ends when the accept loop waits for a permit with none free.
    async fn wanted(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.waiting.load(Ordering::SeqCst) {
                return;
            }
            changed.await;
        }
    }
}

/// True for an accept error that says the process has no free descriptor or memory: it stays until a descriptor is
/// free, so an accept again at once would fail again.
fn out_of_descriptors(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(code) if [nix::libc::EMFILE, nix::libc::ENFILE, nix::libc::ENOBUFS, nix::libc::ENOMEM].contains(&code))
}

/// The reserve descriptor of the accept loop: one open file that the loop closes to free a descriptor at an accept
/// error (review 11, item 3).
fn open_reserve(auth: &Auth) -> Option<std::fs::File> {
    #[cfg(feature = "test-support")]
    if auth.control_gate().is_some_and(|gate| gate.reserve_refused()) {
        return None;
    }
    #[cfg(not(feature = "test-support"))]
    let _ = auth;
    std::fs::File::open("/dev/null").ok()
}

/// The reserve descriptor, when the loop may use it now.
fn take_reserve(auth: &Auth, reserve: &mut Option<std::fs::File>) -> Option<std::fs::File> {
    #[cfg(feature = "test-support")]
    if auth.control_gate().is_some_and(|gate| gate.reserve_refused()) {
        return None;
    }
    #[cfg(not(feature = "test-support"))]
    let _ = auth;
    reserve.take()
}

/// Answers `busy` on a connection that the loop took with its reserve descriptor, and closes it. The request is read
/// first (in [`REQUEST_TIME`], as each request): a close with unread bytes resets the connection on Linux, and the
/// client would get no answer.
async fn refuse_busy(auth: &Auth, mut stream: UnixStream) {
    let _ = read_request(auth, &mut stream).await;
    let answer = failure(&AuthError::new("busy", 503, "the server has no free file descriptor: try again"));
    let mut line = answer.to_string().into_bytes();
    line.push(b'\n');
    let _ = stream.write_all(&line).await;
    let _ = stream.shutdown().await;
}

/// Serves the control socket of `data` until `shutdown` ends (spec 26.2). It removes a socket file of an earlier
/// process (the caller holds the lock of the data directory), binds in a new directory of mode 0700, sets the mode
/// 0600, and renames the file to [`CONTROL_SOCKET`]. A peer that is not the own uid or root gets `forbidden`. One task
/// for each connection, at most [`MAX_CONNECTIONS`] at a time. At the end it removes its socket file.
///
/// An accept error with no free descriptor never makes the loop spin (review 11, item 3): the loop closes its reserve
/// descriptor, takes the waiting connection, answers it `busy`, and opens the reserve again. With no reserve it waits
/// until a control connection or a busy answer ends, or for [`ACCEPT_RETRY`], and then tries the accept again: it never
/// stops for good (review 12, item 3).
///
/// For a long data path the socket is in the first usable directory of [`short_dirs`]. When each is refused, the server
/// runs with no control socket: it writes one warning and the cause to [`CONTROL_REFUSED`], which the CLI shows
/// (review 19, item 3), and waits for `shutdown`.
///
/// # Errors
///
/// `storage` when the socket cannot be made.
pub async fn serve(auth: Arc<Auth>, data: &Path, shutdown: impl Future<Output = ()>) -> AuthResult<()> {
    serve_with(auth, data, &short_dirs(), shutdown).await
}

/// [`serve`] with the short directories `dirs`, in the order of choice.
///
/// # Errors
///
/// As [`serve`].
pub async fn serve_with(auth: Arc<Auth>, data: &Path, dirs: &[PathBuf], shutdown: impl Future<Output = ()>) -> AuthResult<()> {
    let data = &data.canonicalize().map_err(|error| AuthError::storage(format!("cannot read {}: {error}", data.display())))?;
    clear_earlier(data)?;
    let (listener, path) = match Place::of(data, dirs) {
        Place::Nowhere(cause) => {
            tracing::warn!(%cause, "the server runs with no control socket: `ferrobase auth` cannot reach it");
            write_small_file(data, CONTROL_REFUSED, cause.as_bytes())?;
            shutdown.await;
            remove(&data.join(CONTROL_REFUSED))?;
            return Ok(());
        }
        place => bind(data, &place)?,
    };
    let own = own_uid();
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let demand = Arc::new(Demand::default());
    let closed = Arc::new(Notify::new());
    let mut reserve = open_reserve(&auth);
    tokio::pin!(shutdown);
    tracing::info!(path = %path.display(), "control socket listening");
    loop {
        if permits.available_permits() == 0 {
            demand.set(true);
            #[cfg(feature = "test-support")]
            if let Some(gate) = auth.control_gate() {
                gate.note_loop_wait();
            }
        }
        let permit = tokio::select! {
            () = &mut shutdown => break,
            permit = permits.clone().acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => break,
            },
        };
        demand.set(false);
        let accepted = tokio::select! {
            () = &mut shutdown => break,
            accepted = accept(&auth, &listener) => accepted,
        };
        let stream = match accepted {
            Ok(stream) => stream,
            Err(error) if out_of_descriptors(&error) => {
                tracing::warn!(%error, "a control connection was not accepted: no free descriptor");
                if let Some(file) = take_reserve(&auth, &mut reserve) {
                    drop(file);
                    let taken = tokio::select! {
                        () = &mut shutdown => break,
                        taken = accept(&auth, &listener) => taken,
                    };
                    if let Ok(stream) = taken {
                        let (auth, closed) = (auth.clone(), closed.clone());
                        ferrobase_spawn::spawn(async move {
                            let _permit = permit;
                            refuse_busy(&auth, stream).await;
                            // The end of a busy answer frees a descriptor and a place: it wakes the loop too.
                            closed.notify_one();
                        });
                    }
                    reserve = open_reserve(&auth);
                    continue;
                }
                drop(permit);
                reserve = open_reserve(&auth);
                if reserve.is_none() {
                    // A close of a control connection frees a descriptor; a descriptor that another part of the
                    // process frees sends no event here, so the loop also tries again after `ACCEPT_RETRY` (review
                    // 12, item 3). After each wake it tries the accept again: it never stops for good.
                    let retry = auth.timer.sleep(ACCEPT_RETRY);
                    #[cfg(feature = "test-support")]
                    if let Some(gate) = auth.control_gate() {
                        gate.note_reserve_wait();
                    }
                    tokio::select! {
                        () = &mut shutdown => break,
                        () = closed.notified() => {}
                        () = retry => {}
                    }
                }
                continue;
            }
            // The failed connection is gone; the next accept waits for a new one.
            Err(error) => {
                tracing::warn!(%error, "a control connection was not accepted");
                continue;
            }
        };
        let (auth, demand, closed) = (auth.clone(), demand.clone(), closed.clone());
        ferrobase_spawn::spawn(async move {
            let _permit = permit;
            connection(&auth, stream, own, &demand).await;
            closed.notify_one();
        });
    }
    remove(&path)?;
    remove(&data.join(CONTROL_POINTER))?;
    tracing::info!("control socket closed");
    Ok(())
}

/// One accept of `listener`. With the feature `test-support`, the gate of the tests can make it fail first.
async fn accept(auth: &Auth, listener: &UnixListener) -> std::io::Result<UnixStream> {
    #[cfg(feature = "test-support")]
    {
        // The gate is read after a connection came, so a gate that a test set during the wait applies to it.
        let held = auth.control_gate().and_then(|gate| gate.take_held());
        let stream = match held {
            Some(stream) => stream,
            None => listener.accept().await?.0,
        };
        match auth.control_gate() {
            Some(gate) => gate.check_accept(stream),
            None => Ok(stream),
        }
    }
    #[cfg(not(feature = "test-support"))]
    {
        let _ = auth;
        listener.accept().await.map(|(stream, _)| stream)
    }
}

/// Removes the file at `path` when it exists.
fn remove(path: &Path) -> AuthResult<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AuthError::storage(format!("cannot remove {}: {error}", path.display()))),
    }
}

/// Removes what is at `path`: a directory with its files, or one file or link (a link is not followed).
fn remove_any(path: &Path) -> AuthResult<()> {
    let failed = |error: std::io::Error| AuthError::storage(format!("cannot remove {}: {error}", path.display()));
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path).map_err(failed),
        Ok(_) => std::fs::remove_file(path).map_err(failed),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(failed(error)),
    }
}

/// Removes the socket file, the bind directory, the pointer file and the cause file of an earlier process in `data`.
fn clear_earlier(data: &Path) -> AuthResult<()> {
    remove(&data.join(CONTROL_SOCKET))?;
    remove_any(&data.join(BIND_DIR))?;
    remove(&data.join(CONTROL_POINTER))?;
    remove(&data.join(CONTROL_REFUSED))
}

/// The listener of the data directory `data` (a canonical path) at `place`, and the path of its socket. When the path
/// fits the platform, a new socket is bound in a new directory of mode 0700 ([`BIND_DIR`]), gets the mode 0600 there,
/// and takes the name [`CONTROL_SOCKET`]: no other user can reach the directory, so no link can take the place of the
/// socket between the bind and the change of the mode (review 11, item 5). When it does not fit (the ruling after Task
/// 18), the socket is bound in the short private directory of `place`, which no other user can reach either, gets the
/// mode 0600, and the pointer file names it.
fn bind(data: &Path, place: &Place) -> AuthResult<(UnixListener, PathBuf)> {
    use std::os::unix::fs::DirBuilderExt as _;
    let (path, dir): (PathBuf, PathBuf) = match place {
        Place::Short(socket) => (socket.clone(), data.join(BIND_DIR)),
        Place::Data | Place::Nowhere(_) => (data.join(CONTROL_SOCKET), data.join(BIND_DIR)),
    };
    let failed = |what: &str, error: std::io::Error| AuthError::storage(format!("the control socket {}: {what}: {error}", path.display()));
    let mode = std::fs::Permissions::from_mode(0o600);
    if let Place::Short(socket) = place {
        remove(socket)?;
        let listener = UnixListener::bind(socket).map_err(|error| failed("cannot bind", error))?;
        std::fs::set_permissions(socket, mode).map_err(|error| failed("cannot set the mode", error))?;
        write_pointer(data, socket)?;
        tracing::info!(path = %socket.display(), "the data directory path is too long for a socket: the socket is in the short directory");
        return Ok((listener, path));
    }
    let temporary = dir.join("socket");
    std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|error| failed("cannot make its directory", error))?;
    let listener = UnixListener::bind(&temporary).map_err(|error| failed("cannot bind", error))?;
    std::fs::set_permissions(&temporary, mode).map_err(|error| failed("cannot set the mode", error))?;
    std::fs::rename(&temporary, &path).map_err(|error| failed("cannot rename", error))?;
    std::fs::remove_dir(&dir).map_err(|error| failed("cannot remove its directory", error))?;
    Ok((listener, path))
}

/// Polls `future` one time: its output when it is ready at once.
async fn poll_once<F: Future + Unpin>(future: &mut F) -> Option<F::Output> {
    std::future::poll_fn(|cx| match std::pin::Pin::new(&mut *future).poll(cx) {
        std::task::Poll::Ready(output) => std::task::Poll::Ready(Some(output)),
        std::task::Poll::Pending => std::task::Poll::Ready(None),
    })
    .await
}

/// One connection: the uid of the peer, one line in [`REQUEST_TIME`] of the clock, the answer, the close. The line is
/// never logged. A write of the answer that does not end at once gives its permit back when the accept loop needs one
/// (review 11, item 7): its client does not read, and the connection is dropped with no answer.
async fn connection(auth: &Auth, mut stream: UnixStream, own: u32, demand: &Demand) {
    let answer = match peer_uid(auth, &stream) {
        Ok(peer) if peer_allowed(peer, own) => match read_request(auth, &mut stream).await {
            Ok(request) => dispatch(auth, &Actor::Cli { uid: peer }, request).await,
            Err(error) => {
                tracing::info!(code = error.code, "control request refused");
                failure(&error)
            }
        },
        Ok(peer) => {
            tracing::warn!(uid = peer, "a control connection of another uid was refused");
            // The line is read and dropped, never dispatched: a close with unread bytes resets the connection on
            // Linux, and the client would get no answer (the ruling after Task 12).
            let _ = read_request(auth, &mut stream).await;
            failure(&AuthError::new("forbidden", 403, "only the user of the server or root can use the control socket"))
        }
        Err(error) => {
            tracing::warn!(%error, "the uid of a control connection cannot be read");
            let _ = read_request(auth, &mut stream).await;
            failure(&AuthError::new("forbidden", 403, "the uid of the peer cannot be read"))
        }
    };
    let mut line = answer.to_string().into_bytes();
    line.push(b'\n');
    #[cfg(feature = "test-support")]
    let gate = auth.control_gate();
    let written = {
        let write = async {
            #[cfg(feature = "test-support")]
            if let Some(gate) = &gate {
                gate.write_gate().await;
            }
            stream.write_all(&line).await
        };
        let mut write = Box::pin(write);
        match poll_once(&mut write).await {
            Some(_) => true,
            None => tokio::select! {
                biased;
                () = demand.wanted() => false,
                _ = &mut write => true,
            },
        }
    };
    if !written {
        tracing::info!("dropped a control connection whose client does not read its answer: another client needs its place");
        return;
    }
    let _ = stream.shutdown().await;
}

/// The uid of the peer of `stream`. With the feature `test-support`, the gate of the tests can give another uid.
fn peer_uid(auth: &Auth, stream: &UnixStream) -> std::io::Result<u32> {
    #[cfg(feature = "test-support")]
    if let Some(uid) = auth.control_gate().and_then(|gate| gate.peer_uid()) {
        return Ok(uid);
    }
    #[cfg(not(feature = "test-support"))]
    let _ = auth;
    stream.peer_cred().map(|peer| peer.uid())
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
    ferrobase_json::from_value(value)
        .map_err(|_| invalid("the request has v (a number), op (a text) and args (an object), and no other field"))
}

/// The bytes of one line, without its line feed: at most [`MAX_LINE`] bytes, and nothing after the line feed.
async fn read_line(stream: &mut UnixStream) -> AuthResult<Zeroizing<Vec<u8>>> {
    // The most that it can hold (the limit and one chunk), so that a growth never leaves an unerased copy of a value.
    let mut buffer = Zeroizing::new(Vec::with_capacity(MAX_LINE + 8192 + 1));
    let mut chunk = Zeroizing::new([0_u8; 8192]);
    loop {
        let count = stream.read(chunk.as_mut_slice()).await.map_err(|error| invalid(format!("the request cannot be read: {error}")))?;
        if count == 0 {
            return Err(invalid("the request ends with no line feed"));
        }
        buffer.extend_from_slice(&chunk[..count]);
        if let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
            if end > MAX_LINE {
                return Err(AuthError::new("too_large", 413, "the request line is too long"));
            }
            if buffer.len() > end + 1 {
                return Err(invalid("the request is more than one line"));
            }
            buffer.truncate(end);
            return Ok(buffer);
        }
        if buffer.len() > MAX_LINE {
            return Err(AuthError::new("too_large", 413, "the request line is too long"));
        }
    }
}

/// How the CLI reaches the data directory (spec 26.1).
#[derive(Debug)]
pub enum Reach {
    /// A server listens on the control socket.
    Socket(std::os::unix::net::UnixStream),
    /// No server runs: the CLI holds the lock of the data directory, and works directly. The drop unlocks it before the
    /// close (a child's copy of the descriptor cannot keep it).
    Direct(ferrobase_spawn::FileLock),
    /// The lock is held and the socket does not answer: the CLI writes nothing.
    Unreachable {
        /// Why the server has no control socket, when it wrote the cause ([`CONTROL_REFUSED`]).
        cause: Option<String>,
    },
}

/// A connection to the control socket of the server on `data`, or `None` when no server listens. It makes no file and
/// takes no lock: a command that must write nothing (`config secret list`, spec ruling 38) uses it in place of [`reach`].
///
/// # Errors
///
/// `storage` when the socket is a link or cannot be read.
pub fn reach_socket(data: &Path) -> AuthResult<Option<std::os::unix::net::UnixStream>> {
    connect_socket(data, &short_dirs())
}

fn connect_socket(data: &Path, dirs: &[PathBuf]) -> AuthResult<Option<std::os::unix::net::UnixStream>> {
    use std::os::unix::fs::FileTypeExt as _;
    // The pointer is read at each try: a server that is starting writes it after its bind.
    let Some(socket) = socket_path_with(data, dirs)? else { return Ok(None) };
    // A link is refused: the CLI must not send a request, which can hold a password, to another place. A file that
    // is not a socket is what a crash left: no server listens (review 11, item 4).
    match std::fs::symlink_metadata(&socket) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(AuthError::storage(format!(
                "{} is a symbolic link, not the control socket of a server: remove it",
                socket.display()
            )));
        }
        Ok(meta) if !meta.file_type().is_socket() => return Ok(None),
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(AuthError::storage(format!("cannot read {}: {error}", socket.display()))),
    }
    match std::os::unix::net::UnixStream::connect(&socket) {
        Ok(stream) => Ok(Some(stream)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
        Err(error) => Err(AuthError::storage(format!("cannot connect to {}: {error}", socket.display()))),
    }
}

/// The order of spec 26.1: connect to `<data>/control.sock` (or to the socket that the pointer file names, for a long
/// data path: [`socket_path`]); when there is no socket file or nothing listens, take the lock `<data>/lock`; when the
/// lock is held, try the socket one more time (a server that is starting), else [`Reach::Unreachable`] with the cause
/// that the server wrote. It makes the data directory when it does not exist. The short directories are those of
/// [`short_dirs`].
///
/// # Errors
///
/// `storage` when the socket, the pointer file or the lock file fails in another way.
pub fn reach(data: &Path) -> AuthResult<Reach> {
    reach_with(data, &short_dirs())
}

/// [`reach`] with the short directories `dirs`, in the order of the server's choice.
///
/// # Errors
///
/// As [`reach`].
pub fn reach_with(data: &Path, dirs: &[PathBuf]) -> AuthResult<Reach> {
    let connect = || connect_socket(data, dirs);
    if let Some(stream) = connect()? {
        return Ok(Reach::Socket(stream));
    }
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    // For this user only, whatever the umask: the command's check of the data directory comes later, and would else find
    // the directory and the lock open to others, close them and warn.
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(data)
        .map_err(|error| AuthError::storage(format!("cannot make {}: {error}", data.display())))?;
    let path = data.join("lock");
    let file = std::fs::OpenOptions::new()
        .mode(0o600)
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|error| AuthError::storage(format!("cannot open {}: {error}", path.display())))?;
    match file.try_lock() {
        Ok(()) => Ok(Reach::Direct(ferrobase_spawn::FileLock::held(file))),
        Err(std::fs::TryLockError::WouldBlock) => match connect()? {
            Some(stream) => Ok(Reach::Socket(stream)),
            None => Ok(Reach::Unreachable { cause: read_cause(data) }),
        },
        Err(std::fs::TryLockError::Error(error)) => Err(AuthError::storage(format!("cannot lock {}: {error}", path.display()))),
    }
}

/// Sends one request line on `stream` and reads the answer line (the CLI's side of the socket).
///
/// # Errors
///
/// `server_unreachable` when the socket fails or the answer is not JSON.
pub async fn call(stream: std::os::unix::net::UnixStream, request: &Value) -> AuthResult<Value> {
    call_as(stream, request, own_uid()).await
}

/// [`call`] for a CLI that runs as `own`.
///
/// # Errors
///
/// As [`call`].
pub async fn call_as(stream: std::os::unix::net::UnixStream, request: &Value, own: u32) -> AuthResult<Value> {
    let unreachable = |what: &str| AuthError::new("server_unreachable", 503, format!("the control socket {what}"));
    stream.set_nonblocking(true).map_err(|_| unreachable("cannot be used"))?;
    let mut stream = UnixStream::from_std(stream).map_err(|_| unreachable("cannot be used"))?;
    // The request can hold a password: it goes only to a server of the same user or root (review 11, item 5).
    let peer = stream
        .peer_cred()
        .map_err(|_| AuthError::new("forbidden", 403, "the uid of the server of the control socket cannot be read: nothing was sent"))?
        .uid();
    if !peer_allowed(peer, own) {
        return Err(AuthError::new(
            "forbidden",
            403,
            format!("the control socket belongs to the user {peer}, not to this user ({own}) or root: nothing was sent"),
        ));
    }
    // One allocation of the size that the server accepts: a growth would leave an unerased copy of a value.
    let mut line = Zeroizing::new(Vec::with_capacity(MAX_LINE + 1));
    serde_json::to_writer(&mut *line, request).map_err(|_| unreachable("cannot be written"))?;
    line.push(b'\n');
    stream.write_all(&line).await.map_err(|_| unreachable("closed before the request was sent"))?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.map_err(|_| unreachable("closed before the answer"))?;
    ferrobase_json::from_slice(&answer).map_err(|_| unreachable("gave no answer"))
}

/// A gate inside [`dispatch`] for the tests of the bound of connections: each request waits at the gate until the test
/// opens it.
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, Default)]
pub struct ControlGate(Arc<GateInner>);

#[cfg(feature = "test-support")]
#[derive(Debug)]
struct GateInner {
    /// False for [`ControlGate::passing`]: requests do not wait in `dispatch`.
    holds: bool,
    inside: std::sync::Mutex<usize>,
    changed: tokio::sync::Notify,
    open: tokio::sync::Semaphore,
    /// The accepts that fail with `EMFILE` before the real accept runs (`usize::MAX`: each one).
    accept_failures: std::sync::atomic::AtomicUsize,
    /// The accepts that failed so far through `accept_failures`.
    accepts_failed: std::sync::atomic::AtomicUsize,
    /// The connection that an injected error left waiting.
    held: std::sync::Mutex<Option<UnixStream>>,
    /// True: the reserve descriptor cannot be opened.
    no_reserve: std::sync::atomic::AtomicBool,
    /// True: each answer waits at the write gate before its write (a client that does not read).
    stall_writes: std::sync::atomic::AtomicBool,
    /// The answers that reached the write gate.
    stalled: std::sync::atomic::AtomicUsize,
    write_open: tokio::sync::Semaphore,
    /// The times that the accept loop waited for a permit with none free.
    loop_waits: std::sync::atomic::AtomicUsize,
    /// The uid that the server reads for each peer in place of the real one.
    peer_uid: std::sync::Mutex<Option<u32>>,
    /// The times that the accept loop waited after an accept error with no reserve descriptor.
    reserve_waits: std::sync::atomic::AtomicUsize,
}

#[cfg(feature = "test-support")]
impl Default for GateInner {
    fn default() -> GateInner {
        GateInner {
            holds: true,
            inside: std::sync::Mutex::default(),
            changed: tokio::sync::Notify::new(),
            open: tokio::sync::Semaphore::new(0),
            accept_failures: std::sync::atomic::AtomicUsize::new(0),
            accepts_failed: std::sync::atomic::AtomicUsize::new(0),
            held: std::sync::Mutex::default(),
            no_reserve: std::sync::atomic::AtomicBool::new(false),
            stall_writes: std::sync::atomic::AtomicBool::new(false),
            stalled: std::sync::atomic::AtomicUsize::new(0),
            write_open: tokio::sync::Semaphore::new(0),
            loop_waits: std::sync::atomic::AtomicUsize::new(0),
            peer_uid: std::sync::Mutex::default(),
            reserve_waits: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

#[cfg(feature = "test-support")]
impl ControlGate {
    /// A gate that does not hold requests in `dispatch`; its other hooks work.
    #[must_use]
    pub fn passing() -> ControlGate {
        ControlGate(Arc::new(GateInner { holds: false, ..GateInner::default() }))
    }

    pub(crate) async fn pass(&self) {
        if !self.0.holds {
            return;
        }
        {
            let mut inside = self.0.inside.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *inside += 1;
        }
        self.0.changed.notify_waiters();
        if let Ok(permit) = self.0.open.acquire().await {
            permit.forget();
        }
    }

    /// Ends when `check` is true, after each change of the gate.
    async fn until(&self, check: impl Fn(&GateInner) -> bool) {
        loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if check(&self.0) {
                return;
            }
            changed.await;
        }
    }

    /// An injected accept error, when one is due: `EMFILE`, as when the process has no free descriptor.
    fn accept_error(&self) -> Option<std::io::Error> {
        use std::sync::atomic::Ordering::SeqCst;
        let mut left = self.0.accept_failures.load(SeqCst);
        loop {
            if left == 0 {
                return None;
            }
            let next = if left == usize::MAX { left } else { left - 1 };
            match self.0.accept_failures.compare_exchange(left, next, SeqCst, SeqCst) {
                Ok(_) => break,
                Err(now) => left = now,
            }
        }
        self.0.accepts_failed.fetch_add(1, SeqCst);
        self.0.changed.notify_waiters();
        Some(std::io::Error::from_raw_os_error(nix::libc::EMFILE))
    }

    /// The connection that an injected error left waiting.
    pub(crate) fn take_held(&self) -> Option<UnixStream> {
        self.0.held.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    }

    /// The injected errors of an accept: an error is due only when a connection waits, and that connection stays
    /// waiting (as in the backlog of the socket) for the next accept.
    pub(crate) fn check_accept(&self, stream: UnixStream) -> std::io::Result<UnixStream> {
        match self.accept_error() {
            Some(error) => {
                *self.0.held.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(stream);
                Err(error)
            }
            None => Ok(stream),
        }
    }

    /// The next `count` accepts fail with `EMFILE` (`usize::MAX`: each one, until the next call).
    pub fn fail_accepts(&self, count: usize) {
        self.0.accept_failures.store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many accepts failed through [`ControlGate::fail_accepts`].
    #[must_use]
    pub fn accepts_failed(&self) -> usize {
        self.0.accepts_failed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Ends when `count` accepts failed through [`ControlGate::fail_accepts`].
    pub async fn accepts_failed_reach(&self, count: usize) {
        self.until(|inner| inner.accepts_failed.load(std::sync::atomic::Ordering::SeqCst) >= count).await;
    }

    /// With `true`, the reserve descriptor of the accept loop cannot be opened.
    pub fn set_no_reserve(&self, on: bool) {
        self.0.no_reserve.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn reserve_refused(&self) -> bool {
        self.0.no_reserve.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// With `true`, each answer waits at the write gate before it is written, as for a client that does not read.
    pub fn stall_writes(&self, on: bool) {
        self.0.stall_writes.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// The write gate of one answer: it ends when the test opens it, or at once when writes do not stall.
    pub(crate) async fn write_gate(&self) {
        if !self.0.stall_writes.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        self.0.stalled.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.0.changed.notify_waiters();
        if let Ok(permit) = self.0.write_open.acquire().await {
            permit.forget();
        }
    }

    /// Ends when `count` answers wait at the write gate.
    pub async fn stalled(&self, count: usize) {
        self.until(|inner| inner.stalled.load(std::sync::atomic::Ordering::SeqCst) >= count).await;
    }

    /// Lets `count` more answers through the write gate.
    pub fn open_writes(&self, count: usize) {
        self.0.write_open.add_permits(count);
    }

    pub(crate) fn note_loop_wait(&self) {
        self.0.loop_waits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.0.changed.notify_waiters();
    }

    /// Ends when the accept loop has waited `count` times for a permit with none free.
    pub async fn loop_waited(&self, count: usize) {
        self.until(|inner| inner.loop_waits.load(std::sync::atomic::Ordering::SeqCst) >= count).await;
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

    /// With `Some(uid)`, the server reads `uid` as the uid of each peer in place of its real uid: a test of a peer of
    /// another user with no second user on the machine.
    pub fn fake_peer_uid(&self, uid: Option<u32>) {
        *self.0.peer_uid.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = uid;
    }

    pub(crate) fn peer_uid(&self) -> Option<u32> {
        *self.0.peer_uid.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn note_reserve_wait(&self) {
        self.0.reserve_waits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.0.changed.notify_waiters();
    }

    /// Ends when the accept loop has waited `count` times after an accept error with no reserve descriptor.
    pub async fn reserve_waited(&self, count: usize) {
        self.until(|inner| inner.reserve_waits.load(std::sync::atomic::Ordering::SeqCst) >= count).await;
    }
}
