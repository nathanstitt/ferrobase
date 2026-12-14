//! Part 1e-7, ruling 2: the workspace turns on `reqwest/http2` for push, and the client of the OIDC providers offers
//! HTTP/1.1 only (no `h2` in the ALPN of its ClientHello).
use std::sync::Arc;

use ferrobase_auth::oidc::client::ProviderHttp;
use ferrobase_sync::test_support::TestClock;
use ferrobase_testlog::hello::HelloListener;

#[tokio::test]
async fn the_provider_client_offers_http1_only() {
    let hello = HelloListener::start();
    let http = ProviderHttp::new(Arc::new(TestClock::at(1_800_000_000_000)), None).expect("a client");
    // The listener closes the connection after the hello: the request fails.
    http.get_json(&format!("https://127.0.0.1:{}/jwks", hello.port())).await.expect_err("no TLS server answers");
    assert_eq!(hello.alpn(), ["http/1.1"]);
}
