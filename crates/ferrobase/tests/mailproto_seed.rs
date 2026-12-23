//! The seed of `mailproto` in a seed run of the binary (plan mail-2, Task 14; spec 28.6; ruling 32; B12): an app that
//! names `mailproto`, with a JS package `accounts` whose seed makes the users. The order of the seeds puts `accounts`
//! before `mailproto` (each test asserts it), as an app names `mailproto` after its own seed. No test sleeps or bounds a time; a
//! process that does not end fails at the hang guard of `exit_output`.
use crate::common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use common::seed::{db_of, fixture_app, report_of, run, seed_command};
use serde_json::{Value, json};

/// The tables of the collections that the seed writes.
const TABLES: [&str; 10] = [
    "mailproto_domains",
    "mailproto_mailboxes",
    "mailproto_members",
    "mailproto_addresses",
    "mailproto_profiles",
    "mailproto_folders",
    "mailproto_threads",
    "mailproto_messages",
    "mailproto_states",
    "mailproto_thread_states",
];

/// The copy of the fixture with `mailproto` installed, the package `accounts`, and the roles of the users in the
/// settings of `dir`.
fn mail_app(dir: &Path) -> tempfile::TempDir {
    let app = fixture_app();
    std::fs::write(app.path().join("package.json"), json!({"ferrobase": {"packages": ["mailproto"]}}).to_string()).unwrap();
    let package = app.path().join("packages/accounts");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("manifest.ts"),
        "export default { name: 'accounts', version: '1.0.0', description: 'Makes the users of the mail seed', peerVersions: { ferrobase: '*' } }\n",
    )
    .unwrap();
    std::fs::write(
        package.join("seed.ts"),
        "import { defineSeed } from '@ferrobase/client/seed'\n\
         export default defineSeed(async (ctx) => {\n\
             await ctx.users.create({ email: 'bob@example.test', role: 'owner', name: 'Bob', password: 'seed-password' })\n\
             await ctx.users.create({ email: 'cid@example.test', role: 'member', name: 'Cid', password: 'seed-password' })\n\
             await ctx.users.create({ email: 'gus@example.test', role: 'guest', name: 'Gus', password: 'seed-password' })\n\
         })\n",
    )
    .unwrap();
    let settings = dir.join("ferrobase.toml");
    std::fs::write(&settings, "[auth]\nroles = [\"owner\", \"member\", \"guest\"]\n").unwrap();
    std::fs::set_permissions(&settings, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    app
}

/// The rows of one static statement: each column as a text (null is empty).
fn texts(db: &Path, which: &str) -> Vec<Vec<String>> {
    let text = match which {
        "mailproto_domains" => "SELECT id FROM mailproto_domains ORDER BY id",
        "mailproto_mailboxes" => "SELECT id FROM mailproto_mailboxes ORDER BY id",
        "mailproto_members" => "SELECT id FROM mailproto_members ORDER BY id",
        "mailproto_addresses" => "SELECT id FROM mailproto_addresses ORDER BY id",
        "mailproto_profiles" => "SELECT id FROM mailproto_profiles ORDER BY id",
        "mailproto_folders" => "SELECT id FROM mailproto_folders ORDER BY id",
        "mailproto_threads" => "SELECT id FROM mailproto_threads ORDER BY id",
        "mailproto_messages" => "SELECT id FROM mailproto_messages ORDER BY id",
        "mailproto_states" => "SELECT id FROM mailproto_states ORDER BY id",
        "mailproto_thread_states" => "SELECT id FROM mailproto_thread_states ORDER BY id",
        "raws" => "SELECT m.raw, f.attached_at FROM mailproto_messages m LEFT JOIN _files f ON f.id = m.raw ORDER BY m.raw",
        "users" => "SELECT u.id, u.role, p.id FROM users u LEFT JOIN mailproto_profiles p ON p.user = u.id ORDER BY u.id",
        "used" => {
            "SELECT b.used_bytes, (SELECT sum(size) FROM mailproto_messages m WHERE m.mailbox = b.id) \
                   FROM mailproto_mailboxes b WHERE b.kind = 'shared'"
        }
        other => panic!("no static statement for {other}"),
    };
    rows_of(db, text)
}

