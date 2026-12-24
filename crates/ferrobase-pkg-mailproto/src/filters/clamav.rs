//! The ClamAV step of the filter chain (spec 14.1 step 2; plan mail-3 ruling 18): the clamd protocol `INSTREAM` over
//! `tcp://host:port` or `unix:/path`.
//!
//! The command is `zINSTREAM\0`, then chunks of at most [`MAX_CHUNK`] bytes (a 4-byte big-endian length and the bytes),
//! then a zero length. clamd answers one line that ends with `\0`: `stream: OK` is clean, `stream: <name> FOUND` is a
//! virus. Each other answer (for example `INSTREAM size limit exceeded`), a closed connection and a time-out of
//! `clamav.timeout` are a failure, which the chain maps with `clamav.onError`. The name of a virus is not kept and not
//! logged.

use std::path::PathBuf;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

/// The most bytes of one chunk of `INSTREAM` (ruling 18; security C26).
pub const MAX_CHUNK: usize = 64 * 1024;

/// The most bytes of the answer of clamd that the client reads.
const MAX_ANSWER: usize = 1024;

/// The command that starts a scan: `INSTREAM` with the `z` prefix, so the command and the answer end with `\0`.
pub const INSTREAM: &[u8] = b"zINSTREAM\0";

/// The address of clamd (`clamav.address`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClamdAddress {
    /// `tcp://host:port`: the text `host:port`.
    Tcp(String),
    /// `unix:/path`: the path of the socket.
    Unix(PathBuf),
}

/// The result of one scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanResult {
    /// clamd answered `stream: OK`.
    Clean,
    /// clamd answered `stream: <name> FOUND`.
    Virus,
    /// The scan failed: `connect`, `write`, `read`, `closed` (clamd closed the connection with no answer), `answer` (an
    /// answer that is not clean and not a virus) or `timeout`.
    Failed(&'static str),
}

/// The client of one clamd.
#[derive(Debug, Clone)]
pub struct Clamd {
    address: ClamdAddress,
    timeout: Duration,
}

impl Clamd {
    /// A client of `address` whose scan ends after `timeout`.
    #[must_use]
    pub fn new(address: ClamdAddress, timeout: Duration) -> Clamd {
        Clamd { address, timeout }
    }

    /// The address of the text `tcp://host:port` or `unix:/path`; `None` for another text.
    #[must_use]
    pub fn parse(text: &str) -> Option<ClamdAddress> {
        if let Some(rest) = text.strip_prefix("tcp://") {
            let (host, port) = rest.rsplit_once(':')?;
            return (!host.is_empty() && port.parse::<u16>().is_ok()).then(|| ClamdAddress::Tcp(rest.to_string()));
        }
        let path = text.strip_prefix("unix:")?;
        (path.len() > 1 && path.starts_with('/')).then(|| ClamdAddress::Unix(PathBuf::from(path)))
    }

    /// The scan of `raw`. It ends after the time limit of the client with `Failed("timeout")`.
    pub async fn scan(&self, raw: &[u8]) -> ScanResult {
        tokio::time::timeout(self.timeout, self.exchange(raw)).await.unwrap_or(ScanResult::Failed("timeout"))
    }

    /// The connection, the command and the answer, with no time limit.
    async fn exchange(&self, raw: &[u8]) -> ScanResult {
        match &self.address {
            ClamdAddress::Tcp(address) => match tokio::net::TcpStream::connect(address.as_str()).await {
                Ok(stream) => instream(stream, raw).await,
                Err(_) => ScanResult::Failed("connect"),
            },
            ClamdAddress::Unix(path) => match tokio::net::UnixStream::connect(path).await {
                Ok(stream) => instream(stream, raw).await,
                Err(_) => ScanResult::Failed("connect"),
            },
        }
    }
}

/// `INSTREAM` of `raw` on `stream`, and the answer.
async fn instream<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, raw: &[u8]) -> ScanResult {
    if send(&mut stream, raw).await.is_err() {
        return ScanResult::Failed("write");
    }
    let mut answer = Vec::new();
    let mut buffer = [0_u8; 256];
    loop {
        match stream.read(&mut buffer).await {
            Ok(0) => break,
            Ok(count) => {
                answer.extend_from_slice(buffer.get(..count).unwrap_or_default());
                if answer.contains(&0) || answer.len() >= MAX_ANSWER {
                    break;
                }
            }
            Err(_) => return ScanResult::Failed("read"),
        }
    }
    if answer.is_empty() {
        return ScanResult::Failed("closed");
    }
    verdict(&answer)
}

/// Writes the command, the chunks and the zero length.
async fn send<S: AsyncWrite + Unpin>(stream: &mut S, raw: &[u8]) -> std::io::Result<()> {
    stream.write_all(INSTREAM).await?;
    for chunk in raw.chunks(MAX_CHUNK) {
        // A chunk has at most 64 KiB, so its length always fits in the 4 bytes.
        let length = u32::try_from(chunk.len()).map_err(|_| std::io::ErrorKind::InvalidInput)?;
        stream.write_all(&length.to_be_bytes()).await?;
        stream.write_all(chunk).await?;
    }
    stream.write_all(&[0; 4]).await?;
    stream.flush().await
}

/// The result of the answer of clamd: the text up to the first `\0` or line end.
fn verdict(answer: &[u8]) -> ScanResult {
    let end = answer.iter().position(|byte| matches!(byte, 0 | b'\n')).unwrap_or(answer.len());
    let line = answer.get(..end).unwrap_or_default();
    let Some(rest) = line.strip_prefix(b"stream: ") else {
        return ScanResult::Failed("answer");
    };
    if rest == b"OK" {
        ScanResult::Clean
    } else if rest.len() > b" FOUND".len() && rest.ends_with(b" FOUND") {
        ScanResult::Virus
    } else {
        ScanResult::Failed("answer")
    }
}
