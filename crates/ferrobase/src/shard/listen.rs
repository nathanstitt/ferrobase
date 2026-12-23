//! The listener socket of a shard (plan 9-1, Task 8, rulings 19, 20 and 21). The supervisor ends the TLS of a protocol
//! connection (mail, for example), connects to this Unix socket, writes one line, then passes the bytes of the client.
//!
//! The line is `FERROBASE-ORG <org> <listener> <peer address> <tls server name or ->\r\n`, at most 256 bytes with its
//! CRLF, read one byte at a time (no byte of the client after it is read), within 5 s on the timer of the shard. The
//! shard checks the line: the word, the org (an open org of this shard, not closing), the listener (the full name of a
//! listener of a started Rust package of that org, for example `mail.imaps`), the address (an IP address and a port)
//! and the server name (a DNS name, or `-`). The meaning of the name depends on the kind that the package declares, and
//! the line must fit that kind (plan 9-3, ruling 33):
//!
//! - `Implicit`: only a name. The front ended the implicit TLS of the client (`FrontTls { started: false }`).
//! - `StartTls`: a name means that the front ran STARTTLS for the client and ended its TLS (`FrontTls { started: true }`):
//!   the front sent the greeting, so the handler sends no greeting, offers no STARTTLS and treats the session as TLS
//!   (`TlsInfo::started_in_front`). `-` means that the connection is plain, as in 9-1 (the MX relay of the router uses
//!   it, ruling 23). A `StartTls` listener of a shard cannot start TLS itself.
//! - `None`: only `-`.
//!
//! Then the shard gives the connection to the source of that listener in that org, with the peer address of the line
//! and, for a name, a `FrontTls` of the name. Each failure closes the connection with no byte: the
//! supervisor learns nothing about the orgs of the shard from it. A connection never reaches the listener of another
//! org: the listener is found in the listeners of the org of the line only.
//!
//! The trust basis: the shard believes the line (the org, the peer address, and a name that makes a package treat a
//! plain stream as TLS) because only the supervisor can write it. The socket directory belongs to the shard and has the
//! mode 0700 and the socket 0600, or with a supervisor the directory 0710 and the socket 0660, both of the supervisor
//! group (plan 9-1 ruling 5, plan 9-2 ruling 42). Then the accept checks the uid of the peer, as the config socket does: only the uid of the shard
//! or the uid of the supervisor passes ([`supervisor_peer_ok`]); another peer, also one of the supervisor group, closes
//! with no byte and one `warn` line.
//!
//! The accept loop and the read of the line are of the shard (detached tasks); once the org is known, the connection is
//! of the org: its line goes in the `org` span, and the listener serves it on a task of the org. Each connection counts
//! in `listenerConns` of its org while it is open, and each byte of the client moves `lastActivityMs` (ruling 21).
use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Weak, atomic::Ordering},
    task::{Context, Poll},
    time::Duration,
};

use ferrobase_listen::{Accepted, FrontTls};
use ferrobase_packages::rust::ListenerTls;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, ReadBuf};
use tracing::Instrument as _;

use super::{
    OrgApp, OrgName, Shard, Supervisor,
    protocol::{MAX_PREAMBLE_BYTES, PREAMBLE_LIMIT_MS, PREAMBLE_WORD},
    supervisor_peer_ok,
};

/// The longest wait for the first line of a connection (ruling 19), on the timer of the shard.
pub const PREAMBLE_LIMIT: Duration = Duration::from_millis(PREAMBLE_LIMIT_MS);

/// The most bytes of a DNS name.
const MAX_NAME: usize = 253;

/// The most bytes of one label of a DNS name.
const MAX_LABEL: usize = 63;

/// Accepts on the listener socket `listener` of a shard that runs as the uid `own` with `supervisor` until the task
/// ends, and serves each connection on a detached task of its own.
/// A connection from a peer that [`supervisor_peer_ok`] refuses closes at once, with no byte read or written, and one
/// `warn` line, as on the config socket.
pub async fn serve(listener: tokio::net::UnixListener, shard: Arc<Shard>, own: u32, supervisor: Option<Supervisor>) {
    super::accept_each("listen", listener, |stream| {
        if peer_ok(&stream, own, supervisor) {
            ferrobase_log::spawn_detached(serve_connection(stream, Arc::clone(&shard)));
        }
    })
    .await;
}

/// True when the peer of `stream` is the uid of the shard or of the supervisor; else one `warn` line.
fn peer_ok(stream: &tokio::net::UnixStream, own: u32, supervisor: Option<Supervisor>) -> bool {
    match stream.peer_cred() {
        Ok(peer) if supervisor_peer_ok(peer.uid(), own, supervisor) => true,
        Ok(peer) => {
            tracing::warn!(
                event = "listen_peer_refused",
                uid = peer.uid(),
                "a connection of the listener socket from another uid is closed"
            );
            false
        }
        Err(error) => {
            tracing::warn!(
                event = "listen_peer_refused",
                %error,
                "the uid of a connection of the listener socket cannot be read; the connection is closed"
            );
            false
        }
    }
}

