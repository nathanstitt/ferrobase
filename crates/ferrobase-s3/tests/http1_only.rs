//! Part 1e-7, ruling 2: the workspace turns on `reqwest/http2` for push, and the client of the S3 store offers HTTP/1.1
//! only (no `h2` in the ALPN of its ClientHello). The twin: a client with the defaults offers `h2`, so the check can fail.
use ferrobase_s3::http_client;
use ferrobase_testlog::hello::HelloListener;

#[tokio::test]
async fn the_s3_client_offers_http1_only() {
    let hello = HelloListener::start();
    let client = http_client().expect("a client");
    // The listener closes the connection after the hello: the request fails.
    assert!(client.get(format!("https://127.0.0.1:{}/", hello.port())).send().await.is_err());
    assert_eq!(hello.alpn(), ["http/1.1"]);
}

#[tokio::test]
async fn a_client_with_the_defaults_offers_h2() {
    let hello = HelloListener::start();
    let client = ferrobase_client_tls::builder().expect("the TLS").no_proxy().build().expect("a client");
    assert!(client.get(format!("https://127.0.0.1:{}/", hello.port())).send().await.is_err());
    assert_eq!(hello.alpn(), ["h2", "http/1.1"]);
}
