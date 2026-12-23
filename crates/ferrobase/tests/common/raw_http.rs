//! A raw HTTP/1.1 request to a test server, written by hand because a client library cleans up `..` before it sends the
//! path.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;

use super::Server;

/// An answer: the status, the headers (names in lower case) and the body bytes.
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    /// The value of the header `name` (lower case), when the answer has it.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// The body as text (lossy).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body as JSON; a body that is not JSON fails the test and shows the body.
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {:?}", self.text()))
    }
}

/// A raw request with no body.
pub fn request(server: &Server, method: &str, path: &str, headers: &[(&str, &str)]) -> Reply {
    request_with_body(server, method, path, headers, b"")
}

/// [`request`] with a body; a body that is not empty gets its `Content-Length`.
pub fn request_with_body(server: &Server, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Reply {
    let (mut reader, status, headers) = send(server, method, path, headers, body);
    let mut body = Vec::new();
    reader.read_to_end(&mut body).unwrap();
    Reply { status, headers, body }
}

/// Sends the request on a new connection (`Connection: close`) and reads only the head: the status, the headers (names
/// in lower case) and the connection at the start of the body, for a test that reads the body in parts.
pub fn send(
    server: &Server,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (BufReader<TcpStream>, u16, Vec<(String, String)>) {
    let mut stream = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    let mut text = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() {
        text.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    text.push_str("\r\n");
    let mut bytes = text.into_bytes();
    bytes.extend_from_slice(body);
    stream.write_all(&bytes).unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let status = line.split(' ').nth(1).unwrap_or_else(|| panic!("no status line: {line:?}")).parse().unwrap();
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap_or_else(|| panic!("a header line with no colon: {line:?}"));
        head.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }
    (reader, status, head)
}
