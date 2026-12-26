//! The messages of the three sockets of a shard (plan 9-1, rulings 6, 7, 18, 19 and 21): the serde types, the fixed
//! names and the org name rule only, with no server code. The shard (`ferrobase::shard::protocol` exports this crate
//! again) and the router of part 9-2 use the same types; the router depends on this crate, not on `ferrobase` (plan
//! 9-2, ruling 24).
//!
//! The config socket is HTTP/1.1 over a Unix socket with JSON bodies: `POST /shard/open` takes an [`OpenBody`] and gives
//! an [`OpenAnswer`]; `POST /shard/close` takes a [`CloseBody`] and gives a [`CloseAnswer`]; `GET /shard/orgs` gives an
//! [`OrgsAnswer`]; `GET /shard/stats` gives a [`ShardReport`]. `POST /org/read-only` takes a [`ReadOnlyBody`] and gives
//! a [`ReadOnlyAnswer`]; `POST /org/snapshot` takes a [`SnapshotBody`] and gives a [`SnapshotAnswer`]; `GET /org/events`
//! gives an [`EventsAnswer`]; each names its org with one [`ORG_HEADER`]. `POST /org/control` takes a [`ControlBody`],
//! which names its org, and gives the answer of the control op. A refusal has a status that is not 2xx and an
//! [`ErrorAnswer`].
//!
//! The listener socket carries raw connections (ruling 19). The first line of each one, of at most
//! [`MAX_PREAMBLE_BYTES`] bytes with its CRLF, is `FERROBASE-ORG <org> <listener> <peer address> <server name or ->\r\n`
//! ([`preamble`] writes it); the bytes after it are the bytes of the client.
use std::{collections::BTreeMap, net::SocketAddr, path::PathBuf};

use serde::{Deserialize, Serialize};

/// The value of `event` in the ready line of a shard.
pub const READY_EVENT: &str = "ready";

/// The path of the open of an org on the config socket.
pub const OPEN_PATH: &str = "/shard/open";

/// The path of the list of the orgs on the config socket.
pub const ORGS_PATH: &str = "/shard/orgs";

/// The path of the totals and the ceilings of the shard on the config socket.
pub const STATS_PATH: &str = "/shard/stats";

/// The path of the close of an org on the config socket (ruling 13).
pub const CLOSE_PATH: &str = "/shard/close";

/// The path of the read-only mode of an org on the config socket (ruling 14). The request names its org with one
/// [`ORG_HEADER`].
pub const READ_ONLY_PATH: &str = "/org/read-only";

/// The path of the snapshot of an org on the config socket (ruling 15). The request names its org with one
/// [`ORG_HEADER`].
pub const SNAPSHOT_PATH: &str = "/org/snapshot";

/// The drain of a close when the request gives none, in ms (ruling 13).
pub const DEFAULT_DRAIN_MS: u64 = 10_000;

/// The longest drain of a close, in ms (ruling 13).
pub const MAX_DRAIN_MS: u64 = 60_000;

/// The most orgs that `shard.maxOrgs` takes. The shard refuses a larger value, and the router never derives a larger
/// `shards.cap`: both read this one value.
pub const MAX_ORGS: u64 = 100_000;

/// The header of a request on the HTTP socket that names its org (ruling 18), and of a request of `/org/*` on the
/// config socket.
pub const ORG_HEADER: &str = "Ferrobase-Org";

/// The header that marks an answer of the HTTP socket that the shard gave itself, not the app of an org: 421
/// `misdirected` and 503 `closing` (plan 9-2, ruling R-7-1). The shard removes it from each answer of an app, so an app
/// cannot set it. The router sends a request again only after a marked answer, and never passes the header on.
pub const SHARD_ANSWER_HEADER: &str = "Ferrobase-Shard-Answer";

/// The value of [`SHARD_ANSWER_HEADER`].
pub const SHARD_ANSWER_VALUE: &str = "1";

