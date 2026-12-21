//! The HTTP client of the S3 store (ruling 6): no redirect, no proxy, timeouts that fit a part upload.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ferrobase_s3::client::{CONNECT_TIMEOUT, READ_TIMEOUT};
use ferrobase_s3::{S3Error, http_client};
use ferrobase_sync::test_support::HANG_GUARD;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A listener that counts the connections that it accepts and answers each with `reply`.
async fn listener(reply: String) -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
    let address = listener.local_addr().expect("address");
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    ferrobase_spawn::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            let reply = reply.clone();
            ferrobase_spawn::spawn(async move {
                let mut buffer = [0_u8; 4096];
                let _ = stream.read(&mut buffer).await;
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (address, hits)
}

#[test]
fn the_timeouts_fit_a_part_upload() {
    // reqwest 0.13 runs the read timeout from the send to the response headers and does not reset it on upload
    // progress, so it must be above the 120 s that ruling 7 gives a part PUT.
    assert!(READ_TIMEOUT >= Duration::from_secs(150), "{READ_TIMEOUT:?}");
    assert!(CONNECT_TIMEOUT <= Duration::from_secs(10));
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let (target, target_hits) = listener("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_string()).await;
    let redirect = format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{target}/x\r\nContent-Length: 0\r\n\r\n");
    let (redirecting, redirecting_hits) = listener(redirect).await;
    let client = http_client().expect("client");
    let answer = client.get(format!("http://{redirecting}/y")).send().await.expect("an answer");
    assert_eq!(answer.status().as_u16(), 307);
    assert_eq!(redirecting_hits.load(Ordering::SeqCst), 1);
    assert_eq!(target_hits.load(Ordering::SeqCst), 0, "the second host got a request");

    // The twin: a client with the default policy follows it.
    let following = ferrobase_client_tls::builder().expect("the TLS").no_proxy().build().expect("client");
    let followed = following.get(format!("http://{redirecting}/y")).send().await.expect("an answer");
    assert_eq!(followed.status().as_u16(), 200);
    assert_eq!(target_hits.load(Ordering::SeqCst), 1);
}

/// The child of `the_proxy_of_the_environment_is_not_used`: it runs with the proxy variables set.
#[tokio::test]
async fn proxy_child() {
    let (Ok(mode), Ok(target)) = (std::env::var("S3_CLIENT_CHILD"), std::env::var("S3_CLIENT_TARGET")) else {
        return;
    };
    let url = format!("http://{target}/");
    if mode == "direct" {
        let answer = http_client().expect("client").get(url).send().await.expect("a direct answer");
        assert_eq!(answer.status().as_u16(), 200);
    } else {
        // The default client uses the proxy: its answer is the one of the fake proxy or an error.
        let _ = ferrobase_client_tls::builder().expect("the TLS").build().expect("a client").get(url).send().await;
    }
}

async fn run_child(mode: &str, proxy: SocketAddr, target: SocketAddr) -> std::process::ExitStatus {
    let proxy = format!("http://{proxy}");
    let mut child = tokio::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args(["--exact", "client::proxy_child", "--nocapture"])
        .env("S3_CLIENT_CHILD", mode)
        .env("S3_CLIENT_TARGET", target.to_string())
        .env("HTTP_PROXY", &proxy)
        .env("http_proxy", &proxy)
        .env("HTTPS_PROXY", &proxy)
        .env("https_proxy", &proxy)
        .env("ALL_PROXY", &proxy)
        .env("all_proxy", &proxy)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .kill_on_drop(true)
        .spawn()
        .expect("the child starts");
    tokio::time::timeout(HANG_GUARD, child.wait()).await.expect("the child ends").expect("a status")
}

#[tokio::test]
async fn the_proxy_of_the_environment_is_not_used() {
    let (target, target_hits) = listener("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_string()).await;
    let (proxy, proxy_hits) = listener("HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n".to_string()).await;

    // The twin first: the default client goes through the proxy, so the fake proxy sees a connection.
    assert!(run_child("control", proxy, target).await.success());
    assert!(proxy_hits.load(Ordering::SeqCst) >= 1, "the control did not use the proxy");
    let after_control = proxy_hits.load(Ordering::SeqCst);

    assert!(run_child("direct", proxy, target).await.success(), "the child failed");
    assert_eq!(proxy_hits.load(Ordering::SeqCst), after_control, "the client used the proxy");
    assert_eq!(target_hits.load(Ordering::SeqCst), 1, "the client did not connect to the target");
}

#[tokio::test]
async fn a_reset_connection_is_a_connect_kind() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
    let address = listener.local_addr().expect("address");
    ferrobase_spawn::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }
    });
    let client = http_client().expect("client");
    let error = client.get(format!("http://{address}/x?X-Amz-Signature=marker-reset")).send().await.expect_err("a reset");
    assert!(error.is_request(), "the fixture must give a request error: {error:?}");
    let kind = S3Error::of_reqwest(&error);
    assert_eq!(kind, S3Error::Connect);
    assert!(!kind.to_string().contains("marker-reset"));
}
