//! The streams of a remote command. The command writes them itself, so that a long result streams; a test gives its
//! own buffers.

use std::io::{Read, Write};

/// The standard streams of one run of a remote command.
pub struct Io {
    /// The result only: one JSON document with `--json`, the lines of a stream with `--ndjson`.
    pub stdout: Box<dyn Write + Send>,
    /// Notes, warnings, progress and the text of an error.
    pub stderr: Box<dyn Write + Send>,
    /// The input of `--token-stdin`, `--password-stdin` and `@-`. The client never asks a question on it.
    pub stdin: Box<dyn Read + Send>,
}

impl Io {
    /// The streams of this process.
    #[must_use]
    pub fn process() -> Io {
        Io { stdout: Box::new(std::io::stdout()), stderr: Box::new(std::io::stderr()), stdin: Box::new(std::io::stdin()) }
    }
}
