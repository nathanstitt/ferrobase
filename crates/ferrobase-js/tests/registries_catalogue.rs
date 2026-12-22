//! The declarations and the catalogue of registries (plan 3c-1, Task 1): the name rule, one name one time, the limits,
//! and the checks of the test registries.
//!
//! Test rules: no sleep, no time bound, no random input; each test is a pure function.
use std::time::Duration;

use ferrobase_js::registries::{MAX_REGISTRY_LIMIT, registry_name_ok, test_registries};
use ferrobase_js::{Cardinality, Catalogue, CatalogueError, RegistryDecl, RegistryForm, ValueFault};
use serde_json::json;

fn any(_: &serde_json::Value) -> Result<(), ValueFault> {
    Ok(())
}

fn decl(name: &'static str, form: RegistryForm, limit: Duration) -> RegistryDecl {
    RegistryDecl { name, form, cardinality: Cardinality::Many, check: any, limit, max_entries: 1, failure: "a test" }
}

/// C1.
#[test]
fn the_test_registries_make_a_catalogue() {
    let catalogue = test_registries::catalogue().unwrap();
    let names: Vec<&str> = catalogue.decls().iter().map(|decl| decl.name).collect();
    assert_eq!(names, ["test.greeters", "test.labels", "test.theme"]);
    assert_eq!(catalogue.find("test.greeters").map(|decl| decl.form), Some(RegistryForm::Function));
    assert_eq!(catalogue.find("test.theme").map(|decl| decl.cardinality), Some(Cardinality::One));
    assert!(catalogue.find("test.nothing").is_none());
    assert!(Catalogue::empty().decls().is_empty());
    assert!(Catalogue::default().find("test.greeters").is_none());
}

/// C2.
#[test]
fn a_registry_name_has_dotted_parts_with_a_lower_case_first_letter() {
    let longest = format!("a{}", "b".repeat(63));
    for good in ["a", "mail.accepts", "dav.access", "a1.b2.c3", longest.as_str()] {
        assert!(registry_name_ok(good), "{good}");
        assert!(
            Catalogue::new(&[decl(Box::leak(good.to_string().into_boxed_str()), RegistryForm::Data, Duration::ZERO)]).is_ok(),
            "{good}"
        );
    }
    let too_long = format!("a{}", "b".repeat(64));
    for bad in ["", "Mail", "a..b", ".a", "a.", "1a", "a-b", "a_b", "a.B", too_long.as_str()] {
        assert!(!registry_name_ok(bad), "{bad}");
        let leaked: &'static str = Box::leak(bad.to_string().into_boxed_str());
        assert_eq!(Catalogue::new(&[decl(leaked, RegistryForm::Data, Duration::ZERO)]).unwrap_err(), CatalogueError::Name(bad.to_string()));
    }
}

/// RN1 (plan mail-2, ruling 42): a part may hold `A-Z` after its first letter. Each name that passes has a twin that is
/// refused, and the refusal text names the new form.
#[test]
fn a_name_may_have_capitals_after_the_first_letter() {
    let too_long = format!("mailproto.{}", "beforeSend".repeat(6));
    assert_eq!(too_long.len(), 70);
    let longest = &too_long[..64];
    let cases = [
        ("mailproto.beforeSend", "mail.BeforeSend"),
        ("a.bC9", "Mail.x"),
        ("aB.cD", "mail..x"),
        ("mail.x", "mail."),
        (longest, too_long.as_str()),
    ];
    for (good, bad) in cases {
        assert!(registry_name_ok(good), "{good}");
        let leaked: &'static str = Box::leak(good.to_string().into_boxed_str());
        assert!(Catalogue::new(&[decl(leaked, RegistryForm::Data, Duration::ZERO)]).is_ok(), "{good}");
        assert!(!registry_name_ok(bad), "{bad}");
        let leaked: &'static str = Box::leak(bad.to_string().into_boxed_str());
        let error = Catalogue::new(&[decl(leaked, RegistryForm::Data, Duration::ZERO)]).unwrap_err();
        assert_eq!(error, CatalogueError::Name(bad.to_string()));
        assert!(error.to_string().contains("[a-z][a-zA-Z0-9]*"), "{error}");
    }
}

/// C3.
#[test]
fn a_name_is_declared_one_time_and_each_limit_is_in_its_range() {
    let twice = [decl("a.b", RegistryForm::Data, Duration::ZERO), decl("a.b", RegistryForm::Function, Duration::from_secs(1))];
    assert_eq!(Catalogue::new(&twice).unwrap_err(), CatalogueError::Twice("a.b".to_string()));
    for (form, limit) in [
        (RegistryForm::Data, Duration::from_secs(1)),
        (RegistryForm::Function, Duration::ZERO),
        (RegistryForm::Function, MAX_REGISTRY_LIMIT + Duration::from_millis(1)),
    ] {
        assert_eq!(
            Catalogue::new(&[decl("a.b", form, limit)]).unwrap_err(),
            CatalogueError::Limit("a.b".to_string()),
            "{form:?} {limit:?}"
        );
    }
    assert!(Catalogue::new(&[decl("a.b", RegistryForm::Function, MAX_REGISTRY_LIMIT)]).is_ok());
}

/// C3b: `max_entries` is 1 to 64 for a function registry and 1 to 1024 for a data registry.
#[test]
fn max_entries_is_in_its_range() {
    let with = |form, limit, max_entries| RegistryDecl { max_entries, ..decl("a.b", form, limit) };
    let function = |max| with(RegistryForm::Function, Duration::from_secs(1), max);
    let data = |max| with(RegistryForm::Data, Duration::ZERO, max);
    for bad in [function(0), function(65), data(0), data(1025)] {
        assert_eq!(Catalogue::new(&[bad]).unwrap_err(), CatalogueError::Entries("a.b".to_string()), "{bad:?}");
    }
    for good in [function(1), function(64), data(1), data(1024)] {
        assert!(Catalogue::new(&[good]).is_ok(), "{good:?}");
    }
}

/// C4.
#[test]
fn the_checks_of_the_test_registries_name_the_path_of_a_fault() {
    let fault = |path: &str, why: &str| Err(ValueFault::new(path, why));
    let greeting = test_registries::GREETERS.check;
    assert_eq!(greeting(&json!({ "greeting": "hi" })), Ok(()));
    assert_eq!(greeting(&json!("hi")), fault("$", "is not an object"));
    assert_eq!(greeting(&json!({ "greeting": "" })), fault("$.greeting", "is not a text of 1 to 256 bytes"));
    assert_eq!(greeting(&json!({ "greeting": "x".repeat(257) })), fault("$.greeting", "is not a text of 1 to 256 bytes"));
    assert_eq!(greeting(&json!({ "greeting": "hi", "extra": 1 })), fault("$.extra", "is not a member of a greeting"));
    let labels = test_registries::LABELS.check;
    assert_eq!(labels(&json!(["a", "b"])), Ok(()));
    assert_eq!(labels(&json!([])), fault("$", "is not an array of 1 to 16 texts"));
    assert_eq!(labels(&json!(vec!["a"; 17])), fault("$", "is not an array of 1 to 16 texts"));
    assert_eq!(labels(&json!(["a", 2])), fault("$[1]", "is not a text of 1 to 64 bytes"));
    let theme = test_registries::THEME.check;
    assert_eq!(theme(&json!("dark")), Ok(()));
    assert_eq!(theme(&json!(["dark"])), fault("$", "is not a text of 1 to 64 bytes"));
}
