//! Test support: reads the ALPN protocols that a TLS client offers in its ClientHello (part 1e-7, ruling 2: a client that
//! must speak HTTP/1.1 only offers `http/1.1` and no `h2`). The listener has no certificate: it reads the hello of its
//! first connection and closes it, so the request of the client fails after the hello. The test waits on a channel.
use std::io::Read;
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

/// The longest wait for the hello; it ends a test that hangs, and a test that passes never reaches it.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// A loopback listener that reads the ClientHello of its first connection.
pub struct HelloListener {
    port: u16,
    hello: mpsc::Receiver<Option<Vec<String>>>,
}

impl HelloListener {
    /// Binds `127.0.0.1:0` and starts to wait for one connection on a thread.
    ///
    /// # Panics
    /// When the listener cannot be bound (a test helper).
    #[must_use]
    #[expect(
        clippy::disallowed_methods,
        reason = "ferrobase-spawn is above this crate (its tests use it); the thread of a test listener logs nothing"
    )]
    pub fn start() -> HelloListener {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback listener");
        let port = listener.local_addr().expect("an address").port();
        let (send, hello) = mpsc::channel();
        std::thread::spawn(move || {
            let alpn = listener.accept().ok().and_then(|(mut stream, _)| read_record(&mut stream)).and_then(|record| alpn_of(&record));
            // The test is gone when it cannot receive.
            let _ = send.send(alpn);
        });
        HelloListener { port, hello }
    }

    /// The port of the listener.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The ALPN protocols of the hello (an empty list when the client offers none), when the hello came.
    ///
    /// # Panics
    /// When no hello came in the hang guard, or it is not a ClientHello.
    #[must_use]
    pub fn alpn(&self) -> Vec<String> {
        self.hello.recv_timeout(HANG_GUARD).expect("a client connected").expect("the first bytes are a TLS ClientHello")
    }
}

/// The first TLS record of a stream: its 5 byte header and its body.
fn read_record(stream: &mut impl Read) -> Option<Vec<u8>> {
    let mut header = [0_u8; 5];
    stream.read_exact(&mut header).ok()?;
    let length = usize::from(u16::from_be_bytes([header[3], header[4]]));
    let mut record = header.to_vec();
    record.resize(5 + length, 0);
    stream.read_exact(&mut record[5..]).ok()?;
    Some(record)
}

/// A reader of the bytes of a record, with no panic on a short record.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(head)
    }

    fn number(&mut self, bytes: usize) -> Option<usize> {
        Some(self.take(bytes)?.iter().fold(0_usize, |sum, byte| (sum << 8) | usize::from(*byte)))
    }

    fn skip_prefixed(&mut self, prefix: usize) -> Option<()> {
        let length = self.number(prefix)?;
        self.take(length).map(|_| ())
    }
}

/// The ALPN protocols of the ClientHello in `record` (RFC 8446, section 4.1.2); `None` when it is not a ClientHello.
fn alpn_of(record: &[u8]) -> Option<Vec<String>> {
    let mut hello = Cursor(record);
    // The record: type 22 (handshake), version, length. The handshake: type 1 (ClientHello), length.
    if hello.number(1)? != 22 {
        return None;
    }
    hello.take(4)?;
    if hello.number(1)? != 1 {
        return None;
    }
    hello.take(3)?;
    // Version, random, session id, cipher suites, compression methods.
    hello.take(2 + 32)?;
    hello.skip_prefixed(1)?;
    hello.skip_prefixed(2)?;
    hello.skip_prefixed(1)?;
    let extensions_length = hello.number(2)?;
    let mut extensions = Cursor(hello.take(extensions_length)?);
    while !extensions.0.is_empty() {
        let kind = extensions.number(2)?;
        let length = extensions.number(2)?;
        let body = extensions.take(length)?;
        if kind != 0x0010 {
            continue;
        }
        let mut list = Cursor(body);
        let list_length = list.number(2)?;
        let mut names = Cursor(list.take(list_length)?);
        let mut found = Vec::new();
        while !names.0.is_empty() {
            let name_length = names.number(1)?;
            found.push(String::from_utf8_lossy(names.take(name_length)?).into_owned());
        }
        return Some(found);
    }
    Some(Vec::new())
}
