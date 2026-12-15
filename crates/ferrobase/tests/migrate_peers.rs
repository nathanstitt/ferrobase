//! `migrate check`, `generate` and `down` with several packages in the app: the whole app is the base of the check, and a
//! package is reversed after the packages that require it.
#[allow(dead_code, reason = "this binary uses a part of the helpers")]
mod common;

use std::path::Path;

use common::{example_copy, ferrobase, manifest::write_manifest, start_app};

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn migrate(command: &str, app: &Path, args: &[&str]) -> Run {
    let mut all = vec!["migrate", command, "--app", app.to_str().unwrap()];
    all.extend_from_slice(args);
    let output = ferrobase(&all).output().unwrap();
    Run { code: output.status.code(), stdout: String::from_utf8(output.stdout).unwrap(), stderr: String::from_utf8(output.stderr).unwrap() }
}

impl Run {
    fn assert_code(&self, code: i32) -> &Run {
        assert_eq!(self.code, Some(code), "stdout:\n{}\nstderr:\n{}", self.stdout, self.stderr);
        self
    }
}

/// A migration file with an up section of these statements.
fn write_migration(app: &Path, package: &str, file: &str, up: &str) {
    let dir = app.join("packages").join(package).join("migrations");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file), format!("-- ferrobase migration, format 1\n-- up\n{up}\n-- down\nSELECT 1;\n")).unwrap();
}

/// `crm` needs nothing, and `billing` is another package of the app: `check` runs every package, as `serve` does, so
/// a table of `billing` in a file of `crm` is refused by `check` and not first by `serve`.
#[test]
fn check_refuses_a_file_that_changes_a_table_of_a_package_that_is_not_a_peer() {
    let app = example_copy();
    write_manifest(app.path(), "crm", &[]);
    write_manifest(app.path(), "billing", &[]);
    write_migration(app.path(), "crm", "0001_init.sql", "CREATE TABLE billing_x (id TEXT PRIMARY KEY) STRICT;");
    let refused = migrate("check", app.path(), &["--package", "crm"]);
    refused.assert_code(1);
    assert!(refused.stderr.contains("migration_foreign_table") && refused.stderr.contains("billing_x"), "{}", refused.stderr);

    // The twin: a table of its own passes.
    write_migration(app.path(), "crm", "0001_init.sql", "SELECT 1;");
    migrate("check", app.path(), &["--package", "crm"]).assert_code(0);
}

/// Item 10 of the review: the package that is required is reversed after its dependants.
#[test]
fn down_waits_for_the_packages_that_require_it() {
    let app = example_copy();
    write_manifest(app.path(), "crm", &[("notes", "*")]);
    write_migration(app.path(), "crm", "0001_init.sql", "SELECT 1;");
    let data = tempfile::tempdir().unwrap();
    drop(start_app(app.path(), data.path()));
    let data_arg = data.path().to_str().unwrap();

    let refused = migrate("down", app.path(), &["--data", data_arg, "--package", "notes", "--to", "none"]);
    refused.assert_code(1);
    assert!(refused.stderr.contains("the package crm requires notes"), "{}", refused.stderr);
    // Nothing was reversed.
    let status = migrate("status", app.path(), &["--data", data_arg]);
    assert!(!status.stdout.contains("pending"), "{}", status.stdout);

    // Dependant first, then the package.
    let mut crm = vec!["--data", data_arg, "--package", "crm", "--to", "none"];
    let reversed = migrate("down", app.path(), &crm);
    reversed.assert_code(0);
    assert!(reversed.stdout.contains("reversed crm/0001_init.sql"), "{}", reversed.stdout);
    crm[3] = "notes";
    migrate("down", app.path(), &crm).assert_code(0);
}
