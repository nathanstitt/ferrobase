//! The lockfile table of npm packages (plan 4g, Task 6): `replace_lock_on` makes the table hold exactly the rows it is
//! given, the edge text is kept byte for byte, `resolved` is never printed, and raw SQL cannot reach the table.
use crate::support;

use std::collections::BTreeSet;
use std::sync::Arc;

use ferrobase_data::package_lock::{GitIdentity, LockChange, LockRow, is_repo_part, is_subdir_part, lock_rows_on, replace_lock_on};
use ferrobase_data::{Database, Options, Origin, PackageName, Schema, TestClock};

const SCHEMA: &str = r#"{
    "formatVersion": 7,
    "collections": {
        "notes": {
            "fields": { "title": { "type": "text", "required": true } },
            "indexes": [],
            "rules": { "read": {}, "create": {}, "update": {}, "delete": {} }
        }
    }
}"#;

const NOW: i64 = 1_796_860_800_000;

fn schema() -> Schema {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), SCHEMA).unwrap()
}

struct Fx {
    db: Arc<Database>,
    _dir: tempfile::TempDir,
}

fn open() -> Fx {
    let dir = ferrobase_testlog::private_tempdir();
    let options = Options { clock: Arc::new(TestClock::at(NOW)), durability: ferrobase_data::Durability::Off, ..Options::default() };
    let db = Database::open(&dir.path().join("data"), schema(), options).unwrap();
    let ddl = support::ddl(&schema());
    db.with_writer(move |conn| conn.execute_batch(&ddl)).unwrap().unwrap();
    Fx { db: Arc::new(db), _dir: dir }
}

fn origin() -> Origin {
    Origin::new("lock-test".into(), None)
}

fn row(name: &str, version: &str, peers: &str) -> LockRow {
    LockRow {
        name: name.into(),
        version: version.into(),
        integrity: format!("sha512-{name}-{version}"),
        resolved: format!("https://r.test/{name}-{version}.tgz"),
        package: None,
        dependencies: "{}".into(),
        peers: peers.into(),
        optional: false,
        os: Vec::new(),
        cpu: Vec::new(),
        libc: Vec::new(),
        git: None,
    }
}

fn replace(fx: &Fx, rows: Vec<LockRow>) -> LockChange {
    fx.db
        .with_writer(move |conn| {
            let tx = conn.transaction()?;
            let change = replace_lock_on(&tx, &rows)?;
            tx.commit()?;
            Ok::<_, rusqlite::Error>(change)
        })
        .unwrap()
        .unwrap()
}

/// What `replace_lock_on` says about `rows` on a transaction that the test then drops (a rollback): the error code, or
/// `None` for a success.
fn failed_code(fx: &Fx, rows: Vec<LockRow>) -> Option<rusqlite::ErrorCode> {
    fx.db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            match replace_lock_on(&tx, &rows) {
                Err(rusqlite::Error::SqliteFailure(error, _)) => Some(error.code),
                Err(other) => panic!("{other}"),
                Ok(_) => None,
            }
        })
        .unwrap()
}

fn read(fx: &Fx) -> Vec<LockRow> {
    fx.db.lock_rows().unwrap()
}

/// The write needs an open transaction (the migration transaction of an operation is `BEGIN IMMEDIATE` on the
/// connection): with none, it is refused and writes nothing; inside `BEGIN IMMEDIATE` it passes.
#[test]
fn a_write_needs_an_open_transaction_on_the_connection() {
    let fx = open();
    let rows = vec![row("debug", "4.0.0", "{}")];
    let refused = fx.db.with_writer({
        let rows = rows.clone();
        move |conn| replace_lock_on(conn, &rows).map(drop)
    });
    assert!(matches!(refused.unwrap(), Err(rusqlite::Error::SqliteFailure(error, _)) if error.code == rusqlite::ErrorCode::ApiMisuse));
    assert!(read(&fx).is_empty(), "a refused write leaves no row");
    let written = fx
        .db
        .with_writer(move |conn| {
            conn.execute_batch("BEGIN IMMEDIATE")?;
            let change = replace_lock_on(conn, &rows)?;
            conn.execute_batch("COMMIT")?;
            Ok::<_, rusqlite::Error>(change)
        })
        .unwrap()
        .unwrap();
    assert_eq!(written.added, [pair("debug", "4.0.0")]);
    assert_eq!(read(&fx).len(), 1);
}