/// The first word of the first line of a connection on the listener socket (ruling 19).
pub const PREAMBLE_WORD: &str = "FERROBASE-ORG";

/// The most bytes of the first line of a connection on the listener socket, with its CRLF (ruling 19).
pub const MAX_PREAMBLE_BYTES: usize = 256;

/// The longest time that the shard waits for the first line of a connection on the listener socket, in ms (ruling 19).
pub const PREAMBLE_LIMIT_MS: u64 = 5_000;

/// The path of the long poll of the events of an org on the config socket (ruling 22). The request names its org with
/// one [`ORG_HEADER`].
pub const EVENTS_PATH: &str = "/org/events";

/// The longest wait of one long poll of `/org/events` for an event, in ms (ruling 22).
pub const EVENTS_WAIT_MS: u64 = 30_000;

/// The path of one control op of an open org on the config socket (plan 9-2, ruling 42). The body is a [`ControlBody`];
/// the answer is the answer of the control socket of the org, `{"ok": true, "result": …}` or `{"ok": false, "error":
/// {code, message}}`. A refusal of the shard itself is an [`ErrorAnswer`]: `op_not_allowed` for an op that is not in
/// [`CONTROL_OPS`], `unknown_org` for an org that is not open in the shard.
pub const CONTROL_PATH: &str = "/org/control";

/// The closed list of the ops of [`CONTROL_PATH`] (plan 9-2, ruling 42). Each other op is refused with `op_not_allowed`
/// and runs nothing.
pub const CONTROL_OPS: [&str; 5] = ["user.create", "user.set_superuser", "user.password_reset_link", "backup.now", "backup.list"];

/// The most bytes of the body of [`CONTROL_PATH`].
pub const MAX_CONTROL_BODY: usize = 64 * 1024;

/// The body of `POST /org/control` (plan 9-2, ruling 42).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlBody {
    /// The name of an open org of the shard.
    pub org: String,
    /// The op, one of [`CONTROL_OPS`].
    pub op: String,
    /// The arguments of the op, as the control socket of the org takes them.
    #[serde(default)]
    pub args: serde_json::Value,
}

/// The org and the op only: the arguments can hold a password.
impl std::fmt::Debug for ControlBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlBody").field("org", &self.org).field("op", &self.op).finish_non_exhaustive()
    }
}

/// The longest name of an org: a DNS label.
pub const MAX_ORG_NAME: usize = 63;

/// True when `text` is the name of an org (plan 9-1, ruling 4): `^[a-z0-9][a-z0-9-]{0,62}$`, a DNS label, because the
/// supervisor uses it as a host label and as a directory name.
#[must_use]
pub fn is_org_name(text: &str) -> bool {
    let bytes = text.as_bytes();
    let first = bytes.first().is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    let rest = bytes.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-');
    first && rest && bytes.len() <= MAX_ORG_NAME
}

/// The most bytes of a DNS name.
pub const MAX_DNS_NAME: usize = 253;

/// The most bytes of one label of a DNS name.
pub const MAX_DNS_LABEL: usize = 63;

/// True for a DNS name, the rule of the server name of a [`preamble`]: at most [`MAX_DNS_NAME`] bytes, labels of 1 to
/// [`MAX_DNS_LABEL`] letters, digits and hyphens, with no hyphen first or last. A trailing dot is no DNS name here: the
/// front gives the name with no trailing dot.
#[must_use]
pub fn is_dns_name(name: &str) -> bool {
    name.len() <= MAX_DNS_NAME
        && name.split('.').all(|label| {
            let bytes = label.as_bytes();
            (1..=MAX_DNS_LABEL).contains(&bytes.len())
                && bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
                && bytes.first() != Some(&b'-')
                && bytes.last() != Some(&b'-')
        })
}

