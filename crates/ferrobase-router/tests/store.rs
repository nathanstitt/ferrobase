//! Task 2: the control store of the router (ruling 4): orgs, operations and events in `<root>/control/router.sqlite`.
use std::{
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use ferrobase_router::{
    root::Root,
    settings::PrivMode,
    store::{NewOrg, OrgStatus, RESERVED_SLUGS, STORE_FILE, STORE_VERSION, Store, StoreError},
};

use crate::common::{MINIMAL, private_dir};

/// A checked root of the test in `parent`, `Direct` mode.
fn new_root(parent: &tempfile::TempDir) -> Root {
    let root = parent.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("router.toml"), MINIMAL).unwrap();
    std::fs::set_permissions(root.join("router.toml"), std::fs::Permissions::from_mode(0o600)).unwrap();
    Root::check(&root, PrivMode::Direct).unwrap()
}

/// The new org `slug` of the plan `small` and the app `main`.
fn new_org(slug: &str) -> NewOrg {
    NewOrg { slug: slug.to_owned(), plan: "small".to_owned(), app: "main".to_owned(), hidden: false }
}

/// The path of the store file in `dir`.
fn file_in(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("router.sqlite")
}

/// Sets `PRAGMA user_version` of the database file `path` to `version`.
fn set_version(path: &Path, version: u32) {
    let conn = ferrobase_data::connection::open(path).unwrap();
    // A pragma takes no bound value; each version of the test is its own static text.
    match version {
        1 => conn.execute_batch("PRAGMA user_version = 1").unwrap(),
        2 => conn.execute_batch("PRAGMA user_version = 2").unwrap(),
        99 => conn.execute_batch("PRAGMA user_version = 99").unwrap(),
        other => panic!("no text for version {other}"),
    }
}

/// The `user_version` of the database file `path`.
fn version_of(path: &Path) -> u32 {
    let conn = ferrobase_data::connection::open(path).unwrap();
    conn.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap()
}

/// T1: a created org reads back with each field, its `app` too, also after a reopen of the store. The file is 0600.
#[tokio::test]
async fn t1_create_and_read() {
    let parent = private_dir();
    let root = new_root(&parent);
    let store = Store::open(&root).unwrap();
    let path = root.path().join(STORE_FILE);
    assert_eq!(STORE_FILE, "control/router.sqlite");
    assert_eq!(std::fs::symlink_metadata(&path).unwrap().mode() & 0o7777, 0o600);

    let created = store.create_org(NewOrg { hidden: true, ..new_org("acme") }, 1_700_000_000_123).await.unwrap();
    assert_eq!(created.slug, "acme");
    assert_eq!(created.status, OrgStatus::Provisioning);
    assert_eq!(created.plan, "small");
    assert_eq!(created.app, "main");
    assert!(created.hidden);
    assert_eq!(created.build_key, None);
    assert_eq!(created.inputs_hash, None);
    assert_eq!(created.created_at, 1_700_000_000_123);
    assert!(!created.purged);
    assert!(ferrobase_data::names::is_ulid(&created.id), "{}", created.id);

    let other = store.create_org(NewOrg { app: "second".to_owned(), ..new_org("beta") }, 5).await.unwrap();
    assert_ne!(other.id, created.id);
    assert_eq!(store.org_by_slug("acme").await.unwrap(), Some(created.clone()));
    assert_eq!(store.org_by_slug("nobody").await.unwrap(), None);
    assert_eq!(store.orgs().await.unwrap(), vec![created.clone(), other.clone()]);

    store.set_build("acme", "abc123-0123456789abcdef", "hash-1").await.unwrap();
    store.set_plan("acme", "large").await.unwrap();
    store.set_hidden("acme", false).await.unwrap();
    let changed = store.org_by_slug("acme").await.unwrap().unwrap();
    assert_eq!(changed.build_key.as_deref(), Some("abc123-0123456789abcdef"));
    assert_eq!(changed.inputs_hash.as_deref(), Some("hash-1"));
    assert_eq!(changed.plan, "large");
    assert!(!changed.hidden);
    assert_eq!(changed.app, "main");
    drop(store);

    let again = Store::open(&root).unwrap();
    assert_eq!(again.org_by_slug("acme").await.unwrap(), Some(changed));
    assert_eq!(again.org_by_slug("beta").await.unwrap().unwrap().app, "second");
    assert_eq!(again.orgs().await.unwrap().len(), 2);
}

