//! The Rust packages that this binary holds (plan 4b, ruling 6). This file is the only one that names them.

use std::sync::Arc;

use ferrobase_packages::manifest::ManifestError;
use ferrobase_packages::rust_package::{RustPackage, RustPackages};

/// The Rust packages that this binary holds, one line each under its feature (ruling 6). It makes a new value at each
/// call: no `static` holds the list.
///
/// # Errors
/// A decl that fails its check (a bug of the binary).
pub fn compiled_in() -> Result<RustPackages, ManifestError> {
    RustPackages::new(packages())
}

/// The wrapped tables of the Rust packages that this binary holds (ruling 5 of plan mail-1b): a start reads them before
/// it loads the master key, so that a sealed value of a package is a keyed row; the auth service seals them again at a
/// master key rotation, and `reset-secrets` removes them. A package that is not installed has no table, and is skipped
/// then.
///
/// # Errors
/// A decl that fails its check (a bug of the binary).
pub fn wrapped_tables() -> Result<Vec<ferrobase_auth::secrets::PackageWrapped>, ManifestError> {
    let list = available()?;
    Ok(list.names().filter_map(|name| list.find(name)).flat_map(|package| ferrobase_packages::rust::wrapped_of(package.decl())).collect())
}

/// The Rust packages of the binary. With the feature `test-support`, `FERROBASE_TEST_WITHOUT_RUST_PACKAGE` (read at each
/// call) names a package that the binary behaves as if it lacked, as `serve --test-without-rust-package` does.
///
/// # Errors
/// A decl that fails its check (a bug of the binary).
pub(crate) fn available() -> Result<RustPackages, ManifestError> {
    #[cfg_attr(not(feature = "test-support"), expect(unused_mut, reason = "only the test seam removes a package"))]
    let mut rust = compiled_in()?;
    #[cfg(feature = "test-support")]
    if let Ok(name) = std::env::var("FERROBASE_TEST_WITHOUT_RUST_PACKAGE") {
        rust = rust.without(&name);
    }
    Ok(rust)
}

/// The names of the Rust packages that the database of `data` has installed (a row of `_packages` of kind `rust`) and
/// that this binary does not hold ([`available`]), by name. A database or a table that is not there has none. It makes
/// no file and writes nothing.
///
/// # Errors
/// The database cannot be read, or a decl fails its check.
pub(crate) fn unavailable_installed(data: &std::path::Path) -> anyhow::Result<Vec<String>> {
    use anyhow::Context as _;
    let file = ferrobase_data::database_file(&data.join("db"));
    match std::fs::symlink_metadata(&file) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("the database {} cannot be read", file.display())),
    }
    let available = available()?;
    // `open_unchanged` makes no file; the data directory may sit behind a link.
    let conn = ferrobase_data::connection::open_unchanged(&file, false)
        .with_context(|| format!("the database {} cannot be read", file.display()))?;
    let table: bool =
        conn.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_packages')", [], |row| row.get(0))?;
    if !table {
        return Ok(Vec::new());
    }
    let installed: Vec<String> = conn
        .prepare("SELECT name FROM _packages WHERE kind = 'rust' ORDER BY name")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(installed.into_iter().filter(|name| available.find(name).is_none()).collect())
}

/// One statement for each package, under its feature (an attribute on an expression is not stable). A statement rebinds
/// the list, so a build with no package has no `mut` that it does not use.
fn packages() -> Vec<Arc<dyn RustPackage>> {
    let packages: Vec<Arc<dyn RustPackage>> = Vec::new();
    #[cfg(feature = "pkg-dav")]
    let packages = [packages, vec![Arc::new(ferrobase_pkg_dav::Dav::default()) as Arc<dyn RustPackage>]].concat();
    #[cfg(feature = "pkg-mailproto")]
    let packages = [packages, vec![Arc::new(ferrobase_pkg_mailproto::Mail::default()) as Arc<dyn RustPackage>]].concat();
    #[cfg(feature = "pkg-fbtest")]
    let packages = [
        packages,
        vec![
            Arc::new(ferrobase_pkg_fbtest::Fbtest::default()) as Arc<dyn RustPackage>,
            // The seed-only packages of the seed tests (plan 4d, U4, U5, the serial place, the end of a Rust seed and the timer
            // of its limit): an app installs them by name only.
            Arc::new(ferrobase_pkg_fbtest::put_probe()),
            Arc::new(ferrobase_pkg_fbtest::scope_probe()),
            Arc::new(ferrobase_pkg_fbtest::serial_probe()),
            Arc::new(ferrobase_pkg_fbtest::stop_probe()),
            Arc::new(ferrobase_pkg_fbtest::hang_probe()),
            // The client parts of a Rust package (plan 4e, ruling 40): an app installs it by name, with its companion.
            Arc::new(ferrobase_pkg_fbtest::ClientProbe),
            // A write of a data handle in `start` (plan dav-1b, Task 7): an app installs it by name.
            Arc::new(ferrobase_pkg_fbtest::StartProbe),
            // A package whose start always fails (mail-1a, E7): the start of the server stops, and the TLS service ends.
            Arc::new(ferrobase_pkg_fbtest::FailProbe),
            // A package that takes the typed handle of another package (plan mail-1b, Task 7): an app installs it by name.
            Arc::new(ferrobase_pkg_fbtest::ItipProbe),
            // A package that takes its listener as a socket only (plan 9-1, ruling 20): an org of a shard refuses it.
            Arc::new(ferrobase_pkg_fbtest::RawProbe),
            // A package with an implicit TLS listener (plan 9-1, Task 8): the front of a shard ends its TLS.
            Arc::new(ferrobase_pkg_fbtest::FrontProbe),
        ],
    ]
    .concat();
    packages
}

#[cfg(test)]
mod tests {
    use super::compiled_in;

    /// The default build lists `dav` and `mailproto`; with `test-support` the test packages follow.
    #[test]
    fn the_binary_lists_fbtest_with_test_support() {
        let list = compiled_in().expect("each decl passes its check");
        let names: Vec<&str> = list.names().collect();
        assert_eq!(names[..2], ["dav", "mailproto"]);
        assert!(list.find("mailproto").is_some());
        if cfg!(not(feature = "test-support")) {
            assert_eq!(names.len(), 2, "{names:?}");
            return;
        }
        assert_eq!(
            names[2..],
            [
                "fbtest",
                "fbputprobe",
                "fbscopeprobe",
                "fbserialprobe",
                "fbstopprobe",
                "fbhangprobe",
                "fbclient",
                "fbstartprobe",
                "fbfailprobe",
                "fbitipprobe",
                "fbrawprobe",
                "fbfrontprobe"
            ]
        );
        assert!(list.find("fbtest").is_some());
    }
}