/// The first line of a connection on the listener socket for the listener `listener` (`<package>.<name>`) of the org
/// `org`, with the address of the client and the TLS server name that it sent (`None`: `-`).
///
/// The meaning of a name depends on the TLS kind of the listener (plan 9-3, ruling 33). `Implicit`: a name is required;
/// the front ended the implicit TLS. `StartTls`: a name means that the front ran STARTTLS and ended the TLS; the front
/// sent the greeting, so the handler of the shard sends no greeting, offers no STARTTLS and treats the session as TLS.
/// `-` on a `StartTls` listener is a plain connection (the MX relay of the router, ruling 23). `None`: only `-`. Each
/// other line closes the connection with no byte.
#[must_use]
pub fn preamble(org: &str, listener: &str, peer: SocketAddr, server_name: Option<&str>) -> String {
    format!("{PREAMBLE_WORD} {org} {listener} {peer} {}\r\n", server_name.unwrap_or("-"))
}

/// One event of an org for its supervisor (ruling 22): a name that the org now owns, or no longer owns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum OrgEvent {
    /// The org owns the name `value` of the kind `kind` (`mail-domain`, `hostname`).
    Claim {
        /// The kind of the name.
        kind: String,
        /// The name.
        value: String,
    },
    /// The org no longer owns the name `value` of the kind `kind`.
    Release {
        /// The kind of the name.
        kind: String,
        /// The name.
        value: String,
    },
}

/// The answer of `GET /org/events`: the events of the org since the last poll, in order, each one time. Empty when no
/// event came in [`EVENTS_WAIT_MS`].
///
/// Delivery is at most once: the shard takes the events out of the queue of the org before it writes the answer, so an
/// answer that does not reach the supervisor (a write that fails, a client that goes away) loses its events. The queue of
/// an org holds at most 1024 events; past it, a new event is dropped. After a loss, or when `dropped` is true, the
/// supervisor reads the names of the org again from the org itself (part 9-2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsAnswer {
    /// The events, in the order that the org sent them.
    pub events: Vec<OrgEvent>,
    /// True when the cap of the queue dropped at least one event since the last answer.
    #[serde(default)]
    pub dropped: bool,
}

/// The one line that a shard writes on stdout when its three sockets accept (ruling 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ready {
    /// Always [`READY_EVENT`].
    pub event: String,
    /// The path of the config socket.
    pub config_socket: PathBuf,
    /// The path of the HTTP socket.
    pub http_socket: PathBuf,
    /// The path of the listener socket.
    pub listen_socket: PathBuf,
}

/// The body of `POST /shard/open` (ruling 7). Each path is absolute.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenBody {
    /// The name of the org (ruling 4).
    pub org: String,
    /// The app directory.
    pub app_dir: PathBuf,
    /// The data directory of the org.
    pub data: PathBuf,
    /// The directory of `ferrobase build` that the org serves (ruling 2b).
    pub prebuilt: PathBuf,
    /// The settings of the supervisor, by key: above each other layer of the org. It must give `http.publicUrl`.
    #[serde(default)]
    pub set: BTreeMap<String, String>,
    /// The env file of the supervisor (mode 0600): the secrets of the org.
    pub env_file: PathBuf,
}

/// The keys of `set` only: a value of the supervisor must not be in a log.
impl std::fmt::Debug for OpenBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenBody")
            .field("org", &self.org)
            .field("app_dir", &self.app_dir)
            .field("data", &self.data)
            .field("prebuilt", &self.prebuilt)
            .field("set", &self.set.keys().collect::<Vec<_>>())
            .field("env_file", &self.env_file)
            .finish()
    }
}

/// The answer of an open that succeeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenAnswer {
    /// Always true.
    pub opened: bool,
}

/// The body of `POST /shard/close` (ruling 13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloseBody {
    /// The name of the org.
    pub org: String,
    /// The longest wait for the HTTP requests in flight, in ms: [`DEFAULT_DRAIN_MS`] when absent, at most
    /// [`MAX_DRAIN_MS`].
    #[serde(default)]
    pub drain_ms: Option<u64>,
}

/// The answer of a close that ended in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseAnswer {
    /// Always true.
    pub closed: bool,
}

