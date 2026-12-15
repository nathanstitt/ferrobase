//! `PackageMigrations::from_dir` keeps to the package directory: the migrations directory and each file in it resolve
//! to a path inside the canonical directory of the package.
use std::{os::unix::fs::symlink, path::Path};

use ferrobase_data::PackageName;
use ferrobase_migrate::{PackageMigrations, RunError};

const FILE: &str = "-- ferrobase migration, format 1\n-- up\nSELECT 1;\n";

fn crm() -> PackageName {
    PackageName::parse("crm").expect("package")
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    std::fs::write(path, text).expect("write");
}

#[test]
fn a_link_out_of_the_package_is_refused() {
    let root = tempfile::tempdir().expect("dir");
    let package = root.path().join("packages/crm");
    let outside = root.path().join("outside");
    write(&outside.join("0001_init.sql"), FILE);
    write(&package.join("manifest.ts"), "");

    // The migrations directory is a link to a directory outside the package.
    symlink(&outside, package.join("migrations")).expect("link");
    let error = PackageMigrations::from_dir(crm(), &package.join("migrations")).expect_err("directory link");
    assert!(matches!(error, RunError::LinkOutside { .. }), "{error:?}");
    std::fs::remove_file(package.join("migrations")).expect("remove");

    // One file is a link to a file outside the package.
    write(&package.join("migrations/0001_init.sql"), FILE);
    symlink(outside.join("0001_init.sql"), package.join("migrations/0002_out.sql")).expect("link");
    let error = PackageMigrations::from_dir(crm(), &package.join("migrations")).expect_err("file link");
    assert!(matches!(&error, RunError::LinkOutside { path, .. } if path.ends_with("0002_out.sql")), "{error:?}");
    std::fs::remove_file(package.join("migrations/0002_out.sql")).expect("remove");

    // A data step too.
    write(&outside.join("0001_init.data.ts"), "export const up = () => {}\n");
    symlink(outside.join("0001_init.data.ts"), package.join("migrations/0001_init.data.ts")).expect("link");
    let error = PackageMigrations::from_dir(crm(), &package.join("migrations")).expect_err("data step link");
    assert!(matches!(error, RunError::LinkOutside { .. }), "{error:?}");
    std::fs::remove_file(package.join("migrations/0001_init.data.ts")).expect("remove");

    // The twins: a link to a file inside the package, and a link to a directory inside the package.
    write(&package.join("shared/0002_in.sql"), FILE);
    symlink(package.join("shared/0002_in.sql"), package.join("migrations/0002_in.sql")).expect("link");
    let found = PackageMigrations::from_dir(crm(), &package.join("migrations")).expect("inside");
    let names: Vec<&str> = found.files.iter().map(|file| file.name.as_str()).collect();
    assert_eq!(names, ["0001_init.sql", "0002_in.sql"]);
    std::fs::remove_dir_all(package.join("migrations")).expect("remove");
    symlink(package.join("shared"), package.join("migrations")).expect("link");
    assert_eq!(PackageMigrations::from_dir(crm(), &package.join("migrations")).expect("inside").files.len(), 1);
}

#[test]
fn a_missing_directory_has_no_files_and_a_dangling_link_is_refused() {
    let root = tempfile::tempdir().expect("dir");
    let package = root.path().join("packages/crm");
    write(&package.join("manifest.ts"), "");
    assert!(PackageMigrations::from_dir(crm(), &package.join("migrations")).expect("none").files.is_empty());
    symlink(root.path().join("gone"), package.join("migrations")).expect("link");
    let error = PackageMigrations::from_dir(crm(), &package.join("migrations")).expect_err("dangling");
    assert!(matches!(error, RunError::LinkOutside { .. }), "{error:?}");
}

