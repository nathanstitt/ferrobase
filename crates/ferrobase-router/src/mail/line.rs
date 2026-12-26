//! The one reader of the command lines of the mail front: the plain dialog of a `submission` port and the MX front
//! (plan 9-3, Tasks 7 and 8; checklist 9 and 17).
//!
//! The STARTTLS boundary lives here: on a plain connection the reader never takes a byte past the LF of a line. It looks
//! at the bytes that wait ([`Peek`]) and reads up to that LF with one read, or byte by byte when the stream cannot show
//! them. A byte that the client sent after `STARTTLS` stays in the stream for the TLS handshake (which fails on it),
//! never in the session after it. Past the handshake there is no boundary, and a read takes what waits. Bytes that a read
//! of the data of a message took after its end are given back ([`LineReader::give_back`]) and read first; a caller
//! starts TLS only when [`LineReader::is_empty`] is true.
//!
//! Each byte costs O(1): the held bytes are read with an index, and are never moved.
use std::{
    io,
    task::{Context, Poll},
};

use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, DuplexStream, ReadBuf},
    net::TcpStream,
};
use tokio_rustls::server::TlsStream;

/// A stream of the mail front, which can show the bytes that wait with no take of them: the reader of the command lines
/// then reads a plain line with one read, and takes no byte past it.
pub trait Peek: AsyncRead + Unpin {
    /// Reads into `buffer` the bytes that wait, and takes none of them; `None` when the stream cannot show them.
    fn poll_peek(&mut self, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Option<Poll<io::Result<usize>>>;
}

impl Peek for TcpStream {
    fn poll_peek(&mut self, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Option<Poll<io::Result<usize>>> {
        Some(TcpStream::poll_peek(self, context, buffer))
    }
}

/// An in-memory pipe shows no byte: its plain lines are read byte by byte.
impl Peek for DuplexStream {
    fn poll_peek(&mut self, _context: &mut Context<'_>, _buffer: &mut ReadBuf<'_>) -> Option<Poll<io::Result<usize>>> {
        None
    }
}

impl Peek for &[u8] {
    fn poll_peek(&mut self, _context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Option<Poll<io::Result<usize>>> {
        let count = self.len().min(buffer.remaining());
        buffer.put_slice(&self[..count]);
        Some(Poll::Ready(Ok(count)))
    }
}

impl<T: Peek + ?Sized> Peek for Box<T> {
    fn poll_peek(&mut self, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Option<Poll<io::Result<usize>>> {
        (**self).poll_peek(context, buffer)
    }
}

/// Past a TLS handshake there is no boundary to keep, so no byte is shown.
impl<S: AsyncRead + AsyncWrite + Unpin> Peek for TlsStream<S> {
    fn poll_peek(&mut self, _context: &mut Context<'_>, _buffer: &mut ReadBuf<'_>) -> Option<Poll<io::Result<usize>>> {
        None
    }
}

/// The most bytes that one read past a TLS handshake takes.
const BUFFER: usize = 4096;

/// The count of the bytes that wait up to their first LF, with that LF, at most `most`: the count of a read that takes
/// no byte past a line. 1 when the stream cannot show its bytes, and at its end or error (the read then says which).
async fn up_to_line_end<I: Peek + ?Sized>(io: &mut I, most: usize) -> usize {
    let mut shown = [0_u8; 1024];
    let most = most.min(shown.len());
    let Some(shown) = shown.get_mut(..most) else { return 1 };
    let mut buffer = ReadBuf::new(shown);
    let peeked = std::future::poll_fn(|context| match io.poll_peek(context, &mut buffer) {
        Some(poll) => poll.map(Some),
        None => Poll::Ready(None),
    })
    .await;
    match peeked {
        Some(Ok(count)) if count > 0 => buffer.filled().iter().position(|byte| *byte == b'\n').map_or(count, |at| at + 1),
        _ => 1,
    }
}

/// One command line.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Line {
    /// The text, with no CRLF (or LF).
    Text(Vec<u8>),
    /// More than the longest line with no LF.
    TooLong,
    /// The end of the connection, or a read error.
    Ended,
}

/// The reader of the lines of one connection.
#[derive(Debug, Default)]
pub(super) struct LineReader {
    /// Bytes given back, read before the stream.
    held: Vec<u8>,
    /// The index of the next byte of `held` to read.
    at: usize,
}

impl LineReader {
    /// Gives back `bytes` that a read took past the end of the data: the next lines read them first.
    pub(super) fn give_back(&mut self, bytes: &[u8]) {
        if self.is_empty() {
            self.held.clear();
            self.at = 0;
        }
        self.held.extend_from_slice(bytes);
    }

