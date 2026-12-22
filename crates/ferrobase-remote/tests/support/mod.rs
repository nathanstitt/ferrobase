//! The helpers that the test files share.

use std::{
    io::Write,
    sync::{Arc, Mutex, PoisonError},
};

use ferrobase_remote::{Env, Io};

/// A temp directory with mode 0700, removed at its drop. `tempfile::tempdir()` alone does not give the mode.
pub fn private_dir() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// A writer whose bytes the test reads after the run.
#[derive(Clone, Default)]
pub struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Buffer {
    /// The bytes written so far, as text.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }
}

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A writer that refuses each write, as a stderr whose reader is gone (EPIPE).
pub struct Broken;

impl Write for Broken {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
    }
}

/// Streams with a closed stdin, a stderr that refuses each write, and the buffer of stdout.
pub fn broken_stderr() -> (Io, Buffer) {
    let stdout = Buffer::default();
    (Io { stdout: Box::new(stdout.clone()), stderr: Box::new(Broken), stdin: Box::new(std::io::empty()) }, stdout)
}

/// Streams with a closed stdin, and the buffers of stdout and stderr.
pub fn streams() -> (Io, Buffer, Buffer) {
    let (stdout, stderr) = (Buffer::default(), Buffer::default());
    let io = Io { stdout: Box::new(stdout.clone()), stderr: Box::new(stderr.clone()), stdin: Box::new(std::io::empty()) };
    (io, stdout, stderr)
}

/// The output of one run of a remote command.
pub struct Ran {
    /// The exit code.
    pub code: u8,
    /// The text of stdout.
    pub stdout: String,
    /// The text of stderr.
    pub stderr: String,
}

/// Runs `ferrobase remote <args>` with an empty environment and a closed stdin.
pub async fn run(args: &[&str]) -> Ran {
    let (io, stdout, stderr) = streams();
    let code = ferrobase_remote::run(args.iter().map(Into::into).collect(), Env::from_pairs(&[]), io).await;
    Ran { code, stdout: stdout.text(), stderr: stderr.text() }
}