/// The first line of a connection, as the shard read it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Preamble {
    /// The org of the connection.
    pub(super) org: OrgName,
    /// The full name of the listener.
    pub(super) listener: String,
    /// The address of the client, as the supervisor saw it.
    pub(super) peer: SocketAddr,
    /// The TLS server name in lower case: the front ended the TLS of the client. `None` for `-`: the connection is plain.
    pub(super) server_name: Option<String>,
}

/// Reads the first line of one connection and gives the connection to its listener; each failure drops the connection,
/// which closes it with no byte.
async fn serve_connection(mut stream: tokio::net::UnixStream, shard: Arc<Shard>) {
    let line = tokio::select! {
        line = read_line(&mut stream) => line,
        () = shard.inner.timer.sleep(PREAMBLE_LIMIT) => Err("the first line did not come in its limit"),
    };
    let preamble = match line.and_then(|line| parse(&line)) {
        Ok(preamble) => preamble,
        Err(reason) => {
            // No byte of the line is in the log: it comes from the client side of the supervisor.
            tracing::debug!(event = "listen_preamble_refused", reason, "a connection of the listener socket is closed");
            return;
        }
    };
    let Some(app) = shard.app(&preamble.org) else {
        tracing::debug!(event = "listen_preamble_refused", reason = "the org is not open", "a connection of the listener socket is closed");
        return;
    };
    let span = app.span();
    deliver(app, preamble, stream).instrument(span).await;
}

/// Gives `stream` to the listener of the preamble in the org `app`, unless the org closes or has no such listener.
async fn deliver(app: Arc<OrgApp>, preamble: Preamble, stream: tokio::net::UnixStream) {
    // A closing org takes no new connection (ruling 13, step 1); the listeners stop with their grace later (step 5).
    if app.is_closing() {
        tracing::debug!(event = "listen_conn_refused", reason = "closing", "a listener connection of a closing org is closed");
        return;
    }
    let Some(door) = app.door(&preamble.listener) else {
        tracing::debug!(event = "listen_conn_refused", reason = "unknown_listener", "the org serves no such listener");
        return;
    };
    let Preamble { peer, server_name, .. } = preamble;
    if !fits(door.tls, server_name.is_some()) {
        tracing::debug!(event = "listen_conn_refused", reason = "tls_kind", "the line does not fit the TLS kind of the listener");
        return;
    }
    let stream = OrgStream::new(stream, &app);
    // A name: the front ended the TLS of the client, after its own STARTTLS for a `StartTls` listener (ruling 33). `-`:
    // the connection is plain (the Task 8 ruling of concern 4).
    let started = door.tls == ListenerTls::StartTls;
    let front_tls = server_name.map(|name| FrontTls { server_name: Some(name), started });
    let accepted = Accepted { stream: Box::new(stream), peer, front_tls };
    // The listener stopped (its source dropped): the connection drops with the failed send, with no byte.
    if door.sender.send(accepted).await.is_err() {
        tracing::debug!(event = "listen_conn_refused", reason = "listener_stopped", "the listener of the org stopped");
    }
}

/// True when a connection with TLS ended in front (`front_tls`) fits a listener of the declared kind `kind` (the Task 8
/// ruling I1, plan 9-3 ruling 33): an `Implicit` listener takes only TLS that the front ended; a `None` listener only a
/// plain connection; a `StartTls` listener takes both: TLS after a STARTTLS of the front, or a plain connection (in a
/// shard it cannot start TLS itself).
fn fits(kind: ListenerTls, front_tls: bool) -> bool {
    match kind {
        ListenerTls::Implicit => front_tls,
        ListenerTls::None => !front_tls,
        ListenerTls::StartTls => true,
    }
}

/// The first line of a connection, without its CRLF, read one byte at a time.
///
/// # Errors
///
/// A text for the `debug` line: the stream ended or failed, the line has no CRLF in its first 256 bytes, or a line feed
/// with no carriage return before it.
async fn read_line(stream: &mut tokio::net::UnixStream) -> Result<Vec<u8>, &'static str> {
    let mut line = Vec::with_capacity(MAX_PREAMBLE_BYTES);
    while line.len() < MAX_PREAMBLE_BYTES {
        let byte = stream.read_u8().await.map_err(|_| "the connection ended before the end of the first line")?;
        if byte == b'\n' {
            return match line.pop() {
                Some(b'\r') => Ok(line),
                _ => Err("the first line ends with no carriage return"),
            };
        }
        line.push(byte);
    }
    Err("the first line is longer than its limit")
}

