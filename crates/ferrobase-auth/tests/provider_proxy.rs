//! The client of the OIDC providers reads no proxy from the environment (a proxy would get the request of a provider and
//! its answer, and bypass the check of the URL). The env of the process is set by the parent test for a child process.
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

use ferrobase_auth::oidc::client::ProviderHttp;
use ferrobase_sync::test_support::TestClock;

const CHILD: &str = "FERROBASE_T1_PROVIDER_CHILD";

/// A loopback server that answers each request with `{}` and counts the connections.
fn json_server() -> (u16, std::sync::mpsc::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
    let port = listener.local_addr().expect("an address").port();
    let (seen, connections) = std::sync::mpsc::channel();
    ferrobase_spawn::spawn_thread(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut head = Vec::new();
            let mut byte = [0_u8; 1];
            while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) {
                head.push(byte[0]);
            }
            // The count comes before the answer: the client reads the count as soon as it has the answer, so a count
            // sent after the write can arrive too late.
            let _ = seen.send(());
            let _ =
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        }
    });
    (port, connections)
}

#[tokio::test]
async fn a_proxy_in_the_env_does_not_divert_a_provider_request() {
    if std::env::var_os(CHILD).is_some() {
        let (port, connections) = json_server();
        let base = format!("http://127.0.0.1:{port}");
        let http = ProviderHttp::new(Arc::new(TestClock::at(1_800_000_000_000)), Some(&base)).expect("a client");
        let answered = http.get_json(&format!("{base}/jwks")).await.is_ok();
        println!("DIRECT={}", answered && connections.try_recv().is_ok());
        return;
    }
    // The proxy is a server too: a diverted request shows there.
    let (proxy_port, proxied) = json_server();
    let proxy_url = format!("http://127.0.0.1:{proxy_port}");
    let output = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", "provider_proxy::a_proxy_in_the_env_does_not_divert_a_provider_request", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .env("HTTP_PROXY", &proxy_url)
        .env("http_proxy", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .output()
        .expect("the child ran");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "the child failed: {stdout}");
    assert!(stdout.contains("DIRECT=true"), "the request went to the provider host: {stdout}");
    assert!(proxied.try_recv().is_err(), "the proxy of the env got nothing");
}
