//! The capture transport (ruling 11): one JSON line for each device of each send, and the last `KEPT` in memory.
use std::collections::VecDeque;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The name of the capture file in the data directory.
pub const CAPTURE_FILE: &str = "captured-push.jsonl";
/// How many pushes stay in memory.
pub const KEPT: usize = 100;

/// One captured push: one device of one send (ruling 11). It holds no device token.
///
/// `Debug` shows the time, the device and the platform: the payload holds the title, the body and the data values.
#[derive(Clone, PartialEq, serde::Serialize)]
pub struct CapturedPush {
    /// The time of the send, on the clock of the database (milliseconds).
    pub at: i64,
    /// The id of the device.
    pub device: String,
    /// The id of the user of the device.
    pub user: String,
    /// `ios` or `android`.
    pub platform: &'static str,
    /// `production` or `sandbox`.
    pub environment: &'static str,
    /// The bundle id or the package name of the app.
    pub bundle: String,
    /// iOS: `{headers, body}`. Android: the FCM `message` with no `token`.
    pub payload: serde_json::Value,
}

impl fmt::Debug for CapturedPush {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapturedPush")
            .field("at", &self.at)
            .field("device", &self.device)
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

/// The capture file and the last [`KEPT`] pushes in memory.
pub struct Capture {
    path: PathBuf,
    cap: u64,
    active: Mutex<Active>,
    kept: Mutex<VecDeque<CapturedPush>>,
}

/// The open file and its size.
struct Active {
    file: File,
    size: u64,
}

/// The most bytes of the capture file; a line that would pass it moves the file to `<name>.1` first.
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// The file, made with mode 0600, without a link, and only when it is a regular file. The mode of `open` applies only
/// to a new file, so an old file is set too. `O_NONBLOCK` keeps the open of a FIFO from waiting for a reader. The
/// device tokens are not in a line, but the titles and bodies are.
#[cfg(unix)]
fn open_private(path: &Path) -> std::io::Result<Active> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let flags = nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK;
    let file = OpenOptions::new().create(true).append(true).mode(0o600).custom_flags(flags.bits()).open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::other("the capture path is not a regular file"));
    }
    // A hard link would give a file outside the data directory the new mode and the lines.
    if std::os::unix::fs::MetadataExt::nlink(&metadata) != 1 {
        return Err(std::io::Error::other("the capture file has more than one link"));
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(Active { file, size: metadata.len() })
}

#[cfg(not(unix))]
fn open_private(path: &Path) -> std::io::Result<Active> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::other("the capture path is not a regular file"));
    }
    Ok(Active { file, size: metadata.len() })
}

impl fmt::Debug for Capture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Capture").field("path", &self.path).finish_non_exhaustive()
    }
}

impl Capture {
    /// Opens `<data>/captured-push.jsonl` (mode 0600, no link) and logs one warning.
    ///
    /// # Errors
    /// The error of the open: a link or another file that is not regular at the path, or a file whose mode cannot be
    /// set.
    pub fn open(data: &Path) -> std::io::Result<Capture> {
        Capture::open_capped(data, MAX_FILE_BYTES)
    }

    fn open_capped(data: &Path, cap: u64) -> std::io::Result<Capture> {
        let path = data.join(CAPTURE_FILE);
        let active = open_private(&path)?;
        tracing::warn!(file = %path.display(), "push is captured, not sent: each push goes to this file");
        Ok(Capture { path, cap, active: Mutex::new(active), kept: Mutex::new(VecDeque::with_capacity(KEPT)) })
    }

    /// Like [`Capture::open`], with a smaller cap on the size of the file.
    ///
    /// # Errors
    /// The same as [`Capture::open`].
    #[cfg(feature = "test-support")]
    pub fn open_with_cap(data: &Path, cap: u64) -> std::io::Result<Capture> {
        Capture::open_capped(data, cap)
    }

    /// Appends one JSON line to the file, then puts `push` in the ring (the oldest goes at `KEPT`).
    ///
    /// # Errors
    /// The error of the write or of the move of a full file; the ring keeps nothing of a push that was not written.
    /// A line goes in with one `write_all`. When the file would pass the cap, it moves to `<name>.1` (an old `.1` is
    /// replaced) and a new file (mode 0600) starts.
    pub fn write(&self, push: CapturedPush) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(&push).map_err(std::io::Error::other)?;
        line.push(b'\n');
        let length = u64::try_from(line.len()).unwrap_or(u64::MAX);
        let mut active = self.active.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if active.size > 0 && active.size.saturating_add(length) > self.cap {
            let mut old = self.path.clone().into_os_string();
            old.push(".1");
            std::fs::rename(&self.path, &old)?;
            *active = open_private(&self.path)?;
        }
        active.file.write_all(&line)?;
        active.size = active.size.saturating_add(length);
        let mut kept = self.kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if kept.len() == KEPT {
            kept.pop_front();
        }
        kept.push_back(push);
        Ok(())
    }

    /// The last pushes, the oldest first.
    #[must_use]
    pub fn last(&self) -> Vec<CapturedPush> {
        self.kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().cloned().collect()
    }

    /// The path of the capture file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}
