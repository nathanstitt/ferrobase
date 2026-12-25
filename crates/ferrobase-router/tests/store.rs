//! Task 2: the control store of the router (ruling 4): orgs, operations and events in `<root>/control/router.sqlite`.
use std::{
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use ferrobase_router::{
    root::Root,
    settings::PrivMode,
    store::{
        NameAdd, NameCheck, NameRow, NameState, NewOrg, OrgStatus, PENDING_REPLACE_MS, RESERVED_SLUGS, RolloutOrgRow, RolloutOrgState,
        RolloutRow, RolloutState, STORE_FILE, STORE_VERSION, Store, StoreError,
    },
};

use crate::common::{MINIMAL, private_dir, private_dir_in};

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
        3 => conn.execute_batch("PRAGMA user_version = 3").unwrap(),
        99 => conn.execute_batch("PRAGMA user_version = 99").unwrap(),
        other => panic!("no text for version {other}"),
    }
}

/// The `user_version` of the database file `path`.
fn version_of(path: &Path) -> u32 {
    let conn = ferrobase_data::connection::open(path).unwrap();
    conn.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap()
}

/// A store file below a symbolic link is refused with an error that names the link, before any file is made: with no
/// check, SQLite (which opens with no follow of a link) gives only `CANTOPEN` (extended code 1550). The twin: the
/// same file by its path with no link opens.
#[test]
fn a_store_below_a_symbolic_link_is_refused_with_the_name_of_the_link() {
    let parent = private_dir();
    let real = private_dir_in(parent.path());
    let link = parent.path().join("link");
    std::os::unix::fs::symlink(real.path(), &link).unwrap();
    let error = Store::open_file(&link.join("router.sqlite")).expect_err("a store below a link").to_string();
    assert!(error.contains(&format!("the symbolic link {}", link.display())), "{error}");
    assert!(error.contains("refuses a symbolic link"), "{error}");
    assert!(!file_in(&real).exists(), "the refusal makes no file");
    let opened = Store::open_file(&file_in(&real));
    assert!(opened.is_ok(), "the twin: the path with no link: {opened:?}");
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
    assert_eq!(STORE_VERSION, 3);
    assert_eq!(version_of(&path), STORE_VERSION);

    // The twin: the current version opens, and the row is there.
    set_version(&path, 3);
    let store = Store::open_file(&path).unwrap();
    assert!(store.org_by_slug("acme").await.unwrap().is_some());
    drop(store);

    // Versions 1 and 2 are not moved forward: the router is not released (9-3 ruling 2).
    for unknown in [1, 2, 99] {
        set_version(&path, unknown);
        let error = Store::open_file(&path).map(|_| ()).unwrap_err();
        assert!(matches!(error, StoreError::UnknownVersion { found } if found == unknown), "{error:?}");
        assert_eq!(version_of(&path), unknown, "the open changes nothing");
    }
    set_version(&path, 3);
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

/// A SHA-256 in lower hex: the name of a binary of `bin/` (9-3 ruling 29).
const BINARY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// A second binary.
const BINARY_B: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The set of (table, column) of each table of the store file `path`, read through `PRAGMA table_info`.
fn columns_of(path: &Path) -> std::collections::BTreeSet<(String, String)> {
    let conn = ferrobase_data::connection::open(path).unwrap();
    let mut statement =
        conn.prepare("SELECT m.name, p.name FROM sqlite_schema AS m, pragma_table_info(m.name) AS p WHERE m.type = 'table'").unwrap();
    statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

/// T20: the tables and columns of schema v3 (9-3 ruling 15), compared as sets.
#[tokio::test]
async fn t20_v3_tables() {
    let dir = private_dir();
    let path = file_in(&dir);
    drop(Store::open_file(&path).unwrap());
    let tables: [(&str, &[&str]); 11] = [
        ("orgs", &["id", "slug", "status", "plan", "app", "hidden", "build_key", "inputs_hash", "created_at", "purged", "binary"]),
        ("operations", &["id", "org", "kind", "state", "started_at", "ended_at", "detail"]),
        ("hostnames", &["name", "org", "state", "primary_name", "added_at", "checked_at", "verified_at", "fails"]),
        ("mail_domains", &["name", "org", "state", "added_at", "checked_at", "verified_at", "fails"]),
        ("events", &["id", "org", "kind", "at", "detail"]),
        ("unnamed_builds", &["build_key", "since"]),
        ("certs", &["name", "directory", "chain_pem", "key_der", "not_after_ms"]),
        ("acme_accounts", &["directory", "credentials"]),
        ("tls_names", &["name", "owner", "added_at_ms"]),
        ("rollouts", &["id", "binary", "state", "parallel", "started_at", "ended_at", "detail"]),
        ("rollout_orgs", &["rollout", "org", "state", "from_binary", "at", "detail"]),
    ];
    let expected: std::collections::BTreeSet<(String, String)> =
        tables.iter().flat_map(|(table, columns)| columns.iter().map(|column| ((*table).to_string(), (*column).to_string()))).collect();
    assert_eq!(columns_of(&path), expected);
    assert_eq!(version_of(&path), 3);
}

/// T21: a file of version 2 stops the start with the one text of an unknown version (9-3 ruling 2), and the open
/// changes nothing in it. The twin: a new file opens with version 3.
#[tokio::test]
async fn t21_a_v2_file_stops_the_start() {
    let dir = private_dir();
    let path = file_in(&dir);
    let conn = ferrobase_data::connection::open(&path).unwrap();
    conn.execute_batch("CREATE TABLE orgs (id TEXT PRIMARY KEY NOT NULL) STRICT; PRAGMA user_version = 2;").unwrap();
    drop(conn);
    let error = Store::open_file(&path).map(|_| ()).unwrap_err();
    assert!(matches!(error, StoreError::UnknownVersion { found: 2 }), "{error:?}");
    assert_eq!(error.to_string(), "the control store has the schema version 2; this router knows version 3 only");
    assert_eq!(error.code(), "unknown_version");
    assert_eq!(version_of(&path), 2, "the open changes nothing");

    let fresh_dir = private_dir();
    let fresh = file_in(&fresh_dir);
    drop(Store::open_file(&fresh).unwrap());
    assert_eq!(version_of(&fresh), 3);
}

/// The pending row `name` of the org `org`, added at `at`, as the store gives it back.
fn pending(name: &str, org: &str, at: i64) -> NameRow {
    NameRow {
        name: name.to_owned(),
        org: org.to_owned(),
        state: NameState::Pending,
        primary: false,
        added_at: at,
        checked_at: None,
        verified_at: None,
        fails: 0,
    }
}

/// The names that `rows` hold, as a set.
fn names_in(rows: &[NameRow]) -> std::collections::BTreeSet<&str> {
    rows.iter().map(|row| row.name.as_str()).collect()
}

/// T22: the rows of `hostnames` (9-3 rulings 9, 11 and 12): an add, the unique name (another org gets `Taken`, also
/// while the row is pending, until 7 days), the limit of each org, a state change, the one primary of each org, and a
/// remove; a change or a remove by another org changes nothing.
#[tokio::test]
async fn t22_hostname_rows() {
    let dir = private_dir();
    let path = file_in(&dir);
    let store = Store::open_file(&path).unwrap();
    let acme = store.create_org(new_org("acme"), 1).await.unwrap();
    let beta = store.create_org(new_org("beta"), 1).await.unwrap();

    assert_eq!(store.add_hostname(&acme.id, "shop.example", 100, 5).await.unwrap(), NameAdd::Added);
    assert_eq!(store.hostname("shop.example").await.unwrap(), Some(pending("shop.example", &acme.id, 100)));
    assert_eq!(store.hostname("other.example").await.unwrap(), None);
    // An add of a row that the org holds already changes nothing (9-3 ruling 34).
    assert_eq!(store.add_hostname(&acme.id, "shop.example", 200, 5).await.unwrap(), NameAdd::Held);
    assert_eq!(store.hostname("shop.example").await.unwrap(), Some(pending("shop.example", &acme.id, 100)));

    // Another org: `Taken` while the pending row is younger than 7 days; at 7 days the add replaces it.
    let error = store.add_hostname(&beta.id, "shop.example", 100 + PENDING_REPLACE_MS - 1, 5).await.unwrap_err();
    assert!(matches!(error, StoreError::Taken), "{error:?}");
    assert_eq!(error.code(), "name_taken");
    assert_eq!(store.hostname("shop.example").await.unwrap().unwrap().org, acme.id);
    assert_eq!(PENDING_REPLACE_MS, 7 * 24 * 60 * 60 * 1000);
    assert_eq!(store.add_hostname(&acme.id, "old.example", 0, 5).await.unwrap(), NameAdd::Added);
    assert_eq!(
        store.add_hostname(&beta.id, "old.example", PENDING_REPLACE_MS, 5).await.unwrap(),
        NameAdd::Replaced { from: acme.id.clone() }
    );
    assert_eq!(store.hostname("old.example").await.unwrap(), Some(pending("old.example", &beta.id, PENDING_REPLACE_MS)));

    // A state change: verified, with the time of the verify; a verified row is never replaced by an add.
    store.set_hostname_state("shop.example", &acme.id, NameCheck { state: NameState::Verified, at: 300, fails: 0 }).await.unwrap();
    let verified = store.hostname("shop.example").await.unwrap().unwrap();
    assert_eq!((verified.state, verified.checked_at, verified.verified_at, verified.fails), (NameState::Verified, Some(300), Some(300), 0));
    let error = store.add_hostname(&beta.id, "shop.example", 100 + 10 * PENDING_REPLACE_MS, 5).await.unwrap_err();
    assert!(matches!(error, StoreError::Taken), "{error:?}");
    // A check again of a verified row keeps the time of the verify; one with fails counts them.
    store.set_hostname_state("shop.example", &acme.id, NameCheck { state: NameState::Verified, at: 400, fails: 2 }).await.unwrap();
    let again = store.hostname("shop.example").await.unwrap().unwrap();
    assert_eq!((again.checked_at, again.verified_at, again.fails), (Some(400), Some(300), 2));
    // A state change of another org's row is `UnknownName` and writes nothing (checklist 4).
    let error =
        store.set_hostname_state("shop.example", &beta.id, NameCheck { state: NameState::Pending, at: 500, fails: 3 }).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownName), "{error:?}");
    assert_eq!(error.code(), "unknown_name");
    assert_eq!(store.hostname("shop.example").await.unwrap(), Some(again.clone()));
    // Back to pending: no time of a verify.
    store.set_hostname_state("shop.example", &acme.id, NameCheck { state: NameState::Pending, at: 600, fails: 3 }).await.unwrap();
    let demoted = store.hostname("shop.example").await.unwrap().unwrap();
    assert_eq!((demoted.state, demoted.checked_at, demoted.verified_at, demoted.fails), (NameState::Pending, Some(600), None, 3));
    store.set_hostname_state("shop.example", &acme.id, NameCheck { state: NameState::Verified, at: 700, fails: 0 }).await.unwrap();

    // The limit of each org: acme holds one name; with a limit of 2 one more passes and the next is `TooMany`.
    assert_eq!(store.add_hostname(&acme.id, "a.example", 800, 2).await.unwrap(), NameAdd::Added);
    let error = store.add_hostname(&acme.id, "b.example", 800, 2).await.unwrap_err();
    assert!(matches!(error, StoreError::TooMany { limit: 2 }), "{error:?}");
    assert_eq!(error.code(), "too_many_names");
    assert_eq!(store.hostname("b.example").await.unwrap(), None);
    assert_eq!(store.add_hostname(&acme.id, "b.example", 800, 3).await.unwrap(), NameAdd::Added);
    // A replace that the limit refuses keeps the old row.
    assert_eq!(store.add_hostname(&beta.id, "c.example", 0, 5).await.unwrap(), NameAdd::Added);
    let error = store.add_hostname(&acme.id, "c.example", PENDING_REPLACE_MS, 3).await.unwrap_err();
    assert!(matches!(error, StoreError::TooMany { limit: 3 }), "{error:?}");
    assert_eq!(store.hostname("c.example").await.unwrap().unwrap().org, beta.id);
    let error = store.add_hostname("no-such-org", "d.example", 1, 5).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownOrg), "{error:?}");
    assert_eq!(names_in(&store.hostnames_of(&acme.id).await.unwrap()), ["a.example", "b.example", "shop.example"].into());
    assert_eq!(names_in(&store.hostnames_of(&beta.id).await.unwrap()), ["c.example", "old.example"].into());

    // Only a verified row can be the primary (plan 9-3, ruling 13): a pending row is `NotVerified`, and nothing changes.
    let refused = store.set_primary(&acme.id, Some("a.example")).await;
    assert!(matches!(refused, Err(StoreError::NotVerified)), "{refused:?}");
    assert!(store.hostnames_of(&acme.id).await.unwrap().iter().all(|row| !row.primary));
    let verify = NameCheck { state: NameState::Verified, at: 800, fails: 0 };
    for (name, org) in [("a.example", &acme.id), ("b.example", &acme.id), ("old.example", &beta.id)] {
        store.set_hostname_state(name, org, verify).await.unwrap();
    }

    // One primary for each org: a second `set_primary` clears the first; the primary of another org stays.
    store.set_primary(&acme.id, Some("shop.example")).await.unwrap();
    store.set_primary(&beta.id, Some("old.example")).await.unwrap();
    store.set_primary(&acme.id, Some("a.example")).await.unwrap();
    let primaries = |rows: Vec<NameRow>| rows.into_iter().filter(|row| row.primary).map(|row| row.name).collect::<Vec<_>>();
    assert_eq!(primaries(store.hostnames_of(&acme.id).await.unwrap()), ["a.example"]);
    assert_eq!(primaries(store.hostnames_of(&beta.id).await.unwrap()), ["old.example"]);
    // A name of another org is `UnknownName`, and the primary stays.
    let error = store.set_primary(&acme.id, Some("old.example")).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownName), "{error:?}");
    assert_eq!(primaries(store.hostnames_of(&acme.id).await.unwrap()), ["a.example"]);
    store.set_primary(&acme.id, None).await.unwrap();
    assert!(primaries(store.hostnames_of(&acme.id).await.unwrap()).is_empty());
    assert_eq!(primaries(store.hostnames_of(&beta.id).await.unwrap()), ["old.example"]);
    // A demoted row (verified, then pending again) is `NotVerified` too, and the primary of the org stays.
    store.set_primary(&acme.id, Some("a.example")).await.unwrap();
    store.set_hostname_state("shop.example", &acme.id, NameCheck { state: NameState::Pending, at: 900, fails: 0 }).await.unwrap();
    let refused = store.set_primary(&acme.id, Some("shop.example")).await;
    assert!(matches!(refused, Err(StoreError::NotVerified)), "{refused:?}");
    assert_eq!(primaries(store.hostnames_of(&acme.id).await.unwrap()), ["a.example"]);
    store.set_primary(&acme.id, Some("b.example")).await.unwrap();

    // A remove by another org is `UnknownName` and the row stays; the remove by the holder deletes it.
    let error = store.remove_hostname("b.example", &beta.id).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownName), "{error:?}");
    assert!(store.hostname("b.example").await.unwrap().is_some());
    store.remove_hostname("b.example", &acme.id).await.unwrap();
    assert_eq!(store.hostname("b.example").await.unwrap(), None);
    assert!(matches!(store.remove_hostname("b.example", &acme.id).await, Err(StoreError::UnknownName)));
    assert_eq!(names_in(&store.hostnames().await.unwrap()), ["a.example", "c.example", "old.example", "shop.example"].into());

    // The rows survive a reopen.
    let before = store.hostnames().await.unwrap();
    drop(store);
    assert_eq!(Store::open_file(&path).unwrap().hostnames().await.unwrap(), before);
}

