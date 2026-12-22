//! The harness of the root tests of `tests/root_uid.rs`: a child that a root test starts with `Command::uid`, so that a
//! client has another uid than the test. It is not a test: it is `#[ignore]` and outside the filter `root_uid::` of the
//! owner's command, and it fails when it is started without its env variable.
use tokio::net::UnixStream;

/// The env variable of the proxy: `<listen path>\n<target path>`. The root tests set it on the `Command` of the child,
/// never on their own process.
pub const PROXY_ENV: &str = "FERROBASE_ROUTER_ROOT_TEST_PROXY";

/// The line that the proxy writes when it listens.
pub const PROXY_READY: &str = "proxy-ready";

/// The name of [`proxy_child`] for `--exact`.
pub const PROXY_TEST: &str = "root_harness::proxy_child";

/// The proxy: it listens on the listen path, writes [`PROXY_READY`], takes one connection, connects to the target path
/// with its own uid and gid, and copies the bytes both ways until one side ends. A failed connect closes the taken
/// connection with no byte.
#[tokio::test]
#[ignore = "a harness of tests/root_uid.rs: only the root tests start it, as a child"]
async fn proxy_child() {
    let spec = std::env::var(PROXY_ENV).expect("the proxy runs only as a child of a root test of tests/root_uid.rs");
    let (listen, target) = spec.split_once('\n').unwrap();
    let listener = tokio::net::UnixListener::bind(listen).unwrap();
    println!("{PROXY_READY}");
    let (mut taken, _) = listener.accept().await.unwrap();
    let Ok(mut out) = UnixStream::connect(target).await else { return };
    let _ = tokio::io::copy_bidirectional(&mut taken, &mut out).await;
}