/// The rows of the static statement `text`: each column as a text (null is empty).
fn rows_of(db: &Path, text: &'static str) -> Vec<Vec<String>> {
    let conn = ferrobase_data::connection::open(db).unwrap();
    let mut statement = conn.prepare(text).unwrap();
    let width = statement.column_count();
    statement
        .query_map([], |row| {
            (0..width)
                .map(|index| {
                    Ok(match row.get_ref(index)? {
                        rusqlite::types::ValueRef::Null => String::new(),
                        rusqlite::types::ValueRef::Integer(number) => number.to_string(),
                        rusqlite::types::ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned(),
                        other => format!("{other:?}"),
                    })
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The seed of `accounts` ran before the seed of `mailproto`.
fn users_first(report: &Value) {
    let seeded: Vec<&str> = report["seeded"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    let (users, mail) = (seeded.iter().position(|name| *name == "accounts"), seeded.iter().position(|name| *name == "mailproto"));
    assert!(users.is_some() && mail.is_some() && users < mail, "the users come first: {report}");
}

/// The ids of each table of [`TABLES`].
fn ids(db: &Path) -> BTreeMap<&'static str, BTreeSet<String>> {
    TABLES.iter().map(|table| (*table, texts(db, table).into_iter().map(|row| row[0].clone()).collect())).collect()
}

/// SD1 (B12) and SD2: a fresh run gives the seed of `mailproto` the files service, so it passes and stores the twelve
/// corpus messages and the one draft with attached blobs; each user who is not a guest has a profile, and `used_bytes` is the sum of the sizes.
#[test]
fn the_seed_has_files() {
    let dir = ferrobase_testlog::private_tempdir();
    let app = mail_app(dir.path());
    let report = report_of(&run(&mut seed_command(app.path(), dir.path(), "test", &[])));
    users_first(&report);

    let db = db_of(dir.path());
    let raws = texts(&db, "raws");
    assert_eq!(raws.len(), 13, "the twelve corpus messages and the one draft: {raws:?}");
    assert!(raws.iter().all(|row| !row[1].is_empty()), "each raw is an attached file: {raws:?}");
    let users = texts(&db, "users");
    assert!(!users.is_empty());
    for row in &users {
        assert_eq!(row[1] == "guest", row[2].is_empty(), "a profile for each user who is not a guest: {users:?}");
    }
    let used = texts(&db, "used");
    assert_eq!(used.len(), 1, "one shared mailbox: {used:?}");
    assert_eq!(used[0][0], used[0][1], "used_bytes is the sum of the sizes");
}

/// Each row of each table of [`TABLES`], all its columns (`_version` and `_seq` too), in id order.
fn all_rows(db: &Path) -> BTreeMap<&'static str, Vec<Vec<String>>> {
    let statement = |table: &str| match table {
        "mailproto_domains" => "SELECT * FROM mailproto_domains ORDER BY id",
        "mailproto_mailboxes" => "SELECT * FROM mailproto_mailboxes ORDER BY id",
        "mailproto_members" => "SELECT * FROM mailproto_members ORDER BY id",
        "mailproto_addresses" => "SELECT * FROM mailproto_addresses ORDER BY id",
        "mailproto_profiles" => "SELECT * FROM mailproto_profiles ORDER BY id",
        "mailproto_folders" => "SELECT * FROM mailproto_folders ORDER BY id",
        "mailproto_threads" => "SELECT * FROM mailproto_threads ORDER BY id",
        "mailproto_messages" => "SELECT * FROM mailproto_messages ORDER BY id",
        "mailproto_states" => "SELECT * FROM mailproto_states ORDER BY id",
        "mailproto_thread_states" => "SELECT * FROM mailproto_thread_states ORDER BY id",
        other => panic!("no static statement for {other}"),
    };
    TABLES.iter().map(|table| (*table, rows_of(db, statement(table)))).collect()
}

/// SD3: an in-place run after the fresh run changes nothing: the same rows with the same values and `_version`, and no
/// new blob.
#[test]
fn a_second_run_changes_nothing() {
    let dir = ferrobase_testlog::private_tempdir();
    let app = mail_app(dir.path());
    users_first(&report_of(&run(&mut seed_command(app.path(), dir.path(), "test", &[]))));
    let db = db_of(dir.path());
    let first = ids(&db);
    assert!(first.values().all(|ids| !ids.is_empty()), "the seed writes each table: {first:?}");
    let raws = texts(&db, "raws");
    let before = all_rows(&db);
    let report = report_of(&run(&mut seed_command(app.path(), dir.path(), "test", &["--in-place"])));
    assert_eq!(report["state"], "done", "{report}");
    assert_eq!(ids(&db), first, "the in-place run has the same ids");
    assert_eq!(texts(&db, "raws"), raws, "the in-place run stores no new blob");
    for (table, rows) in all_rows(&db) {
        assert_eq!(Some(&rows), before.get(table), "{table}: the in-place run changes no value and no _version");
    }
}