/// T23: the rows of `mail_domains` (9-3 ruling 16), as T22 for host names (a domain has no primary).
#[tokio::test]
async fn t23_mail_domain_rows() {
    let dir = private_dir();
    let path = file_in(&dir);
    let store = Store::open_file(&path).unwrap();
    let acme = store.create_org(new_org("acme"), 1).await.unwrap();
    let beta = store.create_org(new_org("beta"), 1).await.unwrap();

    assert_eq!(store.add_mail_domain(&acme.id, "acme.example", 100, 50).await.unwrap(), NameAdd::Added);
    assert_eq!(store.mail_domain("acme.example").await.unwrap(), Some(pending("acme.example", &acme.id, 100)));
    assert_eq!(store.add_mail_domain(&acme.id, "acme.example", 200, 50).await.unwrap(), NameAdd::Held);
    // A host name and a mail domain of one name are two rows: the tables are apart.
    assert_eq!(store.hostname("acme.example").await.unwrap(), None);

    let error = store.add_mail_domain(&beta.id, "acme.example", 100 + PENDING_REPLACE_MS - 1, 50).await.unwrap_err();
    assert!(matches!(error, StoreError::Taken), "{error:?}");
    assert_eq!(store.add_mail_domain(&acme.id, "old.example", 0, 50).await.unwrap(), NameAdd::Added);
    assert_eq!(
        store.add_mail_domain(&beta.id, "old.example", PENDING_REPLACE_MS, 50).await.unwrap(),
        NameAdd::Replaced { from: acme.id.clone() }
    );
    assert_eq!(store.mail_domain("old.example").await.unwrap(), Some(pending("old.example", &beta.id, PENDING_REPLACE_MS)));

    store.set_mail_domain_state("acme.example", &acme.id, NameCheck { state: NameState::Verified, at: 300, fails: 0 }).await.unwrap();
    let verified = store.mail_domain("acme.example").await.unwrap().unwrap();
    assert_eq!(
        (verified.state, verified.checked_at, verified.verified_at, verified.primary),
        (NameState::Verified, Some(300), Some(300), false)
    );
    let error = store.add_mail_domain(&beta.id, "acme.example", 10 * PENDING_REPLACE_MS, 50).await.unwrap_err();
    assert!(matches!(error, StoreError::Taken), "{error:?}");
    let error = store
        .set_mail_domain_state("acme.example", &beta.id, NameCheck { state: NameState::Pending, at: 400, fails: 1 })
        .await
        .unwrap_err();
    assert!(matches!(error, StoreError::UnknownName), "{error:?}");
    assert_eq!(store.mail_domain("acme.example").await.unwrap(), Some(verified));
    store.set_mail_domain_state("acme.example", &acme.id, NameCheck { state: NameState::Pending, at: 500, fails: 3 }).await.unwrap();
    let demoted = store.mail_domain("acme.example").await.unwrap().unwrap();
    assert_eq!((demoted.state, demoted.verified_at, demoted.fails), (NameState::Pending, None, 3));

    assert_eq!(store.add_mail_domain(&acme.id, "two.example", 600, 2).await.unwrap(), NameAdd::Added);
    let error = store.add_mail_domain(&acme.id, "three.example", 600, 2).await.unwrap_err();
    assert!(matches!(error, StoreError::TooMany { limit: 2 }), "{error:?}");
    assert_eq!(store.add_mail_domain(&acme.id, "three.example", 600, 3).await.unwrap(), NameAdd::Added);
    assert!(matches!(store.add_mail_domain("no-such-org", "x.example", 1, 50).await, Err(StoreError::UnknownOrg)));
    assert_eq!(names_in(&store.mail_domains_of(&acme.id).await.unwrap()), ["acme.example", "three.example", "two.example"].into());

    let error = store.remove_mail_domain("two.example", &beta.id).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownName), "{error:?}");
    assert!(store.mail_domain("two.example").await.unwrap().is_some());
    store.remove_mail_domain("two.example", &acme.id).await.unwrap();
    assert_eq!(store.mail_domain("two.example").await.unwrap(), None);
    assert_eq!(names_in(&store.mail_domains().await.unwrap()), ["acme.example", "old.example", "three.example"].into());

    let before = store.mail_domains().await.unwrap();
    drop(store);
    assert_eq!(Store::open_file(&path).unwrap().mail_domains().await.unwrap(), before);
}

