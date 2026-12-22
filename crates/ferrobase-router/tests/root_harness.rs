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

/// The env variable of the shards child: `<root>\n<the text of router.toml>`. RU1 sets it on the `Command` of the
/// child, never on its own process.
pub const SHARDS_ENV: &str = "FERROBASE_ROUTER_ROOT_TEST_SHARDS";

/// The name of [`shards_child`] for `--exact`.
pub const SHARDS_TEST: &str = "root_harness::shards_child";

/// The shards child of RU1: with the router's uid, it connects to the real helper of the root as the router does
/// (`Privileged::start` in `Helper` mode), starts one shard with `Shards`, writes one line
/// `{"pid":…,"name":…,"generation":…,"slot":…}`, and waits until the test kills it. Its end closes the connection to the
/// helper, which stops the shard.
#[tokio::test]
#[ignore = "a harness of tests/root_uid.rs: only the root tests start it, as a child"]
async fn shards_child() {
    use std::sync::Arc;

    use ferrobase_router::{
        privileged::Privileged,
        settings::{PrivMode, RouterSettings},
        supervise::{ShardKey, Shards},
    };
    use ferrobase_sync::time::{SystemTimer, Timer};

    let spec = std::env::var(SHARDS_ENV).expect("the shards child runs only as a child of a root test of tests/root_uid.rs");
    let (root, text) = spec.split_once('\n').unwrap();
    let settings = RouterSettings::parse(root.into(), text).unwrap();
    let timer: Arc<dyn Timer> = Arc::new(SystemTimer);
    let privileged = Arc::new(Privileged::start(PrivMode::Helper, &settings, Arc::clone(&timer)).await.unwrap());
    let shards = Shards::new(&settings, privileged, timer).unwrap();
    let key = ShardKey { app: "/srv/apps/one".into(), binary: [1; 32] };
    let handle = shards.start(&key, 1).await.unwrap();
    let line = serde_json::json!({
        "pid": handle.pid,
        "name": handle.name,
        "generation": handle.generation,
        "slot": handle.slot.map(|slot| slot.0),
    });
    println!("{line}");
    std::future::pending::<()>().await;
}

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
