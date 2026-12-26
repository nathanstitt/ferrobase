//! The wire protocol of the root helper (plan 9-2, ruling 37): each frame is a 4-byte big-endian length, then one JSON
//! object. A frame from the router is at most [`MAX_ROUTER_FRAME`] bytes, a frame from the helper at most
//! [`MAX_HELPER_FRAME`]. A longer length is not read. The helper gives the body of a frame [`BODY_TIME`] on its timer.
use std::{fmt, io, time::Duration};

use ferrobase_sync::time::Timer;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use crate::{
    binaries::BinaryHash,
    build_key::{BuildKey, BuildName},
    child::Sig,
    forms::SpawnForm,
    lines::Stream,
    privileged::{Code, IoCause},
    uids::{GivePlan, GiveTarget, Owner},
};

/// The largest frame from the router: 64 KiB.
pub const MAX_ROUTER_FRAME: usize = 64 * 1024;

/// The largest frame from the helper: one output line of 1 MiB and its envelope.
pub const MAX_HELPER_FRAME: usize = (1 << 20) + 4096;

/// The time that the helper gives the rest of a frame after its first byte. The router gives the rest of an answer
/// the same time, and marks the helper lost when no frame comes for this time while a request waits (R-final-HB).
pub const BODY_TIME: Duration = Duration::from_secs(30);

/// The time between two [`Answer::Progress`] frames while the helper works on a request of a control connection
/// (ruling R-final-HB).
pub const PROGRESS_EVERY: Duration = Duration::from_secs(5);

/// A request of the router: the closed list of ruling 38. An unknown op or field, or a wrong type, does not parse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Request {
    /// The first frame of a control connection: it starts the session.
    Hello {},
    /// Gives a directory to an owner.
    Give {
        /// The target.
        target: GiveTarget,
        /// The owner.
        to: Owner,
    },
    /// Sends a signal to a child of the session.
    Signal {
        /// The child id.
        child: u64,
        /// The signal.
        sig: Sig,
    },
    /// Makes `builds/tmp-<n>/` of a slot.
    MakeBuildDir {
        /// The build number.
        n: u32,
        /// The slot.
        slot: u32,
    },
    /// Seals the output `builds/tmp-<n>/out/`.
    SealBuild {
        /// The build number.
        n: u32,
        /// `builds.maxMb`: the largest sum of the file sizes of the tree, in MiB.
        max_mb: u64,
    },
    /// Deletes a build.
    DeleteBuild {
        /// The build.
        name: BuildName,
    },
    /// Lists `builds/`.
    ListBuilds {},
    /// Lists the binaries of `bin/` that pass their checks (plan 9-3, ruling 32).
    ListBinaries {},
    /// The first frame of a child connection: starts one child.
    Spawn {
        /// The session of the `Hello`.
        session: u64,
        /// The form.
        form: SpawnForm,
    },
}

impl Request {
    /// The name of the op, for a log line.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Request::Hello {} => "hello",
            Request::Give { .. } => "give",
            Request::Signal { .. } => "signal",
            Request::MakeBuildDir { .. } => "makeBuildDir",
            Request::SealBuild { .. } => "sealBuild",
            Request::DeleteBuild { .. } => "deleteBuild",
            Request::ListBuilds {} => "listBuilds",
            Request::ListBinaries {} => "listBinaries",
            Request::Spawn { .. } => "spawn",
        }
    }
}

/// An answer of the helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Answer {
    /// The answer of `Hello` (ruling 37).
    Hello {
        /// The session id.
        session: u64,
        /// `--uid-base`.
        uid_base: u32,
        /// `--uid-range`.
        uid_range: u32,
        /// `--router-uid`.
        router_uid: u32,
        /// `--router-gid`.
        router_gid: u32,
        /// The SHA-256 of `--ferrobase-bin`.
        binary_sha256: String,
        /// `--cgroup-root`.
        cgroup_root: Option<String>,
        /// The pids that the reap before this answer killed (ruling 46).
        reaped: Vec<u32>,
    },
    /// The answer of `Give`.
    Given {
        /// The plan that was applied.
        plan: GivePlan,
    },
    /// The answer of `Signal`, `MakeBuildDir` and `DeleteBuild`.
    Done {},
    /// The answer of `SealBuild`.
    Sealed {
        /// The key.
        key: BuildKey,
        /// The build id.
        build_id: String,
        /// The inputs.
        inputs: Value,
    },
    /// The answer of `ListBinaries`: at most 64 names.
    Binaries {
        /// The hashes.
        names: Vec<BinaryHash>,
    },
    /// The answer of `ListBuilds`.
    Builds {
        /// The names.
        names: Vec<BuildName>,
    },
    /// The first answer of `Spawn`: the child started (and is in its cgroup).
    Spawned {
        /// The child id.
        child: u64,
        /// The pid.
        pid: u32,
    },
    /// One line of the output of the child.
    Line {
        /// The stream.
        stream: Stream,
        /// The text.
        text: String,
    },
    /// The count of lines that the limits dropped.
    Dropped {
        /// The count.
        count: u64,
    },
    /// The last frame of a child connection.
    Exited {
        /// The exit code.
        code: Option<i32>,
        /// The signal.
        signal: Option<i32>,
    },
    /// A refusal.
    Error {
        /// The code.
        code: Code,
        /// The cause of an `io` refusal (the root-run fix): its step and its error number, never a path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<IoCause>,
    },
    /// The helper still works on the request of a control connection (ruling R-final-HB): it sends one every
    /// [`PROGRESS_EVERY`] until the answer. It is never the answer itself.
    Progress {},
}