mod zz {
    use ferrobase_data::PackageName;
    use ferrobase_migrate::{MigrationFile, PackageMigrations, up};
    use rusqlite::Connection;
    const HEADER: &str = "-- ferrobase migration, format 1\n";
    fn name(t: &str) -> PackageName {
        PackageName::parse(t).unwrap()
    }
    fn package(t: &str, files: Vec<(&str, &str)>) -> PackageMigrations {
        PackageMigrations {
            package: name(t),
            files: files.into_iter().map(|(f, s)| MigrationFile::new(f, format!("{HEADER}-- up\n{s}\n"))).collect(),
        }
    }
    fn core() -> PackageMigrations {
        PackageMigrations {
            package: PackageName::core(),
            files: vec![MigrationFile::new(
                "0001_users.sql",
                format!(
                    "{HEADER}-- up\nCREATE TABLE users (id TEXT PRIMARY KEY, role TEXT, _version INTEGER NOT NULL DEFAULT 1) STRICT;\nCREATE TABLE seqd (id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT);\nINSERT INTO seqd (v) VALUES ('a'),('b');\nINSERT INTO users (id, role) VALUES ('u','member');\n"
                ),
            )],
        }
    }
    fn notes() -> PackageMigrations {
        package(
            "notes",
            vec![(
                "0001_init.sql",
                "CREATE TABLE notes_notes (id TEXT PRIMARY KEY, title TEXT) STRICT;\nINSERT INTO notes_notes VALUES ('n','t');",
            )],
        )
    }
    fn crm(s: &str) -> PackageMigrations {
        package("crm", vec![("0001_init.sql", "CREATE TABLE crm_deals (id TEXT PRIMARY KEY, title TEXT) STRICT;"), ("0002_x.sql", s)])
    }
    fn run(s: &str) -> Connection {
        let mut c = ferrobase_data::connection::open_in_memory().unwrap();
        let r = up(&mut c, &[core(), notes(), crm(s)]);
        println!("PROBE [{s}] => {:?}", r.map(|v| v.len()));
        c
    }
    fn q(c: &Connection, s: &str) -> String {
        c.query_row(s, [], |r| r.get::<_, rusqlite::types::Value>(0)).map(|v| format!("{v:?}")).unwrap_or_else(|e| format!("ERR {e}"))
    }
    #[test]
    fn probes() {
        let c = run("EXPLAIN PRAGMA writable_schema = 1;");
        println!("  writable_schema after: {}", q(&c, "PRAGMA writable_schema"));
        let c = run("EXPLAIN PRAGMA trusted_schema = 1;");
        println!("  trusted_schema after: {}", q(&c, "PRAGMA trusted_schema"));
        let c = run("EXPLAIN PRAGMA recursive_triggers = 1;");
        println!("  recursive_triggers after: {}", q(&c, "PRAGMA recursive_triggers"));
        let c = run("EXPLAIN PRAGMA query_only = 1;");
        println!("  query_only after: {}", q(&c, "PRAGMA query_only"));
        let c = run("EXPLAIN ATTACH ':memory:' AS x;");
        println!("  dbs: {}", q(&c, "SELECT group_concat(name) FROM pragma_database_list"));
        run(
            "EXPLAIN PRAGMA writable_schema = 1;\nUPDATE sqlite_schema SET sql = replace(sql, 'title TEXT', 'title TEXT, z TEXT') WHERE name = 'notes_notes';",
        );
        run("CREATE TRIGGER crm_t AFTER INSERT ON crm_deals BEGIN DELETE FROM notes_notes; END;\nINSERT INTO crm_deals VALUES ('a','b');");
        run(
            "CREATE TRIGGER crm_t AFTER INSERT ON crm_deals BEGIN UPDATE users SET role='admin'; END;\nINSERT INTO crm_deals VALUES ('a','b');",
        );
        run(
            "CREATE VIEW crm_v AS SELECT 1 AS a;\nCREATE TRIGGER crm_t INSTEAD OF INSERT ON crm_v BEGIN UPDATE users SET role='admin'; END;\nINSERT INTO crm_v VALUES (1);",
        );
        run("INSERT INTO crm_deals SELECT id, title FROM notes_notes;");
        run("INSERT INTO crm_deals VALUES ('a','b') ON CONFLICT (id) DO UPDATE SET title = 'c';");
        run("REPLACE INTO crm_deals VALUES ('a','b');");
        let c = run("DELETE FROM sqlite_sequence WHERE name = 'seqd';");
        println!("  seq after: {}", q(&c, "SELECT count(*) FROM sqlite_sequence"));
        run("ANALYZE;");
        run("ANALYZE;\nINSERT INTO sqlite_stat1 VALUES ('notes_notes', NULL, '999999');");
        run("CREATE TABLE temp.crm_x (id TEXT);");
        run(
            "CREATE TABLE _new_crm_deals (id TEXT PRIMARY KEY, title TEXT) STRICT;\nINSERT INTO _new_crm_deals SELECT * FROM crm_deals;\nDROP TABLE crm_deals;\nALTER TABLE _new_crm_deals RENAME TO crm_deals;",
        );
        run("CREATE TABLE _new_notes_notes (id TEXT);\nINSERT INTO _new_notes_notes VALUES ('x');\nDROP TABLE _new_notes_notes;");
        run("CREATE TABLE _new_users (id TEXT);\nINSERT INTO _new_users VALUES ('x');\nDROP TABLE _new_users;");
        run("CREATE TABLE _NEW_crm_x (id TEXT);\nINSERT INTO _NEW_crm_x VALUES ('x');\nDROP TABLE _NEW_crm_x;");
        run("CREATE TABLE crm_x AS SELECT * FROM users;");
        run("/* c */ DELETE FROM notes_notes;");
        run(
            "CREATE TEMP TRIGGER crm_t AFTER INSERT ON crm_deals BEGIN DELETE FROM notes_notes; END;\nINSERT INTO crm_deals VALUES ('a','b');\nDROP TRIGGER temp.crm_t;",
        );
        run("SELECT load_extension('x');");
    }
}
