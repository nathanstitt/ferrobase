//! The one reader of the command lines of the mail front: the plain dialog of a `submission` port and the MX front
//! (plan 9-3, Tasks 7 and 8; checklist 9 and 17).
//!
//! The STARTTLS boundary lives here: the reader takes one byte at a time from the stream, so it never takes a byte past
//! the LF of a line. A byte that the client sent after `STARTTLS` stays in the stream for the TLS handshake (which fails
//! on it), never in the session after it. Bytes that a read of the data of a message took after its end are given back
//! ([`LineReader::give_back`]) and read first; a caller starts TLS only when [`LineReader::is_empty`] is true.
//!
//! Each byte costs O(1): the held bytes are read with an index, and are never moved.
use tokio::io::{AsyncRead, AsyncReadExt as _};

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

    /// The next byte: a held one, else one byte from `io` (never more).
    async fn byte<I: AsyncRead + Unpin + ?Sized>(&mut self, io: &mut I) -> Option<u8> {
        if let Some(&byte) = self.held.get(self.at) {
            self.at += 1;
            return Some(byte);
        }
        let mut byte = [0_u8; 1];
        matches!(io.read(&mut byte).await, Ok(1)).then_some(byte[0])
    }

    /// One line of at most `max` bytes with its LF; the LF and a CR before it are cut. A line of more than `max` bytes
    /// gives [`Line::TooLong`] after at most `drain` more bytes, up to an LF, were read and dropped.
    pub(super) async fn line<I: AsyncRead + Unpin + ?Sized>(&mut self, io: &mut I, max: usize, drain: usize) -> Line {
        let mut line = Vec::with_capacity(64);
        loop {
            let Some(byte) = self.byte(io).await else { return Line::Ended };
            line.push(byte);
            if byte == b'\n' {
                break;
            }
            if line.len() >= max {
                for _ in 0..drain {
                    if self.byte(io).await.is_none_or(|byte| byte == b'\n') {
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
    use super::{Line, LineReader};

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
