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
    file: Mutex<File>,
    kept: Mutex<VecDeque<CapturedPush>>,
}

/// The file, made with mode 0600 and without a link. The mode of `open` applies only to a new file, so an old file
/// is set too. The device tokens are not in a line, but the titles and bodies are.
#[cfg(unix)]
fn open_private(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let file = OpenOptions::new().create(true).append(true).mode(0o600).custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits()).open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

#[cfg(not(unix))]
fn open_private(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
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
    /// The error of the open: a link at the path, or a file whose mode cannot be set.
    pub fn open(data: &Path) -> std::io::Result<Capture> {
        let path = data.join(CAPTURE_FILE);
        let file = open_private(&path)?;
        tracing::warn!(file = %path.display(), "push is captured, not sent: each push goes to this file");
        Ok(Capture { path, file: Mutex::new(file), kept: Mutex::new(VecDeque::with_capacity(KEPT)) })
    }

    /// Appends one JSON line to the file, then puts `push` in the ring (the oldest goes at `KEPT`).
    ///
    /// # Errors
    /// The error of the write; the ring keeps nothing of a push that was not written.
    pub fn write(&self, push: CapturedPush) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(&push).map_err(std::io::Error::other)?;
        line.push(b'\n');
        let mut file = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        file.write_all(&line)?;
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
