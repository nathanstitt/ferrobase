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

/// One statement for each package, under its feature (an attribute on an expression is not stable). A statement rebinds
/// the list, so a build with no package has no `mut` that it does not use.
fn packages() -> Vec<Arc<dyn RustPackage>> {
    let packages: Vec<Arc<dyn RustPackage>> = Vec::new();
    #[cfg(feature = "pkg-fbtest")]
    let packages = [
        packages,
        vec![
            Arc::new(ferrobase_pkg_fbtest::Fbtest::default()) as Arc<dyn RustPackage>,
            // The seed-only packages of the seed tests (plan 4d, U4, U5, the serial place and the end of a Rust seed): an app
            // installs them by name only.
            Arc::new(ferrobase_pkg_fbtest::put_probe()),
            Arc::new(ferrobase_pkg_fbtest::scope_probe()),
            Arc::new(ferrobase_pkg_fbtest::serial_probe()),
            Arc::new(ferrobase_pkg_fbtest::stop_probe()),
            // The client parts of a Rust package (plan 4e, ruling 40): an app installs it by name, with its companion.
            Arc::new(ferrobase_pkg_fbtest::ClientProbe),
            // A write of a data handle in `start` (plan dav-1b, Task 7): an app installs it by name.
            Arc::new(ferrobase_pkg_fbtest::StartProbe),
            // A package whose start always fails (mail-1a, E7): the start of the server stops, and the TLS service ends.
            Arc::new(ferrobase_pkg_fbtest::FailProbe),
        ],
    ]
    .concat();
    packages
}

#[cfg(test)]
mod tests {
    use super::compiled_in;

    #[test]
    fn the_binary_lists_fbtest_with_test_support() {
        let list = compiled_in().expect("each decl passes its check");
        assert_eq!(
            list.names().collect::<Vec<_>>(),
            ["fbtest", "fbputprobe", "fbscopeprobe", "fbserialprobe", "fbstopprobe", "fbclient", "fbstartprobe", "fbfailprobe"]
        );
        assert!(list.find("fbtest").is_some());
    }
}
