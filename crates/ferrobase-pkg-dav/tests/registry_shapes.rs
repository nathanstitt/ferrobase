//! The JSON shape checks of the four registries (plan dav-2, Task 3; spec 9.2 to 9.5). Each fixture is one file in
//! `tests/fixtures/entries/`.
//!
//! Test rules: no sleep, no poll, no time bound, no random input.
use ferrobase_js::{RegistryDecl, ValueFault};
use ferrobase_pkg_dav::{ADDRESSBOOKS, CALENDARS, FILES, HOOKS};
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/entries/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn check(registry: &RegistryDecl, name: &str) -> Result<(), ValueFault> {
    (registry.check)(&fixture(name))
}

/// R1: the examples of spec 9.2 to 9.5 pass (one object for each entry, ruling 5), and the results of a hook.
#[test]
fn the_spec_examples_pass() {
    assert_eq!(check(&CALENDARS, "calendar-example"), Ok(()));
    assert_eq!(check(&ADDRESSBOOKS, "addressbook-example"), Ok(()));
    assert_eq!(check(&FILES, "files-example"), Ok(()));
    assert_eq!(check(&HOOKS, "hook-ok"), Ok(()));
    assert_eq!(check(&HOOKS, "hook-ok-set-index"), Ok(()));
    assert_eq!(check(&HOOKS, "hook-refuse"), Ok(()));
}

/// R2: each wrong shape is refused with the path of its key, and its twin (one change) passes.
#[test]
fn each_bad_shape_is_refused_with_its_key() {
    let cases: [(&RegistryDecl, &str, &str); 10] = [
        (&CALENDARS, "name-upper", "$.name"),
        (&CALENDARS, "name-inbox", "$.name"),
        (&CALENDARS, "collection-no-slash", "$.parent.collection"),
        (&CALENDARS, "components-journal", "$.components"),
        (&ADDRESSBOOKS, "versions-old", "$.versions"),
        (&CALENDARS, "alias-dav", "$.aliases[0]"),
        (&CALENDARS, "alias-two-segments", "$.aliases[0]"),
        (&CALENDARS, "unknown-key", "$.extra"),
        (&CALENDARS, "field-long", "$.objects.raw"),
        (&HOOKS, "hook-status", "$.refuse.status"),
    ];
    for (registry, case, path) in cases {
        let fault = check(registry, &format!("bad-{case}")).expect_err(case);
        assert_eq!(fault.path, path, "the key of {case}: {}", fault.why);
        assert_eq!(check(registry, &format!("twin-{case}")), Ok(()), "the twin of {case}");
    }
}
