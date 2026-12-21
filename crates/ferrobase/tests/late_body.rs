//! The lingering close of `serve` and of `ferrobase dev` (`ferrobase_tls::linger`): a route that answers before it
//! reads the request body (a 404 of DAV, a 401 of Basic, a 401 of a core handler, a 405 of a core route) keeps the
//! connection open when the body comes after the answer. Before the layer, hyper closed the connection after the
//! answer, and the late body made the kernel reset it (the EINVAL of `dav_sync_files` on macOS).
//!
//! Each case uses a raw socket: it sends the head with `Expect: 100-continue`, reads the whole answer, then writes the
//! body, then sends a second request on the same connection and reads its answer. The order is driven by the answer, not
//! by time: the body comes after the answer each time. A body over the byte bound closes the connection (the twin).
//!
//! Test rules: no sleep, no poll, no fixed port. `HANG_GUARD` is the read limit of the socket: a failure path only. No
//! password and no `Authorization` header goes into a failure message.
#![cfg(unix)]
#[allow(dead_code, reason = "the helpers of all the tests of the binary; this file uses some of them")]
mod common;
#[allow(dead_code, reason = "the harness of all the DAV tests; this file uses a part of it")]
mod dav_support;
#[path = "common/dev.rs"]
#[allow(dead_code, reason = "the harness of the dev session is shared; this file uses only its private tempdir")]
mod dev;
#[path = "common/dev_server.rs"]
#[allow(dead_code, reason = "the harness of `ferrobase dev` is shared; this file uses a part of it")]
mod dev_server;

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpStream;

use dav_support::{DavApp, SEED_PASSWORD};
use ferrobase_sync::test_support::HANG_GUARD;
use ferrobase_tls::linger::LINGER_BYTES;

const BOB: &str = "bob@example.test";

/// One connection to the server, with a buffered reader of its answers.
struct Connection {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
}

impl Connection {
    fn open(port: u16) -> Connection {
        let writer = TcpStream::connect(("127.0.0.1", port)).unwrap();
        writer.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let reader = BufReader::new(writer.try_clone().unwrap());
        Connection { writer, reader }
    }

    /// Reads one whole answer (its head, and a body of `Content-Length` bytes) and gives its status line, or the error
    /// of the read (a closed or reset connection).
    fn answer(&mut self) -> Result<String, String> {
        let mut status = String::new();
        let mut length = 0_usize;
        let mut line = String::new();
        loop {
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) => return Err(format!("the connection ended after {status:?}")),
                Ok(_) => {}
                Err(error) => return Err(format!("the read failed after {status:?}: {error}")),
            }
            if status.is_empty() {
                status = line.trim_end().to_string();
            } else if line == "\r\n" {
                break;
            } else if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
                assert!(!name.eq_ignore_ascii_case("transfer-encoding"), "the answer has a length: {status}");
            }
        }
        let mut body = vec![0_u8; length];
        self.reader.read_exact(&mut body).map_err(|error| format!("the body of {status:?} did not read: {error}"))?;
        Ok(status)
    }
}

/// A request head with `Expect: 100-continue`, the headers `extra`, and a body of `length` bytes. [`late_body`] adds
/// the `Host` header (the dev server checks that it has the port of the listener).
fn head(method: &str, path: &str, extra: &str, length: usize) -> String {
    format!("{method} {path} HTTP/1.1\r\nExpect: 100-continue\r\n{extra}Content-Length: {length}\r\n\r\n")
}

/// The `Content-Type` header of an XML body.
const XML: &str = "Content-Type: application/xml\r\n";

/// The `Content-Type` header of a JSON body.
const JSON: &str = "Content-Type: application/json\r\n";

/// `head` with the `Host` header of the server on `port` after its request line.
fn with_host(head: &str, port: u16) -> String {
    let (line, rest) = head.split_once("\r\n").unwrap();
    format!("{line}\r\nHost: 127.0.0.1:{port}\r\n{rest}")
}

/// Sends `head`, reads the whole answer (which must have the status `status`), then writes `body`, then sends a second
/// request on the same connection (`POST /ws` with no body: a core route that refuses at once). Gives the result of the
/// read of its answer.
fn late_body(port: u16, head: &str, status: u16, body: &[u8]) -> Result<String, String> {
    let mut connection = Connection::open(port);
    connection.writer.write_all(with_host(head, port).as_bytes()).unwrap();
    let first = connection.answer().unwrap_or_else(|error| panic!("the first answer: {error}"));
    assert!(first.starts_with(&format!("HTTP/1.1 {status} ")), "the refusal comes before the body, with no 100: {first}");
    // A write to a closed connection is not the failure of the test: the read of the next answer shows what the server
    // did.
    let _ = connection.writer.write_all(body);
    let next = with_host("POST /ws HTTP/1.1\r\nContent-Length: 0\r\n\r\n", port);
    let _ = connection.writer.write_all(next.as_bytes());
    connection.answer()
}