fn pair(name: &str, version: &str) -> (String, String, String) {
    (name.to_string(), version.to_string(), String::new())
}

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn identity(text: &str) -> GitIdentity {
    GitIdentity::parse(text).unwrap()
}

/// The `(name, version, git text)` of each row.
fn triples(rows: &[LockRow]) -> BTreeSet<(String, String, String)> {
    rows.iter().map(|row| (row.name.clone(), row.version.clone(), row.git_text())).collect()
}

/// A git row and a registry row of one name and version are two rows of the table (PK `(name, version, git)`).
#[test]
fn a_git_row_and_a_registry_row_of_one_version_are_two_rows() {
    let fx = open();
    let registry = row("lib", "1.0.0", "{}");
    let mut git = row("lib", "1.0.0", "{}");
    let text = format!("github.com/acme/lib#{SHA_A}");
    git.git = Some(identity(&text));
    git.resolved = format!("git+https://{text}");
    let change = replace(&fx, vec![registry.clone(), git.clone()]);
    let written = triples(&[registry, git]);
    assert_eq!(triples(&read(&fx)), written);
    let added: BTreeSet<(String, String, String)> = change.added.into_iter().collect();
    assert_eq!(added, written);
    assert_eq!(
        written,
        BTreeSet::from([pair("lib", "1.0.0"), ("lib".to_string(), "1.0.0".to_string(), text)]),
        "the git text of a registry row is empty"
    );
}

/// Two rows of one `(name, version, git)` are refused before any write.
#[test]
fn two_rows_with_one_name_version_and_git_are_refused() {
    let fx = open();
    let before = vec![row("a", "1.0.0", "{}")];
    replace(&fx, before.clone());
    let mut first = row("lib", "1.0.0", "{}");
    first.git = Some(identity(&format!("github.com/acme/lib#{SHA_A}")));
    let mut twin = first.clone();
    twin.integrity = "sha512-other".into();
    assert_eq!(failed_code(&fx, vec![first.clone(), twin]), Some(rusqlite::ErrorCode::ConstraintViolation));
    assert_eq!(read(&fx), before, "nothing was written");
    let mut other_sha = first.clone();
    other_sha.git = Some(identity(&format!("github.com/acme/lib#{}", "b".repeat(40))));
    assert_eq!(failed_code(&fx, vec![first, other_sha]), None, "two SHAs are two rows");
}

/// A stored git text that is no identity does not read.
#[test]
fn a_bad_git_text_does_not_read() {
    let fx = open();
    fx.db
        .with_writer(|conn| {
            conn.execute(
                "INSERT INTO _package_lock (name, version, integrity, resolved, package, dependencies, peers, optional, os, cpu, libc, git) \
                 VALUES ('lib', '1.0.0', 'sha512-x', 'x', NULL, '{}', '{}', 0, '[]', '[]', '[]', ?1)",
                ["not an identity"],
            )
        })
        .unwrap()
        .unwrap();
    let read = fx.db.reader_read(|conn| Ok(lock_rows_on(conn))).unwrap();
    assert!(matches!(read, Err(rusqlite::Error::FromSqlConversionFailure(11, _, _))), "{read:?}");
}

