//! The tests that need root (plan 9-2, Global Constraints, "Tests that need root"). Each test of this file has
//! `#[ignore = "needs root: see the header of tests/root_uid.rs"]`: an agent never runs them with sudo, and CI does not
//! run ignored tests. Each has a twin of its logic that runs without root in another file.
//!
//! The owner runs them on brokkr with these two commands:
//!
//! ```sh
//! /Users/nas/code/vendor/bin/buri-run /Users/nas/code/ferrobase-shards-9-2 -- env CARGO_BUILD_JOBS=16 sh -c 'cargo build -p ferrobase --features test-support && cargo test -p ferrobase-router --test integration --no-run 2>&1 | tee /dev/stderr | sed -n "s|.*Executable tests/main.rs (\(.*\))|\1|p" > target/router-root-tests.path'
//! ssh -t nas@brokkr 'cd /srv/ferrobase/wt/ferrobase-shards-9-2 && sudo "$(cat target/router-root-tests.path)" --ignored root_uid::'
//! ```
//!
//! The tests come with the tasks that need them (RU1-RU6, RH1-RH4).
use std::{
    os::unix::{fs::PermissionsExt as _, process::CommandExt as _},
    path::Path,
    sync::Arc,
};

use ferrobase_router::{
    admin::{self, ADMIN_SOCKET, Admin, NoHooks},
    root::Root,
    settings::{PrivMode, RouterSettings},
    store::Store,
};
use ferrobase_sync::{test_support::HANG_GUARD, time::SystemTimer};

use crate::common::{MINIMAL, private_dir};

/// The uid that the router of RU5 compares its peers with: no passwd entry is needed.
const ROUTER_UID: u32 = 3_999_000;

/// A uid of the range of the shards of RU5.
const RANGE_UID: u32 = 3_999_100;

/// Runs `ferrobase-router --root <root> org list` as a child with the uid and gid `uid` (`None`: as the test, root).
async fn list_as(root: &Path, uid: Option<u32>) -> std::process::Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ferrobase-router"));
    command.arg("--root").arg(root).args(["org", "list"]);
    if let Some(uid) = uid {
        command.uid(uid).gid(uid);
    }
    let output = tokio::process::Command::from(command).kill_on_drop(true).output();
    tokio::time::timeout(HANG_GUARD, output).await.expect("the CLI ended").unwrap()
}

/// RU5 (checklist 24 and 54; the twin is A2 of `tests/admin.rs`): a child with a uid of the shard range is refused by
/// `admin.sock` (the router closes the connection with no answer); root and the router's own uid are accepted. The
/// test opens the directories and the socket to each uid, so that the connect of the range uid reaches the peer check
/// and is not stopped by a mode.
#[tokio::test]
#[ignore = "needs root: see the header of tests/root_uid.rs"]
async fn ru5_admin_sock_refuses_a_range_uid() {
    assert_eq!(nix::unistd::geteuid().as_raw(), 0, "RU5 runs as root");
    let parent = private_dir();
    let root_path = parent.path().join("root");
    std::fs::create_dir(&root_path).unwrap();
    std::fs::set_permissions(&root_path, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root_path.join("router.toml"), MINIMAL).unwrap();
    std::fs::set_permissions(root_path.join("router.toml"), std::fs::Permissions::from_mode(0o600)).unwrap();
    let root = Root::check(&root_path, PrivMode::Direct).unwrap();
    let store = Store::open(&root).unwrap();
    let settings = RouterSettings::load(root.path()).unwrap();
    let admin = Admin::start(store, &settings, Arc::new(NoHooks), Arc::new(SystemTimer)).await.unwrap();
    let listener = admin::bind(&root).unwrap();
    for dir in [parent.path(), root.path(), &root.path().join("control")] {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o711)).unwrap();
    }
    std::fs::set_permissions(root.path().join(ADMIN_SOCKET), std::fs::Permissions::from_mode(0o666)).unwrap();
    let server = ferrobase_spawn::spawn(admin::serve_as(listener, Arc::new(admin), ROUTER_UID));

    let range = list_as(root.path(), Some(RANGE_UID)).await;
    assert!(!range.status.success() && range.stdout.is_empty(), "{range:?}");
    assert!(String::from_utf8_lossy(&range.stderr).contains("closed"), "{range:?}");
    for uid in [None, Some(ROUTER_UID)] {
        let accepted = list_as(root.path(), uid).await;
        assert!(accepted.status.success(), "{uid:?}: {accepted:?}");
    }
    server.abort();
}