/// T2: a used slug is `slug_taken`; the twin, another slug, passes.
#[tokio::test]
async fn t2_a_used_slug_is_taken() {
    let dir = private_dir();
    let store = Store::open_file(&file_in(&dir)).unwrap();
    store.create_org(new_org("acme"), 1).await.unwrap();
    let error = store.create_org(new_org("acme"), 2).await.unwrap_err();
    assert!(matches!(error, StoreError::SlugTaken), "{error:?}");
    assert_eq!(error.code(), "slug_taken");
    store.create_org(new_org("acme-2"), 3).await.unwrap();
    assert_eq!(store.orgs().await.unwrap().len(), 2);
}

/// T3: each reserved slug of ruling 6 and each slug that starts with `archived-` is `slug_reserved`; the twin `acme`
/// passes.
#[tokio::test]
async fn t3_a_reserved_slug_is_refused() {
    let expected = ["admin", "www", "services", "imap", "smtp", "api", "mail", "mx", "archived", "autoconfig", "autodiscover", "mta-sts"];
    assert_eq!(
        RESERVED_SLUGS.iter().copied().collect::<std::collections::BTreeSet<_>>(),
        expected.iter().copied().collect::<std::collections::BTreeSet<_>>()
    );
    let dir = private_dir();
    let store = Store::open_file(&file_in(&dir)).unwrap();
    for slug in expected.iter().copied().chain(["archived-x", "archived-", "archived-acme"]) {
        let error = store.create_org(new_org(slug), 1).await.unwrap_err();
        assert!(matches!(error, StoreError::SlugReserved), "{slug}: {error:?}");
        assert_eq!(error.code(), "slug_reserved");
        assert!(matches!(ferrobase_router::store::check_slug(slug), Err(StoreError::SlugReserved)), "{slug}");
    }
    assert!(store.orgs().await.unwrap().is_empty());
    for slug in ["acme", "archive", "my-archived-x", "wwww", "mails"] {
        ferrobase_router::store::check_slug(slug).unwrap();
        store.create_org(new_org(slug), 1).await.unwrap();
    }
}

/// T4: a slug that fails `is_org_name` is `invalid_slug`; the twin, a good slug, passes.
#[tokio::test]
async fn t4_a_bad_slug_is_invalid() {
    let dir = private_dir();
    let store = Store::open_file(&file_in(&dir)).unwrap();
    let long = "a".repeat(64);
    for slug in ["", "-acme", "Acme", "ac_me", "ac.me", "ac/me", "../x", "ac me", "é", long.as_str()] {
        assert!(!ferrobase_shard_protocol::is_org_name(slug), "{slug}");
        let error = store.create_org(new_org(slug), 1).await.unwrap_err();
        assert!(matches!(error, StoreError::InvalidSlug), "{slug}: {error:?}");
        assert_eq!(error.code(), "invalid_slug");
    }
    assert!(store.orgs().await.unwrap().is_empty());
    let longest = "a".repeat(63);
    for slug in ["acme", "0acme", "a-b-", longest.as_str()] {
        store.create_org(new_org(slug), 1).await.unwrap();
    }
    assert_eq!(store.orgs().await.unwrap().len(), 4);
}