/// The identity text round-trips; each bad form is refused.
#[test]
fn identity_text_round_trips_and_refuses_bad_forms() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    for text in [
        format!("github.com/acme/lib#{sha}"),
        format!("git.example:8443/g/s/r#{sha}::path:packages/a"),
        format!("[::1]:9/a/b#{sha}"),
        format!("gitlab.com/{}#{sha}", vec!["p"; 21].join("/")),
        format!("h/a/b#{sha}::path:{}", vec!["@x+y_z-1.2"; 64].join("/")),
    ] {
        assert_eq!(identity(&text).text(), text);
        assert_eq!(format!("{:?}", identity(&text)), text, "Debug prints the text");
    }
    let parts = identity(&format!("git.example:8443/g/s/r#{sha}::path:packages/a"));
    assert_eq!((parts.host(), parts.repo(), parts.path(), parts.sha()), ("git.example:8443", "g/s/r", Some("packages/a"), sha));
    assert_eq!(GitIdentity::new("git.example:8443", "g/s/r", Some("packages/a"), sha).unwrap(), parts);
    let bad = [
        format!("github.com/acme/lib#{}", sha.to_uppercase()),
        format!("github.com/acme/lib#{}", &sha[..39]),
        "github.com/acme/lib".to_string(),
        format!("github.com/acme/lib#{sha}::path:../x"),
        format!("github.com/acme/..#{sha}"),
        format!("github.com/{}#{sha}", vec!["p"; 22].join("/")),
        format!("github.com/acme#{sha}"),
        format!("GitHub.com/acme/lib#{sha}"),
        format!("github.com:0/acme/lib#{sha}"),
        format!("github.com:65536/acme/lib#{sha}"),
        format!("github.com:08/acme/lib#{sha}"),
        format!("[::g]/acme/lib#{sha}"),
        format!("git.acme.example./acme/lib#{sha}"),
        format!("git.acme.example.:8443/acme/lib#{sha}"),
        format!("git..acme.example/acme/lib#{sha}"),
        format!(".git.acme.example/acme/lib#{sha}"),
        format!("./acme/lib#{sha}"),
        format!("/acme/lib#{sha}"),
        format!("github.com/acme/li b#{sha}"),
        format!("github.com/acme/{}#{sha}", "x".repeat(101)),
        format!("github.com/acme/lib#{sha}::path:"),
        format!("github.com/acme/lib#{sha}::path:a//b"),
        format!("github.com/acme/lib#{sha}::path:a/./b"),
        format!("github.com/acme/lib#{sha}::path:a:b"),
        format!("github.com/acme/lib#{sha}::path:{}", vec!["a"; 65].join("/")),
        format!("github.com/acme/lib#{sha}::path:{}", vec!["x".repeat(100); 11].join("/")),
        format!("github.com/acme/lib#{sha}x"),
        String::new(),
    ];
    for text in &bad {
        assert!(GitIdentity::parse(text).is_err(), "{text} must be refused");
    }
    assert!(GitIdentity::new("github.com/x", "acme/lib", None, sha).is_err(), "a host with '/'");
    assert!(GitIdentity::new("github.com", "acme/lib", Some("a/../b"), sha).is_err());
    assert!(is_repo_part("a.b_c-d") && !is_repo_part("..") && !is_repo_part(".") && !is_repo_part("") && !is_repo_part("a@b"));
    assert!(is_subdir_part("@a+b") && !is_subdir_part("..") && !is_subdir_part("") && !is_subdir_part("a b"));
}

const ALIAS: &str = r#"{"string-width":{"range":"^5.1.2","to":"5.1.2"},"string-width-cjs":{"range":"npm:string-width@^4","name":"string-width","to":"4.2.3"}}"#;

/// LK5: the edge text, an alias edge included, comes back byte for byte; the same rows again change nothing; a changed
/// `to` is an update.
#[test]
fn an_alias_edge_is_kept_byte_for_byte() {
    let fx = open();
    let mut cliui = row("@isaacs/cliui", "8.0.2", "{}");
    cliui.dependencies = ALIAS.into();
    let rows = vec![cliui.clone(), row("string-width", "4.2.3", "{}"), row("string-width", "5.1.2", "{}")];
    replace(&fx, rows.clone());
    assert_eq!(read(&fx), rows);
    assert_eq!(read(&fx)[0].dependencies, ALIAS);

    assert_eq!(replace(&fx, rows.clone()), LockChange::default());

    let mut changed = rows;
    changed[0].dependencies = ALIAS.replace("\"to\":\"4.2.3\"", "\"to\":\"4.2.4\"");
    assert_ne!(changed[0].dependencies, ALIAS);
    assert_eq!(replace(&fx, changed.clone()), LockChange::default(), "an update is neither added nor removed");
    assert_eq!(read(&fx), changed);
}

/// LK6: the platform lists of a row (`os`, `cpu`, `libc`) come back as stored, empty lists too; a changed list is an
/// update.
#[test]
fn the_platform_lists_are_kept() {
    let fx = open();
    let mut darwin = row("@esb/darwin", "1.0.0", "{}");
    darwin.os = vec!["darwin".into()];
    darwin.cpu = vec!["arm64".into(), "!ia32".into()];
    darwin.libc = vec!["glibc".into()];
    let rows = vec![darwin.clone(), row("esb", "1.0.0", "{}")];
    replace(&fx, rows.clone());
    assert_eq!(read(&fx), rows);

    let mut changed = rows;
    changed[0].os = vec!["darwin".into(), "linux".into()];
    assert_eq!(replace(&fx, changed.clone()), LockChange::default(), "an update is neither added nor removed");
    assert_eq!(read(&fx), changed);
}