/// T24: the rows of a rollout (9-3 ruling 30): the start with an org row for each org (with the binary that it had),
/// one active rollout at a time, the state changes, and each row after a reopen of the store.
#[tokio::test]
async fn t24_rollout_rows() {
    let dir = private_dir();
    let path = file_in(&dir);
    let store = Store::open_file(&path).unwrap();
    let acme = store.create_org(new_org("acme"), 1).await.unwrap();
    let beta = store.create_org(new_org("beta"), 1).await.unwrap();
    store.set_binary("acme", Some(BINARY_A)).await.unwrap();

    // Refusals write no row: a bad binary, a parallel of 0, an unknown org.
    for bad in
        ["", "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", &BINARY_A[1..], "../ferrobase", &format!("{BINARY_A}0")]
    {
        let error = store.start_rollout(bad, 2, std::slice::from_ref(&acme.id), 50).await.unwrap_err();
        assert!(matches!(error, StoreError::InvalidBinary), "{bad}: {error:?}");
        assert_eq!(error.code(), "invalid_binary");
    }
    let error = store.start_rollout(BINARY_B, 0, std::slice::from_ref(&acme.id), 50).await.unwrap_err();
    assert!(matches!(error, StoreError::InvalidParallel), "{error:?}");
    assert_eq!(error.code(), "invalid_parallel");
    let error = store.start_rollout(BINARY_B, 2, &[acme.id.clone(), "no-such-org".to_owned()], 50).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownOrg), "{error:?}");
    assert!(store.rollouts().await.unwrap().is_empty());

    let first = store.start_rollout(BINARY_B, 2, &[acme.id.clone(), beta.id.clone()], 50).await.unwrap();
    let started = RolloutRow {
        id: first,
        binary: BINARY_B.to_owned(),
        state: RolloutState::Active,
        parallel: 2,
        started_at: 50,
        ended_at: None,
        detail: None,
    };
    assert_eq!(store.rollout(first).await.unwrap(), Some(started.clone()));
    assert_eq!(store.rollout(first + 1).await.unwrap(), None);
    let org_row = |org: &str, from: Option<&str>| RolloutOrgRow {
        rollout: first,
        org: org.to_owned(),
        state: RolloutOrgState::Pending,
        from_binary: from.map(str::to_owned),
        at: Some(50),
        detail: None,
    };
    let rows: std::collections::BTreeSet<_> = store.rollout_orgs(first).await.unwrap().into_iter().map(|row| format!("{row:?}")).collect();
    let want: std::collections::BTreeSet<_> =
        [org_row(&acme.id, Some(BINARY_A)), org_row(&beta.id, None)].into_iter().map(|row| format!("{row:?}")).collect();
    assert_eq!(rows, want);

    // One active rollout at a time.
    let error = store.start_rollout(BINARY_A, 1, std::slice::from_ref(&beta.id), 55).await.unwrap_err();
    assert!(matches!(error, StoreError::RolloutActive), "{error:?}");
    assert_eq!(error.code(), "rollout_active");
    assert_eq!(store.rollouts().await.unwrap(), vec![started.clone()]);

    // The state changes of the org rows and of the rollout.
    store.set_rollout_org(first, &acme.id, RolloutOrgState::Running, 60, None).await.unwrap();
    store.set_rollout_org(first, &acme.id, RolloutOrgState::Passed, 61, Some("moved")).await.unwrap();
    store.set_rollout_org(first, &beta.id, RolloutOrgState::Reverted, 62, Some("the open failed")).await.unwrap();
    let error = store.set_rollout_org(first, "no-such-org", RolloutOrgState::Passed, 63, None).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownRollout), "{error:?}");
    assert!(matches!(store.set_rollout_org(first + 7, &acme.id, RolloutOrgState::Passed, 63, None).await, Err(StoreError::UnknownRollout)));
    store.set_rollout_state(first, RolloutState::Halted, 70, Some("beta reverted")).await.unwrap();

    // Task 10: one rollout that is active or halted at a time. A halted rollout keeps its place: a second one does not
    // start; the halted one can be active again.
    let error = store.start_rollout(BINARY_A, 1, std::slice::from_ref(&beta.id), 80).await.unwrap_err();
    assert!(matches!(error, StoreError::RolloutActive), "{error:?}");
    assert_eq!(store.rollouts().await.unwrap().len(), 1, "the refused start wrote no row");
    store.set_rollout_state(first, RolloutState::Active, 81, None).await.unwrap();
    store.set_rollout_state(first, RolloutState::Halted, 82, Some("beta reverted")).await.unwrap();
    assert_eq!(store.open_rollout().await.unwrap().map(|row| row.id), Some(first), "the halted rollout is the open one");
    store.set_rollout_state(first, RolloutState::Done, 85, None).await.unwrap();
    assert_eq!(store.open_rollout().await.unwrap(), None);
    // A done rollout has ended: its rows and its state do not change again.
    let error = store.set_rollout_state(first, RolloutState::Active, 86, None).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownRollout), "{error:?}");
    assert_eq!(error.code(), "unknown_rollout");
    let error = store.set_rollout_org(first, &acme.id, RolloutOrgState::Failed, 86, None).await.unwrap_err();
    assert!(matches!(error, StoreError::UnknownRollout), "an org row of a done rollout: {error:?}");
    // The twin: after the end of the first, a second rollout starts.
    let second = store.start_rollout(BINARY_A, 1, std::slice::from_ref(&beta.id), 90).await.unwrap();
    assert!(matches!(store.set_rollout_state(second + 1, RolloutState::Halted, 91, None).await, Err(StoreError::UnknownRollout)));

    // Each row survives a reopen of the store.
    drop(store);
    let store = Store::open_file(&path).unwrap();
    assert_eq!(store.rollout(first).await.unwrap(), Some(RolloutRow { state: RolloutState::Done, ended_at: Some(85), ..started.clone() }));
    assert_eq!(
        store.rollout(second).await.unwrap(),
        Some(RolloutRow {
            id: second,
            binary: BINARY_A.to_owned(),
            state: RolloutState::Active,
            parallel: 1,
            started_at: 90,
            ended_at: None,
            detail: None
        })
    );
    let seen: std::collections::BTreeSet<_> =
        store.rollout_orgs(first).await.unwrap().into_iter().map(|row| (row.org, row.state, row.from_binary, row.at, row.detail)).collect();
    let want: std::collections::BTreeSet<_> = [
        (acme.id.clone(), RolloutOrgState::Passed, Some(BINARY_A.to_owned()), Some(61), Some("moved".to_owned())),
        (beta.id.clone(), RolloutOrgState::Reverted, None, Some(62), Some("the open failed".to_owned())),
    ]
    .into();
    assert_eq!(seen, want);
    assert_eq!(store.rollouts().await.unwrap().iter().map(|row| row.id).collect::<Vec<_>>(), vec![first, second]);
    assert_eq!(store.open_rollout().await.unwrap().map(|row| row.id), Some(second));
}