    /// True when no byte that was given back waits to be read.
    pub(super) fn is_empty(&self) -> bool {
        self.at >= self.held.len()
    }

    /// The bytes that were given back and not read yet (the reader is then empty).
    pub(super) fn take_held(&mut self) -> Vec<u8> {
        let rest = self.held.get(self.at..).unwrap_or_default().to_vec();
        self.held.clear();
        self.at = 0;
        rest
    }

    /// The next byte: a held one, else the first of one read of `io`. Past a TLS handshake (`past_tls`) the read takes
    /// what waits, at most [`BUFFER`] bytes. Else it takes at most `most` bytes, and none past the first LF.
    async fn byte<I: Peek + ?Sized>(&mut self, io: &mut I, most: usize, past_tls: bool) -> Option<u8> {
        if self.is_empty() {
            let wanted = if past_tls { BUFFER } else { up_to_line_end(io, most).await };
            // Into a buffer of its own: a read that is dropped leaves no byte in `held`.
            let mut read = vec![0_u8; wanted];
            let count = io.read(&mut read).await.unwrap_or(0);
            read.truncate(count);
            (self.held, self.at) = (read, 0);
        }
        let byte = self.held.get(self.at).copied()?;
        self.at += 1;
        Some(byte)
    }

    /// One line of a plain connection, of at most `max` bytes with its LF; the LF and a CR before it are cut. No byte
    /// past the LF leaves the stream. A line of more than `max` bytes gives [`Line::TooLong`] after at most `drain`
    /// more bytes, up to an LF, were read and dropped.
    pub(super) async fn line<I: Peek + ?Sized>(&mut self, io: &mut I, max: usize, drain: usize) -> Line {
        self.read_line(io, max, drain, false).await
    }

    /// [`LineReader::line`] for a connection past its TLS handshake, where a read can take the lines after this one.
    pub(super) async fn line_past_tls<I: Peek + ?Sized>(&mut self, io: &mut I, max: usize, drain: usize) -> Line {
        self.read_line(io, max, drain, true).await
    }

    async fn read_line<I: Peek + ?Sized>(&mut self, io: &mut I, max: usize, drain: usize, past_tls: bool) -> Line {
        let mut line = Vec::with_capacity(64);
        loop {
            let most = max.saturating_sub(line.len()).max(1);
            let Some(byte) = self.byte(io, most, past_tls).await else { return Line::Ended };
            line.push(byte);
            if byte == b'\n' {
                break;
            }
            if line.len() >= max {
                for dropped in 0..drain {
                    if self.byte(io, drain - dropped, past_tls).await.is_none_or(|byte| byte == b'\n') {
                        break;
                    }
                }
                return Line::TooLong;
            }
        }
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Line::Text(line)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };

    use tokio::io::ReadBuf;

    use super::{Line, LineReader, Peek};

    /// 64 KiB of pipelined commands given back are read in order, with no move of the held bytes (each byte is O(1)),
    /// and then the stream is read.
    #[tokio::test]
    async fn held_bytes_are_read_in_order_and_never_moved() {
        let count = 64 * 1024 / 6;
        let held = b"NOOP\r\n".repeat(count);
        let mut reader = LineReader::default();
        reader.give_back(&held);
        let mut stream: &[u8] = b"QUIT\r\n";
        for index in 0..count {
            assert_eq!(reader.line(&mut stream, 1000, 0).await, Line::Text(b"NOOP".to_vec()), "line {index}");
            assert_eq!(reader.held.len(), held.len(), "line {index}: the held bytes did not move");
            assert_eq!(reader.at, (index + 1) * 6);
        }
        assert!(reader.is_empty());
        assert_eq!(reader.line(&mut stream, 1000, 0).await, Line::Text(b"QUIT".to_vec()), "then the stream");
        assert_eq!(reader.line(&mut stream, 1000, 0).await, Line::Ended);
    }