/// The body of `POST /org/read-only` (ruling 14).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyBody {
    /// True turns the mode on, false turns it off.
    pub on: bool,
}

/// The answer of `POST /org/read-only`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadOnlyAnswer {
    /// The mode after the request.
    pub read_only: bool,
    /// With the mode on: the sequence number of the last commit, which does not move while the mode is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
}

/// The body of `POST /org/snapshot` (ruling 15).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotBody {
    /// An empty directory of mode 0700, of the user of the shard, on the file system of the data directory of the org.
    pub dir: PathBuf,
}

/// The answer of `POST /org/snapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotAnswer {
    /// The sequence number of the last commit of the copy.
    pub seq: u64,
    /// The name of each file in the directory: one copy of each database of `<data>/db` (`data.sqlite`,
    /// `logs.sqlite`, …), by name.
    pub files: Vec<String>,
}

/// The answer of a refused request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorAnswer {
    /// The code and the message.
    pub error: ErrorBody,
}

/// The code and the message of a refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// The code: `invalid_org`, `invalid_request`, `already_open`, `data_dir_locked`, `shard_full`, `memory_full`,
    /// `stopping`, `shard_level_key`, `listener_in_shard`, `prebuilt_required`, `prebuilt_mismatch`, `private_target`,
    /// `invalid_config`,
    /// `open_failed`, `stop_failed`, `not_open`, `not_read_only`, `read_only_failed` or `snapshot_failed`; `closing` for a
    /// request of a closing org; `op_not_allowed` and `unknown_org` for `POST /org/control`.
    pub code: String,
    /// A text for the operator.
    pub message: String,
}

/// The state of an org of a shard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OrgState {
    /// The org serves.
    Open,
    /// The close of the org runs.
    Closing,
}

/// One org of `GET /shard/orgs` (ruling 21).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrgReport {
    /// The name of the org.
    pub org: String,
    /// Its state.
    pub state: OrgState,
    /// The HTTP requests that ended (not the sockets and the streams).
    pub requests: u64,
    /// The time of those requests, in nanoseconds.
    pub request_nanos: u64,
    /// The open sync sockets.
    pub sockets: u64,
    /// The open listener connections.
    pub listener_conns: u64,
    /// The clock time of the last request, frame or listener byte, in ms since the Unix epoch; the time of the open
    /// before the first one.
    pub last_activity_ms: u64,
    /// The runtimes that the engine of the org kept aside.
    pub kept_runtimes: usize,
    /// The memory that the open of the org counts, in MiB.
    pub memory_mb: u64,
}

/// The answer of `GET /shard/orgs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgsAnswer {
    /// Each open org, by name.
    pub orgs: Vec<OrgReport>,
}

/// The answer of `GET /shard/stats` (ruling 21): the totals of the orgs and the ceilings of the shard (ruling 12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShardReport {
    /// The open orgs.
    pub orgs: usize,
    /// The orgs whose boot runs.
    pub opening: usize,
    /// The sum of [`OrgReport::requests`].
    pub requests: u64,
    /// The sum of [`OrgReport::request_nanos`].
    pub request_nanos: u64,
    /// The sum of [`OrgReport::sockets`].
    pub sockets: u64,
    /// The sum of [`OrgReport::listener_conns`].
    pub listener_conns: u64,
    /// The sum of [`OrgReport::kept_runtimes`].
    pub kept_runtimes: usize,
    /// The memory that the open and the opening orgs count, in MiB.
    pub memory_mb: u64,
    /// True after the stop of the shard started.
    pub stopping: bool,
    /// The ceilings of the shard.
    pub ceilings: Ceilings,
}

/// The ceilings of a shard (ruling 12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ceilings {
    /// `shard.maxOrgs`.
    pub max_orgs: usize,
    /// `shard.maxKeptRuntimes`.
    pub max_kept_runtimes: usize,
    /// `shard.memoryMb`.
    pub memory_mb: u64,
}