/// T25: the binary of an org (9-3 ruling 30): none by default (the default binary), then the one that `set_binary`
/// gives, also after a reopen; a bad name and an unknown org are refused.
#[tokio::test]
async fn t25_binary_of_an_org() {
    let dir = private_dir();
    let path = file_in(&dir);
    let store = Store::open_file(&path).unwrap();
    let created = store.create_org(new_org("acme"), 1).await.unwrap();
    assert_eq!(created.binary, None);
    assert_eq!(store.org_by_slug("acme").await.unwrap().unwrap().binary, None);
    store.set_binary("acme", Some(BINARY_B)).await.unwrap();
    assert_eq!(store.org_by_slug("acme").await.unwrap().unwrap().binary.as_deref(), Some(BINARY_B));
    for bad in ["", "0123", "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF", "/usr/bin/x", &format!("{BINARY_B} ")] {
        let error = store.set_binary("acme", Some(bad)).await.unwrap_err();
        assert!(matches!(error, StoreError::InvalidBinary), "{bad}: {error:?}");
    }
    assert_eq!(store.org_by_slug("acme").await.unwrap().unwrap().binary.as_deref(), Some(BINARY_B));
    assert!(matches!(store.set_binary("nobody", Some(BINARY_A)).await, Err(StoreError::UnknownOrg)));
    drop(store);
    let store = Store::open_file(&path).unwrap();
    assert_eq!(store.orgs().await.unwrap()[0].binary.as_deref(), Some(BINARY_B));
    store.set_binary("acme", None).await.unwrap();
    assert_eq!(store.org_by_slug("acme").await.unwrap().unwrap().binary, None);
}

