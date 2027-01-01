//! The reserved package names (plan 4a-1, Task 2, spec 6.1): each name of the core that a package could take is in
//! `RESERVED_PACKAGE_NAMES`. The first word of each `_` table of a data directory that `serve` opened and the first
//! segment of each core path below `/api/` are checked against it, so a new core table or path that has no entry in the
//! list fails here.
//!
//! Test rules: no sleep, no poll, no time bound, no random input. The data directory is a `tempdir` with mode 0700; the
//! test waits on the ready line of the server.
use crate::common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use ferrobase::{CORE_API_SEGMENTS, CORE_PATH_PREFIXES};
use ferrobase_build::RESERVED_MOUNTS;
use ferrobase_data::{NameError, PackageName, first_table_word};

/// The names of the `_` tables of the database of a data directory that `serve` has opened on the example app: the open
/// of the data core, auth, the files store, push, TLS and backup make their tables before the ready line.
fn core_tables() -> Vec<String> {
    let data = ferrobase_testlog::private_tempdir();
    std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let server = common::start_app(Path::new(common::EXAMPLE), data.path());
    let conn = ferrobase_data::connection::open_with_flags(data.path().join("db/data.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    let tables = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE '\\_%' ESCAPE '\\' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<String>, _>>()
        .unwrap();
    // A package that the start installed has `_` tables too (the search tables of a JS package,
    // `_<package>_<collection>:fts`, and the tables of a Rust package such as `_dav_copies`): they are not tables of the
    // core, and the name of a package is not reserved. `_packages` holds each installed package, of each kind.
    let packages = conn
        .prepare("SELECT name FROM _packages ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<String>, _>>()
        .unwrap();
    drop(conn);
    drop(server);
    assert!(packages.iter().any(|package| package == "notes"), "{packages:?}");
    assert!(packages.iter().any(|package| package == "dav"), "the example installs the Rust package dav: {packages:?}");
    tables.into_iter().filter(|table| !packages.iter().any(|package| table.starts_with(&format!("_{package}_")))).collect()
}

/// R1: the first word of each core table is reserved.
#[test]
fn each_core_table_word_is_reserved() {
    let tables = core_tables();
    assert!(!tables.is_empty());
    for table in ["_jobs", "_kv"] {
        assert!(tables.iter().any(|name| name == table), "{table} is not in {tables:?}");
    }
    for table in &tables {
        let word = first_table_word(table).unwrap_or_else(|| panic!("{table} has no first word"));
        assert_eq!(PackageName::parse(word), Err(NameError::ReservedPackage(word.to_string())), "{table}");
    }
}

/// Every `_` table that the core names in code (the `CREATE TABLE` of each crate and the migration temporary
/// `_new_<table>`), also those that a fresh data directory does not have (`_changes`, `_marks`). A table added to the
/// core goes in here; R4 fails when `serve` makes a table that is not here.
const NAMED_CORE_TABLES: &[&str] = &[
    "_acme_accounts",
    "_api_tokens",
    "_auth_changes",
    "_auth_events",
    "_auth_tokens",
    "_changes",
    "_credentials",
    "_cron",
    "_departures",
    "_drains",
    "_file_refs",
    "_file_store",
    "_file_thumbs",
    "_file_trash",
    "_files",
    "_horizons",
    "_impersonation_commits",
    "_jobs",
    "_jobs_after_values",
    "_kv",
    "_kv_limits",
    "_marks",
    "_meta",
    "_migrations",
    "_new_notes_notes",
    "_oauth_flows",
    "_oauth_identities",
    "_oauth_providers",
    "_operator_grants",
    "_operator_runs",
    "_operator_upgrades",
    "_otp",
    "_package_builds",
    "_package_lock",
    "_package_ops",
    "_packages",
    "_pending",
    "_push_devices",
    "_recovery_codes",
    "_route_codes",
    "_secrets",
    "_seed_runs",
    "_seeded",
    "_session_dead_pairs",
    "_session_seq",
    "_user_tags",
    "_sessions",
    "_settings",
    "_signing_keys",
    "_tls_certs",
    "_tls_names",
    "_tombstones",
    "_totp",
    "_writes",
    "_yjs_checkpoints",
    "_yjs_documents",
    "_yjs_updates",
    "_yjs_versions",
];

/// R3: the first word of each table that the core names in code is reserved.
#[test]
fn each_named_core_table_word_is_reserved() {
    assert!(!NAMED_CORE_TABLES.is_empty());
    for table in NAMED_CORE_TABLES {
        let word = first_table_word(table).unwrap_or_else(|| panic!("{table} has no first word"));
        assert_eq!(PackageName::parse(word), Err(NameError::ReservedPackage(word.to_string())), "{table}");
    }
}

/// R4: each core table that `serve` makes is in [`NAMED_CORE_TABLES`], so that R3 covers it.
#[test]
fn each_served_core_table_is_named() {
    let served = core_tables();
    assert!(!served.is_empty());
    for table in &served {
        assert!(NAMED_CORE_TABLES.contains(&table.as_str()), "{table} is not in NAMED_CORE_TABLES");
    }
}

/// R2: the first segment of each core path below `/api/` is reserved. `app` is no core segment (the routes of a package
/// are at `/api/<package>/`), and it stays a reserved package name.
#[test]
fn each_core_api_segment_is_reserved() {
    assert!(!CORE_API_SEGMENTS.is_empty());
    assert!(!CORE_API_SEGMENTS.contains(&"app"));
    // The route `/api/packages/help-values` (plan 4e, ruling 37).
    assert!(CORE_API_SEGMENTS.contains(&"packages"));
    assert_eq!(PackageName::parse("app"), Err(NameError::ReservedPackage("app".to_string())));
    for segment in CORE_API_SEGMENTS {
        assert_eq!(PackageName::parse(segment), Err(NameError::ReservedPackage((*segment).to_string())), "{segment}");
    }
}

/// R3 (plan 4e, ruling 58): the first segment of each core path that a package name can take is a reserved mount, so a
/// package of that name cannot mount routes that the core would hide. A new core path with a free name fails here.
#[test]
fn each_core_path_word_that_a_package_can_take_is_a_reserved_mount() {
    let mut takeable = Vec::new();
    for prefix in CORE_PATH_PREFIXES {
        let word = prefix.trim_start_matches('/').split('/').next().unwrap_or_default();
        if PackageName::parse(word).is_ok() {
            takeable.push(word);
        }
    }
    assert!(takeable.contains(&"status") && takeable.contains(&"hot"), "{takeable:?}");
    for word in takeable {
        assert!(RESERVED_MOUNTS.contains(&word), "{word} is a core path and no reserved mount");
    }
    for mount in RESERVED_MOUNTS {
        assert!(PackageName::parse(mount).is_ok(), "{mount} is a reserved name of the core already; it needs no reserved mount");
    }
}

/// Ruling 4 of plan package-mounts: the build crate's copy of the first segments of the core paths, which a `dir` or a
/// `publicDir` of `ferrobase.packageRoutes` cannot start with, is the list of the first segments of `CORE_PATH_PREFIXES`.
#[test]
fn the_core_first_segments_agree() {
    let core: std::collections::BTreeSet<&str> =
        CORE_PATH_PREFIXES.iter().map(|prefix| prefix.trim_start_matches('/').split('/').next().unwrap_or_default()).collect();
    let copy: std::collections::BTreeSet<&str> = ferrobase_build::CORE_PATH_FIRST_SEGMENTS.iter().copied().collect();
    assert_eq!(copy, core);
}

/// R5 (plan core-groups): the table `group_members` would belong to a package `group`, and `user_groups` to a package
/// `user`, so a package of either name could drop or collide with a core table. `groups` is reserved for the
/// collection name that a package would take. The twin: a name that no core table uses passes.
#[test]
fn group_names_are_reserved() {
    for name in ["group", "groups", "user"] {
        assert_eq!(PackageName::parse(name), Err(NameError::ReservedPackage(name.to_string())), "{name}");
    }
    assert!(PackageName::parse("grouper").is_ok());
}

/// R6 (plan core-groups): the first word of each public core table that has an underscore (`app_passwords`,
/// `user_groups`, `group_members`) is a reserved package name, because the owner of a table is read from that word. R1 checks only
/// the `_` tables, so a new public core table with a free word fails here.
#[test]
fn each_public_core_table_word_is_reserved() {
    let schema = ferrobase::core_package::schema(&[]).expect("valid");
    let mut checked = Vec::new();
    for name in schema.collections.keys() {
        let Some((word, _)) = name.to_string().split_once('_').map(|(word, rest)| (word.to_string(), rest.to_string())) else { continue };
        assert_eq!(PackageName::parse(&word), Err(NameError::ReservedPackage(word.clone())), "{name}");
        checked.push(word);
    }
    assert_eq!(checked, ["app", "group", "user"]);
}
