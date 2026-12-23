//! `migrate check`, `generate` and `down` with several packages in the app: the whole app is the base of the check, and a
//! package is reversed after the packages that require it.
use crate::common;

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

/// The app of the example that names the Rust package `fbtest`.
fn app_with_fbtest() -> tempfile::TempDir {
    let app = example_copy();
    std::fs::write(app.path().join("package.json"), r#"{"ferrobase": {"packages": ["fbtest"]}}"#).unwrap();
    app
}

/// The migrations of a Rust package are in the binary: `check` only reads them, so it works for `fbtest`, and `generate`
/// and `down`, which change files or data, refuse with a text that says so (review of Task 5, findings 3 and 4). The twin:
/// `generate` for a package of the app is not refused for its kind.
#[test]
fn a_rust_package_is_checked_and_its_changes_are_refused() {
    let app = app_with_fbtest();
    migrate("check", app.path(), &["--package", "fbtest"]).assert_code(0);

    let generated = migrate("generate", app.path(), &["--package", "fbtest", "--name", "more"]);
    generated.assert_code(1);
    assert!(generated.stderr.contains("Rust package fbtest") && generated.stderr.contains("binary"), "{}", generated.stderr);

    let data = ferrobase_testlog::private_tempdir();
    let down = migrate("down", app.path(), &["--data", data.path().to_str().unwrap(), "--package", "fbtest", "--to", "none"]);
    down.assert_code(1);
    assert!(down.stderr.contains("Rust package fbtest") && down.stderr.contains("binary"), "{}", down.stderr);
    assert!(!down.stderr.contains("no package"), "{}", down.stderr);

    let twin = migrate("generate", app.path(), &["--package", "notes", "--name", "more", "--dry-run"]);
    assert!(!twin.stderr.contains("Rust package"), "{}", twin.stderr);
}

/// A dependant whose manifest does not load may still require the package: it is not skipped, the way back names it.
#[test]
fn down_refuses_while_a_dependant_cannot_be_read() {
    let app = example_copy();
    write_manifest(app.path(), "crm", &[("notes", "*")]);
    write_migration(app.path(), "crm", "0001_init.sql", "SELECT 1;");
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    std::fs::write(app.path().join("packages/crm/manifest.ts"), "export default {\n").unwrap();
    let refused = migrate("down", app.path(), &["--data", data.path().to_str().unwrap(), "--package", "notes", "--to", "none"]);
    refused.assert_code(1);
    assert!(refused.stderr.contains("crm") && refused.stderr.contains("cannot be read"), "{}", refused.stderr);
}

/// One directory that is no package does not empty the listing of `status`: the packages that load are listed, and the
/// bad one is reported.
#[test]
fn status_lists_the_good_packages_beside_a_bad_directory() {
    let app = example_copy();
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    std::fs::create_dir_all(app.path().join("packages/Bad-Name")).unwrap();
    let status = migrate("status", app.path(), &["--data", data.path().to_str().unwrap()]);
    assert!(status.stdout.starts_with("order: unavailable\nerror: "), "{}", status.stdout);
    assert!(status.stdout.contains("Bad-Name"), "{}", status.stdout);
    assert!(status.stdout.contains("\nnotes\n") && status.stdout.contains("applied  0001_init.sql"), "{}", status.stdout);
}

/// Item 10 of the review: the package that is required is reversed after its dependants.
#[test]
fn down_waits_for_the_packages_that_require_it() {
    let app = example_copy();
    write_manifest(app.path(), "crm", &[("notes", "*")]);
    write_migration(app.path(), "crm", "0001_init.sql", "SELECT 1;");
    let data = ferrobase_testlog::private_tempdir();
    drop(start_app(app.path(), data.path()));
    let data_arg = data.path().to_str().unwrap();

    // `crm` and the example's `drive` both require `notes`.
    let notes = ["--data", data_arg, "--package", "notes", "--to", "none"];
    let refused = migrate("down", app.path(), &notes);
    refused.assert_code(1);
    let named = ["the package crm requires notes", "the package drive requires notes"];
    assert!(named.iter().any(|text| refused.stderr.contains(text)), "{}", refused.stderr);
    // Nothing was reversed.
    let status = migrate("status", app.path(), &["--data", data_arg]);
    assert!(!status.stdout.contains("pending"), "{}", status.stdout);

    // The dependants first, then the package: with `crm` reversed, `drive` still holds `notes`.
    let reversed = migrate("down", app.path(), &["--data", data_arg, "--package", "crm", "--to", "none"]);
    reversed.assert_code(0);
    assert!(reversed.stdout.contains("reversed crm/0001_init.sql"), "{}", reversed.stdout);
    let refused = migrate("down", app.path(), &notes);
    refused.assert_code(1);
    assert!(refused.stderr.contains("the package drive requires notes"), "{}", refused.stderr);
    migrate("down", app.path(), &["--data", data_arg, "--package", "drive", "--to", "none"]).assert_code(0);
    migrate("down", app.path(), &notes).assert_code(0);
}
