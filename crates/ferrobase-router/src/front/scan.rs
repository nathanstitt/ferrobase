//! The scan of each request head on the wire (plan 9-2, ruling 14; checklist 13).
//!
//! hyper reads a request with both `Content-Length` and `Transfer-Encoding` as chunked, removes `Content-Length`, and
//! closes the connection after the answer: the request reaches the router with no sign of the second length. Ruling 14
//! refuses such a request with 400, so the front reads the bytes of the connection a second time, below hyper: this
//! scan finds each request head and its framing, and gives one [`Verdict`] for each head, in order. The service takes
//! one verdict for each request that hyper gives it.
//!
//! The scan follows the framing of each body (`Content-Length`, or chunked with its trailers) to find the next head. A
//! byte that it cannot place makes it [`Verdict::Lost`]: each later request of the connection gets 400 and the
//! connection closes, so a request that the two readers could read two ways never passes. After an upgrade the bytes
//! are not HTTP: the service stops the scan.
use std::{
    collections::VecDeque,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The longest line of a head that the scan holds: the read buffer of hyper (`8192 + 4096 * 100`); hyper refuses a
/// longer head.
const MAX_LINE: usize = 8192 + 4096 * 100;

/// The verdict of the scan for one request head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// One framing at most.
    Clean,
    /// `Content-Length` with `Transfer-Encoding`: 400.
    TwoLengths,
    /// The scan could not place the bytes: 400.
    Lost,
}

/// Where the scan is in the bytes of the connection.
#[derive(Debug)]
enum Phase {
    /// In a head: the current line, and what the lines before it gave.
    Head(Head),
    /// In a body of a known length: the bytes left.
    Body(u64),
    /// In the size line of a chunk: the size so far, whether a digit came, whether the extension started.
    ChunkSize { size: u64, digit: bool, extension: bool },
    /// After the `\r` of a size line.
    ChunkSizeLf(u64),
    /// In the data of a chunk: the bytes left.
    ChunkData(u64),
    /// After the data of a chunk: the `\r`.
    ChunkDataCr,
    /// After the `\r` of the data of a chunk.
    ChunkDataLf,
    /// In the trailers after the last chunk: the length of the current line.
    Trailer(usize),
    /// The scan stopped: no more verdicts.
    Stopped,
}

/// What the lines of a head gave so far.
#[derive(Debug, Default)]
struct Head {
    line: Vec<u8>,
    /// The request line came.
    started: bool,
    /// The values of `Content-Length`, as numbers (a bad one is `None`).
    lengths: Vec<Option<u64>>,
    /// A `Transfer-Encoding` came; the last one ends with `chunked`.
    encoding: Option<bool>,
}

/// The state of a scan, which the io and the service share.
#[derive(Debug)]
struct State {
    phase: Phase,
    verdicts: VecDeque<Verdict>,
}

/// The shared scan of one connection.
#[derive(Debug, Clone)]
pub struct Scan(Arc<Mutex<State>>);

impl Default for Scan {
    fn default() -> Scan {
        Scan(Arc::new(Mutex::new(State { phase: Phase::Head(Head::default()), verdicts: VecDeque::new() })))
    }
}

impl Scan {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The verdict of the next request head. With no verdict left (a defect, or a lost scan) the answer is
    /// [`Verdict::Lost`].
    #[must_use]
    pub fn next(&self) -> Verdict {
        let mut state = self.state();
        match state.verdicts.pop_front() {
            Some(verdict) => verdict,
            None => Verdict::Lost,
        }
    }

    /// Stops the scan: the bytes after an upgrade are not HTTP.
    pub fn stop(&self) {
        self.state().phase = Phase::Stopped;
    }

    /// Reads `bytes`, the next bytes of the connection.
    fn feed(&self, bytes: &[u8]) {
        let mut state = self.state();
        let mut at = 0;
        while at < bytes.len() {
            let phase = std::mem::replace(&mut state.phase, Phase::Stopped);
            let (next, used) = step(phase, &bytes[at..], &mut state);
            state.phase = next;
            at += used;
            if matches!(state.phase, Phase::Stopped) {
                return;
            }
        }
    }
}

/// The verdict of a complete head, and the phase after it.
fn end_of_head(head: &Head) -> (Verdict, Phase) {
    let length = match head.lengths.as_slice() {
        [] => None,
        [first, rest @ ..] => match first {
            Some(value) if rest.iter().all(|other| other == first) => Some(*value),
            // A bad length or two different ones: hyper refuses the request, and the scan stops.
            _ => return (Verdict::Lost, Phase::Stopped),
        },
    };
    match (length, head.encoding) {
        // hyper closes the connection after this request: nothing after it is read.
        (Some(_), Some(_)) => (Verdict::TwoLengths, Phase::Stopped),
        (None, Some(true)) => (Verdict::Clean, Phase::ChunkSize { size: 0, digit: false, extension: false }),
        // hyper refuses an encoding that does not end with `chunked`.
        (None, Some(false)) => (Verdict::Lost, Phase::Stopped),
        (Some(0) | None, None) => (Verdict::Clean, Phase::Head(Head::default())),
        (Some(length), None) => (Verdict::Clean, Phase::Body(length)),
    }
}

