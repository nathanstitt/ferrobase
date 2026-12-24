//! The splice of a mail connection with the listener socket of its shard (ruling 21, checklist 30): the bytes go both
//! ways with a fixed buffer each way. When one side ends, both sides close; [`IDLE`] with no byte either way ends both;
//! the cut of the stop ends both.
use std::{future::Future, pin::Pin};

use ferrobase_sync::time::Timer;
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, WriteHalf},
    sync::watch,
};

use super::{IDLE, LAST_WRITE, stopped};

/// The buffer of each way.
const BUFFER: usize = 16 * 1024;

/// The way of a read.
enum Way {
    /// From the client to the shard.
    Up(usize),
    /// From the shard to the client.
    Down(usize),
}

/// Joins `client` and `shard` until one side ends, [`IDLE`] passes on `timer` with no byte, or `cut` is true; then it
/// closes both sides.
pub(super) async fn splice<C, S>(client: C, shard: S, timer: &dyn Timer, cut: &mut watch::Receiver<bool>)
where
    C: AsyncRead + AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut client_read, mut client_write) = tokio::io::split(client);
    let (mut shard_read, mut shard_write) = tokio::io::split(shard);
    let (mut up, mut down) = (vec![0_u8; BUFFER], vec![0_u8; BUFFER]);
    let mut idle = timer.sleep(IDLE);
    loop {
        let way = tokio::select! {
            read = client_read.read(&mut up) => match read {
                Ok(count) if count > 0 => Way::Up(count),
                _ => break,
            },
            read = shard_read.read(&mut down) => match read {
                Ok(count) if count > 0 => Way::Down(count),
                _ => break,
            },
            () = &mut idle => break,
            () = stopped(cut) => break,
        };
        let moved = match way {
            Way::Up(count) => send(&mut shard_write, &up[..count], &mut idle, cut).await,
            Way::Down(count) => send(&mut client_write, &down[..count], &mut idle, cut).await,
        };
        if !moved {
            break;
        }
        // A byte moved: the time with no byte starts again.
        idle = timer.sleep(IDLE);
    }
    let close = async {
        let _ = shard_write.shutdown().await;
        let _ = client_write.shutdown().await;
    };
    tokio::select! {
        () = close => {}
        () = timer.sleep(LAST_WRITE) => {}
    }
}

/// Writes `bytes` to `writer` and flushes them; false when the write failed, `idle` passed or `cut` is true first.
async fn send<T: AsyncWrite>(
    writer: &mut WriteHalf<T>,
    bytes: &[u8],
    idle: &mut Pin<Box<dyn Future<Output = ()> + Send>>,
    cut: &mut watch::Receiver<bool>,
) -> bool {
    let write = async {
        writer.write_all(bytes).await?;
        writer.flush().await
    };
    tokio::select! {
        written = write => written.is_ok(),
        () = idle => false,
        () = stopped(cut) => false,
    }
}
