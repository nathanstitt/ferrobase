//! The messages of the three sockets of a shard (plan 9-1, rulings 6, 7, 18, 19 and 21): the serde types and the fixed
//! names only, with no server code, so that the supervisor (part 9-2) uses the same types.
//!
//! The config socket is HTTP/1.1 over a Unix socket with JSON bodies: `POST /shard/open` takes an [`OpenBody`] and gives
//! an [`OpenAnswer`]; `GET /shard/orgs` gives an [`OrgsAnswer`]; `GET /shard/stats` gives a [`ShardReport`]. A refusal
//! has a status that is not 2xx and an [`ErrorAnswer`].
use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};

/// The value of `event` in the ready line of a shard.
pub const READY_EVENT: &str = "ready";

/// The path of the open of an org on the config socket.
pub const OPEN_PATH: &str = "/shard/open";

/// The path of the list of the orgs on the config socket.
pub const ORGS_PATH: &str = "/shard/orgs";

/// The path of the totals and the ceilings of the shard on the config socket.
pub const STATS_PATH: &str = "/shard/stats";

/// The header of a request on the HTTP socket that names its org (ruling 18).
pub const ORG_HEADER: &str = "Ferrobase-Org";

/// The first word of the first line of a connection on the listener socket (ruling 19).
pub const PREAMBLE_WORD: &str = "FERROBASE-ORG";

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
    /// The settings of the supervisor, by key: above each other layer of the org.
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
    /// `stopping`, `shard_level_key`, `listener_in_shard`, `prebuilt_required`, `private_target`, `invalid_config` or
    /// `open_failed`.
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