/// The last operation of a kind (Task 10, M-8): the newest row of that kind of that org, also when later rows of
/// other kinds or of other orgs come after it; `None` when the org has no row of the kind.
#[tokio::test]
async fn t26_last_operation_of_a_kind() {
    let dir = private_dir();
    let store = Store::open_file(&file_in(&dir)).unwrap();
    let acme = store.create_org(new_org("acme"), 1).await.unwrap();
    let beta = store.create_org(new_org("beta"), 1).await.unwrap();
    assert!(store.last_operation(&acme.id, "upgrade_copy").await.unwrap().is_none(), "no row");
    let mut second = 0;
    for (n, (org, kind)) in
        [(&acme.id, "upgrade_copy"), (&acme.id, "upgrade_copy"), (&acme.id, "move"), (&beta.id, "upgrade_copy")].into_iter().enumerate()
    {
        let at = 10 + i64::try_from(n).unwrap();
        let id = store.start_operation(org, kind, at).await.unwrap();
        store.end_operation(id, "done", at, None).await.unwrap();
        if n == 1 {
            second = id;
        }
    }
    let last = store.last_operation(&acme.id, "upgrade_copy").await.unwrap().unwrap();
    assert_eq!((last.id, last.org.as_str(), last.kind.as_str()), (second, acme.id.as_str(), "upgrade_copy"));
    assert!(store.last_operation(&acme.id, "package").await.unwrap().is_none(), "no row of that kind");
}

/// The fault of the tests fails the reads of the mail domains of one org only: a read of its host names does not use
/// the count. Twin: the next read of its mail domains fails, and the one after it passes.
#[tokio::test]
async fn the_failed_read_of_mail_domains_is_not_used_by_host_names() {
    let dir = private_dir();
    let store = Store::open_file(&file_in(&dir)).unwrap();
    let acme = store.create_org(new_org("acme"), 1).await.unwrap();
    store.fail_mail_domain_reads_of_org(1);
    let hosts = store.hostnames_of(&acme.id).await;
    assert!(hosts.is_ok(), "{hosts:?}");
    assert!(store.mail_domains_of(&acme.id).await.is_err());
    assert!(store.mail_domains_of(&acme.id).await.is_ok());
}