/// The preamble of `line` (with no CRLF).
///
/// # Errors
///
/// A text for the `debug` line: the line is not five fields of text with one space between each two, the first is not
/// [`PREAMBLE_WORD`], or the org, the listener, the address or the server name is not valid.
pub(super) fn parse(line: &[u8]) -> Result<Preamble, &'static str> {
    let text = std::str::from_utf8(line).map_err(|_| "the first line is not text")?;
    let fields: Vec<&str> = text.split(' ').collect();
    let [word, org, listener, peer, name] = fields.as_slice() else { return Err("the first line does not have five fields") };
    if *word != PREAMBLE_WORD {
        return Err("the first line does not start with its word");
    }
    let org = OrgName::parse(org).map_err(|_| "the org is not a name of an org")?;
    if !is_listener(listener) {
        return Err("the listener is not a full listener name");
    }
    let peer: SocketAddr = peer.parse().map_err(|_| "the address is not an IP address and a port")?;
    let server_name = match *name {
        "-" => None,
        name if is_dns_name(name) => Some(name.to_ascii_lowercase()),
        _ => return Err("the server name is not a DNS name or -"),
    };
    Ok(Preamble { org, listener: (*listener).to_string(), peer, server_name })
}

/// True for `<package>.<name>`: a package name and a listener name.
fn is_listener(full: &str) -> bool {
    full.split_once('.').is_some_and(|(package, name)| {
        ferrobase_data::PackageName::parse(package).is_ok() && ferrobase_packages::manifest::is_listener_name(name)
    })
}

/// True for a DNS name: at most 253 bytes, labels of 1 to 63 letters, digits and hyphens, with no hyphen first or last.
fn is_dns_name(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name.split('.').all(|label| {
            let bytes = label.as_bytes();
            (1..=MAX_LABEL).contains(&bytes.len())
                && bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
                && bytes.first() != Some(&b'-')
                && bytes.last() != Some(&b'-')
        })
}

/// The stream of a listener connection of an org: it counts in `listenerConns` of the org until it drops, and each
/// byte that the client sends moves `lastActivityMs` (ruling 21). It does not keep the org: after the close, the
/// counts go nowhere.
struct OrgStream {
    inner: tokio::net::UnixStream,
    app: Weak<OrgApp>,
}

impl OrgStream {
    fn new(inner: tokio::net::UnixStream, app: &Arc<OrgApp>) -> OrgStream {
        app.counters().listener_conns.fetch_add(1, Ordering::SeqCst);
        OrgStream { inner, app: Arc::downgrade(app) }
    }
}

impl Drop for OrgStream {
    fn drop(&mut self) {
        if let Some(app) = self.app.upgrade() {
            let _ = app.counters().listener_conns.try_update(Ordering::SeqCst, Ordering::SeqCst, |count| count.checked_sub(1));
        }
    }
}

impl AsyncRead for OrgStream {
    fn poll_read(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let before = buf.filled().len();
        let poll = Pin::new(&mut this.inner).poll_read(context, buf);
        if buf.filled().len() > before
            && let Some(app) = this.app.upgrade()
        {
            app.note_activity();
        }
        poll
    }
}

impl AsyncWrite for OrgStream {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(context, buf)
    }

    fn poll_write_vectored(mut self: Pin<&mut Self>, context: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(context, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Result<Preamble, &'static str> {
        parse(text.as_bytes())
    }

    /// Ruling 19: the fields of a good line, and each field that is not valid.
    #[test]
    fn the_fields_of_a_preamble() {
        let good = line("FERROBASE-ORG acme mail.imaps 203.0.113.7:50123 Mail.Example.org").unwrap();
        assert_eq!(good.org.as_str(), "acme");
        assert_eq!(good.listener, "mail.imaps");
        assert_eq!(good.peer, "203.0.113.7:50123".parse::<SocketAddr>().unwrap());
        assert_eq!(good.server_name.as_deref(), Some("mail.example.org"));
        assert_eq!(line("FERROBASE-ORG acme mail.imaps [2001:db8::1]:993 -").unwrap().server_name, None);
        for bad in [
            "FERROBASE-ORG acme mail.imaps 203.0.113.7:50123",
            "FERROBASE-ORG acme mail.imaps 203.0.113.7:50123 - extra",
            "FERROBASE-ORG  acme mail.imaps 203.0.113.7:50123 -",
            "ferrobase-org acme mail.imaps 203.0.113.7:50123 -",
            "FERROBASE-ORG Acme mail.imaps 203.0.113.7:50123 -",
            "FERROBASE-ORG acme imaps 203.0.113.7:50123 -",
            "FERROBASE-ORG acme mail. 203.0.113.7:50123 -",
            "FERROBASE-ORG acme mail.imaps 203.0.113.7 -",
            "FERROBASE-ORG acme mail.imaps mail.example.org:25 -",
            "FERROBASE-ORG acme mail.imaps 203.0.113.7:50123 -mail.example.org",
            "FERROBASE-ORG acme mail.imaps 203.0.113.7:50123 mail..example.org",
            "FERROBASE-ORG acme mail.imaps 203.0.113.7:50123 mail_x.example.org",
        ] {
            assert!(line(bad).is_err(), "{bad}");
        }
        let long = format!("FERROBASE-ORG acme mail.imaps 203.0.113.7:50123 {}", "a".repeat(64));
        assert!(line(&long).is_err(), "a label of 64 bytes");
    }
}