/// LK1: the table holds exactly the given rows.
#[test]
fn replace_gives_the_set() {
    let fx = open();
    let (a, b, c) = (row("a", "1.0.0", "{}"), row("b", "1.0.0", "{}"), row("c", "2.0.0", "{}"));
    replace(&fx, vec![a, b.clone()]);
    let mut b2 = b;
    b2.peers = r#"{"react":{"range":"^18","to":"18.2.0"}}"#.into();
    let change = replace(&fx, vec![c.clone(), b2.clone()]);
    assert_eq!(read(&fx), vec![b2, c]);
    assert_eq!(change, LockChange { added: vec![pair("c", "2.0.0")], removed: vec![pair("a", "1.0.0")] });

    let change = replace(&fx, Vec::new());
    assert!(read(&fx).is_empty());
    assert_eq!(change.removed, vec![pair("b", "1.0.0"), pair("c", "2.0.0")]);
    assert!(change.added.is_empty());
}

/// Two rows for one `(name, version)` are refused, and the lock stays as it was; the twin with distinct versions passes.
#[test]
fn a_duplicate_key_is_refused() {
    let fx = open();
    let before = vec![row("a", "1.0.0", "{}")];
    replace(&fx, before.clone());
    let mut other = row("b", "1.0.0", "{}");
    let mut twin = other.clone();
    twin.integrity = "sha512-other".into();
    assert_eq!(failed_code(&fx, vec![other.clone(), twin.clone()]), Some(rusqlite::ErrorCode::ConstraintViolation));
    assert_eq!(read(&fx), before, "nothing was written");

    other.version = "1.0.1".into();
    assert_eq!(failed_code(&fx, vec![other, twin]), None, "distinct versions are no duplicates");
}

/// A transaction that is not committed leaves the previous lock: a failure after a write undoes it.
#[test]
fn a_failed_replace_leaves_the_previous_lock() {
    let fx = open();
    let before = vec![row("a", "1.0.0", "{}"), row("b", "1.0.0", "{}")];
    replace(&fx, before.clone());
    let next = vec![row("c", "1.0.0", "{}")];
    let dup = vec![row("d", "1.0.0", "{}"), row("d", "1.0.0", "{}")];
    let refused = fx
        .db
        .with_writer(move |conn| {
            let tx = conn.transaction().unwrap();
            replace_lock_on(&tx, &next).unwrap();
            // The error ends the operation: the transaction drops with no commit.
            replace_lock_on(&tx, &dup).is_err()
        })
        .unwrap();
    assert!(refused);
    assert_eq!(read(&fx), before);
}

/// LK2: raw SQL of a package cannot touch the table; the same statement on its own collection runs.
#[test]
fn the_lock_is_closed_to_server_code() {
    let fx = open();
    replace(&fx, vec![row("a", "1.0.0", "{}")]);
    let statements = [
        "SELECT * FROM _package_lock",
        "SELECT count(*) FROM main._package_lock",
        "SELECT * FROM \"_PACKAGE_LOCK\"",
        "UPDATE _package_lock SET resolved = 'x'",
        "DELETE FROM _package_lock",
        "DROP TABLE _package_lock",
    ];
    for text in statements {
        let error = fx.db.sql(origin(), text, &[]).unwrap_err();
        assert_eq!(error.code, "forbidden_sql", "{text}: {}", error.message);
    }
    assert!(fx.db.sql(origin(), "SELECT count(*) FROM demo_notes", &[]).is_ok(), "the twin reads its own collection");
    assert_eq!(read(&fx).len(), 1, "nothing changed");
}

/// LK3: a new database has the table, empty.
#[test]
fn a_new_database_has_the_table() {
    let fx = open();
    assert_eq!(read(&fx), Vec::<LockRow>::new());
    assert!(fx.db.reader_read(lock_rows_on).unwrap().is_empty());
}

/// LK4: `Debug` does not print the URL.
#[test]
fn resolved_is_not_printed() {
    let mut locked = row("a", "1.0.0", "{}");
    locked.resolved = "https://r.test/x.tgz?sig=secret".into();
    let text = format!("{locked:?}");
    assert!(!text.contains("secret"), "{text}");
    assert!(text.contains("resolved: <url>"), "{text}");
}
