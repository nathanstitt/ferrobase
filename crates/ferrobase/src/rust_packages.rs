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

/// One line for each package, under its feature. A statement carries the `cfg`: an attribute on an expression is not
/// stable.
fn packages() -> Vec<Arc<dyn RustPackage>> {
    #[cfg(feature = "pkg-fbtest")]
    {
        vec![Arc::new(ferrobase_pkg_fbtest::Fbtest)]
    }
    #[cfg(not(feature = "pkg-fbtest"))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::compiled_in;

    #[test]
    fn the_binary_lists_fbtest_with_test_support() {
        let list = compiled_in().expect("each decl passes its check");
        assert_eq!(list.names().collect::<Vec<_>>(), ["fbtest"]);
        assert!(list.find("fbtest").is_some());
    }
}
