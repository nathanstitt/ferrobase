//! The output of a child (plan 9-2, rulings 16 and 39): the lines of its stdout and its stderr, with at most
//! [`MAX_LINE`] bytes for each line (the rest of a longer line is read and dropped, so the child never blocks on a full
//! pipe) and at most [`LINES_PER_SECOND`] lines a second for each child (more are counted and dropped, and a
//! [`ChildLine::Dropped`] with the count goes once a second and at the end). The process that holds the pipes applies
//! these limits with this one module: the helper in `Helper` mode, the router in `Direct` mode.
use std::{sync::Arc, time::Duration};

use ferrobase_sync::time::Timer;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncRead, BufReader},
    sync::mpsc,
};

/// The most bytes of one line: a longer line is cut. The JSON form of the text of a line is at most this long too, so a
/// `Line` frame of the helper fits its limit.
pub const MAX_LINE: usize = 1 << 20;

/// The most lines a second of one child; more are dropped and counted.
pub const LINES_PER_SECOND: u32 = 200;

/// The period of a [`ChildLine::Dropped`].
pub const DROPPED_PERIOD: Duration = Duration::from_secs(1);

/// The stream of a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Stream {
    /// stdout.
    Stdout,
    /// stderr.
    Stderr,
}

/// An output event of a child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildLine {
    /// One line, with no line end, as UTF-8 with lossy conversion.
    Line {
        /// The stream.
        stream: Stream,
        /// The text.
        text: String,
    },
    /// Lines that the limit dropped since the last count.
    Dropped {
        /// The count.
        count: u64,
    },
}

/// The limit of lines a second of one child, on the timer's clock.
#[derive(Debug, Clone, Default)]
pub struct LineLimiter {
    window: i64,
    count: u32,
    dropped: u64,
}

impl LineLimiter {
    /// A limiter with no line yet.
    #[must_use]
    pub fn new() -> LineLimiter {
        LineLimiter::default()
    }

    /// True when a line at `now_ms` may pass; false when it is dropped (and counted).
    pub fn admit(&mut self, now_ms: i64) -> bool {
        let window = now_ms.div_euclid(1000);
        if window != self.window {
            self.window = window;
            self.count = 0;
        }
        if self.count >= LINES_PER_SECOND {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        self.count += 1;
        true
    }

    /// Counts a line that was dropped for another cause (a full channel).
    pub fn drop_one(&mut self) {
        self.dropped = self.dropped.saturating_add(1);
    }

    /// The count of dropped lines since the last call, when it is above 0.
    pub fn take_dropped(&mut self) -> Option<u64> {
        let count = std::mem::take(&mut self.dropped);
        (count > 0).then_some(count)
    }
}

/// The text of the bytes of a line: UTF-8 with lossy conversion, cut so that its JSON form has at most [`MAX_LINE`]
/// bytes (a byte that is not UTF-8 becomes 3 bytes, a control character up to 6).
#[must_use]
pub fn text_of(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut size = 0usize;
    let mut end = text.len();
    for (index, c) in text.char_indices() {
        let width = match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            c if c.is_control() && u32::from(c) < 0x20 => 6,
            c => c.len_utf8(),
        };
        if size + width > MAX_LINE {
            end = index;
            break;
        }
        size += width;
    }
    text.get(..end).unwrap_or_default().to_string()
}

/// Reads one line of at most [`MAX_LINE`] bytes into `line` (with no line end); the rest of a longer line is read and
/// dropped. False at the end of the stream with no byte.
async fn read_line<R: AsyncRead + Unpin>(reader: &mut BufReader<R>, line: &mut Vec<u8>) -> std::io::Result<bool> {
    line.clear();
    let mut got = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(got);
        }
        got = true;
        let (taken, done) = match available.iter().position(|byte| *byte == b'\n') {
            Some(at) => (at, true),
            None => (available.len(), false),
        };
        let room = MAX_LINE.saturating_sub(line.len());
        line.extend_from_slice(available.get(..taken.min(room)).unwrap_or_default());
        reader.consume(if done { taken + 1 } else { taken });
        if done {
            return Ok(true);
        }
    }
}

/// Reads the lines of `pipe` and sends each with its stream to `out`, until the end of the stream.
async fn read_lines<R: AsyncRead + Unpin>(pipe: R, stream: Stream, out: mpsc::Sender<(Stream, Vec<u8>)>) {
    let mut reader = BufReader::new(pipe);
    let mut line = Vec::new();
    while let Ok(true) = read_line(&mut reader, &mut line).await {
        if out.send((stream, std::mem::take(&mut line))).await.is_err() {
            return;
        }
    }
}

/// Relays the lines of `stdout` and `stderr` to `out` with the limits of this module, until both streams end; then
/// sends the last count of dropped lines. A line that `out` has no room for is dropped and counted, so the pipes never
/// wait for the reader of `out`.
pub async fn relay<O, E>(stdout: O, stderr: E, out: mpsc::Sender<ChildLine>, timer: Arc<dyn Timer>)
where
    O: AsyncRead + Unpin + Send + 'static,
    E: AsyncRead + Unpin + Send + 'static,
{
    let (lines_tx, mut lines) = mpsc::channel(64);
    let readers = [
        ferrobase_spawn::spawn(read_lines(stdout, Stream::Stdout, lines_tx.clone())),
        ferrobase_spawn::spawn(read_lines(stderr, Stream::Stderr, lines_tx)),
    ];
    let mut limiter = LineLimiter::new();
    let mut tick = timer.sleep(DROPPED_PERIOD);
    loop {
        tokio::select! {
            next = lines.recv() => {
                let Some((stream, bytes)) = next else { break };
                if limiter.admit(timer.now_ms()) && out.try_send(ChildLine::Line { stream, text: text_of(&bytes) }).is_err() {
                    limiter.drop_one();
                }
            }
            () = &mut tick => {
                if let Some(count) = limiter.take_dropped() {
                    let _ = out.try_send(ChildLine::Dropped { count });
                }
                tick = timer.sleep(DROPPED_PERIOD);
            }
        }
    }
    for reader in readers {
        let _ = reader.await;
    }
    if let Some(count) = limiter.take_dropped() {
        let _ = out.send(ChildLine::Dropped { count }).await;
    }
}
