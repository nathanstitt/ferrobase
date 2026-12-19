//! The `FERROBASE_REQUIRE_HERMESC` guard of `build.rs`. CI sets the variable to `1` in each job that builds the
//! compiler first, so a build with no embedded compiler stops there instead of silently skipping the tests
//! that need one. A checkout without the variable is not affected. `build.rs` includes this file, and
//! `src/hermesc.rs` includes it in its tests, because Cargo runs no tests of a build script.
use std::ffi::OsStr;

/// The message that stops the build when `require` is `1` and no compiler was found; else none. Any other
/// value of `require` (an empty one included, which a CI expression gives for a job with no compiler) asks for nothing.
#[must_use]
pub fn refusal(require: Option<&OsStr>, compiler_found: bool) -> Option<String> {
    if compiler_found || require != Some(OsStr::new("1")) {
        return None;
    }
    Some(
        "FERROBASE_REQUIRE_HERMESC is 1, but no Hermes compiler was found to embed. Build it with tools/build-hermesc.sh before this build"
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_compiler_stops_the_build_only_when_it_is_required() {
        assert!(refusal(Some(OsStr::new("1")), false).is_some());
        assert_eq!(refusal(Some(OsStr::new("1")), true), None);
        assert_eq!(refusal(None, false), None);
        assert_eq!(refusal(Some(OsStr::new("")), false), None);
        assert_eq!(refusal(Some(OsStr::new("0")), false), None);
    }
}