/// The `Authorization` header of Bob.
fn bob_basic() -> String {
    let pair = data_encoding::BASE64.encode(format!("{BOB}:{SEED_PASSWORD}").as_bytes());
    format!("Authorization: Basic {pair}\r\n")
}

/// The cases of `cases` whose second request got no answer (all cases run first: a failure names each one).
fn not_served<'a>(cases: &'a [(&'a str, Result<String, String>)]) -> Vec<&'a (&'a str, Result<String, String>)> {
    cases.iter().filter(|(_, next)| !next.as_deref().is_ok_and(|status| status.starts_with("HTTP/1.1 405 "))).collect()
}

/// The body of the DAV cases and of the 405: the XML of a DAV REPORT (the routes refuse before they parse it).
const BODY: &[u8] = b"<D:sync-collection xmlns:D=\"DAV:\"/>";

/// The body of the auth case: a JSON object (the route refuses before it parses it).
const JSON_BODY: &[u8] = b"{\"name\":\"late\"}";

/// An API token of the default prefix `fb_pat` that the server does not know.
const UNKNOWN_TOKEN: &str = "fb_pat_abcdefghijkl_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// The auth case: `POST /api/auth/admin/users` with an API token that the server does not know. The guard of
/// `/api/auth` refuses it (401 `invalid_token`) before it reads the body; the guard reads the body of each request that
/// it lets through.
fn auth_401(port: u16) -> Result<String, String> {
    let extra = format!("{JSON}Authorization: Bearer {UNKNOWN_TOKEN}\r\n");
    late_body(port, &head("POST", "/api/auth/admin/users", &extra, JSON_BODY.len()), 401, JSON_BODY)
}

/// A body that comes after the answer of a refusal keeps the connection, for a 404 of DAV, a 401 of Basic, a 401 of a
/// core handler (`POST /api/auth/admin/users` with an unknown `fb_pat_` API token) and a 405 of a core route. The twin:
/// a body over the byte bound closes the connection after the answer, as before the layer.
#[test]
fn a_late_body_after_a_refusal_keeps_the_connection() {
    let dav = DavApp::start();
    let port = dav.server.port();

    let missing = format!("/dav/files/{}/drive/Missing/", dav.seeded.bob);
    let folder = format!("/dav/files/{}/drive/", dav.seeded.bob);
    let cases = [
        ("a DAV 404", late_body(port, &head("REPORT", &missing, &format!("{XML}{}", bob_basic()), BODY.len()), 404, BODY)),
        ("a Basic 401", late_body(port, &head("PROPFIND", &folder, &format!("{XML}Depth: 0\r\n"), BODY.len()), 401, BODY)),
        ("an auth 401", auth_401(port)),
        ("a core 405", late_body(port, &head("POST", "/ws", XML, BODY.len()), 405, BODY)),
    ];
    let failed = not_served(&cases);
    assert!(failed.is_empty(), "the next request after a late body is not served: {failed:?}");

    let over = usize::try_from(LINGER_BYTES).unwrap() + 1;
    let next = late_body(port, &head("POST", "/ws", XML, over), 405, &vec![b'x'; over]);
    assert!(next.is_err(), "a late body over the byte bound closes the connection: {next:?}");
}

/// The same on `ferrobase dev`, whose server is not the one of `serve` (`dev::serve_until_stop`): a 403 of the dev
/// guard (an `Origin` of another site) and a 405 of a core route. The auth case is not here: the dev server reads the
/// body of a request to `/api/auth` before the guard of auth sees it.
#[test]
fn a_late_body_after_a_refusal_keeps_the_connection_in_dev() {
    let (_dir, app, data) = dev_server::dev_copy();
    let server = dev_server::start_dev(&app, &data, &[]);
    let port: u16 = server.url.rsplit(':').next().unwrap().trim_end_matches('/').parse().unwrap();
    let cases = [
        (
            "a 403 of the dev guard",
            late_body(port, &head("POST", "/ws", &format!("{XML}Origin: http://other.test\r\n"), BODY.len()), 403, BODY),
        ),
        ("a core 405", late_body(port, &head("POST", "/ws", XML, BODY.len()), 405, BODY)),
    ];
    let failed = not_served(&cases);
    assert!(failed.is_empty(), "the next request after a late body is not served in dev: {failed:?}");
}