impl Answer {
    /// The name of the answer.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Answer::Hello { .. } => "hello",
            Answer::Given { .. } => "given",
            Answer::Done {} => "done",
            Answer::Sealed { .. } => "sealed",
            Answer::Builds { .. } => "builds",
            Answer::Binaries { .. } => "binaries",
            Answer::Spawned { .. } => "spawned",
            Answer::Line { .. } => "line",
            Answer::Dropped { .. } => "dropped",
            Answer::Exited { .. } => "exited",
            Answer::Error { .. } => "error",
            Answer::Progress {} => "progress",
        }
    }
}

/// An error of a frame read.
#[derive(Debug)]
pub enum ReadError {
    /// The connection ended before the first byte of a frame.
    Closed,
    /// The length is above the limit: no byte of the body was read.
    TooLong(u32),
    /// The rest of the frame did not come in [`BODY_TIME`].
    Timeout,
    /// An error of the connection, or an end in the middle of a frame.
    Io(io::Error),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::Closed => f.write_str("the connection closed"),
            ReadError::TooLong(length) => write!(f, "a frame of {length} bytes is over the limit"),
            ReadError::Timeout => f.write_str("the frame did not come whole in time"),
            ReadError::Io(error) => write!(f, "{error}"),
        }
    }
}

/// Writes `value` as one frame of at most `max` bytes.
///
/// # Errors
///
/// `InvalidData` for a value whose JSON is longer than `max`; the error of the connection.
pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(writer: &mut W, value: &T, max: usize) -> io::Result<()> {
    let body = serde_json::to_vec(value).map_err(io::Error::other)?;
    if body.len() > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "a frame over its limit"));
    }
    let length = u32::try_from(body.len()).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a frame over its limit"))?;
    let mut frame = Vec::with_capacity(body.len() + 4);
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(&body);
    writer.write_all(&frame).await?;
    writer.flush().await
}

/// Reads the rest of a frame whose first byte is `first`.
async fn rest<R: AsyncRead + Unpin>(reader: &mut R, first: u8, max: usize) -> Result<Vec<u8>, ReadError> {
    let mut head = [first, 0, 0, 0];
    reader.read_exact(head.get_mut(1..).unwrap_or_default()).await.map_err(ReadError::Io)?;
    let length = u32::from_be_bytes(head);
    let size = usize::try_from(length).unwrap_or(usize::MAX);
    if size > max {
        return Err(ReadError::TooLong(length));
    }
    let mut body = vec![0u8; size];
    reader.read_exact(&mut body).await.map_err(ReadError::Io)?;
    Ok(body)
}

/// Reads one frame of at most `max` bytes. The wait for its first byte has no limit; with a `timer`, the rest must come
/// in [`BODY_TIME`] on it.
///
/// # Errors
///
/// A [`ReadError`].
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R, max: usize, timer: Option<&dyn Timer>) -> Result<Vec<u8>, ReadError> {
    let mut first = [0u8; 1];
    match reader.read(&mut first).await {
        Ok(0) => return Err(ReadError::Closed),
        Ok(_) => {}
        Err(error) => return Err(ReadError::Io(error)),
    }
    match timer {
        Some(timer) => read_frame_rest(reader, first[0], max, timer).await,
        None => rest(reader, first[0], max).await,
    }
}

/// Reads the rest of a frame of at most `max` bytes whose first byte `first` the caller read: it must come in
/// [`BODY_TIME`] on `timer`.
///
/// # Errors
///
/// A [`ReadError`]; [`ReadError::Timeout`] at the bound.
pub async fn read_frame_rest<R: AsyncRead + Unpin>(reader: &mut R, first: u8, max: usize, timer: &dyn Timer) -> Result<Vec<u8>, ReadError> {
    let limit = timer.sleep(BODY_TIME);
    tokio::select! {
        body = rest(reader, first, max) => body,
        () = limit => Err(ReadError::Timeout),
    }
}
