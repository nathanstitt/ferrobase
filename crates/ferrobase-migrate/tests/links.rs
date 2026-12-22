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
    let root = ferrobase_testlog::private_tempdir();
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
    let root = ferrobase_testlog::private_tempdir();
    let package = root.path().join("packages/crm");
    write(&package.join("manifest.ts"), "");
    assert!(PackageMigrations::from_dir(crm(), &package.join("migrations")).expect("none").files.is_empty());
    symlink(root.path().join("gone"), package.join("migrations")).expect("link");
    let error = PackageMigrations::from_dir(crm(), &package.join("migrations")).expect_err("dangling");
    assert!(matches!(error, RunError::LinkOutside { .. }), "{error:?}");
    // The message says that the link is dangling, and gives the canonical directory of the package.
    let text = error.to_string();
    let canonical = package.canonicalize().expect("canonical");
    assert!(text.contains("dangling"), "{text}");
    assert!(text.contains(&canonical.display().to_string()), "{text}");
}

/// A `.sql` file or a data step that is a link to nothing is refused, not skipped: the files that run would differ from the
/// files on disk.
#[test]
fn a_dangling_file_link_is_refused() {
    for (link, target) in [("0002_gone.sql", "gone.sql"), ("0001_init.data.ts", "gone.ts")] {
        let root = ferrobase_testlog::private_tempdir();
        let package = root.path().join("packages/crm");
        write(&package.join("manifest.ts"), "");
        write(&package.join("migrations/0001_init.sql"), FILE);
        symlink(root.path().join(target), package.join("migrations").join(link)).expect("link");
        let error = PackageMigrations::from_dir(crm(), &package.join("migrations")).expect_err(link);
        assert!(matches!(&error, RunError::LinkOutside { path, .. } if path.ends_with(link)), "{link}: {error:?}");
        assert!(error.to_string().contains("dangling"), "{link}: {error}");
    }
}
