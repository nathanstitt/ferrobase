//! The splice of a mail connection with the listener socket of its shard (ruling 21, checklist 30): the bytes go both
//! ways with a fixed buffer each way. When one side ends, both sides close; [`IDLE`] with no byte either way ends both;
//! the cut of the stop ends both. A shard that ends before its first byte gives the client the refusal line (ruling 20).
use std::{future::Future, pin::Pin};

use ferrobase_sync::time::Timer;
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, WriteHalf},
    sync::watch,
};

use super::{IDLE, LAST_WRITE, stopped};

/// The buffer of each way.
const BUFFER: usize = 16 * 1024;

/// How a write ended.
enum Sent {
    Done,
    /// The write failed: the other side does not read.
    Failed,
    /// The idle limit or the cut of the stop came first.
    Stopped,
}

/// The way of a read.
#[derive(Clone, Copy)]
enum Way {
    /// From the client to the shard.
    Up(usize),
    /// From the shard to the client.
    Down(usize),
}

/// Joins `client` and `shard` until one side ends, [`IDLE`] passes on `timer` with no byte, or `cut` is true; then it
/// closes both sides.
pub(super) async fn splice<C, S>(client: C, shard: S, silent: &[u8], timer: &dyn Timer, cut: &mut watch::Receiver<bool>)
where
    C: AsyncRead + AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut client_read, mut client_write) = tokio::io::split(client);
    let (mut shard_read, mut shard_write) = tokio::io::split(shard);
    let (mut up, mut down) = (vec![0_u8; BUFFER], vec![0_u8; BUFFER]);
    let mut idle = timer.sleep(IDLE);
    // False after a failed write to the shard: then only what the shard says is read, up to its end.
    let mut up_open = true;
    let mut answered = false;
    let mut shard_ended = false;
    loop {
        let way = tokio::select! {
            read = client_read.read(&mut up), if up_open => match read {
                Ok(count) if count > 0 => Way::Up(count),
                _ => break,
            },
            read = shard_read.read(&mut down) => match read {
                Ok(count) if count > 0 => Way::Down(count),
                _ => {
                    shard_ended = true;
                    break;
                }
            },
            () = &mut idle => break,
            () = stopped(cut) => break,
        };
        let sent = match way {
            Way::Up(count) => send(&mut shard_write, &up[..count], &mut idle, cut).await,
            Way::Down(count) => {
                answered = true;
                send(&mut client_write, &down[..count], &mut idle, cut).await
            }
        };
        match (sent, way) {
            // A byte moved: the time with no byte starts again.
            (Sent::Done, _) => idle = timer.sleep(IDLE),
            (Sent::Failed, Way::Up(_)) => up_open = false,
            _ => break,
        }
    }
    let close = async {
        // A shard that ended with no byte (it has no such listener) says nothing: the client gets the refusal line.
        if shard_ended && !answered && client_write.write_all(silent).await.is_err() {
            return;
        }
        let _ = shard_write.shutdown().await;
        let _ = client_write.shutdown().await;
    };
    tokio::select! {
        () = close => {}
        () = timer.sleep(LAST_WRITE) => {}
    }
}

/// Writes `bytes` to `writer` and flushes them, unless `idle` passes or `cut` is true first.
async fn send<T: AsyncWrite>(
    writer: &mut WriteHalf<T>,
    bytes: &[u8],
    idle: &mut Pin<Box<dyn Future<Output = ()> + Send>>,
    cut: &mut watch::Receiver<bool>,
) -> Sent {
    let write = async {
        writer.write_all(bytes).await?;
        writer.flush().await
    };
    tokio::select! {
        written = write => if written.is_ok() { Sent::Done } else { Sent::Failed },
        () = idle => Sent::Stopped,
        () = stopped(cut) => Sent::Stopped,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        task::{Context, Poll},
    };

    use ferrobase_sync::test_support::TestClock;
    use tokio::io::{DuplexStream, ReadBuf};

    use super::*;

    /// A shard whose socket refuses each write. Its read side gives nothing until the first write failed, then `last` and
    /// the end: so the failed write always comes before the end of the read.
    struct RefusesWrites {
        read: DuplexStream,
        hold: Option<DuplexStream>,
        last: &'static [u8],
    }

    impl AsyncRead for RefusesWrites {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.read).poll_read(cx, buffer)
        }
    }

    impl AsyncWrite for RefusesWrites {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
            let last = self.last;
            if let Some(mut hold) = self.hold.take() {
                // The duplex has room for `last`: the write is ready at once.
                assert!(matches!(Pin::new(&mut hold).poll_write(cx, last), Poll::Ready(Ok(count)) if count == last.len()));
            }
            Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    const SILENT: &[u8] = b"421 refused\r\n";

    /// What a client that spoke first reads from a shard that refuses its bytes and then has `last` to say.
    async fn spoke_first(last: &'static [u8]) -> Vec<u8> {
        let (mut client, front) = tokio::io::duplex(1024);
        let (hold, read) = tokio::io::duplex(1024);
        client.write_all(b"EHLO c.test\r\n").await.unwrap();
        let (_stop, mut cut) = watch::channel(false);
        splice(front, RefusesWrites { read, hold: Some(hold), last }, SILENT, &TestClock::default(), &mut cut).await;
        let mut got = Vec::new();
        client.read_to_end(&mut got).await.unwrap();
        got
    }

    /// A failed write to the shard does not lose what the shard says: a silent shard gets the refusal line, and the line
    /// of a shard that spoke and closed reaches the client in place of it.
    #[tokio::test]
    async fn a_failed_write_still_reads_the_shard() {
        assert_eq!(spoke_first(b"").await, SILENT);
        assert_eq!(spoke_first(b"421 its own\r\n").await, b"421 its own\r\n");
    }

    /// A client that ends first gets no refusal line, also when the shard wrote no byte.
    #[tokio::test]
    async fn a_client_that_ends_first_gets_no_refusal() {
        let (mut client, front) = tokio::io::duplex(1024);
        let (shard, _open) = tokio::io::duplex(1024);
        client.shutdown().await.unwrap();
        let (_stop, mut cut) = watch::channel(false);
        splice(front, shard, SILENT, &TestClock::default(), &mut cut).await;
        let mut got = Vec::new();
        client.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"");
    }
}