/// T5: the status moves through each value; `archived` and a purge free nothing: the slug stays taken. A change of an
/// unknown slug is `unknown_org`.
#[tokio::test]
async fn t5_the_status_moves_and_frees_nothing() {
    let dir = private_dir();
    let store = Store::open_file(&file_in(&dir)).unwrap();
    store.create_org(new_org("acme"), 1).await.unwrap();
    for status in [OrgStatus::Active, OrgStatus::Suspended, OrgStatus::Active, OrgStatus::Archived] {
        store.set_status("acme", status).await.unwrap();
        assert_eq!(store.org_by_slug("acme").await.unwrap().unwrap().status, status);
    }
    assert!(matches!(store.create_org(new_org("acme"), 2).await, Err(StoreError::SlugTaken)));

    store.set_status("acme", OrgStatus::Purging).await.unwrap();
    assert_eq!(store.org_by_slug("acme").await.unwrap().unwrap().status, OrgStatus::Purging);
    store.set_purged("acme", 77).await.unwrap();
    let purged = store.org_by_slug("acme").await.unwrap().unwrap();
    assert_eq!(purged.status, OrgStatus::Archived);
    assert!(purged.purged);
    // B6: the event `purged` is in the same write.
    let events: Vec<(String, i64)> = store.events(&purged.id).await.unwrap().into_iter().map(|event| (event.kind, event.at)).collect();
    assert_eq!(events.last(), Some(&("purged".to_string(), 77)), "{events:?}");
    assert!(matches!(store.create_org(new_org("acme"), 3).await, Err(StoreError::SlugTaken)));
    assert_eq!(store.orgs().await.unwrap().len(), 1);

    for status in [OrgStatus::Provisioning, OrgStatus::Active, OrgStatus::Suspended, OrgStatus::Archived, OrgStatus::Purging] {
        assert_eq!(OrgStatus::parse(status.as_str()), Some(status));
    }
    assert_eq!(OrgStatus::parse("deleted"), None);

    let error = store.set_status("nobody", OrgStatus::Active).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownOrg), "{error:?}");
    assert_eq!(error.code(), "unknown_org");
    assert!(matches!(store.set_plan("nobody", "small").await, Err(StoreError::UnknownOrg)));
    assert!(matches!(store.set_hidden("nobody", true).await, Err(StoreError::UnknownOrg)));
    assert!(matches!(store.set_build("nobody", "k", "h").await, Err(StoreError::UnknownOrg)));
    assert!(matches!(store.set_purged("nobody", 1).await, Err(StoreError::UnknownOrg)));
}

/// T6: the events of an org come back in the order of their writes, with no event of another org.
#[tokio::test]
async fn t6_events_in_order() {
    let dir = private_dir();
    let store = Store::open_file(&file_in(&dir)).unwrap();
    let acme = store.create_org(new_org("acme"), 1).await.unwrap();
    let beta = store.create_org(new_org("beta"), 1).await.unwrap();
    // The times go back on purpose: the order is the order of the writes, not of the times.
    store.add_event(&acme.id, "open", 30, None).await.unwrap();
    store.add_event(&beta.id, "open", 25, None).await.unwrap();
    store.add_event(&acme.id, "close", 20, Some("idle")).await.unwrap();
    store.add_event(&acme.id, "crash", 10, Some("exit 70")).await.unwrap();
    let events = store.events(&acme.id).await.unwrap();
    let seen: Vec<_> = events.iter().map(|event| (event.kind.as_str(), event.at, event.detail.as_deref())).collect();
    assert_eq!(seen, vec![("open", 30, None), ("close", 20, Some("idle")), ("crash", 10, Some("exit 70"))]);
    assert!(events.iter().all(|event| event.org == acme.id));
    assert!(events.windows(2).all(|pair| pair[0].id < pair[1].id));
    assert_eq!(store.events(&beta.id).await.unwrap().len(), 1);
    assert!(store.events("no-such-org").await.unwrap().is_empty());
    assert!(matches!(store.add_event("no-such-org", "open", 1, None).await, Err(StoreError::UnknownOrg)));
}

/// T7: the writer runs with `synchronous = FULL`; the store has a schema version; a file with a version that the router
/// does not know, a file of another schema, or a file that is not a database stops the open. Twin: the current version
/// opens.
#[tokio::test]
async fn t7_durability_and_schema_version() {
    let dir = private_dir();
    let path = file_in(&dir);
    let store = Store::open_file(&path).unwrap();
    // 2 is FULL (0 OFF, 1 NORMAL, 3 EXTRA).
    assert_eq!(store.writer_synchronous().await.unwrap(), 2);
    store.create_org(new_org("acme"), 1).await.unwrap();
    drop(store);
    assert_eq!(STORE_VERSION, 2);
    assert_eq!(version_of(&path), STORE_VERSION);

    // The twin: the current version opens, and the row is there.
    set_version(&path, 2);
    let store = Store::open_file(&path).unwrap();
    assert!(store.org_by_slug("acme").await.unwrap().is_some());
    drop(store);

    // Version 1 (before `unnamed_builds`) is not moved forward: the router is not released.
    for unknown in [1, 99] {
        set_version(&path, unknown);
        let error = Store::open_file(&path).map(|_| ()).unwrap_err();
        assert!(matches!(error, StoreError::UnknownVersion { found } if found == unknown), "{error:?}");
        assert_eq!(version_of(&path), unknown, "the open changes nothing");
    }
    set_version(&path, 2);
    Store::open_file(&path).unwrap();

    // A file of another schema with version 0 is not taken as a new store.
    let foreign_dir = private_dir();
    let foreign = file_in(&foreign_dir);
    ferrobase_data::connection::open(&foreign).unwrap().execute_batch("CREATE TABLE other (x INTEGER)").unwrap();
    let error = Store::open_file(&foreign).map(|_| ()).unwrap_err();
    assert!(matches!(error, StoreError::Foreign), "{error:?}");

    // A file that is not a database.
    let garbage_dir = private_dir();
    let garbage = file_in(&garbage_dir);
    std::fs::write(&garbage, vec![0x5a_u8; 8192]).unwrap();
    assert!(Store::open_file(&garbage).is_err());

    // A link at the path of the store is refused.
    let link_dir = private_dir();
    let link = file_in(&link_dir);
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let error = Store::open_file(&link).map(|_| ()).unwrap_err();
    assert!(matches!(error, StoreError::NotAFile(_)), "{error:?}");
}

