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

/// The env variable of the fake shard child: `<config socket>\n<http socket>\n<listen socket>\n<FIFO>`. The fake
/// `ferrobase` of RU2 and RU3 sets it on the command of the child.
pub const FAKE_SHARD_ENV: &str = "FERROBASE_ROUTER_ROOT_TEST_FAKE_SHARD";

/// The name of [`fake_shard_child`] for `--exact`.
pub const FAKE_SHARD_TEST: &str = "root_harness::fake_shard_child";

/// The fake shard child of RU2 and RU3: with the uid of its slot (the helper starts the fake `ferrobase`, which starts
/// this child), it binds a `FakeShard` on the three socket paths, gives them the mode 0660 (the router reaches them
/// through their group, ruling 42), writes one line into the FIFO, and lives until the helper stops the shard.
#[tokio::test]
#[ignore = "a harness of tests/root_uid.rs: only the root tests start it, as a child"]
async fn fake_shard_child() {
    use std::{os::unix::fs::PermissionsExt as _, path::Path, sync::Arc};

    use ferrobase_router::test_support::FakeShard;
    use ferrobase_sync::time::{SystemTimer, Timer};

    let spec = std::env::var(FAKE_SHARD_ENV).expect("the fake shard runs only as a child of a root test of tests/root_uid.rs");
    let paths: Vec<&str> = spec.lines().collect();
    let &[config, http, listen, bound] = paths.as_slice() else { panic!("four paths: {spec}") };
    let timer: Arc<dyn Timer> = Arc::new(SystemTimer);
    let _fake = FakeShard::bind(Path::new(config), Path::new(http), Path::new(listen), timer).unwrap();
    for socket in [config, http, listen] {
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o660)).unwrap();
    }
    std::fs::write(bound, "bound\n").unwrap();
    std::future::pending::<()>().await;
}

/// The env variable of the lifecycle child: `<root>\n<the text of router.toml>`. RU2 and RU3 set it on the `Command`
/// of the child, never on their own process.
pub const LIFECYCLE_ENV: &str = "FERROBASE_ROUTER_ROOT_TEST_LIFECYCLE";

/// The name of [`lifecycle_child`] for `--exact`.
pub const LIFECYCLE_TEST: &str = "root_harness::lifecycle_child";

/// The lifecycle child of RU2 and RU3: with the router's uid, it checks the root, connects to the real helper of the
/// root as the router does, and runs `Lifecycle`. It reads one command a line from stdin and writes one JSON line for
/// each: `make <slug> <plan> <n>` makes an `active` org with the build key of `n` and the hash of its org files;
/// `get <slug>` opens the org (`{"slot":…,"pid":…}`); `close <slug>` closes it (`{"closed":…}`).
#[tokio::test]
#[ignore = "a harness of tests/root_uid.rs: only the root tests start it, as a child"]
async fn lifecycle_child() {
    use std::sync::Arc;

    use ferrobase_router::{
        builds::Builds,
        lifecycle::Lifecycle,
        org_files::OrgFiles,
        place::Placement,
        privileged::Privileged,
        root::Root,
        settings::{PrivMode, RouterSettings},
        store::{NewOrg, OrgStatus, Store},
        supervise::Shards,
    };
    use ferrobase_sync::time::{SystemTimer, Timer};
    use tokio::io::AsyncBufReadExt as _;

    let spec = std::env::var(LIFECYCLE_ENV).expect("the lifecycle child runs only as a child of a root test of tests/root_uid.rs");
    let (root, text) = spec.split_once('\n').unwrap();
    let settings = Arc::new(RouterSettings::parse(root.into(), text).unwrap());
    let checked = Root::check(&settings.root, PrivMode::Helper).unwrap();
    let store = Store::open(&checked).unwrap();
    let timer: Arc<dyn Timer> = Arc::new(SystemTimer);
    let privileged = Arc::new(Privileged::start(PrivMode::Helper, &settings, Arc::clone(&timer)).await.unwrap());
    let shards = Shards::new(&settings, Arc::clone(&privileged), Arc::clone(&timer)).unwrap();
    let builds =
        Builds::start(Arc::clone(&settings), Arc::clone(&privileged), shards.clone(), store.clone(), Arc::clone(&timer)).await.unwrap();
    let placement = Placement::new(&settings, shards.clone(), [1; 32], Arc::clone(&timer));
    let stamps = builds.clone();
    let lifecycle = Lifecycle::new(Arc::clone(&settings), store.clone(), placement, builds, privileged, shards, timer);
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await.unwrap() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let answer = match words.as_slice() {
            &["make", slug, plan, n] => {
                let n: u8 = n.parse().unwrap();
                let new = NewOrg { slug: slug.into(), plan: plan.into(), app: "one".into(), hidden: false };
                store.create_org(new, 1_000_000).await.unwrap();
                store.set_status(slug, OrgStatus::Active).await.unwrap();
                let row = store.org_by_slug(slug).await.unwrap().unwrap();
                let hash = OrgFiles::hash(&row, &settings.plans[plan], &settings).unwrap();
                store.set_build(slug, &format!("{n:064x}-{n:016x}"), &stamps.stamp(&hash)).await.unwrap();
                serde_json::json!({ "made": slug })
            }
            &["get", slug] => {
                let request = lifecycle.get(slug).await.unwrap();
                serde_json::json!({ "slot": request.shard().slot.map(|slot| slot.0), "pid": request.shard().pid })
            }
            &["close", slug] => serde_json::json!({ "closed": lifecycle.close(slug).await.unwrap() }),
            other => panic!("an unknown command: {other:?}"),
        };
        println!("{answer}");
    }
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