    /// The reader takes no byte past the LF of a line: the bytes after `STARTTLS` stay in the stream.
    #[tokio::test]
    async fn no_byte_past_the_line() {
        let mut stream: &[u8] = b"STARTTLS\r\nMAIL FROM:<x@y.example>\r\n";
        let mut reader = LineReader::default();
        assert_eq!(reader.line(&mut stream, 1000, 0).await, Line::Text(b"STARTTLS".to_vec()));
        assert_eq!(stream, b"MAIL FROM:<x@y.example>\r\n");
        assert!(reader.is_empty());
    }

    /// A line over the limit: with no drain the rest stays in the stream; with a drain the rest of the line is dropped.
    #[tokio::test]
    async fn a_long_line() {
        let mut stream: &[u8] = b"abcdef\r\nNOOP\r\n";
        assert_eq!(LineReader::default().line(&mut stream, 4, 0).await, Line::TooLong);
        assert_eq!(stream, b"ef\r\nNOOP\r\n");
        let mut stream: &[u8] = b"abcdef\r\nNOOP\r\n";
        assert_eq!(LineReader::default().line(&mut stream, 4, 100).await, Line::TooLong);
        assert_eq!(stream, b"NOOP\r\n");
        let mut stream: &[u8] = b"abc\r\n";
        assert_eq!(LineReader::default().line(&mut stream, 5, 0).await, Line::Text(b"abc".to_vec()), "the twin");
    }

    /// A stream that counts its reads and can show the bytes that wait.
    struct Counted<'a> {
        bytes: &'a [u8],
        reads: usize,
    }

    impl tokio::io::AsyncRead for Counted<'_> {
        fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
            self.reads += 1;
            Pin::new(&mut self.bytes).poll_read(context, buffer)
        }
    }

    impl Peek for Counted<'_> {
        fn poll_peek(&mut self, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Option<Poll<std::io::Result<usize>>> {
            self.bytes.poll_peek(context, buffer)
        }
    }

    /// A plain line costs one read, and the read ends at its LF; past a TLS handshake there is no boundary, and one
    /// read takes many lines.
    #[tokio::test]
    async fn a_line_costs_at_most_one_read() {
        let mut stream = Counted { bytes: b"NOOP\r\nSTARTTLS\r\nrest", reads: 0 };
        let mut reader = LineReader::default();
        assert_eq!(reader.line(&mut stream, 1000, 0).await, Line::Text(b"NOOP".to_vec()));
        assert_eq!(reader.line(&mut stream, 1000, 0).await, Line::Text(b"STARTTLS".to_vec()));
        assert_eq!((stream.reads, stream.bytes), (2, &b"rest"[..]), "plain: one read for each line, none past it");
        assert!(reader.is_empty());

        let mut stream = Counted { bytes: b"NOOP\r\nRSET\r\nQUIT\r\n", reads: 0 };
        let mut reader = LineReader::default();
        for want in ["NOOP", "RSET", "QUIT"] {
            assert_eq!(reader.line_past_tls(&mut stream, 1000, 0).await, Line::Text(want.into()));
        }
        assert_eq!(stream.reads, 1, "buffered: one read for the three lines");
    }

    /// Bytes given back are taken whole by [`LineReader::take_held`] after a part was read.
    #[tokio::test]
    async fn take_held_gives_the_rest() {
        let mut reader = LineReader::default();
        reader.give_back(b"NOOP\r\nrest");
        let mut stream: &[u8] = b"";
        assert_eq!(reader.line(&mut stream, 1000, 0).await, Line::Text(b"NOOP".to_vec()));
        assert_eq!(reader.take_held(), b"rest");
        assert!(reader.is_empty());
    }
}