/// T9: a root reached through a link in a parent directory (as `/tmp` on macOS, a link to `/private/tmp`) is checked
/// at its real path, and the store opens below it. A link below the root stays refused: a link at a directory between
/// the root and the store file, and a link at the store file.
#[tokio::test]
async fn t9_a_root_through_a_linked_parent() {
    let parent = private_dir();
    let real = parent.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    let via = parent.path().join("via");
    std::os::unix::fs::symlink(&real, &via).unwrap();
    let linked = via.join("root");
    std::fs::create_dir(&linked).unwrap();
    std::fs::set_permissions(&linked, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(linked.join("router.toml"), MINIMAL).unwrap();
    std::fs::set_permissions(linked.join("router.toml"), std::fs::Permissions::from_mode(0o600)).unwrap();

    let root = Root::check(&linked, PrivMode::Direct).unwrap();
    assert_eq!(root.path(), std::fs::canonicalize(&real).unwrap().join("root"));
    let store = Store::open(&root).unwrap();
    store.create_org(new_org("acme"), 1).await.unwrap();
    drop(store);

    // A link at a directory below the root: the open refuses the path, it does not follow the link.
    let control = root.path().join("control");
    let moved = root.path().join("control-real");
    std::fs::rename(&control, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &control).unwrap();
    assert!(Store::open(&root).is_err(), "a link at control/ below the root is refused");
    std::fs::remove_file(&control).unwrap();
    std::fs::rename(&moved, &control).unwrap();

    // A link at the store file below the root.
    let file = root.path().join(STORE_FILE);
    let target = root.path().join("control/target.sqlite");
    std::fs::rename(&file, &target).unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    let error = Store::open(&root).map(|_| ()).unwrap_err();
    assert!(matches!(error, StoreError::NotAFile(_)), "{error:?}");
}

/// T8: an operation with no end is listed by `open_operations`; an ended operation is not.
#[tokio::test]
async fn t8_open_operations() {
    let dir = private_dir();
    let path = file_in(&dir);
    let store = Store::open_file(&path).unwrap();
    let acme = store.create_org(new_org("acme"), 1).await.unwrap();
    let beta = store.create_org(new_org("beta"), 1).await.unwrap();
    let first = store.start_operation(&acme.id, "install", 10).await.unwrap();
    let second = store.start_operation(&beta.id, "upgrade", 11).await.unwrap();
    let third = store.start_operation(&acme.id, "grant", 12).await.unwrap();
    store.end_operation(first, "done", 20, Some("ok")).await.unwrap();

    let open = store.open_operations().await.unwrap();
    let seen: Vec<_> = open.iter().map(|row| (row.id, row.org.as_str(), row.kind.as_str(), row.state.as_str())).collect();
    assert_eq!(seen, vec![(second, beta.id.as_str(), "upgrade", "started"), (third, acme.id.as_str(), "grant", "started")]);
    assert!(open.iter().all(|row| row.ended_at.is_none() && row.detail.is_none()));
    assert_eq!(open[0].started_at, 11);

    // The list holds after a reopen (a restart of the router).
    drop(store);
    let store = Store::open_file(&path).unwrap();
    assert_eq!(store.open_operations().await.unwrap(), open);
    store.end_operation(second, "restored", 30, None).await.unwrap();
    store.end_operation(third, "failed", 31, Some("exit 1")).await.unwrap();
    assert!(store.open_operations().await.unwrap().is_empty());
    assert!(matches!(store.end_operation(third, "done", 32, None).await, Err(StoreError::UnknownOperation)));
    assert!(matches!(store.start_operation("no-such-org", "install", 1).await, Err(StoreError::UnknownOrg)));
}