/// Reads one header line of a head into `head`. False for a line that hyper refuses (a folded line, no colon).
fn header_line(line: &[u8], head: &mut Head) -> bool {
    if line.first().is_some_and(|byte| *byte == b' ' || *byte == b'\t') {
        return false;
    }
    let Some(colon) = line.iter().position(|byte| *byte == b':') else { return false };
    let name = &line[..colon];
    let value = String::from_utf8_lossy(&line[colon + 1..]);
    let value = value.trim_matches([' ', '\t']);
    if name.eq_ignore_ascii_case(b"content-length") {
        for part in value.split(',') {
            let part = part.trim_matches([' ', '\t']);
            let number = (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())).then(|| part.parse::<u64>().ok()).flatten();
            head.lengths.push(number);
        }
    } else if name.eq_ignore_ascii_case(b"transfer-encoding") {
        let last = value.rsplit(',').next().unwrap_or("").trim_matches([' ', '\t']);
        head.encoding = Some(last.eq_ignore_ascii_case("chunked"));
    }
    true
}

/// One step of the scan in `phase` over `bytes` (not empty): the next phase and the count of bytes that it used. A
/// complete head adds its verdict to `state`.
fn step(phase: Phase, bytes: &[u8], state: &mut State) -> (Phase, usize) {
    let lost = |state: &mut State| {
        state.verdicts.push_back(Verdict::Lost);
        (Phase::Stopped, bytes.len())
    };
    match phase {
        Phase::Stopped => (Phase::Stopped, bytes.len()),
        Phase::Head(mut head) => {
            let Some(end) = bytes.iter().position(|byte| *byte == b'\n') else {
                if head.line.len() + bytes.len() > MAX_LINE {
                    return lost(state);
                }
                head.line.extend_from_slice(bytes);
                return (Phase::Head(head), bytes.len());
            };
            if head.line.len() + end > MAX_LINE {
                return lost(state);
            }
            head.line.extend_from_slice(&bytes[..end]);
            let mut line = std::mem::take(&mut head.line);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() {
                if !head.started {
                    // Empty lines before the request line are skipped, as hyper does.
                    return (Phase::Head(head), end + 1);
                }
                let (verdict, next) = end_of_head(&head);
                state.verdicts.push_back(verdict);
                return (next, end + 1);
            }
            if !head.started {
                head.started = true;
            } else if !header_line(&line, &mut head) {
                return lost(state);
            }
            (Phase::Head(head), end + 1)
        }
        Phase::Body(left) => {
            let used = usize::try_from(left).unwrap_or(usize::MAX).min(bytes.len());
            let left = left - u64::try_from(used).unwrap_or(left);
            let next = if left == 0 { Phase::Head(Head::default()) } else { Phase::Body(left) };
            (next, used)
        }
        Phase::ChunkSize { size, digit, extension } => {
            let byte = bytes[0];
            if extension {
                return match byte {
                    b'\r' => (Phase::ChunkSizeLf(size), 1),
                    b'\n' => lost(state),
                    _ => (Phase::ChunkSize { size, digit, extension }, 1),
                };
            }
            match byte {
                b'0'..=b'9' | b'a'..=b'f' | b'A'..=b'F' => {
                    let value = u64::from(char::from(byte).to_digit(16).unwrap_or(0));
                    match size.checked_mul(16).and_then(|size| size.checked_add(value)) {
                        Some(size) => (Phase::ChunkSize { size, digit: true, extension }, 1),
                        None => lost(state),
                    }
                }
                b';' | b' ' | b'\t' if digit => (Phase::ChunkSize { size, digit, extension: true }, 1),
                b'\r' if digit => (Phase::ChunkSizeLf(size), 1),
                _ => lost(state),
            }
        }
        Phase::ChunkSizeLf(size) => match (bytes[0], size) {
            (b'\n', 0) => (Phase::Trailer(0), 1),
            (b'\n', size) => (Phase::ChunkData(size), 1),
            _ => lost(state),
        },
        Phase::ChunkData(left) => {
            let used = usize::try_from(left).unwrap_or(usize::MAX).min(bytes.len());
            let left = left - u64::try_from(used).unwrap_or(left);
            let next = if left == 0 { Phase::ChunkDataCr } else { Phase::ChunkData(left) };
            (next, used)
        }
        Phase::ChunkDataCr => match bytes[0] {
            b'\r' => (Phase::ChunkDataLf, 1),
            _ => lost(state),
        },
        Phase::ChunkDataLf => match bytes[0] {
            b'\n' => (Phase::ChunkSize { size: 0, digit: false, extension: false }, 1),
            _ => lost(state),
        },
        Phase::Trailer(length) => match bytes[0] {
            b'\n' if length == 0 => (Phase::Head(Head::default()), 1),
            b'\n' => (Phase::Trailer(0), 1),
            b'\r' => (Phase::Trailer(length), 1),
            _ if length >= MAX_LINE => lost(state),
            _ => (Phase::Trailer(length + 1), 1),
        },
    }
}

/// The io of a connection, with the scan of each byte that it reads.
#[derive(Debug)]
pub struct ScanIo<T> {
    inner: T,
    scan: Scan,
}

impl<T> ScanIo<T> {
    /// `inner` with the scan `scan`.
    pub fn new(inner: T, scan: Scan) -> ScanIo<T> {
        ScanIo { inner, scan }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for ScanIo<T> {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let this = &mut *self;
        let read = Pin::new(&mut this.inner).poll_read(context, buf);
        if let Poll::Ready(Ok(())) = read {
            let filled = &buf.filled()[before..];
            if !filled.is_empty() {
                this.scan.feed(filled);
            }
        }
        read
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for ScanIo<T> {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(context, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(context, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}
