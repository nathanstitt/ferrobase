//! The listener `secure` of `fbtest` (mail-1a, Task 8): a line protocol with STARTTLS, served by the listen layer with the
//! limits of a mail listener and the throttle that the binary gives.
//!
//! - `STARTTLS`: `220 go`, then the TLS handshake; `502 no tls` when the listener cannot start TLS (no TLS configuration,
//!   or the connection is TLS already).
//! - `WHO`: `tls <server name>` on a TLS connection (`tls -` when the client sent no server name), `front <server name>`
//!   on a connection whose implicit TLS a front ended (an org of a shard, plan 9-1, ruling 19), `started <server name>`
//!   on a connection whose STARTTLS a front ran (plan 9-3, ruling 33), else `plain`.
//! - `PEER`: the address of the client, as the listener gives it.
//! - `QUIT`: `221 bye`, then the connection closes.
//! - Any other line: `500 unknown`.
use std::sync::Arc;
use std::time::Duration;

use ferrobase_listen::{Conn, Handler, ListenLimits, Listener};
use ferrobase_packages::rust_package::BoundListener;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::watch;

/// The longest line of the protocol.
const MAX_LINE: usize = 512;
/// The idle limit of a read.
const IDLE: Duration = Duration::from_secs(300);

/// Serves `bound` with the limits of a mail listener and its own throttle.
///
/// # Errors
/// The error of [`BoundListener::serve`].
pub fn serve(bound: BoundListener) -> Result<Listener, ferrobase_listen::ListenError> {
    // The handle of the package stops the listener with `Listener::stop`; this watch never turns true.
    let (_never, stop) = watch::channel(false);
    bound.serve(ListenLimits::mail(), Arc::new(Secure), stop)
}

struct Secure;

impl Handler for Secure {
    fn serve(&self, conn: Conn) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        Box::pin(async move {
            if let Err(error) = session(conn).await {
                tracing::debug!(%error, "a connection of the secure listener ended with an error");
            }
        })
    }
}

/// The answer to `WHO`.
fn who(conn: &Conn) -> String {
    match conn.tls() {
        Some(info) => {
            let kind = match (info.terminated_in_front, info.started_in_front) {
                (true, true) => "started",
                (true, false) => "front",
                (false, _) => "tls",
            };
            format!("{kind} {}\r\n", info.server_name.as_deref().unwrap_or("-"))
        }
        None => "plain\r\n".to_owned(),
    }
}

async fn session(mut conn: Conn) -> Result<(), ferrobase_listen::ListenError> {
    let io = |error: std::io::Error| ferrobase_listen::ListenError::Io(error.kind());
    conn.read_idle(IDLE, b"421 idle\r\n");
    let mut stopping = conn.stopping();
    loop {
        let line = tokio::select! {
            line = conn.read_line(MAX_LINE) => line?,
            _ = stopping.wait_for(|stop| *stop) => return Ok(()),
        };
        let Some(line) = line else { return Ok(()) };
        let command = String::from_utf8_lossy(&line).trim().to_ascii_uppercase();
        match command.as_str() {
            "STARTTLS" if conn.can_start_tls() => {
                conn = conn.start_tls(b"220 go\r\n").await?;
                stopping = conn.stopping();
            }
            "STARTTLS" => conn.write_all(b"502 no tls\r\n").await.map_err(io)?,
            "WHO" => {
                let answer = who(&conn);
                conn.write_all(answer.as_bytes()).await.map_err(io)?;
            }
            "PEER" => {
                let answer = format!("{}\r\n", conn.peer());
                conn.write_all(answer.as_bytes()).await.map_err(io)?;
            }
            "QUIT" => {
                conn.write_all(b"221 bye\r\n").await.map_err(io)?;
                return conn.shutdown().await.map_err(io);
            }
            _ => conn.write_all(b"500 unknown\r\n").await.map_err(io)?,
        }
        conn.flush().await.map_err(io)?;
    }
}
